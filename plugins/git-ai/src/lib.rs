//! Tells [git-ai](https://usegitai.com) which files an agent changed and with which model, so that it can note with each commit who wrote what.
//! The harness only commits where git-ai is set up (C20), but git-ai knows of no model that works here unless it is told.
//!
//! **What it is told:** the files, the model and the number of the session, which is the one in the store and in the record. Never what was said.
//! git-ai has a place for the conversation, and that stays empty, since it keeps such a text elsewhere than the harness.
//!
//! **Before a change** it hears of files that changed since the last look. If no call runs in the repository, that is the user's work. Else it would
//! take that for the model's.
//!
//! **Agents that work at the same time,** also in other sessions of the program: What changed while one model's calls ran is that model's. If calls
//! of several models could have made a change, it is told that an agent did it, by an [unknown](UNKNOWN) model, since a wrong name is worse than
//! none. What Write and Edit change is always known.
//!
//! **What this can't see:** What a command changes and commits at once is over before anybody could look. What a command does that goes on in the
//! background counts as the user's, and what the user changes while a call runs counts as the model's. If a turn is stopped while an agent works
//! in it, what its command had changed counts as the user's from their next message on. Files that Git ignores are left out.
//!
//! Without git-ai, or outside of a repository, nothing happens. If it fails, the work goes on, and the user hears of it once.

use futures::future::BoxFuture;
use misan_harness::git;
use misan_harness::model::Giver;
use misan_harness::plugin::{Called, Events, Hooks, Look, Plugin, Registry, Then, Told};
use misan_harness::settings::{display, native};
use misan_harness::tools::Access;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// The name of the harness for git-ai, beside that of the model.
const AGENT: &str = "misanthropic-harness";
/// Stands for a model or a session that can't be told from others that worked at the same time.
const UNKNOWN: &str = "unknown";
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
    /// By the folder of the repository.
    all: Arc<tokio::sync::Mutex<HashMap<PathBuf, Repository>>>,
}

#[derive(Default)]
struct Repository {
    /// How the changed files were at the last look.
    seen: Files,
    /// The calls that run in it now, of all sessions.
    open: Vec<Open>,
}

/// A call that runs.
struct Open {
    key: String,
    session: String,
    about: About,
    by: By,
    /// Its turn may have been stopped, and then it never ends. Nothing is its work until it does.
    is_old: bool,
}

/// Whose work a change is.
#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct By {
    model: String,
    session: String,
}

impl By {
    /// Either of the two.
    fn or(self, other: &By) -> By {
        let same = |a: String, b: &String| if a == *b { a } else { UNKNOWN.into() };
        By { model: same(self.model, &other.model), session: same(self.session, &other.session) }
    }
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
        to.hooks(Tells { of: self.clone(), session: to.session().into(), events: to.events(), fails: AtomicU32::new(0), was_told: AtomicBool::new(false) });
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

impl About {
    fn has(&self, file: &PathBuf) -> bool {
        match self {
            About::Files(all) => all.contains(file),
            About::All => true,
        }
    }
}

impl Repository {
    /// Whose work this file is, if it changed since the last look. Nothing if only the user can have changed it.
    fn author(&self, file: &PathBuf, ended: Option<&By>) -> Option<By> {
        let running = self.open.iter().filter(|o| !o.is_old && o.about.has(file)).map(|o| &o.by);
        let mut all = ended.into_iter().chain(running);
        let first = all.next()?.clone();
        Some(all.fold(first, By::or))
    }

    /// Whether Write or Edit works on it now. When that is done, it says so itself.
    fn is_named(&self, file: &PathBuf) -> bool {
        self.open.iter().any(|o| !o.is_old && matches!(&o.about, About::Files(all) if all.contains(file)))
    }
}

struct Tells {
    of: GitAi,
    session: String,
    events: Events,
    /// In a row.
    fails: AtomicU32,
    was_told: AtomicBool,
}

/// No two agents of a program have the same number.
fn key(agent: u64, tool: &str, input: &Value) -> String {
    format!("{agent} {tool} {input}")
}

/// What all calls of an agent begin with.
fn of_agent(agent: u64) -> String {
    format!("{agent} ")
}

/// The top folder of the repository that this lies in.
fn repository(path: &Path) -> Option<PathBuf> {
    path.ancestors().find(|a| a.join(".git").exists()).map(native)
}

fn state(file: &Path) -> Option<(SystemTime, u64)> {
    let m = file.metadata().ok().filter(|m| m.is_file())?;
    Some((m.modified().ok()?, m.len()))
}

/// Starts a program, gives it this, and returns what it said.
async fn run(c: std::process::Command, input: &str) -> Result<Vec<u8>, String> {
    let mut c = Command::from(c);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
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
    let mut c = git::look(at);
    c.args(["status", "--porcelain=v1", "-z", "--untracked-files=all", "--no-renames", "--ignore-submodules=all"]);
    let out = run(c, "").await?;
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

    /// Looks what changed, and tells git-ai whose work that is. `ended` made the call that is over now. False if there was nothing to tell.
    async fn looks(&self, repo: &mut Repository, at: &Path, about: &About, ended: Option<&By>) -> Result<bool, String> {
        let Some(program) = self.of.program() else { return Ok(false) };
        let mut now = self.now(at, about).await?;
        if let About::All = about {
            // They stay as they were seen, and are told when that call ends.
            now.retain(|f, _| !repo.is_named(f));
        }
        let is_new = |(file, state): &(&PathBuf, &Option<_>)| match (repo.seen.get(*file), state) {
            (Some(before), now) => before != *now,
            // One that is not there yet, before the call that makes it.
            (None, None) => matches!(about, About::All),
            (None, Some(_)) => true,
        };
        let mut new: BTreeMap<Option<By>, Vec<String>> = BTreeMap::new();
        for (file, _) in now.iter().filter(is_new) {
            let by = match about {
                // Its own file, whatever else runs.
                About::Files(_) if ended.is_some() => ended.cloned(),
                _ => repo.author(file, ended),
            };
            new.entry(by).or_default().push(display(file));
        }
        if let About::All = about {
            let named = |f: &PathBuf| repo.open.iter().any(|o| matches!(&o.about, About::Files(all) if all.contains(f)));
            let kept: Files = repo.seen.drain().filter(|(f, _)| named(f)).collect();
            repo.seen = kept;
        }
        repo.seen.extend(now);
        if new.values().map(Vec::len).sum::<usize>() > MOST {
            return Ok(false);
        }
        let any = !new.is_empty();
        for (by, mut files) in new {
            files.sort();
            let what = match by {
                // It wants a conversation, and gets none.
                Some(by) => json!({
                    "type": "ai_agent", "repo_working_dir": display(at), "edited_filepaths": files, "transcript": {"messages": []},
                    "agent_name": AGENT, "model": by.model, "conversation_id": by.session,
                }),
                None => json!({"type": "human", "repo_working_dir": display(at), "will_edit_filepaths": files}),
            };
            let mut c = std::process::Command::new(&program);
            git::held(&mut c, at);
            // The settings of a repository can name a program that Git starts for a mere look.
            c.envs([("GIT_CONFIG_COUNT", "1"), ("GIT_CONFIG_KEY_0", "core.fsmonitor"), ("GIT_CONFIG_VALUE_0", "false")]);
            c.args(["checkpoint", "agent-v1", "--hook-input", "stdin"]);
            run(c, &what.to_string()).await?;
        }
        Ok(any)
    }

    /// The same, and a failure is told once.
    async fn tells(&self, repo: &mut Repository, at: &Path, about: &About, ended: Option<&By>) {
        if self.fails.load(Ordering::SeqCst) >= FAILS {
            return;
        }
        let done = self.looks(repo, at, about, ended).await;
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

    fn by(&self, model: Option<&Giver>) -> By {
        By { model: model.map_or(UNKNOWN, |b| &b.model).into(), session: self.session.clone() }
    }
}

impl Hooks for Tells {
    fn time_limit(&self) -> Duration {
        LIMIT
    }

    /// A turn that was stopped is over now, so nothing of it still runs. An agent in the background may, and says so when its call ends.
    fn user_message<'a>(&'a self, told: &'a Told<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async move {
            let own = of_agent(told.agent.id);
            for repo in self.of.all.lock().await.values_mut() {
                repo.open.retain(|o| !o.key.starts_with(&own));
                repo.open.iter_mut().filter(|o| o.session == self.session).for_each(|o| o.is_old = true);
            }
            Then::GoOn
        })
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
            let mut all = self.of.all.lock().await;
            let repo = all.entry(at.clone()).or_default();
            self.tells(repo, &at, &about, None).await;
            let key = key(call.agent.id, call.tool, call.input);
            repo.open.push(Open { key, session: self.session.clone(), about, by: self.by(call.by), is_old: false });
            Ok(())
        })
    }

    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async move {
            let key = key(call.agent.id, call.tool, call.input);
            let mut all = self.of.all.lock().await;
            let Some((at, repo)) = all.iter_mut().find(|(_, r)| r.open.iter().any(|o| o.key == key)) else { return Then::GoOn };
            let i = repo.open.iter().rposition(|o| o.key == key).unwrap_or_default();
            let was = repo.open.remove(i);
            // Also after an error, since a command that failed can have changed files before that.
            if call.ran {
                self.tells(repo, at, &was.about, Some(&self.by(call.by))).await;
            }
            Then::GoOn
        })
    }
}

impl Drop for Tells {
    fn drop(&mut self) {
        // Its calls are over with it. If another one looks just now, they are marked by its next look at the latest.
        let (all, session) = (self.of.all.clone(), std::mem::take(&mut self.session));
        let clear = move |all: &mut HashMap<PathBuf, Repository>| all.values_mut().for_each(|r| r.open.retain(|o| o.session != session));
        match all.clone().try_lock_owned() {
            Ok(mut all) => clear(&mut all),
            Err(_) => {
                if let Ok(here) = tokio::runtime::Handle::try_current() {
                    here.spawn(async move { clear(&mut *all.lock().await) });
                }
            }
        }
    }
}
