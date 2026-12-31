//! Tells [git-ai](https://usegitai.com) which files an agent changed and with which model, so that it can note with each commit who wrote what.
//! The harness only commits where git-ai is set up (C20), but git-ai knows of no model that works here unless it is told.
//!
//! **What it is told:** the files, the model and the number of the session, which is the one in the store and in the record. Never what was said.
//! git-ai has a place for the conversation, and that stays empty, since it keeps such a text elsewhere than the harness.
//!
//! **Before a change** it hears of files that changed since the last look, as the user's work. Else it would take that for the model's.
//!
//! **What this can't see:** What a command changes and commits at once is over before anybody could look. What a command does that goes on in the
//! background counts as the user's, and so does what the user changes while a call runs as the model's. Files that Git ignores are left out.
//!
//! Without git-ai, or outside of a repository, nothing happens. If it fails, the work goes on, and the user hears of it once.

use futures::future::BoxFuture;
use misan_harness::env::Env;
use misan_harness::plugin::{Called, Events, Hooks, Look, Plugin, Registry, Then};
use misan_harness::settings::{display, native};
use misan_harness::tools::Access;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// The name of the harness for git-ai, beside that of the model.
const AGENT: &str = "misanthropic-harness";
/// How long git-ai or Git may take for one look.
const PATIENCE: Duration = Duration::from_secs(8);
/// Far more than all looks of a call take, so that the model never hears of it.
const LIMIT: Duration = Duration::from_secs(120);
/// After so many failures in a row it is left alone, or each call of the session would wait for it.
const FAILS: u32 = 3;
/// If more files than this changed at once, such as after a switch of the branch, that is no work on them.
const MOST: usize = 1_000;

/// The plugin. One for all sessions of a program, so that they know of each other's changes.
#[derive(Clone, Default)]
pub struct GitAi {
    /// Where the program is. Without it, it is looked for, also again if it is installed later.
    program: Option<PathBuf>,
    /// How the changed files of each repository were at the last look.
    seen: Arc<tokio::sync::Mutex<HashMap<PathBuf, Files>>>,
}

/// Files with the time and size that they had. Nothing for one that is gone.
type Files = HashMap<PathBuf, Option<(SystemTime, u64)>>;

impl GitAi {
    pub fn new() -> GitAi {
        GitAi::default()
    }

    /// With this program.
    pub fn at(program: PathBuf) -> GitAi {
        GitAi { program: Some(program), ..GitAi::default() }
    }

    fn program(&self) -> Option<PathBuf> {
        // Never one that lies in the project.
        self.program.clone().or_else(|| which::which_global("git-ai").ok())
    }
}

impl Plugin for GitAi {
    fn name(&self) -> &str {
        "git-ai"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.hooks(Tells { of: self.clone(), session: to.session().into(), events: to.events(), open: Mutex::default(), fails: AtomicU32::new(0), was_told: AtomicBool::new(false) });
        Ok(())
    }
}

/// What a call may change.
#[derive(Clone)]
enum About {
    Files(Vec<PathBuf>),
    /// Whatever Git finds.
    All,
}

struct Tells {
    of: GitAi,
    session: String,
    events: Events,
    /// The calls that run, and what each may change in which repository.
    open: Mutex<Vec<(String, PathBuf, About)>>,
    /// In a row.
    fails: AtomicU32,
    was_told: AtomicBool,
}

fn key(agent: u64, tool: &str, input: &Value) -> String {
    format!("{agent} {tool} {input}")
}

/// The top folder of the repository that this lies in.
fn repository(path: &Path) -> Option<PathBuf> {
    path.ancestors().find(|a| a.join(".git").exists()).map(native)
}

fn state(file: &Path) -> Option<(SystemTime, u64)> {
    let m = file.metadata().ok().filter(|m| m.is_file())?;
    Some((m.modified().ok()?, m.len()))
}

/// Starts a program there, gives it this, and returns what it said.
async fn run(program: &Path, args: &[&str], at: &Path, input: &str) -> Result<Vec<u8>, String> {
    let mut c = Command::new(program);
    // Nothing that it starts gets keys, and nothing leads it to another repository.
    for name in Env::default().left_out(&[]).into_iter().chain(["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"].map(Into::into)) {
        c.env_remove(name);
    }
    // The settings of a repository can name a program that Git starts for a mere look.
    c.envs([("GIT_CONFIG_COUNT", "1"), ("GIT_CONFIG_KEY_0", "core.fsmonitor"), ("GIT_CONFIG_VALUE_0", "false")]);
    c.args(args).current_dir(at).env("GIT_TERMINAL_PROMPT", "0").kill_on_drop(true);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // no console window
    let work = async {
        let mut child = c.spawn()?;
        if let Some(mut to) = child.stdin.take() {
            // One that ended without reading says why by itself.
            let _ = to.write_all(input.as_bytes()).await;
        }
        child.wait_with_output().await
    };
    match tokio::time::timeout(PATIENCE, work).await {
        Err(_) => Err(format!("it took longer than {} seconds", PATIENCE.as_secs())),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(o)) if o.status.success() => Ok(o.stdout),
        Ok(Ok(o)) => Err(String::from_utf8_lossy(&o.stderr).trim().chars().take(300).collect()),
    }
}

/// The files that differ from the last commit, with new ones and without those that Git ignores.
async fn changed(at: &Path) -> Result<Files, String> {
    let args = ["--no-optional-locks", "-c", "core.longpaths=true", "status", "--porcelain=v1", "-z", "--untracked-files=all", "--no-renames", "--ignore-submodules=all"];
    let out = run(Path::new("git"), &args, at, "").await?;
    let names = out.split(|b| *b == 0).filter_map(|l| l.get(3..)).map(|n| at.join(String::from_utf8_lossy(n).as_ref()));
    Ok(names.map(|f| (f.clone(), state(&f))).collect())
}

impl Tells {
    /// What is so now, of what the call is about.
    async fn now(&self, at: &Path, about: &About) -> Result<Files, String> {
        match about {
            About::Files(all) => Ok(all.iter().map(|f| (f.clone(), state(f))).collect()),
            About::All => changed(at).await,
        }
    }

    /// Looks what changed, and tells git-ai that it was this model, or else the user. False if there was nothing to tell.
    async fn looks(&self, at: &Path, about: &About, model: Option<String>) -> Result<bool, String> {
        let Some(program) = self.of.program() else { return Ok(false) };
        let mut all = self.of.seen.lock().await;
        let now = self.now(at, about).await?;
        let seen = all.entry(at.into()).or_default();
        let is_new = |(file, state): &(&PathBuf, &Option<_>)| match (seen.get(*file), state) {
            (Some(before), now) => before != *now,
            // One that is not there yet, before the call that makes it.
            (None, None) => matches!(about, About::All),
            (None, Some(_)) => true,
        };
        let mut new: Vec<_> = now.iter().filter(is_new).map(|(f, _)| display(f)).collect();
        new.sort();
        match about {
            About::All => *seen = now,
            About::Files(_) => seen.extend(now),
        }
        if new.is_empty() || new.len() > MOST {
            return Ok(false);
        }
        let what = match model {
            // It wants a conversation, and gets none.
            Some(model) => json!({
                "type": "ai_agent", "repo_working_dir": display(at), "edited_filepaths": new, "transcript": {"messages": []},
                "agent_name": AGENT, "model": model, "conversation_id": self.session,
            }),
            None => json!({"type": "human", "repo_working_dir": display(at), "will_edit_filepaths": new}),
        };
        run(&program, &["checkpoint", "agent-v1", "--hook-input", "stdin"], at, &what.to_string()).await.map(|_| true)
    }

    /// The same, and a failure is told once.
    async fn tells(&self, at: &Path, about: &About, model: Option<String>) {
        if self.fails.load(Ordering::SeqCst) >= FAILS {
            return;
        }
        let done = self.looks(at, about, model).await;
        if done == Ok(true) {
            self.fails.store(0, Ordering::SeqCst);
        }
        if let Err(why) = done {
            self.fails.fetch_add(1, Ordering::SeqCst);
            if !self.was_told.swap(true, Ordering::SeqCst) {
                let text = format!("git-ai could not be told who changed a file, so a commit may name the wrong author: {why}");
                self.events.tell(&text, Value::Null);
            }
        }
    }
}

impl Hooks for Tells {
    fn time_limit(&self) -> Duration {
        LIMIT
    }

    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (at, about) = match call.access {
                // One call changes files in one place.
                Access::Change(p) => (p.real().first().and_then(|f| repository(f)), About::Files(p.real().iter().map(|f| native(f)).collect())),
                Access::Shell(_) | Access::Within(_) => (repository(call.project), About::All),
                _ => return Ok(()),
            };
            let Some(at) = at.filter(|_| self.of.program().is_some()) else { return Ok(()) };
            self.tells(&at, &about, None).await;
            self.open.lock().unwrap_or_else(PoisonError::into_inner).push((key(call.agent.id, call.tool, call.input), at, about));
            Ok(())
        })
    }

    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        let key = key(call.agent.id, call.tool, call.input);
        let found = {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            let last = open.iter().rposition(|(k, ..)| *k == key).map(|i| open.remove(i));
            // One before it belongs to a call that was dropped, and will never end.
            open.retain(|(k, ..)| *k != key);
            last
        };
        Box::pin(async move {
            // Also after an error, since a command that failed can have changed files before that.
            if let Some((_, at, about)) = found.filter(|_| call.ran) {
                let model = call.by.map_or("unknown", |b| &b.model).to_string();
                self.tells(&at, &about, Some(model)).await;
            }
            Then::GoOn
        })
    }
}
