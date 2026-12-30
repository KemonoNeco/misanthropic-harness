//! Keeps the state of files before an agent changes them, outside of the project and its Git. The user can have a step back,
//! which is all that was changed after one message, or by one fenced script.
//!
//! What a command does that the user allowed is not covered, since it does not say which files it changes. Neither is what lies
//! elsewhere, such as a database, or what was sent. For folders that the agent makes itself, [`Undo::with_git`] helps with that.

mod made;
mod state;
mod store;

pub use store::{Back, Kept, Noted, Step, Store, Watched};

use futures::future::BoxFuture;
use made::Made;
use misan_harness::guard::Job;
use misan_harness::plugin::{Called, Hooks, Look, Plugin, Registry, Then, Told};
use misan_harness::settings::display;
use misan_harness::tools::{args, blocking, cut, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

const NAME: &str = "PutBack";
/// The most steps and files that are listed.
const SHOWN: usize = 20;

/// The plugin. Copies share the store.
#[derive(Clone)]
pub struct Undo {
    store: Store,
    apart: bool,
    /// The places that are the agent's own, if the folders that it makes get Git.
    git: Option<Vec<PathBuf>>,
}

impl Undo {
    /// `folder` should be outside all projects, and on the drive where large files are changed the most: elsewhere they have to be
    /// copied as a whole.
    pub fn new(folder: &Path) -> io::Result<Undo> {
        Store::open(folder).map(|store| Undo { store, apart: false, git: None })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// For a session that must not know of others: PutBack only has its own steps. Else each names what the user wrote before it.
    pub fn apart(mut self) -> Undo {
        self.apart = true;
        self
    }

    /// A folder that an agent makes, outside of any repository, gets Git with a first commit. That is so outside the project and the
    /// folders that the user granted, and in the places in `own`, where all is made by agents. Without Git on this computer, nothing
    /// happens. Default: off.
    ///
    /// Seen is a folder that a tool makes for a file, and one from a command that does nothing else. PutBack leaves the
    /// repository there.
    pub fn with_git(mut self, own: Vec<PathBuf>) -> Undo {
        self.git = Some(own);
        self
    }
}

impl Plugin for Undo {
    fn name(&self) -> &str {
        "undo"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.guard(self.store.folder());
        to.hide(self.store.folder());
        // Kept files can hold keys, and have names that don't tell.
        let folder = display(self.store.folder()).to_lowercase();
        to.rule(move |call: &Look| {
            let inside = |text: &str| text.replace('\\', "/").to_lowercase().contains(&folder);
            let named = match call.access {
                Access::Read(p) | Access::Change(p) | Access::Within(p) => p.real().iter().any(|p| inside(&display(p))),
                Access::Shell(c) => inside(c),
                _ => false,
            };
            named.then(|| "the old states of files are for the user alone. PutBack lists them and puts them back".into())
        });
        let made = self.git.clone().map(|own| Made { own, settings: to.settings().clone(), busy: Arc::default() });
        to.hooks(Saves { store: self.store.clone(), session: to.session().into(), open: Mutex::default(), made, making: Mutex::default() });
        let store = self.store.of(to.session());
        to.main_tool(PutBack { spec: spec(), store, only: self.apart.then(|| to.session().into()) });
        Ok(())
    }
}

struct Saves {
    store: Store,
    session: String,
    /// The calls that run, and what was noted before each.
    open: Mutex<Vec<(String, Noted)>>,
    made: Option<Made>,
    /// The calls that run, and the folder that each would make.
    making: Mutex<Vec<(String, PathBuf)>>,
}

/// Takes out what was noted for a call.
fn noted_for<T>(open: &Mutex<Vec<(String, T)>>, key: &str) -> Option<T> {
    let mut open = open.lock().unwrap_or_else(PoisonError::into_inner);
    // The newest. One before it belongs to a call that was dropped, and will never end.
    let noted = open.iter().rposition(|(k, _)| k == key).map(|i| open.remove(i).1);
    open.retain(|(k, _)| k != key);
    noted
}

fn key(agent: &Option<std::sync::Arc<str>>, tool: &str, input: &Value) -> String {
    format!("{agent:?} {tool} {input}")
}

impl Hooks for Saves {
    fn user_message<'a>(&'a self, message: &'a Told<'a>) -> BoxFuture<'a, Then> {
        self.store.next(&self.session, cut(message.text.trim().lines().next().unwrap_or_default(), 80));
        Box::pin(async { Then::GoOn })
    }

    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        let making = self.made.as_ref().and_then(|m| m.would_make(call.access, call.input, call.project));
        if let Some(folder) = making {
            self.making.lock().unwrap_or_else(PoisonError::into_inner).push((key(&call.agent.name, call.tool, call.input), folder));
        }
        let Access::Change(paths) = call.access else { return Box::pin(async { Ok(()) }) };
        let (store, session, files) = (self.store.clone(), self.session.clone(), paths.real().to_vec());
        Box::pin(async move {
            let done = tokio::task::spawn_blocking(move || store.before(&session, &files)).await;
            let noted = done.map_err(io::Error::other).flatten().map_err(|e| format!("The state before this could not be kept: {e}."))?;
            self.open.lock().unwrap_or_else(PoisonError::into_inner).push((key(&call.agent.name, call.tool, call.input), noted));
            Ok(())
        })
    }

    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        // Also if it was refused after that.
        let key = key(&call.agent.name, call.tool, call.input);
        let noted = noted_for(&self.open, &key);
        let making = noted_for(&self.making, &key).filter(|_| call.ran && !call.error).zip(self.made.clone());
        if noted.is_none() && making.is_none() {
            return Box::pin(async { Then::GoOn });
        }
        let (store, session) = (self.store.clone(), self.session.clone());
        let done = tokio::task::spawn_blocking(move || {
            let by_command = noted.is_none();
            noted.map_or(Ok(()), |n| store.after(&session, &n))?;
            Ok(making.filter(|(folder, made)| made.begin(folder, by_command)).map(|(folder, _)| folder))
        });
        Box::pin(async move {
            match done.await.map_err(io::Error::other).flatten() {
                Ok(None) => Then::GoOn,
                Ok(Some(folder)) => Then::Note(format!("{} is new, so it got Git with a first commit. What changes there from now on can be undone.", display(&folder))),
                Err(e) => Then::Note(format!("What was changed could not be noted for an undo: {e}.")),
            }
        })
    }
}

struct PutBack {
    spec: Spec,
    store: Store,
    /// Only the steps of this session.
    only: Option<String>,
}

fn steps(store: &Store, only: &Option<String>) -> io::Result<Vec<Step>> {
    let mut all = store.steps()?;
    all.retain(|s| only.is_none() || s.session == *only);
    Ok(all)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    step: Option<u64>,
    file: Option<String>,
    #[serde(default)]
    also_changed: bool,
}

/// The one file of a step that the user means, by the end of its path.
fn one(step: &Step, file: &str) -> Result<PathBuf, String> {
    let plain = |t: &str| t.replace('\\', "/").to_lowercase();
    let end = plain(file);
    let is = |p: &&Path| {
        let p = plain(&display(p));
        p == end || p.ends_with(&format!("/{}", end.trim_start_matches("./")))
    };
    match step.changed().into_iter().filter(is).collect::<Vec<_>>()[..] {
        [one] => Ok(one.into()),
        [] => Err(format!("Step {} changed no file {file}.", step.id)),
        _ => Err(format!("Step {} changed several files {file}. Give the whole path.", step.id)),
    }
}

fn spec() -> Spec {
    let schema = json!({
        "type": "object",
        "properties": {"step": {"type": "integer", "description": "The number of the step to take back. Without it, you get the list"},
            "file": {"type": "string", "description": "Only this file of the step. Without it, all of them"},
            "also_changed": {"type": "boolean", "description": "Also files that were changed since, which lose that change. Only if the user wants it"}
        },
        "additionalProperties": false
    });
    let text = "Puts files back as they were before you changed them, one step at a time, when the user wants that. A step is all that you \
        changed after one message, or in one script. The user is asked. Not covered: what a command did.";
    Spec::new(NAME, text, schema)
}

fn list(files: &[&Path]) -> String {
    let mut lines: Vec<_> = files.iter().take(SHOWN).map(|p| display(p)).collect();
    if files.len() > SHOWN {
        lines.push(format!("and {} more", files.len() - SHOWN));
    }
    lines.join("\n")
}

fn counted(files: usize) -> String {
    if files == 1 { "1 file".into() } else { format!("{files} files") }
}

impl Tool for PutBack {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a = args::<Args>(NAME, input)?;
        let Some(id) = a.step else { return Ok(Access::Own.into()) };
        let all = steps(&self.store, &self.only).map_err(|e| format!("The steps can't be read: {e}."))?;
        let step = all.iter().find(|s| s.id == id).ok_or(format!("There is no step {id}. Without a number, you get the list."))?;
        let only = a.file.map(|f| one(step, &f)).transpose()?;
        let files = only.as_ref().map_or_else(|| step.changed(), |p| vec![p.as_path()]);
        let since = if a.also_changed { "What was changed in them since is taken away, too." } else { "Those that changed since stay as they are." };
        let says = format!("Put these files back as they were before \"{}\"? {since}\n{}", step.what, list(&files));
        Ok(Plan { always_ask: true, says: Some(says), own_text: true, ..Access::Outside.into() })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (store, only_of, input) = (self.store.clone(), self.only.clone(), job.input().clone());
        blocking(move || {
            let a = match args::<Args>(NAME, &input) {
                Ok(a) => a,
                Err(e) => return Output::error(e),
            };
            let find = |id, file: &str| {
                let all = steps(&store, &only_of)?;
                let step = all.iter().find(|s| s.id == id).ok_or_else(|| io::Error::other("the step is gone"))?;
                one(step, file).map_err(io::Error::other)
            };
            let done = match a.step {
                None => steps(&store, &only_of).map(|all| {
                    let line = |s: &Step| format!("{}: {}, after: {}", s.id, counted(s.changed().len()), s.what);
                    let lines: Vec<_> = all.iter().take(SHOWN).map(line).collect();
                    if lines.is_empty() { "Nothing to put back.".into() } else { lines.join("\n") }
                }),
                Some(id) => a.file.map(|f| find(id, &f)).transpose().and_then(|only| store.back(id, only.as_deref(), a.also_changed)).map(|b| {
                    let done: Vec<_> = b.done.iter().map(|p| p.as_path()).collect();
                    let left: String = b.left.iter().take(SHOWN).map(|(p, why)| format!("\nNot {}: {why}", display(p))).collect();
                    format!("Put back: {}.\n{}{left}", counted(done.len()), list(&done))
                }),
            };
            done.map_or_else(|e| Output::error(e.to_string()), Output::ok)
        })
    }
}
