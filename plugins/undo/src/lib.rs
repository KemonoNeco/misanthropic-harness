//! Keeps the state of files before an agent changes them, outside of the project and its Git. The user can have a step back,
//! which is all that was changed after one message, or by one fenced script.
//!
//! What a command does that the user allowed is not covered, since it does not say which files it changes. Neither is what lies
//! elsewhere, such as a database, or what was sent.

mod state;
mod store;

pub use store::{Back, Kept, Step, Store, Watched};

use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::plugin::{Called, Hooks, Look, Plugin, Registry, Then, Told};
use misan_harness::settings::display;
use misan_harness::tools::{args, blocking, cut, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;
use std::path::Path;

const NAME: &str = "PutBack";
/// The most steps and files that are listed.
const SHOWN: usize = 20;

/// The plugin. Copies share the store.
#[derive(Clone)]
pub struct Undo(Store);

impl Undo {
    /// `folder` should be outside all projects, and on the drive where large files are changed the most: elsewhere they have to be
    /// copied as a whole.
    pub fn new(folder: &Path) -> io::Result<Undo> {
        Store::open(folder).map(Undo)
    }

    pub fn store(&self) -> &Store {
        &self.0
    }
}

impl Plugin for Undo {
    fn name(&self) -> &str {
        "undo"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.guard(self.0.folder());
        // Kept files can hold keys, and have names that don't tell.
        let folder = display(self.0.folder()).to_lowercase();
        to.rule(move |call: &Look| {
            let inside = |text: &str| text.replace('\\', "/").to_lowercase().contains(&folder);
            let named = match call.access {
                Access::Read(p) | Access::Change(p) | Access::Within(p) => p.real().iter().any(|p| inside(&display(p))),
                Access::Shell(c) => inside(c),
                _ => false,
            };
            named.then(|| "the old states of files are for the user alone. PutBack lists them and puts them back".into())
        });
        to.hooks(Saves { store: self.0.clone(), session: to.session().into() });
        to.main_tool(PutBack { spec: spec(), store: self.0.clone() });
        Ok(())
    }
}

struct Saves {
    store: Store,
    session: String,
}

impl Hooks for Saves {
    fn user_message<'a>(&'a self, message: &'a Told<'a>) -> BoxFuture<'a, Then> {
        self.store.next(&self.session, cut(message.text.trim().lines().next().unwrap_or_default(), 80));
        Box::pin(async { Then::GoOn })
    }

    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        let Access::Change(paths) = call.access else { return Box::pin(async { Ok(()) }) };
        let (store, session, files) = (self.store.clone(), self.session.clone(), paths.real().to_vec());
        Box::pin(async move {
            let done = tokio::task::spawn_blocking(move || store.before(&session, &files)).await;
            done.map_err(io::Error::other).flatten().map_err(|e| format!("The state before this could not be kept: {e}."))
        })
    }

    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        if !call.ran {
            return Box::pin(async { Then::GoOn });
        }
        let (store, session) = (self.store.clone(), self.session.clone());
        Box::pin(async move {
            match tokio::task::spawn_blocking(move || store.after(&session)).await.map_err(io::Error::other).flatten() {
                Ok(()) => Then::GoOn,
                Err(e) => Then::Note(format!("What was changed could not be noted for an undo: {e}.")),
            }
        })
    }
}

struct PutBack {
    spec: Spec,
    store: Store,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    step: Option<u64>,
}

fn spec() -> Spec {
    let schema = json!({
        "type": "object",
        "properties": {"step": {"type": "integer", "description": "The number of the step to take back. Without it, you get the list"}},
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

impl Tool for PutBack {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let Some(id) = args::<Args>(NAME, input)?.step else { return Ok(Access::Own.into()) };
        let all = self.store.steps().map_err(|e| format!("The steps can't be read: {e}."))?;
        let step = all.iter().find(|s| s.id == id).ok_or(format!("There is no step {id}. Without a number, you get the list."))?;
        let says = format!("Put these files back as they were before \"{}\"? Those that changed since stay as they are.\n{}", step.what, list(&step.changed()));
        Ok(Plan { always_ask: true, says: Some(says), ..Access::Outside.into() })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (store, input) = (self.store.clone(), job.input().clone());
        blocking(move || {
            let step = match args::<Args>(NAME, &input) {
                Ok(a) => a.step,
                Err(e) => return Output::error(e),
            };
            let done = match step {
                None => store.steps().map(|all| {
                    let line = |s: &Step| format!("{}: {} files, after: {}", s.id, s.changed().len(), s.what);
                    let lines: Vec<_> = all.iter().take(SHOWN).map(line).collect();
                    if lines.is_empty() { "Nothing to put back.".into() } else { lines.join("\n") }
                }),
                Some(id) => store.back(id, None, false).map(|b| {
                    let done: Vec<_> = b.done.iter().map(|p| p.as_path()).collect();
                    let left: String = b.left.iter().take(SHOWN).map(|(p, why)| format!("\nNot {}: {why}", display(p))).collect();
                    format!("Put back: {} files.\n{}{left}", done.len(), list(&done))
                }),
            };
            done.map_or_else(|e| Output::error(e.to_string()), Output::ok)
        })
    }
}
