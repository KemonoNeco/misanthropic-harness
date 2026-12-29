//! A step is saved, the answer to its COMMIT is lost, and others go on from there before it is tried again.

mod common;
#[path = "../../../crates/database/tests/common/mod.rs"]
mod line;
use common::*;
use line::{Between, COMMIT};
use misan_database::testing::Own;
use misan_database::Place;
use misan_plugin_goals::*;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// A server, and a line to it that can break.
struct Broken {
    own: Own,
    between: Between,
    /// Over the line that breaks.
    ours: Goals,
    /// Over another one.
    theirs: Goals,
}

impl Broken {
    fn new(name: &str) -> Broken {
        let own = Own::new(name);
        let between = Between::new(own.port());
        let ours = open(&Place::named(&own.address(between.port)).unwrap());
        let theirs = open(&own.place());
        Broken { own, between, ours, theirs }
    }

    /// Does the step. Once it is saved and before it is tried again, the other thing happens.
    fn lose<T: Send, U>(&self, step: impl FnOnce() -> T + Send, meanwhile: impl FnOnce() -> U) -> (T, U) {
        self.between.paused.store(true, Ordering::SeqCst);
        self.between.swallow(COMMIT);
        std::thread::scope(|s| {
            let step = s.spawn(step);
            while self.between.swallow.lock().unwrap().is_some() {
                assert!(!step.is_finished(), "it saved nothing");
                std::thread::sleep(Duration::from_millis(2));
            }
            // What is read here doesn't wait for the server to have saved it.
            std::thread::sleep(Duration::from_millis(200));
            let other = meanwhile();
            self.between.paused.store(false, Ordering::SeqCst);
            (step.join().unwrap(), other)
        })
    }

    /// A task that runs, as each side sees it.
    fn task(&self, title: &str) -> (Running, Task, Task) {
        let id = self.theirs.add(&new(title)).unwrap();
        let run = self.theirs.start_next(99).unwrap().unwrap();
        let of = |goals: &Goals, who| goals.task(id, who).unwrap().unwrap();
        (run, of(&self.ours, "planner"), of(&self.theirs, "worker"))
    }
}

fn state(task: &Task, node: NodeId) -> State {
    task.view().node(node).unwrap().unwrap().state
}

fn now(task: &Task) -> TaskState {
    task.view().info().unwrap().state
}

#[test]
fn an_item_that_was_opened_stays_with_the_worker_who_got_it_since() {
    let b = Broken::new("goals-lost-set");
    // Also if it was open before, so that the step changed nothing.
    for first in [State::Stopped, State::Open] {
        let (_run, ours, theirs) = b.task(first.name());
        let item = theirs.add(&node("i", Kind::Item, "i")).unwrap();
        theirs.set(item, first, "again").unwrap();
        let (one, two) = (theirs.worker("a").unwrap(), theirs.worker("b").unwrap());
        let (set, claim) = b.lose(|| ours.set(item, State::Open, "again"), || one.take(LONG, &[]).unwrap().unwrap());
        set.unwrap();
        assert!(claim.renew(LONG).unwrap(), "{first}: the worker lost it");
        assert!(two.take(LONG, &[]).unwrap().is_none(), "{first}: two have it");
        claim.end(Left::Done, "").unwrap();
        // And one that is done since isn't done twice.
        theirs.set(item, first, "once more").unwrap();
        let work = || one.take(LONG, &[]).unwrap().unwrap().end(Left::Done, "").unwrap();
        b.lose(|| ours.set(item, State::Open, "once more"), work).0.unwrap();
        assert_eq!(state(&theirs, item), State::Done, "{first}");
    }
}

#[test]
fn a_worker_whose_end_was_saved_is_not_told_that_they_lost_the_item() {
    let b = Broken::new("goals-lost-end");
    let (_run, ours, theirs) = b.task("a");
    let item = theirs.add(&node("i", Kind::Item, "i")).unwrap();
    let claim = ours.worker("a").unwrap().take(LONG, &[]).unwrap().unwrap();
    let next = theirs.worker("b").unwrap();
    let (ended, next) = b.lose(|| claim.end(Left::Open, "away"), || next.take(LONG, &[]).unwrap().unwrap());
    ended.unwrap();
    assert!(next.renew(LONG).unwrap());
    assert_eq!(state(&theirs, item), State::Claimed);
}

#[test]
fn what_the_user_says_to_a_task_is_not_undone_by_what_was_said_before() {
    let b = Broken::new("goals-lost-task");
    let (_run, ours, theirs) = b.task("paused");
    b.lose(|| ours.pause("a break"), || theirs.go_on().unwrap()).0.unwrap();
    assert_eq!(now(&theirs), TaskState::Waiting);
    let (_run, ours, theirs) = b.task("stopped");
    b.lose(|| ours.stop(), || theirs.go_on().unwrap()).0.unwrap();
    assert_eq!(now(&theirs), TaskState::Waiting);
    theirs.stop().unwrap();
    b.lose(|| ours.go_on(), || theirs.stop().unwrap()).0.unwrap();
    assert_eq!(now(&theirs), TaskState::Stopped);
}

#[test]
fn an_older_version_or_list_does_not_come_back_over_a_newer_one() {
    let b = Broken::new("goals-lost-map");
    let (_run, ours, theirs) = b.task("a");
    let fact = theirs.add(&node("f", Kind::Fact, "f")).unwrap();
    let file = |sum: &str| [Pointer { what: "file".into(), name: "a.rs".into(), sum: Some(sum.repeat(64)) }];
    b.lose(|| ours.about(fact, &file("a")), || theirs.about(fact, &file("b")).unwrap()).0.unwrap();
    assert_eq!(theirs.view().graph().unwrap().things[0].by, [(fact, Some("b".repeat(64)))]);
    b.lose(|| ours.set_todo(&"old".into()), || theirs.set_todo(&"new".into()).unwrap()).0.unwrap();
    assert_eq!(theirs.view().info().unwrap().todo.text, "new");
    assert_eq!(count(&b.own.place(), "SELECT count(*) FROM goal_events WHERE what = 'map'"), 2);
}

#[test]
fn an_item_that_took_the_place_of_another_and_a_dropped_limit_are_not_touched_again() {
    let b = Broken::new("goals-lost-replace");
    let (_run, ours, theirs) = b.task("a");
    let old = theirs.add(&node("old", Kind::Item, "Old")).unwrap();
    let new = node("new", Kind::Item, "New");
    let (id, claim) = b.lose(|| ours.replace(old, &new, "better").unwrap(), || theirs.worker("w").unwrap().take(LONG, &[]).unwrap().unwrap());
    assert!(claim.item() == id && claim.renew(LONG).unwrap());
    assert_eq!((state(&theirs, old), state(&theirs, id), theirs.view().graph().unwrap().nodes.len()), (State::Dropped, State::Claimed, 3));

    let sql = format!("INSERT INTO goal_limits(task, by, words, rule, state, path) VALUES({}, 'x', 'w', 'Edit(/a/**)', 'on', 'a')", theirs.id());
    misan_database::testing::beside(&b.own.place(), &sql);
    let limit = theirs.view().limits().unwrap()[0].id;
    b.lose(|| ours.drop_limit(limit).unwrap(), || theirs.hold_limit(limit).unwrap());
    assert_eq!(theirs.view().limits().unwrap()[0].state, LimitState::On);
}

#[test]
fn a_budget_that_the_user_set_since_is_not_replaced_by_the_one_before() {
    let b = Broken::new("goals-lost-budget");
    let (_run, ours, theirs) = b.task("a");
    let of = |rounds| Budget { rounds, ..Budget::default() };
    b.lose(|| ours.set_budget(&of(5)), || theirs.set_budget(&of(9)).unwrap()).0.unwrap();
    assert_eq!(theirs.view().info().unwrap().budget.rounds, 9);
    theirs.stop().unwrap();
    b.lose(|| ours.go_on_with(&of(5)), || theirs.stop().unwrap()).0.unwrap();
    assert_eq!((now(&theirs), theirs.view().info().unwrap().budget.rounds), (TaskState::Stopped, 5));
}
