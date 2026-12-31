//! A goal that is only a sentence about a plan in the project. The planner makes its points into items, the sentence is what the work is measured by,
//! and whoever judges it sees the tests as they really ran.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use misan_database::Place;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use working::*;

const SENTENCE: &str = "bring this plan to completion and test it";
const PLAN: &str = "# Plan\n1. add.sh prints the sum of two numbers\n2. sub.sh prints the difference\n3. mul.sh, once we have the time\n";

struct Rooms {
    dir: PathBuf,
    planner: Arc<dyn Model>,
    worker: Arc<dyn Model>,
    judge: Arc<Judges>,
    user: Arc<User>,
    told: Mutex<Vec<String>>,
}

impl House for Rooms {
    fn crew(&self, _: &Path, _: Option<TaskId>) -> Result<Crew, String> {
        let c = crew::crew(&self.dir, self.planner.clone(), self.worker.clone(), self.user.clone(), true);
        Ok(Crew { judge: Some(Hand::local("Judge", self.judge.clone())), ..c })
    }
    fn tell(&self, text: &str) {
        self.told.lock().unwrap().push(text.into());
    }
}

struct Work {
    dir: tempfile::TempDir,
    place: Place,
    desk: Desk,
    house: Arc<Rooms>,
}

fn work(planner: Arc<dyn Model>, worker: Arc<dyn Model>, judge: Arc<Judges>) -> Work {
    let (dir, place) = place();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    std::fs::write(dir.path().join("p/PLAN.md"), PLAN).unwrap();
    let house = Arc::new(Rooms { dir: dir.path().into(), planner, worker, judge, user: User::new(Answer::Yes), told: Mutex::default() });
    let desk = Desk::new(open(&place), &dir.path().join("p"), "/goal ", Some(house.clone()));
    Work { dir, place, desk, house }
}

impl Work {
    async fn over(&self) {
        tokio::time::timeout(Duration::from_secs(60), self.desk.rests()).await.unwrap_or_else(|_| panic!("{:?}", self.house.told.lock().unwrap()));
    }
    fn graph(&self) -> Graph {
        open(&self.place).earlier(TaskId(1)).unwrap().unwrap().graph().unwrap()
    }
    fn state(&self) -> TaskState {
        open(&self.place).tasks().unwrap()[0].state
    }
}

/// The number of the item with these words, from the record that the planner gets.
fn number(told: &str, words: &str) -> i64 {
    let line = told.lines().rev().find(|l| l.starts_with('#') && l.contains(words)).unwrap_or_else(|| panic!("no {words} in {told}"));
    line[1..].split(' ').next().unwrap().parse().unwrap()
}

/// Writes what its item says. The tests are run by an item of their own.
fn worker() -> Arc<Does> {
    Does::new(|r, _| {
        let told = all(r);
        let write = |name: &str, sign: &str| one("Write", json!({"file_path": name, "content": format!("echo $(($1 {sign} $2))\n")}));
        Ok(match (replies(r), told.split("Your item").nth(1).unwrap_or_default().lines().nth(1).unwrap_or_default()) {
            (0, i) if i.contains("add.sh") => write("add.sh", "+"),
            (0, i) if i.contains("sub.sh") => write("sub.sh", "-"),
            (0, i) if i.contains("Run the tests") => one("Write", json!({"file_path": "test.sh", "content": "test $(sh add.sh 2 3) = 5 && test $(sh sub.sh 5 3) = 2 && echo ALL-RIGHT\n"})),
            (1, i) if i.contains("Run the tests") => bash("sh ./test.sh"),
            // It does nothing and says so, and then the item is blocked.
            (_, i) if i.contains("mul.sh") => says("There is no time for that."),
            (1 | 2, _) => hand_in("It is there."),
            _ => says("ok"),
        })
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_is_brought_to_completion_and_tested_from_one_sentence() {
    let planner = Does::new(|r, _| {
        let told = all(r);
        Ok(match replies(r) {
            _ if told.contains("came to no end") && !told.contains("The item #") && replies(r) == 0 => {
                one("GoalPlan", json!({"action": "drop", "id": number(&told, "mul.sh"), "why": "The plan puts it off until there is time"}))
            }
            0 if !told.contains("add.sh") => one("Read", json!({"file_path": "PLAN.md"})),
            1 if told.contains("Read") && !told.contains("Write mul.sh") => misan_testkit::calls(&[
                ("GoalPlan", json!({"action": "item", "text": "Write add.sh"})),
                ("GoalPlan", json!({"action": "item", "text": "Write sub.sh"})),
                ("GoalPlan", json!({"action": "item", "text": "Write mul.sh"})),
            ]),
            0 if told.contains("no test ran") && !told.contains("Run the tests") => item("Run the tests and repair what fails"),
            _ => says("All is planned."),
        })
    });
    // It judges by what it is told of the tests.
    let judge = Judges::says(|a| {
        let ran = a.text.contains("Call ") && a.text.contains("sh ./test.sh\nIt ended without an error. No agent changed or ran anything after it began. The end of its output:\n  | ALL-RIGHT");
        a.answer(if ran { &[] } else { &[(1, "no test ran")] }, false)
    });
    let w = work(planner.clone(), worker(), judge.clone());
    // 5. Nothing has to be said about how it is proven, and nothing is asked before it begins.
    let begun = w.desk.command(SENTENCE).await.unwrap();
    assert!(begun.contains(SENTENCE) && begun.contains("another agent judges it") && begun.contains("It begins now."), "{begun}");
    w.over().await;
    let show = w.desk.command("show 1").await.unwrap();
    assert_eq!(w.state(), TaskState::Done, "{show}\n{:?}", w.house.told.lock().unwrap());

    // 2. The planner was told to read the plan and to end with its tests, and the items are its points.
    let first = format!("{:?}", planner.sent.lock().unwrap()[0].2);
    assert!(first.contains("find it and read it before the first item") && first.contains("the last item comes after all others: run the tests") && first.contains(SENTENCE), "{first}");
    let items: Vec<_> = w.graph().nodes.into_iter().filter(|n| n.kind == Kind::Item).map(|n| (n.text, n.state)).collect();
    let is = |t: &str, s| (t.to_string(), s);
    assert_eq!(items, [is("Write add.sh", State::Done), is("Write sub.sh", State::Done), is("Write mul.sh", State::Dropped), is("Run the tests and repair what fails", State::Done)]);
    // 1 and 3. The judge measures by the sentence, sees why an item was dropped, and the test as it ran. Before it ran, it heard that none did.
    let asked = judge.asked.lock().unwrap();
    assert_eq!(asked.len(), 2, "{show}");
    assert!(asked.iter().all(|a| a.text.contains(SENTENCE) && a.text.contains("dropped: Write mul.sh. Why: The plan puts it off until there is time")), "{}", asked[0].text);
    assert!(asked[0].text.contains("No agent ran anything that looks like tests"), "{}", asked[0].text);
    // 4.
    assert!(show.contains("Work items: 3 of 3 done.\n- #2 [done] Write add.sh\n") && show.contains("[done] Run the tests"), "{show}");
}

/// 2. As long as an item came to no end and nobody decided about it, no proof is looked at, however sure the planner is.
#[tokio::test(flavor = "multi_thread")]
async fn the_goal_does_not_end_while_an_item_is_neither_done_nor_dropped() {
    let planner = Does::new(|r, _| Ok(match replies(r) {
        0 if !all(r).contains("Write mul.sh") => item("Write mul.sh"),
        _ => says("All is done."),
    }));
    let judge = Judges::agrees();
    let w = work(planner.clone(), worker(), judge.clone());
    w.desk.command(SENTENCE).await.unwrap();
    w.over().await;
    let show = w.desk.command("show 1").await.unwrap();
    assert_eq!((w.state(), judge.count()), (TaskState::NeedsUser, 0), "{show}");
    assert!(show.contains("These items came to no end: #2.") && show.contains("- #2 [blocked] Write mul.sh"), "{show}");
    assert!(planner.last().contains("These items came to no end: #2."), "{}", planner.last());
    assert!(w.dir.path().join("p/PLAN.md").exists());
}

/// A test that ran before the last change, or that failed, is told as that.
#[tokio::test(flavor = "multi_thread")]
async fn the_judge_hears_of_a_test_that_failed_or_is_older_than_the_last_change() {
    let planner = Does::new(|r, _| Ok(match replies(r) {
        0 if !all(r).contains("Do both") => item("Do both"),
        _ => says("All is planned."),
    }));
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("echo OLD-RUN; true # test"),
        1 => bash("echo BAD-RUN; false # tests"),
        2 => one("Write", json!({"file_path": "a.txt", "content": "changed"})),
        3 => hand_in("All tests pass."),
        _ => says("ok"),
    }));
    let judge = Judges::agrees();
    let w = work(planner, worker, judge.clone());
    w.desk.command(SENTENCE).await.unwrap();
    w.over().await;
    let text = judge.asked.lock().unwrap()[0].text.clone();
    assert!(text.contains("echo BAD-RUN; false # tests\nIt FAILED. Files were changed AFTER it"), "{text}");
    assert!(text.contains("echo OLD-RUN; true # test\nIt ended without an error. Files were changed AFTER it"), "{text}");
    // A command can change files too, and nobody can tell, so it is named. The user reads the same.
    let after = "1 other command ran after it began and may have changed something: echo BAD-RUN; false # tests";
    assert!(text.contains(after), "{text}");
    let show = w.desk.command("show 1").await.unwrap();
    assert!(show.contains("call 1 ended without an error: echo OLD-RUN; true # test. Files were changed") && show.contains(after) && show.contains("call 2 FAILED: echo BAD-RUN"), "{show}");
}

#[test]
fn a_sentence_is_a_goal_and_a_mistake_in_typing_is_none() {
    let Order::Set(w) = Order::read(SENTENCE).unwrap() else { panic!() };
    assert_eq!((w.goal.as_str(), w.proof), (SENTENCE, None));
    assert!(matches!(Order::read("fix all of it\ncheck: make test").unwrap(), Order::Set(Wanted { proof: Some(_), .. })));
    for mistake in ["stopp", "stopp 1", "pasue 1 now", "everything"] {
        assert!(Order::read(mistake).unwrap_err().contains("There is no"), "{mistake}");
    }
}
