//! Whole runs of a planner and workers in trouble. Each test says what would be right.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use working::*;

const MS: fn(u64) -> Duration = Duration::from_millis;

fn yes() -> Arc<User> {
    User::new(Answer::Yes)
}

fn items(all: &[&str]) -> Reply {
    let all: Vec<_> = all.iter().map(|t| ("GoalPlan", json!({"action": "item", "text": t}))).collect();
    calls(&all)
}

fn away(what: &str) -> ModelError {
    ModelError { unread: true, ..ModelError::new(ErrorKind::Connection, what) }
}

/// One item that makes the file `made` and leaves one line in `log`.
fn makes(r: &Request, _: usize) -> Result<Reply, ModelError> {
    Ok(match replies(r) {
        0 => bash("echo one >> log; touch made"),
        1 => hand_in("made"),
        _ => says("ok"),
    })
}

async fn until(what: &str, is: impl Fn() -> bool) {
    let since = Instant::now();
    while !is() {
        assert!(since.elapsed() < Duration::from_secs(40), "never: {what}");
        tokio::time::sleep(MS(10)).await;
    }
}

async fn ends(engine: &Engine, most: u64) -> Report {
    tokio::time::timeout(Duration::from_secs(most), engine.work()).await.expect("it hangs").unwrap()
}

/// A loop that turns again and again does more than 600 in that time. What the lines did at the start can be counted up to 10 seconds late.
const QUIET: i64 = 200;

fn steps_of_the_database(place: &misan_database::Place) -> i64 {
    // A line tells its numbers about once a second.
    std::thread::sleep(MS(1_200));
    count(place, "SELECT xact_commit + xact_rollback FROM pg_stat_database WHERE datname = current_database()")
}

fn made() -> T {
    T::new(&[("Make it", check("test -f made"))], Budget::default())
}

// ---- Models that are away, and loops

/// While the planner's model is away for a while, there is nothing to do but wait. By default that is 1 to 15 minutes.
#[tokio::test(flavor = "multi_thread")]
async fn waiting_for_the_model_of_the_planner_is_quiet() {
    let t = made();
    let planner = Does::new(|_, n| if n == 0 { Err(away("no line")) } else { plans(&["make it"])(&dummy(), n - 1) });
    let c = Crew { waits: vec![Duration::from_secs(9)], ..t.crew(planner.clone(), Does::new(makes), yes()) };
    let engine = t.engine(c);
    let work = tokio::spawn(async move { ends(&engine, 60).await });
    until("the first try", || planner.count() == 1).await;
    tokio::time::sleep(MS(1_500)).await;
    let before = steps_of_the_database(&t.place);
    tokio::time::sleep(MS(3_000)).await;
    let steps = steps_of_the_database(&t.place) - before;
    let r = work.await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    assert!(steps < QUIET, "{steps} steps of the database within about 4 s of waiting");
}

fn dummy() -> Request<'static> {
    Request { system: "", tools: &[], messages: &[], max_output: None }
}

/// The same once it is back, and thinks for long.
#[tokio::test(flavor = "multi_thread")]
async fn a_planner_that_thinks_for_long_after_it_was_away_costs_nothing() {
    let t = made();
    let planner = Does::slow(MS(8_000), |_, n| if n == 0 { Err(away("no line")) } else { plans(&["make it"])(&dummy(), n - 1) });
    let engine = t.engine(t.crew(planner.clone(), Does::new(makes), yes()));
    let stops = engine.clone();
    let work = tokio::spawn(async move { ends(&engine, 60).await });
    until("the second try", || planner.count() == 2).await;
    tokio::time::sleep(MS(1_500)).await;
    let before = steps_of_the_database(&t.place);
    tokio::time::sleep(MS(3_000)).await;
    let steps = steps_of_the_database(&t.place) - before;
    stops.stop();
    work.await.unwrap();
    assert!(steps < QUIET, "{steps} steps of the database within about 4 s in which the planner thinks");
}

/// The user wants no cloud, so this model says that it may not be asked. That is no end of the budget.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_whose_model_is_not_allowed_is_told_and_burns_no_rounds() {
    let t = made();
    let worker = Does::new(|_, _| Err(ModelError { unread: true, ..ModelError::new(ErrorKind::NotAllowed, "only local models") }));
    let r = t.work(Does::new(plans(&["make it"])), worker.clone()).await;
    let told = r.to_string().contains("only local models") || t.told("only local models") > 0;
    assert!(worker.count() <= 3 && told && r.task.state != TaskState::OutOfBudget, "{} requests, told {told}\n{r}", worker.count());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_planner_whose_model_is_not_allowed_is_told_and_burns_no_rounds() {
    let t = T::new(&[("Make it", check("test -f made"))], small(6, 2_000_000, 600));
    let planner = Does::new(|_, _| Err(ModelError { unread: true, ..ModelError::new(ErrorKind::NotAllowed, "only local models") }));
    let r = t.work(planner.clone(), Does::new(makes)).await;
    let told = r.to_string().contains("only local models") || t.told("only local models") > 0;
    assert!(planner.count() <= 3 && told && r.task.state != TaskState::OutOfBudget, "{} requests, told {told}\n{r}", planner.count());
}

/// Who judges is away for some seconds. For a planner and a worker the crew waits, and so it should here.
#[tokio::test(flavor = "multi_thread")]
async fn a_judge_that_is_away_for_a_moment_is_waited_for_like_the_others() {
    let t = made();
    let since: Mutex<Option<Instant>> = Mutex::default();
    let judge = Judges::replies(move |a| {
        let since = *since.lock().unwrap().get_or_insert_with(Instant::now);
        if since.elapsed() < Duration::from_secs(8) { Err(away("no line")) } else { Ok(says(&a.answer(&[], false))) }
    });
    let c = t.crew(Does::new(plans(&["make it"])), Does::new(makes), yes());
    let c = Crew { judge: Some(Hand::local("Judge", judge.clone())), waits: vec![Duration::from_secs(5); 5], ..c };
    let r = ends(&t.engine(c), 90).await;
    assert_eq!(r.task.state, TaskState::Done, "asked {} times\n{r}", judge.count());
}

/// A check that says how long it took fails in the same way each time. Goal mode for one agent stops after six times.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_fails_in_the_same_way_with_another_time_ends_the_loop() {
    let goal = [("Make it", check("echo \"1 test failed in 0.$(date +%N | cut -c1-3) s\"; false"))];
    let t = T::new(&goal, small(60, 2_000_000, 600));
    let planner = Does::new(|r, n| Ok(if replies(r) == 0 && all(r).contains("this is missing") || n == 0 { item(&format!("try {n}")) } else { says("fine") }));
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("true"),
        1 => hand_in("tried"),
        _ => says("ok"),
    }));
    let r = ends(&t.engine(t.crew(planner, worker, yes())), 300).await;
    assert_eq!(r.task.state, TaskState::Blocked, "{r}");
}

/// The last round comes to its end, and what it did is looked at. If items are left, nobody looks, and goal mode for one agent says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_ends_before_the_look_says_that_the_goal_may_be_reached() {
    let t = T::new(&[("Make it", check("test -f made"))], small(2, 2_000_000, 600));
    let r = t.work(Does::new(plans(&["make it"])), Does::new(makes)).await;
    assert_eq!((r.task.state, r.items), (TaskState::Done, (1, 1)), "{r}");
    let t = T::new(&[("Make it", check("test -f made"))], small(2, 2_000_000, 600));
    let r = t.work(Does::new(plans(&["make it", "more"])), Does::new(makes)).await;
    assert_eq!((r.task.state, r.items), (TaskState::OutOfBudget, (1, 2)), "{r}");
    assert!(r.to_string().contains("looked"), "nothing says that nobody looked:\n{r}");
}

// ---- Several workers and the edits of the user

/// Two items, of which the second waits until the only place for a local model is free, while the first one works on.
async fn one_waits(t: &T, worker: Arc<Does>, change: impl FnOnce(&T) + Send) -> (Report, Vec<String>) {
    let planner = Does::new(|_, n| Ok(if n == 0 { items(&["first", "second"]) } else { says("fine") }));
    let engine = t.engine(Crew { at_once: 2, local_at_once: 1, ..t.crew(planner, worker.clone(), yes()) });
    let work = tokio::spawn(async move { ends(&engine, 90).await });
    let at_work = |t: &T| t.nodes(Kind::Item).iter().filter(|n| n.state == State::Claimed).count();
    until("both are taken", || t.file("began").exists() && at_work(t) == 2).await;
    change(t);
    let r = work.await.unwrap();
    let sent = worker.sent.lock().unwrap().iter().map(|(_, _, m)| format!("{m:?}")).collect();
    (r, sent)
}

fn first_is_long(r: &Request, _: usize) -> Result<Reply, ModelError> {
    let is_first = all(r).contains(":\nfirst");
    Ok(match replies(r) {
        0 if is_first => bash("touch began; sleep 4"),
        0 => bash("echo second >> log; touch made"),
        1 => hand_in("done"),
        _ => says("ok"),
    })
}

/// The user drops the only goal, which ends the task. Whoever has not begun yet must not begin then.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_waits_for_its_place_does_not_begin_after_the_end() {
    let t = made();
    let goal = t.nodes(Kind::Goal)[0].id;
    let (r, sent) = one_waits(&t, Does::new(first_is_long), |t| t.task().drop_goal(goal, "no more").unwrap()).await;
    assert_eq!(r.task.state, TaskState::Stopped, "{r}");
    let late = sent.iter().filter(|m| m.contains(":\\nsecond")).count();
    assert!(late == 0 && !t.file("log").exists(), "{late} requests for the second item after the user dropped the goal\n{r}");
}

/// The user takes out one item while its worker waits. That is no reason to end the work on all the others, nor to say anything wrong.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_the_user_takes_out_before_it_begins_ends_nothing() {
    let t = T::new(&[("Make it", check("test -f began"))], Budget::default());
    let second = |t: &T| t.nodes(Kind::Item)[1].id;
    let (r, _) = one_waits(&t, Does::new(first_is_long), |t| t.task().set(second(t), State::Dropped, "not needed").unwrap()).await;
    assert_eq!((r.task.state, r.items), (TaskState::Done, (1, 1)), "{r}\n{:?}", t.told.lock().unwrap());
}

/// The same while its worker is at it.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_the_user_takes_out_is_not_said_to_be_lost_by_the_database() {
    let t = T::new(&[("Make it", check("test -f began"))], Budget::default());
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("touch began; sleep 25"),
        1 => hand_in("done"),
        _ => says("ok"),
    }));
    let engine = t.engine(t.crew(Does::new(plans(&["wait"])), worker, yes()));
    let work = tokio::spawn(async move { ends(&engine, 90).await });
    until("it began", || t.file("began").exists()).await;
    t.task().set(t.nodes(Kind::Item)[0].id, State::Dropped, "not needed").unwrap();
    let r = work.await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    assert_eq!(t.told("while the database was away"), 0, "{:?}", t.told.lock().unwrap());
}

/// The user opens an item again that is being worked on, such as to have it done anew. With room for two, only one is at it.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_is_opened_again_under_a_worker_is_done_by_one_at_a_time() {
    let t = made();
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("echo begin >> log; touch began; sleep 6; echo end >> log"),
        1 => bash("touch made"),
        // As long as it isn't taken, such as since the item was opened again.
        n if n % 2 == 0 => hand_in("done"),
        _ => says("ok"),
    }));
    let c = t.crew(Does::new(plans(&["make it"])), worker, yes());
    let engine = t.engine(Crew { at_once: 2, local_at_once: 3, ..c });
    let work = tokio::spawn(async move { ends(&engine, 90).await });
    until("it began", || t.file("began").exists()).await;
    t.task().set(t.nodes(Kind::Item)[0].id, State::Open, "do it once more").unwrap();
    let r = work.await.unwrap();
    let log = std::fs::read_to_string(t.file("log")).unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (1, 1)), "{log}\n{r}\n{:?}", t.told.lock().unwrap());
    assert!(!log.contains("begin\nbegin"), "two at once: {log}");
}

// ---- Pause, stop and go on

/// Pause, and then stop before the pause is through. Whatever counts, the task is not left as running with nobody at it.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_and_then_a_stop_leave_no_task_running() {
    let mut left = vec![];
    for (i, first_stop) in [(1, false), (20, false), (25, false), (30, false), (35, false), (40, false), (45, false), (50, false)] {
        let t = made();
        let worker = Does::new(|r, _| Ok(match replies(r) {
            0 => bash("touch began; sleep 20"),
            1 => hand_in("done"),
            _ => says("ok"),
        }));
        let engine = t.engine(t.crew(Does::new(plans(&["make it"])), worker, yes()));
        let user = engine.clone();
        let work = tokio::spawn(async move { ends(&engine, 60).await });
        until("it began", || t.file("began").exists()).await;
        if first_stop { user.stop() } else { user.pause() }
        tokio::time::sleep(MS(i)).await;
        if first_stop { user.pause() } else { user.stop() }
        let r = work.await.unwrap();
        left.push((i, first_stop, r.task.state));
    }
    assert!(left.iter().all(|(_, _, s)| matches!(s, TaskState::Paused | TaskState::Stopped)), "{left:?}");
}

// ---- More of the same kinds

/// Stop, and a moment later pause, such as by a second key. The stop is the stronger one.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_after_a_stop_does_not_take_the_stop_back() {
    let t = made();
    let worker = Does::new(|_, _| Ok(bash("touch began; sleep 20")));
    let engine = t.engine(t.crew(Does::new(plans(&["make it"])), worker, yes()));
    let user = engine.clone();
    let work = tokio::spawn(async move { ends(&engine, 60).await });
    until("it began", || t.file("began").exists()).await;
    user.stop();
    user.pause();
    assert_eq!(work.await.unwrap().task.state, TaskState::Stopped);
}

/// One round of the planner takes longer than the quiet time, as the look at a long check can.
#[tokio::test(flavor = "multi_thread")]
async fn a_round_that_is_longer_than_the_quiet_time_costs_nothing() {
    let t = made();
    let planner = Does::slow(MS(9_000), plans(&["make it"]));
    let engine = t.engine(Crew { quiet: MS(1_000), ..t.crew(planner.clone(), Does::new(makes), yes()) });
    let stops = engine.clone();
    let work = tokio::spawn(async move { ends(&engine, 60).await });
    until("the first round", || planner.count() == 1).await;
    tokio::time::sleep(MS(2_000)).await;
    let before = steps_of_the_database(&t.place);
    tokio::time::sleep(MS(3_000)).await;
    let steps = steps_of_the_database(&t.place) - before;
    stops.stop();
    work.await.unwrap();
    assert!(steps < QUIET, "{steps} steps of the database within about 4 s in which the planner thinks");
}

/// The planner is away, and the items that it planned are not.
#[tokio::test(flavor = "multi_thread")]
async fn items_that_are_planned_go_on_while_the_planner_is_away() {
    let t = T::new(&[("Make it", check("test $(wc -l < log) = 3"))], Budget::default());
    let planner = Does::new(|_, n| match n {
        0 => Ok(items(&["a1", "a2", "a3"])),
        1 => Ok(says("planned")),
        2 => Err(away("no line")),
        _ => Ok(says("fine")),
    });
    let c = Crew { waits: vec![Duration::from_secs(12); 3], ..t.crew(planner.clone(), Does::new(makes), yes()) };
    let engine = t.engine(c);
    let work = tokio::spawn(async move { ends(&engine, 90).await });
    until("the planner is away", || planner.count() == 3).await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let done = t.nodes(Kind::Item).iter().filter(|n| n.state == State::Done).count();
    let r = work.await.unwrap();
    assert_eq!((done, r.task.state), (3, TaskState::Done), "{done} of 3 items were done while the planner was away\n{r}");
}

/// One of two workers has no key. The other one could do all.
#[tokio::test(flavor = "multi_thread")]
async fn one_worker_without_a_key_is_named_at_least() {
    let t = made();
    let no_key = Does::new(|_, _| Err(ModelError::new(ErrorKind::Auth, "no key")));
    let c = t.crew(Does::new(plans(&["make it"])), Does::new(makes), yes());
    let workers = vec![Hand::local("Cloud worker", no_key), c.workers[0].clone()];
    let r = ends(&t.engine(Crew { workers, ..c }), 60).await;
    assert!(r.task.state == TaskState::Done || r.task.why.contains("Cloud worker"), "{r}");
}

/// A worker can't go on without the user and says so. The planner makes nothing of it, but the user has to hear of it.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_worker_needs_from_the_user_reaches_them() {
    let t = made();
    let worker = Does::new(|_, _| Ok(says("NEEDS THE USER: the password of the test server")));
    let r = t.work(Does::new(plans(&["make it"])), worker).await;
    assert!(r.to_string().contains("the password of the test server"), "{r}\n{:?}", t.told.lock().unwrap());
}
