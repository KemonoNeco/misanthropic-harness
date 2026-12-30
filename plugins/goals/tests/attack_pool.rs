//! Attacks on the pool of workers. Each test says what was promised, and fails where that isn't so.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};
use working::*;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn yes() -> Arc<User> {
    User::new(Answer::Yes)
}

fn plan(items: &[&str]) -> Arc<Does> {
    let all: Vec<_> = items.iter().map(|t| ("GoalPlan", json!({"action": "item", "text": t}))).collect();
    Does::new(move |_, n| Ok(if n == 0 { calls(&all) } else { says("fine") }))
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

async fn ended(work: tokio::task::JoinHandle<Report>, within: u64, what: &str) -> Report {
    tokio::time::timeout(secs(within), work).await.unwrap_or_else(|_| panic!("after {within} s it still did not end: {what}")).unwrap()
}

fn elsewhere(name: &str, model: Arc<dyn Model>) -> Hand {
    Hand { local: false, service: Some(name.into()), ..Hand::local(name, model) }
}

fn lines(t: &T) -> Vec<String> {
    let mut all: Vec<_> = std::fs::read_to_string(t.file("log")).unwrap_or_default().lines().map(String::from).collect();
    all.sort();
    all
}

fn runs(r: &Request, _: usize) -> Result<Reply, ModelError> {
    let told = all(r);
    let command = told.split(":\nrun ").nth(1).and_then(|t| t.lines().next()).unwrap_or("true").to_string();
    Ok(match replies(r) {
        0 => bash(&command),
        1 => hand_in("ran it"),
        _ => says("ok"),
    })
}

fn allows(c: &Crew, rule: &'static str) -> Make {
    let make = c.make.clone();
    Arc::new(move |m| {
        let mut c = make(m)?;
        c.settings = c.settings.allow(rule)?;
        Ok(c)
    })
}

fn done(t: &T) -> usize {
    t.nodes(Kind::Item).iter().filter(|n| n.state == State::Done).count()
}

/// How many requests are under way now, and the most that were.
#[derive(Default)]
struct Gauge(AtomicUsize, AtomicUsize);

struct Out<'a>(&'a Gauge);
impl Drop for Out<'_> {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, SeqCst);
    }
}

type Time = dyn Fn(&Request) -> Duration + Send + Sync;

/// A model on this computer that needs its time, and counts who is asked at once.
struct Card(Arc<Does>, Arc<Gauge>, Box<Time>);

fn card(gauge: &Arc<Gauge>, time: impl Fn(&Request) -> Duration + Send + Sync + 'static, does: Arc<Does>) -> Arc<Card> {
    Arc::new(Card(does, gauge.clone(), Box::new(time)))
}

impl Model for Card {
    fn name(&self) -> &str {
        "card"
    }
    fn is_local(&self) -> bool {
        true
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            let now = self.1.0.fetch_add(1, SeqCst) + 1;
            self.1.1.fetch_max(now, SeqCst);
            let _out = Out(&self.1);
            tokio::time::sleep((self.2)(&r)).await;
            self.0.reply(r, heard).await
        })
    }
}

fn helper(what: &str, background: bool) -> (&'static str, serde_json::Value) {
    ("Agent", json!({"description": "help", "prompt": format!("helper: {what}"), "run_in_background": background}))
}

/// Answers all but what has `dangerous` in it, which waits.
struct Late(AtomicBool, AtomicUsize);

impl Approver for Late {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            if q.input.to_string().contains("dangerous") {
                self.1.fetch_add(1, SeqCst);
                while !self.0.load(SeqCst) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
            Answer::Yes
        })
    }
}

fn late() -> Arc<Late> {
    Arc::new(Late(AtomicBool::new(false), AtomicUsize::new(0)))
}

// ---- 1. A worker that is paused before it has a session

/// The user pauses a worker while its session is being made, and then ends the goal.
#[tokio::test(flavor = "multi_thread")]
async fn the_goal_can_be_stopped_while_a_worker_is_paused_that_has_no_session_yet() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let c = t.crew(plan(&["run touch made"]), Does::new(runs), yes());
    let (make, n, making) = (c.make.clone(), AtomicUsize::new(0), Arc::new(AtomicBool::new(false)));
    let is = making.clone();
    // The first is for the planner, the second for the worker.
    let make: Make = Arc::new(move |m| {
        if n.fetch_add(1, SeqCst) == 1 {
            is.store(true, SeqCst);
            std::thread::sleep(secs(1));
        }
        make(m)
    });
    let engine = t.engine(Crew { make, ..c });
    let work = begins(&engine);
    until("the session is made", || making.load(SeqCst)).await;
    engine.pause_worker(1).unwrap();
    tokio::time::sleep(secs(3)).await;
    println!("{:?}", engine.workers());
    engine.stop();
    let r = ended(work, 15, "Engine::stop with a paused worker").await;
    assert_eq!(r.task.state, TaskState::Stopped, "{r}");
}

// ---- 2. Places on this computer

/// A worker with two helpers at once, and one place.
#[tokio::test(flavor = "multi_thread")]
async fn helpers_of_one_worker_ask_no_more_models_at_once_than_there_are_places() {
    let t = T::new(&[("Make it", check("true"))], Budget::default());
    let gauge = Arc::default();
    let does = Does::new(|r, _| Ok(match replies(r) {
        _ if all(r).contains("helper: ") && !all(r).contains("Your item") => says("counted"),
        0 => calls(&[helper("a", false), helper("b", false), helper("c", false)]),
        1 => hand_in("made it"),
        _ => says("ok"),
    }));
    let c = t.crew(plan(&["ask helpers"]), card(&gauge, |_| Duration::from_millis(500), does), yes());
    let engine = t.engine(Crew { local_at_once: 1, ..c });
    let r = ended(begins(&engine), 60, "the work").await;
    assert_eq!(gauge.1.load(SeqCst), 1, "requests to models on this computer at once, with local_at_once 1. {r}");
}

/// A worker is paused while its helper in the background still gets a reply. Its place goes to another one, though the card is in use.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_gives_no_place_away_that_a_helper_still_uses() {
    let t = T::new(&[("Make all", check("test -f other"))], Budget::default());
    let gauge = Arc::default();
    let is_helper = |r: &Request| all(r).contains("helper: ") && !all(r).contains("Your item");
    let does = Does::new(move |r, n| if is_helper(r) { Ok(says("counted")) } else if all(r).contains(":\nwith help") {
        Ok(match replies(r) {
            // In one reply, so that the main agent asks nothing beside its helper before the pause.
            0 => calls(&[helper("a", true), ("Bash", json!({"command": "touch began; sleep 3"}))]),
            1 => hand_in("made it"),
            _ => says("ok"),
        })
    } else { runs(r, n) });
    let model = card(&gauge, move |r| if is_helper(r) { secs(12) } else { Duration::from_millis(300) }, does);
    let c = t.crew(plan(&["with help", "run touch other"]), model.clone(), yes());
    let workers = vec![Hand::local("One", model.clone()), Hand::local("Two", model)];
    let engine = t.engine(Crew { workers, at_once: 2, local_at_once: 1, ..c });
    let work = begins(&engine);
    until("the helper is asked", || t.file("began").exists()).await;
    let before = gauge.1.load(SeqCst);
    engine.pause_worker(1).unwrap();
    is_so(secs(10), || t.file("other").exists()).await;
    let after = gauge.1.load(SeqCst);
    println!("{:?}", engine.workers());
    engine.resume_worker(1).unwrap();
    ended(work, 60, "the work").await;
    println!("before the pause at most {before} at once");
    assert_eq!(after, 1, "requests at once with local_at_once 1");
}

/// The main agent of a worker asks the user, and its helper works on past the 10 s. Then it holds the place as long as the user is away.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_gives_the_place_to_others_also_if_a_helper_worked_beside_it() {
    let t = T::new(&[("Make all", check("test -f other"))], Budget::default());
    let gauge = Arc::default();
    let is_helper = |r: &Request| all(r).contains("helper: ") && !all(r).contains("Your item");
    let does = Does::new(move |r, n| if is_helper(r) {
        // Requests until about 13 s after the question.
        Ok(if replies(r) < 13 { one("Glob", json!({"pattern": format!("x{}", replies(r))})) } else { says("counted") })
    } else if all(r).contains(":\nwith help") {
        Ok(match replies(r) {
            0 => calls(&[helper("a", true)]),
            1 => bash("touch dangerous"),
            2 => hand_in("made it"),
            _ => says("ok"),
        })
    } else { runs(r, n) });
    let model = card(&gauge, move |r| if is_helper(r) { secs(1) } else { Duration::from_millis(100) }, does);
    let user = late();
    let c = t.crew(plan(&["with help"]), model.clone(), user.clone());
    let workers = vec![Hand::local("One", model.clone()), Hand::local("Two", model)];
    // The other one has nothing to ask.
    let make = allows(&c, "Bash(touch other)");
    let engine = t.engine(Crew { make, workers, at_once: 2, local_at_once: 1, ..c });
    let work = begins(&engine);
    until("it asks", || user.1.load(SeqCst) == 1).await;
    // Work for the other one comes while the helper still asks its model, after the 10 s.
    tokio::time::sleep(secs(12)).await;
    assert!(gauge.0.load(SeqCst) == 1, "the helper is at work");
    t.task().add(&node("new", Kind::Item, "run touch other")).unwrap();
    let is_done = is_so(secs(33), || done(&t) == 1).await;
    println!("45 s after the question: {:?}, requests now {}", engine.workers(), gauge.0.load(SeqCst));
    user.0.store(true, SeqCst);
    ended(work, 60, "the work").await;
    assert!(is_done, "the item of the other worker was not done, though the question waited for 45 s");
}

// ---- 3. Stop and pause that get lost

/// The user stops a worker between two of its turns, while the database takes a moment.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_between_two_turns_of_a_worker_counts() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let place = t.place.clone();
    let spoke = Arc::new(AtomicBool::new(false));
    let is = spoke.clone();
    let worker = Does::new(move |r, _| Ok(match replies(r) {
        0 => {
            // Something else has the tables for 4 seconds, such as a cleaning of the database.
            let (place, is) = (place.clone(), is.clone());
            std::thread::spawn(move || misan_database::testing::beside(&place, "BEGIN; LOCK TABLE goal_nodes IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(4); COMMIT"));
            std::thread::sleep(Duration::from_millis(700));
            is.store(true, SeqCst);
            says("I looked.")
        }
        1 => bash("sleep 8; touch made"),
        2 => hand_in("made it"),
        _ => says("ok"),
    }));
    let engine = t.engine(t.crew(plan(&["make it"]), worker.clone(), yes()));
    let work = begins(&engine);
    until("it spoke", || spoke.load(SeqCst)).await;
    tokio::time::sleep(secs(1)).await;
    let asked = worker.count();
    let i = engine.stop_worker(1).unwrap();
    assert_eq!(i.state, WorkerState::Stopped);
    let is_gone = is_so(secs(9), || engine.workers()[0].item.is_none()).await;
    println!("9 s after the stop: {:?}, asked {} times since", engine.workers(), worker.count() - asked);
    let since = worker.count() - asked;
    engine.stop();
    ended(work, 30, "the work").await;
    assert!(is_gone && since == 0, "requests after the stop: {since}, gone after 9 s: {is_gone}");
}

/// A worker waits for room in the budget, since another one's request holds it. It is paused meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_paused_while_it_waits_for_room_in_the_budget_asks_nothing() {
    // Room for one request with its reply, not for two.
    let t = T::new(&[("Make all", check("true"))], small(30, 47_000, 600));
    let gauge: Arc<Gauge> = Arc::default();
    let c = t.crew(plan(&["run true", "run true"]), Does::new(runs), yes());
    let first = Does::slow(secs(6), runs);
    let second = Does::slow(secs(6), runs);
    let make = c.make.clone();
    let make: Make = Arc::new(move |m| {
        let mut c = make(m)?;
        c.options.max_output = Some(30_000);
        Ok(c)
    });
    let workers = vec![elsewhere("One", first.clone()), elsewhere("Two", second.clone())];
    let engine = t.engine(Crew { make, workers, at_once: 2, ..c });
    let work = begins(&engine);
    let _ = is_so(secs(20), || first.count() + second.count() > 0).await;
    println!("{} {} {:?} {:?}", first.count(), second.count(), t.report().task.used, t.told.lock().unwrap());
    until("one is asked", || first.count() + second.count() == 1).await;
    until("both have an item", || engine.workers().iter().all(|w| w.item.is_some())).await;
    tokio::time::sleep(secs(2)).await;
    let (n, waits) = if first.count() == 0 { (1, first.clone()) } else { (2, second.clone()) };
    assert_eq!(first.count() + second.count(), 1, "the other one waits for room");
    engine.pause_worker(n).unwrap();
    let is_asked = is_so(secs(20), || waits.count() > 0).await;
    println!("{:?} {gauge}", engine.workers(), gauge = gauge.1.load(SeqCst));
    engine.stop();
    ended(work, 30, "the work").await;
    assert!(!is_asked, "a request of the paused worker went out after the pause");
}

// ---- 4. The budget goes by while nothing happens

/// The only worker that may do the item is stopped, and the other one may not. Nobody works.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_used_up_and_the_user_hears_it_if_the_only_worker_for_an_item_is_stopped() {
    let t = T::new(&[("Make it", check("test -f made"))], small(30, 2_000_000, 600));
    let private = t.dir.path().join("private");
    std::fs::create_dir(&private).unwrap();
    t.task().add(&NewNode { folders: vec![private], ..node("b", Kind::Item, "run touch made") }).unwrap();
    let here = card(&Arc::default(), |_| Duration::ZERO, Does::new(runs));
    let c = t.crew(Does::new(|_, _| Ok(says("fine"))), Does::new(runs), yes());
    let engine = t.engine(Crew { workers: vec![Hand::local("Here", here), elsewhere("There", Does::new(runs))], at_once: 2, ..c });
    engine.stop_worker(1).unwrap();
    let work = begins(&engine);
    tokio::time::sleep(secs(6)).await;
    let before = t.report().task.used.time;
    tokio::time::sleep(secs(15)).await;
    let after = t.report().task.used.time;
    let told = t.told("no worker goes on without you");
    println!("{:?}\n{:?}\n{:?}", engine.workers(), t.told.lock().unwrap(), t.nodes(Kind::Item));
    engine.stop();
    ended(work, 30, "the work").await;
    assert!(after < before + secs(3) && told == 1, "in 15 s in which nobody worked, the time went from {before:?} to {after:?}, and the user was told {told} times");
}

/// One worker is paused with its item, and the other has nothing to do. The planner is asked again and again until the rounds are used up.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_worker_does_not_let_the_planner_use_up_the_budget() {
    let t = T::new(&[("Make it", check("test -f end"))], small(8, 2_000_000, 600));
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("touch began; sleep 1"),
        1 => bash("touch end"),
        2 => hand_in("made it"),
        _ => says("ok"),
    }));
    let planner = plan(&["the item"]);
    let c = t.crew(planner.clone(), worker, yes());
    let workers = vec![elsewhere("One", Does::new(|r, n| runs(r, n))), elsewhere("Two", Does::new(runs))];
    let one_and_two = |w: Arc<dyn Model>| vec![elsewhere("One", w.clone()), Hand { model: w, ..workers[1].clone() }];
    let w = c.workers[0].model.clone();
    // Quiet is 10 minutes otherwise, so these 8 rounds stand for a bit more than an hour.
    let engine = t.engine(Crew { workers: one_and_two(w), at_once: 2, quiet: secs(1), ..c });
    let work = begins(&engine);
    until("it began", || t.file("began").exists()).await;
    let n = engine.workers().iter().find(|w| w.item.is_some()).unwrap().number;
    engine.pause_worker(n).unwrap();
    let asked = planner.count();
    let is_used = is_so(secs(20), || t.report().task.used.rounds >= 8).await;
    let rounds = planner.count() - asked;
    println!("{:?}, rounds {:?}", engine.workers(), t.report().task.used);
    engine.resume_worker(n).unwrap();
    let r = ended(work, 40, "the work").await;
    assert!(!is_used, "all rounds were used up by {rounds} requests to the planner while the only item was paused. {r}");
}

/// The only worker asks the user, who is away for some hours. Nothing changes meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_waits_does_not_let_the_planner_use_up_the_budget() {
    let t = T::new(&[("Make it", check("test -f dangerous"))], small(8, 2_000_000, 600));
    let (planner, user) = (plan(&["run touch dangerous"]), late());
    let c = t.crew(planner.clone(), Does::new(runs), user.clone());
    let engine = t.engine(Crew { quiet: secs(1), ..c });
    let work = begins(&engine);
    until("it asks", || user.1.load(SeqCst) == 1).await;
    let asked = planner.count();
    let is_used = is_so(secs(20), || t.report().task.used.rounds >= 8).await;
    let rounds = planner.count() - asked;
    user.0.store(true, SeqCst);
    let r = ended(work, 40, "the work").await;
    assert!(!is_used, "all rounds were used up by {rounds} requests to the planner while the question waited. {r}");
}

/// All models are away. Nobody works while the program waits to ask them again.
#[tokio::test(flavor = "multi_thread")]
async fn no_time_is_used_up_while_every_model_rests() {
    let t = T::new(&[("Make it", check("test -f made"))], small(30, 2_000_000, 12));
    let away = Arc::new(AtomicBool::new(true));
    let is = away.clone();
    let worker = Does::new(move |r, n| if is.load(SeqCst) { Err(ModelError { unread: true, ..ModelError::new(ErrorKind::Connection, "no line") }) } else { runs(r, n) });
    let c = t.crew(plan(&["run touch made"]), worker.clone(), yes());
    let engine = t.engine(Crew { waits: vec![secs(25)], ..c });
    let work = begins(&engine);
    until("it was asked", || worker.count() == 1).await;
    away.store(false, SeqCst);
    let r = ended(work, 60, "the work").await;
    assert_eq!(r.task.state, TaskState::Done, "{r}");
}

// ---- 5. Models that can't be asked

fn never() -> Arc<Does> {
    Does::new(|_, _| Err(ModelError::new(ErrorKind::NotAllowed, "this folder is private")))
}

/// The service of the only worker says no to each item.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_ends_if_the_only_worker_may_do_no_item() {
    let t = T::new(&[("Make it", check("test -f made"))], small(60, 2_000_000, 600));
    let worker = never();
    let c = t.crew(plan(&["run a", "run b", "run c", "run d", "run e"]), worker.clone(), yes());
    let engine = t.engine(c);
    let work = begins(&engine);
    let r = tokio::time::timeout(secs(25), work).await;
    println!("{:?}\n{:?}", engine.workers(), t.told.lock().unwrap());
    println!("{:?}", t.nodes(Kind::Item).iter().map(|n| (n.state, n.why.clone())).collect::<Vec<_>>());
    assert!(r.is_ok(), "after 25 s it neither ended nor went on, with {} requests to the worker", worker.count());
}

/// One of two workers gets no more items since its service said no to three. The user should hear that it is out, as with any other reason.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_hears_that_a_worker_gets_no_more_items() {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 6"))], small(60, 2_000_000, 600));
    let items: Vec<_> = (0..6).map(|i| format!("run sleep 0.5; echo {i} >> log")).collect();
    let c = t.crew(plan(&items.iter().map(|s| s.as_str()).collect::<Vec<_>>()), Does::new(runs), yes());
    let engine = t.engine(Crew { workers: vec![elsewhere("No", never()), elsewhere("Yes", Does::new(runs))], at_once: 2, ..c });
    let r = ended(begins(&engine), 60, "the work").await;
    let told = t.told.lock().unwrap().clone();
    println!("{}\n{r}\n{told:#?}", engine.workers()[0]);
    assert!(matches!(engine.workers()[0].state, WorkerState::Rests(_, None)));
    assert!(told.iter().any(|(t, _)| t.contains("gets no more items")), "nobody told the user");
}

/// Two posts share a hand. The model goes away while one of them runs the calls of its last reply.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_is_away_is_told_once_and_left_alone_with_two_posts_on_one_hand() {
    let t = T::new(&[("Make all", check("test -f never"))], small(60, 2_000_000, 600));
    let away = || Err(ModelError { unread: true, ..ModelError::new(ErrorKind::Connection, "no line") });
    let worker = Does::new(move |r, _| if all(r).contains(":\nfirst") && replies(r) == 0 {
        Ok(calls(&[("Bash", json!({"command": "sleep 3"})), ("GoalDone", json!({"text": "made it"}))]))
    } else { away() });
    let c = t.crew(plan(&["first", "second"]), worker.clone(), yes());
    let engine = t.engine(Crew { at_once: 2, local_at_once: 2, waits: vec![secs(600)], ..c });
    let work = begins(&engine);
    tokio::time::sleep(secs(12)).await;
    let (told, asked) = (t.told("can't be asked"), worker.count());
    println!("{:?}\n{:#?}", engine.workers(), t.told.lock().unwrap());
    engine.stop();
    ended(work, 30, "the work").await;
    // The first reply, the one that failed, and the one after the item was handed in.
    assert_eq!((told, asked), (1, 3), "how often the user heard of it, and requests, though it rests for 10 minutes");
}

// ---- 6. How many work at once

/// With one at once, another one takes over while the first is paused. Once the user lets that go on it does so at once, since they said so.
#[tokio::test(flavor = "multi_thread")]
async fn who_goes_on_after_a_pause_need_not_wait_for_the_one_that_took_over() {
    let t = T::new(&[("Make all", check("test $(grep -c end log) = 2"))], Budget::default());
    let work_on = |c: &str| format!("run echo {c} begins >> log; sleep 4; echo {c} end >> log");
    let c = t.crew(plan(&[&work_on("a"), &work_on("b")]), Does::new(runs), yes());
    let engine = t.engine(Crew { workers: vec![elsewhere("One", Does::new(runs)), elsewhere("Two", Does::new(runs))], at_once: 1, ..c });
    let work = begins(&engine);
    until("a began", || lines(&t).contains(&"a begins".into())).await;
    let n = engine.workers().iter().find(|w| w.item.is_some()).unwrap().number;
    engine.pause_worker(n).unwrap();
    until("b began", || lines(&t).contains(&"b begins".into())).await;
    engine.resume_worker(n).unwrap();
    assert_eq!(engine.workers().iter().filter(|w| w.state == WorkerState::Works).count(), 2);
    ended(work, 60, "the work").await;
}

/// With at_once 1 and two workers, a question of one stops only its own item. A second question has to wait for the first, so the other one asks nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_stops_no_other_item_with_one_at_once() {
    let t = T::new(&[("Make all", check("test -f other"))], Budget::default());
    let user = late();
    let c = t.crew(plan(&["run touch dangerous", "run touch other"]), Does::new(runs), user.clone());
    let make = c.make.clone();
    let make: Make = Arc::new(move |m| {
        let mut c = make(m)?;
        c.settings = c.settings.allow("Bash(touch other)")?;
        Ok(c)
    });
    let engine = t.engine(Crew { make, workers: vec![elsewhere("One", Does::new(runs)), elsewhere("Two", Does::new(runs))], at_once: 1, ..c });
    let work = begins(&engine);
    until("it asks", || user.1.load(SeqCst) == 1).await;
    let is_done = is_so(secs(25), || t.file("other").exists()).await;
    user.0.store(true, SeqCst);
    ended(work, 60, "the work").await;
    assert!(is_done, "for 25 s the item of nobody waited, with a free worker");
}

/// The model of a worker elsewhere has its calls reviewed by one on this computer. After the first review nothing here works any more, but the
/// place stays taken until the item of that worker is over.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_elsewhere_keeps_no_place_here_after_a_short_review() {
    let t = T::new(&[("Make all", check("test -f other"))], Budget::default());
    let gauge = Arc::default();
    let reviewer = card(&gauge, |_| Duration::from_millis(100), Does::new(|_, _| Ok(says("{\"verdict\": \"allow\", \"reason\": \"fine\"}"))));
    let here = card(&gauge, |_| Duration::from_millis(100), Does::new(|r, _| Ok(match replies(r) { 0 => hand_in("made it"), _ => says("ok") })));
    let there = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("touch began; sleep 25; touch other"),
        1 => hand_in("made it"),
        _ => says("ok"),
    }));
    let c = t.crew(plan(&["the long one"]), here.clone(), yes());
    let (make, by) = (c.make.clone(), reviewer.clone());
    let make: Make = Arc::new(move |m| {
        let mut c = make(m)?;
        c.review = Some(misan_harness::review::Review::By(by.clone()));
        Ok(c)
    });
    let planner = elsewhere("Planner", c.planner.model.clone());
    let engine = t.engine(Crew { make, planner, workers: vec![elsewhere("There", there), Hand::local("Here", here)], at_once: 2, local_at_once: 1, ..c });
    let work = begins(&engine);
    until("the long one began", || t.file("began").exists()).await;
    println!("reviews: {}", reviewer.0.count());
    t.task().add(&node("new", Kind::Item, "short")).unwrap();
    let is_done = is_so(secs(15), || done(&t) == 1).await;
    println!("{:?}, requests here now {}", engine.workers(), gauge.0.load(SeqCst));
    ended(work, 60, "the work").await;
    assert!(is_done, "for 15 s a worker here waited for a place that no model used");
}

// ---- 7. What should hold

/// While a worker is paused, the program does next to nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_costs_few_steps_of_the_database() {
    let t = T::new(&[("Make it", check("test -f end"))], Budget::default());
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("touch began; sleep 1"),
        1 => bash("touch end"),
        2 => hand_in("made it"),
        _ => says("ok"),
    }));
    let engine = t.engine(Crew { workers: vec![Hand::local("One", worker.clone()), Hand::local("Two", worker.clone())], at_once: 2, ..t.crew(plan(&["the item"]), worker.clone(), yes()) });
    let work = begins(&engine);
    until("it began", || t.file("began").exists()).await;
    let n = engine.workers().iter().find(|w| w.item.is_some()).unwrap().number;
    engine.pause_worker(n).unwrap();
    // A line to the database counts its steps up to 10 s after the last one.
    tokio::time::sleep(secs(12)).await;
    let steps = || count(&t.place, "SELECT xact_commit + xact_rollback FROM pg_stat_database WHERE datname = current_database()");
    // Beside many other tests, the server counts some steps late. Whoever looks again and again does so each time.
    let mut last = (i64::MAX, secs(0));
    for _ in 0..3 {
        let (before, used) = (steps(), t.report().task.used.time);
        tokio::time::sleep(secs(20)).await;
        last = (steps() - before, t.report().task.used.time - used);
        if last.0 < 100 {
            break;
        }
    }
    let (steps, time) = last;
    println!("{steps} steps and {time:?} of the budget in 20 s");
    engine.resume_worker(n).unwrap();
    let r = ended(work, 40, "the work").await;
    assert!(steps < 100 && time < secs(1) && r.task.state == TaskState::Done, "{steps} {time:?} {r}");
}

/// The user pauses, stops and lets go on at random. Each item is done once, and no more ask at once than there are places.
#[tokio::test(flavor = "multi_thread")]
async fn wild_clicks_lose_no_item_and_repeat_none() {
    const ITEMS: usize = 24;
    let t = T::new(&[("Make all", check(&format!("test $(wc -l < log) -ge {ITEMS}")))], small(1_000, 50_000_000, 600));
    let gauge = Arc::default();
    let items: Vec<_> = (0..ITEMS).map(|i| format!("run echo {i:03} >> log; sleep 0.2")).collect();
    let model = card(&gauge, |_| Duration::from_millis(60), Does::new(runs));
    let c = t.crew(card(&gauge, |_| Duration::from_millis(60), plan(&items.iter().map(|s| s.as_str()).collect::<Vec<_>>())), model.clone(), yes());
    let mut workers: Vec<_> = (1..=3).map(|n| Hand::local(&format!("H{n}"), model.clone())).collect();
    workers.push(elsewhere("E", Does::slow(Duration::from_millis(60), runs)));
    let engine = t.engine(Crew { workers, at_once: 4, local_at_once: 2, ..c });
    let work = begins(&engine);
    let (mut seed, since) = (0x9e37_79b9_7f4a_7c15_u64, Instant::now());
    while !work.is_finished() && since.elapsed() < secs(40) {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let n = (seed % 4) as usize + 1;
        let _ = match (seed >> 8) % 5 {
            0 | 1 => engine.pause_worker(n),
            // Never while a command runs that could be cut off after its line, which is no fault: the item itself says to run it.
            2 if engine.workers()[n - 1].item.is_none() => engine.stop_worker(n),
            _ => engine.resume_worker(n),
        };
        tokio::time::sleep(Duration::from_millis(seed >> 16 & 127)).await;
    }
    (1..=4).for_each(|n| drop(engine.resume_worker(n)));
    let r = ended(work, 90, "the work").await;
    let wanted: Vec<_> = (0..ITEMS).map(|i| format!("{i:03}")).collect();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (ITEMS, ITEMS)), "{r}");
    assert_eq!(lines(&t), wanted);
    assert!(gauge.1.load(SeqCst) <= 2, "{}", gauge.1.load(SeqCst));
}

/// Paused in the middle of its session, stopped while paused, and the goal paused and gone on with.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_worker_can_be_stopped_and_the_goal_paused() {
    let t = T::new(&[("Make it", check("test -f end"))], Budget::default());
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("echo one >> log; sleep 1"),
        1 => bash("echo two >> log; touch end"),
        2 => hand_in("made it"),
        _ => says("ok"),
    }));
    let c = t.crew(plan(&["the item"]), worker.clone(), yes());
    let crew = || Crew { workers: vec![Hand::local("One", worker.clone()), Hand::local("Two", worker.clone())], ..c.clone() };
    let engine = t.engine(crew());
    let work = begins(&engine);
    until("it began", || lines(&t).len() == 1).await;
    let n = engine.workers().iter().find(|w| w.item.is_some()).unwrap().number;
    engine.stop_worker(3 - n).unwrap();
    engine.pause_worker(n).unwrap();
    tokio::time::sleep(secs(3)).await;
    engine.pause();
    let r = ended(work, 10, "the pause of the goal").await;
    assert_eq!((r.task.state, lines(&t).len()), (TaskState::Paused, 1), "{r}");
    drop(engine);
    t.task().go_on().unwrap();
    let engine = t.engine(crew());
    let work = begins(&engine);
    tokio::time::sleep(secs(4)).await;
    assert_eq!(lines(&t).len(), 1);
    engine.resume_worker(n).unwrap();
    engine.pause_worker(n).unwrap();
    engine.resume_worker(n).unwrap();
    engine.resume_worker(n).unwrap();
    let r = ended(work, 40, "the work").await;
    assert_eq!((r.task.state, lines(&t)), (TaskState::Done, vec!["one".to_string(), "two".into()]), "{r}");
}
