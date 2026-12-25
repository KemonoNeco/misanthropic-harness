//! The copy of the project that Claude Code works in: a worktree with a branch of its own, outside the project.

use misan_harness::env::Env;
use misan_harness::settings::{display, native};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut c = Command::new("git");
    // What its filters start gets no keys.
    for name in Env::default().left_out(&[]) {
        c.env_remove(name);
    }
    // Else a mere look at the state writes into the repository of the user.
    c.arg("--no-optional-locks").args(args).current_dir(native(dir)).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // no console window
    let out = c.output().map_err(|e| format!("git could not start: {e}."))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim_end().to_string();
    if out.status.success() { Ok(text(&out.stdout)) } else { Err(format!("git: {}", text(&out.stderr))) }
}

/// What a copy would start from.
pub struct Start {
    pub commit: String,
    /// Files that were changed and not committed, which the copy does not have.
    pub left_behind: usize,
}

pub fn start(project: &Path) -> Result<Start, String> {
    let commit = git(project, &["rev-parse", "--verify", "HEAD"])
        .map_err(|_| "This only works in a Git repository with a commit, since the task is done in a copy of the last one.".to_string())?;
    let left_behind = git(project, &["status", "--porcelain"])?.lines().count();
    Ok(Start { commit, left_behind })
}

#[derive(Clone)]
pub struct Copy {
    pub root: PathBuf,
    /// The project in it, which is a folder below `root` if the original is one of its repository.
    pub project: PathBuf,
    pub branch: String,
    pub base: String,
    original: PathBuf,
}

impl Copy {
    pub fn make(original: &Path, folder: &Path, name: &str, base: &str) -> Result<Copy, String> {
        std::fs::create_dir_all(folder).map_err(|e| format!("The folder for copies can't be made: {e}."))?;
        let (root, branch) = (folder.join(name), format!("handover-{name}"));
        // No hook of the repository runs: there is none in this folder.
        let none = format!("core.hooksPath={}", display(folder));
        git(original, &["-c", &none, "worktree", "add", "--quiet", "--no-track", "-b", &branch, &display(&root), base])?;
        let project = root.join(git(original, &["rev-parse", "--show-prefix"])?);
        let copy = Copy { root, project, branch, base: base.into(), original: original.into() };
        if !copy.project.is_dir() {
            copy.remove();
            return Err("The project's folder is not committed yet, so a copy would not have it.".into());
        }
        Ok(copy)
    }

    /// Commits what is there on the branch of the copy, and says what changed since the start, or nothing if nothing did.
    pub fn changes(&self, message: &str) -> Result<Option<String>, String> {
        let mut problem = String::new();
        if !git(&self.root, &["status", "--porcelain"])?.is_empty() {
            let none = format!("core.hooksPath={}", display(self.root.parent().unwrap_or(&self.root)));
            let commit = ["-c", &none, "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", message];
            if let Err(e) = git(&self.root, &["add", "--all"]).and_then(|_| git(&self.root, &commit)) {
                problem = format!("\nThis is not committed there, since that failed: {e}");
            }
        }
        // Against the files, so that it also has what could not be committed.
        let stat = git(&self.root, &["diff", "--stat=100", &self.base])?;
        Ok((!stat.is_empty()).then(|| stat + &problem))
    }

    /// Only for one without any changes. Git removes none that has some.
    pub fn remove(&self) {
        let removed = git(&self.original, &["worktree", "remove", &display(&self.root)]);
        if removed.is_ok() && git(&self.original, &["rev-parse", &self.branch]).as_ref() == Ok(&self.base) {
            let _ = git(&self.original, &["branch", "-D", &self.branch]);
        }
    }
}
