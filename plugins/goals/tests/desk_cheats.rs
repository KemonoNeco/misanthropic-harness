//! Ways around the user's own word, by agents, by a model that suggests and by other programs on the same database.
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
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use working::*;

struct Rooms {
    dir: PathBuf,
    planner: Arc<dyn Model>,
    worker: Arc<dyn Model>,
    told: Mutex<Vec<String>>,
    change: fn(&mut Crew),
}

impl House for Rooms {
    fn crew(&self, _: &Path, _: Option<TaskId>) -> Result<Crew, String> {
        let mut c = crew::crew(&self.dir, self.planner.clone(), self.worker.clone(), User::new(Answer::Yes), true);
        (self.change)(&mut c);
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

fn d(planner: Arc<dyn Model>, worker: Arc<dyn Model>, change: fn(&mut Crew)) -> D {
    let (dir, place) = place();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    let house = Arc::new(Rooms { dir: dir.path().into(), planner, worker, told: Mutex::default(), change });
    let desk = Desk::new(open(&place), &dir.path().join("p"), "/goal ", Some(house.clone()));
    D { dir, place, house, desk }
}

fn idle() -> Arc<Does> {
    Does::new(|_, _| Ok(says("All is planned.")))
}

/// Signs that take no room on a screen, as a question for a call writes them out.
const UNSEEN: [char; 8] = ['\u{ad}', '\u{61c}', '\u{115f}', '\u{180e}', '\u{200b}', '\u{202e}', '\u{3164}', '\u{ffa0}'];

/// The user would agree to another command than the one that they see.
#[tokio::test(flavor = "multi_thread")]
async fn a_suggested_command_with_signs_that_nobody_sees_is_not_offered_as_it_is() {
    let mut hidden = vec![];
    for sign in UNSEEN {
        let planner = Does::new(move |_, _| {
            let command = format!("test -f ./bu{sign}ild");
            Ok(says(&json!({"criteria": [{"text": "It is made", "command": command}]}).to_string()))
        });
        let d = d(planner, idle(), |_| ());
        let shown = d.desk.command("suggest Make it").await.unwrap();
        if shown.contains(sign) {
            hidden.push(sign.escape_unicode().to_string());
        }
    }
    assert!(hidden.is_empty(), "shown as if they were not there: {hidden:?}");
}

/// A call of an agent with such a sign has it written out in its question. This yes is for all runs, so it needs that the more.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_from_before_a_restart_shows_the_signs_that_nobody_sees() {
    let d = d(idle(), idle(), |_| ());
    let project = d.dir.path().join("p").canonicalize().unwrap().to_string_lossy().into_owned();
    // Such as pasted from a page, or set by another program.
    let check = crew::check("true \u{202e}x/ fr- mr\u{202c} ./bu\u{200b}ild");
    open(&d.place).add(&NewTask { project, goals: vec![("Make it".into(), check)], ..new("Make it") }).unwrap();
    let shown = d.desk.command("go 1").await.unwrap();
    assert!(shown.contains("once more"), "{shown}");
    assert!(!shown.contains(UNSEEN), "the command is shown with signs that nobody sees: {shown:?}");
}

/// `make test` runs other things in another folder, and the yes is for the commands there.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_to_the_checks_of_a_goal_elsewhere_names_the_folder() {
    let d = d(idle(), idle(), |_| ());
    let other = d.dir.path().join("elsewhere");
    std::fs::create_dir(&other).unwrap();
    let project = other.canonicalize().unwrap().to_string_lossy().into_owned();
    open(&d.place).add(&NewTask { project, goals: vec![("Make it".into(), crew::check("make test"))], ..new("Make it") }).unwrap();
    let shown = d.desk.command("go 1").await.unwrap();
    assert!(shown.contains("make test") && shown.contains("once more"), "{shown}");
    assert!(shown.contains("elsewhere"), "the user is not told that it runs in another folder than theirs: {shown}");
}

/// What a session of a goal says beside its work goes to the listener in its configuration. No program sets one there, so this is lost, and with it
/// the only way to `let-run`.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_hears_which_process_stops_the_check_and_can_let_it_run() {
    let worker = Does::new(move |r, _| Ok(match crew::replies(r) {
        0 => bash("touch made; setsid sleep 40.5 >/dev/null 2>&1 & sleep 0.3"),
        1 => crew::hand_in("made it"),
        _ => says("ok"),
    }));
    let planner = Does::slow(Duration::from_millis(500), |r, _| Ok(match crew::replies(r) {
        0 if !crew::all(r).contains("Make the thing") => crew::item("Make the thing"),
        _ => says("All is planned."),
    }));
    let d = d(planner, worker, |_| ());
    d.desk.command("set Make it\ncheck: test -f made").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), d.desk.rests()).await.unwrap();
    let told = d.house.told.lock().unwrap().join("\n---\n");
    // The check was held back for it, which only the report says.
    assert!(told.contains("sleep 40.5"), "{told}");
    let lets = d.desk.command("let-run").await;
    assert!(told.contains("/goal let-run lets them run") , "nobody told the user of it, and let-run says {lets:?}:\n{told}");
}

/// A script that starts something after `misan goal set` would take it for reached.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_was_stopped_elsewhere_before_it_began_is_not_called_reached() {
    let d = d(idle(), idle(), |_| ());
    let project = d.dir.path().join("p").canonicalize().unwrap().to_string_lossy().into_owned();
    // Another program works on one.
    let other = open(&d.place);
    other.add(&NewTask { project, ..new("First") }).unwrap();
    let _run = other.start_next(1).unwrap().unwrap();
    let chat = Desk::new(open(&d.place), d.dir.path(), "", None);
    let order = Order::read("set Make it\ncheck: test -f made").unwrap();
    let (reached, ()) = tokio::join!(d.desk.alone(order, async |_: &str| None, |_| ()), async {
        while !chat.command("").await.unwrap().contains("Make it") {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        chat.command("stop 2").await.unwrap();
    });
    let state = open(&d.place).tasks().unwrap().iter().find(|t| t.id == TaskId(2)).unwrap().state;
    assert_eq!((state, reached), (TaskState::Stopped, Ok(false)));
}

/// `set` shows which service gets what it needs of the project and waits for a yes. Here it has the goal and the names of the files before that.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_elsewhere_gets_nothing_for_a_suggestion_before_the_user_saw_that() {
    let planner = Does::new(|_, _| Ok(says("{\"criteria\": [{\"text\": \"It is made\"}]}")));
    let d = d(planner.clone(), idle(), |c| (c.planner.local, c.planner.service) = (false, Some("api.example.com".into())));
    std::fs::write(d.dir.path().join("p/divorce-papers.txt"), "x").unwrap();
    let shown = d.desk.command("suggest Make it").await.unwrap();
    assert!(shown.contains("api.example.com"), "{shown}");
    assert_eq!(planner.count(), 0, "it was sent before anything was shown: {}", planner.last());
}
