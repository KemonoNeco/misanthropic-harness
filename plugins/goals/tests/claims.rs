//! Work items go to one worker each, whatever breaks.

mod common;
use common::*;
use misan_database::testing::Own;
use misan_database::Place;
use misan_plugin_goals::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SHORT: Duration = Duration::from_millis(300);
/// Longer than any server is away here. Else an item would rightly go to another worker.
const LASTING: Duration = Duration::from_secs(600);

/// A task that runs, with this many items.
fn running(goals: &Goals, items: usize) -> (Running, Vec<NodeId>) {
    let id = goals.add(&new("a")).unwrap();
    let run = goals.start_next(1).unwrap().unwrap();
    assert_eq!(run.task().id(), id);
    let items = (0..items).map(|i| run.task().add(&node(&format!("i{i}"), Kind::Item, &format!("Item {i}"))).unwrap()).collect();
    (run, items)
}

fn state(task: &Task, node: NodeId) -> State {
    task.view().node(node).unwrap().unwrap().state
}

/// Does it until the database answers, as a worker would.
fn insist<T>(mut what: impl FnMut() -> Result<T, Error>) -> T {
    let start = Instant::now();
    loop {
        match what() {
            Ok(v) => return v,
            Err(Error::Away(_)) if start.elapsed() < LASTING => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => panic!("{e:?}"),
        }
    }
}

/// 8 programs with a line each do all items, while this happens beside them.
fn all_at_once(place: &Place, items: usize, beside: impl Fn() + Sync) {
    let goals = open(place);
    let (run, made) = running(&goals, items);
    let done = Mutex::new(Vec::new());
    // Before anything breaks: a program that is started while the one that runs the task has no line pauses the task.
    let task = |_| open(place).task(run.task().id(), "worker").unwrap().unwrap();
    let workers: Vec<Worker> = (0..8).map(|n| task(n).worker(&format!("w{n}")).unwrap()).collect();
    let work = |worker: &Worker| {
        while let Some(claim) = insist(|| worker.take(LASTING, &[])) {
            insist(|| claim.end(Left::Done, ""));
            done.lock().unwrap().push(claim.item());
        }
    };
    std::thread::scope(|s| {
        let all: Vec<_> = workers.iter().map(|w| s.spawn(|| work(w))).collect();
        while !all.iter().all(|t| t.is_finished()) {
            beside();
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_unstable();
    // Only the wrong ones, since a thousand numbers say nothing to anyone.
    let times = |i: &NodeId| done.iter().filter(|d| *d == i).count();
    let wrong: Vec<_> = made.iter().map(|i| (*i, times(i))).filter(|(_, n)| *n != 1).collect();
    assert!(wrong.is_empty() && done.len() == made.len(), "not done once each: {wrong:?}");
    // Nor did the database see one twice or a claim that ran out.
    let sum = |sql: &str| count(place, sql);
    assert_eq!(sum("SELECT count(*) FROM goal_events WHERE what = 'done'"), items as i64);
    assert_eq!(sum("SELECT count(*) FROM goal_nodes WHERE kind = 'item' AND state = 'done'"), items as i64);
    assert_eq!(sum("SELECT count(*) FROM goal_claims WHERE holder IS NOT NULL OR tries > 0"), 0);
}

#[test]
fn no_item_is_taken_twice() {
    let (_dir, place) = place();
    all_at_once(&place, 1000, || std::thread::sleep(Duration::from_millis(5)));
}

#[test]
fn no_item_is_taken_twice_when_the_line_breaks_in_the_middle() {
    let (_dir, place) = place();
    let cuts = AtomicUsize::new(0);
    all_at_once(&place, 1000, || {
        std::thread::sleep(Duration::from_millis(60));
        cut(&place);
        cuts.fetch_add(1, Ordering::SeqCst);
    });
    assert!(cuts.into_inner() > 5);
}

#[test]
fn no_item_is_taken_twice_when_the_server_crashes() {
    let own = Own::new("goals-crash");
    let place = own.place();
    let killed = AtomicBool::new(false);
    all_at_once(&place, 300, || {
        std::thread::sleep(Duration::from_millis(100));
        if !killed.swap(true, Ordering::SeqCst) {
            own.kill();
        }
    });
    assert!(killed.into_inner());
}

#[test]
fn the_item_of_a_worker_that_crashed_is_taken_over_once_and_what_it_recorded_is_kept() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 1);
    let task = run.task();
    let first = task.worker("a").unwrap();
    let claim = first.take(SHORT, &[]).unwrap().unwrap();
    assert_eq!(claim.session(), None);
    claim.begin("session-a").unwrap();
    let fact = NewNode { links: vec![(What::Supports, items[0])], ..node("f", Kind::Fact, "It is in a.rs") };
    let fact = claim.add(&fact).unwrap();
    // Nobody else gets it while it is renewed.
    let second = task.worker("b").unwrap();
    for _ in 0..4 {
        std::thread::sleep(SHORT / 2);
        assert!(claim.renew(SHORT).unwrap());
        assert!(second.take(LONG, &[]).unwrap().is_none());
    }
    // It crashes: nothing is renewed or given back any more. Several want the item.
    std::thread::sleep(SHORT * 2);
    let taken: Vec<Claim> = std::thread::scope(|s| {
        let ask = |n| {
            let place = &place;
            let id = task.id();
            s.spawn(move || open(place).task(id, "w").unwrap().unwrap().worker(&format!("w{n}")).unwrap().take(LONG, &[]).unwrap())
        };
        let all: Vec<_> = (0..8).map(ask).collect();
        all.into_iter().filter_map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(taken.len(), 1);
    // They go on in its session, and find what it recorded.
    assert_eq!((taken[0].item(), taken[0].session()), (items[0], Some("session-a")));
    let graph = task.view().graph().unwrap();
    assert!(graph.nodes.iter().any(|n| n.id == fact && n.text == "It is in a.rs" && n.state == State::Reported));
    assert!(graph.links.contains(&Link { from: fact, what: What::Supports, to: items[0] }));
    // The first was only slow. It writes nothing over its successor.
    assert!(!claim.renew(LONG).unwrap());
    for refused in [claim.end(Left::Done, ""), claim.begin("x"), claim.add(&node("late", Kind::Fact, "late")).map(|_| ())] {
        assert!(matches!(refused, Err(Error::Taken(_))), "{refused:?}");
    }
    assert_eq!(state(task, items[0]), State::Claimed);
    taken[0].end(Left::Done, "fixed").unwrap();
    assert_eq!(state(task, items[0]), State::Done);
    assert_eq!(count(&place, "SELECT count(*) FROM goal_events WHERE what = 'ran out'"), 1);
}

#[test]
fn an_item_that_no_worker_ends_is_blocked_after_three_and_the_next_one_gets_its_turn() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 2);
    let task = run.task();
    for n in 0..3 {
        let claim = task.worker(&format!("w{n}")).unwrap().take(Duration::from_millis(1), &[]).unwrap().unwrap();
        assert_eq!(claim.item(), items[0]);
        std::thread::sleep(Duration::from_millis(20));
    }
    let worker = task.worker("w3").unwrap();
    let claim = worker.take(LONG, &[]).unwrap().unwrap();
    assert_eq!(claim.item(), items[1]);
    let blocked = task.view().node(items[0]).unwrap().unwrap();
    assert_eq!(blocked.state, State::Blocked);
    assert!(blocked.why.contains('3'), "{}", blocked.why);
    // Opened again on purpose, it has all its tries again.
    task.set(items[0], State::Open, "").unwrap();
    let claim = task.worker("w4").unwrap().take(Duration::from_millis(1), &[]).unwrap().unwrap();
    assert_eq!(claim.item(), items[0]);
    std::thread::sleep(Duration::from_millis(20));
    task.free_run_out().unwrap();
    assert_eq!(state(task, items[0]), State::Open);
}

#[test]
fn a_worker_that_asks_again_gets_the_item_that_it_has() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 3);
    let task = run.task();
    let worker = task.worker("w").unwrap();
    let one = worker.take(LONG, &[]).unwrap().unwrap();
    let again = worker.take(LONG, &[]).unwrap().unwrap();
    assert_eq!((one.item(), again.item()), (items[0], items[0]));
    // Two of the same name are two workers.
    let other = task.worker("w").unwrap().take(LONG, &[]).unwrap().unwrap();
    assert_eq!(other.item(), items[1]);
    // Said twice, as after a line that broke, it is done once.
    one.end(Left::Done, "").unwrap();
    again.end(Left::Done, "").unwrap();
    assert_eq!(count(&place, "SELECT count(*) FROM goal_events WHERE what = 'done'"), 1);
    // But not first so and then otherwise.
    assert!(one.end(Left::Blocked, "").is_err());
    assert_eq!(state(task, items[0]), State::Done);
}

#[test]
fn each_way_to_leave_an_item_has_its_state() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 5);
    let task = run.task();
    let ways = [Left::Done, Left::Reported, Left::Blocked, Left::OutOfSteps, Left::Stopped];
    let states = [State::Done, State::Reported, State::Blocked, State::OutOfSteps, State::Stopped];
    let worker = task.worker("w").unwrap();
    for ((item, way), state) in items.iter().zip(ways).zip(states) {
        worker.take(LONG, &[]).unwrap().unwrap().end(way, "why").unwrap();
        let now = task.view().node(*item).unwrap().unwrap();
        assert_eq!((now.state, now.why.as_str()), (state, "why"));
    }
    assert!(worker.take(LONG, &[]).unwrap().is_none());
    // Given back, it is free for the next at once, and that is no failed try.
    let extra = task.add(&node("x", Kind::Item, "x")).unwrap();
    for _ in 0..5 {
        let claim = worker.take(LONG, &[]).unwrap().unwrap();
        assert_eq!(claim.item(), extra);
        claim.end(Left::Open, "The service is away").unwrap();
    }
    assert_eq!(state(task, extra), State::Open);
}

#[test]
fn whoever_loses_the_item_or_the_task_is_told() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 2);
    let task = run.task();
    let (one, two) = (task.worker("a").unwrap(), task.worker("b").unwrap());
    let claim = one.take(LONG, &[]).unwrap().unwrap();
    // The planner drops the item in the meantime.
    task.set(claim.item(), State::Dropped, "not needed").unwrap();
    assert!(!claim.renew(LONG).unwrap());
    assert!(matches!(claim.end(Left::Done, ""), Err(Error::Taken(_))));
    assert_eq!(state(task, items[0]), State::Dropped);
    // The user pauses: what is at work may end, and nothing new begins.
    let claim = two.take(LONG, &[]).unwrap().unwrap();
    task.pause("").unwrap();
    assert!(one.take(LONG, &[]).unwrap().is_none());
    assert!(claim.renew(LONG).unwrap());
    // The user stops the task. The item is open for when it goes on.
    task.stop().unwrap();
    assert!(!claim.renew(LONG).unwrap());
    let why = claim.end(Left::Done, "").unwrap_err().to_string();
    assert!(why.contains("stopped"), "{why}");
    assert!(one.take(LONG, &[]).unwrap().is_none());
    assert_eq!(state(task, items[1]), State::Open);
}

#[test]
fn a_claim_that_was_changed_beside_us_does_no_harm() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 1);
    let claim = run.task().worker("a").unwrap().take(LONG, &[]).unwrap().unwrap();
    // Not even by SQL can an item have two claims.
    let sql = format!("INSERT INTO goal_claims(task, item, id) VALUES({}, {}, 'x')", run.task().id(), items[0]);
    assert!(try_sql(&place, &sql).is_err());
    claim.end(Left::Done, "").unwrap();
    let all: HashMap<_, _> = run.task().view().graph().unwrap().nodes.iter().map(|n| (n.id, n.state)).collect();
    assert_eq!(all[&items[0]], State::Done);
}

#[test]
fn a_task_that_was_stopped_goes_on_in_the_saved_session_of_its_item() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 1);
    let id = run.task().id();
    let claim = run.task().worker("a").unwrap().take(LONG, &[]).unwrap().unwrap();
    claim.begin("session-a").unwrap();
    run.end(&End::Stopped).unwrap();
    drop(run);
    // After a restart. Nobody gets work before the user says so.
    let goals = open(&place);
    assert!(goals.start_next(1).unwrap().is_none());
    let task = goals.task(id, "user").unwrap().unwrap();
    let worker = task.worker("b").unwrap();
    assert!(worker.take(LONG, &[]).unwrap().is_none());
    task.go_on().unwrap();
    assert!(worker.take(LONG, &[]).unwrap().is_none());
    let _run = goals.start_next(1).unwrap().unwrap();
    let next = worker.take(LONG, &[]).unwrap().unwrap();
    assert_eq!((next.item(), next.session()), (items[0], Some("session-a")));
    // The old one is not in it any more.
    assert!(!claim.renew(LONG).unwrap());
    assert!(matches!(claim.end(Left::Done, ""), Err(Error::Taken(_))));
}

#[test]
fn a_worker_passes_over_an_item_that_they_may_not_do() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 3);
    let task = run.task();
    let worker = task.worker("cloud").unwrap();
    // Such as one from a folder that their service may not see.
    let secret = worker.take(LONG, &[]).unwrap().unwrap();
    secret.end(Left::Open, "not cleared").unwrap();
    let mine = worker.take(LONG, &items[..1]).unwrap().unwrap();
    assert_eq!(mine.item(), items[1]);
    // One that they have is theirs, whatever they say now.
    assert_eq!(worker.take(LONG, &items).unwrap().unwrap().item(), items[1]);
    mine.end(Left::Done, "").unwrap();
    assert_eq!(worker.take(LONG, &items[..1]).unwrap().unwrap().item(), items[2]);
    assert!(task.worker("cloud 2").unwrap().take(LONG, &items[..1]).unwrap().is_none());
    // Another one still gets it.
    assert_eq!(task.worker("local").unwrap().take(LONG, &[]).unwrap().unwrap().item(), items[0]);
}

#[test]
fn an_item_that_is_opened_on_purpose_has_all_its_tries_again_also_if_it_was_open() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 1);
    let task = run.task();
    let crash = || {
        task.worker("w").unwrap().take(Duration::from_millis(1), &[]).unwrap().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        task.free_run_out().unwrap();
    };
    crash();
    crash();
    task.set(items[0], State::Open, "").unwrap();
    crash();
    crash();
    assert_eq!(state(task, items[0]), State::Open);
    crash();
    assert_eq!(state(task, items[0]), State::Blocked);
}

#[test]
fn an_item_waits_for_what_it_comes_after() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 1);
    let task = run.task();
    let first = items[0];
    let add = |by: &str, after: &[NodeId]| task.add(&NewNode { links: after.iter().map(|n| (What::After, *n)).collect(), ..node(by, Kind::Item, by) }).unwrap();
    let second = add("second", &[first]);
    let third = add("third", &[first, second]);
    let apart = add("apart", &[]);
    let waits = |item| task.view().graph().unwrap().waits_for(item).iter().map(|n| n.id).collect::<Vec<_>>();
    assert_eq!((waits(second), waits(third), waits(apart)), (vec![first], vec![first, second], vec![]));
    // Three ask at once, and only what needs nothing of others is given out.
    let take = |who: &str| task.worker(who).unwrap().take(LONG, &[]).unwrap();
    let (a, b) = (take("a").unwrap(), take("b").unwrap());
    assert_eq!((a.item(), b.item(), take("c").is_none()), (first, apart, true));
    // Handed in is not done yet, since a manager can still turn it down. Nor is one that stopped.
    a.end(Left::Reported, "It is x").unwrap();
    assert!(take("c").is_none());
    task.set(first, State::Blocked, "It can't be done").unwrap();
    assert!(take("c").is_none());
    task.set(first, State::Done, "").unwrap();
    let c = take("c").unwrap();
    assert_eq!((c.item(), take("d").is_none()), (second, true));
    c.end(Left::Done, "").unwrap();
    assert_eq!(take("d").unwrap().item(), third);
}

#[test]
fn an_item_follows_from_a_fact_as_long_as_that_holds() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 1);
    let task = run.task();
    task.set(items[0], State::Done, "").unwrap();
    let fact = task.add(&NewNode { links: vec![(What::Supports, items[0])], ..node("f", Kind::Fact, "The key is x") }).unwrap();
    let next = task.add(&NewNode { links: vec![(What::After, fact)], ..node("n", Kind::Item, "Look for x") }).unwrap();
    task.set(fact, State::Withdrawn, "It was y").unwrap();
    assert!(task.worker("a").unwrap().take(LONG, &[]).unwrap().is_none());
    assert_eq!(task.view().graph().unwrap().waits(next).unwrap(), format!("waits for #{fact} (withdrawn)"));
}

#[test]
fn what_came_after_an_item_comes_after_the_one_in_its_place() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (run, items) = running(&goals, 1);
    let task = run.task();
    let old = items[0];
    let next = task.add(&NewNode { links: vec![(What::After, old)], ..node("next", Kind::Item, "Next") }).unwrap();
    // The other way round, both would wait for each other.
    assert!(task.link(old, What::After, next).is_err());
    let better = NewNode { links: vec![(What::After, next)], ..node("circle", Kind::Item, "Better") };
    assert!(task.replace(old, &better, "clearer").is_err());
    assert_eq!(state(task, old), State::Open);
    let new = task.replace(old, &node("better", Kind::Item, "Better"), "clearer").unwrap();
    let claim = task.worker("a").unwrap().take(LONG, &[]).unwrap().unwrap();
    assert_eq!(claim.item(), new);
    assert!(task.worker("b").unwrap().take(LONG, &[]).unwrap().is_none());
    claim.end(Left::Done, "").unwrap();
    assert_eq!(task.worker("b").unwrap().take(LONG, &[]).unwrap().unwrap().item(), next);
}
