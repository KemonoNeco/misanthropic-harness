//! The containers of security tests and those of workers get along: they share one place, take turns in a folder, and none removes one of the
//! other. These need Docker with `alpine:3` and `python:3-alpine`. Where one is missing, the test says so and tests nothing.
#![cfg(unix)]

mod common;

use common::*;
use misan_harness::plugin::Plugin;
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_plugin_containers::Containers;
use misan_testkit::{calls, Kit, Run};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

const WORKERS: &str = "alpine:3";
const TESTS: &str = "python:3-alpine";
/// The clock of the computer, which all containers see alike.
const LONG: &str = "cat /proc/uptime; sleep 4; cat /proc/uptime";

fn docker(args: &[&str]) -> Option<String> {
    let out = Command::new("docker").args(args).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn ours(own: &Path) -> Vec<String> {
    let said = docker(&["ps", "-a", "-q", "--filter", &format!("label=misan.place={}", own.display())]).unwrap();
    said.lines().map(String::from).collect()
}

/// When the command began and ended.
fn times(run: &Run) -> (f64, f64) {
    let all: Vec<f64> = run.results[0].text.lines().filter_map(|l| l.split_once(' ')?.0.parse().ok()).collect();
    assert_eq!(all.len(), 2, "{:?}", run.results);
    (all[0], all[1])
}

fn works_in(folder: Option<PathBuf>, tool: &'static [&'static str]) -> impl Fn(Config) -> Config {
    move |mut c| {
        if let Some(f) = &folder {
            c.settings = Settings::new(f).unwrap();
        }
        allowed(tool)(c)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tests_and_workers_share_containers_without_harm() {
    if [WORKERS, TESTS].iter().any(|i| docker(&["image", "inspect", i]).is_none()) {
        let _ = std::io::stderr().write_all(b"SKIPPED tests_and_workers_share_containers_without_harm: it needs Docker with alpine:3 and python:3-alpine\n");
        return;
    }
    let h = Home::new(&["http://127.0.0.1:9"]);
    let own = h.dir.path().canonicalize().unwrap().join("containers");
    let (workers, tests) = (Containers::find_in(&own, WORKERS).await.unwrap(), Containers::find_in(&own, TESTS).await.unwrap());
    let shared = h.dir.path().canonicalize().unwrap().join("shared");
    std::fs::create_dir(&shared).unwrap();
    // Somebody else's, which only looks a little like ours.
    let other = docker(&["run", "-d", "--rm", "--label", "misan.place=/somewhere/else", WORKERS, "sleep", "120"]).unwrap();

    for folder in [None, Some(shared)] {
        let is_shared = folder.is_some();
        let room = workers.clone();
        let worker = Kit::with(move || Arc::new(room.room("work", false)) as Arc<dyn Plugin>, works_in(folder.clone(), &["ContainerRun"]));
        let test = h.kit_in(Some(tests.room("test", false)), |s| s, works_in(folder, &["TargetRun"]));
        let one = worker.run([calls(&[("ContainerRun", json!({"command": LONG}))])], []);
        let two = test.run([calls(&[("TargetRun", json!({"command": LONG}))])], []);
        // As a program does that starts meanwhile, and removes what others left.
        let looks = async {
            let since = Instant::now();
            while ours(&own).is_empty() {
                assert!(since.elapsed() < Duration::from_secs(30), "none began");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let before = ours(&own);
            Containers::find_in(&own, WORKERS).await.unwrap();
            let after = ours(&own);
            assert!(before.iter().all(|c| after.contains(c)), "one in use is gone: {before:?} {after:?}");
        };
        let (one, two, ()) = tokio::join!(one, two, looks);
        let (a, b) = (times(&one), times(&two));
        let at_once = a.0 < b.1 && b.0 < a.1;
        assert_eq!(at_once, !is_shared, "the worker {a:?}, the test {b:?}");
    }

    let since = Instant::now();
    while !ours(&own).is_empty() {
        assert!(since.elapsed() < Duration::from_secs(60), "left: {:?}", ours(&own));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(docker(&["inspect", &other]).is_some(), "one of somebody else is gone");
    docker(&["rm", "-f", &other]);
}
