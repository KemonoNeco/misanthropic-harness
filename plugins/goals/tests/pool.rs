//! Several workers on one task: who works beside whom, and what the user does with each of them.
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
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use working::*;

fn yes() -> Arc<User> {
    User::new(Answer::Yes)
}

/// Adds these items at once.
fn plan(items: &[&str]) -> Arc<Does> {
    let all: Vec<_> = items.iter().map(|t| ("GoalPlan", json!({"action": "item", "text": t}))).collect();
    Does::new(move |_, n| Ok(if n == 0 { calls(&all) } else { says("fine") }))
}

async fn until(what: &str, is: impl Fn() -> bool) {
    let since = Instant::now();
    while !is() {
        assert!(since.elapsed() < Duration::from_secs(40), "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn ends(engine: &Engine) -> Report {
    tokio::time::timeout(Duration::from_secs(100), engine.work()).await.expect("it goes on and on").unwrap()
}

fn begins(engine: &Engine) -> tokio::task::JoinHandle<Report> {
    let engine = engine.clone();
    tokio::spawn(async move { ends(&engine).await })
}

fn elsewhere(name: &str, model: Arc<dyn Model>) -> Hand {
    Hand { local: false, service: Some(name.into()), ..Hand::local(name, model) }
}

fn log(t: &T) -> Vec<String> {
    let mut all: Vec<_> = std::fs::read_to_string(t.file("log")).unwrap_or_default().lines().map(String::from).collect();
    all.sort();
    all
}

/// Does what its item names: `run COMMAND`.
fn runs(r: &Request, _: usize) -> Result<Reply, ModelError> {
    let told = all(r);
    let command = told.split(":\nrun ").nth(1).and_then(|t| t.lines().next()).unwrap_or("true").to_string();
    Ok(match replies(r) {
        0 => bash(&command),
        1 => hand_in("ran it"),
        _ => says("ok"),
    })
}

fn three(t: &T, planner: Arc<Does>, does: [Arc<Does>; 3]) -> Crew {
    let [a, b, c] = does;
    let workers = vec![Hand::local("One", a), Hand::local("Two", b), elsewhere("Three", c)];
    Crew { workers, at_once: 3, local_at_once: 3, ..t.crew(planner, Does::new(runs), yes()) }
}

/// 4.2: one of three is stopped within 5 seconds, the other two finish, and its item is done by one of them in the same session.
#[tokio::test(flavor = "multi_thread")]
async fn one_of_three_workers_is_stopped_and_the_others_finish() {
    let t = T::new(&[("Make all", check("test $(grep -c end log) = 3"))], Budget::default());
    let planner = plan(&["run a", "run b", "run c"]);
    // Whoever has b hangs, but only the first time.
    let works = |r: &Request, _: usize| {
        let told = all(r);
        let which = ["a", "b", "c"].into_iter().find(|w| told.contains(&format!(":\nrun {w}"))).unwrap();
        Ok(match replies(r) {
            0 => bash(&format!("echo {which} begins >> log")),
            1 if which == "b" => bash("touch hangs; exec sleep 61.75"),
            1 => bash(&format!("sleep 3; echo {which} end >> log")),
            2 if which == "b" => bash("echo b end >> log"),
            2 | 3 => hand_in("made it"),
            _ => says("ok"),
        })
    };
    let engine = t.engine(three(&t, planner, [Does::new(works), Does::new(works), Does::new(works)]));
    let work = begins(&engine);
    until("b hangs", || t.file("hangs").exists()).await;
    let at_b = || engine.workers().into_iter().find(|w| w.item.is_some_and(|i| t.task().view().node(i).unwrap().unwrap().text == "run b"));
    let who = at_b().unwrap();
    assert_eq!(who.state, WorkerState::Works);
    let since = Instant::now();
    assert_eq!(engine.stop_worker(who.number).unwrap().state, WorkerState::Stopped);
    let is_gone = || engine.workers()[who.number - 1].item.is_none();
    until("it is stopped", is_gone).await;
    let sleeps = std::process::Command::new("pgrep").args(["-xf", "sleep 61[.]75"]).output().unwrap().stdout;
    assert!(since.elapsed() < Duration::from_secs(5) && sleeps.is_empty(), "{:?}, and still runs: {sleeps:?}", since.elapsed());
    let r = work.await.unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (3, 3)), "{r}");
    // Nothing that was done ran again, whoever went on with it.
    assert_eq!(log(&t), ["a begins", "a end", "b begins", "b end", "c begins", "c end"]);
    assert!(engine.workers()[who.number - 1].state == WorkerState::Stopped);
    assert!(engine.stop_worker(0).is_err() && engine.pause_worker(4).unwrap_err().contains("1 to 3"));
}

/// 4.2: a paused worker keeps its item and begins nothing, the others go on, and once it goes on no call is repeated.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_worker_goes_on_where_it_was_and_the_others_do_not_wait() {
    let t = T::new(&[("Make all", check("test -f end"))], Budget::default());
    let long = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("echo one >> log; touch began; sleep 1; echo two >> log"),
        1 => bash("echo three >> log"),
        2 => bash("touch end"),
        3 => hand_in("made it"),
        _ => says("ok"),
    }));
    let c = t.crew(plan(&["the long one", "run touch x", "run touch y"]), Does::new(runs), yes());
    let workers = vec![Hand::local("Long", long.clone()), Hand::local("Short", Does::new(runs))];
    let engine = t.engine(Crew { workers, at_once: 2, local_at_once: 1, ..c });
    let work = begins(&engine);
    until("it began", || t.file("began").exists()).await;
    assert_eq!(engine.pause_worker(1).unwrap().state, WorkerState::Paused);
    // What it is at comes to its end, and nothing follows. It gives its place on this computer to the other one.
    until("the others are done", || t.nodes(Kind::Item).iter().filter(|n| n.state == State::Done).count() == 2).await;
    let before = t.report().task.used.time;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(log(&t), ["one", "two"]);
    let w = engine.workers().remove(0);
    assert!(w.item.is_some() && w.to_string().contains("paused by you (item "), "{w}");
    assert_eq!(engine.resume_worker(1).unwrap().state, WorkerState::Works);
    let r = work.await.unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (3, 3)), "{r}");
    assert_eq!((log(&t), long.count()), (vec!["one".into(), "three".into(), "two".into()], 5));
    // The break took nothing of the time.
    assert!(r.task.used.time < before + Duration::from_secs(4), "{:?} {before:?}", r.task.used.time);
}

/// The user who is away for a while.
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

/// A question that waits stops its own item, also if there is one place for a model here: the planner and the other worker go on.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_waits_stops_only_its_own_item() {
    let t = T::new(&[("Make all", check("test -f dangerous -a -f later"))], Budget::default());
    let planner = Does::new(|r, n| Ok(match n {
        0 => item("run touch dangerous"),
        1 => item("look around"),
        // Only once the second is done.
        _ if all(r).contains("I looked") && !all(r).contains("run touch later") => item("run touch later"),
        _ => says("fine"),
    }));
    let user = Arc::new(Late(AtomicBool::new(false), AtomicUsize::new(0)));
    let worker = Does::new(|r, n| if all(r).contains(":\nlook around") { Ok(if replies(r) == 0 { hand_in("I looked") } else { says("ok") }) } else { runs(r, n) });
    let c = t.crew(planner, worker, user.clone());
    let make = c.make.clone();
    let make: Make = Arc::new(move |m| {
        let mut c = make(m)?;
        c.settings = c.settings.allow("Bash(touch later)")?;
        Ok(c)
    });
    let engine = t.engine(Crew { make, at_once: 2, local_at_once: 1, ..c });
    let work = begins(&engine);
    until("the item that the planner added meanwhile is done", || t.file("later").exists()).await;
    assert!(!t.file("dangerous").exists());
    assert!(engine.workers().iter().any(|w| w.state == WorkerState::Asks && w.to_string().contains("waits for your answer")), "{:?}", engine.workers());
    user.0.store(true, SeqCst);
    let r = work.await.unwrap();
    assert_eq!((r.task.state, r.items, user.1.load(SeqCst)), (TaskState::Done, (3, 3), 1), "{r}");
}

/// Counts how many of its requests are under way at once.
struct Counts(Arc<Does>, Arc<(AtomicUsize, AtomicUsize)>, bool);

impl Model for Counts {
    fn name(&self) -> &str {
        "counts"
    }
    fn is_local(&self) -> bool {
        self.2
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            let now = self.1.0.fetch_add(1, SeqCst) + 1;
            self.1.1.fetch_max(now, SeqCst);
            let done = self.0.reply(r, heard).await;
            self.1.0.fetch_sub(1, SeqCst);
            done
        })
    }
}

/// Models here share the graphics card: with room for two, no third is asked, whoever asks. Those elsewhere are not held back, and take what
/// would only wait for a place here.
#[tokio::test(flavor = "multi_thread")]
async fn only_so_many_models_work_on_this_computer_at_once() {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 12"))], Budget { rounds: 60, ..Budget::default() });
    let items: Vec<_> = (0..12).map(|i| format!("run echo {i} >> log")).collect();
    let here = Arc::default();
    let slow = |n| Does::slow(Duration::from_millis(n), runs);
    let model = |n| Arc::new(Counts(slow(n), Arc::clone(&here), true)) as Arc<dyn Model>;
    let there = slow(100);
    let planner = plan(&items.iter().map(|s| s.as_str()).collect::<Vec<_>>());
    let c = t.crew(Arc::new(Counts(planner, here.clone(), true)), model(150), yes());
    let workers = (1..=4).map(|n| Hand::local(&format!("Here {n}"), model(150))).chain([elsewhere("There", there.clone())]).collect();
    let engine = t.engine(Crew { workers, at_once: 5, local_at_once: 2, ..c });
    let work = begins(&engine);
    let (most, e) = (Arc::new(AtomicUsize::new(0)), engine.clone());
    let sees = most.clone();
    let looks = tokio::spawn(async move {
        loop {
            sees.fetch_max(e.workers().iter().filter(|w| w.local && w.item.is_some()).count(), SeqCst);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    let r = work.await.unwrap();
    looks.abort();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (12, 12)), "{r}");
    assert_eq!((here.1.load(SeqCst), most.load(SeqCst)), (2, 2), "requests here at once, and items of workers here at once");
    assert!(there.count() >= 6, "{}", there.count());
}

/// The planner is a model here and has no place, since the worker here is at something long. The one elsewhere needs not wait for either.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_elsewhere_goes_on_while_the_planner_waits_for_a_place() {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 4"))], Budget::default());
    let planner = plan(&["run touch began; while [ ! -e go ]; do sleep 0.05; done; echo a >> log", "run echo b >> log", "run echo c >> log", "run echo d >> log"]);
    let c = t.crew(planner.clone(), Does::new(runs), yes());
    let workers = vec![Hand::local("Here", Does::new(runs)), elsewhere("There", Does::new(runs))];
    let engine = t.engine(Crew { workers, at_once: 2, local_at_once: 1, ..c });
    let work = begins(&engine);
    until("the one elsewhere did all others", || log(&t).len() == 3).await;
    until("all are handed in", || t.nodes(Kind::Item).iter().filter(|n| n.state == State::Done).count() == 3).await;
    assert_eq!(planner.count(), 2);
    // There are more places now, such as since a game was closed.
    engine.set_local_at_once(2);
    until("the planner has its round", || planner.count() > 2).await;
    std::fs::write(t.file("go"), "").unwrap();
    let r = work.await.unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (4, 4)), "{r}");
}

/// The model of one worker is away, and that of another has no key. A third one does all, the user hears of both, and nobody waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_can_not_be_asked_stops_nobody_else() {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 3"))], Budget::default());
    let away = Does::new(|_, _| Err(ModelError { unread: true, ..ModelError::new(ErrorKind::Connection, "no line") }));
    let no_key = Does::new(|_, _| Err(ModelError::new(ErrorKind::Auth, "no key")));
    let c = three(&t, plan(&["run echo a >> log", "run echo b >> log", "run echo c >> log"]), [away.clone(), no_key.clone(), Does::new(runs)]);
    let engine = t.engine(Crew { waits: vec![Duration::from_secs(600)], ..c });
    let since = Instant::now();
    let r = ends(&engine).await;
    assert!((r.task.state, r.items) == (TaskState::Done, (3, 3)) && since.elapsed() < Duration::from_secs(30), "{r}");
    assert_eq!((away.count(), no_key.count(), log(&t).len()), (1, 1, 3));
    assert_eq!((t.told("One: Connection: no line"), t.told("Two: Auth: no key")), (1, 1), "{:?}", t.told.lock().unwrap());
    let all = engine.workers();
    assert!(matches!(&all[0].state, WorkerState::Rests(why, Some(_)) if why.contains("no line")), "{all:?}");
    assert!(matches!(&all[1].state, WorkerState::Rests(why, None) if why.contains("no key")), "{all:?}");
    // The user put in the key.
    assert_eq!(engine.resume_worker(2).unwrap().state, WorkerState::Free);
}

/// With every worker stopped, the work waits for the user, who hears it once. It costs no request and no time, and a break of the goal changes
/// nothing about it.
#[tokio::test(flavor = "multi_thread")]
async fn with_all_workers_stopped_the_work_waits_for_the_user() {
    let t = T::new(&[("Make it", check("test -f made"))], small(30, 2_000_000, 600));
    let worker = Does::new(|r, n| Ok(match replies(r) {
        _ if n == 0 => bash("touch began; sleep 30"),
        1 => bash("touch made"),
        2 => hand_in("made it"),
        _ => says("ok"),
    }));
    let planner = plan(&["run touch made"]);
    let crew = || Crew { quiet: Duration::from_secs(1), ..t.crew(planner.clone(), worker.clone(), yes()) };
    let engine = t.engine(crew());
    let work = begins(&engine);
    until("it began", || t.file("began").exists()).await;
    engine.stop_worker(1).unwrap();
    until("the user hears it", || t.told("no worker goes on without you") == 1).await;
    let (asked, used) = ((planner.count(), worker.count()), t.report().task.used.time);
    tokio::time::sleep(Duration::from_secs(6)).await;
    engine.pause();
    let r = work.await.unwrap();
    assert_eq!((r.task.state, (planner.count(), worker.count()), t.told("without you")), (TaskState::Paused, asked, 1), "{r}");
    assert!(r.task.used.time < used + Duration::from_secs(3), "{:?} {used:?}", r.task.used.time);
    drop(engine);
    t.task().go_on().unwrap();
    let engine = t.engine(crew());
    let work = begins(&engine);
    until("the user hears it again", || t.told("without you") == 2).await;
    assert_eq!((engine.workers()[0].state.clone(), worker.count()), (WorkerState::Stopped, asked.1));
    engine.resume_worker(1).unwrap();
    let r = work.await.unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (1, 1)), "{r}\n{:?}", log(&t));
}

/// 4.1 in the engine: 8 workers in real sessions, while the lines to the database break again and again. Each item is done once.
#[tokio::test(flavor = "multi_thread")]
async fn eight_workers_do_each_item_once_while_the_lines_break() {
    const ITEMS: usize = 60;
    let t = T::new(&[("Make all", check(&format!("test $(wc -l < log) = {ITEMS}")))], small(1_000, 50_000_000, 600));
    let items: Vec<_> = (0..ITEMS).map(|i| format!("run echo {i:03} >> log")).collect();
    let c = t.crew(plan(&items.iter().map(|s| s.as_str()).collect::<Vec<_>>()), Does::new(runs), yes());
    let workers = (1..=8).map(|n| elsewhere(&format!("W{n}"), Does::new(runs))).collect();
    let engine = t.engine(Crew { workers, at_once: 8, waits: vec![Duration::from_millis(100); 50], ..c });
    let work = begins(&engine);
    let mut cuts = 0;
    while !work.is_finished() {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let place = t.place.clone();
        tokio::task::spawn_blocking(move || cut(&place)).await.unwrap();
        cuts += 1;
    }
    let r = work.await.unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (ITEMS, ITEMS)), "{r}\n{:?}", t.told.lock().unwrap());
    let wanted: Vec<_> = (0..ITEMS).map(|i| format!("{i:03}")).collect();
    assert!(cuts > 2 && log(&t) == wanted, "{cuts} {:?}", log(&t));
    assert_eq!(ask(&t.place, "SELECT count(*)::text FROM goal_events WHERE what = 'done' AND node IN (SELECT id FROM goal_nodes WHERE kind = 'item')"), [ITEMS.to_string()]);
}

/// What one worker may not do goes to another, also if that one is busy just then. What nobody may do is blocked, with the reason.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_is_not_for_one_worker_waits_for_the_one_that_may() {
    let t = T::new(&[("Make all", check("test $(wc -l < log) = 2"))], Budget::default());
    let (task, private) = (t.task(), t.dir.path().join("private"));
    std::fs::create_dir(&private).unwrap();
    let add = |by: &str, text: &str, folders| task.add(&NewNode { folders, ..node(by, Kind::Item, text) }).unwrap();
    add("a", "run sleep 2; echo a >> log", vec![]);
    let second = add("b", "run echo b >> log", vec![private]);
    // As a program does that has the user clear folders for services.
    let there = Arc::new(Counts(Does::new(runs), Arc::default(), false));
    let here = Arc::new(Counts(Does::new(runs), Arc::default(), true));
    let workers = vec![Hand::local("Here", here), elsewhere("There", there.clone())];
    let c = t.crew(Does::new(|_, _| Ok(says("fine"))), Does::new(runs), yes());
    let r = ends(&t.engine(Crew { workers, at_once: 2, ..c.clone() })).await;
    assert_eq!((r.task.state, r.items, log(&t)), (TaskState::Done, (2, 2), vec!["a".into(), "b".into()]), "{r}");
    assert!(there.0.sent.lock().unwrap().iter().all(|(_, _, m)| !format!("{m:?}").contains("echo b")));
    let done = Mutex::new(ask(&t.place, &format!("SELECT who FROM goal_events WHERE node = {second} AND what = 'done'")));
    assert_eq!(done.into_inner().unwrap().len(), 1);

    let t = T::new(&[("Make it", check("test -f log"))], Budget::default());
    let private = t.dir.path().join("private");
    std::fs::create_dir(&private).unwrap();
    let id = t.task().add(&NewNode { folders: vec![private], ..node("b", Kind::Item, "run echo b >> log") }).unwrap();
    let workers = vec![elsewhere("There", there)];
    ends(&t.engine(Crew { workers, ..t.crew(Does::new(|_, _| Ok(says("fine"))), Does::new(runs), yes()) })).await;
    let n = t.task().view().node(id).unwrap().unwrap();
    assert!(n.state == State::Blocked && n.why.contains("No worker may do this item") && n.why.contains("may not see"), "{n:?}");
}
