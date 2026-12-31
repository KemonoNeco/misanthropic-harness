//! Who works on the goals of the user: which models plan, work and judge, how many at once, who takes over when one fails, and whether the workers have
//! containers. The user says it in one file, which is the same for each program. Without it, the model of the program does all, as one worker.
//!
//! ```json
//! {
//!   "models": {
//!     "small": { "model": "qwen3-8b", "url": "http://127.0.0.1:8080/v1", "window": 32000 },
//!     "strong": { "model": "big-1", "url": "https://api.example.com/v1", "key_env": "EXAMPLE_KEY", "window": 200000,
//!                 "dollars": { "input": 3, "cached": 0.3, "output": 15 } }
//!   },
//!   "workers": ["own", "small", ["strong", "small"]],
//!   "manager": "strong",
//!   "at_once": 3,
//!   "local_at_once": 2,
//!   "containers": { "image": "alpine:3" }
//! }
//! ```
//!
//! - `own` is the model of the program, which can have others, such as `cloud`. A list is an order: the next one takes over when one can't be asked.
//! - `manager` plans and looks at each result before it counts. `planner` only plans. `judge` says whether a goal is reached.
//! - `containers` can have `"network": true`, for the workers of all goals. Else the user turns it on for one goal, with its part `network`.
//! - **A model elsewhere** costs money, unless the user counts its computer as theirs, and then needs its price and a limit for the goal. Its service
//!   has to be cleared for the project, and gets nothing from another folder that isn't.
//! - **It allows nothing**: calls ask as ever.

use misan_harness::local::{is_cloud_name, on_this_computer, LocalOnly};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::Model;
use misan_harness::plugin::Plugin;
use misan_harness::session::Config;
use misan_harness::settings::display;
use misan_harness::tools::browser;
use misan_plugin_budget::{Budget, Paid, Price};
use misan_plugin_clearance::Clearance;
use misan_plugin_containers::{instead, Containers, RUN, TOOLS};
use misan_plugin_goals::{Crew, Equips, Hand, House, Inside, Limited, Make, Money, Others, Prepare, Prepared, Shows, TaskId};
use misan_plugin_keep::Keep;
use misan_plugin_security::Tests;
use misan_plugin_scripts::{Scripts, Turns};
use misan_plugin_terminal::Terminals;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// The usual name of the file.
pub const FILE: &str = "crew.json";
const OWN: &str = "own";
/// More would only be a mistake in the file.
const MOST: usize = 64;

/// What the user set.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Setup {
    models: BTreeMap<String, Choice>,
    workers: Vec<Names>,
    planner: Option<Names>,
    manager: Option<Names>,
    judge: Option<Names>,
    at_once: Option<usize>,
    local_at_once: Option<usize>,
    containers: Option<Boxes>,
    /// The keys, by the variables that held them.
    #[serde(skip)]
    keys: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    model: String,
    /// Nothing for Claude through its own API.
    url: Option<String>,
    key_env: Option<String>,
    window: u64,
    max_output: Option<u32>,
    dollars: Option<Dollars>,
}

/// The most that a model replies at once if the user says nothing else.
const REPLY: u32 = 8_192;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dollars {
    input: f64,
    cached: Option<f64>,
    output: f64,
}

/// One, or several of which the next takes over when one fails.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum Names {
    One(String),
    Order(Vec<String>),
}

impl Names {
    fn all(&self) -> &[String] {
        match self {
            Names::One(name) => std::slice::from_ref(name),
            Names::Order(all) => all,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Boxes {
    image: String,
    #[serde(default)]
    network: bool,
}

/// The service that this model at this address belongs to, by the name under which it is cleared. Nothing if it is on this computer.
pub fn service(url: Option<&str>, model: &str) -> Option<String> {
    let Some(url) = url else { return Some("Anthropic".into()) };
    if on_this_computer(url) {
        // Ollama here passes such a one on to there.
        return is_cloud_name(model).then(|| "ollama.com".into());
    }
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    Some(rest.split(['/', '?', '#']).next().unwrap_or_default().rsplit('@').next().unwrap_or_default().to_lowercase())
}

/// Whether everybody would read the host out of it in the same way. Else a part of a password could be taken for that.
fn is_address(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://").or(url.strip_prefix("http://")) else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default().rsplit('@').next().unwrap_or_default();
    let (name, port) = match host.rfind(':').filter(|at| !host[*at..].contains(']')) {
        Some(at) => (&host[..at], Some(&host[at + 1..])),
        None => (host, None),
    };
    let is_name = !name.is_empty() && name.chars().all(|c| !c.is_whitespace() && !c.is_control() && !"\\%<>\"^`{|}".contains(c)) && (name.starts_with('[') || !name.contains(':'));
    is_name && port.is_none_or(|p| p.parse::<u16>().is_ok())
}

/// The same for a model that is there. One on this computer can still hand on what it gets, and says so.
pub fn service_of(model: &dyn Model, url: Option<&str>) -> Option<String> {
    let unnamed = || (!model.is_local()).then(|| model.address().unwrap_or_else(|| "its service".into()));
    // Without an address of the user it is Claude, or one that knows its own.
    if url.is_none() && model.is_local() { None } else { service(url, model.name()).or_else(unnamed) }
}

/// The service that the user means, however they write it. Two have a name, and all others are called by their host.
pub fn meant(name: &str) -> String {
    ["Anthropic", "OpenAI"].iter().find(|n| n.eq_ignore_ascii_case(name)).map_or(name.to_lowercase(), |n| n.to_string())
}

impl Choice {
    fn max_output(&self) -> u32 {
        self.max_output.unwrap_or(u32::try_from(self.window).map_or(REPLY, |w| w.min(REPLY)))
    }

    fn price(&self, name: &str) -> Result<Option<Price>, String> {
        let Some(d) = self.dollars else { return Ok(None) };
        let all = [d.input, d.cached.unwrap_or(d.input), d.output];
        if all.iter().any(|d| !d.is_finite() || !(0.0..10_000.0).contains(d)) {
            return Err(format!("the price of {name} makes no sense"));
        }
        // Claude's own API charges a quarter more for what goes into its cache, and a reply does not tell that apart here. Rounded up, so that
        // nothing costs more than it was thought to.
        let [input, cached, output] = [if self.url.is_none() { all[0] * 1.25 } else { all[0] }, all[1], all[2]].map(|d| (d * 1e6).ceil() as u64);
        Ok(Some(Price { input, cached, output }))
    }
}

impl Setup {
    /// Reads the file. `key` gives the value of a variable, and is asked once for each that the file names. A program takes them out of its own
    /// variables, since commands get those.
    pub fn read(file: &Path, key: &mut dyn FnMut(&str) -> Result<String, String>) -> Result<Setup, String> {
        let failed = |e: &dyn std::fmt::Display| format!("{} can't be used: {e}.", display(file));
        let bytes = std::fs::read(file).map_err(|e| failed(&e))?;
        let mut setup: Setup = serde_json::from_slice(&bytes).map_err(|e| {
            let text = e.to_string();
            // What stands in a wrong place can be a key, so only names of parts are repeated.
            match e.is_data() && !["unknown field", "missing field", "duplicate field"].iter().any(|t| text.starts_with(t)) {
                true => failed(&format!("something else belongs at line {}, column {}", e.line(), e.column())),
                false => failed(&text),
            }
        })?;
        setup.check().map_err(|e| failed(&e))?;
        for name in setup.models.values().filter_map(|m| m.key_env.clone()) {
            // Not repeated, since somebody may have put the key itself there.
            if name.is_empty() || name.contains(['=', '\0']) {
                return Err(failed(&"key_env has to be only the name of the variable that holds the key"));
            }
            if let std::collections::btree_map::Entry::Vacant(at) = setup.keys.entry(name) {
                let value = key(at.key()).map_err(|e| failed(&e))?;
                at.insert(value);
            }
        }
        Ok(setup)
    }

    /// What can be told without the program.
    fn check(&self) -> Result<(), String> {
        if self.manager.is_some() && self.planner.is_some() {
            return Err("it names a planner and a manager, but the manager is the one who plans".into());
        }
        let named = self.workers.iter().chain(&self.planner).chain(&self.manager).chain(&self.judge);
        if named.clone().any(|n| n.all().is_empty()) {
            return Err("an order of models needs at least one".into());
        }
        for (name, m) in &self.models {
            m.price(name)?;
            if m.url.as_deref().is_some_and(|u| !is_address(u)) {
                // Not repeated, since it can hold a password.
                return Err(format!("the url of {name} is no address such as https://api.example.com/v1"));
            }
            if name.is_empty() || name == OWN {
                return Err(format!("{name:?} can't be the name of a model"));
            }
            if m.max_output() == 0 || u64::from(m.max_output()) > m.window {
                return Err(format!("max_output of {name} must be between 1 and its window"));
            }
        }
        let range = |what: &str, n: Option<usize>| match n {
            Some(n) if !(1..=MOST).contains(&n) => Err(format!("{what} must be between 1 and {MOST}")),
            _ => Ok(()),
        };
        range("at_once", self.at_once)?;
        range("local_at_once", self.local_at_once)?;
        range("the number of workers", Some(self.workers.len().max(1)))
    }

    fn workers(&self) -> &[Names] {
        static OWN_ONE: std::sync::LazyLock<[Names; 1]> = std::sync::LazyLock::new(|| [Names::One(OWN.into())]);
        if self.workers.is_empty() { &*OWN_ONE } else { &self.workers }
    }

    /// Who plans.
    fn lead(&self) -> &Names {
        static OWN_ONE: std::sync::LazyLock<Names> = std::sync::LazyLock::new(|| Names::One(OWN.into()));
        self.manager.as_ref().or(self.planner.as_ref()).unwrap_or(&OWN_ONE)
    }

    /// The names of all that can be asked.
    fn used(&self) -> BTreeSet<&str> {
        [self.lead()].into_iter().chain(self.workers()).chain(&self.judge).flat_map(Names::all).map(String::as_str).collect()
    }

    /// How many models on this computer work at once, if the user said so.
    pub fn local_at_once(&self) -> Option<usize> {
        self.local_at_once
    }

    /// The variables that held keys, with these. A program keeps them from commands and out of what is saved.
    pub fn keys(&self) -> &BTreeMap<String, String> {
        &self.keys
    }
}

/// A model that a program brings along.
#[derive(Clone)]
pub struct Own {
    /// As the user knows it.
    pub name: String,
    pub model: Arc<dyn Model>,
    /// Nothing for one on this computer.
    pub service: Option<String>,
    /// Where its server is, as [`misan_plugin_engine::room`] asks it. Only needed for one on this computer.
    pub url: Option<String>,
    pub price: Option<Price>,
    /// How much it can hold and reply at most, if the program knows, so that no request costs more than was thought.
    pub sizes: Option<(u64, u32)>,
}

/// Makes a model of Claude: its name, how much it holds, and the key.
pub type Claude = Arc<dyn Fn(&str, u64, Option<&str>) -> Result<Arc<dyn Model>, String> + Send + Sync>;
type Around = Arc<dyn Fn(Arc<dyn Model>) -> Arc<dyn Model> + Send + Sync>;
type Clears = Box<dyn Fn(&str, &Path) -> String + Send + Sync>;

/// What the agents of goals have beside their own tools, as in a session of the program.
pub struct Gear {
    /// The tools that agents write and the servers that they propose, with what the user agreed to.
    pub keep: Option<Keep>,
    /// Whether this project may have those. One that holds their folder could bring some along.
    pub may_keep: Box<dyn Fn(&Path) -> bool + Send + Sync>,
    pub scripts: bool,
    pub terminals: bool,
    /// The folder of the browser, if the user turned that on. Each session has an empty profile there.
    pub browser: Option<PathBuf>,
}

impl Gear {
    /// For an agent that works on this computer itself: a worker of this goal, or with none another agent.
    fn joins(&self, c: &mut Config, keep: Option<&Keep>, worker_of: Option<i64>, may_have_tools: bool) -> Result<(), String> {
        if let Some(folder) = &self.browser {
            browser::add_passing(c, folder)?;
        }
        if self.terminals {
            c.plugins.push(Arc::new(Terminals));
        }
        if self.scripts {
            c.plugins.push(Arc::new(Scripts));
        }
        match keep {
            Some(keep) if may_have_tools => keep.joins_goal(c, worker_of),
            Some(keep) => keep.serves_goal(c, worker_of),
            None => {}
        }
        Ok(())
    }

    /// For a worker in a container: only what runs there, and so no servers, no browser and no terminals. Gives the names of the tools.
    fn joins_inside(&self, c: &mut Config, keep: Option<&Keep>, goal: i64, may_have_tools: bool) -> Vec<String> {
        let turns: Turns = Arc::new(instead);
        let mut names = vec![];
        if self.scripts {
            c.plugins.push(Arc::new(Scripts.turning(turns.clone())));
            names.push(misan_plugin_scripts::NAME.to_string());
        }
        if let Some(keep) = keep.filter(|_| may_have_tools) {
            names.extend(keep.joins_inside(c, goal, turns));
        }
        names
    }
}

/// What a program has for the work on goals.
pub struct Parts {
    pub setup: Setup,
    /// The model of the program, or why there is none.
    pub own: Result<Own, String>,
    /// Others that it has, by the names that they have in the file.
    pub others: BTreeMap<String, Own>,
    /// Makes the sessions of a project.
    pub make: Box<dyn Fn(&Path) -> Make + Send + Sync>,
    pub claude: Claude,
    /// Put around each model on this computer, such as to have other work wait meanwhile.
    pub around: Option<Around>,
    /// Which service may see what. Nothing if the user switched that off.
    pub clearance: Option<Clearance>,
    /// What the user types to clear this service for this folder.
    pub clears: Clears,
    pub local_only: Option<LocalOnly>,
    pub gear: Arc<Gear>,
    /// Gives a session what was learned in conversations, to read only. It only gets that if all services that work here are cleared for all of it.
    pub knows: Option<Joins>,
    /// Goals that are security tests. Nothing if nobody knows where the user keeps their list, and then no session of such a goal starts.
    pub tests: Option<Arc<Tests>>,
    /// Where costs are counted. It can wait for the database.
    pub budget: Box<dyn Fn() -> Result<Budget, String> + Send + Sync>,
    /// How the user sets another limit for the month.
    pub month: String,
    /// Shows the user something while they do something else.
    pub tell: Box<dyn Fn(&str) + Send + Sync>,
}

/// What the limit in money of a goal is called.
fn purpose(goal: TaskId) -> String {
    format!("goal {goal}")
}

fn dollars(limit: Limited) -> Option<misan_plugin_budget::Money> {
    match limit {
        Limited::To(micros) => Some(misan_plugin_budget::Money::micros(micros)),
        Limited::ByTheMonth => None,
    }
}

/// The limit of one goal, for one model with its price.
struct Purse {
    budget: Budget,
    goal: String,
    own: Own,
    price: Price,
}

impl Money for Purse {
    fn around(&self, model: Arc<dyn Model>) -> (Arc<dyn Model>, Option<Arc<dyn Plugin>>) {
        let service = self.own.service.as_deref().unwrap_or_default();
        let paid = Paid::new(&self.own.name, service, model, self.budget.clone(), self.price).for_purpose(&self.goal);
        let paid = Arc::new(self.own.sizes.iter().fold(paid, |p, (window, reply)| p.holds(*window).replies(*reply)));
        (paid.clone(), Some(paid))
    }
    fn is_used_up(&self) -> bool {
        // If it can't be read, no request goes out either, and each says why.
        self.budget.purpose(&self.goal).ok().flatten().is_some_and(|p| p.ran_out)
    }
    fn say(&self) -> String {
        self.budget.purpose(&self.goal).map_or_else(|e| e, |p| p.map_or("no limit was set".into(), |p| p.to_string()))
    }
}

/// Those who work on goals in one program, as the user set them up.
pub struct Rooms {
    parts: Parts,
    /// The containers that were found, so that it is looked once.
    found: Mutex<Option<Containers>>,
    /// What the user was told, so that they read it once.
    told: Mutex<BTreeSet<String>>,
}

/// Gives a session what its agent has beside its own tools.
pub type Joins = Arc<dyn Fn(&mut Config) -> Result<(), String> + Send + Sync>;

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl House for Rooms {
    fn may_pay(&self) -> Result<(), String> {
        (self.parts.budget)()?;
        for name in self.parts.setup.used() {
            let own = self.model(name)?;
            if self.costs(&own) {
                self.price(name, &own)?;
            }
        }
        Ok(())
    }

    fn allows_money(&self, goal: TaskId, limit: Limited) -> Result<(), String> {
        (self.parts.budget)()?.limit_for(&purpose(goal), dollars(limit))
    }

    fn money(&self, goal: TaskId) -> Option<String> {
        (self.parts.budget)().ok()?.purpose(&purpose(goal)).ok()?.map(|p| p.to_string())
    }

    fn out_of_month(&self, goal: TaskId) -> Option<String> {
        let month = (self.parts.budget)().ok()?.purpose(&purpose(goal)).ok()??.by_month?;
        Some(format!("The limit of the month is used up: {month}. It is for all goals together. {}", self.parts.month))
    }

    fn holds_money(&self, _: &Path, limit: Limited) -> Result<(String, Arc<dyn Money>), String> {
        // Only the one that plans is asked for a suggestion, and none takes over for it.
        let name = self.parts.setup.lead().all().first().map_or(OWN, String::as_str);
        let own = self.model(name)?;
        let (price, budget) = (self.price(name, &own)?, (self.parts.budget)()?);
        // Never used twice, or another suggestion would count for the goal too.
        let mut id = [0; 8];
        getrandom::fill(&mut id).map_err(|e| format!("No name for the limit could be made: {e}."))?;
        let held = format!("suggestion {:016x}", u64::from_be_bytes(id));
        budget.limit_for(&held, dollars(limit))?;
        Ok((held.clone(), Arc::new(Purse { budget, goal: held, own, price })))
    }

    fn moves_money(&self, held: &str, goal: TaskId, limit: Limited) -> Result<(), String> {
        (self.parts.budget)()?.moves(held, &purpose(goal), dollars(limit))
    }

    fn crew(&self, project: &Path, goal: Option<TaskId>) -> Result<Crew, String> {
        let setup = &self.parts.setup;
        let role = if setup.manager.is_some() { "the manager" } else { "the planner" };
        let gear = self.parts.gear.clone();
        let keep = gear.keep.clone().filter(|_| (gear.may_keep)(project));
        let may_have_tools = self.may_have_tools()?;
        // A test has its own tools, and its commands run in a container of its own, whose only way out is its list.
        let is_test = goal.zip(self.parts.tests.as_ref()).map_or(Ok(false), |(goal, tests)| tests.has(goal))?;
        // What one of them learned from it can go to all others. Who judges only gets what the work itself shows, and a test nothing at all.
        let knows = self.parts.knows.as_ref().filter(|_| may_have_tools && !is_test);
        // Only workers have what the user agreed to for the goal. All others ask, also the one that judges.
        let (of_all, kept) = (gear.clone(), keep.clone());
        let of_others: Joins = Arc::new(move |c| of_all.joins(c, kept.as_ref(), None, may_have_tools));
        let planner = self.hand(setup.lead(), role, goal, Some(&of_others), knows)?;
        let workers = setup.workers().iter().map(|w| self.hand(w, "the worker", goal, None, knows)).collect::<Result<Vec<_>, _>>()?;
        let judge = setup.judge.as_ref().map(|j| self.hand(j, "the judge", goal, Some(&of_others), None)).transpose()?;
        let mut crew = Crew { judge, manager: setup.manager.is_some(), ..Crew::new((self.parts.make)(project), planner, workers) };
        // Each of them gets what is in the project.
        if let Some(clearance) = &self.parts.clearance {
            for service in crew.models().filter_map(|h| h.service.as_ref()) {
                if let Some(f) = clearance.missing(service, project, false).map_err(|e| e.to_string())?.first() {
                    return Err(format!("{service} may not see what is in {}. This allows it: {}", display(f), (self.parts.clears)(service, f)));
                }
            }
        }
        let money = crew.models().find_map(|h| h.money.clone());
        crew.money = money;
        let equips: Equips = Arc::new(move |c, is_inside| match goal {
            Some(goal) if is_inside => Ok(gear.joins_inside(c, keep.as_ref(), goal.0, may_have_tools)),
            _ => gear.joins(c, keep.as_ref(), goal.map(|g| g.0), may_have_tools).map(|()| vec![]),
        });
        crew.equips = (!is_test).then_some(equips);
        crew.at_once = setup.at_once.unwrap_or(crew.workers.len());
        // With more at once than there are workers, some stand for several.
        let places = crew.at_once.max(crew.workers.len());
        let here = crew.workers.iter().cycle().take(places).filter(|h| h.local).count().min(crew.at_once);
        crew.local_at_once = match setup.local_at_once {
            Some(most) => most,
            // Nobody has to wait for another.
            None if here < 2 => 1,
            None => self.local_at_once(here)?,
        };
        if let Some(boxes) = setup.containers.as_ref().filter(|_| !is_test) {
            match self.containers(boxes) {
                Ok(found) => {
                    let pair = |network| -> (Arc<dyn Plugin>, Arc<dyn Plugin>) {
                        let room = found.room(&goal.map_or("goal".into(), purpose), network);
                        (Arc::new(room.clone()), Arc::new(room.only_commands()))
                    };
                    let (worker, checks) = pair(boxes.network);
                    crew.inside = Some(Inside { worker, checks, with_network: Some(pair(true)), tools: TOOLS.map(String::from).into(), run: RUN.into() });
                }
                Err(why) => {
                    self.tell_once(&format!("The workers have no containers, so their commands ask as they always do, and so do the commands that prove a goal. {why}"));
                    crew.no_containers = true;
                }
            }
        }
        Ok(crew)
    }

    fn begins(&self, goal: TaskId) {
        self.parts.gear.keep.iter().for_each(|k| k.begins(goal.0));
        // The list of a test is taken anew each time that the user says to go on.
        self.parts.tests.iter().for_each(|t| t.is_over(goal));
    }

    fn is_over(&self, goal: TaskId) {
        self.parts.gear.keep.iter().for_each(|k| k.is_over(goal.0));
        self.parts.tests.iter().for_each(|t| t.is_over(goal));
    }

    fn tell(&self, text: &str) {
        (self.parts.tell)(text);
    }
}

impl Rooms {
    pub fn new(parts: Parts) -> Rooms {
        if let Some(keep) = &parts.gear.keep {
            keep.has_goals();
            if parts.setup.containers.is_some() {
                keep.has_containers();
            }
        }
        Rooms { parts, found: Mutex::default(), told: Mutex::default() }
    }

    fn tell_once(&self, text: &str) {
        if locked(&self.told).insert(text.into()) {
            (self.parts.tell)(text);
        }
    }

    /// One of the models of the program or of the file.
    fn model(&self, name: &str) -> Result<Own, String> {
        let p = &self.parts;
        if name == OWN {
            return p.own.clone();
        }
        if let Some(own) = p.others.get(name) {
            if p.setup.models.contains_key(name) {
                return Err(format!("There are two models called {name}: one of the program and one in the file. Give the one in the file another name."));
            }
            return Ok(own.clone());
        }
        let Some(c) = p.setup.models.get(name) else {
            let all: Vec<_> = [OWN].into_iter().chain(p.others.keys().chain(p.setup.models.keys()).map(String::as_str)).collect();
            return Err(format!("There is no model called {name} for goals, only: {}.", all.join(", ")));
        };
        let key = c.key_env.as_ref().and_then(|k| p.setup.keys.get(k)).map(String::as_str);
        let model = match &c.url {
            None => (p.claude)(&c.model, c.window, key).map_err(|e| format!("The model {name}: {e}"))?,
            Some(url) => {
                let model = Http::new(Api::ChatCompletions, url, &c.model).window(c.window);
                Arc::new(if let Some(key) = key { model.key(key) } else { model })
            }
        };
        let service = service_of(model.as_ref(), c.url.as_deref());
        let around = p.around.as_ref().filter(|_| model.is_local());
        let model = around.map_or(model.clone(), |a| a(model.clone()));
        Ok(Own { name: name.into(), model, service, url: c.url.clone(), price: c.price(name)?, sizes: Some((c.window, c.max_output())) })
    }

    /// Whether agents of goals may have the tools that agents wrote. What was learned in a folder could stand in one, so all services have to be cleared
    /// for that, also those that only take over.
    fn may_have_tools(&self) -> Result<bool, String> {
        let Some(clearance) = &self.parts.clearance else { return Ok(true) };
        for name in self.parts.setup.used() {
            if let Some(service) = self.model(name)?.service {
                if !clearance.withheld(&service).map_err(|e| e.to_string())?.is_empty() {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn hand(&self, names: &Names, role: &str, goal: Option<TaskId>, gear: Option<&Joins>, knows: Option<&Joins>) -> Result<Hand, String> {
        let mut all = names.all().iter().map(|n| self.one(n, role, goal, gear, knows)).collect::<Result<Vec<_>, _>>()?;
        let mut first = all.remove(0);
        first.then = all;
        Ok(first)
    }

    fn one(&self, name: &str, role: &str, goal: Option<TaskId>, gear: Option<&Joins>, knows: Option<&Joins>) -> Result<Hand, String> {
        let mut own = self.model(name)?;
        if own.service.is_none() {
            // What counts as here costs nothing and gets all, so it is held to being here, such as a server that hands on some of its models.
            own.model = LocalOnly::default().model(own.model);
        }
        let paid = self.costs(&own);
        let money = goal.filter(|_| paid).map(|g| self.purse(name, &own, g)).transpose()?.flatten();
        let prepare = prepare(self.parts.clearance.clone(), own.service.clone(), gear.cloned(), knows.cloned());
        // On top of all else, for each hand, so that a test has its rules and tools and no others.
        let prepare = match (goal, &self.parts.tests) {
            (Some(goal), Some(tests)) => tests.around(goal, prepare),
            _ => prepare,
        };
        Ok(Hand { local: own.service.is_none(), service: own.service, paid, price: own.price.map(|p| [p.input, p.cached, p.output]), money, prepare, ..Hand::local(&format!("{} as {role}", own.name), own.model) })
    }

    /// Nobody knows what a service asks for a request. One on a computer that the user counts as theirs costs nothing.
    fn costs(&self, own: &Own) -> bool {
        own.service.is_some() && self.parts.local_only.as_ref().is_none_or(|l| l.may_ask(own.model.as_ref()).is_err())
    }

    fn price(&self, name: &str, own: &Own) -> Result<Price, String> {
        own.price.ok_or_else(|| match name {
            OWN => "Say with --price what a million of its tokens cost in dollars, such as --price 0.28,0.03,0.42.".into(),
            _ => format!("Say what a million tokens of {name} cost in dollars, such as \"dollars\": {{\"input\": 0.28, \"cached\": 0.03, \"output\": 0.42}}."),
        })
    }

    /// The limit of the goal around this model. Without one, nothing goes out, and the user hears how to set it.
    fn purse(&self, name: &str, own: &Own, goal: TaskId) -> Result<Option<Arc<dyn Money>>, String> {
        let failed = |why| format!("{} costs money. {why}", own.name);
        let price = self.price(name, own).map_err(failed)?;
        let budget = (self.parts.budget)().map_err(failed)?;
        let has_limit = budget.purpose(&purpose(goal))?.is_some();
        Ok(has_limit.then(|| Arc::new(Purse { budget, goal: purpose(goal), own: own.clone(), price }) as _))
    }

    /// How many models here work at once if the user didn't say: what their server keeps room for, or else one. So many workers would like to.
    fn local_at_once(&self, here: usize) -> Result<usize, String> {
        let mut least: Option<usize> = None;
        let mut asked = BTreeSet::new();
        for name in self.parts.setup.used() {
            let own = self.model(name)?;
            let Some(url) = own.url.filter(|_| own.service.is_none()) else { continue };
            // What isn't known counts as one conversation of the size that the server gives each.
            let window = own.sizes.map_or(1, |(window, _)| window);
            if asked.insert((url.clone(), window)) {
                let room = tokio::runtime::Handle::current().block_on(misan_plugin_engine::room::at_once(&url, window)).unwrap_or(1);
                // With several servers, the one with the least room counts for all, since they share the card.
                least = Some(least.map_or(room, |l| l.min(room)));
            }
        }
        let most = least.unwrap_or(1).clamp(1, MOST);
        if most < here {
            self.tell_once(&format!("{here} workers use models on this computer, and {most} at a time can: more is not known to fit. \"local_at_once\" in the file sets \
                                     another number."));
        }
        Ok(most)
    }

    fn containers(&self, boxes: &Boxes) -> Result<Containers, String> {
        let mut found = locked(&self.found);
        if found.is_none() {
            *found = Some(tokio::runtime::Handle::current().block_on(Containers::find(&boxes.image))?);
        }
        Ok(found.clone().expect("it was just put there"))
    }
}

/// The guards of a session: which service may see what it reads and hears of.
fn prepare(clearance: Option<Clearance>, service: Option<String>, gear: Option<Joins>, knows: Option<Joins>) -> Prepare {
    Arc::new(move |mut config, _| {
        let Some(clearance) = clearance.clone() else {
            gear.iter().chain(&knows).try_for_each(|g| g(&mut config))?;
            return Ok(Prepared { config, shows: None, knows: vec![], others: None });
        };
        // Conversations can have read elsewhere since the work began. Then this session goes without.
        let failed = |e: std::io::Error| e.to_string();
        let is_open = service.as_ref().map_or(Ok(true), |s| clearance.withheld(s).map(|w| w.is_empty())).map_err(failed)?;
        let knows = knows.as_ref().filter(|_| is_open);
        let from = if knows.is_some() { clearance.read().map_err(failed)?.into_iter().collect() } else { vec![] };
        knows.iter().try_for_each(|k| k(&mut config))?;
        let session = clearance.session(knows.is_some());
        let at = service.clone();
        let mut config = session.guards(config, |_| at.clone());
        gear.iter().try_for_each(|g| g(&mut config))?;
        let (of, at) = (session.clone(), service.clone());
        let shows: Shows = Arc::new(move |folders: &[PathBuf]| of.hands(at.as_deref(), folders));
        let (around, may) = (session.clone(), session);
        let others = Others { around: Arc::new(move |m, s| around.main_model(m, s)), may_see: Arc::new(move |s| may.may_see(s)) };
        Ok(Prepared { config, shows: Some(shows), knows: from, others: Some(others) })
    })
}
