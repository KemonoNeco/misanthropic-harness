//! A personal assistant: the harness with a character that grows, a memory, reviews of its conversations, and a log of how its
//! work turned out. Everything that it keeps lies in one folder, its home.
//!
//! [`Assistant`] puts the parts together. The program in `main.rs` only reads the options, and shows it in a window. For people who talk with
//! it from elsewhere, such as in Discord, [`host::Host`] runs it.

mod base;
pub mod bounds;
pub mod bring;
pub mod cloud;
pub mod connect;
mod goals;
pub mod host;
mod jobs;
pub mod places;
pub mod requests;
pub mod search;
pub mod services;
pub mod trial;

pub use base::Base;
use connect::{Connection, Kind};
#[doc(hidden)]
pub use misan_tui::told_to_end;
use futures::future::BoxFuture;
use misan_database::Database;
use misan_harness::agent::Ended;
use misan_harness::features::Feature;
use misan_harness::decisions::To;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::local::{is_cloud_name, on_this_computer as is_local, LocalOnly, Reach};
use misan_harness::model::http::Sizes;
use misan_harness::model::Model;
use misan_harness::place::Place;
use misan_harness::record::Recorder;
use misan_harness::requests::Requests;
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_harness::store::Store;
use misan_harness::tools::browser;
use misan_plugin_clearance::{Clearance, Session};
use misan_plugin_crew::Setup;
use misan_plugin_fence::Fence;
use misan_plugin_folders::Folders;
use misan_plugin_growth::learned::Learned;
use misan_plugin_growth::{Growth, Reviews};
use misan_plugin_habits::Habits;
use misan_plugin_handover::Handover;
use misan_plugin_heartbeat::{Heartbeat, Rhythm};
pub use misan_plugin_keep::Keep;
use misan_plugin_outcomes::{Options, Outcomes};
use misan_plugin_scripts::Scripts;
use misan_plugin_terminal::Terminals;
use misan_plugin_git_ai::GitAi;
use misan_plugin_traffic::Recording;
use misan_plugin_undo::Undo;
use misan_plugin_upkeep::hourly::Hourly;
use misan_plugin_upkeep::{Limits, LocalModel, Now, ThisComputer, Upkeep};
pub use misan_tui::browser as wants_browser;
use misan_tui::Beside;
use serde::{Deserialize, Serialize};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::fs::File;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

/// The folder in the home with the setting for web requests and with what is long of them.
pub const TRAFFIC: &str = "traffic";
/// The agent's folder in `agents/`.
pub const AGENT: &str = "assistant";
const CHOICES: &str = "choices.json";
/// How long the end of a program waits for whoever still uses the database.
const LETS_GO: Duration = Duration::from_secs(5);
/// The folder of the browser, with its profile.
const BROWSER: &str = "browser";
/// The home in the user's own folder, if they name no other.
pub const USUAL: &str = ".misan-assistant";

/// What the user chose with the options. The program keeps it, so that the next start needs none, nor the one that Windows
/// does. Never a key, only the name of its variable.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Choices {
    pub model: Option<String>,
    /// An OpenAI-style service, or nothing for Claude through its own API.
    pub url: Option<String>,
    /// Which interface of that service is used. Without it, `chat`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api: Option<Kind>,
    pub key_env: Option<String>,
    pub window: Option<u64>,
    /// What the model costs, which goals need if it is one that costs money.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<misan_plugin_budget::Price>,
    /// The most in dollars that all goals and the model in `cloud.json` can cost together in a month. It holds for whatever model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dollars_a_month: Option<u64>,
    /// Folders that a model on another computer may see, with the conversations in them. The user can clear more for its service in a
    /// conversation, which are in the database: see [`Choices::share`].
    pub cleared: Vec<PathBuf>,
    /// Folders that it may always work in, besides the project.
    pub working: Vec<PathBuf>,
    /// Files with keys that it may ask to open. All others are refused.
    pub key_files: Vec<PathBuf>,
    /// The model has shown that it judges well, so what it learns in a review counts at once.
    pub passed: bool,
    pub off: Vec<Part>,
    /// The installed `claude`, if the assistant may hand tasks to it. The user is asked each time.
    pub handover: Option<PathBuf>,
    /// Whether it has a browser in conversations, with a profile of its own. Work in the background has none, since nobody could be
    /// asked.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub browser: bool,
    /// The hours on the user's clock in which it does not work on long tasks, from the first to before the second. Default: 23 to 8.
    pub quiet: Option<(u8, u8)>,
    /// Whether only models, search services and MCP servers on this computer may be used, or on the list in it. Until the user says
    /// something, each conversation goes on as it was saved.
    pub reach: Option<Reach>,
    /// What the service says that its models can hold. It is asked again at each start.
    #[serde(skip)]
    pub sizes: Sizes,
    /// `cleared` is what the lists in the database had, so nothing of it has to be cleared there. Not in the file: an earlier version
    /// writes that anew, and the database itself knows whether it took over the list there.
    #[serde(skip)]
    pub shared: bool,
}

/// What can be switched off.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    Character,
    Skills,
    /// Memory of its own kinds about people, projects and tasks, and questions about tasks that are past their day. Without it, all
    /// memories are plain ones.
    Kinds,
    Reviews,
    Outcomes,
    /// Asking for more folders to work in.
    Folders,
    /// Keeping files as they were. Fenced scripts need it.
    Undo,
    Scripts,
    /// Keeping folders from services that they are not cleared for.
    Clearance,
    /// Offering a rule for what the user allowed several times.
    Rules,
    /// Git for folders that the agent makes itself.
    Git,
    /// Long tasks that it works on by itself, once an hour.
    Tasks,
    /// Looking for something useful to do when no long task is due. Only with a model on this computer, since that costs nothing.
    Initiative,
    /// Writing tools for itself, and proposing MCP servers.
    Tools,
    /// Terminals that stay open, for programs that ask questions.
    Terminal,
}

impl Part {
    pub const ALL: [(&'static str, Part); 15] = [
        ("character", Part::Character),
        ("skills", Part::Skills),
        ("kinds", Part::Kinds),
        ("reviews", Part::Reviews),
        ("outcomes", Part::Outcomes),
        ("folders", Part::Folders),
        ("undo", Part::Undo),
        ("scripts", Part::Scripts),
        ("clearance", Part::Clearance),
        ("rules", Part::Rules),
        ("git", Part::Git),
        ("tasks", Part::Tasks),
        ("initiative", Part::Initiative),
        ("tools", Part::Tools),
        ("terminal", Part::Terminal),
    ];
}

impl Choices {
    /// The same with what a million tokens of the model cost in dollars, such as `0.28,0.03,0.42`: new ones, those from its cache, and what it writes.
    pub fn priced(self, dollars: Option<&str>) -> Result<Choices, String> {
        Ok(Choices { price: dollars.map(misan_plugin_budget::Price::dollars).transpose()?.or(self.price), ..self })
    }

    /// What the file says. That needs no database.
    pub fn read(home: &Path) -> io::Result<Choices> {
        Ok(match std::fs::read(home.join(CHOICES)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| io::Error::other(format!("{CHOICES} can't be read: {e}")))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Choices::default(),
            Err(e) => return Err(e),
        })
    }

    /// Keeps other programs from changing the file until the result goes. Whoever reads it to save it again needs this, so that no
    /// change of theirs is lost.
    pub fn alone(home: &Path) -> io::Result<File> {
        std::fs::create_dir_all(home)?;
        let file = File::options().create(true).truncate(false).write(true).open(home.join("choices.lock"))?;
        file.lock()?;
        Ok(file)
    }

    /// Puts in the folders that are cleared for its service in the database. The first time, those of the file go there. After that, the
    /// file only has a copy, so a folder that was taken back is not cleared again by it.
    pub fn share(&mut self, base: &Base) -> io::Result<()> {
        Choices::lists(base)?.begin(self.service().as_deref(), &self.cleared)?;
        (self.cleared, self.shared) = (self.cleared_before(base)?, true);
        Ok(())
    }

    /// Clears for the service of the model what was put in since it had these folders, and takes back what was taken out. What other
    /// programs change at the same time stays.
    pub fn change(&self, base: &Base, had: &[PathBuf]) -> io::Result<()> {
        let Some(service) = self.service() else { return Ok(()) };
        let all = Choices::lists(base)?;
        for f in had.iter().filter(|f| !self.cleared.contains(f)) {
            all.take_back(&service, f)?;
        }
        self.cleared.iter().filter(|f| !had.contains(f)).try_for_each(|f| allow(&all, &service, f))
    }

    /// Which service may see which folder.
    pub fn lists(base: &Base) -> io::Result<Clearance> {
        Choices::lists_in(&base.home, &base.shared)
    }

    pub(crate) fn lists_in(home: &Path, db: &Database) -> io::Result<Clearance> {
        Clearance::open(db, "clearance", Some(&home.join("clearance")), &[home.into()])
    }

    /// The service that the model belongs to, or nothing for one on this computer.
    pub fn service(&self) -> Option<String> {
        if self.is_local() {
            return None;
        }
        let Some(url) = &self.url else { return Some("Anthropic".into()) };
        if is_local(url) {
            // Ollama here passes the model on to there.
            return Some("ollama.com".into());
        }
        let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
        Some(rest.split(['/', '?', '#']).next().unwrap_or_default().rsplit('@').next().unwrap_or_default().to_lowercase())
    }

    /// Which service may see which folder, with those that the user chose. Nothing if that is switched off.
    pub fn clearance(&self, base: &Base) -> io::Result<Option<Clearance>> {
        if !self.has(Part::Clearance) {
            return Ok(None);
        }
        let all = Choices::lists(base)?;
        if let Some(service) = self.service().filter(|_| !self.shared) {
            self.cleared.iter().try_for_each(|f| allow(&all, &service, f))?;
        }
        Ok(Some(all))
    }

    /// The folders that were cleared for this service up to now, by whatever way.
    pub fn cleared_before(&self, base: &Base) -> io::Result<Vec<PathBuf>> {
        let Some(service) = self.service() else { return Ok(vec![]) };
        Ok(Choices::lists(base)?.cleared()?.remove(&service).into_iter().flatten().collect())
    }

    /// Writes the file. What is cleared counts for all programs only after [`Choices::change`].
    pub fn save(&self, home: &Path) -> io::Result<()> {
        std::fs::create_dir_all(home)?;
        cloud::write(&home.join(CHOICES), &serde_json::to_string_pretty(self)?)
    }

    fn has(&self, part: Part) -> bool {
        !self.off.contains(&part)
    }

    /// The switch for local models only, if the user turned it on.
    pub fn local_only(&self) -> Option<&LocalOnly> {
        match &self.reach {
            Some(Reach::LocalOnly(l)) => Some(l),
            _ => None,
        }
    }

    /// The model as it is asked under that switch, also where no session holds it, such as in a proof. One that counts as being on this
    /// computer is always held to that: Ollama can pass on one whose name doesn't say so, and nobody was asked about its service.
    pub fn held(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        match self.local_only() {
            Some(l) => l.model(model),
            None if self.is_local() => LocalOnly::default().model(model),
            None => model,
        }
    }

    /// Whether the model runs on this computer, so that nothing leaves it.
    pub fn is_local(&self) -> bool {
        self.url.as_deref().is_some_and(is_local) && !self.model.as_deref().is_some_and(is_cloud_name)
    }

    /// The project folders that the model may see. Nothing if that is all of them.
    pub fn folders(&self) -> Option<Vec<PathBuf>> {
        (!self.is_local()).then(|| self.cleared.clone())
    }

    /// The model with this name, or the chosen one.
    pub fn model(&self, name: Option<&str>, key: Option<&str>) -> Result<Arc<dyn Model>, String> {
        let name = name.or(self.model.as_deref()).ok_or("Say with --model which model to use. The assistant remembers it.")?;
        if self.is_local() && is_cloud_name(name) {
            return Err(format!("{name} does not run on this computer, so its service has to be cleared first. Start with --model {name} for that."));
        }
        let Some(service) = self.connection(name, key) else { return claude(name, self.window, key).map(|m| self.held(m)) };
        Ok(self.held(service.model()))
    }

    /// The connection to the service for this model. Nothing for Claude through its own API.
    pub fn connection<'a>(&'a self, model: &'a str, key: Option<&'a str>) -> Option<Connection<'a>> {
        let (kind, url) = (self.api.unwrap_or(Kind::Chat), self.url.as_deref()?);
        Some(Connection { kind, url, model, key, window: self.window, effort: None, sizes: &self.sizes })
    }

    /// Asks the service how much the model can hold, unless the user said so. The models made from these choices then know it, also
    /// those that were made before.
    pub async fn find_size(&self, key: Option<&str>) {
        if let Some(service) = self.model.as_deref().and_then(|m| self.connection(m, key)) {
            self.under(service.find_size()).await;
        }
    }

    /// Does what asks the service outside of a conversation, held as [`Choices::held`] does it.
    pub async fn under<T>(&self, work: impl Future<Output = T>) -> T {
        match self.local_only() {
            Some(l) => l.hold(work).await,
            None if self.is_local() => LocalOnly::default().hold(work).await,
            None => work.await,
        }
    }
}

/// The command that clears a folder in this very home. Without its name, that would be done in the usual one.
pub fn to_clear(service: &str, folder: &Path, home: &Path) -> String {
    let home = std::path::absolute(home).unwrap_or_else(|_| home.into());
    let show = misan_harness::settings::display;
    let is_usual = std::env::home_dir().is_some_and(|h| h.join(USUAL) == home);
    let named = if is_usual { String::new() } else { format!(" --home \"{}\"", show(&home)) };
    format!("misan-assistant clear {service} \"{}\"{named}", show(folder))
}

/// One that is gone keeps nobody from talking.
fn allow(all: &Clearance, service: &str, folder: &Path) -> io::Result<()> {
    all.allow(service, folder).or_else(|e| if folder.is_dir() { Err(e) } else { Ok(()) })
}

#[cfg(feature = "claude")]
fn claude(name: &str, window: Option<u64>, key: Option<&str>) -> Result<Arc<dyn Model>, String> {
    let client = key.map_or_else(anthropic::Client::from_env, anthropic::Client::new).map_err(|e| e.to_string())?;
    let model = misan_harness::model::claude::Claude::new(client, name);
    Ok(Arc::new(match window {
        Some(tokens) => model.window(tokens),
        None => model,
    }))
}

#[cfg(not(feature = "claude"))]
fn claude(_: &str, _: Option<u64>, _: Option<&str>) -> Result<Arc<dyn Model>, String> {
    Err("Say with --url where the model is. For Claude, build the program with the feature `claude`.".into())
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
    /// The database, for what programs share.
    shared: Database,
    /// As long as this is there, the home gets no other database.
    _used: Option<Arc<base::Used>>,
    /// The variable with the password of the database, and the password, if the user runs its server.
    secret: Option<(String, String)>,
    choices: Choices,
    key: Option<String>,
    model: Arc<dyn Model>,
    store: Store,
    growth: Growth,
    reviews: Reviews,
    clearance: Option<Clearance>,
    folders: Folders,
    /// The tools and MCP servers of agents.
    keep: Keep,
    /// Where requests to models are kept, if the user turned that on, or were before.
    requests: Option<Requests>,
    /// The web requests that are recorded, or were before.
    traffic: Recording,
    git_ai: GitAi,
    /// Nothing if that is switched off.
    heartbeat: Option<Heartbeat>,
    /// Where it works without a folder of its own.
    project: PathBuf,
    /// Made with the first conversation. Without it, that says why.
    scripts: OnceLock<Result<Kept, String>>,
    /// Only there if the user set it up.
    cloud: OnceLock<cloud::Cloud>,
    /// The same for searching the web.
    search: OnceLock<misan_plugin_search::Service>,
    /// Who works on goals, if the user set that up.
    crew: OnceLock<Setup>,
    /// The folder of the program around it, which keeps more there, such as the homes of others.
    around: OnceLock<PathBuf>,
}

/// What keeps the state of files, and the fence for scripts.
#[derive(Clone)]
struct Kept {
    undo: Undo,
    /// Or why there is none.
    fence: Result<Fence, String>,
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
    session: Arc<Mutex<Option<Session>>>,
    /// Conversations get nothing that was learned in others, since the service may not see all of that.
    apart: bool,
    reviewers: Option<Arc<bounds::Reviewers>>,
    /// They judge for auto mode alone, which a program puts around a conversation.
    only_auto: bool,
    /// What counts what the user allows in the conversation that was made last.
    habits: Arc<Mutex<Option<Habits>>>,
}

/// What goes along with one conversation in the window: nothing starts while the user waits, and it is noted how it goes.
struct Along {
    upkeep: Option<Upkeep>,
    outcomes: Option<Arc<Outcomes>>,
    clearance: Option<(Session, Option<String>)>,
    habits: Option<Habits>,
}

impl Beside for Along {
    fn user(&self, user: Arc<dyn Approver>) -> Arc<dyn Approver> {
        let user = self.habits.iter().fold(user, |u, h| h.asks(u));
        self.outcomes.iter().fold(user, |u, o| o.waits(u))
    }
    fn model(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        let model = match &self.clearance {
            Some((session, service)) => session.main_model(model, service.as_deref()),
            None => model,
        };
        let model = self.upkeep.iter().fold(model, |m, u| u.watches(m));
        self.outcomes.iter().fold(model, |m, o| o.counts(m))
    }
    fn ended(&self, how: &Ended) {
        self.outcomes.iter().for_each(|o| o.ended(how));
    }
}

/// Refuses what can't be the name of a variable, on which the standard library would panic when it is removed. Does not repeat it, since
/// somebody may have put the key itself there, such as with NAME=KEY.
fn can_be_variable(name: &str, file: &str) -> Result<(), String> {
    if !misan_harness::env::is_variable(name) {
        return Err(format!("key_env in {file} has to be only the name of the variable that holds the key."));
    }
    Ok(())
}

/// The time here. The clock of the computer can move to another zone while the program is open.
fn now() -> Now {
    Now { at: SystemTime::now(), utc_offset: jiff::ZonedDateTime::now().offset().seconds() / 60 }
}

/// For the end of a program, once it has let go of all else: waits a few seconds until its database is let go of too, which can still be in
/// use on a thread. Only then its server is stopped, if no other program uses it.
pub fn let_go() {
    misan_database::all_let_go(LETS_GO);
}

/// The task that lets Windows start this program once an hour, for the assistant with this home.
pub fn hourly(program: &Path, home: &Path) -> io::Result<Hourly> {
    Ok(Hourly::new("Misanthropic assistant upkeep", program)?.argument("--home").argument(&home.to_string_lossy()))
}

impl Assistant {
    /// `project` is the folder that it works in. Without one, that is a folder of its own in the home. What the user chose
    /// counts before what `reviews` says about folders and trust.
    pub fn open(
        base: &Base,
        choices: Choices,
        key: Option<String>,
        model: Arc<dyn Model>,
        project: Option<&Path>,
        reviews: Reviews,
    ) -> io::Result<Assistant> {
        let (home, db) = (&base.home, &base.shared);
        for folder in ["agents", "workspace"] {
            std::fs::create_dir_all(home.join(folder))?;
        }
        std::fs::create_dir_all(home.join("agents").join(AGENT))?;
        let clearance = choices.clearance(base)?;
        let folders = Folders::new(choices.working.clone());
        let (character, skills, memory) = (choices.has(Part::Character), choices.has(Part::Skills), choices.has(Part::Kinds));
        let growth = Growth { character, skills, memory, folders: choices.folders(), ..Growth::default() };
        let project = project.map_or_else(|| home.join("workspace"), Path::to_path_buf);
        let heartbeat = match choices.has(Part::Tasks) {
            true => {
                let usual = Rhythm::default();
                let rhythm = Rhythm { quiet: choices.quiet.unwrap_or(usual.quiet), initiative: choices.has(Part::Initiative) && choices.is_local(), ..usual };
                Some(Heartbeat::open(db, &home.join("heartbeat"), rhythm)?)
            }
            false => None,
        };
        let requests = requests::open(home).map_err(io::Error::other)?;
        let traffic = Recording::open(db, &home.join(TRAFFIC))?;
        let has_jobs = choices.has(Part::Reviews) || heartbeat.is_some();
        let parts = Arc::new(Parts { home: home.clone(), shared: db.clone(), _used: base.used.clone(), secret: base.secret.clone(), choices, key, model, store: base.store.clone(), growth, reviews, clearance, folders, keep: Keep::new(home), requests, traffic, git_ai: GitAi::new(), heartbeat, project: project.clone(), scripts: OnceLock::new(), cloud: OnceLock::new(), search: OnceLock::new(), around: OnceLock::new(), crew: OnceLock::new() });
        parts.keep.notes_in(&parts.store);
        let upkeep = match has_jobs {
            true => Some(Upkeep::open(db, &home.join("upkeep"), jobs::all(&parts), now, Arc::new(ThisComputer))?),
            false => None,
        };
        Ok(Assistant { parts, upkeep, project, log: Arc::default(), session: Arc::default(), apart: false, reviewers: None, only_auto: false, habits: Arc::default() })
    }

    /// Says that the home lies in this folder, where a program keeps all that it knows. Work by itself that can load web pages reads
    /// nothing in there.
    pub fn within(&self, data: &Path) -> io::Result<()> {
        let _ = self.parts.around.set(data.canonicalize()?);
        Ok(())
    }

    /// The long tasks. Nothing if they are off.
    pub fn heartbeat(&self) -> Option<&Heartbeat> {
        self.parts.heartbeat.as_ref()
    }

    /// Whether it goes over conversations later.
    pub fn reviews(&self) -> bool {
        self.parts.choices.has(Part::Reviews)
    }

    /// Does what is due by itself. Nothing if reviews and long tasks are off.
    pub fn upkeep(&self) -> Option<&Upkeep> {
        self.upkeep.as_ref()
    }

    /// Where requests to models are kept, if they are or were before.
    pub fn requests(&self) -> Option<&Requests> {
        self.parts.requests.as_ref()
    }

    /// The web requests that are recorded, or were before.
    pub fn traffic(&self) -> &Recording {
        &self.parts.traffic
    }

    /// The newest of them, or one, as the user sees them. Asks the database.
    pub fn show_traffic(&self, rest: &str) -> Result<String, String> {
        self.parts.traffic.command(rest, now().utc_offset)
    }

    pub fn store(&self) -> &Store {
        &self.parts.store
    }

    pub fn home(&self) -> &Path {
        &self.parts.home
    }

    /// What the user typed behind `/decisions`, see [`Store::decisions_command`]. It asks the database.
    pub fn show_decisions(&self, called: &str, rest: &str, to: To) -> Result<String, String> {
        self.store().decisions_command(called, rest, now().utc_offset, to)
    }

    /// Lets it send tasks to this model, too.
    pub fn with_cloud(self, cloud: cloud::Cloud) -> Assistant {
        let _ = self.parts.cloud.set(cloud);
        self
    }

    /// Lets it search the web with this service.
    pub fn with_search(self, service: misan_plugin_search::Service) -> Assistant {
        let _ = self.parts.search.set(service);
        self
    }

    /// Lets these work on goals.
    pub fn with_crew(self, crew: Setup) -> Assistant {
        let _ = self.parts.crew.set(crew);
        self
    }

    /// The service of the model that it can send tasks to, and the folders that have to be cleared for it before it gets anything
    /// in a new conversation or the saved one with this id. Nothing if there is no such model, or if it may see all of them.
    pub fn cloud_waits(&self, resume: Option<&str>) -> Result<Option<(String, Vec<PathBuf>)>, String> {
        let (Some(cloud), Some(clearance)) = (self.parts.cloud.get(), &self.parts.clearance) else { return Ok(None) };
        // One that goes without what was learned starts no agents with settings of their own.
        if self.apart {
            return Ok(None);
        }
        let folders = clearance.missing(&cloud.service, &self.project(resume)?, true).map_err(|e| e.to_string())?;
        Ok(Some((cloud.service.clone(), folders)).filter(|(_, f)| !f.is_empty()))
    }

    /// Another model of the same service.
    pub fn model(&self, name: &str) -> Result<Arc<dyn Model>, String> {
        let p = &self.parts;
        p.choices.model(Some(name), p.key.as_deref())
    }

    /// The service that conversations can't do without, or nothing if the model is on this computer.
    pub fn service(&self) -> Option<String> {
        self.parts.choices.service()
    }

    fn project(&self, resume: Option<&str>) -> Result<PathBuf, String> {
        Ok(match resume {
            Some(id) => self.parts.store.get(id).map_err(|e| e.to_string())?.project.into(),
            None => self.project.clone(),
        })
    }

    /// The folders that the user has to clear for the service of the model before this conversation: that of the conversation itself, and
    /// those that something was learned from. [`Assistant::apart`] does without the second.
    pub fn missing(&self, resume: Option<&str>) -> Result<(Option<PathBuf>, Vec<PathBuf>), String> {
        let (Some(c), Some(service)) = (&self.parts.clearance, self.service()) else { return Ok((None, vec![])) };
        let project = self.project(resume)?;
        let own = c.missing(&service, &project, false).map_err(|e| format!("{}: {e}", project.display()))?.pop();
        let mut learned = if self.apart { vec![] } else { c.withheld(&service).map_err(|e| e.to_string())? };
        learned.retain(|f| own.as_ref() != Some(f));
        Ok((own, learned))
    }

    /// Clears folders for the service of the model.
    pub fn clear(&self, folders: &[PathBuf]) -> Result<(), String> {
        let (Some(c), Some(service)) = (&self.parts.clearance, self.service()) else { return Ok(()) };
        folders.iter().try_for_each(|f| c.allow(&service, f)).map_err(|e| e.to_string())
    }

    /// The same, but its conversations know nothing of what was learned in others.
    pub fn apart(mut self) -> Assistant {
        self.apart = true;
        self
    }

    /// The folders that it may work in now besides the project, which can be taken back at once.
    pub fn folders(&self) -> &Folders {
        &self.parts.folders
    }

    /// Why scripts can't run in a fence here, so that commands ask as they always do. Nothing if they can, or are switched off.
    pub fn no_fence(&self) -> Option<String> {
        let p = &self.parts;
        if !(p.choices.has(Part::Undo) && p.choices.has(Part::Scripts)) {
            return None;
        }
        p.kept().map_or_else(Some, |k| k.fence.err())
    }

    /// The command with which the user clears a folder for this assistant.
    pub fn to_clear(&self, service: &str, folder: &Path) -> String {
        to_clear(service, folder, &self.parts.home)
    }

    /// A conversation: a new one, or the saved one with this id in the folder where it was.
    pub fn conversation(&self, resume: Option<&str>) -> Result<Config, String> {
        let p = &self.parts;
        let (own, learned) = self.missing(resume)?;
        if let Some(first) = own.iter().chain(&learned).next() {
            let service = self.service().unwrap_or_default();
            let how = self.to_clear(&service, first);
            let first = misan_harness::settings::display(first);
            return Err(format!("{service} may not see what is in {first}, which this conversation needs. Close the assistant, and allow it with: {how}"));
        }
        let project = self.project(resume)?;
        let mut c = p.config(&project)?;
        c.resume = resume.map(String::from);
        // One from where others read goes on there too, so what is said in it here is said to them.
        let label = resume.map(|id| p.store.get(id)).transpose().map_err(|e| e.to_string())?.and_then(|s| s.place).filter(|l| places::is_shared(l));
        c.place = Some(label.map_or_else(|| Place::private(places::WINDOW), |l| places::again(&p.home, &l, true, true)));
        if let Some(s) = p.search.get() {
            s.offer(&mut c);
        }
        if self.apart {
            (c.memory, c.off) = (None, vec![Feature::Memory, Feature::History]);
            // The agent may have written there what it learned elsewhere, and nothing says where that came from.
            (c.agents, c.agent, c.shapes_self) = (None, None, false);
        } else {
            c.plugins.push(Arc::new(p.growth.clone()));
        }
        // They hold what other conversations were about.
        if let Some(h) = p.heartbeat.as_ref().filter(|_| !self.apart) {
            c.plugins.push(Arc::new(h.clone()));
        }
        if p.choices.has(Part::Folders) {
            c.plugins.push(Arc::new(p.folders.clone()));
        }
        if p.choices.has(Part::Undo) {
            let kept = p.kept()?;
            c.plugins.push(Arc::new(if self.apart { kept.undo.apart() } else { kept.undo }));
            if let Ok(fence) = kept.fence {
                c.plugins.push(Arc::new(fence));
            }
        }
        if let Some(u) = &self.upkeep {
            c.plugins.push(Arc::new(u.clone()));
        }
        if let Some(claude) = &p.choices.handover {
            c.plugins.push(Arc::new(Handover::new(claude, p.home.join("handovers"))));
        }
        if p.choices.has(Part::Terminal) {
            c.plugins.push(Arc::new(Terminals));
        }
        if p.choices.has(Part::Tools) {
            c.plugins.push(Arc::new(Scripts));
        }
        let habits = match p.choices.has(Part::Rules) {
            true => Some(Habits::open(&p.home.join("habits")).map_err(|e| format!("The rules that you agreed to can't be read: {e}. --off rules does without."))?),
            false => None,
        };
        c.plugins.extend(habits.iter().map(|h| Arc::new(h.clone()) as _));
        *self.habits.lock().unwrap_or_else(PoisonError::into_inner) = habits;
        let session = p.clearance.as_ref().map(|c| c.session(!self.apart));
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
            let options = p.secret.iter().fold(options, |o, (name, password)| o.hide_key(name, password));
            let options = match p.cloud.get().and_then(|c| c.key.as_ref()) {
                Some((name, key)) => options.hide_key(name, key),
                None => options,
            };
            let options = match p.search.get().and_then(|s| s.key()) {
                Some((name, key)) => options.hide_key(name, key),
                None => options,
            };
            let crew = p.crew.get().into_iter().flat_map(|c| c.keys());
            let options = crew.fold(options, |o, (name, key)| o.hide_key(name, key));
            let options = match &self.reviewers {
                Some(r) => r.options(options, p.clearance.as_ref(), session.as_ref()).map_err(|e| e.to_string())?,
                None => options,
            };
            let outcomes = Arc::new(Outcomes::new(&p.home.join("outcomes"), options).map_err(|e| e.to_string())?);
            c.plugins.push(outcomes.clone());
            log = Some(outcomes);
        }
        if let Some(r) = &self.reviewers {
            if !self.only_auto {
                c.reviewer = Some(r.reviewer(log.as_deref(), session.as_ref(), None));
            }
            r.keys.iter().for_each(|(name, key)| c.settings.hide_key(name, key));
        }
        c.settings.guard(&bounds::file(&p.home));
        *self.log.lock().unwrap_or_else(PoisonError::into_inner) = log;
        if let Some(session) = &session {
            let service = self.service();
            c = session.guards(c, |_| service.clone());
        }
        if let Some(cloud) = p.cloud.get() {
            // It is at another service than the rest.
            let paid = Arc::new(cloud.paid(p.budget()?));
            c.plugins.push(paid.clone());
            let model = match &session {
                Some(s) => s.model(paid, Some(&cloud.service)),
                None => paid,
            };
            c.models.insert(cloud::NAME.into(), model);
        }
        *self.session.lock().unwrap_or_else(PoisonError::into_inner) = session;
        c.model = self.along(false).model(c.model);
        if p.choices.browser {
            browser::add(&mut c, &p.home.join(BROWSER))?;
        }
        if p.choices.has(Part::Tools) {
            // The agent may have written into its tools what it learned elsewhere.
            if self.apart { p.keep.serves(&mut c) } else { p.keep.joins(&mut c) }
        }
        Ok(c)
    }

    /// The tools and MCP servers of agents, for the user. Nothing if that is switched off.
    pub fn keep(&self) -> Option<&Keep> {
        self.parts.choices.has(Part::Tools).then_some(&self.parts.keep)
    }

    /// What goes along with the conversation that was made last. A program that asks the user or changes the model itself puts
    /// this around both, and says when a turn is over.
    pub fn beside(&self) -> Arc<dyn Beside> {
        Arc::new(self.along(true))
    }

    fn along(&self, with_clearance: bool) -> Along {
        let outcomes = self.log.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let session = self.session.lock().unwrap_or_else(PoisonError::into_inner).clone().filter(|_| with_clearance);
        Along { upkeep: self.upkeep.clone(), outcomes, clearance: session.map(|s| (s, self.service())), habits: self.habits.lock().unwrap_or_else(PoisonError::into_inner).clone() }
    }

    /// Whether what is said will be gone over later, in a new conversation or in the saved one with this id.
    pub fn learns(&self, resume: Option<&str>) -> bool {
        let project = match resume {
            Some(id) => self.store().get(id).map(|s| s.project).unwrap_or_default(),
            None => std::fs::canonicalize(&self.project).unwrap_or_else(|_| self.project.clone()).to_string_lossy().into_owned(),
        };
        self.reviews() && self.parts.reviews().may_see(&project)
    }

    /// Whether it changes something about itself that can be taken back.
    pub fn grows(&self) -> bool {
        self.parts.growth.character || self.parts.growth.skills
    }

    fn what_it_learned(&self) -> Learned {
        Learned::new(&self.parts.home.join("agents").join(AGENT), now().utc_offset)
    }

    /// What it changed about itself lately, the newest first, for the user.
    pub fn learned(&self) -> String {
        let all = misan_plugin_growth::recent(&self.what_it_learned());
        if all.is_empty() {
            return "It has learned nothing yet.".into();
        }
        let line = |r: &misan_plugin_growth::Recent| format!("{:>4}  {}  {}", r.id, r.when.replace('T', " "), r.text);
        let lines: Vec<_> = all.iter().map(line).collect();
        format!("What it learned lately, the newest first. /undo-learned NUMBER takes one back.\n{}", lines.join("\n"))
    }

    /// Takes one of these changes back.
    pub fn undo_learned(&self, number: &str) -> Result<String, String> {
        let id = number.trim().parse().map_err(|_| "Say which change: /undo-learned NUMBER. /learned shows them.")?;
        misan_plugin_growth::take_back(&self.what_it_learned(), &self.parts.growth.limits, id)
    }

    /// Lets work that failed too often be tried anew, such as after another model or key was chosen. Tells how much it was.
    /// Asks the database, so async work does it on a thread for that.
    pub fn retry(&self) -> Result<usize, String> {
        let Some(upkeep) = &self.upkeep else { return Ok(0) };
        let all = upkeep.set_aside()?;
        all.iter().try_for_each(|a| upkeep.try_again(&a.item).map(drop))?;
        Ok(all.len())
    }
}

impl Parts {
    /// Where all that costs money is counted, with the limit of the month: goals and the model in `cloud.json` alike.
    fn budget(&self) -> Result<misan_plugin_budget::Budget, String> {
        let limit = cloud::limit(self.choices.dollars_a_month, self.cloud.get().and_then(|c| c.limit));
        misan_plugin_budget::Budget::open(&self.shared, &self.home.join("budget"), limit, now().utc_offset).map_err(|e| e.to_string())
    }

    /// What a conversation and a review of it have in common.
    fn config(&self, project: &Path) -> Result<Config, String> {
        let settings = Settings::new(project).map_err(|e| format!("{}: {e}", project.display()))?;
        if let (Some(name), Some(key)) = (&self.choices.key_env, &self.key) {
            settings.hide_key(name, key);
        }
        if let Some((name, key)) = self.cloud.get().and_then(|c| c.key.as_ref()) {
            settings.hide_key(name, key);
        }
        self.secret.iter().for_each(|(name, password)| settings.hide_key(name, password));
        if let Some((name, key)) = self.search.get().and_then(|s| s.key()) {
            settings.hide_key(name, key);
        }
        self.crew.get().into_iter().flat_map(|c| c.keys()).for_each(|(name, key)| settings.hide_key(name, key));
        let mut settings = settings.refuse_keys(&self.choices.key_files);
        // It says what may be spent.
        settings.guard(&self.home.join(cloud::FILE));
        // It says whether only local models may be used, and which folders a service may see.
        settings.guard(&self.home.join(CHOICES));
        // It says who gets the projects of goals, and at what price.
        settings.guard(&self.home.join(misan_plugin_crew::FILE));
        // It says who gets what is searched for, and a key.
        settings.guard(&self.home.join(search::FILE));
        // It says whose word counts at which service, and what these keep says who reads what is said there.
        settings.guard(&self.home.join(places::FILE));
        self.data_of_places().iter().for_each(|d| settings.guard(&host::book_in(d)));
        settings.guard(&self.home.join(base::ID));
        // It says whether Claude Code and Codex may change goals through `misan-bridge`. Beside it lies what that program noted for the user.
        settings.close(&self.home.join("bridge").join("settings.json"));
        // Whatever can be switched off, no agent of any kind sets up the model server, also none that works in the background.
        if let Some(folder) = misan_plugin_engine::home::usual() {
            settings = misan_plugin_engine::Engine::new(folder).keeps_from(settings)?;
        }
        settings = requests::keeps_from(settings, &self.home)?;
        // Also work without one could reach its cookies.
        browser::keeps_from(&mut settings, &self.home.join(BROWSER))?;
        self.keep.keeps_from(&mut settings);
        let mut c = Config::new(self.model.clone(), settings, Arc::new(Nobody));
        c.requests = self.requests.clone();
        // What may be tested is up to the user alone, in each session.
        c.plugins.extend(misan_plugin_security::Targets::of_user().map(|t| t.keeper()));
        c.plugins.push(Arc::new(self.git_ai.clone()));
        self.traffic.offer(&mut c)?;
        cloud::agent(&self.home, self.cloud.get())?;
        (c.agents, c.agent) = (Some(self.home.join("agents")), Some(AGENT.into()));
        (c.store, c.memory) = (Some(self.store.clone()), Some(self.home.join("memory")));
        c.shapes_self = true;
        c.reach = self.choices.reach.clone();
        c.utc_offset = Some(now().utc_offset);
        c.record = Recorder::to(&self.home.join("record")).map_err(|e| e.to_string())?;
        Ok(c)
    }

    /// For what goes over conversations later. It gets all that was learned.
    fn later(&self, project: &Path) -> Result<Config, String> {
        self.later_in(project, self.clearance.as_ref().map(|c| c.session(true)).as_ref())
    }

    /// The same with this session of the clearance, which has to be among the plugins if the work can read other folders.
    fn later_in(&self, project: &Path, session: Option<&Session>) -> Result<Config, String> {
        let mut c = self.config(project)?;
        if let Some(session) = session {
            c.model = session.main_model(c.model, self.choices.service().as_deref());
        }
        if self.cloud.get().is_some() {
            // The agent with it is there, but starting agents is no part of this. So it needs no way out.
            c.models.insert(cloud::NAME.into(), c.model.clone());
        }
        Ok(c)
    }

    /// Whether the service of the model may see this folder, and what was learned in all others.
    fn may_see(&self, folder: &Path) -> bool {
        let (Some(c), Some(service)) = (&self.clearance, self.choices.service()) else { return true };
        c.missing(&service, folder, true).is_ok_and(|m| m.is_empty()) && c.withheld(&service).is_ok_and(|w| w.is_empty())
    }

    /// All that the assistant and the program around it keep, such as memories and conversations, but for where this folder lies.
    fn own_files(&self, but: &Path) -> std::io::Result<Vec<PathBuf>> {
        let home = self.home.canonicalize()?;
        let at = self.around.get().filter(|a| home.starts_with(a)).unwrap_or(&home).clone();
        let mut closed = beside(&at, &home, but)?;
        for data in self.data_of_places().iter().filter(|d| !d.starts_with(&at) && d.is_dir()) {
            // Where they talk elsewhere, the program for that keeps things too.
            closed.extend(beside(data, &home, but)?);
        }
        Ok(closed)
    }

    /// Where programs of other places keep their own files.
    fn data_of_places(&self) -> Vec<PathBuf> {
        places::read(&self.home).unwrap_or_default().into_values().filter_map(|at| at.data).collect()
    }

    fn kept(&self) -> Result<Kept, String> {
        let make = || {
            let undo = Undo::new(&self.home.join("undo")).map_err(|e| format!("The state of files can't be kept: {e}. --off undo does without."))?;
            let undo = if self.choices.has(Part::Git) { undo.with_git(vec![self.home.join("workspace")]) } else { undo };
            let fence = match self.choices.has(Part::Scripts) {
                true => Fence::new(&self.home.join("fence"), undo.store()).map_err(|e| e.to_string()),
                false => Err("it is switched off".into()),
            };
            Ok(Kept { undo, fence })
        };
        self.scripts.get_or_init(make).clone()
    }

    fn reviews(&self) -> Reviews {
        // It would get what was learned elsewhere, too.
        let withheld = match (&self.clearance, self.choices.service()) {
            (Some(c), Some(service)) => c.withheld(&service).map_or(true, |w| !w.is_empty()),
            _ => false,
        };
        Reviews {
            passed: self.choices.passed,
            // A long conversation takes more than usual, which costs nothing here.
            tokens: if self.choices.is_local() { self.reviews.tokens.saturating_mul(2) } else { self.reviews.tokens },
            folders: if withheld { Some(vec![]) } else { self.choices.folders() },
            record: Some(self.home.join("record")),
            used: Arc::default(),
            place: {
                let home = self.home.clone();
                Arc::new(move |label, others| places::again(&home, label, !others, false))
            },
            ..self.reviews.clone()
        }
    }

    /// A model on this computer costs nothing, and its jobs stop when the user writes. So a day has no limits for it, and only a single run
    /// has, which could else go on for ever.
    fn limits(&self, limits: Limits) -> Limits {
        if self.choices.is_local() { Limits { runs: u32::MAX, tokens: u64::MAX, ..limits } } else { limits }
    }

    fn local_model(&self) -> Option<LocalModel> {
        let c = &self.choices;
        c.is_local().then(|| LocalModel { address: c.url.clone().unwrap_or_default(), model: c.model.clone(), key: self.key.clone() })
    }
}

/// All in this folder but for where this one lies, down to the home.
fn beside(at: &Path, home: &Path, but: &Path) -> io::Result<Vec<PathBuf>> {
    let mut at = at.to_path_buf();
    if !but.starts_with(&at) {
        return Ok(vec![at]);
    }
    let mut closed = vec![];
    loop {
        let all = std::fs::read_dir(&at)?.map(|e| Ok(e?.path())).collect::<io::Result<Vec<_>>>()?;
        let (around, others): (Vec<_>, Vec<_>) = all.into_iter().partition(|p| but.starts_with(p));
        closed.extend(others);
        // Down to the home, if the folder lies in that.
        match around.into_iter().find(|p| home.starts_with(p)) {
            Some(next) => at = next,
            None => return Ok(closed),
        }
    }
}

#[cfg(test)]
mod tests {
    /// Issue 166. Without this, all that was read went there unasked, and nothing limited how much.
    #[test]
    fn a_model_that_ollama_passes_on_belongs_to_a_service() {
        let new = |url: &str, name: &str| super::Choices { model: Some(name.into()), url: Some(url.into()), ..Default::default() };
        let here = "http://127.0.0.1:11434/v1";
        for name in ["kimi-k2:cloud", "gpt-oss:120b-cloud", "some/one:Cloud"] {
            let c = new(here, name);
            assert!(!c.is_local() && c.service().as_deref() == Some("ollama.com") && c.folders().is_some(), "{name}");
            assert!(!c.model(None, None).unwrap().is_local());
            // Nor does one take the place of a model here in a conversation where nothing was asked.
            assert!(new(here, "qwen3:8b").model(Some(name), None).is_err());
        }
        for name in ["qwen3:8b", "cloud", "cloudy:1b", "my-cloud"] {
            let c = new(here, name);
            assert!(c.is_local() && c.service().is_none() && c.model(None, None).unwrap().is_local(), "{name}");
        }
        assert_eq!(new("https://api.example.com/v1", "a:cloud").service().as_deref(), Some("api.example.com"));
    }

    /// Issue 184. A write that was cut off made each later start fail.
    #[test]
    fn the_choices_stay_whole_if_they_can_not_be_written() {
        let home = tempfile::tempdir().unwrap();
        let named = |name: &str| super::Choices { model: Some(name.into()), ..Default::default() };
        named("one").save(home.path()).unwrap();
        // In the way of the new file, which takes the place of the old one only once it is whole.
        let way = home.path().join(format!("choices.{}.new", std::process::id()));
        std::fs::create_dir(&way).unwrap();
        named("two").save(home.path()).unwrap_err();
        assert!(super::Choices::read(home.path()).unwrap() == named("one"));
        std::fs::remove_dir(&way).unwrap();
        named("two").save(home.path()).unwrap();
        assert!(super::Choices::read(home.path()).unwrap() == named("two") && std::fs::read_dir(home.path()).unwrap().count() == 1);
    }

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
