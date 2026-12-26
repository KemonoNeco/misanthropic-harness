//! Git for the folders that an agent makes itself, so that what is changed in them later can be undone, also by a command.
//!
//! Only a folder that was not there before the call, and that lies in no repository, gets it. A folder in the project or in one that
//! the user granted belongs to what is theirs, so it gets none, unless the program said that the place is the agent's own.

use misan_harness::env::Env;
use misan_harness::settings::{native, Below, Settings};
use misan_harness::tools::Access;
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

/// The most entries of a new folder that are looked at for keys.
const LOOKS_AT: usize = 2_000;

#[derive(Clone)]
pub struct Made {
    /// Places where all folders are made by agents.
    pub own: Vec<PathBuf>,
    pub settings: Arc<Settings>,
    /// One at a time, since two calls can make the same folder.
    pub busy: Arc<Mutex<()>>,
}

impl Made {
    /// The folder that this call would make, the topmost one if there are several.
    pub fn would_make(&self, access: &Access, input: &Value, project: &Path) -> Option<PathBuf> {
        let folder = match access {
            Access::Change(p) => p.real().iter().find_map(|f| missing(f.parent()?))?,
            Access::Shell(_) => missing(&project.join(folder_of(input["command"].as_str()?)?))?,
            _ => return None,
        };
        let is_plain = folder.components().all(|c| !matches!(c, Component::ParentDir | Component::CurDir));
        is_plain.then_some(folder)
    }

    /// Puts it under Git, if it is there now and no reason speaks against it. Says whether it did.
    pub fn begin(&self, folder: &Path, by_command: bool) -> bool {
        let _one = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        let Ok(folder) = folder.canonicalize() else { return false };
        let is_hidden = folder.file_name().is_none_or(|n| n.to_string_lossy().starts_with('.'));
        if is_hidden || !folder.is_dir() || folder.ancestors().any(|a| a.join(".git").exists()) || !self.is_place(&folder) {
            return false;
        }
        // What a command put there can come from anywhere.
        if self.settings.keys_below(&folder, LOOKS_AT) != Below::Nothing || (by_command && has_files(&folder)) {
            return false;
        }
        let done = git(&folder, &["init", "--quiet", "--template="])
            // The files stay as the agent wrote them.
            && git(&folder, &["config", "core.autocrlf", "false"])
            && git(&folder, &["add", "--all"])
            && git(&folder, &["commit", "--quiet", "--allow-empty", "--no-verify", "--message", "The folder as the agent made it"]);
        if !done {
            // It was not there before, so it is ours.
            let _ = std::fs::remove_dir_all(folder.join(".git"));
        }
        done
    }

    fn is_place(&self, folder: &Path) -> bool {
        let below = |of: &Path| of.canonicalize().is_ok_and(|of| folder.starts_with(&of) && folder != of);
        if self.own.iter().any(|o| below(o)) {
            return true;
        }
        let theirs = below(self.settings.project()) || self.settings.folders().all().iter().any(|g| below(g));
        // Nor one of the system or of a program.
        !theirs && self.settings.may_grant(folder).is_ok()
    }
}

fn missing(folder: &Path) -> Option<PathBuf> {
    // A link that leads nowhere is there, too.
    let top = folder.ancestors().take_while(|a| a.symlink_metadata().is_err()).last()?;
    Some(top.into())
}

fn has_files(folder: &Path) -> bool {
    let Ok(all) = std::fs::read_dir(folder) else { return true };
    all.flatten().any(|e| e.file_type().map_or(true, |t| !t.is_dir()) || has_files(&e.path()))
}

/// The folder that a command makes, if it does nothing else and that is plain to see.
fn folder_of(command: &str) -> Option<&str> {
    if command.contains([';', '|', '&', '\n', '\r', '`', '$', '(', ')', '{', '}', '<', '>', '*', '?', '[', '~', '%', ',', '#']) {
        return None;
    }
    const STARTS: &[&str] = &["mkdir -p ", "mkdir ", "md ", "New-Item -ItemType Directory -Path ", "New-Item -ItemType Directory "];
    let rest = STARTS.iter().find_map(|s| command.trim().strip_prefix(s))?.trim();
    let bare = ['"', '\''].iter().find_map(|q| rest.strip_prefix(*q)?.strip_suffix(*q));
    let is_one = bare.is_some() || !rest.contains(char::is_whitespace);
    let folder = bare.unwrap_or(rest);
    (is_one && !folder.is_empty() && !folder.starts_with('-') && !folder.contains(['"', '\''])).then_some(folder)
}

/// Whether it went well. It does not if Git is missing.
fn git(folder: &Path, args: &[&str]) -> bool {
    let mut c = Command::new("git");
    // Nothing that it starts gets keys, and nothing leads it to another repository.
    let leads = std::env::vars_os().map(|(n, _)| n).filter(|n| n.to_string_lossy().to_uppercase().starts_with("GIT_"));
    let settings = |n: &std::ffi::OsString| n.to_string_lossy().to_uppercase().starts_with("GIT_CONFIG");
    for name in leads.filter(|n| !settings(n)).chain(Env::default().left_out(&[]).into_iter().map(Into::into)) {
        c.env_remove(name);
    }
    // No hooks or signatures of the user, since this is no commit of theirs.
    for set in ["core.hooksPath=/dev/null", "commit.gpgSign=false", "core.fsmonitor=false", "core.longpaths=true", "core.safecrlf=false", "user.name=misanthropic", "user.email=agent@localhost"] {
        c.args(["-c", set]);
    }
    c.args(args).current_dir(native(folder)).env("GIT_TERMINAL_PROMPT", "0");
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // no console window
    c.status().is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::folder_of;

    #[test]
    fn only_a_command_that_makes_one_folder_and_nothing_else_counts() {
        for (command, folder) in [("mkdir a", "a"), ("mkdir -p a/b", "a/b"), ("mkdir \"my notes\"", "my notes"), ("New-Item -ItemType Directory -Path x", "x")] {
            assert_eq!(folder_of(command), Some(folder), "{command}");
        }
        for command in ["mkdir a b", "mkdir a && cp x a", "mkdir", "mkdir $HOME/a", "mkdir -m 777 a", "mkdir 'a' 'b'", "mkdir ~/a", "ls a", "mkdirx a"] {
            assert_eq!(folder_of(command), None, "{command}");
        }
    }
}
