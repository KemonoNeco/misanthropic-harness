//! Which service may see what is in which folder. At first, none may see any. A model on this computer reads whatever it is allowed to.
//!
//! [`Session::model`] goes around every model of a session. It is the one way out to a service, whatever the request is for: the talk
//! itself, a summary, a web page, the reviewer, a judge or another agent. A request does not go out if the session had to do with a folder
//! that is not cleared for that service.
//!
//! What is learned in one conversation reaches others, through memories, notes, skills and the history. So it is also noted from which
//! folders all of them read, and a session that gets what was learned needs all of these cleared.
//!
//! A command does not say what it reads. The folders that stand in it count, and the one that it runs in.

mod book;

pub use book::Clearance;

use futures::future::BoxFuture;
use misan_harness::agent::Summaries;
use misan_harness::model::{ErrorKind, Heard, Model, ModelError, Reply, Request};
use misan_harness::plugin::{Hooks, Look, Plugin, Registry, State};
use misan_harness::review::Review;
use misan_harness::session::Config;
use misan_harness::settings::{display, Settings};
use misan_harness::tools::Access;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// One session: the plugin for it, and what goes around its models. Copies share what it read.
#[derive(Clone)]
pub struct Session {
    clearance: Clearance,
    learned: bool,
    now: Arc<Mutex<Now>>,
}

#[derive(Default)]
struct Now {
    /// The folders that it had to do with.
    read: BTreeSet<PathBuf>,
    /// The service of the model that talks to the user. None on this computer.
    service: Option<String>,
    /// Questions that were put to the user, each with the folders that it names.
    asked: Vec<(String, Vec<PathBuf>)>,
    state: Option<State>,
}

impl Clearance {
    /// For one session. `learned` says whether it gets what was learned in others, or a tool to look into those.
    pub fn session(&self, learned: bool) -> Session {
        Session { clearance: self.clone(), learned, now: Arc::default() }
    }

    /// The folders that have to be cleared before a session in this project can use the service.
    pub fn missing(&self, service: &str, project: &Path, learned: bool) -> io::Result<Vec<PathBuf>> {
        let mut all = if learned { self.read()? } else { BTreeSet::new() };
        all.insert(project.canonicalize()?);
        self.not_cleared(service, &all)
    }
}

impl Session {
    /// Puts this around all models of a session, and adds the plugin. `service` names the service of a model, or nothing if it runs on
    /// this computer. Do this last. A reviewer in [`Config::reviewer`] can't be reached from here: give it a model that went through
    /// [`Session::model`].
    pub fn guards(&self, mut c: Config, service: impl Fn(&dyn Model) -> Option<String>) -> Config {
        let around = |m: Arc<dyn Model>| {
            let service = service(m.as_ref());
            self.model(m, service.as_deref())
        };
        let main = service(c.model.as_ref());
        c.model = self.main_model(c.model, main.as_deref());
        c.page_reader = c.page_reader.map(around);
        c.judge = c.judge.map(around);
        c.summaries = c.summaries.map(|s| Summaries { model: around(s.model), ..s });
        c.review = c.review.map(|r| if let Review::By(m) = r { Review::By(around(m)) } else { r });
        c.models = c.models.into_iter().map(|(name, m)| (name, around(m))).collect();
        c.plugins.push(Arc::new(self.clone()));
        c
    }

    /// The model that talks to the user, with its service, or without one if it runs on this computer.
    pub fn main_model(&self, model: Arc<dyn Model>, service: Option<&str>) -> Arc<dyn Model> {
        Arc::new(Through { model, service: service.map(String::from), is_main: true, session: self.clone() })
    }

    /// Any other model of the session.
    pub fn model(&self, model: Arc<dyn Model>, service: Option<&str>) -> Arc<dyn Model> {
        Arc::new(Through { model, service: service.map(String::from), is_main: false, session: self.clone() })
    }

    /// Whether a request could go to this service now. For what chooses between models.
    pub fn may_see(&self, service: &str) -> bool {
        self.against(service).is_ok_and(|all| all.is_empty())
    }

    fn now(&self) -> std::sync::MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What keeps a request from going to this service.
    fn against(&self, service: &str) -> io::Result<Vec<PathBuf>> {
        let mut all = self.now().read.clone();
        if self.learned {
            all.extend(self.clearance.read()?);
        }
        self.clearance.not_cleared(service, &all)
    }

    /// Notes that the session had to do with these folders. Saved first, so that no cut can lose it.
    fn note(&self, folders: &[PathBuf]) -> io::Result<()> {
        self.clearance.note(folders)?;
        let mut now = self.now();
        now.read.extend(folders.iter().cloned());
        if let Some(state) = &now.state {
            state.set(json!(now.read));
        }
        Ok(())
    }

    /// The folders that this call has to do with, apart from those that the session already had.
    fn folders(&self, look: &Look, settings: &Settings) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = match look.access {
            Access::Read(p) | Access::Change(p) | Access::Within(p) => p.real().iter().map(|p| folder_of(p)).collect(),
            Access::Shell(c) => named(c, look.project),
            _ => vec![],
        };
        let known = self.now().read.clone();
        // A worktree holds what the project holds.
        found.retain(|f| {
            !f.starts_with(look.project) && !settings.in_project(f) && !known.iter().any(|k| f.starts_with(k)) && !self.clearance.is_own(f)
        });
        found.sort();
        found.dedup();
        found
    }

    /// Why the user has to be asked about this call.
    fn asks(&self, look: &Look, settings: &Settings) -> Option<String> {
        let folders = self.folders(look, settings);
        let service = self.now().service.clone();
        let mut why = vec![];
        let list = |all: &[PathBuf]| all.iter().map(|p| display(p)).collect::<Vec<_>>().join("\n");
        if let Some(service) = service {
            // Without the list, nothing is cleared.
            let new = self.clearance.not_cleared(&service, &folders.iter().cloned().collect()).unwrap_or(folders.clone());
            if !new.is_empty() {
                why.push(format!("May {service} see what is in here, now and later?\n{}", list(&new)));
                let mut now = self.now();
                let call = call_text(look);
                now.asked.retain(|(c, _)| *c != call);
                now.asked.push((call, new));
            }
        }
        if look.leaves {
            let mut all = self.now().read.clone();
            all.extend(folders);
            let private = self.clearance.private(&all).unwrap_or(all.into_iter().collect());
            if !private.is_empty() {
                why.push(format!("This can send something to another computer, and the conversation knows what is in:\n{}", list(&private)));
            }
        }
        (!why.is_empty()).then(|| why.join("\n\n"))
    }
}

fn call_text(look: &Look) -> String {
    format!("{:?} {} {}", look.agent.name, look.tool, look.input)
}

fn folder_of(path: &Path) -> PathBuf {
    if path.is_dir() { path.into() } else { path.parent().unwrap_or(path).into() }
}

/// The folders that a command names. Only a guess, since a program can read what does not stand there.
fn named(command: &str, project: &Path) -> Vec<PathBuf> {
    let home = std::env::home_dir().unwrap_or_default();
    let mut found = vec![];
    for word in command.split(|c: char| c.is_whitespace() || "\"'`;|&<>(){},=".contains(c)).filter(|w| !w.is_empty()) {
        let plain = word.replace('\\', "/");
        let b = plain.as_bytes();
        // Git Bash writes a drive as /c/.
        let drive = b.len() > 1 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/');
        let path = if cfg!(windows) && drive {
            PathBuf::from(format!("{}:/{}", b[1] as char, plain.get(3..).unwrap_or("")))
        } else if let Some(rest) = plain.strip_prefix('~') {
            home.join(rest.trim_start_matches('/'))
        } else if plain.contains('/') && (plain.starts_with('$') || plain.starts_with('%')) {
            // Most variables with paths lead there.
            home.clone()
        } else if plain.contains("..") || Path::new(&plain).is_absolute() || plain.starts_with("//") {
            project.join(&plain)
        } else {
            continue;
        };
        // What is not there yet can't be read, but the folder that it will be in can.
        let there = path.ancestors().find_map(|p| p.canonicalize().ok());
        // Such as an option that looks like a path. The root of a drive says nothing.
        found.extend(there.map(|p| folder_of(&p)).filter(|p| p.parent().is_some()));
    }
    found
}

impl Plugin for Session {
    fn name(&self) -> &str {
        "clearance"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.guard(self.clearance.folder());
        let state = to.state();
        let mut before: Vec<PathBuf> = state.get().and_then(|v: Value| serde_json::from_value(v).ok()).unwrap_or_default();
        before.push(to.settings().project().canonicalize()?);
        self.now().state = Some(state);
        self.note(&before)?;
        let (session, settings) = (self.clone(), to.settings().clone());
        to.asks(move |look| session.asks(look, &settings));
        to.hooks(Notes { session: self.clone(), settings: to.settings().clone() });
        Ok(())
    }
}

struct Notes {
    session: Session,
    settings: Arc<Settings>,
}

impl Hooks for Notes {
    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        let done = || -> io::Result<()> {
            let folders = self.session.folders(call, &self.settings);
            let (service, asked) = {
                let mut now = self.session.now();
                let text = call_text(call);
                let at = now.asked.iter().position(|(c, _)| *c == text);
                (now.service.clone(), at.map(|i| now.asked.remove(i).1).unwrap_or_default())
            };
            if let Some(service) = service {
                // The call runs, so the user said yes to these.
                asked.iter().try_for_each(|f| self.session.clearance.allow(&service, f))?;
                let new = self.session.clearance.not_cleared(&service, &folders.iter().cloned().collect())?;
                if let Some(f) = new.first() {
                    return Err(io::Error::other(format!("{service} may not see what is in {}", display(f))));
                }
            }
            if folders.is_empty() { Ok(()) } else { self.session.note(&folders) }
        };
        let done = done().map_err(|e| format!("{e}."));
        Box::pin(async { done })
    }

    /// Else something would be read that nobody noted.
    fn required(&self) -> bool {
        true
    }
}

struct Through {
    model: Arc<dyn Model>,
    service: Option<String>,
    is_main: bool,
    session: Session,
}

impl Model for Through {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn behind(&self) -> String {
        self.model.behind()
    }

    fn window(&self) -> Option<u64> {
        self.model.window()
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        if self.is_main {
            self.session.now().service = self.service.clone();
        }
        let Some(service) = &self.service else { return self.model.reply(r, heard) };
        let why = match self.session.against(service) {
            Ok(all) if all.is_empty() => return self.model.reply(r, heard),
            Ok(all) => {
                let all: Vec<_> = all.iter().map(|p| display(p)).collect();
                format!("this conversation knows what is in {}, and you have not cleared that for {service}", all.join(" and "))
            }
            Err(e) => format!("the list of cleared folders can't be read: {e}"),
        };
        Box::pin(async move { Err(ModelError::new(ErrorKind::Rejected, format!("Nothing was sent, since {why}."))) })
    }
}
