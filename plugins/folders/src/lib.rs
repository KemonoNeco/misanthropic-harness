//! Lets the agent ask for a folder to work in besides the project, such as Downloads. The user is asked each time, and the
//! grant ends with the session, unless the program gives the folder again. What is done there without a question is the same
//! as in the project: files are changed, while commands still ask.

use futures::future::{ready, BoxFuture};
use misan_harness::guard::Job;
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::settings::{display, Granted, Settings};
use misan_harness::tools::{args, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

const NAME: &str = "RequestFolder";

/// The plugin. The program keeps a copy to show and take back what was granted.
#[derive(Clone, Default)]
pub struct Folders {
    /// Folders that the user granted for good, through the program.
    kept: Vec<PathBuf>,
    /// The sessions that run.
    open: Arc<Mutex<Vec<(Weak<Settings>, Granted)>>>,
}

impl Folders {
    /// `kept` are folders that every session may work in, from the user's own settings.
    pub fn new(kept: Vec<PathBuf>) -> Folders {
        Folders { kept, open: Arc::default() }
    }

    /// The folders that the open sessions have now.
    pub fn all(&self) -> Vec<PathBuf> {
        let mut all: Vec<_> = self.open().iter().flat_map(Granted::all).collect();
        all.sort();
        all.dedup();
        all
    }

    /// Takes a folder back from all open sessions, also while they work. Says whether one had it. What a program that runs
    /// already does there is not stopped.
    pub fn take_back(&self, folder: &Path) -> bool {
        self.open().iter().map(|g| g.remove(folder)).fold(false, |any, one| any || one)
    }

    fn open(&self) -> Vec<Granted> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|(session, _)| session.strong_count() > 0);
        open.iter().map(|(_, g)| g.clone()).collect()
    }
}

impl Plugin for Folders {
    fn name(&self) -> &str {
        "folders"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let settings = to.settings().clone();
        for folder in &self.kept {
            // It may be gone, or on a drive that is not there today.
            match settings.may_grant(folder) {
                Ok(f) => settings.folders().add(f),
                Err(why) => to.notices().send(format!("You can't work in {} this time, though the user granted it. {why}", display(folder))),
            }
        }
        self.open.lock().unwrap_or_else(PoisonError::into_inner).push((Arc::downgrade(&settings), settings.folders().clone()));
        to.main_tool(RequestFolder { spec: spec(), settings });
        Ok(())
    }
}

struct RequestFolder {
    spec: Spec,
    settings: Arc<Settings>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    folder: String,
    #[serde(default)]
    why: String,
    #[serde(default)]
    give_back: bool,
}

fn spec() -> Spec {
    let schema = json!({
        "type": "object",
        "properties": {
            "folder": {"type": "string", "description": "Its whole path"},
            "why": {"type": "string", "description": "What you want to do there, for the user"},
            "give_back": {"type": "boolean", "description": "Give up a folder that you got before"}
        },
        "required": ["folder"],
        "additionalProperties": false
    });
    let text = "Asks the user for a folder to work in besides the project, such as their downloads. There you can then change files as in the \
        project, without a question for each. Reading works without this. Ask for the smallest folder that the task needs, before you start.";
    Spec::new(NAME, text, schema)
}

fn question(folder: &Path, why: &str) -> String {
    format!(
        "Let the agent change files in {} and all folders in it, without asking each time, until this conversation ends? It says why: {}",
        display(folder),
        why.trim()
    )
}

impl Tool for RequestFolder {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: Args = args(NAME, input)?;
        let given = Path::new(&a.folder);
        if !given.is_absolute() {
            return Err("Give the whole path of the folder.".into());
        }
        if a.give_back {
            return Ok(Access::Own.into());
        }
        if a.why.trim().is_empty() {
            return Err("Say why you need it. The user reads that.".into());
        }
        let folder = self.settings.may_grant(given)?;
        let shown = display(&folder);
        if self.settings.folders().all().contains(&folder) {
            return Err(format!("You can work in {shown} already."));
        }
        Ok(Plan { always_ask: true, says: Some(question(&folder, &a.why)), own_text: true, ..Access::Outside.into() })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let Ok(a) = args::<Args>(NAME, job.input()) else { return Box::pin(ready(Output::error("Wrong arguments."))) };
        let given = Path::new(&a.folder);
        // Again, since it may lead somewhere else by now.
        let out = match (a.give_back, self.settings.may_grant(given)) {
            (true, ref folder) if self.settings.folders().remove(folder.as_deref().unwrap_or(given)) => Output::ok("You gave it up."),
            (true, _) => Output::error("You did not have this folder."),
            (false, Ok(folder)) if job.says() == Some(&question(&folder, &a.why)) => {
                let text = format!("You can work in {} now, until this conversation ends.", display(&folder));
                self.settings.folders().add(folder);
                Output::ok(text)
            }
            (false, Ok(_)) => Output::error("The path came to lead somewhere else, so the folder was not granted."),
            (false, Err(e)) => Output::error(e),
        };
        Box::pin(ready(out))
    }
}
