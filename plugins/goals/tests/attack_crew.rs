//! What an attack found and what held: attacks on several workers at the desk, and on their containers. Each test that fails shows a fault, and those that begin with `holds_` show what held.
//! Those with containers need Docker with the image `alpine:3`, and else say on the terminal that they tested nothing.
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
use misan_plugin_containers::{Containers, RUN, TOOLS};
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use working::*;

const IMAGE: &str = "alpine:3";

fn there(test: &str) -> bool {
    use std::io::Write;
    let is_there = Command::new("docker").args(["image", "inspect", IMAGE]).output().is_ok_and(|o| o.status.success());
    if !is_there {
        let _ = std::io::stderr().write_all(format!("SKIPPED {test}: it needs Docker with the image {IMAGE}\n").as_bytes());
    }
    is_there
}

fn inside(found: &Containers, network: bool) -> Inside {
    let room = found.room("goal 1", network);
    Inside { worker: Arc::new(room.clone()), checks: Arc::new(room.only_commands()), with_network: None, tools: TOOLS.map(String::from).into(), run: RUN.into() }
}

fn run(command: &str) -> Reply {
    one(RUN, json!({"command": command}))
}

/// Two workers, of which the first has a key that its service doesn't take.
struct Two {
    dir: PathBuf,
    told: Mutex<Vec<String>>,
}

impl House for Two {
    fn crew(&self, _: &Path, _: Option<TaskId>) -> Result<Crew, String> {
        let planner = Does::new(|r, _| Ok(if all(r).contains("Make the thing") { says("All is planned.") } else { item("Make the thing") }));
        let worker = Does::new(|r, _| Ok(match all(r) {
            t if !t.contains("sleep 4") => bash("sleep 4; touch made"),
            t if !t.contains("made it") => hand_in("made it"),
            _ => says("ok"),
        }));
        let mut c = crew::crew(&self.dir, planner, worker, User::new(Answer::Yes), true);
        let out = Does::new(|_, _| Err(ModelError::new(ErrorKind::Auth, "Wrong key.")));
        c.workers.insert(0, Hand::local("Broken", out));
        Ok(c)
    }
    fn tell(&self, text: &str) {
        self.told.lock().unwrap().push(text.into());
    }
}

/// `misan goal set` works on a goal, and says what to type to try a worker again. The user types just that beside it.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_command_line_offers_for_a_worker_that_is_out_can_be_typed() {
    let (dir, place) = place();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    let house = || Arc::new(Two { dir: dir.path().into(), told: Mutex::default() });
    let desk = |house: &Arc<Two>| Desk::new(open(&place), &dir.path().join("p"), "misan goal ", Some(house.clone() as _));
    let (works, other) = (house(), house());
    let first = desk(&works);
    let order = Order::of("set Make it\ncheck: test -f made", &[]).unwrap();
    let alone = first.alone(order, async |_: &str| None, |_: &str| ());
    let types = async {
        let offer = loop {
            let told = works.told.lock().unwrap().join("\n");
            if let Some(line) = told.lines().find(|l| l.ends_with(" let it try again.")) {
                let all: Vec<_> = line.trim_end_matches(" let it try again.").split(" and then ").map(|c| c.trim_start_matches("misan goal ").to_string()).collect();
                break all;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        // Another start of the program each time.
        let mut said = vec![];
        for one in &offer {
            said.push(desk(&other).command(one).await);
            // The first one hears of the pause within a few seconds.
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        (said, offer)
    };
    let (is_reached, (said, offer)) = tokio::time::timeout(Duration::from_secs(60), async { tokio::join!(alone, types) }).await.unwrap();
    assert!(said.len() == 2 && said.iter().all(|s| s.is_ok()), "{offer:?}: {said:?}");
    assert_eq!(is_reached, Ok(false), "it was paused in the first one");
}

/// The user turned the network of the containers on. The check is theirs and runs in there without a question, as it does without a network and as it does
/// outside. Commands of workers ask then, as the containers say.
#[tokio::test(flavor = "multi_thread")]
async fn holds_a_check_in_a_container_with_a_network_asks_nobody() {
    if !there("holds_a_check_in_a_container_with_a_network_asks_nobody") {
        return;
    }
    let t = T::new(&[("Make it", check("test -f made && test -d /work"))], Budget::default());
    let found = Containers::find_in(&t.dir.path().join("containers"), IMAGE).await.unwrap();
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => one("ContainerWrite", json!({"file_path": "made", "content": "hello"})),
        1 => hand_in("made it"),
        _ => says("ok"),
    }));
    let user = User::new(Answer::Nobody);
    let c = Crew { inside: Some(inside(&found, true)), ..t.crew(Does::new(plans(&["make it"])), worker, user.clone()) };
    let r = t.engine(c).work().await.unwrap();
    assert!(r.task.state == TaskState::Done && user.commands().is_empty(), "{r}\nasked: {:?}", user.commands());
}

/// Docker goes away while the work goes on, and is back after a while. What was made stays, nothing runs outside meanwhile, and the goal is reached.
#[tokio::test(flavor = "multi_thread")]
async fn holds_docker_that_goes_away_for_a_while_loses_nothing() {
    if !there("holds_docker_that_goes_away_for_a_while_loses_nothing") {
        return;
    }
    let t = T::new(&[("Make it", check("test -d /work && test -f made; r=$?; echo $r >> log; exit $r"))], Budget::default());
    let (program, gone) = (t.dir.path().join("docker"), t.dir.path().join("gone"));
    std::fs::write(&program, format!("#!/bin/sh\n[ -e '{}' ] && {{ echo 'Cannot connect to the Docker daemon' >&2; exit 1; }}\nexec docker \"$@\"\n", gone.display())).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let found = Containers::find_by(&[program.to_str().unwrap()], &t.dir.path().join("containers"), IMAGE).await.unwrap();
    let goes = gone.clone();
    let worker = Does::new(move |r, _| Ok(match replies(r) {
        0 => run("echo hello > made"),
        1 => {
            std::fs::write(&goes, "").unwrap();
            let back = goes.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(10));
                std::fs::remove_file(back).unwrap();
            });
            run("touch second")
        }
        2 => hand_in("made it"),
        _ => says("ok"),
    }));
    let user = User::new(Answer::Yes);
    let c = Crew { inside: Some(inside(&found, false)), ..t.crew(Does::new(plans(&["make it"])), worker, user.clone()) };
    let r = tokio::time::timeout(Duration::from_secs(150), t.engine(c).work()).await.expect("it goes on and on").unwrap();
    let log = std::fs::read_to_string(t.file("log")).unwrap_or_default();
    let calls: Vec<_> = t.task().view().calls(0).unwrap().into_iter().map(|c| (c.tool, c.by_harness, c.error, c.output)).collect();
    assert!(r.task.state == TaskState::Done && log == "0\n" && user.commands().is_empty(), "{r}\n{log}\n{calls:#?}");
    assert_eq!(std::fs::read_to_string(t.file("made")).unwrap(), "hello\n");
}
