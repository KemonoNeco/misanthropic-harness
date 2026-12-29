//! The place of a case: its sessions, and what becomes of it.

mod common;

use misan_harness::model::{Model, Request};
use misan_harness::store::Which;
use misan_measure_growth::agent::{self, Parts};
use misan_measure_growth::measures::by_id;
use misan_measure_growth::model::{says, Models, Played};
use misan_measure_growth::run::{Limits, Run, Setup};
use misan_measure_growth::world::{Lasting, World};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn run(folder: &Path) -> Run {
    let setup = Setup {
        measure: "e4".into(),
        model: "played".into(),
        judge: None,
        temperature: None,
        seed: Some(0),
        window: None,
        given_skill: false,
        review: agent::REVIEWS,
        drafts: false,
        data: by_id("e4").unwrap().stamp(),
        version: "test".into(),
    };
    let models = Models { agent: Arc::new(|_| Arc::new(Played(|_: &Request| says("Hm."))) as Arc<dyn Model>), judge: None };
    let limits = Limits { worlds: folder.into(), programs: common::programs(), ..Limits::default() };
    Run::open(&folder.join("out"), setup, limits, models).unwrap()
}

async fn talk(world: &World, text: &str) {
    world.session().await.unwrap().say(text).await.unwrap();
}

fn said(world: &World) -> Vec<String> {
    let mut all: Vec<_> = world.store().list(&Which::default()).unwrap().into_iter().filter_map(|s| s.first).collect();
    all.sort();
    all
}

/// The folders of worlds that are there.
fn worlds(folder: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path());
    all.filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("misan-measure-")).collect()
}

fn runs(pid: u32) -> bool {
    let pid = pid.to_string();
    let mut c = std::process::Command::new(if cfg!(windows) { "tasklist" } else { "ps" });
    if cfg!(windows) { c.arg("/FI").arg(format!("PID eq {pid}")) } else { c.args(["-o", "stat=", "-p", &pid]) };
    let said = c.output().unwrap().stdout;
    let said = String::from_utf8_lossy(&said);
    // One that ended can be listed until somebody asks how, which nobody does in some containers.
    if cfg!(windows) { said.contains(&pid) } else { !said.trim().is_empty() && !said.trim().starts_with('Z') }
}

/// The process of the server of a world.
fn server(world: &Path) -> u32 {
    let file = std::fs::read_to_string(world.join("store-database/data/postmaster.pid")).unwrap();
    file.lines().next().unwrap().trim().parse().unwrap()
}

#[tokio::test]
async fn a_world_has_its_own_sessions_and_leaves_nothing_behind() {
    let dir = common::folder();
    let run = run(dir.path());
    let one = World::new(&run, "one", "one", Parts::ALL).unwrap();
    talk(&one, "first").await;
    let pid = server(&worlds(dir.path())[0]);
    let two = World::new(&run, "two", "two", Parts::ALL).unwrap();
    assert_eq!((said(&one), said(&two)), (vec!["first".to_string()], vec![]));
    // A conversation can end after its world, as when a case is broken off.
    let late = one.session().await.unwrap();
    let ends = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        drop(late);
    });
    drop(one);
    assert!(!runs(pid), "the server still runs");
    ends.join().unwrap();
    assert_eq!(worlds(dir.path()).len(), 1);
    drop(two);
    assert_eq!(worlds(dir.path()), [] as [PathBuf; 0]);
}

#[tokio::test]
async fn a_lasting_world_goes_on_with_the_sessions_that_it_had() {
    let dir = common::folder();
    let run = run(dir.path());
    let lasting = Lasting::new(&run, "user", Parts::ALL).unwrap();
    for (i, text) in ["a", "b", "c"].into_iter().enumerate() {
        let now = lasting.after(i, "talk").unwrap();
        talk(&now, text).await;
        lasting.keep(now, i + 1).unwrap();
    }
    // Only the last two are kept.
    assert_eq!([0, 1, 2, 3].map(|i| lasting.is_there(i)), [true, false, true, true]);
    for (count, want) in [(3, vec!["a", "b", "c"]), (2, vec!["a", "b"]), (3, vec!["a", "b", "c"]), (0, vec![])] {
        let now = lasting.after(count, "answer").unwrap();
        assert_eq!(said(&now), want);
        // It counts for this answer only.
        talk(&now, "x").await;
    }
    lasting.forget().unwrap();
    assert_eq!(worlds(dir.path()), [] as [PathBuf; 0]);
}

const KILLED: &str = "MISAN_TEST_KILLED_IN";

/// Only does something if the test below starts it.
#[tokio::test]
async fn a_program_that_is_killed_in_a_lasting_world() {
    let Some(folder) = std::env::var_os(KILLED).map(PathBuf::from) else { return };
    let run = run(&folder);
    let lasting = Lasting::new(&run, "user", Parts::ALL).unwrap();
    let now = lasting.after(0, "talk").unwrap();
    talk(&now, "a").await;
    lasting.keep(now, 1).unwrap();
    let now = lasting.after(1, "talk").unwrap();
    talk(&now, "b").await;
    std::fs::write(folder.join("ready"), "").unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

/// Its server goes on. The next run stops that one before it takes the folder away.
#[tokio::test]
async fn after_a_kill_the_next_run_goes_on_and_stops_the_old_server() {
    let dir = common::folder();
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "a_program_that_is_killed_in_a_lasting_world"]).env(KILLED, dir.path());
    let mut program = c.stdout(std::process::Stdio::null()).spawn().unwrap();
    let start = Instant::now();
    while !dir.path().join("ready").exists() {
        assert!(start.elapsed() < Duration::from_secs(100) && program.try_wait().unwrap().is_none(), "it did not get there");
        std::thread::sleep(Duration::from_millis(50));
    }
    program.kill().unwrap();
    program.wait().unwrap();
    let pid = server(&worlds(dir.path())[0].join("now"));
    assert!(runs(pid));

    let run = run(dir.path());
    let lasting = Lasting::new(&run, "user", Parts::ALL).unwrap();
    let now = lasting.after(1, "talk").unwrap();
    assert!(!runs(pid), "the old server still runs");
    assert_eq!(said(&now), ["a"]);
    drop(now);
    lasting.forget().unwrap();
}
