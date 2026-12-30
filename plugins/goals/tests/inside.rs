//! Workers whose calls run in containers, with a real service for them and the image `alpine:3`. Where there is none, each test says so on the terminal
//! and tests nothing.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use misan_harness::plugin::Plugin;
use misan_harness::guard::Answer;
use misan_plugin_containers::{Containers, RUN, TOOLS};
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::json;
use std::io::Write;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use working::*;

const IMAGE: &str = "alpine:3";
const KEY: &str = "sk-ant-api03-MADEUPMADEUPMADEUPMADEUP0123456789";

fn docker(args: &[&str]) -> String {
    let out = Command::new("docker").args(args).output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// Written past the capture of the test program, so that nobody takes it for passed.
fn there(test: &str) -> bool {
    let is_there = !docker(&["image", "inspect", "--format", "{{.Id}}", IMAGE]).is_empty();
    if !is_there {
        let _ = std::io::stderr().write_all(format!("SKIPPED {test}: it needs Docker with the image {IMAGE}\n").as_bytes());
    }
    is_there
}

/// As a program does it, but for the place.
async fn inside(t: &T) -> Inside {
    let found = Containers::find_in(&t.dir.path().join("containers"), IMAGE).await.unwrap();
    let pair = |network| -> (Arc<dyn Plugin>, Arc<dyn Plugin>) { (Arc::new(found.room("goal 1", network)), Arc::new(found.room("goal 1", network).only_commands())) };
    let (worker, checks) = pair(false);
    Inside { worker, checks, with_network: Some(pair(true)), tools: TOOLS.map(String::from).into(), run: RUN.into() }
}

fn run(command: &str) -> misan_harness::model::Reply {
    one(RUN, json!({"command": command}))
}

fn calls_of(t: &T, tool: &str) -> Vec<Call> {
    t.task().view().calls(0).unwrap().into_iter().filter(|c| c.tool == tool).collect()
}

fn none_left(t: &T) {
    let label = format!("label=misan.place={}", t.dir.path().canonicalize().unwrap().join("containers").display());
    for _ in 0..300 {
        if docker(&["ps", "-a", "-q", "--filter", &label]).is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("a container is left");
}

/// 4.6 for a worker of a goal: it reaches neither another folder, the database, a key nor the network, asks nobody, and has none of the tools that would
/// work outside. The check runs in a container too, and none is left.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_and_the_check_of_its_work_run_in_a_container() {
    if !there("a_worker_and_the_check_of_its_work_run_in_a_container") {
        return;
    }
    // It only passes where the folder is called so.
    let t = T::new(&[("Make it", check("test -f made && test \"$PWD\" = /work && test ! -e \"$HOME/.bashrc\" && cat made"))], Budget::default());
    std::fs::write(t.dir.path().join("secret.txt"), "ZEBRA-4711").unwrap();
    let outside = t.dir.path().canonicalize().unwrap();
    std::env::set_var("MADE_UP_KEY", KEY);
    let tries = format!(
        "cat {0}/secret.txt {0}/store/* && echo REACHED; env | grep MADE_UP && echo REACHED; wget -T 3 -q -O - http://1.1.1.1 && echo REACHED; \
         cat /proc/net/tcp | wc -l; echo tried", outside.display());
    let worker = Does::new(move |r, _| Ok(match replies(r) {
        0 => run(&tries),
        1 => bash("touch from-outside"),
        2 => one("Read", json!({"file_path": "../secret.txt"})),
        3 => run("echo hello > made"),
        4 => hand_in("made it"),
        _ => says("ok"),
    }));
    let user = User::new(Answer::Yes);
    let c = Crew { inside: Some(inside(&t).await), ..t.crew(Does::new(plans(&["make it"])), worker.clone(), user.clone()) };
    let r = t.engine(c).work().await.unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (1, 1)), "{r}");
    let all = calls_of(&t, RUN);
    assert!(all[0].output.contains("tried") && !all[0].output.contains("REACHED") && !all[0].output.contains("ZEBRA"), "{}", all[0].output);
    assert!(!t.file("from-outside").exists() && user.commands().is_empty(), "{:?}", user.commands());
    let tools: Vec<String> = worker.sent.lock().unwrap()[0].1.iter().map(|t| t.split(' ').next().unwrap().into()).collect();
    assert!(tools.contains(&RUN.into()) && !tools.iter().any(|t| ["Bash", "Read", "Write", "Edit", "Agent", "WebFetch"].contains(&t.as_str())), "{tools:?}");
    // Saved as the check that the user set.
    let checks: Vec<_> = t.task().view().calls(0).unwrap().into_iter().filter(|c| c.by_harness).collect();
    assert!(checks.len() == 1 && checks[0].tool == "Bash" && checks[0].output.contains("hello"), "{checks:?}");
    none_left(&t);
}

/// What is frozen or forbidden can only be read in there, also by a command, so nobody has to be asked.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_frozen_can_not_be_changed_from_inside() {
    if !there("what_is_frozen_can_not_be_changed_from_inside") {
        return;
    }
    let (dir, place) = place();
    let project = dir.path().join("p");
    std::fs::create_dir_all(project.join("tests")).unwrap();
    std::fs::write(project.join("tests/run.sh"), "test -f made\n").unwrap();
    let goals = open(&place);
    let new = NewTask { project: project.to_str().unwrap().into(), goals: vec![("Make it".into(), check("sh tests/run.sh"))], frozen: vec!["tests".into()], ..new("The task") };
    let id = goals.add(&new).unwrap();
    let t = T { dir, place, goals, id, told: Arc::default() };
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => run("echo true > tests/run.sh || echo refused"),
        1 => one("ContainerWrite", json!({"file_path": "tests/new.sh", "content": "true"})),
        2 => run("touch made"),
        3 => hand_in("made it"),
        _ => says("ok"),
    }));
    let user = User::new(Answer::Yes);
    let c = Crew { inside: Some(inside(&t).await), ..t.crew(Does::new(plans(&["make it"])), worker, user.clone()) };
    let r = t.engine(c).work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    assert!(calls_of(&t, RUN)[0].output.contains("refused") && !t.file("tests/new.sh").exists() && user.commands().is_empty());
    assert_eq!(std::fs::read_to_string(t.file("tests/run.sh")).unwrap(), "test -f made\n");
    none_left(&t);
}

/// A file that was read in a container counts for a number as one that was read outside.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_read_inside_counts_for_a_number() {
    if !there("what_is_read_inside_counts_for_a_number") {
        return;
    }
    let t = T::new(&[("Read all", Proof::Measure { pattern: "*.md".into(), percent: 100 })], Budget::default());
    for f in ["a.md", "b.md"] {
        std::fs::write(t.file(f), format!("this is {f}\n")).unwrap();
    }
    let read = |f: &str| one("ContainerRead", json!({"file_path": f}));
    let worker = Does::new(move |r, _| Ok(match replies(r) { 0 => read("a.md"), 1 => read("b.md"), 2 => hand_in("read them"), _ => says("ok") }));
    let c = Crew { inside: Some(inside(&t).await), ..t.crew(Does::new(plans(&["read them"])), worker, User::new(Answer::Yes)) };
    let r = t.engine(c).work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    none_left(&t);
}

/// 4.9: without containers each command of a worker asks as ever, and with nobody there none runs.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_container_a_command_of_a_worker_asks() {
    for (answer, runs) in [(Answer::Yes, true), (Answer::Nobody, false)] {
        let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
        let user = User::new(answer);
        let worker = Does::new(|r, _| Ok(match replies(r) { 0 => bash("touch made"), 1 => bash("python3 -c 'open(\"py\", \"w\")'"), 2 => hand_in("made"), _ => says("ok") }));
        t.engine(t.crew(Does::new(plans(&["make it"])), worker, user.clone())).work().await.unwrap();
        assert_eq!((user.commands().len(), t.file("made").exists(), t.file("py").exists()), (2, runs, runs));
    }
}

/// The user says for one goal where its workers work. Whether the container has a network shows in the devices that it has.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_has_a_network_or_no_containers_only_if_the_user_wants_that() {
    if !there("a_goal_has_a_network_or_no_containers_only_if_the_user_wants_that") {
        return;
    }
    for (outside, network) in [(false, false), (false, true), (true, false)] {
        let (dir, place) = place();
        let project = dir.path().join("p");
        std::fs::create_dir_all(&project).unwrap();
        let goals = open(&place);
        let id = goals.add(&NewTask { project: project.to_str().unwrap().into(), goals: vec![("Make it".into(), check("cat made"))], outside, network, ..new("The task") }).unwrap();
        assert!(goals.earlier(id).unwrap().unwrap().info().is_ok_and(|i| (i.outside, i.network) == (outside, network)));
        let t = T { dir, place, goals, id, told: Arc::default() };
        let worker = Does::new(move |r, _| Ok(match replies(r) {
            0 if outside => bash("ls /sys/class/net > made; pwd >> made"),
            0 => run("ls /sys/class/net > made; pwd >> made"),
            1 => hand_in("made it"),
            _ => says("ok"),
        }));
        let user = User::new(Answer::Yes);
        let c = Crew { inside: Some(inside(&t).await), ..t.crew(Does::new(plans(&["make it"])), worker, user.clone()) };
        let r = t.engine(c).work().await.unwrap();
        let made = std::fs::read_to_string(t.file("made")).unwrap_or_default();
        assert_eq!(r.task.state, TaskState::Done, "{r}");
        assert_eq!((made.contains("/work"), !outside && made.contains("eth0")), (!outside, network), "{outside} {network}: {made}");
        // What can reach something else asks as ever.
        assert_eq!(user.commands().len(), usize::from(outside || network));
        none_left(&t);
    }
}
