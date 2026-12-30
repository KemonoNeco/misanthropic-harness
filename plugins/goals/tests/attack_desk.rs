//! Attacks on what the user types: what begins though it was not meant, what is lost, and odd input.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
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
    told: Mutex<Vec<String>>,
    /// How long it takes until the crew is there, once there is a goal.
    slow: Duration,
}

impl House for Rooms {
    fn crew(&self, _: &Path, goal: Option<TaskId>) -> Result<Crew, String> {
        if goal.is_some() {
            std::thread::sleep(self.slow);
        }
        Ok(crew::crew(&self.dir, self.planner.clone(), self.worker.clone(), User::new(Answer::Yes), true))
    }
    fn tell(&self, text: &str) {
        self.told.lock().unwrap().push(text.into());
    }
}

struct D {
    _dir: tempfile::TempDir,
    goals: Goals,
    house: Arc<Rooms>,
    desk: Desk,
}

fn d(planner: Arc<dyn Model>, worker: Arc<dyn Model>, slow: Duration) -> D {
    let (dir, place) = place();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    let (house, goals) = (Arc::new(Rooms { dir: dir.path().into(), planner, worker, told: Mutex::default(), slow }), open(&place));
    let desk = Desk::new(goals.clone(), &dir.path().join("p"), "/goal ", Some(house.clone()));
    D { _dir: dir, goals, house, desk }
}

impl D {
    async fn over(&self) {
        tokio::time::timeout(Duration::from_secs(60), self.desk.rests()).await.unwrap_or_else(|_| panic!("{:?}", self.house.told.lock().unwrap()));
    }
    fn state(&self) -> TaskState {
        self.goals.tasks().unwrap()[0].state
    }
}

fn nobody() -> Arc<Does> {
    Does::new(|_, _| Ok(says("ok")))
}

/// A phone writes the first letter large. `stop it please` is refused, and this begins a goal.
#[test]
fn a_command_with_a_large_letter_begins_no_goal() {
    let begins: Vec<_> = ["Stop it now please", "Pause goal 1", "Stop goal 1", "Show goal 1", "Start 1, 3", "Budget rounds: 60 tokens: 4m", "Go on with it"]
        .into_iter().filter(|t| matches!(Order::read(t), Ok(Order::Set(_)))).collect();
    assert!(begins.is_empty(), "these begin a new goal: {begins:?}");
}

/// The user answers what the one agent asked. With a crew the planner hears it.
#[tokio::test(flavor = "multi_thread")]
async fn one_agent_alone_hears_the_answer_of_the_user() {
    let worker = Does::new(|r, _| Ok(match crew::all(r) {
        t if t.contains("BLUE-ONE") && !t.contains("touch made") => bash("touch made"),
        t if t.contains("BLUE-ONE") => says("It is made."),
        _ => says("NEEDS THE USER: Which one, the blue or the red?"),
    }));
    let d = d(nobody(), worker.clone(), Duration::ZERO);
    d.desk.command("set Make the file\ncheck: test -f made\nalone").await.unwrap();
    d.over().await;
    assert_eq!(d.state(), TaskState::NeedsUser, "{:?}", d.house.told.lock().unwrap());
    let n = worker.count();
    d.desk.command("go 1 take the BLUE-ONE").await.unwrap();
    d.over().await;
    assert!(worker.count() > n, "it did not go on");
    assert!(worker.last().contains("BLUE-ONE"), "it never heard what the user said, and is {:?}: {}", d.state(), worker.last());
}

/// The same with the word that it isn't so, of a goal that a check proves.
#[tokio::test(flavor = "multi_thread")]
async fn one_agent_alone_hears_why_it_is_not_reached() {
    let worker = Does::new(|_, _| Ok(says("It is there.")));
    let d = d(nobody(), worker.clone(), Duration::ZERO);
    d.desk.command("set Make the file\ncheck: true\nalone").await.unwrap();
    d.over().await;
    assert_eq!(d.state(), TaskState::Done);
    let n = worker.count();
    d.desk.command("no 1 the button is GREEN").await.unwrap();
    d.over().await;
    assert!(worker.count() > n && worker.last().contains("GREEN"), "it never heard why, and the goal is {:?} again: {}", d.state(), worker.last());
}

/// While it is made ready, nobody works on it yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_or_a_pause_right_after_the_start_of_one_alone_is_not_lost() {
    for (word, state) in [("stop 1", TaskState::Stopped), ("pause 1", TaskState::Paused)] {
        let worker = nobody();
        let d = d(nobody(), worker.clone(), Duration::from_secs(2));
        d.desk.command("set Make the file\ncheck: test -f made\nalone").await.unwrap();
        while d.state() != TaskState::Running {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        d.desk.command(word).await.unwrap();
        d.over().await;
        assert_eq!((d.state(), worker.count()), (state, 0), "{word}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn odd_input_breaks_nothing() {
    let d = d(nobody(), nobody(), Duration::ZERO);
    let big = "set Größe\ncheck: true\nrounds: 4294967295\ntokens: 18446744073709551615\ntime: 5000000000000000h";
    let _ = d.desk.command(big).await;
    d.desk.command("set Größe\ncheck: true").await.unwrap();
    for text in [
        "show #", "show ##", "show #é", "show 1 #", "show 1 #é", "show 1 #日本", "show 1 #-1", "show -1", "show 99999999999999999999", "show 1 #99999999999999999999", "show #9223372036854775807",
        "evidence call", "evidence é", "evidence 1 callé", "evidence 1 call -5", "evidence 1 call 9223372036854775807", "budget 1 tokens: é", "budget 1 time: é", "budget 1 time: 5é", "go 1 rounds:", "budget 1 money: nan",
        "start 99999999999999999999", "hold é", "drop #", "é", "#", "", "budget 1 time: 5000000000000000h", "budget 1 tokens: 18446744073709551615 rounds: 4294967295", "show 1", "show 1 all",
    ] {
        let _ = d.desk.command(text).await;
    }
    d.desk.closes(Duration::from_secs(10)).await;
}

/// Of many items that are open, some are left out, and nobody says so.
#[test]
fn a_report_says_that_it_leaves_items_out() {
    let (_dir, place) = place();
    let goals = open(&place);
    let id = goals.add(&new("The task")).unwrap();
    let task = goals.task(id, "user").unwrap().unwrap();
    for i in 0..90 {
        task.add(&node(&format!("i{i}"), Kind::Item, &format!("ITEM-{i}."))).unwrap();
    }
    let text = task.view().report().unwrap().to_string();
    assert!(text.contains("ITEM-89.") || text.contains("more"), "10 of 90 open items are left out without a word: {text}");
}

/// A sign that turns the direction of the text can make a command look like another one. The question to the user writes it out.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_with_signs_that_nobody_sees_is_shown_as_it_is() {
    let t = crew::T::new(&[("Make it", crew::check("true"))], Budget::default());
    let worker = Does::new(|r, _| Ok(if crew::replies(r) == 0 { bash("echo a \u{202e} b") } else { crew::hand_in("ok") }));
    t.work(Does::new(crew::plans(&["Do it"])), worker).await;
    let call = t.task().view().calls(0).unwrap().into_iter().find(|c| c.input.contains('\u{202e}')).unwrap().id;
    let house = Arc::new(Rooms { dir: t.dir.path().into(), planner: nobody(), worker: nobody(), told: Mutex::default(), slow: Duration::ZERO });
    let desk = Desk::new(t.goals.clone(), &t.project(), "/goal ", Some(house));
    let shown = desk.command(&format!("evidence 1 call {call}")).await.unwrap();
    assert!(!shown.contains('\u{202e}'), "{shown:?}");
}
