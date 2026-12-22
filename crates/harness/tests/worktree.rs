//! Worktrees: what is kept safe, and that the guard and the tools always agree on the folder.
mod common;
use common::*;
use misan_harness::agent::Agent;
use misan_harness::guard::Answer;
use misan_harness::model::{Message, ToolResult};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

struct Set {
    dir: tempfile::TempDir,
    user: Arc<Script>,
    model: Arc<Fake>,
    agent: Agent,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut c = std::process::Command::new("git");
    c.args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "core.hooksPath=none"]).args(args).current_dir(dir);
    let out = c.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().into()
}

/// A repository with one commit, and a session in `project`, a folder in it.
async fn set(project: &str) -> Set {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-qm", "a"]);
    let root = dir.path().join(project);
    std::fs::create_dir_all(&root).unwrap();
    let (user, model) = (Arc::new(Script::default()), Arc::new(Fake::default()));
    let mut c = Config::new(model.clone(), Settings::new(&root).unwrap(), user.clone());
    c.skills.clear();
    c.hold_back.clear();
    let agent = session::start(c).await.unwrap();
    Set { dir, user, model, agent }
}

impl Set {
    /// One turn with these calls, each of which the user agrees to. Gives their results.
    async fn turn(&mut self, all: Vec<(&str, Value)>) -> Vec<ToolResult> {
        self.model.replies.lock().unwrap().clear();
        all.iter().for_each(|c| self.model.replies.lock().unwrap().push(calls(std::slice::from_ref(c))));
        self.model.replies.lock().unwrap().push(says("done"));
        self.user.answers.lock().unwrap().clear();
        all.iter().for_each(|_| self.user.will(Answer::Yes));
        self.agent.say("go", &mut |_| {}).await.unwrap();
        let sent = self.model.sent.lock().unwrap();
        let results = sent.last().unwrap().iter().filter_map(|m| if let Message::Results(r) = m { Some(r[0].clone()) } else { None });
        let results: Vec<_> = results.collect();
        results[results.len() - all.len()..].to_vec()
    }
    fn tree(&self) -> PathBuf {
        self.dir.path().join(".claude/worktrees/t")
    }
}

fn enter() -> (&'static str, Value) {
    ("EnterWorktree", json!({"name": "t"}))
}

fn exit(action: &str) -> (&'static str, Value) {
    ("ExitWorktree", json!({ "action": action }))
}

fn write(name: &str) -> (&'static str, Value) {
    ("Write", json!({"file_path": name, "content": "x"}))
}

#[tokio::test]
async fn commits_on_the_branch_are_not_thrown_away_unasked() {
    let mut s = set("").await;
    assert!(!s.turn(vec![enter()]).await[0].error);
    std::fs::write(s.tree().join("b.txt"), "b").unwrap();
    git(&s.tree(), &["add", "."]);
    git(&s.tree(), &["commit", "-qm", "PRECIOUS"]);
    git(&s.tree(), &["checkout", "-q", "--detach", "HEAD~1"]);
    let r = s.turn(vec![exit("remove")]).await;
    assert!(r[0].error && r[0].text.contains("PRECIOUS"), "{}", r[0].text);
    assert!(git(s.dir.path(), &["log", "--all", "--oneline"]).contains("PRECIOUS"));
}

#[tokio::test]
async fn the_session_leaves_a_removed_worktree_even_if_its_branch_is_gone() {
    let mut s = set("").await;
    s.turn(vec![enter()]).await;
    git(&s.tree(), &["branch", "-m", "fix-login"]);
    let r = s.turn(vec![exit("remove"), write("back.txt"), exit("keep")]).await;
    assert!(!r[0].error && r[0].text.contains("worktree-t"), "{}", r[0].text);
    assert!(!r[1].error && s.dir.path().join("back.txt").exists(), "{}", r[1].text);
    assert!(r[2].error && r[2].text.contains("not in a worktree"), "{}", r[2].text);
}

#[tokio::test]
async fn a_project_that_is_not_committed_leaves_nothing_behind() {
    let mut s = set("new").await;
    let r = s.turn(vec![enter(), write("here.txt")]).await;
    assert!(r[0].error && r[0].text.contains("not committed"), "{}", r[0].text);
    assert!(s.dir.path().join("new/here.txt").exists());
    assert_eq!(git(s.dir.path(), &["worktree", "list"]).lines().count(), 1);
    assert_eq!(git(s.dir.path(), &["branch", "--list", "worktree-*"]), "");
}

/// Starts a turn with this call and drops it as soon as the user has agreed.
async fn dropped(s: &mut Set, call: (&str, Value)) {
    s.model.replies.lock().unwrap().clear();
    s.model.replies.lock().unwrap().push(calls(&[call]));
    s.user.will(Answer::Yes);
    let (user, before) = (s.user.clone(), s.user.count());
    let asked = async {
        while user.count() == before {
            tokio::task::yield_now().await;
        }
    };
    let mut heard = |_: &str| {};
    tokio::select! {
        _ = s.agent.say("go", &mut heard) => panic!("the turn ended before it could be dropped"),
        _ = asked => {}
    }
}

/// The dropped tool goes on in its thread. A minute is far more than it needs.
async fn until(what: impl Fn() -> bool) {
    for _ in 0..1200 {
        if what() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the tool did not go on");
}

#[tokio::test]
async fn the_guard_follows_when_a_turn_is_dropped_halfway() {
    let mut s = set("").await;
    let tree = s.tree();
    dropped(&mut s, enter()).await;
    until(|| tree.join("a.txt").exists()).await;
    // The first call waits until the dropped one is done, and then finds the session in the worktree.
    let r = s.turn(vec![enter(), write("in.txt")]).await;
    assert!(r[0].error && r[0].text.contains("already"), "{}", r[0].text);
    assert!(tree.join("in.txt").exists(), "{}", r[1].text);
    std::fs::remove_file(tree.join("in.txt")).unwrap();

    dropped(&mut s, exit("remove")).await;
    until(|| !tree.exists()).await;
    let r = s.turn(vec![exit("keep"), write("out.txt"), ("Bash", json!({"command": "pwd"}))]).await;
    assert!(r[0].text.contains("not in a worktree"), "{}", r[0].text);
    assert!(s.dir.path().join("out.txt").exists() && !tree.exists(), "{}", r[1].text);
    assert!(!r[2].error, "{}", r[2].text);
}
