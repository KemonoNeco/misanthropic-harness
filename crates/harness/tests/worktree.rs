//! Worktrees: what is kept safe, and that the guard and the tools always agree on the folder.
mod common;
use common::*;
use misan_harness::agent::Agent;
use misan_harness::guard::Answer;
use misan_harness::model::{Message, ToolResult};
use misan_harness::session::{start, Config};
use misan_harness::settings::{display, Settings};
use misan_harness::store::{Store, Which};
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
    session(dir, &root).await
}

async fn session(dir: tempfile::TempDir, root: &Path) -> Set {
    let (user, model) = (Arc::new(Script::default()), Arc::new(Fake::default()));
    let mut c = Config::new(model.clone(), Settings::new(root).unwrap(), user.clone());
    c.skills.clear();
    c.hold_back.clear();
    let agent = start(c).await.unwrap();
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

/// A program that works in this folder until it is dropped. Windows deletes no such folder.
struct Sits(std::process::Child);

impl Sits {
    fn within(dir: &Path) -> Sits {
        let mut c = std::process::Command::new("git");
        c.args(["cat-file", "--batch"]).current_dir(dir).stdin(std::process::Stdio::piped());
        Sits(c.stdout(std::process::Stdio::null()).spawn().unwrap())
    }
}

impl Drop for Sits {
    fn drop(&mut self) {
        // It ends when its input does.
        drop(self.0.stdin.take());
        self.0.wait().unwrap();
    }
}

#[tokio::test]
async fn a_removal_that_half_worked_never_reaches_the_users_own_folder() {
    for discard in [false, true] {
        // The project is a linked worktree itself, so git would remove it as readily as the agent's.
        let main = tempfile::tempdir().unwrap();
        git(main.path(), &["init", "-q"]);
        std::fs::write(main.path().join("a.txt"), "a").unwrap();
        std::fs::write(main.path().join(".gitignore"), ".env\n.claude\n").unwrap();
        git(main.path(), &["add", "."]);
        git(main.path(), &["commit", "-qm", "a"]);
        let mine = main.path().join("mine");
        git(main.path(), &["worktree", "add", "-q", mine.to_str().unwrap()]);
        std::fs::write(mine.join(".env"), "KEPT").unwrap();
        if discard {
            std::fs::write(mine.join("a.txt"), "unsaved").unwrap();
        }
        let mut s = session(main, &mine).await;
        let tree = mine.join(".claude/worktrees/t");
        assert!(!s.turn(vec![enter()]).await[0].error);
        let remove = || ("ExitWorktree", json!({"action": "remove", "discard_changes": discard}));
        let program = Sits::within(&tree);
        let first = s.turn(vec![remove(), write("back.txt")]).await;
        drop(program);
        let second = s.turn(vec![remove()]).await;
        assert!(mine.join(".env").exists() && mine.join("a.txt").exists(), "{} / {}", first[0].text, second[0].text);
        // Git has the worktree no longer, so the session left it, even if its folder could not be deleted.
        assert!(!first[0].error && mine.join("back.txt").exists(), "{} / {}", first[0].text, first[1].text);
        assert_eq!(first[0].text.contains("still there"), tree.exists(), "{}", first[0].text);
        assert!(second[0].text.contains("not in a worktree"), "{}", second[0].text);
        assert_eq!(git(&mine, &["branch", "--list", "worktree-*"]), "");
    }
}

#[tokio::test]
async fn a_worktree_in_which_a_task_still_runs_is_not_removed() {
    let mut s = set("").await;
    let start = ("Bash", json!({"command": "sleep 60", "run_in_background": true}));
    let r = s.turn(vec![enter(), start, exit("remove"), write("in.txt")]).await;
    assert!(r[2].error && r[2].text.contains("sleep 60") && r[2].text.contains("TaskStop"), "{}", r[2].text);
    assert!(s.tree().join("in.txt").exists() && s.tree().join("a.txt").exists());
    std::fs::remove_file(s.tree().join("in.txt")).unwrap();
    let id = r[2].text.split(" (sleep").next().unwrap().rsplit(' ').next().unwrap();
    let r = s.turn(vec![("TaskStop", json!({ "task_id": id })), exit("remove"), write("back.txt")]).await;
    assert!(!r[1].error && s.dir.path().join("back.txt").exists(), "{} / {}", r[0].text, r[1].text);
}

#[tokio::test]
async fn a_removal_does_not_follow_a_link_out_of_the_worktree() {
    let mut s = set("").await;
    let theirs = s.dir.path().join("packages");
    std::fs::create_dir(&theirs).unwrap();
    std::fs::write(theirs.join("x.txt"), "x").unwrap();
    s.turn(vec![enter()]).await;
    link(&s.tree().join("packages"), &theirs);
    let r = s.turn(vec![("ExitWorktree", json!({"action": "remove", "discard_changes": true}))]).await;
    assert!(!r[0].error && theirs.join("x.txt").exists(), "{}", r[0].text);
    // Git for Windows leaves such a link where it is, and calls that a success.
    assert_eq!(r[0].text.contains("still there"), s.tree().exists(), "{}", r[0].text);
}

#[tokio::test]
async fn a_worktree_with_another_one_in_it_is_not_removed() {
    let mut s = set("").await;
    std::fs::write(s.dir.path().join(".gitignore"), ".claude\n").unwrap();
    git(s.dir.path(), &["add", "."]);
    git(s.dir.path(), &["commit", "-qm", "i"]);
    s.turn(vec![enter()]).await;
    let other = s.tree().join(".claude/worktrees/other");
    git(&s.tree(), &["worktree", "add", "-q", ".claude/worktrees/other"]);
    std::fs::write(other.join("theirs.txt"), "x").unwrap();
    for discard in [false, true] {
        let r = s.turn(vec![("ExitWorktree", json!({"action": "remove", "discard_changes": discard}))]).await;
        assert!(r[0].error && r[0].text.contains("worktrees/t/.claude/worktrees/other."), "{}", r[0].text);
        assert!(other.join("theirs.txt").exists());
    }
    // One whose folder is gone holds nothing any more, though git still lists it.
    std::fs::remove_dir_all(&other).unwrap();
    let r = s.turn(vec![exit("remove")]).await;
    assert!(!r[0].error && !s.tree().exists(), "{}", r[0].text);
}

#[tokio::test]
async fn new_files_count_as_unsaved_whatever_git_is_set_to_show() {
    let mut s = set("").await;
    git(s.dir.path(), &["config", "status.showUntrackedFiles", "no"]);
    let r = s.turn(vec![enter(), write("precious.txt"), exit("remove")]).await;
    assert!(r[2].error && r[2].text.contains("precious.txt"), "{}", r[2].text);
    assert!(s.tree().join("precious.txt").exists());
}

#[tokio::test]
async fn commits_that_another_branch_has_are_saved() {
    let mut s = set("").await;
    s.turn(vec![enter()]).await;
    git(&s.tree(), &["commit", "-qm", "WORK", "--allow-empty"]);
    let r = s.turn(vec![exit("remove")]).await;
    assert!(r[0].error && r[0].text.contains("WORK"), "{}", r[0].text);
    git(s.dir.path(), &["merge", "-q", "worktree-t"]);
    let r = s.turn(vec![exit("remove")]).await;
    assert!(!r[0].error && !s.tree().exists(), "{}", r[0].text);
    assert!(git(s.dir.path(), &["log", "--oneline"]).contains("WORK"));
}

#[tokio::test]
async fn a_worktree_that_someone_else_made_in_the_same_place_is_left_alone() {
    let mut s = set("").await;
    s.turn(vec![enter()]).await;
    let tree = s.tree();
    let folder = tree.to_str().unwrap();
    git(s.dir.path(), &["worktree", "remove", "--force", folder]);
    git(s.dir.path(), &["branch", "-D", "worktree-t"]);
    git(s.dir.path(), &["worktree", "add", "-q", "-b", "worktree-t", folder]);
    std::fs::write(tree.join("theirs.txt"), "x").unwrap();
    let remove = ("ExitWorktree", json!({"action": "remove", "discard_changes": true}));
    let r = s.turn(vec![remove, write("back.txt")]).await;
    assert!(tree.join("theirs.txt").exists(), "{}", r[0].text);
    assert!(!r[0].error && r[0].text.contains("removed nothing"), "{}", r[0].text);
    assert!(s.dir.path().join("back.txt").exists(), "{}", r[1].text);
    assert_eq!(git(&tree, &["branch", "--show-current"]), "worktree-t");
}

#[tokio::test]
async fn a_worktree_whose_folder_is_gone_can_be_left() {
    for action in ["keep", "remove"] {
        let mut s = set("sub").await;
        std::fs::write(s.dir.path().join("sub/b.txt"), "b").unwrap();
        git(s.dir.path(), &["add", "."]);
        git(s.dir.path(), &["commit", "-qm", "b"]);
        assert!(!s.turn(vec![enter()]).await[0].error);
        let tree = s.dir.path().join("sub/.claude/worktrees/t");
        git(&tree, &["commit", "-qm", "WORK", "--allow-empty"]);
        std::fs::remove_dir_all(&tree).unwrap();
        let r = s.turn(vec![exit(action), write("back.txt")]).await;
        assert!(!r[0].error && r[0].text.contains("no longer"), "{}", r[0].text);
        assert!(s.dir.path().join("sub/back.txt").exists(), "{}", r[1].text);
        assert!(git(s.dir.path(), &["log", "--all", "--oneline"]).contains("WORK"));
    }
}

#[tokio::test]
async fn leaving_a_worktree_names_the_branch_it_is_really_on() {
    let mut s = set("").await;
    s.turn(vec![enter()]).await;
    git(&s.tree(), &["switch", "-qc", "fix-login"]);
    let r = s.turn(vec![exit("keep")]).await;
    assert!(r[0].text.contains("on branch fix-login"), "{}", r[0].text);
    let mut s = set("").await;
    s.turn(vec![enter()]).await;
    git(&s.tree(), &["checkout", "-q", "--detach"]);
    let r = s.turn(vec![exit("keep")]).await;
    assert!(r[0].text.contains(&format!("at commit {}", git(s.dir.path(), &["rev-parse", "HEAD"]))), "{}", r[0].text);
}

#[tokio::test]
async fn the_question_for_a_removal_names_the_folder() {
    let mut s = set("").await;
    let remove = ("ExitWorktree", json!({"action": "remove", "discard_changes": true}));
    s.turn(vec![enter(), exit("remove"), enter(), remove]).await;
    let asked: Vec<_> = s.user.asked.lock().unwrap().iter().map(|q| q.to_string()).collect();
    assert!(asked[1].contains(".claude/worktrees/t ") && !asked[1].contains("PermanentDelete"), "{}", asked[1]);
    assert!(asked[1].contains("git ignores"), "{}", asked[1]);
    assert!(asked[3].contains(".claude/worktrees/t ") && asked[3].contains("saved nowhere else"), "{}", asked[3]);
}

#[tokio::test]
async fn a_full_path_in_a_worktree_is_written_without_a_question() {
    let mut s = set("").await;
    let full = display(&s.tree().components().collect::<PathBuf>()) + "/full.txt";
    let r = s.turn(vec![enter(), write("rel.txt"), write(&full), ("Read", json!({ "file_path": full }))]).await;
    assert!(s.tree().join("rel.txt").exists() && s.tree().join("full.txt").exists(), "{}", r[2].text);
    let asked: Vec<_> = s.user.asked.lock().unwrap().iter().map(|q| q.to_string()).collect();
    assert_eq!(asked.len(), 1, "only for the worktree itself: {asked:?}");
}

#[tokio::test]
async fn a_worktree_that_git_could_not_make_leaves_nothing_behind() {
    let mut s = set("").await;
    let dir = s.dir.path().to_path_buf();
    let branches = || git(&dir, &["branch", "--list", "worktree-*"]);
    // A filter that the repository needs, and that fails.
    std::fs::write(dir.join(".gitattributes"), "a.txt filter=bad\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "filter"]);
    git(&dir, &["config", "filter.bad.smudge", "false"]);
    git(&dir, &["config", "filter.bad.required", "true"]);
    let r = s.turn(vec![enter()]).await;
    assert!(r[0].error && r[0].text.contains("a.txt"), "{}", r[0].text);
    assert_eq!(branches(), "");
    // A hook that fails, after which git leaves the folder as well.
    git(&dir, &["config", "filter.bad.smudge", "cat"]);
    std::fs::create_dir_all(dir.join(".git/hooks")).unwrap();
    let hook = dir.join(".git/hooks/post-checkout");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert!(s.turn(vec![enter()]).await[0].error);
    assert!(branches().is_empty() && !s.tree().exists());
    std::fs::remove_file(&hook).unwrap();
    let r = s.turn(vec![enter()]).await;
    assert!(!r[0].error, "{}", r[0].text);
}

#[tokio::test]
async fn a_failure_removes_no_branch_or_folder_that_was_there_before() {
    let mut s = set("").await;
    let dir = s.dir.path().to_path_buf();
    git(&dir, &["branch", "worktree-t"]);
    assert!(s.turn(vec![enter()]).await[0].error);
    assert!(!git(&dir, &["branch", "--list", "worktree-t"]).is_empty());
    git(&dir, &["branch", "-D", "worktree-t"]);
    git(&dir, &["worktree", "add", "-q", "-b", "mine", ".claude/worktrees/t"]);
    std::fs::write(s.tree().join("unsaved.txt"), "x").unwrap();
    assert!(s.turn(vec![enter()]).await[0].error);
    assert!(s.tree().join("unsaved.txt").exists());
    assert_eq!(git(&dir, &["branch", "--list", "worktree-t"]), "");
}

#[tokio::test]
async fn a_project_that_is_a_worktree_itself_is_never_removed() {
    let main = tempfile::tempdir().unwrap();
    git(main.path(), &["init", "-q"]);
    std::fs::write(main.path().join("a.txt"), "a").unwrap();
    git(main.path(), &["add", "."]);
    git(main.path(), &["commit", "-qm", "a"]);
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("p");
    git(main.path(), &["worktree", "add", "-q", "-b", "mine", &display(&project)]);
    std::fs::write(project.join("unsaved.txt"), "x").unwrap();
    let mut s = session(dir, &project).await;
    let remove = || ("ExitWorktree", json!({"action": "remove", "discard_changes": true}));
    let r = s.turn(vec![remove()]).await;
    assert!(r[0].error && r[0].text.contains("not in a worktree"), "{}", r[0].text);
    let r = s.turn(vec![enter(), write("b.txt"), remove(), remove()]).await;
    assert!(!r[2].error && r[3].error, "{} {}", r[2].text, r[3].text);
    assert!(project.join("unsaved.txt").exists() && !project.join(".claude/worktrees/t").exists());
    assert_eq!(git(main.path(), &["worktree", "list"]).lines().count(), 2);
    assert!(!git(main.path(), &["branch", "--list", "mine"]).is_empty());
    // Nor can the session go into its own folder or the repository that it belongs to, and leave them by removal.
    for path in [&project, main.path()] {
        let r = s.turn(vec![("EnterWorktree", json!({"path": display(path)}))]).await;
        assert!(r[0].error, "{}", r[0].text);
    }
}

#[tokio::test]
async fn a_worktree_that_was_there_before_can_be_entered_but_not_removed() {
    let mut s = set("").await;
    let dir = s.dir.path().to_path_buf();
    let beside = tempfile::tempdir().unwrap();
    let old = beside.path().join("old");
    git(&dir, &["worktree", "add", "-q", "-b", "mine", &display(&old)]);
    let go = ("EnterWorktree", json!({"path": display(&old)}));
    let remove = ("ExitWorktree", json!({"action": "remove", "discard_changes": true}));
    let r = s.turn(vec![go, write("new.txt"), remove, ("ExitWorktree", json!({"action": "keep"})), write("here.txt")]).await;
    assert!(!r[0].error && r[0].text.contains("on branch mine"), "{}", r[0].text);
    assert!(s.user.asked.lock().unwrap()[0].to_string().contains("old"), "the question names the folder");
    assert!(r[2].error && r[2].text.contains("not removed"), "{}", r[2].text);
    assert!(!r[3].error && old.join("new.txt").exists(), "{}", r[3].text);
    assert!(dir.join("here.txt").exists());
    let other = tempfile::tempdir().unwrap();
    for bad in [json!({"path": display(other.path())}), json!({"path": display(&old), "name": "x"})] {
        assert!(s.turn(vec![("EnterWorktree", bad)]).await[0].error);
    }
}

#[tokio::test]
async fn a_worktree_gets_a_name_if_the_call_has_none() {
    let mut s = set("").await;
    let r = s.turn(vec![("EnterWorktree", json!({}))]).await;
    assert!(!r[0].error && r[0].text.contains("on branch worktree-work-"), "{}", r[0].text);
}

#[tokio::test]
async fn a_worktree_whose_folder_is_away_stays_known_to_git() {
    let mut s = set("").await;
    let dir = s.dir.path().to_path_buf();
    git(&dir, &["worktree", "add", "-q", "--detach", ".claude/worktrees/t"]);
    std::fs::rename(s.tree(), dir.join("away")).unwrap();
    let r = s.turn(vec![enter()]).await;
    assert!(r[0].error && r[0].text.contains("already"), "{}", r[0].text);
    assert_eq!(git(&dir, &["worktree", "list"]).lines().count(), 2);
    assert_eq!(git(&dir, &["branch", "--list", "worktree-t"]), "");
}

#[tokio::test]
async fn going_into_a_worktree_opens_nothing_that_a_rule_closes() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/a.txt"), "a").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-qm", "a"]);
    let root = dir.path().join("sub");
    let (closed, linked) = (root.join("trees/x"), dir.path().join("y"));
    git(dir.path(), &["worktree", "add", "-q", "--detach", &display(&closed)]);
    git(dir.path(), &["worktree", "add", "-q", "--detach", &display(&linked)]);
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::remove_dir_all(linked.join("sub")).unwrap();
    link(&linked.join("sub"), &other);
    let (user, model) = (Arc::new(Script::default()), Arc::new(Fake::default()));
    let settings = Settings::new(&root).unwrap().deny("Edit(trees/**)").unwrap();
    let mut c = Config::new(model.clone(), settings, user.clone());
    c.skills.clear();
    c.hold_back.clear();
    let agent = start(c).await.unwrap();
    let mut s = Set { dir, user, model, agent };
    let go = |p: &Path| ("EnterWorktree", json!({"path": display(p)}));
    let r = s.turn(vec![go(&linked)]).await;
    assert!(r[0].error && r[0].text.contains("leads out"), "{}", r[0].text);
    let r = s.turn(vec![go(&closed), write("new.txt")]).await;
    assert!(!r[0].error && r[1].error && !closed.join("sub/new.txt").exists(), "{} {}", r[0].text, r[1].text);
}

#[tokio::test]
async fn an_idle_agent_is_gone_with_the_worktree_it_worked_in() {
    let mut s = set("").await;
    let agent = |n: &str| ("Agent", json!({"description": "d", "prompt": "p", "name": n}));
    let send = |n: &str| ("SendMessage", json!({"to": n, "message": "add a file"}));
    let one = |c: (&str, Value)| calls(std::slice::from_ref(&c));
    let list = vec![
        one(agent("home")), says("report"), one(enter()), one(agent("away")), says("report"), one(exit("remove")), one(enter()),
        one(send("away")), one(("ListAgents", json!({}))), says("done"),
    ];
    *s.model.replies.lock().unwrap() = list;
    (0..4).for_each(|_| s.user.will(Answer::Yes));
    s.agent.say("go", &mut |_| {}).await.unwrap();
    let sent = s.model.sent.lock().unwrap();
    let of = |m: &Message| if let Message::Results(r) = m { Some(r[0].clone()) } else { None };
    let all: Vec<_> = sent.last().unwrap().iter().filter_map(of).collect();
    let [.., removed, _, sent_to, list] = &all[..] else { panic!("{all:?}") };
    assert!(removed.text.contains("Removed the worktree"), "{}", removed.text);
    // Also when a new worktree is in the same place.
    assert!(sent_to.error && sent_to.text.contains("worktree was removed"), "{}", sent_to.text);
    assert!(list.text.contains("home") && !list.text.contains("away"), "{}", list.text);
}

#[cfg(unix)]
#[tokio::test]
async fn a_saved_session_does_not_wait_for_a_worktree_that_a_dropped_turn_still_makes() {
    let mut s = set("").await;
    let marks = tempfile::tempdir().unwrap();
    let config = |s: &Set, resume| {
        let mut c = Config::new(s.model.clone(), Settings::new(s.dir.path()).unwrap(), s.user.clone());
        c.skills.clear();
        c.hold_back.clear();
        c.store = Some(Store::open(&marks.path().join("store")).unwrap());
        c.resume = resume;
        c
    };
    s.agent = start(config(&s, None)).await.unwrap();
    s.turn(vec![]).await;
    let mark = |name: &str| marks.path().join(name);
    let (started, go, ended) = (mark("started"), mark("go"), mark("ended"));
    // It ends by itself after 20 seconds, so that a session that waits for it goes on, and the test fails.
    let script = format!(
        "#!/bin/sh\necho > '{}'; n=0\nwhile [ ! -e '{}' ] && [ $n -lt 200 ]; do sleep 0.1; n=$((n+1)); done\necho > '{}'\n",
        display(&started), display(&go), display(&ended)
    );
    let path = s.dir.path().join(".git/hooks/post-checkout");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    dropped(&mut s, enter()).await;
    until(|| started.exists()).await;
    s.turn(vec![]).await;
    assert!(!ended.exists(), "the session waited for git");

    // Once it is made, it is saved, also if no step follows.
    std::fs::write(&go, "").unwrap();
    let saved = || {
        let db = rusqlite::Connection::open(marks.path().join("store/sessions.db")).unwrap();
        db.query_row("SELECT data FROM state WHERE key = 'worktree'", [], |r| r.get::<_, String>(0)).unwrap()
    };
    until(|| saved() != "null").await;
    assert_eq!(saved(), json!(s.tree()).to_string());
    assert!(s.turn(vec![enter()]).await[0].text.contains("already"));
    let store = Store::open(&marks.path().join("store")).unwrap();
    let id = store.list(&Which::default()).unwrap()[0].id.clone();
    s.agent = start(config(&s, None)).await.unwrap();
    s.agent = start(config(&s, Some(id))).await.unwrap();
    s.turn(vec![]).await;
    let sent = format!("{:?}", s.model.sent.lock().unwrap().last().unwrap());
    assert!(sent.contains(&format!("worktree {}", display(&s.tree()))), "{sent}");
}

/// Puts a `post-checkout` hook into the repository.
fn hook(s: &Set, script: &str) {
    let path = s.dir.path().join(".git/hooks/post-checkout");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// A shell loop that lasts until the file is there, or two minutes if the test fails.
fn wait_for(file: &Path) -> String {
    let file = display(file);
    format!("n=0; while [ ! -e '{file}' ] && [ $n -lt 1200 ]; do sleep 0.1; n=$((n+1)); done")
}

#[tokio::test]
async fn a_program_that_a_hook_leaves_running_does_not_hold_up_the_worktree_tools() {
    let mut s = set("").await;
    let marks = tempfile::tempdir().unwrap();
    let (go, ended) = (marks.path().join("go"), marks.path().join("ended"));
    // It keeps the output of git open.
    hook(&s, &format!("({}; echo > '{}') &", wait_for(&go), display(&ended)));
    let r = s.turn(vec![enter()]).await;
    assert!(!r[0].error && !ended.exists(), "{}", r[0].text);
    std::fs::write(&go, "").unwrap();
    until(|| ended.exists()).await;
}

#[tokio::test]
async fn a_worktree_that_is_still_being_made_is_said_to_be_so() {
    let mut s = set("").await;
    let marks = tempfile::tempdir().unwrap();
    let (go, started) = (marks.path().join("go"), marks.path().join("started"));
    hook(&s, &format!("echo > '{}'; {}", display(&started), wait_for(&go)));
    dropped(&mut s, enter()).await;
    until(|| started.exists()).await;
    // Asking does not wait, which would hold up everything else on this thread.
    let r = s.turn(vec![exit("remove")]).await;
    assert!(r[0].error && r[0].text.contains("still being made or removed"), "{}", r[0].text);
    assert!(!go.exists() && s.tree().join("a.txt").exists());
    std::fs::write(&go, "").unwrap();
    // This one waits until it is made.
    let r = s.turn(vec![exit("keep")]).await;
    assert!(!r[0].error && r[0].text.contains("Left the worktree"), "{}", r[0].text);
}

#[tokio::test]
async fn changes_that_git_was_told_to_overlook_are_not_thrown_away_unasked() {
    for mark in ["--skip-worktree", "--assume-unchanged"] {
        let mut s = set("").await;
        // A name that git would quote, and one that is checked out with other line ends than it is saved with.
        std::fs::write(s.dir.path().join(" né w.txt"), "a\nb\n").unwrap();
        std::fs::write(s.dir.path().join("gone.txt"), "g").unwrap();
        std::fs::write(s.dir.path().join(".gitattributes"), "*.txt text eol=crlf\n").unwrap();
        git(s.dir.path(), &["add", "."]);
        git(s.dir.path(), &["commit", "-qm", "more"]);
        assert!(!s.turn(vec![enter()]).await[0].error);
        let tree = s.tree();
        git(&tree, &["update-index", mark, "a.txt", " né w.txt", "gone.txt"]);
        // As in a sparse checkout, where a marked file is not there.
        std::fs::remove_file(tree.join("gone.txt")).unwrap();
        std::fs::write(tree.join("a.txt"), "my work").unwrap();
        let r = s.turn(vec![exit("remove")]).await;
        assert!(r[0].error && r[0].text.contains("a.txt") && tree.exists(), "{mark}: {}", r[0].text);
        assert!(!r[0].text.contains("né") && !r[0].text.contains("gone.txt"), "{}", r[0].text);
        std::fs::write(tree.join(" né w.txt"), "a\r\nmy work\r\n").unwrap();
        std::fs::write(tree.join("a.txt"), "a").unwrap();
        let r = s.turn(vec![exit("remove")]).await;
        assert!(r[0].error && r[0].text.contains("né w.txt") && tree.exists(), "{mark}: {}", r[0].text);
        // What is marked but as it was saved is no reason to keep the worktree.
        std::fs::write(tree.join(" né w.txt"), "a\r\nb\r\n").unwrap();
        let r = s.turn(vec![exit("remove")]).await;
        assert!(!r[0].error && !tree.exists(), "{mark}: {}", r[0].text);
    }
}
