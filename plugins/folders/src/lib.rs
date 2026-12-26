//! Lets the agent ask for a folder to work in besides the project, such as Downloads. The user is asked each time, and the
//! grant ends with the session, unless the program gives the folder again. What is done there without a question is the same
//! as in the project: files are changed, while commands still ask.

use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::settings::{display, Below, Granted, Settings};
use misan_harness::tools::{args, blocking, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

const NAME: &str = "RequestFolder";
/// The most files and folders that are looked through for keys before the user is asked.
const LOOKS_AT: usize = 20_000;

/// The plugin. The program keeps a copy to show and take back what was granted.
#[derive(Clone)]
pub struct Folders {
    /// Folders that the user granted for good, through the program.
    kept: Arc<Mutex<Vec<PathBuf>>>,
    looks_at: usize,
    /// The sessions that run.
    open: Arc<Mutex<Vec<(Weak<Settings>, Granted)>>>,
}

impl Default for Folders {
    fn default() -> Folders {
        Folders::new(vec![])
    }
}

impl Folders {
    /// `kept` are folders that every session may work in, from the user's own settings.
    pub fn new(kept: Vec<PathBuf>) -> Folders {
        Folders { kept: Arc::new(Mutex::new(kept)), looks_at: LOOKS_AT, open: Arc::default() }
    }

    /// How many files and folders in a folder are looked at for keys before the user is asked. If there are more, the question
    /// says so. Default: 20,000.
    pub fn looks_at(mut self, most: usize) -> Folders {
        self.looks_at = most;
        self
    }

    /// The folders that the open sessions have now.
    pub fn all(&self) -> Vec<PathBuf> {
        let mut all: Vec<_> = self.open().iter().flat_map(Granted::all).collect();
        all.sort();
        all.dedup();
        all
    }

    /// Takes a folder back from all open sessions, also while they work, and from those after them. Says whether an open one had
    /// it. What a program that runs already does there is not stopped.
    pub fn take_back(&self, folder: &Path) -> bool {
        let plain = |p: &Path| display(&p.canonicalize().unwrap_or_else(|_| p.into()));
        self.kept.lock().unwrap_or_else(PoisonError::into_inner).retain(|k| plain(k) != plain(folder));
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
        for folder in self.kept.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            // It may be gone, or on a drive that is not there today.
            let looked = settings.may_grant(folder).and_then(|f| Ok((no_keys(&settings, &f, self.looks_at)?, f)));
            match looked {
                Ok((all, f)) => {
                    if !all {
                        to.events().tell(&format!("In {}, {NOT_ALL}.", display(&f)), json!({}));
                    }
                    settings.folders().add(f)
                }
                Err(why) => to.notices().send(format!("You can't work in {} this time, though the user granted it. {why}", display(folder))),
            }
        }
        self.open.lock().unwrap_or_else(PoisonError::into_inner).push((Arc::downgrade(&settings), settings.folders().clone()));
        to.main_tool(RequestFolder { spec: spec(), settings, looks_at: self.looks_at });
        Ok(())
    }
}

struct RequestFolder {
    spec: Spec,
    settings: Arc<Settings>,
    looks_at: usize,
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

const NOT_ALL: &str = "not all could be looked at, since there is too much or some of it can't be read, so there may be files with keys or passwords in it";

/// Whether all of a folder was looked at. An error if it holds files with keys.
fn no_keys(settings: &Settings, folder: &Path, looks_at: usize) -> Result<bool, String> {
    match settings.keys_below(folder, looks_at) {
        Below::Nothing => Ok(true),
        Below::NotAll => Ok(false),
        Below::Keys(file) => Err(format!("{} holds keys or passwords, in {}. Ask for the folder in it that you need.", display(folder), display(&file))),
    }
}

/// The folder that a request is about, and what the user is asked.
fn question(settings: &Settings, looks_at: usize, a: &Args) -> Result<(PathBuf, String), String> {
    let folder = settings.may_grant(Path::new(&a.folder))?;
    let shown = display(&folder);
    let left = if no_keys(settings, &folder, looks_at)? { String::new() } else { format!(" In it, {NOT_ALL}.") };
    let text = format!(
        "Let the agent change files in {shown} and all folders in it, without asking each time, until this conversation ends?{left} It says why: {}",
        a.why.trim()
    );
    Ok((folder, text))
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
        if self.settings.folders().all().contains(&folder) {
            return Err(format!("You can work in {} already.", display(&folder)));
        }
        let (_, says) = question(&self.settings, self.looks_at, &a)?;
        Ok(Plan { always_ask: true, says: Some(says), own_text: true, ..Access::Outside.into() })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (settings, looks_at) = (self.settings.clone(), self.looks_at);
        blocking(move || {
            let Ok(a) = args::<Args>(NAME, job.input()) else { return Output::error("Wrong arguments.") };
            let given = Path::new(&a.folder);
            if a.give_back {
                let real = settings.may_grant(given);
                let had = settings.folders().remove(real.as_deref().unwrap_or(given));
                return if had { Output::ok("You gave it up.") } else { Output::error("You did not have this folder.") };
            }
            // Again, since it may lead somewhere else by now, or hold something else.
            match question(&settings, looks_at, &a) {
                Ok((folder, says)) if job.says() == Some(&says) => {
                    let text = format!("You can work in {} now, until this conversation ends.", display(&folder));
                    settings.folders().add(folder);
                    Output::ok(text)
                }
                Ok(_) => Output::error("The path came to lead somewhere else, or what is in it changed, so the folder was not granted."),
                Err(e) => Output::error(e),
            }
        })
    }
}
