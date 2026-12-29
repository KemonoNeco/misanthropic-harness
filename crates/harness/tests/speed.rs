//! How long the checks of very long commands take. These tests have a file of their own because the files run one after
//! another: beside a hundred others, each check takes twice as long.

mod common;
use common::*;
use misan_harness::effects::of_command;
use misan_harness::settings::{Settings, Subject};
use serde_json::json;
use std::time::{Duration, Instant};

/// Without optimisation, on a computer with nothing else to do, the slowest check takes about half of this. With one look at
/// the disk for each word and folder, it takes minutes. One for each word alone is too quick on a fast disk to be noticed here.
const LONGEST: Duration = Duration::from_secs(4);

/// Runs a test that returns the time of its slowest check, which must be short in one of three tries: a busy computer slows
/// down some, but slow code all of them. Only one such test runs at a time.
async fn quick<F: std::future::Future<Output = Duration>>(test: impl Fn() -> F) {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = TURN.lock().await;
    let mut took = vec![];
    for _ in 0..3 {
        took.push(test().await);
        if took.last().unwrap() < &LONGEST {
            return;
        }
    }
    panic!("each try took too long: {took:?}");
}

#[tokio::test]
async fn a_long_command_is_checked_against_rules_for_reading_in_no_time() {
    quick(|| async {
        let mut r = Rig::with(|s| s.deny("Read(secret/**)").unwrap().ask("Read(plans/**)").unwrap());
        r.put("src/w1.txt", "x");
        let start = Instant::now();
        question(&mut r, "Bash", &long_command()).await;
        start.elapsed()
    }).await;
}

#[tokio::test]
async fn a_long_command_is_checked_against_guarded_files_in_no_time() {
    quick(|| async {
        let mut r = Rig::with(|mut s| {
            let project = s.project().to_path_buf();
            s.guard_instructions(&project.join("AGENTS.md"));
            s.guard(&project.join("hooks"));
            s
        });
        let start = Instant::now();
        question(&mut r, "Bash", &long_command()).await;
        start.elapsed()
    }).await;
}

#[tokio::test]
async fn many_names_for_the_home_folder_far_into_a_command_are_read_in_no_time() {
    quick(|| async {
        let mut r = Rig::with(|s| s.deny("Read(secret/**)").unwrap());
        let command = format!("exit; cat a.exe {} {}", "y".repeat(40_000), "%HOME%/a/b/c/d ".repeat(5_000));
        let start = Instant::now();
        question(&mut r, "Bash", &command).await;
        start.elapsed()
    }).await;
}

/// 60 times `cd` and 5000 words. Nothing of it runs, since looking for so many files takes Bash a second on Windows.
fn many_folders(word: impl Fn(usize) -> String) -> String {
    let go: String = (0..60).map(|i| format!("cd d{i}; ")).collect();
    let words: String = (0..5000).map(|i| word(i) + " ").collect();
    format!("exit; {go} cat {words}")
}

#[tokio::test]
async fn many_folders_and_words_are_checked_in_no_time() {
    quick(|| async {
        let mut slowest = Duration::ZERO;
        for there in [false, true] {
            let mut r = Rig::with(|s| s.allow("Bash").unwrap().deny("Read(secret/**)").unwrap());
            r.put("a/1.txt", "x");
            for i in (0..60).filter(|_| there) {
                r.put(&format!("d{i}/b.txt"), "x");
            }
            for word in [|i| format!("a/{i}.txt"), |i| format!("w{i}.txt"), |i| format!("x{i}/y/z.txt")] {
                let c = many_folders(word);
                let start = Instant::now();
                r.call("Bash", json!({ "command": c })).await.unwrap();
                slowest = slowest.max(start.elapsed());
                // A rule about a folder that is not there holds all the same.
                let start = Instant::now();
                let e = r.call("Bash", json!({"command": c + "; cd secret; cat k.txt"})).await;
                assert_eq!(kind(e), "deny rule");
                slowest = slowest.max(start.elapsed());
            }
            assert_eq!(r.user.count(), 0);
        }
        slowest
    }).await;
}

#[tokio::test]
async fn too_many_words_to_look_at_from_many_folders_lead_to_a_question() {
    quick(|| async {
        let mut slowest = Duration::ZERO;
        // The second rule is about every folder of the project.
        for (rule, word) in [
            ("Read(secret/**)", (|i| format!("a/{i}.txt")) as fn(usize) -> String), ("Read(secret/**)", |i| format!("../a/{i}.txt")),
            ("Read(secret/**)", |i| format!("*{i}.txt")), ("Read(*.pem)", |i| format!("w{i}.txt")),
        ] {
            let mut r = Rig::with(|s| s.allow("Bash").unwrap().deny(rule).unwrap());
            for i in 0..60 {
                r.put(&format!("d{i}/a/b.txt"), "x");
            }
            let start = Instant::now();
            question(&mut r, "Bash", &many_folders(word)).await;
            slowest = slowest.max(start.elapsed());
        }
        slowest
    }).await;
    let mut r = Rig::with(|s| s.allow("Bash").unwrap().deny("Read(secret/**)").unwrap());
    let go: String = (0..100).map(|i| format!("cd e{i}; ")).collect();
    question(&mut r, "Bash", &format!("false && {go} cat a.txt")).await;
}

#[tokio::test]
async fn many_rules_are_held_against_a_long_command_in_no_time() {
    let nums: String = (0..20_000).map(|i| format!("{} ", i % 1000)).collect();
    // Both took seconds before.
    let texts = [format!("ids=\"{nums}\"; echo"), format!("echo {}", "a ".repeat(20_000))];
    quick(|| async {
        let mut slowest = Duration::ZERO;
        for c in &texts {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Settings::new(dir.path()).unwrap().allow("Bash").unwrap();
            for i in 0..50 {
                s = s.deny(&format!("Bash(tool{i} publish *)")).unwrap();
            }
            let start = Instant::now();
            of_command(c);
            s.decide("Bash", &Subject::Command(c), &[]);
            slowest = slowest.max(start.elapsed());
        }
        slowest
    }).await;
}
