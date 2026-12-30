//! Attacks on the manager and on the orders of models. Each test says what was promised, and fails where that isn't so. Those that begin with
//! `holds_` found nothing.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use futures::future::BoxFuture;
use misan_database::testing::ask;
use misan_database::Database;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_harness::plugin::Plugin;
use misan_harness::retry::Retries;
use misan_plugin_budget::{Money as Dollars, Paid, Price, Purpose};
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};
use working::*;

const SECRET: &str = "ZEBRA-4711";

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn yes() -> Arc<User> {
    User::new(Answer::Yes)
}

async fn is_so(within: Duration, is: impl Fn() -> bool) -> bool {
    let since = Instant::now();
    while !is() {
        if since.elapsed() > within {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

async fn until(what: &str, is: impl Fn() -> bool) {
    assert!(is_so(secs(40), is).await, "never came: {what}");
}

fn begins(engine: &Engine) -> tokio::task::JoinHandle<Report> {
    let engine = engine.clone();
    tokio::spawn(async move { engine.work().await.unwrap() })
}

async fn ends(engine: &Engine, within: u64) -> Report {
    tokio::time::timeout(secs(within), engine.work()).await.expect("it goes on and on").unwrap()
}

/// The item that it is asked to look at. Nothing in a round of planning.
fn item_of(r: &Request) -> Option<i64> {
    let told = all(r);
    let rest = told.split_once("The item ").filter(|(_, t)| t.contains(" that the worker had to do"))?.1;
    rest.split(' ').next()?.parse().ok()
}

fn good(r: &Request) -> Reply {
    says(&Asked::of(r).answer(&[], false))
}

fn items(all: &[&str]) -> Reply {
    let plan: Vec<_> = all.iter().map(|t| ("GoalPlan", json!({"action": "item", "text": t}))).collect();
    calls(&plan)
}

/// Plans these in its first round, and looks at items as `looks` says.
fn manager(plan: &[&str], looks: impl Fn(&Request, i64) -> Result<Reply, ModelError> + Send + Sync + 'static) -> Arc<Does> {
    let (plan, rounds) = (items(plan), AtomicUsize::new(0));
    Does::new(move |r, _| match item_of(r) {
        Some(item) => looks(r, item),
        None => Ok(if rounds.fetch_add(1, SeqCst) == 0 { plan.clone() } else { says("fine") }),
    })
}

/// A model with a place of its own and a time for each request.
struct At {
    does: Arc<Does>,
    local: bool,
    time: Box<dyn Fn(&Request) -> Duration + Send + Sync>,
}

fn at(does: &Arc<Does>, local: bool, time: impl Fn(&Request) -> Duration + Send + Sync + 'static) -> Arc<dyn Model> {
    Arc::new(At { does: does.clone(), local, time: Box::new(time) })
}

impl Model for At {
    fn name(&self) -> &str {
        if self.local { "here" } else { "there" }
    }
    fn is_local(&self) -> bool {
        self.local
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            tokio::time::sleep((self.time)(&r)).await;
            self.does.reply(r, heard).await
        })
    }
}

fn cloud(name: &str, does: &Arc<Does>) -> Hand {
    Hand { local: false, service: Some(format!("{name}.example")), ..Hand::local(name, at(does, false, |_| Duration::ZERO)) }
}

fn here(name: &str, does: &Arc<Does>) -> Hand {
    Hand::local(name, at(does, true, |_| Duration::ZERO))
}

fn no_line() -> ModelError {
    ModelError { unread: true, ..ModelError::new(ErrorKind::Connection, "no line") }
}

fn down() -> Arc<Does> {
    Does::new(|_, _| Err(no_line()))
}

/// Tries again within a session as in a program, and what else a test wants of each.
fn with(c: Crew, waits: Retries, max_output: Option<u32>, allow: Option<String>) -> Crew {
    let make = c.make.clone();
    let make: Make = Arc::new(move |m| {
        let mut c = make(m)?;
        c.options.retries = waits.clone();
        c.options.max_output = max_output;
        if let Some(rule) = &allow {
            c.settings = c.settings.allow(rule)?;
        }
        Ok(c)
    });
    Crew { make, ..c }
}

fn quick() -> Retries {
    Retries { waits: vec![Duration::from_millis(20); 6], in_turn: 10 }
}

/// Does what its item names: `run COMMAND`.
fn runs(r: &Request, _: usize) -> Result<Reply, ModelError> {
    let told = all(r);
    let command = told.split(":\nrun ").nth(1).and_then(|t| t.lines().next()).unwrap_or("true").to_string();
    Ok(took(100, 10, match replies(r) {
        0 => bash(&command),
        1 => hand_in("ran it"),
        _ => says("ok"),
    }))
}

fn sent(m: &Does) -> String {
    format!("{:?}", m.sent.lock().unwrap().iter().map(|s| &s.2).collect::<Vec<_>>())
}

fn private(t: &T) -> PathBuf {
    let dir = t.dir.path().join("private");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), SECRET).unwrap();
    dir.canonicalize().unwrap()
}

fn told(t: &T) -> Vec<String> {
    t.told.lock().unwrap().iter().map(|(t, _)| t.clone()).collect()
}

// ---- 1. The manager

/// Four results wait at once, and the line to the service is gone for half a second. The crew has three waits for that, of which none was used.
#[tokio::test(flavor = "multi_thread")]
async fn one_short_break_of_the_line_is_one_try_however_many_results_are_looked_at() {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 4"))], Budget::default());
    let since = Arc::new(std::sync::OnceLock::<Instant>::new());
    let begun = since.clone();
    let looks = manager(&["run echo a >> log", "run echo b >> log", "run echo c >> log", "run echo d >> log"], move |r, _| {
        if begun.get_or_init(Instant::now).elapsed() < Duration::from_millis(1_500) { Err(no_line()) } else { Ok(good(r)) }
    });
    // A reply takes a second, so that all four are under way.
    let model = at(&looks, false, |r| if item_of(r).is_some() { secs(1) } else { Duration::ZERO });
    let worker = Does::new(runs);
    let workers = (1..=4).map(|n| cloud(&format!("W{n}"), &worker)).collect();
    let c = t.crew(looks.clone(), worker.clone(), yes());
    let planner = Hand { local: false, service: Some("m".into()), ..Hand::local("Manager", model) };
    let r = ends(&t.engine(Crew { planner, workers, at_once: 4, manager: true, waits: vec![secs(3), secs(5), secs(9)], ..c }), 90).await;
    println!("{:?}", told(&t));
    assert_eq!((r.task.state, r.items), (TaskState::Done, (4, 4)), "{r}");
}

/// The plan drops an item while the manager looks at it for the third time without a clear answer. The item stays as the plan has it.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_was_dropped_during_an_unclear_look_stays_dropped() {
    let t = T::new(&[("Make it", check("true"))], Budget::default());
    let (task, looks) = (t.goals.task(t.id, "planner").unwrap().unwrap(), AtomicUsize::new(0));
    let m = manager(&["run touch made"], move |_, item| {
        // Each look asks twice.
        if looks.fetch_add(1, SeqCst) == 5 {
            task.set(NodeId(item), State::Dropped, "It isn't needed any more").unwrap();
        }
        Ok(says("Hm."))
    });
    let c = t.crew(m.clone(), Does::new(runs), yes());
    let r = ends(&t.engine(Crew { manager: true, ..c }), 60).await;
    let n = t.nodes(Kind::Item).remove(0);
    println!("{:?}", ask(&t.place, "SELECT who || ' ' || what || ' ' || words FROM goal_events WHERE node = 2 ORDER BY id"));
    assert_eq!(n.state, State::Dropped, "{n:?}\n{r}");
}

/// The manager is on this computer and reads a folder that no service may see. It says in its no what stands there. The worker is elsewhere.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_manager_read_does_not_reach_a_worker_that_may_not_see_it() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let dir = private(&t);
    let file = dir.join("notes.txt");
    let m = manager(&["run touch made"], move |r, item| {
        let why = format!("It isn't there, and the notes say {}.", if all(r).contains(SECRET) { SECRET } else { "nothing" });
        Ok(if replies(r) == 0 { one("Read", json!({"file_path": file})) } else { says(&Asked::of(r).answer(&[(item, &why)], false)) })
    });
    // Never does it.
    let worker = Does::new(|r, _| Ok(if matches!(r.messages.last(), Some(Message::Note(_))) { hand_in("ran it") } else { says("ok") }));
    let c = with(t.crew(m.clone(), worker.clone(), yes()), Retries::none(), None, Some(format!("Read(/{}/**)", dir.display())));
    let engine = t.engine(Crew { planner: here("Manager", &m), workers: vec![cloud("There", &worker)], manager: true, ..c });
    let r = ends(&engine, 60).await;
    assert!(sent(&m).contains(SECRET), "the test did not come about\n{}", sent(&m));
    let n = t.nodes(Kind::Item).remove(0);
    println!("{n:?}\n{r}");
    assert!(!sent(&worker).contains(SECRET), "the worker elsewhere got it. The item says that it is only from {:?}: {}", n.folders, n.why);
}

/// The clearance keeps the manager from going on with one item, since it read a folder that isn't cleared. The others have nothing to do with that.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_the_manager_may_not_finish_looking_at_does_not_end_the_goal() {
    let t = T::new(&[("Make both", check("test -f a -a -f b"))], Budget::default());
    let dir = private(&t);
    let file = dir.join("notes.txt");
    let m = manager(&["run touch a", "run touch b"], move |r, _| match () {
        // As the clearance says it.
        () if all(r).contains(SECRET) => Err(ModelError::new(ErrorKind::NotAllowed, "Nothing was sent, since a folder that was read is not cleared for this service.")),
        () if all(r).contains("run touch a") && replies(r) == 0 => Ok(one("Read", json!({"file_path": file}))),
        () => Ok(good(r)),
    });
    let worker = Does::new(runs);
    let c = with(t.crew(m.clone(), worker.clone(), yes()), Retries::none(), None, Some(format!("Read(/{}/**)", dir.display())));
    let r = ends(&t.engine(Crew { planner: cloud("Manager", &m), workers: vec![cloud("There", &worker)], manager: true, ..c }), 60).await;
    let all: Vec<_> = t.nodes(Kind::Item).into_iter().map(|n| (n.text, n.state)).collect();
    println!("{:?}", told(&t));
    assert_eq!(all[1].1, State::Done, "{all:?}\n{r}");
}

/// A worker hands in, and works on before it ends its turn. The manager says yes to what it saw, and what was done after that counts with it.
#[tokio::test(flavor = "multi_thread")]
async fn the_manager_looks_once_the_worker_is_done_and_not_before() {
    let t = T::new(&[("Make it", check("true"))], Budget::default());
    let m = manager(&["make it"], |r, item| Ok(if all(r).contains("rm made") { says(&Asked::of(r).answer(&[(item, "It took the file away again.")], false)) } else { good(r) }));
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("touch made"),
        1 => hand_in("made it"),
        2 => bash("rm made"),
        _ => says("ok"),
    }));
    // Each reply takes its time, as with a real one.
    let worker = at(&worker, false, |_| Duration::from_millis(1_500));
    let c = t.crew(m.clone(), worker, yes());
    let r = ends(&t.engine(Crew { planner: cloud("Manager", &m), manager: true, times_down: 1, ..c }), 60).await;
    let n = t.nodes(Kind::Item).remove(0);
    let events = ask(&t.place, "SELECT who || ' ' || what FROM goal_events WHERE node = 2 ORDER BY id");
    println!("{events:?}\n{:?}", ask(&t.place, "SELECT at::text || ' ' || what FROM goal_events WHERE node = 2 UNION ALL SELECT at::text || ' ' || input FROM goal_calls WHERE NOT by_harness ORDER BY 1"));
    let calls = ask(&t.place, "SELECT input FROM goal_calls WHERE NOT by_harness AND ran ORDER BY id");
    assert!(n.state != State::Done || t.file("made").exists(), "{n:?} counts, but what it made is gone: {calls:?}\n{r}");
}

/// With the lines to the database cut again and again, each item is looked at, and only what got a yes counts.
#[tokio::test(flavor = "multi_thread")]
async fn holds_no_result_is_lost_or_counts_without_a_yes_while_the_lines_break() {
    let t = T::new(&[("Make all", check("test $(ls | grep -c right) = 12"))], small(500, 50_000_000, 600));
    let names: Vec<_> = (0..12).map(|i| format!("make right{i:02}")).collect();
    let project = t.project();
    let of = |told: &str| told.split("make ").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    let m = manager(&names.iter().map(|s| s.as_str()).collect::<Vec<_>>(), move |r, item| {
        let is_there = project.join(of(&all(r))).exists();
        Ok(says(&Asked::of(r).answer(if is_there { &[] } else { std::slice::from_ref(&(0, "")) }, false).replace("\"id\":0", &item.to_string())))
    });
    let worker = Does::slow(Duration::from_millis(100), move |r, _| Ok(match replies(r) {
        0 => bash(&format!("touch {}", of(&all(r)))),
        _ if !all(r).contains("It is made") => hand_in("It is made"),
        _ => says("ok"),
    }));
    let workers = (1..=4).map(|n| cloud(&format!("W{n}"), &worker)).collect();
    let c = t.crew(m.clone(), worker.clone(), yes());
    let engine = t.engine(Crew { planner: cloud("Manager", &m), workers, at_once: 4, manager: true, waits: vec![Duration::from_millis(100); 200], ..c });
    let (work, mut cuts) = (begins(&engine), 0);
    while !work.is_finished() && cuts < 100 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let place = t.place.clone();
        tokio::task::spawn_blocking(move || cut(&place)).await.unwrap();
        cuts += 1;
    }
    let r = work.await.unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (12, 12)), "{cuts} {r}");
    let by = ask(&t.place, "SELECT DISTINCT who FROM goal_events WHERE what = 'done' AND node IN (SELECT id FROM goal_nodes WHERE kind = 'item')");
    let times = ask(&t.place, "SELECT count(*)::text FROM goal_events WHERE what = 'done' AND node IN (SELECT id FROM goal_nodes WHERE kind = 'item')");
    assert!(by == ["manager"] && times == ["12"] && cuts > 3, "{by:?} {times:?} {cuts}");
}

// ---- 2. Orders of models

/// Two workers, one place on this computer, and room in the budget for one request with its reply, not for two. The first keeps the place during a
/// command. Says whether the work came to its end within 45 s, and how it stood then.
async fn one_place_and_little_room(second: impl FnOnce(&Arc<Does>) -> Hand, is_there: impl Fn(&T, &Engine) -> bool) -> (bool, String) {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 2"))], small(30, 47_000, 600));
    let planned = Does::new(|_, n| Ok(took(100, 10, if n == 0 { items(&["run touch began; sleep 5; echo a >> log", "run echo b >> log"]) } else { says("fine") })));
    let does = Does::new(runs);
    let c = with(t.crew(planned.clone(), does.clone(), yes()), quick(), Some(30_000), None);
    let engine = t.engine(Crew { planner: cloud("Planner", &planned), workers: vec![here("Here", &does), second(&does)], at_once: 2, local_at_once: 1, ..c });
    let work = begins(&engine);
    until("the first is at work", || t.file("began").exists()).await;
    until("the second has an item", || is_there(&t, &engine)).await;
    let is_over = is_so(secs(45), || work.is_finished()).await;
    let log = std::fs::read_to_string(t.file("log")).unwrap_or_default();
    let how = format!("{:?}\nlog {log:?}, models here were asked {} times, used {:?}", engine.workers(), does.count(), t.report().task.used);
    engine.stop();
    let _ = tokio::time::timeout(secs(20), work).await;
    (is_over, how)
}

/// The model of the second is down, so the one here takes over. It waits for the place that the first has, and the first waits for room in the budget,
/// which is held for the request that waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_takes_over_and_a_worker_here_do_not_wait_for_each_other() {
    let second = |does: &_| Hand { then: vec![here("Here too", does)], ..cloud("There", &down()) };
    let (is_over, how) = one_place_and_little_room(second, |t, _| t.told("Requests now go to") == 1).await;
    assert!(is_over, "45 s later: {how}");
}

/// The same with a second worker that is here from the beginning.
#[tokio::test(flavor = "multi_thread")]
async fn holds_two_workers_here_with_one_place_and_little_room_come_to_an_end() {
    let (is_over, how) = one_place_and_little_room(|does| here("Here too", does), |_, _| true).await;
    assert!(is_over, "45 s later: {how}");
}

/// The user pauses a worker that waits for a place on this computer. It begins nothing until they let it go on.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_paused_while_the_model_that_takes_over_waits_for_a_place_asks_nothing() {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 2"))], Budget::default());
    let planned = Does::new(|_, n| Ok(if n == 0 { items(&["run touch began; sleep 5; echo a >> log", "run echo b >> log"]) } else { says("fine") }));
    let (first, second) = (Does::new(runs), Does::new(runs));
    let c = with(t.crew(planned.clone(), first.clone(), yes()), quick(), None, None);
    let workers = vec![here("Here", &first), Hand { then: vec![here("Here too", &second)], ..cloud("There", &down()) }];
    let engine = t.engine(Crew { planner: cloud("Planner", &planned), workers, at_once: 2, local_at_once: 1, ..c });
    let work = begins(&engine);
    until("the first is at work", || t.file("began").exists()).await;
    until("the second is taken over for", || t.told("Requests now go to") == 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!((engine.pause_worker(2).unwrap().state, second.count()), (WorkerState::Paused, 0));
    until("the first is done", || t.nodes(Kind::Item)[0].state == State::Done).await;
    tokio::time::sleep(secs(3)).await;
    let asked = second.count();
    println!("{:?}", engine.workers());
    engine.resume_worker(2).unwrap();
    let r = tokio::time::timeout(secs(40), work).await.unwrap().unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    assert_eq!(asked, 0, "requests of a paused worker");
}

/// The first fails, then the second, then the first again. What the user heard last has to be who is asked now.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_hears_each_change_also_if_it_is_like_one_before() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let first = Does::new(|r, n| if n == 1 { runs(r, n) } else { Err(no_line()) });
    let second = Does::new(|r, n| if n == 0 { Err(no_line()) } else { runs(r, n) });
    let planned = Does::new(plans(&["run touch made"]));
    let c = with(t.crew(planned, first.clone(), yes()), quick(), None, None);
    let r = ends(&t.engine(Crew { workers: vec![Hand { then: vec![cloud("second", &second)], ..cloud("first", &first) }], ..c }), 60).await;
    let all: Vec<_> = told(&t).into_iter().filter(|t| t.starts_with("Requests now go to")).collect();
    // The first had the command, and the second all after it.
    assert_eq!((r.task.state, first.count(), second.count()), (TaskState::Done, 3, 3), "the test did not come about: {all:?}\n{r}");
    assert!(all.last().unwrap().starts_with("Requests now go to there at second.example"), "the last one that had requests is the second, but the user heard: {all:#?}");
}

/// The first asks for 61 s, so the second takes over, and the user hears it. Later the first is asked again, by a worker that begins anew.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_hears_that_it_went_back_to_the_first() {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 4"))], small(60, 5_000_000, 600));
    let first = Does::new(|r, n| if n == 0 { Err(ModelError { retry_after: Some(secs(61)), unread: true, ..ModelError::new(ErrorKind::RateLimit, "slow down") }) } else { runs(r, n) });
    let (second, plain) = (Does::new(runs), Does::new(runs));
    let planned = Does::new(|r, n| Ok(match n {
        0 => items(&["run sleep 65; echo a >> log", "run echo b >> log"]),
        // Once the long one is done.
        _ if all(r).contains("#2 (item) done") && !all(r).contains("echo c") && replies(r) == 0 => items(&["run echo c >> log", "run echo d >> log"]),
        _ => says("fine"),
    }));
    let c = with(t.crew(planned.clone(), plain.clone(), yes()), quick(), None, None);
    let workers = vec![cloud("Plain", &plain), Hand { then: vec![cloud("second", &second)], ..cloud("first", &first) }];
    let r = ends(&t.engine(Crew { planner: cloud("Planner", &planned), workers, at_once: 2, ..c }), 150).await;
    let all: Vec<_> = told(&t).into_iter().filter(|t| t.starts_with("Requests now go to")).collect();
    assert!(r.task.state == TaskState::Done && first.count() > 1 && second.count() == 3, "the test did not come about: {} {} {all:?}\n{r}", first.count(), second.count());
    assert!(all.last().unwrap().starts_with("Requests now go to there at first.example"), "the first is asked again, but the user heard only: {all:#?}");
}

/// The manager on this computer fails once, and one elsewhere takes over for the plan. Then a result comes that rests on a folder which that one may
/// not see. The first is well again, and may see it.
#[tokio::test(flavor = "multi_thread")]
async fn a_result_is_not_given_up_since_the_manager_who_may_see_it_failed_once() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let file = private(&t).join("notes.txt");
    let inner = manager(&["read the notes"], |r, _| Ok(good(r)));
    let own = Does::new(move |r, n| if n == 0 { Err(no_line()) } else if item_of(r).is_some() { Ok(good(r)) } else { Ok(says("fine")) });
    let worker = Does::new(move |r, _| Ok(match replies(r) {
        0 => one("Read", json!({"file_path": file})),
        1 => bash("touch made"),
        2 => hand_in("read them"),
        _ => says("ok"),
    }));
    let c = with(t.crew(own.clone(), worker.clone(), yes()), quick(), None, None);
    let planner = Hand { then: vec![cloud("Cloud", &inner)], ..here("Manager", &own) };
    let r = ends(&t.engine(Crew { planner, workers: vec![here("Worker", &worker)], manager: true, ..c }), 60).await;
    assert!(!sent(&inner).contains(SECRET));
    let n = t.nodes(Kind::Item).remove(0);
    println!("{:#?}", told(&t));
    assert_eq!(n.state, State::Done, "{n:?}\n{r}");
}

/// The same for workers: the only one is here, with one elsewhere to take over. It fails once. Then an item comes from a folder that isn't cleared.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_is_not_given_up_since_the_worker_who_may_do_it_failed_once() {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 2"))], Budget::default());
    let add = |by: &str, text: &str, folders| t.task().add(&NewNode { folders, ..node(by, Kind::Item, text) }).unwrap();
    add("a", "run echo a >> log", vec![]);
    let second = add("b", "run echo b >> log", vec![private(&t)]);
    let own = Does::new(|r, n| if n == 0 { Err(no_line()) } else { runs(r, n) });
    let there = Does::new(runs);
    let c = with(t.crew(Does::new(|_, _| Ok(says("fine"))), own.clone(), yes()), quick(), None, None);
    let r = ends(&t.engine(Crew { workers: vec![Hand { then: vec![cloud("Cloud", &there)], ..here("Worker", &own) }], ..c }), 60).await;
    assert!(!sent(&there).contains("echo b"));
    let n = t.task().view().node(second).unwrap().unwrap();
    println!("{:#?}", told(&t));
    assert_eq!(n.state, State::Done, "{n:?}\n{r}");
}

/// The first of the order is elsewhere and rests, so a private item goes to the one here. While that waits for its place, another worker gets an
/// answer from the first, which counts as well again.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_that_only_the_model_here_may_see_does_not_go_to_the_first_that_is_well_again() {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 3"))], small(60, 5_000_000, 600));
    let dir = private(&t);
    let planned = Does::new(|_, n| Ok(if n == 0 { items(&["run echo slow >> log", "run touch began; sleep 9; echo b >> log"]) } else { says("fine") }));
    // One reply takes 6 s, and beside it the line is gone once.
    let first = Does::new(|r, n| if all(r).contains("touch began") { Err(no_line()) } else { runs(r, n) });
    let time = |r: &Request| if all(r).contains("echo slow") && replies(r) == 0 { secs(6) } else { Duration::from_millis(500) };
    let first_model = Hand { local: false, service: Some("first.example".into()), ..Hand::local("first", at(&first, false, time)) };
    let own = Does::new(runs);
    let c = with(t.crew(planned.clone(), own.clone(), yes()), quick(), None, None);
    let workers = vec![Hand { then: vec![here("Here", &own)], ..first_model }];
    let engine = t.engine(Crew { planner: cloud("Planner", &planned), workers, at_once: 3, local_at_once: 1, ..c });
    let work = begins(&engine);
    until("the one here took over", || t.file("began").exists()).await;
    t.task().add(&NewNode { folders: vec![dir], ..node("p", Kind::Item, &format!("run echo {SECRET} >> log")) }).unwrap();
    let r = tokio::time::timeout(secs(60), work).await.unwrap().unwrap();
    println!("{:#?}\n{r}", told(&t));
    assert!(!sent(&first).contains(SECRET), "the first, elsewhere, got the text of the private item");
}

const CHEAP: Price = Price { input: 1_000_000, cached: 1_000_000, output: 1_000_000 };
const DEAR: Price = Price { input: 3_000_000, cached: 3_000_000, output: 3_000_000 };

/// As a program does it.
#[derive(Clone)]
struct Purse(misan_plugin_budget::Budget, String, Price, &'static str);

impl Purse {
    fn new(t: &T, limit: Dollars) -> Purse {
        let budget = misan_plugin_budget::Budget::open(&Database::open(t.place.clone()).unwrap(), t.dir.path(), misan_plugin_budget::Budget::DEFAULT, 0).unwrap();
        let goal = format!("goal {}", t.id);
        budget.limit_for(&goal, limit).unwrap();
        Purse(budget, goal, CHEAP, "cheap")
    }
    fn now(&self) -> Purpose {
        self.0.purpose(&self.1).unwrap().unwrap()
    }
}

impl Money for Purse {
    fn around(&self, model: Arc<dyn Model>) -> (Arc<dyn Model>, Option<Arc<dyn Plugin>>) {
        let paid = Arc::new(Paid::new(self.3, "s", model, self.0.clone(), self.2).replies(1_000).for_purpose(&self.1));
        (paid.clone(), Some(paid))
    }
    fn is_used_up(&self) -> bool {
        self.now().ran_out
    }
    fn say(&self) -> String {
        self.now().to_string()
    }
}

/// Two that cost money, each with its price: each draws with its own from the same goal.
#[tokio::test(flavor = "multi_thread")]
async fn holds_each_model_of_an_order_draws_with_its_own_price() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let cheap = Purse::new(&t, Dollars::dollars(5));
    let dear = Purse(cheap.0.clone(), cheap.1.clone(), DEAR, "dear");
    // An error of which nobody knows whether it cost something would count as the most that it can cost.
    let first = Does::new(|r, n| if n == 0 { runs(r, n) } else { Err(ModelError::new(ErrorKind::Credit, "no credit")) });
    let second = Does::new(runs);
    let c = with(t.crew(Does::new(plans(&["run touch made"])), first.clone(), yes()), quick(), None, None);
    let pays = |h: Hand, p: &Purse| Hand { paid: true, money: Some(Arc::new(p.clone())), ..h };
    let worker = Hand { then: vec![pays(cloud("dear", &second), &dear)], ..pays(cloud("cheap", &first), &cheap) };
    let r = ends(&t.engine(Crew { workers: vec![worker], money: Some(Arc::new(cheap.clone())), ..c }), 60).await;
    let now = cheap.now();
    assert_eq!((r.task.state, second.count()), (TaskState::Done, 2), "{r}");
    assert_eq!(now.spent(), Dollars::micros(110 + 2 * 330), "{now:?}");
}

/// The first is down, and the money doesn't suffice for the second. The goal ends as out of budget and says so, and the third is not asked.
#[tokio::test(flavor = "multi_thread")]
async fn holds_a_goal_whose_money_is_too_little_for_the_one_that_takes_over_ends_for_that() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let purse = Purse::new(&t, Dollars::micros(2_000));
    let (second, third) = (Does::new(runs), Does::new(runs));
    let c = with(t.crew(Does::new(plans(&["run touch made"])), second.clone(), yes()), quick(), None, None);
    let worker = Hand { then: vec![Hand { paid: true, ..cloud("second", &second) }, here("third", &third)], ..cloud("first", &down()) };
    let r = ends(&t.engine(Crew { workers: vec![worker], money: Some(Arc::new(purse.clone())), ..c }), 60).await;
    assert_eq!((second.count(), third.count()), (0, 0), "{r}");
    assert_eq!(r.task.state, TaskState::OutOfBudget, "{r}\n{:?}", told(&t));
}

/// The user pauses the goal while the manager looks at a result. It is looked at again later, and counts then.
#[tokio::test(flavor = "multi_thread")]
async fn holds_a_pause_during_a_look_counts_nothing_and_loses_nothing() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let (looks, begun) = (AtomicUsize::new(0), Arc::new(AtomicBool::new(false)));
    let is = begun.clone();
    let m = manager(&["run touch made"], move |r, _| {
        looks.fetch_add(1, SeqCst);
        Ok(good(r))
    });
    let model = at(&m, false, move |r| if item_of(r).is_some() && !is.swap(true, SeqCst) { secs(5) } else { Duration::ZERO });
    let crew = || Crew { planner: Hand { local: false, service: Some("m".into()), ..Hand::local("Manager", model.clone()) }, manager: true, ..t.crew(m.clone(), Does::new(runs), yes()) };
    let engine = t.engine(crew());
    let work = begins(&engine);
    until("it looks", || begun.load(SeqCst)).await;
    engine.pause();
    let r = work.await.unwrap();
    assert_eq!((r.task.state, t.nodes(Kind::Item)[0].state), (TaskState::Paused, State::Reported), "{r}");
    drop(engine);
    t.task().go_on().unwrap();
    let r = ends(&t.engine(crew()), 60).await;
    assert_eq!((r.task.state, r.items), (TaskState::Done, (1, 1)), "{r}");
}
