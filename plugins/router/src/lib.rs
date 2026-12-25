//! Chooses the model for each task, and keeps a limit on what a month costs.
//!
//! ```no_run
//! # use misan_plugin_router::{About, Budget, Level, Options, Place, Price, Router, Tier}; use misan_harness::{model::Model, session::Config};
//! # use std::{path::Path, sync::Arc, time::Duration};
//! # async fn f(mut config: Config, small: Arc<dyn Model>, local: Arc<dyn Model>, cloud: Arc<dyn Model>) -> std::io::Result<()> {
//! let price = Price { input: 5_000_000, cached: 500_000, output: 25_000_000 };
//! let tiers = vec![
//!     Tier::new(About::new("local", Place::Here, 65_536, 8_192, Level::Medium), local),
//!     Tier::new(About::new("flagship", Place::Service("anthropic".into()), 200_000, 32_000, Level::Hard).price(price).sees(), cloud),
//! ];
//! // One folder and one limit for all programs of a home.
//! let budget = Budget::open(Path::new("/home/me/.misan/budget"), Budget::DEFAULT, 60)?;
//! let small = Tier::new(About::new("small", Place::Here, 8_192, 1_000, Level::Easy), small);
//! // What the user cleared. Without this, nothing leaves this computer.
//! let options = Options::default().labels(small, Duration::from_secs(15)).may_see(|asked| asked.to == &Place::Here);
//! // One for each session, as its model and as a plugin.
//! let router = Arc::new(Router::new(tiers, budget, options)?);
//! config.model = router.clone();
//! config.plugins.push(router.clone());
//! # Ok(()) }
//! ```
//!
//! - **When a task starts**, these decide, in this order: what the user chose, the user's rules, what a model can take, the label of a
//!   small model, and how such tasks went before. If that leaves doubt, the strongest model gets it.
//! - **If a model fails**, the next stronger one gets the conversation as it is, with the results of all calls, so nothing runs twice.
//! - **If it doesn't get on**, it sums up the conversation first, and the stronger one goes on from there. If it can't, the stronger
//!   one gets all of it.
//! - **Each request is checked**, whichever model it is for: whether that place may see it, and whether its highest price is left.
//! - **It changes the model, never what is allowed.** It adds no tools and no rules, and the guard knows nothing of it.
//! - A reply that a service stopped for safety is no failure, and no other model is asked instead.

pub mod choice;

mod budget;
mod label;
mod request;
mod tiers;

pub use budget::{Budget, Month, Used};
pub use choice::{Choice, For, Rule};
pub use label::{Kind, Label};
pub use tiers::{About, Level, Money, Place, Price, Tier};

use crate::budget::No;
use crate::label::Said;
use crate::request::{for_model, last_task, Run, Size};
use futures::future::BoxFuture;
use misan_harness::agent::Ended;
use misan_harness::guard::stamp;
use misan_harness::loops;
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::plugin::{Called, Events, Hooks, Next, Plugin, Registry, State, Then, Told};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Steps in a row that failed, or that were all the same, after which a stronger model goes on.
const STEPS: usize = 3;
/// Checks in a row that failed, such as tests. Some of that is part of the work.
const CHECKS: u32 = 3;
/// How often in a row a model may fail before another one goes on. The agent asks again by itself.
const FAILURES: u32 = 2;
/// How long a model that failed is only asked if no other can go on.
const REST: Duration = Duration::from_secs(300);
/// A service that wants to be left alone for longer than this has failed.
const PATIENCE: Duration = Duration::from_secs(60);
/// How many finished tasks of a kind say something about a model.
const ENOUGH: u32 = 30;
/// How many tasks, choices and refused calls are kept in mind.
const TASKS: usize = 64;
const CHOICES: usize = 200;
const REFUSED: usize = 256;

/// A request that is about to go out, for whoever decides whether that place may see it.
pub struct Asked<'a> {
    pub to: &'a Place,
    /// The name of the model.
    pub tier: &'a str,
    /// Exactly what it would get.
    pub request: &'a Request<'a>,
    /// Nothing before the session has started.
    pub project: Option<&'a Path>,
    pub session: Option<&'a str>,
    /// It is the question of what kind of task this is, with parts of the conversation in it.
    pub for_label: bool,
}

/// How tasks of a kind went with a model, as far as that is known.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tally {
    /// Finished tasks of which it is known how they went.
    pub known: u32,
    /// Those that failed or were corrected.
    pub wrong: u32,
}

type MaySee = dyn Fn(&Asked) -> bool + Send + Sync;
type Outcomes = dyn Fn(&str, &str) -> Tally + Send + Sync;
type Checks = dyn Fn(&Called) -> Option<bool> + Send + Sync;
type Corrects = dyn Fn(&str) -> bool + Send + Sync;

/// What the program chose, and what it knows from elsewhere.
pub struct Options {
    rules: Vec<Rule>,
    labels: Option<(Tier, Duration)>,
    may_see: Box<MaySee>,
    outcomes: Option<Box<Outcomes>>,
    most_wrong: u32,
    checks: Option<Box<Checks>>,
    corrects: Option<Box<Corrects>>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            rules: vec![],
            labels: None,
            may_see: Box::new(|asked| *asked.to == Place::Here),
            outcomes: None,
            most_wrong: 20,
            checks: None,
            corrects: None,
        }
    }
}

impl Options {
    pub fn rules(mut self, rules: Vec<Rule>) -> Options {
        self.rules = rules;
        self
    }

    /// The small model that sorts tasks, and how long it may take. Without one, the strongest model gets each task that no
    /// rule decides.
    pub fn labels(mut self, by: Tier, limit: Duration) -> Options {
        self.labels = Some((by, limit));
        self
    }

    /// Decides whether a place may see a request. It is asked for every single request to every model, so it has to be quick.
    /// Default: only models on this computer.
    pub fn may_see(mut self, decides: impl Fn(&Asked) -> bool + Send + Sync + 'static) -> Options {
        self.may_see = Box::new(decides);
        self
    }

    /// Tells how tasks with a label, such as `code/hard`, went with the model of this name. It counts from 30 tasks on.
    pub fn outcomes(mut self, of: impl Fn(&str, &str) -> Tally + Send + Sync + 'static) -> Options {
        self.outcomes = Some(Box::new(of));
        self
    }

    /// How many of 100 such tasks may go wrong before the next stronger model gets them. Default: 20.
    pub fn most_wrong(mut self, percent: u32) -> Options {
        self.most_wrong = percent;
        self
    }

    /// Says whether a call was a check, such as tests, and if so, whether it passed.
    pub fn checks(mut self, passed: impl Fn(&Called) -> Option<bool> + Send + Sync + 'static) -> Options {
        self.checks = Some(Box::new(passed));
        self
    }

    /// Says whether a message by the user corrects what the agent did.
    pub fn corrects(mut self, is: impl Fn(&str) -> bool + Send + Sync + 'static) -> Options {
        self.corrects = Some(Box::new(is));
        self
    }
}

/// A sign that the model of the user's task doesn't get on.
#[derive(Clone, Debug, PartialEq)]
pub enum Sign {
    Loop,
    FailedChecks,
    Corrected,
    Other(String),
}

impl Sign {
    fn text(&self) -> String {
        match self {
            Sign::Loop => "it went in circles".into(),
            Sign::FailedChecks => "its checks kept failing".into(),
            Sign::Corrected => "you corrected it".into(),
            Sign::Other(why) => why.clone(),
        }
    }
}

/// The model that had the task before this one.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
struct Before {
    tier: usize,
    label: Option<Label>,
    /// By a rule of the user, which holds for all that goes on with that task.
    stays: bool,
}

/// What is known of a task: a message by the user, or what a sub-agent was told.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Task {
    /// Stands for the text.
    key: u64,
    /// How the text begins, by which it is found again in a summary.
    line: String,
    of_user: bool,
    /// Its place among the models, once one was chosen.
    tier: Option<usize>,
    /// The rule of the user says that it stays there.
    stays: bool,
    label: Option<Label>,
    why: String,
    before: Option<Before>,
    /// Why a stronger one should go on.
    trouble: Option<String>,
    /// How many steps of the newest ones led to a change already.
    seen: usize,
    failed_checks: u32,
    /// Who got its last request.
    last: Option<usize>,
    /// The choice was not written down yet.
    news: bool,
}

/// How much of the first line is kept.
const LINE: usize = 200;

impl Task {
    fn new(text: &str, of_user: bool) -> Task {
        Task {
            key: stamp(text.as_bytes()),
            line: start_of(text).into(),
            of_user,
            tier: None,
            stays: false,
            label: None,
            why: String::new(),
            before: None,
            trouble: None,
            seen: 0,
            failed_checks: 0,
            last: None,
            news: true,
        }
    }

    /// Whether this text quotes the task, as a summary does.
    fn is_in(&self, text: &str) -> bool {
        let same = |l: &str| if self.line.len() < LINE - 4 { l == self.line } else { l.starts_with(&self.line) };
        !self.line.is_empty() && text.lines().any(|l| same(l.trim()))
    }
}

fn start_of(text: &str) -> &str {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    &line[..line.floor_char_boundary(LINE)]
}

/// What was decided for a task before anything went out.
struct Plan {
    start: usize,
    stays: bool,
    label: Option<Label>,
    why: String,
}

/// A model that failed.
#[derive(Clone, Copy, Default)]
struct Failed {
    times: u32,
    /// When the last one of these was.
    at: Option<Instant>,
    rests: Option<Instant>,
}

#[derive(Default)]
struct Now {
    tasks: VecDeque<Task>,
    /// The task that the user gave last.
    main: Option<u64>,
    /// The model that the user chose for everything.
    pin: Option<usize>,
    /// By name, with the one that labels.
    failed: HashMap<String, Failed>,
    choices: VecDeque<Choice>,
    refused: VecDeque<u64>,
    /// The model that answered last.
    behind: Option<String>,
    /// What the model holds that has the user's task.
    window: Option<u64>,
    side: Option<usize>,
}

/// What is saved with the session.
#[derive(Deserialize, PartialEq, Serialize)]
struct Saved {
    /// The names of the models, since the program may have others the next time.
    tiers: Vec<String>,
    tasks: VecDeque<Task>,
    main: Option<u64>,
    pin: Option<usize>,
}

/// What the session gave when it started.
struct Around {
    project: PathBuf,
    session: String,
    events: Events,
    state: State,
}

struct Inner {
    /// The weakest first.
    tiers: Vec<Tier>,
    budget: Budget,
    options: Options,
    now: Mutex<Now>,
    around: Mutex<Option<Arc<Around>>>,
}

/// The model of a session that passes each request on to one of several, and the plugin that hears how the work goes. It is
/// for one session, and has to be both its model and one of its plugins.
#[derive(Clone)]
pub struct Router(Arc<Inner>);

/// Which task a request belongs to.
enum Of {
    Task(u64),
    /// It is about this task, but does not go on with it, such as a summary of the conversation.
    Beside(u64),
    /// Something beside the tasks, such as reading a page.
    Side,
}

/// What came of one try to send a request.
enum Went {
    Answered(Box<Reply>),
    Failed(ModelError),
    /// It did not go out, for this reason.
    MayNotSee,
    NoMoney(String),
}

fn invalid(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

impl Router {
    /// `tiers` has the weakest model first. Fails if something in what the program gave does not go together.
    pub fn new(tiers: Vec<Tier>, budget: Budget, options: Options) -> io::Result<Router> {
        if tiers.is_empty() {
            return Err(invalid("The router needs at least one model.".into()));
        }
        for (i, t) in tiers.iter().chain(options.labels.as_ref().map(|(t, _)| t)).enumerate() {
            let a = &t.about;
            if a.name.trim().is_empty() || tiers.iter().take(i).any(|o| o.about.name == a.name) {
                return Err(invalid(format!("Each model needs a name of its own, but {:?} is there twice or empty.", a.name)));
            }
            if a.max_output == 0 || u64::from(a.max_output) > a.window {
                return Err(invalid(format!("The longest reply of the model {} must be between 1 and what it holds.", a.name)));
            }
        }
        if tiers.windows(2).any(|t| t[0].about.up_to > t[1].about.up_to) {
            return Err(invalid("The models must be sorted by what they are good enough for, the weakest first.".into()));
        }
        if let Some(r) = options.rules.iter().find(|r| tiers.iter().all(|t| t.about.name != r.tier)) {
            return Err(invalid(format!("A rule names the model {:?}, which is not there.", r.tier)));
        }
        Ok(Router(Arc::new(Inner { tiers, budget, options, now: Mutex::default(), around: Mutex::default() })))
    }

    pub fn budget(&self) -> &Budget {
        &self.0.budget
    }

    /// The models to choose from, the weakest first.
    pub fn tiers(&self) -> impl Iterator<Item = &About> {
        self.0.tiers.iter().map(|t| &t.about)
    }

    /// Lets this model do everything from here on, whatever the rules say, or lets the router choose again. It holds for the
    /// session. Only for the user to say. What a place may see and the limit of the month still hold.
    pub fn pin(&self, name: Option<&str>) -> Result<(), String> {
        let at = name.map(|n| {
            let known = || self.tiers().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ");
            self.0.tiers.iter().position(|t| t.about.name == n).ok_or_else(|| format!("There is no model {n}, only {}.", known()))
        });
        let at = at.transpose()?;
        {
            let mut now = self.0.now();
            now.pin = at;
            now.side = None;
            for t in &mut now.tasks {
                t.news = true;
                if at.is_some() {
                    // The user has decided how it goes on, so what was wrong before is settled.
                    (t.trouble, t.failed_checks) = (None, 0);
                }
            }
        }
        self.0.save();
        Ok(())
    }

    pub fn pinned(&self) -> Option<&str> {
        let at = self.0.now().pin?;
        Some(&self.0.tiers[at].about.name)
    }

    /// Says that the model of the user's task doesn't get on. A stronger one goes on with the next request, from a summary. As long
    /// as the user has chosen a model for everything, this changes nothing.
    pub fn sign(&self, sign: Sign) {
        self.0.trouble(&sign);
        self.0.save();
    }

    /// Call this after each turn with what it ended with. Hooks don't hear of the loop guard.
    pub fn ended(&self, how: &Ended) {
        if matches!(how, Ended::EndedBy { plugin, .. } if plugin == loops::NAME) {
            self.sign(Sign::Loop);
        }
    }

    /// What was chosen in this session, oldest first. [`choice::all`] gives those of all sessions.
    pub fn choices(&self) -> Vec<Choice> {
        self.0.now().choices.iter().cloned().collect()
    }

    /// Whether this place may see a text, for what does not go through this model, such as a task for Claude Code.
    pub fn may_see(&self, to: &Place, text: &str) -> bool {
        let messages = [Message::User(text.into())];
        let request = Request { system: "", tools: &[], messages: &messages, max_output: None };
        self.0.may_see(to, &to.to_string(), &request, false)
    }

    /// Says where a new task would go and why, without giving it to that model. Only the small model is asked. For measuring.
    pub async fn try_out(&self, text: &str) -> Choice {
        let messages = [Message::User(text.into())];
        let request = Request { system: "", tools: &[], messages: &messages, max_output: None };
        let plan = self.0.plan(&Task::new(text, true), &request).await;
        self.0.choice(For::User, plan.start, plan.label, None, plan.why)
    }
}

/// The task that some messages are about.
struct Known {
    key: u64,
    /// It is only known from a summary.
    quoted: bool,
    /// Something else is asked at the end.
    beside: bool,
}

impl Now {
    fn main(&self) -> Option<&Task> {
        self.tasks.iter().find(|t| Some(t.key) == self.main)
    }

    fn task(&mut self, key: u64) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.key == key)
    }

    /// The newest task that these messages are about, by the words of the user or by a summary that quotes them.
    fn about(&self, messages: &[Message]) -> Option<Known> {
        messages.iter().enumerate().rev().find_map(|(i, m)| {
            let Message::User(text) = m else { return None };
            let key = stamp(text.as_bytes());
            let known = self.tasks.iter().find(|t| t.key == key);
            let t = known.or_else(|| self.tasks.iter().rev().find(|t| t.is_in(text)))?;
            // The user's messages were announced by the hook, so another one at the end is a question by the harness.
            let beside = i + 1 < messages.len() && matches!(messages.last(), Some(Message::User(_)));
            Some(Known { key: t.key, quoted: known.is_none(), beside })
        })
    }

    /// Notes if the newest steps of a task show that its model doesn't get on.
    fn look(&mut self, key: u64, messages: &[Message]) {
        let run = Run::of(messages, |c| self.refused.contains(&c));
        let pinned = self.pin.is_some();
        let Some(t) = self.task(key) else { return };
        let longest = run.errors.max(run.same);
        t.seen = t.seen.min(longest);
        if longest - t.seen >= STEPS {
            t.seen = longest;
            let why = if run.errors >= run.same { "failed" } else { "were all the same" };
            if !pinned {
                t.trouble.get_or_insert(format!("the last {STEPS} steps {why}"));
            }
        }
    }

    /// Keeps this task in mind, in place of an earlier one with the same words.
    fn add(&mut self, task: Task) {
        self.tasks.retain(|t| t.key != task.key);
        if self.tasks.len() >= TASKS {
            let oldest = self.tasks.iter().position(|t| Some(t.key) != self.main);
            oldest.and_then(|i| self.tasks.remove(i));
        }
        self.tasks.push_back(task);
    }

    fn rests(&self, name: &str) -> bool {
        self.failed.get(name).and_then(|f| f.rests).is_some_and(|until| Instant::now() < until)
    }

    fn rest(&mut self, name: &str, wait: Duration) {
        self.failed.entry(name.into()).or_default().rests = Instant::now().checked_add(wait);
    }
}

impl Inner {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn around(&self) -> Option<Arc<Around>> {
        self.around.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn name(&self, tier: usize) -> &str {
        &self.tiers[tier].about.name
    }

    fn tell(&self, text: &str, data: serde_json::Value) {
        if let Some(a) = self.around() {
            a.events.tell(text, data);
        }
    }

    /// Tells the user what came of counting a request, if there is something to tell.
    fn tell_count(&self, came: Result<Option<String>, String>) {
        match came {
            Ok(None) => {}
            Ok(Some(text)) => self.tell(&text, json!({"budget": "warning"})),
            Err(why) => self.tell(&format!("What a request cost was not written down. {why}"), json!({"budget": "error"})),
        }
    }

    fn save(&self) {
        let Some(around) = self.around() else { return };
        let saved = {
            let now = self.now();
            let tiers = self.tiers.iter().map(|t| t.about.name.clone()).collect();
            Saved { tiers, tasks: now.tasks.clone(), main: now.main, pin: now.pin }
        };
        let value = json!(saved);
        if around.state.get().as_ref() != Some(&value) {
            around.state.set(value);
        }
    }

    fn trouble(&self, sign: &Sign) {
        let mut now = self.now();
        // It would only come up once the user lets the router choose again, for a task that has nothing to do with it.
        if now.pin.is_some() {
            return;
        }
        if let Some(t) = now.main.and_then(|key| now.task(key)) {
            t.trouble.get_or_insert(sign.text());
        }
    }

    fn may_see(&self, to: &Place, tier: &str, request: &Request, for_label: bool) -> bool {
        let around = self.around();
        let (project, session) = (around.as_ref().map(|a| a.project.as_path()), around.as_ref().map(|a| a.session.as_str()));
        (self.options.may_see)(&Asked { to, tier, request, project, session, for_label })
    }

    fn choice(&self, task: For, tier: usize, label: Option<Label>, before: Option<usize>, why: String) -> Choice {
        let Tier { about, model } = &self.tiers[tier];
        Choice {
            at: self.budget.time(),
            session: self.around().map(|a| a.session.clone()),
            task,
            tier: about.name.clone(),
            place: about.place.clone(),
            model: model.behind(),
            label,
            before: before.map(|i| self.name(i).into()),
            why,
        }
    }

    /// Finds the task that a request belongs to, or begins one.
    fn find(&self, r: &Request) -> Of {
        let mut now = self.now();
        match now.about(r.messages) {
            // A page or a transcript can have the words of the user in it.
            Some(k) if k.quoted && r.tools.is_empty() => return Of::Side,
            Some(k) if k.beside => return Of::Beside(k.key),
            Some(k) => return Of::Task(k.key),
            None if r.tools.is_empty() => return Of::Side,
            None => {}
        }
        let Some((_, text)) = last_task(r.messages) else { return Of::Side };
        let task = Task::new(text, false);
        let key = task.key;
        now.add(task);
        Of::Task(key)
    }

    /// Why this model can't take such a request, whatever it costs.
    fn unfit(&self, tier: usize, r: &Request, size: &Size, starts: bool) -> Option<&'static str> {
        let about = &self.tiers[tier].about;
        if !r.tools.is_empty() && !about.tools {
            return Some("it can't call tools");
        }
        if !size.fits(about, starts) {
            return Some("the conversation is too long for it");
        }
        None
    }

    /// Whether a stronger model goes on with the next request, so that the conversation has to be summed up first.
    fn moves(&self, messages: &[Message]) -> bool {
        let task = {
            let mut now = self.now();
            let Some(key) = now.about(messages).filter(|k| !k.beside).map(|k| k.key) else { return false };
            now.look(key, messages);
            let t = now.task(key).cloned();
            t.filter(|t| now.pin.is_none() && t.trouble.is_some())
        };
        let Some(t) = task else { return false };
        let Some((at, stays)) = t.tier.map(|at| (at, t.stays)).or(t.before.map(|b| (b.tier, b.stays))) else { return false };
        // In vain if none of them can take it.
        !stays && self.tiers[at + 1..].iter().any(|Tier { about, .. }| {
            let messages = for_model(messages, about);
            let request = Request { system: "", tools: &[], messages: &messages, max_output: None };
            !self.now().rests(&about.name) && self.may_see(&about.place, &about.name, &request, false)
        })
    }

    /// The first rule of the user that holds for a task.
    fn by_rule(&self, text: &str) -> Option<Plan> {
        let project = self.around().map(|a| a.project.clone());
        self.options.rules.iter().enumerate().find_map(|(i, rule)| {
            let what = rule.holds(text, project.as_deref())?;
            let start = self.tiers.iter().position(|t| t.about.name == rule.tier)?;
            Some(Plan { start, stays: !rule.others_too, label: None, why: format!("your rule {}{what}", i + 1) })
        })
    }

    /// Decides who gets a task that starts.
    async fn plan(&self, task: &Task, r: &Request<'_>) -> Plan {
        if let Some(plan) = self.by_rule(last_task(r.messages).map_or("", |(_, t)| t)) {
            return plan;
        }
        if !task.of_user {
            let main = self.now().main().filter(|m| m.stays).and_then(|m| m.tier);
            if let Some(start) = main {
                return Plan { start, stays: true, label: None, why: "your rule for the task that it is part of".into() };
            }
        }
        let mut said = None;
        if let Some(b) = task.before {
            let stay = Plan { start: b.tier, stays: b.stays, label: b.label, why: String::new() };
            // What the one before did not get right goes to a stronger one, without asking anybody.
            if task.trouble.is_some() && !b.stays {
                return stay;
            }
            if b.stays {
                // Only what is clearly another task is free of the rule.
                let why = "your rule for the task before, since this one may go on with it".to_string();
                if task.trouble.is_some() {
                    return Plan { why, ..stay };
                }
                let answer = self.ask_label(r).await;
                if !matches!(answer, Ok((Said::Is(_), _))) {
                    return Plan { why, ..stay };
                }
                said = Some(answer);
            }
        }
        let (size, mut can, mut not) = (Size::of(r), vec![], vec![]);
        for (i, t) in self.tiers.iter().enumerate() {
            let messages = for_model(r.messages, &t.about);
            let blind = size.pictures > 0 && !t.about.sees;
            let why = match self.unfit(i, r, &size, true) {
                Some(why) => Some(why),
                None if blind => Some("it can't see pictures"),
                None if self.now().rests(&t.about.name) => Some("it failed a short time ago"),
                None if !self.may_see(&t.about.place, &t.about.name, &Request { messages: &messages, ..*r }, false) => {
                    Some("its service may not see this")
                }
                None => None,
            };
            match why {
                Some(why) => not.push(format!("{} is out, since {why}", t.about.name)),
                None => can.push(i),
            }
        }
        let plan = |start, label, why| Plan { start, stays: false, label, why };
        let (weakest, strongest) = match can[..] {
            // Whoever is left when it goes out, if anyone is.
            [] => return plan(self.tiers.len() - 1, None, format!("no model fits well: {}", not.join(", "))),
            [only] if self.tiers.len() == 1 => return plan(only, None, "there is no other model".into()),
            [only] => return plan(only, None, format!("only this one can take it: {}", not.join(", "))),
            [first, .., last] => (first, last),
        };
        let said = match said {
            Some(said) => said,
            None => self.ask_label(r).await,
        };
        let (label, start, mut why) = match said {
            Ok((Said::Is(label), by)) => {
                let enough = can.iter().find(|i| self.tiers[**i].about.up_to >= label.level);
                (label, *enough.unwrap_or(&strongest), format!("{by} calls it {label}"))
            }
            Ok((Said::Same, by)) if task.before.is_some() => {
                let (start, label) = task.before.map_or((strongest, None), |b| (b.tier, b.label));
                return plan(start, label, format!("{by} says that it goes on with the task before"));
            }
            Ok((_, by)) => return plan(strongest, None, format!("the strongest, since {by} was not sure")),
            Err(why) => return plan(strongest, None, format!("the strongest, since {why}")),
        };
        let Some(outcomes) = &self.options.outcomes else { return plan(start, Some(label), why) };
        // Whether such tasks go well enough with a model, and the numbers for it.
        let went = |i: usize| {
            let t = outcomes(&label.to_string(), self.name(i));
            let numbers = format!("{} of {} such tasks went wrong with {}", t.wrong, t.known, self.name(i));
            let well = u64::from(t.wrong) * 100 <= u64::from(t.known) * u64::from(self.options.most_wrong);
            (t.known >= ENOUGH).then_some((well, numbers))
        };
        let mut at = can.iter().position(|i| *i == start).unwrap_or(can.len() - 1);
        while let Some((false, numbers)) = went(can[at]).filter(|_| can[at] < strongest) {
            at += 1;
            why += &format!(", but {numbers}");
        }
        if can[at] == start {
            while let Some((true, numbers)) = (can[at] > weakest).then(|| went(can[at - 1])).flatten() {
                at -= 1;
                why += &format!(", and only {numbers}");
            }
        }
        plan(can[at], Some(label), why)
    }

    /// The label for the newest task, and who gave it. An error says why there is none.
    async fn ask_label(&self, r: &Request<'_>) -> Result<(Said, String), String> {
        let Some((by, limit)) = &self.options.labels else { return Err("no model sorts the tasks".into()) };
        let name = &by.about.name;
        if self.now().rests(name) {
            return Err(format!("{name} failed a short time ago"));
        }
        let messages = [Message::User(label::question(r.messages))];
        let request = Request { system: label::SYSTEM, tools: &[], messages: &messages, max_output: Some(label::OUTPUT) };
        let went = tokio::time::timeout(*limit, self.send(by, request, true, &mut |_: &str| {})).await;
        let failed = match went {
            Ok(Went::Answered(r)) => return Ok((label::read(&r.text), name.clone())),
            Ok(Went::MayNotSee) => return Err(format!("{name} may not see it")),
            Ok(Went::NoMoney(_)) => return Err(format!("nothing is left this month for {name}, which sorts the tasks")),
            Ok(Went::Failed(e)) => format!("{name} failed: {}", what(e.kind)),
            Err(_) => format!("{name} took too long"),
        };
        // Else each new task would wait for it.
        self.now().rest(name, REST);
        Err(failed)
    }

    /// The one way to a model. Asks whether its place may see the request, and takes the highest price before it goes out.
    async fn send(&self, to: &Tier, r: Request<'_>, for_label: bool, heard: &mut Heard<'_>) -> Went {
        let Tier { about, model } = to;
        let messages = for_model(r.messages, about);
        let most = r.max_output.map_or(about.max_output, |m| m.min(about.max_output));
        let r = Request { messages: &messages, max_output: Some(most), ..r };
        if !self.may_see(&about.place, &about.name, &r, for_label) {
            return Went::MayNotSee;
        }
        let mut reserved = None;
        if !about.price.is_free() {
            let price = about.price.highest(Size::of(&r).most_tokens(about), most.into());
            let (budget, name, place) = (self.budget.clone(), about.name.clone(), about.place.clone());
            let limit = budget.limit();
            let taken = blocking(move || budget.reserve(&name, &place, price)).await;
            let (warning, taken) = taken.unwrap_or_else(|why| (None, Err(No::Failed(why))));
            self.tell_count(Ok(warning));
            match taken {
                Ok(mut taken) => {
                    taken.sent();
                    reserved = Some(taken);
                }
                Err(No::Limit { price, left }) => {
                    return Went::NoMoney(format!("a request can cost {price}, and {left} are left of the {limit} for this month"));
                }
                Err(No::Failed(why)) => return Went::NoMoney(why),
            }
        }
        let mut said = false;
        let mut hear = |t: &str| {
            said |= !t.is_empty();
            heard(t);
        };
        let mut reply = match model.reply(r, &mut hear).await {
            Ok(reply) => reply,
            Err(e) => {
                // Else nobody knows what the service charges for it, and the highest price stays.
                let turned_away = matches!(e.kind, ErrorKind::Auth | ErrorKind::RateLimit | ErrorKind::Rejected) && !said;
                if let Some(taken) = reserved {
                    let free = turned_away && !about.charges_refused;
                    let work = move || if free { taken.free(); Ok(None) } else { taken.lost() };
                    self.tell_count(blocking(work).await.and_then(|r| r));
                }
                return Went::Failed(e);
            }
        };
        let u = reply.usage;
        // A service that does not count leaves zeros.
        let counted = u.input > 0 && (u.output > 0 || (reply.text.is_empty() && reply.calls.is_empty()));
        let (budget, of) = (self.budget.clone(), about.clone());
        let settled = blocking(move || match reserved {
            Some(taken) if counted => taken.settle(&of.price, u),
            Some(taken) => taken.lost(),
            None if counted => budget.count(&of.name, &of.place, u).map(|()| None),
            None => Ok(None),
        });
        self.tell_count(settled.await.and_then(|r| r));
        request::mark(&mut reply, &about.name);
        Went::Answered(Box::new(reply))
    }

    /// Makes sure that a model is chosen for a task, and lets a stronger one go on if there was trouble.
    async fn ready(&self, key: u64, r: &Request<'_>) -> Option<Task> {
        let task = self.now().task(key)?.clone();
        if task.tier.is_none() && self.now().pin.is_none() {
            let plan = self.plan(&task, r).await;
            let mut now = self.now();
            let t = now.task(key)?;
            // An agent with the same task can have been quicker.
            if t.tier.is_none() {
                (t.tier, t.stays, t.label, t.why, t.news) = (Some(plan.start), plan.stays, plan.label, plan.why, true);
            }
        }
        let mut now = self.now();
        let pinned = now.pin.is_some();
        now.look(key, r.messages);
        let t = now.task(key)?;
        if let (Some(at), false) = (t.tier, pinned) {
            if let Some(why) = t.trouble.take().filter(|_| !t.stays) {
                let next = (at + 1).min(self.tiers.len() - 1);
                let name = self.name(at);
                t.why = match next == at {
                    true => format!("{why}, but no model is stronger than {name}"),
                    false => format!("it goes on from {name}, since {why}"),
                };
                (t.tier, t.news, t.failed_checks) = (Some(next), true, 0);
                t.last = t.last.or(Some(at));
            }
        }
        Some(t.clone())
    }

    /// Writes down who got a request, if that is news.
    async fn note(&self, of: &Of, tier: usize, label: Option<Label>, mut why: String, passed: &[String]) {
        let (task, before) = {
            let mut now = self.now();
            match of {
                Of::Side if now.side == Some(tier) => return,
                Of::Beside(key) if now.task(*key).is_some_and(|t| t.last == Some(tier)) => return,
                Of::Side | Of::Beside(_) => (For::Side, now.side.replace(tier)),
                Of::Task(key) => {
                    let Some(t) = now.task(*key) else { return };
                    if t.last == Some(tier) && !t.news {
                        return;
                    }
                    t.news = false;
                    let before = t.last.replace(tier).or(t.before.map(|b| b.tier)).filter(|b| *b != tier);
                    (if t.of_user { For::User } else { For::SubAgent }, before)
                }
            }
        };
        if !passed.is_empty() {
            why = [why, passed.join(", ")].into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(". But ");
        }
        let choice = self.choice(task, tier, label, before, why);
        self.tell(&choice.to_string(), json!({ "choice": choice }));
        {
            let mut now = self.now();
            now.choices.push_back(choice.clone());
            if now.choices.len() > CHOICES {
                now.choices.pop_front();
            }
        }
        let budget = self.budget.clone();
        if let Err(why) = blocking(move || budget.note(&choice)).await.and_then(|r| r) {
            self.tell(&format!("The choice of a model was not written down. {why}"), json!({"budget": "error"}));
        }
    }

    async fn route(&self, r: Request<'_>, heard: &mut Heard<'_>) -> Result<Reply, ModelError> {
        let of = self.find(&r);
        let task = match of {
            Of::Task(key) => self.ready(key, &r).await,
            Of::Side | Of::Beside(_) => None,
        };
        let strongest = self.tiers.len() - 1;
        let size = Size::of(&r);
        let (start, stays, why, label, is_main, order) = {
            let now = self.now();
            // Whoever has a task also sums it up: it knows the conversation already, and that costs the least.
            let main = match of {
                Of::Beside(key) => now.tasks.iter().find(|t| t.key == key),
                _ => now.main(),
            };
            let (mut start, mut stays, mut why, label) = match &task {
                Some(t) => (t.tier.unwrap_or(strongest), t.stays, t.why.clone(), t.label),
                None => match main.and_then(|t| t.last.or(t.tier).map(|at| (at, t.stays)).or(t.before.map(|b| (b.tier, b.stays)))) {
                    Some((at, stays)) => (at, stays, "it goes where the task is".into(), None),
                    None => (strongest, false, "the strongest, since there is no task yet".into(), None),
                },
            };
            if let Some(pin) = now.pin {
                (start, stays, why) = (pin, true, "you chose it for everything".into());
            }
            let is_main = match &task {
                Some(t) => Some(t.key) == now.main,
                None => matches!(of, Of::Beside(_)) && main.is_some_and(|t| t.of_user),
            };
            // The stronger ones first. One that can't see the pictures, or that just failed, is better than none.
            let mut order: Vec<_> = if stays { vec![start] } else { (start..=strongest).chain((0..start).rev()).collect() };
            order.sort_by_key(|i| {
                let about = &self.tiers[*i].about;
                (now.rests(&about.name), size.pictures > 0 && !about.sees)
            });
            (start, stays, why, label, is_main, order)
        };
        // Set by the hook for the user's task alone, so that a sub-agent does not change when the main agent sums up.
        let hold = |window| {
            if is_main {
                self.now().window = Some(window);
            }
        };
        let (mut passed, mut failed, mut too_long, mut no_money) = (vec![], None::<ModelError>, None, None);
        for (n, i) in order.iter().copied().enumerate() {
            let tier = &self.tiers[i];
            let name = &tier.about.name;
            // Asked again when it goes out. Here it only tells one that is too small from one that may not see it.
            let messages = for_model(r.messages, &tier.about);
            if !self.may_see(&tier.about.place, name, &Request { messages: &messages, ..r }, false) {
                passed.push(format!("{name} may not see this, since it is at {}", tier.about.place));
                continue;
            }
            if let Some(why) = self.unfit(i, &r, &size, false) {
                passed.push(format!("{name} is out, since {why}"));
                if !size.fits(&tier.about, false) {
                    too_long = too_long.max(Some(tier.about.window));
                }
                continue;
            }
            let mut said = false;
            let mut hear = |t: &str| {
                said |= !t.is_empty();
                heard(t);
            };
            let started = Instant::now();
            let went = self.send(tier, r, false, &mut hear).await;
            let e = match went {
                Went::Answered(reply) => {
                    {
                        let mut now = self.now();
                        now.failed.remove(name);
                        now.behind = Some(tier.model.behind());
                        // It keeps the task, unless a weaker one only stands in.
                        if let Some(t) = task.as_ref().and_then(|t| now.task(t.key)).filter(|_| !stays && i > start) {
                            (t.tier, t.why) = (Some(i), format!("{}. {}", t.why, passed.join(", ")));
                        }
                    }
                    if task.is_some() {
                        hold(tier.about.window);
                    }
                    self.note(&of, i, label, why, &passed).await;
                    self.save();
                    return Ok(*reply);
                }
                Went::MayNotSee => {
                    passed.push(format!("{name} may not see this, since it is at {}", tier.about.place));
                    continue;
                }
                Went::NoMoney(why) => {
                    passed.push(format!("{name} is out, since {why}"));
                    no_money.get_or_insert(why);
                    continue;
                }
                Went::Failed(e) => e,
            };
            // The agent has a way out of these itself: it leaves the pictures out, or sums up.
            if is_about_the_request(&e, size.pictures > 0) {
                return Err(e);
            }
            let others = n + 1 < order.len();
            let rest = e.retry_after.unwrap_or_default();
            {
                let mut now = self.now();
                let f = now.failed.entry(name.clone()).or_default();
                // Requests that ran at the same time and failed together failed once.
                if f.at.is_none_or(|at| started > at) {
                    (f.times, f.at) = (f.times + 1, Some(Instant::now()));
                }
                // It may pass, and the agent asks again.
                if e.may_pass() && f.times < FAILURES && rest <= PATIENCE {
                    return Err(e);
                }
                // What a service does not take from one conversation it may take from another.
                if e.kind != ErrorKind::Rejected || said {
                    now.rest(name, rest.max(REST));
                }
            }
            if said && others {
                // Whoever hears the reply has to be told that it begins anew.
                let text = format!("{e}. Another model goes on");
                return Err(ModelError { retry_after: Some(Duration::ZERO), ..ModelError::new(ErrorKind::Connection, text) });
            }
            passed.push(format!("{name} failed: {}", what(e.kind)));
            // The agent can shorten what was rejected, so that counts more than what came of the others.
            if failed.as_ref().is_none_or(|f| f.kind != ErrorKind::Rejected) {
                failed = Some(e);
            }
        }
        self.save();
        if let Some(e) = failed {
            return Err(e);
        }
        let all = passed.join(", ");
        if let Some(window) = too_long {
            hold(window);
            // The agent sums up when it hears this.
            return Err(ModelError::new(ErrorKind::Rejected, format!("The conversation is too long for the model's context: {all}.")));
        }
        if let Some(why) = no_money {
            self.tell(&format!("No request that costs money goes out: {why}."), json!({"budget": "limit"}));
            // So nobody asks again and again.
            let wait = Some(self.budget.next_month());
            let text = format!("No model can go on, and nothing was sent: {all}. A higher limit or another model has to be chosen by the user.");
            return Err(ModelError { retry_after: wait, ..ModelError::new(ErrorKind::RateLimit, text) });
        }
        Err(ModelError::new(ErrorKind::Auth, format!("No model can go on, and nothing was sent: {all}.")))
    }
}

/// Whether a service says that the conversation is too long or that its model can't see pictures. Only one that rejected the request
/// says something about its length: a server that answers too late also speaks of a context that was exceeded.
fn is_about_the_request(e: &ModelError, pictures: bool) -> bool {
    let m = e.message.to_lowercase();
    let is = |words: &[&str]| words.iter().all(|w| m.contains(w));
    if e.kind != ErrorKind::Auth && pictures && [&["image input"][..], &["support image"], &["not a multimodal model"]].into_iter().any(is) {
        return true;
    }
    let late = ["deadline", "took too long", "timed out", "timeout"].into_iter().any(|w| m.contains(w));
    e.kind == ErrorKind::Rejected
        && !late
        && [&["too long"][..], &["too large"], &["context", "length"], &["context", "exceed"], &["context", "size"], &["context", "window"],
            &["maximum", "tokens"]].into_iter().any(is)
}

/// For the list of choices, which holds nothing that a service wrote.
fn what(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Auth => "its service did not accept the account",
        ErrorKind::RateLimit => "its service wants fewer requests",
        ErrorKind::Rejected => "its service did not take the request",
        ErrorKind::Connection => "it could not be reached",
        ErrorKind::Service => "its service had an error",
    }
}

/// Runs work with files on a thread for that.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(work).await.map_err(|e| format!("The work with the files of the budget failed: {e}."))
}

impl Model for Router {
    fn name(&self) -> &str {
        "router"
    }

    fn behind(&self) -> String {
        self.0.now().behind.clone().unwrap_or_else(|| "router".into())
    }

    /// What the one holds that has the user's task. Before that, what the smallest holds, since the system prompt has to fit
    /// into each.
    fn window(&self) -> Option<u64> {
        self.0.now().window.or(self.tiers().map(|a| a.window).min())
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(self.0.route(r, heard))
    }
}

impl Plugin for Router {
    fn name(&self) -> &str {
        "router"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let project = to.settings().project().to_path_buf();
        let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.into());
        if real(self.0.budget.folder()).starts_with(real(&project)) {
            return Err(invalid("The folder of the budget must not lie in the project.".into()));
        }
        let mut around = self.0.around.lock().unwrap_or_else(PoisonError::into_inner);
        if around.is_some() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "A `Router` is for one session. Make a new one for each."));
        }
        // An agent that could change the count could spend what it likes.
        to.guard(self.0.budget.folder());
        let state = to.state();
        // One of an earlier version, or for other models, says nothing.
        if let Some(saved) = state.get().and_then(|v| serde_json::from_value::<Saved>(v).ok()) {
            if saved.tiers.iter().eq(self.tiers().map(|a| &a.name)) {
                let mut now = self.0.now();
                let there = |i: &Option<usize>| i.is_none_or(|i| i < self.0.tiers.len());
                (now.tasks, now.main) = (saved.tasks, saved.main);
                now.tasks.retain(|t| there(&t.tier) && there(&t.last) && there(&t.before.map(|b| b.tier)));
                now.pin = now.pin.or(saved.pin.filter(|p| *p < self.0.tiers.len()));
                now.window = now.main().and_then(|t| t.last.or(t.tier)).map(|i| self.0.tiers[i].about.window);
            }
        }
        *around = Some(Arc::new(Around { project, session: to.session().into(), events: to.events(), state }));
        to.hooks(Watch(self.0.clone()));
        Ok(())
    }
}

/// Hears of the user's messages and of calls, and has the conversation summed up before a stronger model goes on. It says nothing itself.
struct Watch(Arc<Inner>);

impl Hooks for Watch {
    fn user_message<'a>(&'a self, m: &'a Told<'a>) -> BoxFuture<'a, Then> {
        let corrects = self.0.options.corrects.as_ref().is_some_and(|is| is(m.text));
        let mut task = Task::new(m.text, true);
        // Here already, so that it is known even if the user has chosen a model for everything meanwhile.
        if let Some(plan) = self.0.by_rule(m.text) {
            (task.tier, task.stays, task.why) = (Some(plan.start), plan.stays, plan.why);
        }
        {
            let mut now = self.0.now();
            if let Some(old) = now.main() {
                task.before = old.tier.map(|tier| Before { tier, label: old.label, stays: old.stays }).or(old.before);
                // What was wrong before is what this message is about, or the user says how to go on.
                let corrected = corrects && now.pin.is_none();
                task.trouble = old.trouble.clone().or(corrected.then(|| Sign::Corrected.text()));
            }
            now.main = Some(task.key);
            now.add(task);
        }
        self.0.save();
        Box::pin(async { Then::GoOn })
    }

    fn sums_up(&self, next: &Next) -> bool {
        self.0.moves(next.messages)
    }

    fn after_call<'a>(&'a self, c: &'a Called<'a>) -> BoxFuture<'a, Then> {
        // Before the lock, since it is the program's code.
        let passed = self.0.options.checks.as_ref().filter(|_| c.ran && c.agent.name.is_none()).and_then(|of| of(c));
        let mut now = self.0.now();
        if !c.ran {
            now.refused.push_back(request::call(c.tool, c.input));
            if now.refused.len() > REFUSED {
                now.refused.pop_front();
            }
            return Box::pin(async { Then::GoOn });
        }
        // Whatever goes wrong with a model that the user chose says nothing about the others.
        let main = now.main.filter(|_| now.pin.is_none());
        if let (Some(passed), Some(t)) = (passed, main.and_then(|key| now.task(key))) {
            t.failed_checks = if passed { 0 } else { t.failed_checks + 1 };
            if t.failed_checks >= CHECKS {
                t.trouble.get_or_insert(Sign::FailedChecks.text());
            }
        }
        Box::pin(async { Then::GoOn })
    }
}
