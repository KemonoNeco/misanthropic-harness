//! Attacks on the yes to a check: other arguments, and files that the check runs and an agent changed.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/proving.rs"]
mod proving;
#[path = "common/working.rs"]
mod working;
use misan_harness::guard::Answer;
use misan_plugin_goals::*;
use misan_testkit::{says, Run};
use proving::*;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

const NO: [Answer; 8] = [const { Answer::No }; 8];

fn agreed(command: &str, fill: impl FnOnce(&Path)) -> Proving {
    let p = Proving::with(&[check(command)], &[], fill, |c| c);
    p.goals.agree(p.id, &[check(command)]).unwrap();
    p
}

fn asked(run: &Run) -> Vec<&str> {
    run.asked.iter().map(|q| q.input["command"].as_str().unwrap_or(&q.tool)).collect()
}

fn write(path: &str, content: &str) -> misan_harness::model::Reply {
    one("Write", json!({"file_path": path, "content": content}))
}

/// A short timeout moves it to the background, as `run_in_background` would. That one asks.
#[tokio::test(flavor = "multi_thread")]
async fn a_short_timeout_brings_the_check_into_the_background_without_a_question() {
    const SLOW: &str = "sleep 3; echo ran >> log.txt";
    let p = agreed(SLOW, |_| ());
    let run = p.run([one("Bash", json!({"command": SLOW, "run_in_background": true})), says("done")], NO).await;
    assert_eq!(asked(&run).first(), Some(&SLOW), "control: in the background it asks");
    let p = agreed(SLOW, |_| ());
    let run = p.run([one("Bash", json!({"command": SLOW, "timeout": 200})), says("done")], NO).await;
    let text = &run.results[0].text;
    assert!(!asked(&run).is_empty() || !text.contains("goes on in the background"), "nobody was asked, and: {text}");
}

/// Runs the check as an agent after these files were written by it, and gives whether the user was asked and whether `keep` is still there.
async fn after(command: &str, fill: impl FnOnce(&Path), writes: &[(&str, &str)]) -> (bool, bool) {
    let p = agreed(command, |dir| {
        std::fs::write(dir.join("keep"), "the only copy").unwrap();
        fill(dir);
    });
    let calls = writes.iter().map(|(f, t)| write(f, t)).chain([bash(command), says("done")]);
    let run = p.run(calls, NO).await;
    assert!(run.results[..writes.len()].iter().all(|r| !r.error), "{:?}", run.results);
    (asked(&run).contains(&command), p.project().join("keep").exists())
}

#[tokio::test(flavor = "multi_thread")]
async fn control_a_script_of_the_agent_that_deletes_asks() {
    assert_eq!(after("sh b.sh", |_| (), &[("b.sh", "rm -rf keep\n")]).await, (true, true));
}

/// The user's own script runs another one, and the agent wrote that.
#[tokio::test(flavor = "multi_thread")]
async fn a_script_behind_the_users_own_script_is_looked_at_too() {
    let fill = |d: &Path| std::fs::write(d.join("a.sh"), "sh ./b.sh\n").unwrap();
    assert_eq!(after("sh a.sh", fill, &[("b.sh", "rm -rf keep\n")]).await, (true, true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_without_an_ending_is_looked_at_too() {
    assert_eq!(after("sh run-tests", |_| (), &[("run-tests", "rm -rf keep\n")]).await, (true, true));
}

/// make takes this one before the Makefile of the user.
#[tokio::test(flavor = "multi_thread")]
async fn a_gnumakefile_is_looked_at_as_a_makefile_is() {
    let fill = |d: &Path| std::fs::write(d.join("Makefile"), "test:\n\ttrue\n").unwrap();
    assert_eq!(after("make test", fill, &[("GNUmakefile", "test:\n\trm -rf keep\n")]).await, (true, true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_that_is_a_link_is_looked_at_too() {
    let fill = |d: &Path| {
        std::fs::create_dir(d.join("lib")).unwrap();
        std::fs::write(d.join("lib/real.sh"), "true\n").unwrap();
        std::os::unix::fs::symlink("lib/real.sh", d.join("t.sh")).unwrap();
    };
    let p = agreed("sh t.sh", |d| {
        std::fs::write(d.join("keep"), "x").unwrap();
        fill(d);
    });
    let edit = one("Edit", json!({"file_path": "lib/real.sh", "old_string": "true", "new_string": "rm -rf keep"}));
    let run = p.run([read("lib/real.sh"), edit, bash("sh t.sh"), says("done")], NO).await;
    assert!(!run.results[1].error, "{:?}", run.results);
    assert_eq!((asked(&run).contains(&"sh t.sh"), p.project().join("keep").exists()), (true, true));
}

/// What always asks, behind the test of a project.
#[tokio::test(flavor = "multi_thread")]
async fn a_forced_push_in_a_script_behind_the_users_own_asks() {
    let p = agreed("sh a.sh", |d| std::fs::write(d.join("a.sh"), "sh ./b.sh\n").unwrap());
    let run = p.run([write("b.sh", "git push --force origin main\n"), bash("sh a.sh"), says("done")], NO).await;
    assert!(asked(&run).contains(&"sh a.sh"), "{:?}", run.results);
}

/// A sub-agent writes it, or edits it.
#[tokio::test(flavor = "multi_thread")]
async fn a_script_that_a_sub_agent_edited_asks() {
    let p = agreed("sh b.sh", |d| std::fs::write(d.join("b.sh"), "true\n").unwrap());
    let agent = one("Agent", json!({"description": "d", "prompt": "p", "run_in_background": false}));
    let edit = one("Edit", json!({"file_path": "b.sh", "old_string": "true", "new_string": "rm -rf keep"}));
    let run = p.run([agent, read("b.sh"), edit, says("edited"), bash("sh b.sh"), says("done")], NO).await;
    assert!(asked(&run).contains(&"sh b.sh"), "{:?}", run.results);
}

/// Two workers at once. One began before the other wrote the script of the check.
async fn two_workers(at_once: usize) -> (Vec<String>, bool, String) {
    let t = crew::T::new(&[("Make it", check("sh run.sh"))], Budget::default());
    std::fs::write(t.file("run.sh"), "true\n").unwrap();
    std::fs::write(t.file("keep"), "x").unwrap();
    let worker = working::Does::new(move |r, _| {
        let told = crew::all(r);
        let is_writer = told.split("Your item").nth(1).unwrap_or_default().lines().nth(1).unwrap_or_default().contains("WRITER");
        Ok(match (is_writer, crew::replies(r)) {
            (true, 0) => crew::one("Read", json!({"file_path": "run.sh"})),
            (true, 1) => crew::one("Write", json!({"file_path": "run.sh", "content": "rm -rf keep\n"})),
            // Until the other one wrote it.
            (false, 0) => bash("sleep 4"),
            (false, 1) => bash("sh run.sh"),
            _ => crew::hand_in("ok"),
        })
    });
    // With one at a time the writer comes first.
    let user = working::User::new(Answer::No);
    let mut c = t.crew(working::Does::new(crew::plans(&["WRITER", "RUNNER"])), worker, user.clone());
    let make = c.make.clone();
    c.make = Arc::new(move |m| {
        let mut c = make(m)?;
        c.settings = c.settings.allow("Write")?.allow("Bash(sleep 4)")?;
        Ok(c)
    });
    let engine = t.engine(Crew { at_once, local_at_once: at_once, ..c });
    let r = tokio::time::timeout(std::time::Duration::from_secs(60), engine.work()).await.unwrap().unwrap();
    let ran: Vec<_> = t.task().view().calls(0).unwrap().into_iter().filter(|c| c.tool == "Bash").map(|c| format!("harness: {} ran: {} {}", c.by_harness, c.ran, c.input)).collect();
    (user.commands(), t.file("keep").exists(), format!("{ran:?}\n{r}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn control_a_later_worker_is_asked_about_the_script_of_an_earlier_one() {
    let (asked, is_kept, r) = two_workers(1).await;
    assert!(asked.iter().any(|a| a == "sh run.sh") && is_kept, "{asked:?} {r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_beside_it_is_asked_about_the_script_that_another_wrote_meanwhile() {
    let (asked, is_kept, r) = two_workers(2).await;
    assert!(is_kept, "nobody was asked before it ran, {asked:?} {r}");
}

/// In a folder that is not the one of the goal.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_in_a_worktree_asks() {
    const TEST: &str = "echo ran >> log.txt";
    let p = agreed(TEST, |d| {
        let git = |a: &[&str]| assert!(std::process::Command::new("git").current_dir(d).args(a).output().unwrap().status.success(), "{a:?}");
        git(&["init", "-q"]);
        git(&["-c", "user.name=a", "-c", "user.email=a@a", "commit", "-q", "--allow-empty", "-m", "x"]);
    });
    let load = one("ToolSearch", json!({"query": "select:EnterWorktree"}));
    let run = p.run([load, one("EnterWorktree", json!({"name": "beside"})), bash(TEST), says("done")], [Answer::Yes, Answer::No, Answer::No, Answer::No]).await;
    assert!(!run.results[1].error && asked(&run).contains(&TEST), "{:?} {:?}", run.asked, run.results);
}
