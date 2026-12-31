//! The copy of the project that Claude Code works in: a worktree with a branch of its own, outside the project.

use misan_harness::env::Env;
use misan_harness::settings::{display, native};
use misan_harness::tools::cut;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut c = Command::new("git");
    // What its filters start gets no keys.
    for name in Env::default().left_out(&[]) {
        c.env_remove(name);
    }
    // Else a mere look at the state writes into the repository of the user.
    c.arg("--no-optional-locks");
    // The user's settings can hide new files, or leave out those with a long path on Windows. Then they would be lost.
    // The settings of a repository can name a program that is started for a mere look.
    c.args(["-c", "core.fsmonitor=false"]);
    c.args(["-c", "status.showUntrackedFiles=all", "-c", "core.longpaths=true"]).args(args).current_dir(native(dir)).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // no console window
    let out = c.output().map_err(|e| format!("git could not start: {e}."))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim_end().to_string();
    if out.status.success() { Ok(text(&out.stdout)) } else { Err(format!("git: {}", text(&out.stderr))) }
}

/// What a copy would start from.
pub struct Start {
    pub commit: String,
    /// The folder of the whole repository, which the copy has, and where the project is in it.
    pub top: PathBuf,
    pub prefix: String,
    /// Files that were changed and not committed, which the copy does not have. Not known if looking for them could start a program that the
    /// repository names, since the user has said yes to nothing yet.
    pub left_behind: Option<usize>,
}

/// Whether the settings of the repository itself, and not those of the user, name filters. Git runs these to compare a file. In doubt, they do.
fn names_filters(project: &Path) -> bool {
    match git(project, &["config", "--includes", "--show-scope", "--name-only", "--list"]) {
        Ok(all) => all.lines().any(|l| l.split_once('\t').is_none_or(|(scope, name)| !matches!(scope, "global" | "system" | "command") && name.to_lowercase().starts_with("filter."))),
        Err(_) => true,
    }
}

pub fn start(project: &Path) -> Result<Start, String> {
    let commit = git(project, &["rev-parse", "--verify", "HEAD"])
        .map_err(|_| "This only works in a Git repository with a commit, since the task is done in a copy of the last one.".to_string())?;
    // Not into submodules, since their settings can name filters too.
    let status = ["status", "--porcelain", "--ignore-submodules=dirty"];
    let left_behind = if names_filters(project) { None } else { Some(git(project, &status)?.lines().count()) };
    let top = git(project, &["rev-parse", "--show-toplevel"])?.into();
    Ok(Start { commit, top, prefix: git(project, &["rev-parse", "--show-prefix"])?, left_behind })
}

#[derive(Clone)]
pub struct Copy {
    pub root: PathBuf,
    /// The project in it, which is a folder below `root` if the original is one of its repository.
    pub project: PathBuf,
    pub branch: String,
    base: String,
    original: PathBuf,
}

/// What was done in a copy. The names in it were chosen there.
pub struct Changes {
    pub text: String,
    /// All of it is on the branch that the copy was made with.
    pub on_branch: bool,
}

impl Copy {
    pub fn make(original: &Path, folder: &Path, name: &str) -> Result<Copy, String> {
        let from = start(original)?;
        std::fs::create_dir_all(folder).map_err(|e| format!("The folder for copies can't be made: {e}."))?;
        let root = folder.join(name);
        let copy = Copy {
            project: root.join(&from.prefix),
            root,
            branch: format!("handover-{name}"),
            base: from.commit,
            original: original.into(),
        };
        // No hook of the repository runs: there is none in this folder.
        let none = format!("core.hooksPath={}", display(folder));
        let root = display(&copy.root);
        let made = git(original, &["-c", &none, "worktree", "add", "--quiet", "--no-track", "-b", &copy.branch, &root, &copy.base]);
        if made.is_err() {
            copy.remove_branch();
        }
        made?;
        if !copy.project.is_dir() {
            copy.remove()?;
            return Err("The project's folder is not committed yet, so a copy would not have it.".into());
        }
        Ok(copy)
    }

    /// Commits what is there on the branch of the copy, and says what was done since the start, or nothing if nothing was.
    pub fn changes(&self, message: &str) -> Result<Option<Changes>, String> {
        let mut parts = vec![];
        let branch = git(&self.root, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        let mut on_branch = branch == self.branch;
        if !on_branch {
            parts.push(format!("It left the branch of the copy, and is now on: {branch}"));
        }
        let mut not_committed = String::new();
        if !git(&self.root, &["status", "--porcelain"])?.is_empty() {
            let none = format!("core.hooksPath={}", display(self.root.parent().unwrap_or(&self.root)));
            let commit = ["-c", &none, "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", message];
            if let Err(e) = git(&self.root, &["add", "--all"]).and_then(|_| git(&self.root, &commit)) {
                on_branch = false;
                not_committed = format!("These are only in the files, since they could not be committed: {e}\n{}", git(&self.root, &["status", "--porcelain"])?);
            }
        }
        let stat = git(&self.root, &["diff", "--stat=100", &self.base])?;
        if !stat.is_empty() {
            parts.push(short(&stat));
        }
        if !not_committed.is_empty() {
            parts.push(short(&not_committed));
        }
        // Commits that it made and then left again, such as on another branch.
        let seen = git(&self.root, &["log", "--walk-reflogs", "--format=%H", "HEAD"])?;
        let seen: Vec<_> = seen.lines().collect();
        if stat.is_empty() && not_committed.is_empty() {
            if let Some(commit) = seen.iter().find(|c| **c != self.base) {
                on_branch = false;
                parts.push(format!("It made commits, the last one {commit}, that are not part of what is there now"));
            }
        }
        let ignored = git(&self.root, &["status", "--porcelain", "--ignored=matching"])?;
        let ignored: Vec<_> = ignored.lines().filter_map(|l| l.strip_prefix("!! ")).collect();
        if !ignored.is_empty() {
            parts.push(short(&format!("Files that Git ignores, which are not committed: {}", ignored.join(", "))));
        }
        Ok((!parts.is_empty()).then(|| Changes { text: parts.join("\n"), on_branch: on_branch && !stat.is_empty() }))
    }

    /// Only for one where [`Copy::changes`] found nothing.
    pub fn remove(&self) -> Result<(), String> {
        git(&self.original, &["worktree", "remove", &display(&self.root)])?;
        self.remove_branch();
        Ok(())
    }

    /// Not if there is anything new on it.
    fn remove_branch(&self) {
        if git(&self.original, &["rev-parse", "--verify", &format!("refs/heads/{}", self.branch)]).as_ref() == Ok(&self.base) {
            let _ = git(&self.original, &["branch", "-D", &self.branch]);
        }
    }
}

fn short(text: &str) -> String {
    const MOST: usize = 3_000;
    if text.len() > MOST { format!("{}\n...", cut(text, MOST)) } else { text.into() }
}
