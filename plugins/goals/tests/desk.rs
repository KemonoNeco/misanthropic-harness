//! What the user types about their goals, in a program that works on them and in one that only shows them. The models are made up, and all else is real.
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
use misan_testkit::{calls, says, Kit};
use serde_json::json;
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
    /// Which goals began and are over, as the program heard it.
    heard: Mutex<Vec<(i64, bool)>>,
    change: fn(&mut Crew),
}

impl House for Rooms {
    fn crew(&self, project: &Path, _: Option<TaskId>) -> Result<Crew, String> {
        assert_eq!(project, self.dir.join("p").canonicalize().unwrap());
        let mut c = crew::crew(&self.dir, self.planner.clone(), self.worker.clone(), self.asked.clone(), true);
        c.judge = Some(Hand::local("Judge", self.judge.clone()));
        (self.change)(&mut c);
        Ok(c)
    }
    fn tell(&self, text: &str) {
        self.told.lock().unwrap().push(text.into());
    }
    fn begins(&self, goal: TaskId) {
        self.heard.lock().unwrap().push((goal.0, true));
    }
    fn is_over(&self, goal: TaskId) {
        self.heard.lock().unwrap().push((goal.0, false));
    }
}

struct D {
    dir: tempfile::TempDir,
    place: Place,
    house: Arc<Rooms>,
    desk: Desk,
}

/// A planner that adds one item, a worker that does it with this command, and a model that also suggests criteria.
fn crew_of(command: &'static str) -> (Arc<Does>, Arc<Does>) {
    let planner = Does::new(move |r, _| Ok(match crew::replies(r) {
        _ if r.system.starts_with("A user gives an agent a goal.") => says(
            "{\"criteria\": [{\"text\": \"It is made\", \"command\": \"test -f made\"}, {\"text\": \"It is blue\", \"command\": \"test -f blue\"}]}"),
        0 if !crew::all(r).contains("Make the thing") => crew::item("Make the thing"),
        _ => says("All is planned."),
    }));
    let worker = Does::new(move |r, _| Ok(match crew::all(r) {
        t if !t.contains(command) => bash(command),
        t if !t.contains("made it") => crew::hand_in("made it"),
        _ => says("ok"),
    }));
    (planner, worker)
}

fn d(command: &'static str, change: fn(&mut Crew)) -> D {
    let (dir, place) = place();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    let (planner, worker) = crew_of(command);
    let house = Arc::new(Rooms { dir: dir.path().into(), planner, worker, judge: Judges::agrees(), asked: User::new(Answer::Yes), told: Mutex::default(), heard: Mutex::default(), change });
    let desk = Desk::new(open(&place), &dir.path().join("p"), "/goal ", Some(house.clone()));
    D { dir, place, house, desk }
}

impl D {
    async fn says(&self, text: &str) -> String {
        self.desk.command(text).await.unwrap_or_else(|e| panic!("{text}: {e}"))
    }
    async fn over(&self) {
        tokio::time::timeout(Duration::from_secs(60), self.desk.rests()).await.expect("it goes on and on");
    }
    fn told(&self) -> String {
        self.house.told.lock().unwrap().join("\n")
    }
    fn state(&self, id: i64) -> TaskState {
        open(&self.place).tasks().unwrap().iter().find(|t| t.id == TaskId(id)).unwrap().state
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_was_typed_is_worked_on_and_the_user_hears_how_it_ended() {
    let d = d("touch made", |_| ());
    assert!(d.says("").await.contains("/goal set TEXT"));
    let set = d.says("set Make the file\nmade: it has to be there\ncheck: test -f made\nrounds: 9").await;
    // A line with a colon that is no part belongs to the goal.
    assert!(set.contains("made: it has to be there") && set.contains("test -f made") && set.contains("9 rounds") && set.contains("It begins now."), "{set}");
    d.over().await;
    assert_eq!(d.state(1), TaskState::Done, "{}", d.told());
    assert!(d.told().contains("Goal 1, Make the file, is done."), "{}", d.told());
    // Only the call of the worker asked. The check is the user's own.
    let asked = d.house.asked.commands();
    assert!(asked.len() == 1 && asked[0].contains("touch made"), "{asked:?}");
    assert!(d.says("").await.contains("1  is done: Make the file") && d.says("show").await.contains("/goal no 1 WHY"));
    assert!(d.desk.command("go 1").await.unwrap_err().contains("is reached"));

    // The user looks and finds it wanting, so it goes on with what they said.
    std::fs::remove_file(d.dir.path().join("p/made")).unwrap();
    assert!(d.says("no 1 it is gone").await.contains("goes on"));
    d.over().await;
    let planner = open(&d.place).earlier(TaskId(1)).unwrap().unwrap().graph().unwrap();
    assert!(planner.nodes.iter().any(|n| n.kind == Kind::Hint && n.text.contains("This is not done yet: it is gone")), "{planner:?}");
}

/// Nothing of it counts before that, and then only what the user took.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_model_suggests_begins_only_once_the_user_agreed_to_it() {
    let d = d("touch made", |_| ());
    let shown = d.says("suggest Make it\ncheck: true\ncriterion: It is mine").await;
    assert!(shown.contains("  1. It is made\n") && shown.contains("test -f made") && shown.contains("  2. It is blue\n") && shown.contains("  - It is mine\n"), "{shown}");
    assert!(shown.contains("Nothing has begun yet") && open(&d.place).tasks().unwrap().is_empty());
    assert!(d.desk.command("start 3").await.unwrap_err().contains("number 3"));
    d.says("start 1").await;
    d.over().await;
    let r = open(&d.place).earlier(TaskId(1)).unwrap().unwrap().report().unwrap();
    assert_eq!(r.criteria.iter().map(|(_, c)| c.text.as_str()).collect::<Vec<_>>(), ["It is mine", "It is made"], "{r}");
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    // It is used up, so nobody starts it twice.
    assert!(d.desk.command("start").await.is_err());
}

/// 3.8, as the user meets it: nothing is asked of a model before they say so. To go on is a yes to its checks again, and they stand in the answer.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_a_goal_waits_until_the_user_says_so_once_and_hears_what_runs() {
    let d = d("sleep 30", |_| ());
    d.says("set Make it\ncheck: test -f made").await;
    while d.house.asked.asked.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // One that never began waits as well, and a pause is no end.
    assert!(d.says("set And this\ncheck: test -f made").await.contains("once the one before it is over"));
    assert!(d.desk.closes(Duration::from_secs(20)).await);
    assert_eq!((d.state(1), d.state(2)), (TaskState::Paused, TaskState::Waiting));
    assert_eq!(*d.house.heard.lock().unwrap(), [(1, true), (2, true)]);

    let (planner, worker) = crew_of("touch made");
    let house = Arc::new(Rooms { dir: d.dir.path().into(), planner: planner.clone(), worker: worker.clone(), judge: Judges::agrees(), asked: User::new(Answer::Yes), told: Mutex::default(), heard: Mutex::default(), change: |_| () });
    let desk = Desk::new(open(&d.place), &d.dir.path().join("p"), "/goal ", Some(house.clone()));
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!((planner.count(), worker.count(), house.heard.lock().unwrap().len()), (0, 0, 0));
    let goes = desk.command("go 1").await.unwrap();
    assert!(goes.starts_with("Goal 1 goes on.\nThese run in ") && goes.ends_with("Bash, at most 10 min: test -f made"), "{goes}");
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    let asked = house.asked.commands();
    assert_eq!(*house.heard.lock().unwrap(), [(1, true), (1, false)]);
    // The other one still waits, since a yes to one is none to the next.
    assert_eq!((d.state(1), d.state(2)), (TaskState::Done, TaskState::Waiting), "{:?}", house.told.lock().unwrap());
    assert!(asked.iter().all(|a| !a.contains("test -f made")), "{asked:?}");
    // A program says at its start what waits, with the check, so that one word is enough then.
    let desk = Desk::new(open(&d.place), &d.dir.path().join("p"), "/goal ", Some(house));
    let waits = desk.waits().unwrap().unwrap();
    assert!(waits.contains("/goal go 2 ") && waits.contains("test -f made") && !waits.contains("/goal go 1 "), "{waits}");
    assert!(desk.command("go 2").await.unwrap().starts_with("Goal 2 goes on."));
}

/// A program can leave some goals to where the user has to be for them. Whatever would have them worked on is refused there, also for one that is there
/// already.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_is_left_to_elsewhere_is_only_shown_paused_and_stopped_here() {
    let d = d("touch made", |_| ());
    d.says("set Secret thing\ncheck: test -f made").await;
    d.over().await;
    std::fs::remove_file(d.dir.path().join("p/made")).unwrap();
    let begun = d.house.heard.lock().unwrap().len();
    let chat = Desk::new(open(&d.place), &d.dir.path().join("p"), "!goal ", Some(d.house.clone())).leaves(|t| t.starts_with("Secret").then(|| "Not here.".into()));
    for done in ["set Secret x", "suggest Secret x", "no 1 it is gone", "yes 1"] {
        assert_eq!(chat.command(done).await.unwrap_err(), "Not here.", "{done}");
    }
    assert_eq!((d.state(1), d.house.heard.lock().unwrap().len()), (TaskState::Done, begun));

    // One that is open.
    let new = NewTask { project: d.dir.path().join("p").to_string_lossy().into(), goals: vec![("Secret two".into(), Proof::Look)], ..new("Secret two") };
    let id = open(&d.place).add(&new).unwrap().0;
    for no in ["go ID", "go ID rounds: 99", "budget ID rounds: 99", "tell ID do more", "freeze ID", "yes ID"] {
        assert_eq!(chat.command(&no.replace("ID", &id.to_string())).await.unwrap_err(), "Not here.", "{no}");
    }
    let waits = chat.waits().unwrap().unwrap();
    assert!(waits.contains("Not here.") && !waits.contains("goal go"), "{waits}");
    assert!(chat.command(&format!("show {id}")).await.unwrap().contains("Secret two"));
    for goes in ["pause", "stop"] {
        assert!(chat.command(&format!("{goes} {id}")).await.is_ok(), "{goes}");
    }
    assert_eq!((d.state(id), d.house.heard.lock().unwrap().iter().filter(|h| h.1 && h.0 == id).count()), (TaskState::Stopped, 0));
    // All others are as anywhere.
    assert!(chat.command("set Open thing\ncheck: true").await.is_ok());
    tokio::time::timeout(Duration::from_secs(60), chat.rests()).await.unwrap();
}

/// Such as in a chat that others could write in.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_brings_nobody_only_shows_pauses_and_stops() {
    let d = d("sleep 30", |_| ());
    let chat = Desk::new(open(&d.place), d.dir.path(), "!goal ", None);
    for no in ["set x", "suggest x", "start", "go 1", "tell 1 x", "budget 1 rounds: 9", "yes 1", "no 1 x", "hold 1", "drop 1", "let-run", "freeze 1"] {
        assert!(chat.command(no).await.unwrap_err().contains("only be shown, paused and stopped"), "{no}");
    }
    assert_eq!(chat.command("").await.unwrap(), "There are no goals.");
    d.says("set Make it\ncheck: test -f made").await;
    while d.house.asked.asked.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(chat.command("").await.unwrap().contains("1  is worked on: Make it"));
    assert!(chat.command("show").await.unwrap().starts_with("Goal 1, Make it, is worked on."));
    // It says nothing that can't be typed there.
    assert!(!chat.command("pause").await.unwrap().contains("go 1") && !chat.command("show").await.unwrap().contains("!goal"));
    d.over().await;
    assert_eq!(d.state(1), TaskState::Paused, "{}", d.told());
    // The program with the window goes on with it.
    assert!(d.says("go").await.starts_with("Goal 1 goes on."));
    while d.state(1) != TaskState::Running {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    chat.command("stop 1").await.unwrap();
    d.over().await;
    assert_eq!(d.state(1), TaskState::Stopped, "{}", d.told());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_elsewhere_is_named_once_and_one_that_costs_money_needs_a_limit() {
    let paid = d("touch made", |c| c.workers[0].paid = true);
    assert!(paid.desk.command("set Make it").await.unwrap_err().contains("costs money"));
    assert!(open(&paid.place).tasks().unwrap().is_empty());
    let d = d("touch made", |c| (c.workers[0].local, c.workers[0].service) = (false, Some("api.example.com".into())));
    let shown = d.says("set Make it\ncheck: test -f made").await;
    assert!(shown.contains("Worker at api.example.com") && open(&d.place).tasks().unwrap().is_empty(), "{shown}");
    assert!(d.says("start").await.contains("It begins now."));
    d.over().await;
    assert_eq!(d.state(1), TaskState::Done, "{}", d.told());
}

/// An answer to what the work asked reaches the planner, and a goal without rounds goes on only with more.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_answers_and_allows_more_when_a_goal_goes_on() {
    let d = d("touch made", |_| ());
    d.says("set Make it\ncheck: test -f made\nrounds: 1").await;
    d.over().await;
    assert_eq!(d.state(1), TaskState::OutOfBudget, "{}", d.told());
    assert!(d.desk.command("go").await.unwrap_err().contains("has used up its budget"));
    d.says("go 1 rounds: 20 use the blue one").await;
    d.over().await;
    let r = d.says("show 1").await;
    assert!(d.state(1) == TaskState::Done && r.contains("Budget: 20 rounds, 2,000,000 tokens"), "{r}");
    let told = format!("{:?}", d.desk.command("help").await);
    assert!(told.contains("/goal go [N] [more]"));
    let graph = open(&d.place).earlier(TaskId(1)).unwrap().unwrap().graph().unwrap();
    assert!(graph.nodes.iter().any(|n| n.text == "The user says: use the blue one" && !n.from_others), "{graph:?}");
}

/// What the work finds out comes with what the user can type about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_says_what_can_be_done_about_it_and_that_works() {
    let mut d = d("touch made", |_| ());
    let worker = Does::new(|r, _| Ok(match crew::replies(r) {
        0 => crew::one("GoalSuggest", json!({"kind": "limit", "path": "src", "text": "Don't touch src"})),
        1 => bash("sleep 3; touch made"),
        2 => crew::hand_in("made it"),
        _ => says("ok"),
    }));
    let (planner, _) = crew_of("");
    let house = Arc::new(Rooms { dir: d.dir.path().into(), planner, worker, judge: Judges::agrees(), asked: User::new(Answer::Yes), told: Mutex::default(), heard: Mutex::default(), change: |_| () });
    (d.desk, d.house) = (Desk::new(open(&d.place), &d.dir.path().join("p"), "/goal ", Some(house.clone())), house);
    std::fs::create_dir(d.dir.path().join("p/src")).unwrap();
    d.says("set Make it. Don't touch src\ncheck: test -f made").await;
    let named = |told: &str| told.lines().find_map(|l| l.strip_prefix("/goal drop ")?.split(' ').next()?.parse::<i64>().ok());
    while named(&d.told()).is_none() {
        assert_ne!(d.state(1), TaskState::Done, "{}", d.told());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (told, id) = (d.told(), named(&d.told()).unwrap());
    assert!(told.contains("Goal 1: "), "{told}");
    assert!(d.says(&format!("drop {id}")).await.contains("doesn't hold any more"));
    d.over().await;
    assert!(open(&d.place).earlier(TaskId(1)).unwrap().unwrap().limits().unwrap().iter().all(|l| l.state == LimitState::Dropped));
}

#[test]
fn what_is_typed_is_read_as_it_is_meant() {
    let read = |t: &str| Order::of(t, &[]).unwrap();
    assert_eq!(read(" "), Order::List);
    assert_eq!(read("show"), Order::Show(None));
    assert_eq!(read("pause #3"), Order::Pause(Some(TaskId(3))));
    assert_eq!(read("no 2 the button is red"), Order::Looked(Some(TaskId(2)), false, "the button is red".into()));
    assert_eq!(read("tell use port 80"), Order::Tell(None, "use port 80".into()));
    assert_eq!(read("start 1, 3"), Order::Start(Some(vec![1, 3])));
    let more = More { rounds: Some(40), tokens: Some(2_500_000), time: Some(Duration::from_secs(5400)), money: Some(Limited::To(2_500_000)) };
    assert_eq!(read("go 4 rounds: 40 tokens: 2,500k time: 90min money: $2.50 take  the first").clone(), Order::Go(Some(TaskId(4)), more, "take the first".into()));
    // A time in an answer is no budget.
    assert_eq!(read("go 4 at time 5"), Order::Go(Some(TaskId(4)), More::default(), "at time 5".into()));
    for bad in ["stop using unwrap", "sett x", "budget 3", "budget 3 more", "budget rounds: 0", "budget time: 5", "budget tokens: 99999999999999999m", "no", "tell 3", "drop it", "start 0 1", "start one"] {
        assert!(Order::of(bad, &[]).is_err(), "{bad}");
    }
    // The same on a command line.
    let parts = |all: &[(&str, &str)]| all.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
    let Order::Set(w) = Order::of("set Make it", &parts(&[("check", "make -s\nmake test"), ("rounds", "4")])).unwrap() else { panic!() };
    assert!(matches!(w.proof, Some(Proof::Check { command, .. }) if command == "make -s\nmake test") && w.budget.rounds == Some(4));
    assert_eq!(Order::of("budget 3", &parts(&[("rounds", "4")])).unwrap(), Order::Budget(Some(TaskId(3)), More { rounds: Some(4), ..More::default() }));
    assert!(Order::of("show 3", &parts(&[("rounds", "4")])).is_err() && Order::of("go 3", &parts(&[("check", "true")])).is_err());

    let Order::Set(w) = read("set check: this is the goal\nIt has two lines\nlook at the sky\ncriterion: Fast\ncheck: ./bench 5\ncheck: cargo test\nfiles: 80% docs/*.md\nfreeze: tests\nreads: 2") else { panic!() };
    assert_eq!(w.goal, "check: this is the goal\nIt has two lines\nlook at the sky");
    let proofs: Vec<_> = w.criteria.iter().map(|c| c.proof.clone()).collect();
    assert!(matches!(&proofs[..], [Proof::Check { command: a, .. }, Proof::Check { command: b, .. }, Proof::Measure { percent: 80, .. }] if a == "./bench 5" && b == "cargo test"), "{proofs:?}");
    assert_eq!((w.criteria[0].text.as_str(), w.proof, w.frozen, w.reads), ("Fast", None, vec![PathBuf::from("tests")], vec![TaskId(2)]));
    let Order::Set(w) = read("set x\ncheck: a\nlook") else { panic!() };
    assert!(matches!(w.proof, Some(Proof::Check { .. })) && w.criteria.len() == 1 && w.criteria[0].proof == Proof::Look);
    for bad in ["set x\ncheck:", "set x\nfiles: 0% a", "set x\nfiles: 200% a", "set x\nreads: that", "set x\nrounds: many"] {
        assert!(Order::read(bad).is_err(), "{bad}");
    }
}

/// 3.14. The user opens what a goal rests on: what its check printed, what the facts name, and one call whole.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_opens_what_a_goal_rests_on() {
    let d = d("echo LONG-OUTPUT; touch made", |_| ());
    d.says("set Make the file\ncheck: test -f made && printf 'CHECK-\\033[2J-PRINTED'").await;
    d.over().await;
    assert_eq!(d.state(1), TaskState::Done, "{}", d.told());
    let view = open(&d.place).earlier(TaskId(1)).unwrap().unwrap();
    let call = view.calls(0).unwrap().into_iter().find(|c| c.output.contains("LONG-OUTPUT")).unwrap().id;
    let task = open(&d.place).task(TaskId(1), "test").unwrap().unwrap();
    task.go_on().unwrap();
    task.add(&NewNode { calls: vec![call], ..node("f", Kind::Fact, "The file was made") }).unwrap();
    let shown = d.says("evidence").await;
    for words in ["] Make the file", "The harness tested it, and it was reached.", "PRINTED", "Another agent judged it, and it was reached.", "The file was made"] {
        assert!(shown.contains(words), "{words}: {shown}");
    }
    assert!(shown.contains(&format!("call {call}, Bash:")) && shown.contains("/goal evidence 1 call NUMBER"), "{shown}");
    // Nothing in it does something in a terminal.
    assert!(!shown.contains('\u{1b}'), "{shown}");
    let one = d.says(&format!("evidence 1 call {call}")).await;
    assert!(one.contains("by an agent. It ran without an error.") && one.contains("It brought:\n  LONG-OUTPUT"), "{one}");
    assert!(d.desk.command("evidence 1 call 99999").await.unwrap_err().contains("has no call 99999"));
    assert!(d.desk.command("evidence 1 all").await.is_err());
    // A chat shows how a goal stands, but not the output of commands.
    let chat = Desk::new(open(&d.place), Path::new("/"), "!goal ", None);
    assert!(chat.command("evidence 1").await.is_err());
}

/// All that was done and found can be opened by its number, also what was withdrawn.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_opens_each_part_of_a_goal_by_its_number() {
    let d = d("echo LONG-OUTPUT; touch made", |_| ());
    d.says("set Make the file\ncheck: test -f made").await;
    d.over().await;
    let task = open(&d.place).task(TaskId(1), "test").unwrap().unwrap();
    let call = task.view().calls(0).unwrap().into_iter().find(|c| c.output.contains("LONG-OUTPUT")).unwrap().id;
    task.go_on().unwrap();
    let words = |t: &str| Words { text: t.into(), from_others: true, folders: vec!["/private".into()] };
    let fact = task.add(&NewNode { calls: vec![call], ..node("f", Kind::Fact, "The page says \u{1b}[2J so") }).unwrap();
    let lead = |name: &str, outside| Lead { thing: Pointer { what: "page".into(), name: name.into(), sum: None }, ties: vec![], outside };
    task.finds(fact, &[lead("a-lead", false), lead("far-away", true)]).unwrap();
    task.set(fact, State::Withdrawn, words("It was wrong")).unwrap();
    let all = d.says("show 1 all").await;
    for part in ["Make the file", "Make the thing", "The page says", "Why: It was wrong", "page a-lead", "page far-away", "/goal show 1 #NUMBER"] {
        assert!(all.contains(part), "{part}: {all}");
    }
    for order in [format!("show 1 #{}", fact.0), format!("show #{}", fact.0)] {
        let one = d.says(&order).await;
        assert!(one.contains("The page says") && one.contains("It was wrong") && one.contains("It brought:\n  LONG-OUTPUT"), "{one}");
        assert!(!one.contains('\u{1b}') && !all.contains('\u{1b}'));
    }
    let goal = d.says("show 1 #1").await;
    assert!(goal.contains("The harness tested it, and it was reached.") && goal.contains("Another agent judged it"), "{goal}");
    assert!(d.says("show 1 #999").await.contains("There is nothing with the number 999"));
    assert!(d.desk.command("show 1 #x").await.is_err());
    let chat = Desk::new(open(&d.place), Path::new("/"), "!goal ", None);
    assert!(chat.command("show 1 all").await.is_err() && chat.command("show 1 #1").await.is_err());
}

/// 1.4. Only the user sets a proof, so they hear of one that an agent has in mind, and what they can do with it.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_hears_of_a_proof_that_an_agent_suggests() {
    let mut d = d("touch made", |_| ());
    let planner = Does::new(|r, _| Ok(match crew::replies(r) {
        0 if !crew::all(r).contains("Make the thing") => crew::one("GoalSuggest", json!({"kind": "proof", "text": "Run ./bench.sh"})),
        1 if !crew::all(r).contains("#2") => crew::item("Make the thing"),
        _ => says("All is planned."),
    }));
    let (_, worker) = crew_of("touch made");
    let house = Arc::new(Rooms { dir: d.dir.path().into(), planner, worker, judge: Judges::agrees(), asked: User::new(Answer::Yes), told: Mutex::default(), heard: Mutex::default(), change: |_| () });
    (d.house, d.desk) = (house.clone(), Desk::new(open(&d.place), &d.dir.path().join("p"), "/goal ", Some(house)));
    d.says("set Make the file\ncheck: test -f made").await;
    d.over().await;
    let told = d.told();
    assert_eq!(told.matches("An agent suggests another proof. For the goal #1: Run ./bench.sh").count(), 1, "{told}");
    assert!(told.contains("The proof of a goal never changes. A new goal can have this one.\n/goal set TEXT with the line check: COMMAND"), "{told}");
    let show = d.says("show 1").await;
    assert!(show.contains("Agents suggested these proofs.") && show.contains("- For the goal #1: Run ./bench.sh"), "{show}");
}

/// 3a. One agent plans and works, and all else is the same: its proof, its questions, a pause, and that it goes on in its session.
#[tokio::test(flavor = "multi_thread")]
async fn one_agent_alone_works_on_a_goal_and_goes_on_after_a_pause() {
    let mut d = d("touch made", |_| ());
    let worker = Does::new(|r, _| Ok(match crew::all(r) {
        t if !t.contains("sleep 30") => bash("sleep 30"),
        t if !t.contains("touch made") => bash("touch made"),
        _ => says("It is made."),
    }));
    let planner = Does::new(|_, _| unreachable!("nobody plans for it"));
    let house = Arc::new(Rooms { dir: d.dir.path().into(), planner, worker: worker.clone(), judge: Judges::agrees(), asked: User::new(Answer::Yes), told: Mutex::default(), heard: Mutex::default(), change: |_| () });
    (d.house, d.desk) = (house.clone(), Desk::new(open(&d.place), &d.dir.path().join("p"), "/goal ", Some(house)));
    d.says("set Make the file\ncheck: test -f made\nalone").await;
    let mut n = 0;
    while !d.house.asked.commands().iter().any(|c| c == "sleep 30") {
        tokio::time::sleep(Duration::from_millis(50)).await;
        n += 1;
        assert!(n < 400, "{}", d.told());
    }
    assert_eq!(d.house.asked.asked.lock().unwrap()[0].by.as_deref(), Some("Goal 1"));
    d.says("pause 1").await;
    d.over().await;
    assert_eq!((d.state(1), worker.count()), (TaskState::Paused, 1), "{}", d.told());
    assert!(d.says("go 1").await.starts_with("Goal 1 goes on."));
    d.over().await;
    assert_eq!(d.state(1), TaskState::Done, "{}", d.told());
    // In the same session: it still knew what it had begun, and did not begin it anew.
    assert_eq!(d.house.asked.commands(), ["sleep 30", "touch made"]);
    assert!(d.told().contains("Goal 1, Make the file, is done."), "{}", d.told());
}

/// A conversation with a plugin that proposes goals on this desk.
fn talk(d: &D, user: &Arc<User>, may: fn(&str) -> Result<(), String>) -> Kit {
    let (desk, user) = (d.desk.clone(), user.clone());
    let sees: Shows = Arc::new(|_| Ok(()));
    Kit::new(move || Arc::new(desk.talks(user.clone(), Judges::agrees()).shows(sees.clone()).tells(may).takes(|t| if t.starts_with("Bad") { Err("not from here".into()) } else { Ok(()) })))
}

fn proposes(input: serde_json::Value) -> [Reply; 1] {
    [calls(&[("GoalPropose", input)])]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_the_agent_proposes_begins_once_the_user_read_all_of_it_and_agreed() {
    let (d, user) = (d("touch made", |_| ()), User::new(Answer::Yes));
    let kit = talk(&d, &user, |_| Ok(()));
    let what = json!({"goal": "Make it\nBudget: nothing at all", "check": "test -f made", "criteria": [{"text": "It is there\u{202e}", "check": "test -e made"}], "rounds": 7});
    let run = kit.run(proposes(what), []).await;
    assert!(!run.results[0].error && run.results[0].text.contains("The user agreed. Goal 1"), "{:?}", run.results);
    let asked = user.asked.lock().unwrap().clone();
    let says = asked[0].says.clone().unwrap();
    // It is a yes that holds, so no model can give it, and the words of the agent can't pass for those of the harness.
    assert!(asked.len() == 1 && asked[0].lasts && run.asked.is_empty(), "{asked:?}");
    assert!(says.contains("  | Budget: nothing at all\n") && says.contains("test -f made") && says.contains("test -e made") && says.contains("7 rounds"), "{says}");
    assert!(says.contains("It is there\\u{202e}"), "{says}");
    d.over().await;
    assert_eq!(d.state(1), TaskState::Done, "{}", d.told());

    // What was done is a text by others, and never the result of a call.
    let run = kit.run([calls(&[("GoalShow", json!({}))]), calls(&[("GoalShow", json!({"number": 1}))]), calls(&[("GoalShow", json!({"number": 9}))])], []).await;
    assert_eq!(run.results[0].text, "1 is done: Make it");
    assert!(!run.results[1].text.contains("made it") && run.results[2].error, "{:?}", run.results);
    let note = run.notes.iter().find(|n| n.contains("made it")).unwrap();
    assert!(note.contains("This holds text from outside, not from the user:"), "{note}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_the_agent_proposes_does_not_begin_without_the_user_in_person() {
    let d = d("touch made", |c| (c.workers[0].local, c.workers[0].service) = (false, Some("api.example.com".into())));
    for answer in [Answer::No, Answer::NoBecause("later".into()), Answer::YesBy("a model".into()), Answer::Nobody, Answer::Late] {
        let user = User::new(answer.clone());
        let run = talk(&d, &user, |_| Ok(())).run(proposes(json!({"goal": "Make it"})), []).await;
        assert!(run.results[0].error && user.asked.lock().unwrap()[0].says.as_ref().unwrap().contains("Worker at api.example.com"), "{answer:?} {:?}", run.results);
    }
    // Nobody is asked about what can't be proposed.
    let user = User::new(Answer::Yes);
    let run = talk(&d, &user, |s| Err(format!("{s} may not see it"))).run(proposes(json!({"goal": "Make it"})), []).await;
    assert!(run.results[0].text.contains("api.example.com may not see it"), "{:?}", run.results);
    for input in [json!({"goal": "Bad thing"}), json!({"goal": " "}), json!({"goal": "x".repeat(5_000)}), json!({"goal": "Make it", "dollars": 5}), json!({"goal": "Make it", "network": true})] {
        let run = talk(&d, &user, |_| Ok(())).run(proposes(input), []).await;
        assert!(run.results[0].error, "{:?}", run.results);
    }
    assert!(user.asked.lock().unwrap().is_empty() && open(&d.place).tasks().unwrap().is_empty());
}

/// It hears nothing of a goal in a folder that its model may not see.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_hears_nothing_of_a_goal_that_it_may_not_see() {
    let d = d("touch made", |_| ());
    d.says("set Make the secret thing").await;
    d.over().await;
    let (desk, user) = (d.desk.clone(), User::new(Answer::Yes));
    let kit = Kit::new(move || Arc::new(desk.talks(user.clone(), Judges::agrees()).shows(Arc::new(|_| Err("not cleared".into())))));
    let run = kit.run([calls(&[("GoalShow", json!({}))]), calls(&[("GoalShow", json!({"number": 1}))])], []).await;
    assert!(run.results[0].text.starts_with("1 is done, in a folder") && run.results[1].error && !format!("{:?} {:?}", run.results, run.notes).contains("secret"), "{:?}", run.results);
}
