//! A personal assistant: the harness with a character that grows, a memory, reviews of its conversations, and a log of how its
//! work turned out. Everything that it keeps lies in one folder, its home.
//!
//! [`Assistant`] puts the parts together. The program in `main.rs` only reads the options.

mod jobs;
pub mod trial;

use futures::future::BoxFuture;
use misan_harness::agent::Ended;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::Model;
use misan_harness::record::Recorder;
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_harness::store::Store;
use misan_plugin_growth::{Growth, Reviews};
use misan_plugin_handover::Handover;
use misan_plugin_outcomes::{Options, Outcomes};
use misan_plugin_upkeep::{LocalModel, Now, ThisComputer, Upkeep};
use misan_tui::Beside;
use serde::{Deserialize, Serialize};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

/// The agent's folder in `agents/`.
const AGENT: &str = "assistant";
const CHOICES: &str = "choices.json";

/// What the user chose with the options. The program keeps it, so that the next start needs none, nor the one that Windows
/// does. Never a key, only the name of its variable.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Choices {
    pub model: Option<String>,
    /// An OpenAI-style service, or nothing for Claude through its own API.
    pub url: Option<String>,
    pub key_env: Option<String>,
    pub window: Option<u64>,
    /// Folders whose conversations a model on another computer may go over later.
    pub cleared: Vec<PathBuf>,
    /// The model has shown that it judges well, so what it learns in a review counts at once.
    pub passed: bool,
    pub off: Vec<Part>,
    /// The installed `claude`, if the assistant may hand tasks to it when the user says so.
    pub handover: Option<PathBuf>,
}

/// What can be switched off.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    Character,
    Skills,
    Reviews,
    Outcomes,
}

impl Part {
    pub const ALL: [(&'static str, Part); 4] =
        [("character", Part::Character), ("skills", Part::Skills), ("reviews", Part::Reviews), ("outcomes", Part::Outcomes)];
}

impl Choices {
    pub fn read(home: &Path) -> io::Result<Choices> {
        match std::fs::read(home.join(CHOICES)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| io::Error::other(format!("{CHOICES} can't be read: {e}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Choices::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, home: &Path) -> io::Result<()> {
        std::fs::create_dir_all(home)?;
        std::fs::write(home.join(CHOICES), serde_json::to_string_pretty(self)?)
    }

    fn has(&self, part: Part) -> bool {
        !self.off.contains(&part)
    }

    /// Whether the model runs on this computer, so that nothing leaves it.
    pub fn is_local(&self) -> bool {
        self.url.as_deref().is_some_and(is_local)
    }

    /// The project folders that the model may see. Nothing if that is all of them.
    pub fn folders(&self) -> Option<Vec<PathBuf>> {
        (!self.is_local()).then(|| self.cleared.clone())
    }

    /// The model with this name, or the chosen one.
    pub fn model(&self, name: Option<&str>, key: Option<&str>) -> Result<Arc<dyn Model>, String> {
        let name = name.or(self.model.as_deref()).ok_or("Say with --model which model to use. The assistant remembers it.")?;
        let Some(url) = &self.url else { return claude(name, self.window) };
        let mut model = Http::new(Api::ChatCompletions, url, name);
        if let Some(key) = key {
            model = model.key(key);
        }
        if let Some(tokens) = self.window {
            model = model.window(tokens);
        }
        Ok(Arc::new(model))
    }
}

#[cfg(feature = "claude")]
fn claude(name: &str, window: Option<u64>) -> Result<Arc<dyn Model>, String> {
    let client = anthropic::Client::from_env().map_err(|e| e.to_string())?;
    let model = misan_harness::model::claude::Claude::new(client, name);
    Ok(Arc::new(match window {
        Some(tokens) => model.window(tokens),
        None => model,
    }))
}

#[cfg(not(feature = "claude"))]
fn claude(_: &str, _: Option<u64>) -> Result<Arc<dyn Model>, String> {
    Err("Say with --url where the model is. For Claude, build the program with the feature `claude`.".into())
}

/// Whether an address leads to this computer.
fn is_local(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let place = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // Before an @ stands a user name, which can look like a host.
    let place = place.rsplit('@').next().unwrap_or_default().to_lowercase();
    let host = if place.starts_with('[') { place.split(']').next().unwrap_or_default() } else { place.split(':').next().unwrap_or_default() };
    host == "localhost" || host == "[::1" || host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// Nobody can be asked. The window puts itself in the place of this.
struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}

struct Parts {
    home: PathBuf,
    choices: Choices,
    key: Option<String>,
    model: Arc<dyn Model>,
    store: Store,
    growth: Growth,
    reviews: Reviews,
}

/// Everything that belongs to one home. Copies share it.
#[derive(Clone)]
pub struct Assistant {
    parts: Arc<Parts>,
    upkeep: Option<Upkeep>,
    /// Where a new conversation starts.
    project: PathBuf,
    /// The log of the conversation that was made last.
    log: Arc<Mutex<Option<Arc<Outcomes>>>>,
}

/// What goes along with one conversation in the window: nothing starts while the user waits, and it is noted how it goes.
struct Along {
    upkeep: Option<Upkeep>,
    outcomes: Option<Arc<Outcomes>>,
}

impl Beside for Along {
    fn user(&self, user: Arc<dyn Approver>) -> Arc<dyn Approver> {
        self.outcomes.iter().fold(user, |u, o| o.waits(u))
    }
    fn model(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        let model = self.upkeep.iter().fold(model, |m, u| u.watches(m));
        self.outcomes.iter().fold(model, |m, o| o.counts(m))
    }
    fn ended(&self, how: &Ended) {
        self.outcomes.iter().for_each(|o| o.ended(how));
    }
}

/// The time here. The clock of the computer can move to another zone while the program is open.
fn now() -> Now {
    Now { at: SystemTime::now(), utc_offset: jiff::ZonedDateTime::now().offset().seconds() / 60 }
}

impl Assistant {
    /// `project` is the folder that it works in. Without one, that is a folder of its own in the home. What the user chose
    /// counts before what `reviews` says about folders and trust.
    pub fn open(
        home: &Path,
        choices: Choices,
        key: Option<String>,
        model: Arc<dyn Model>,
        project: Option<&Path>,
        reviews: Reviews,
    ) -> io::Result<Assistant> {
        for folder in ["agents", "workspace"] {
            std::fs::create_dir_all(home.join(folder))?;
        }
        std::fs::create_dir_all(home.join("agents").join(AGENT))?;
        let store = Store::open(&home.join("sessions"))?;
        let growth = Growth { character: choices.has(Part::Character), skills: choices.has(Part::Skills), folders: choices.folders(), ..Growth::default() };
        let project = project.map_or_else(|| home.join("workspace"), Path::to_path_buf);
        let with_reviews = choices.has(Part::Reviews);
        let parts = Arc::new(Parts { home: home.into(), choices, key, model, store, growth, reviews });
        let upkeep = match with_reviews {
            true => Some(Upkeep::open(&home.join("upkeep"), jobs::all(&parts), now, Arc::new(ThisComputer))?),
            false => None,
        };
        Ok(Assistant { parts, upkeep, project, log: Arc::default() })
    }

    /// Does what is due by itself. Nothing if reviews are off.
    pub fn upkeep(&self) -> Option<&Upkeep> {
        self.upkeep.as_ref()
    }

    pub fn store(&self) -> &Store {
        &self.parts.store
    }

    /// A conversation: a new one, or the saved one with this id in the folder where it was.
    pub fn conversation(&self, resume: Option<&str>) -> Result<Config, String> {
        let p = &self.parts;
        let project = match resume {
            Some(id) => p.store.get(id).map_err(|e| e.to_string())?.project.into(),
            None => self.project.clone(),
        };
        let mut c = p.config(&project)?;
        c.resume = resume.map(String::from);
        c.plugins.push(Arc::new(p.growth.clone()));
        if let Some(u) = &self.upkeep {
            c.plugins.push(Arc::new(u.clone()));
        }
        if let Some(claude) = &p.choices.handover {
            c.plugins.push(Arc::new(Handover::new(claude, p.home.join("handovers"))));
        }
        let mut log = None;
        if p.choices.has(Part::Outcomes) {
            let myself = p.home.join("agents").join(AGENT).join(misan_plugin_growth::learned::SELF);
            let options = Options::default().store(&p.store).version(move || std::fs::read(&myself).ok().map(|text| {
                let mut h = DefaultHasher::new();
                text.hash(&mut h);
                format!("{:016x}", h.finish())
            }));
            let options = match (&p.choices.key_env, &p.key) {
                (Some(name), Some(key)) => options.hide_key(name, key),
                _ => options,
            };
            let outcomes = Arc::new(Outcomes::new(&p.home.join("outcomes"), options).map_err(|e| e.to_string())?);
            c.plugins.push(outcomes.clone());
            log = Some(outcomes);
        }
        *self.log.lock().unwrap_or_else(PoisonError::into_inner) = log;
        c.model = self.beside().model(c.model);
        Ok(c)
    }

    /// What goes along with the conversation that was made last. A program that asks the user or changes the model itself puts
    /// this around both, and says when a turn is over.
    pub fn beside(&self) -> Arc<dyn Beside> {
        let outcomes = self.log.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Arc::new(Along { upkeep: self.upkeep.clone(), outcomes })
    }

    /// Whether what is said will be gone over later, in a new conversation or in the saved one with this id.
    pub fn learns(&self, resume: Option<&str>) -> bool {
        let project = match resume {
            Some(id) => self.store().get(id).map(|s| s.project).unwrap_or_default(),
            None => std::fs::canonicalize(&self.project).unwrap_or_else(|_| self.project.clone()).to_string_lossy().into_owned(),
        };
        self.upkeep.is_some() && self.parts.reviews().may_see(&project)
    }

    /// Lets work that failed too often be tried anew, such as after another model or key was chosen. Tells how much it was.
    pub fn retry(&self) -> Result<usize, String> {
        let Some(upkeep) = &self.upkeep else { return Ok(0) };
        let all = upkeep.set_aside()?;
        all.iter().try_for_each(|a| upkeep.try_again(&a.item).map(drop))?;
        Ok(all.len())
    }
}

impl Parts {
    /// What a conversation and a review of it have in common.
    fn config(&self, project: &Path) -> Result<Config, String> {
        let settings = Settings::new(project).map_err(|e| format!("{}: {e}", project.display()))?;
        if let (Some(name), Some(key)) = (&self.choices.key_env, &self.key) {
            settings.hide_key(name, key);
        }
        let mut c = Config::new(self.model.clone(), settings, Arc::new(Nobody));
        (c.agents, c.agent) = (Some(self.home.join("agents")), Some(AGENT.into()));
        (c.store, c.memory) = (Some(self.store.clone()), Some(self.home.join("memory")));
        c.shapes_self = true;
        c.utc_offset = Some(now().utc_offset);
        c.record = Recorder::to(&self.home.join("record")).map_err(|e| e.to_string())?;
        Ok(c)
    }

    fn reviews(&self) -> Reviews {
        Reviews {
            passed: self.choices.passed,
            folders: self.choices.folders(),
            record: Some(self.home.join("record")),
            used: Arc::default(),
            ..self.reviews.clone()
        }
    }

    fn local_model(&self) -> Option<LocalModel> {
        let c = &self.choices;
        c.is_local().then(|| LocalModel { address: c.url.clone().unwrap_or_default(), model: c.model.clone() })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_this_computer_is_local() {
        for url in ["http://127.0.0.1:8080/v1", "http://localhost:1234", "http://[::1]:80/v1"] {
            assert!(super::is_local(url), "{url}");
        }
        for url in ["https://api.example.com/v1", "http://localhost.evil.example/", "http://localhost@evil.example/", "http://192.168.0.2", ""] {
            assert!(!super::is_local(url), "{url}");
        }
    }
}
