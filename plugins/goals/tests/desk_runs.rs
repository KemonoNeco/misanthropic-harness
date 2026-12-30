//! Whole runs at the desk, with orders that come close together, in other programs, or while something breaks.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use misan_database::Place;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::says;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use working::*;

struct Rooms {
    dir: PathBuf,
    planner: Arc<dyn Model>,
    worker: Arc<dyn Model>,
    judge: Arc<Judges>,
    asked: Arc<User>,
    told: Mutex<Vec<String>>,
    /// How many workers there are, all with the same model.
    workers: usize,
}

impl House for Rooms {
    fn crew(&self, _: &Path, _: Option<TaskId>) -> Result<Crew, String> {
        let mut c = crew::crew(&self.dir, self.planner.clone(), self.worker.clone(), self.asked.clone(), true);
        c.judge = Some(Hand::local("Judge", self.judge.clone()));
        c.workers = vec![c.workers[0].clone(); self.workers];
        Ok(c)
    }
    fn tell(&self, text: &str) {
        self.told.lock().unwrap().push(text.into());
    }
}

struct D {
    dir: tempfile::TempDir,
    place: Place,
    house: Arc<Rooms>,
    desk: Desk,
}

fn rooms(dir: &Path, command: &'static str) -> Arc<Rooms> {
    let planner = Does::new(move |r, _| Ok(if crew::all(r).contains("Make the thing") { says("All is planned.") } else { crew::item("Make the thing") }));
    let made = dir.join("p/made");
    let worker = Does::new(move |r, _| Ok(match crew::all(r) {
        // One that a pause cut off is done anew.
        t if !t.contains(command) || (t.contains("was broken off") && !made.exists()) => bash(command),
        t if !t.contains("made it") => crew::hand_in("made it"),
        _ => says("ok"),
    }));
    Arc::new(Rooms { dir: dir.into(), planner, worker, judge: Judges::agrees(), asked: User::new(Answer::Yes), told: Mutex::default(), workers: 1 })
}

fn d(command: &'static str) -> D {
    let (dir, place) = place();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    let house = rooms(dir.path(), command);
    let desk = Desk::new(open(&place), &dir.path().join("p"), "/goal ", Some(house.clone()));
    D { dir, place, house, desk }
}

impl D {
    async fn says(&self, text: &str) -> String {
        self.desk.command(text).await.unwrap_or_else(|e| panic!("{text}: {e}"))
    }
    async fn over(&self) {
        tokio::time::timeout(Duration::from_secs(90), self.desk.rests()).await.expect("it goes on and on");
    }
    fn told(&self) -> String {
        self.house.told.lock().unwrap().join("\n")
    }
    fn state(&self, id: i64) -> TaskState {
        open(&self.place).tasks().unwrap().iter().find(|t| t.id == TaskId(id)).unwrap().state
    }
    async fn at_work(&self) {
        while self.house.asked.asked.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    /// Another program on the same goals.
    fn other(&self, command: &'static str) -> (Desk, Arc<Rooms>) {
        let house = rooms(self.dir.path(), command);
        (Desk::new(open(&self.place), &self.dir.path().join("p"), "other ", Some(house.clone())), house)
    }
}

/// The user changes their mind at once. What they said last counts.
#[tokio::test(flavor = "multi_thread")]
async fn a_go_right_after_a_pause_is_not_lost() {
    let d = d("sleep 2; touch made");
    d.says("set Make it\ncheck: test -f made").await;
    d.at_work().await;
    d.says("pause 1").await;
    assert!(d.says("go 1").await.starts_with("Goal 1 goes on."));
    d.over().await;
    assert_eq!(d.state(1), TaskState::Done, "{}", d.told());
}

/// The window stays open while the command line that worked on the goal is killed. The window's own words say what to type.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_of_a_program_that_was_killed_goes_on_in_a_window_that_was_open_already() {
    let d = d("touch made");
    let other = open(&d.place);
    let project = d.dir.path().join("p").canonicalize().unwrap();
    other.add(&NewTask { project: project.to_str().unwrap().into(), goals: vec![("Make it".into(), Proof::Judged)], ..new("Make it") }).unwrap();
    let run = other.start_next(1).unwrap().unwrap();
    // As a kill: its lock goes, and nobody saves anything.
    drop(run);
    drop(other);
    let went = d.desk.command("go 1").await;
    assert_eq!(went.as_deref(), Ok("Goal 1 goes on."), "{:?}", d.desk.command("").await);
    d.over().await;
    assert_eq!(d.state(1), TaskState::Done, "{}", d.told());
}

/// A script that waits for the goal must not take it for reached.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_was_stopped_elsewhere_before_it_began_is_not_reached() {
    let d = d("sleep 20");
    d.says("set First\ncheck: test -f made").await;
    d.at_work().await;
    let (other, house) = d.other("touch made");
    let order = Order::of("set Second\ncheck: test -f never", &[]).unwrap();
    let said = Mutex::new(vec![]);
    let alone = other.alone(order, async |_: &str| None, |t: &str| said.lock().unwrap().push(t.to_string()));
    let stops = async {
        while open(&d.place).tasks().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        d.says("stop 2").await;
    };
    let (is_reached, ()) = tokio::time::timeout(Duration::from_secs(60), async { tokio::join!(alone, stops) }).await.unwrap();
    let last = (is_reached, house.told.lock().unwrap().join("\n"));
    d.says("stop 1").await;
    d.over().await;
    assert_eq!(d.state(2), TaskState::Stopped);
    assert_eq!(last.0, Ok(false), "said: {said:?}\ntold: {}", last.1);
}

/// One goal needs a look of the user, and another one is worked on. A yes without a number must not close the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_without_a_number_does_not_close_a_goal_that_nobody_showed() {
    let d = d("sleep 3; touch made");
    d.says("set Paint it\nlook").await;
    d.over().await;
    assert_eq!(d.state(1), TaskState::NeedsUser, "{}", d.told());
    d.house.asked.asked.lock().unwrap().clear();
    d.says("set Write it").await;
    d.at_work().await;
    let said = d.desk.command("yes").await;
    d.over().await;
    let second = open(&d.place).earlier(TaskId(2)).unwrap().unwrap().report().unwrap().to_string();
    assert!(!format!("{said:?}").contains("goal 2"), "{said:?}\n{second}");
}

/// The user says what more they want. It goes on, or they hear how to say it.
#[tokio::test(flavor = "multi_thread")]
async fn more_words_for_a_goal_that_is_done_reach_somebody() {
    let d = d("touch made");
    d.says("set Paint it\nlook").await;
    d.over().await;
    d.says("yes 1").await;
    d.over().await;
    assert_eq!(d.state(1), TaskState::Done, "{}", d.told());
    let rounds = || open(&d.place).earlier(TaskId(1)).unwrap().unwrap().info().unwrap().used.rounds;
    let before = rounds();
    let went = d.desk.command("go 1 paint the door too").await;
    d.over().await;
    assert!(went.is_err() || rounds() > before, "{went:?}, but nobody was asked anything:\n{}", d.told());
}

/// In a goal both ways of writing are the same, so they should be behind a command.
#[tokio::test(flavor = "multi_thread")]
async fn a_budget_without_a_space_is_a_budget_also_after_go() {
    let set = Order::read("set x\nrounds:60").unwrap();
    assert!(matches!(&set, Order::Set(w) if w.budget.rounds == Some(60)));
    assert_eq!(Order::read("go 4 rounds:60").unwrap(), Order::Go(Some(TaskId(4)), More { rounds: Some(60), ..More::default() }, String::new()));
}

/// One whose crew takes a while, such as when it asks the database or a service, and that can fail from some call on.
struct Slow(Arc<Rooms>, Duration, std::sync::atomic::AtomicUsize, usize);

impl House for Slow {
    fn crew(&self, p: &Path, goal: Option<TaskId>) -> Result<Crew, String> {
        std::thread::sleep(self.1);
        let n = self.2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n >= self.3 { Err("The service is away.".into()) } else { self.0.crew(p, goal) }
    }
    fn tell(&self, text: &str) {
        self.0.tell(text);
    }
}

impl D {
    fn slow(&mut self, slow: Duration, right: usize) {
        self.desk = Desk::new(open(&self.place), &self.dir.path().join("p"), "/goal ", Some(Arc::new(Slow(self.house.clone(), slow, Default::default(), right))));
    }
}

/// The user stops, pauses or closes while the work is being made ready.
#[tokio::test(flavor = "multi_thread")]
async fn an_order_while_the_work_is_made_ready_does_what_it_says() {
    let mut bad = vec![];
    for (order, state) in [("stop 1", TaskState::Stopped), ("pause 1", TaskState::Paused), ("", TaskState::Paused)] {
        let mut d = d("sleep 1; touch made");
        d.slow(Duration::from_secs(1), 99);
        d.says("set Make it\ncheck: test -f made").await;
        while d.state(1) != TaskState::Running {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let was = if order.is_empty() { format!("closed: {}", d.desk.closes(Duration::from_secs(20)).await) } else { d.says(order).await };
        if !order.is_empty() {
            d.over().await;
        }
        let (now, told) = (d.state(1), d.told());
        println!("{order:?}: {was}, {now:?}\n{told}\n");
        if now != state || told.contains("could not begin") || was.contains("false") {
            bad.push(format!("{order:?}: {was}, it is {now:?} after: {told}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// An error says that nothing was set, so there must be no goal, or the user sets it twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_whose_setting_failed_is_not_there() {
    let mut d = d("touch made");
    d.slow(Duration::ZERO, 1);
    let set = d.desk.command("set Make it").await;
    d.over().await;
    let n = open(&d.place).tasks().unwrap().len();
    assert!(set.is_ok() || n == 0, "{set:?}, but there is {n}: {:?}", d.desk.command("").await);
}

/// The user sees who works on the goal, and holds one of them. The other one does the work.
#[tokio::test(flavor = "multi_thread")]
async fn one_worker_is_paused_and_stopped_by_its_number_and_the_other_goes_on() {
    let mut d = d("sleep 2; touch made");
    let house = Rooms { workers: 2, ..Arc::try_unwrap(rooms(d.dir.path(), "sleep 2; touch made")).ok().unwrap() };
    d.house = Arc::new(house);
    d.desk = Desk::new(open(&d.place), &d.dir.path().join("p"), "/goal ", Some(d.house.clone()));
    assert!(d.desk.command("pause worker 1").await.unwrap_err().contains("not worked on in this program"));
    d.says("set Make it\ncheck: test -f made").await;
    d.at_work().await;
    let shown = d.says("show 1").await;
    assert!(shown.contains("Workers:\n  1. Worker: works (item ") && shown.contains("\n  2. Worker: free"), "{shown}");
    assert!(d.says("pause worker 1").await.starts_with("1. Worker: paused by you (item "));
    assert!(d.says("show 1").await.contains("1. Worker: paused by you (item "));
    let said = d.says("stop 1 worker 2").await;
    assert!(said.starts_with("2. Worker: stopped by you") && said.ends_with("Nobody works on it until one goes on: /goal go 1 worker 2"), "{said}");
    for wrong in ["pause worker 3", "pause 7 worker 1", "go worker 0"] {
        assert!(d.desk.command(wrong).await.is_err(), "{wrong}");
    }
    // The goal itself is not paused by that.
    assert_eq!(d.state(1), TaskState::Running);
    d.says("stop worker 1").await;
    d.says("go worker 2").await;
    d.over().await;
    assert_eq!(d.state(1), TaskState::Done, "{}", d.told());
}

/// What the user says to a goal that goes on can begin with that word, too.
#[test]
fn only_a_number_alone_behind_worker_means_a_worker() {
    let read = |t: &str| Order::read(t).unwrap();
    assert_eq!(read("pause 4 worker 2"), Order::Worker(Some(TaskId(4)), Turn::Pause, 2));
    assert_eq!(read("go worker 2"), Order::Worker(None, Turn::Go, 2));
    assert_eq!(read("stop worker 2"), Order::Worker(None, Turn::Stop, 2));
    assert_eq!(read("go 4 worker 2 was right"), Order::Go(Some(TaskId(4)), More::default(), "worker 2 was right".into()));
    assert!(Order::read("pause worker").is_err());
}
