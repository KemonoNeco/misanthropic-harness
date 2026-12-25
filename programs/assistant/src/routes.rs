//! Several models instead of one, with a limit on what they cost in a month. The user sets them in `models.json` in the home:
//!
//! ```json
//! {
//!   "dollars_a_month": 50,
//!   "models": [
//!     { "name": "local", "model": "qwen", "url": "http://127.0.0.1:8080/v1", "window": 65536, "up_to": "medium" },
//!     { "name": "flagship", "model": "claude-opus-5-6", "window": 200000, "up_to": "hard", "sees": true,
//!       "dollars": { "input": 5, "cached": 0.5, "output": 25 } }
//!   ],
//!   "sorts": { "name": "small", "model": "qwen-4b", "url": "http://127.0.0.1:8081/v1", "window": 8192, "up_to": "easy" },
//!   "rules": [{ "tier": "local", "words": ["tax"] }]
//! }
//! ```
//!
//! The weakest comes first. `sorts` says how hard a task is; without it, the strongest gets each task that no rule decides.
//! `dollars` is the price of a million tokens. The model that was chosen with the options still goes over conversations later.

use crate::train::{Held, Watch};
use crate::Choices;
use misan_harness::model::Model;
use misan_plugin_clearance::Session;
use misan_plugin_outcomes::log::{Log, Task, Turned};
use misan_plugin_outcomes::{commands, words};
use misan_plugin_router::{choice, About, Budget, For, Level, Money, Options, Place, Price, Router, Rule, Tally, Tier};
use serde::Deserialize;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const FILE: &str = "models.json";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default = "fifty")]
    dollars_a_month: u64,
    models: Vec<Entry>,
    #[serde(default)]
    sorts: Option<Entry>,
    #[serde(default)]
    rules: Vec<Rule>,
}

fn fifty() -> u64 {
    50
}

fn yes() -> bool {
    true
}

fn reply() -> u32 {
    8_192
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    model: String,
    /// As in [`Choices`]: nothing for Claude through its own API.
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    key_env: Option<String>,
    window: u64,
    #[serde(default = "reply")]
    max_output: u32,
    up_to: Level,
    #[serde(default)]
    sees: bool,
    #[serde(default = "yes")]
    tools: bool,
    #[serde(default)]
    dollars: Option<Dollars>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dollars {
    input: f64,
    cached: Option<f64>,
    output: f64,
}

/// The models to choose from.
pub struct Routes {
    limit: Money,
    models: Vec<Tier>,
    sorts: Option<Tier>,
    rules: Vec<Rule>,
    /// Where each one is, by its name.
    urls: HashMap<String, Option<String>>,
    pub(crate) keys: Vec<(String, String)>,
}

impl Entry {
    fn tier(self, keys: &mut Vec<(String, String)>, key: &mut dyn FnMut(&str) -> Result<String, String>) -> Result<Tier, String> {
        let choices = Choices { model: Some(self.model), url: self.url, window: Some(self.window), ..Choices::default() };
        let place = choices.service().map_or(Place::Here, Place::Service);
        let price = match (&self.dollars, &place) {
            (Some(d), _) => {
                let all = [d.input, d.cached.unwrap_or(d.input), d.output];
                if all.iter().any(|d| !d.is_finite() || !(0.0..10_000.0).contains(d)) {
                    return Err(format!("The price of {} makes no sense.", self.name));
                }
                // Rounded up, so that nothing costs more than it was thought to.
                let [input, cached, output] = all.map(|d| (d * 1e6).ceil() as u64);
                Price { input, cached, output }
            }
            (None, Place::Here) => Price::default(),
            // Else it would be free, and the limit would not hold.
            (None, Place::Service(s)) => return Err(format!("Say in {FILE} what {} costs at {s}, with \"dollars\".", self.name)),
        };
        let given = match &self.key_env {
            Some(name) => match keys.iter().find(|(n, _)| n == name) {
                Some((_, k)) => Some(k.clone()),
                None => {
                    let k = key(name)?;
                    keys.push((name.clone(), k.clone()));
                    Some(k)
                }
            },
            None => None,
        };
        let about = About { sees: self.sees, tools: self.tools, ..About::new(&self.name, place, self.window, self.max_output, self.up_to).price(price) };
        Ok(Tier::new(about, choices.model(None, given.as_deref())?))
    }
}

impl Routes {
    /// Reads what the user set, or nothing if they set none. `key` gives the value of a variable.
    pub fn read(home: &Path, mut key: impl FnMut(&str) -> Result<String, String>) -> Result<Option<Routes>, String> {
        let Some(file) = file(home)? else { return Ok(None) };
        let mut keys = vec![];
        let urls = file.models.iter().chain(&file.sorts).map(|e| (e.name.clone(), e.url.clone())).collect();
        let models = file.models.into_iter().map(|e| e.tier(&mut keys, &mut key)).collect::<Result<_, _>>()?;
        let sorts = file.sorts.map(|e| e.tier(&mut keys, &mut key)).transpose()?;
        Ok(Some(Routes { limit: Money::dollars(file.dollars_a_month), models, sorts, rules: file.rules, urls, keys }))
    }

    /// The variables with keys that it uses.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.keys.iter().map(|(n, _)| n.as_str())
    }

    /// Puts other models in the place of these, by their names. For tests.
    #[doc(hidden)]
    pub fn with(mut self, of: impl Fn(&str) -> Arc<dyn Model>) -> Routes {
        self.models.iter_mut().chain(&mut self.sorts).for_each(|t| t.model = of(&t.about.name));
        self
    }

    /// Keeps requests from the one that the training is at work with.
    pub(crate) fn held(mut self, training: &Arc<OnceLock<Watch>>) -> Routes {
        for t in self.models.iter_mut().chain(&mut self.sorts) {
            let url = self.urls.get(&t.about.name).cloned().flatten();
            t.model = Arc::new(Held { model: t.model.clone(), url, training: training.clone() });
        }
        self
    }

    /// The service that a session can't do without. None if a model on this computer can go on with what others may not see.
    pub(crate) fn service(&self) -> Option<String> {
        if self.models.iter().any(|t| t.about.place == Place::Here) {
            return None;
        }
        self.models.last().and_then(|t| match &t.about.place {
            Place::Service(s) => Some(s.clone()),
            Place::Here => None,
        })
    }

    /// The router for one session. What a service may see is asked of `session`, and each model is behind that too.
    pub(crate) fn router(&self, home: &Path, utc_offset: i32, session: Option<&Session>) -> io::Result<Router> {
        let budget = budget(home, self.limit, utc_offset)?;
        let behind = |t: &Tier| match (session, &t.about.place) {
            (Some(s), Place::Service(name)) => Tier::new(t.about.clone(), s.model(t.model.clone(), Some(name))),
            _ => t.clone(),
        };
        let known = tallies(home, &budget, utc_offset);
        let mut options = Options::default()
            .rules(self.rules.clone())
            .outcomes(move |label, tier| known.get(&(label.to_string(), tier.to_string())).copied().unwrap_or_default())
            .corrects(|text| words::guess(&[], text).is_against())
            .checks(|c| {
                let command = c.input.get("command")?.as_str()?;
                commands::check(command)?;
                commands::passed(command, c.output, c.error)
            });
        if let Some(t) = &self.sorts {
            options = options.labels(behind(t), Duration::from_secs(20));
        }
        let session = session.cloned();
        options = options.may_see(move |asked| match (asked.to, &session) {
            (Place::Here, _) => true,
            (Place::Service(name), Some(s)) => s.may_see(name),
            // The user switched clearance off.
            (Place::Service(_), None) => true,
        });
        Router::new(self.models.iter().map(behind).collect(), budget, options)
    }
}

/// The models that are on no computer of the user's, each with its service.
pub(crate) fn hosted(home: &Path) -> Result<HashMap<String, String>, String> {
    let all = file(home)?.into_iter().flat_map(|f| f.models.into_iter().chain(f.sorts));
    let service = |e: &Entry| Choices { url: e.url.clone(), ..Choices::default() }.service();
    Ok(all.filter_map(|e| Some((e.model.clone(), service(&e)?))).collect())
}

fn file(home: &Path) -> Result<Option<File>, String> {
    let failed = |e: &dyn std::fmt::Display| format!("{FILE} can't be read: {e}");
    match std::fs::read(home.join(FILE)) {
        Ok(t) => serde_json::from_slice(&t).map(Some).map_err(|e| failed(&e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(&e)),
    }
}

fn budget(home: &Path, limit: Money, utc_offset: i32) -> io::Result<Budget> {
    Budget::open(&home.join("budget"), limit, utc_offset)
}

/// How tasks went before, by their label and model. The log of outcomes knows how, and the router's list knows the label. They
/// belong together if the choice was made between the start of the task and that of the next one.
fn tallies(home: &Path, budget: &Budget, utc_offset: i32) -> HashMap<(String, String), Tally> {
    let mut all: HashMap<_, Tally> = HashMap::new();
    let (Ok(choices), Ok(log)) = (choice::all(budget), Log::open(&home.join("outcomes"))) else { return all };
    for s in log.all().unwrap_or_default() {
        let tasks: Vec<_> = s.tasks.values().collect();
        for (i, task) in tasks.iter().enumerate() {
            // The list only knows the minute. Of two tasks in one, nobody can tell which it was.
            let minute = |t: &Task| t.at / 60_000;
            let (now, before) = (minute(task), i.checked_sub(1).map(|i| minute(tasks[i])));
            let next = tasks.get(i + 1).map_or(u64::MAX, |t| minute(t));
            if before == Some(now) || next == now {
                continue;
            }
            let its = |c: &&choice::Choice| {
                let at = minute_of(&c.at, utc_offset);
                c.task == For::User && c.session.as_deref() == Some(&s.id) && at.is_some_and(|at| (now..next).contains(&at))
            };
            // The model that it began with, since a move to another one says that this one did not do it.
            let Some((label, tier)) = choices.iter().find(its).and_then(|c| Some((c.label.as_ref()?.to_string(), c.tier.clone()))) else { continue };
            let wrong = match task.turned() {
                Turned::Unknown => continue,
                how => how == Turned::Bad,
            };
            let t = all.entry((label, tier)).or_default();
            (t.known, t.wrong) = (t.known + 1, t.wrong + u32::from(wrong));
        }
    }
    all
}

/// The minute since 1970 that such a clock shows, as 2026-12-23T08:05.
fn minute_of(clock: &str, utc_offset: i32) -> Option<u64> {
    let at = clock.parse::<jiff::civil::DateTime>().ok()?;
    u64::try_from(jiff::tz::TimeZone::UTC.to_timestamp(at).ok()?.as_second() / 60 - i64::from(utc_offset)).ok()
}

/// What was spent this month, and why the last tasks went where they did.
pub fn costs(home: &Path, utc_offset: i32) -> Result<String, String> {
    let limit = file(home)?.ok_or(format!("There is one model only. {FILE} in {} sets several.", home.display()))?.dollars_a_month;
    let budget = budget(home, Money::dollars(limit), utc_offset).map_err(|e| e.to_string())?;
    let all = choice::all(&budget)?;
    let last = all[all.len().saturating_sub(20)..].iter().map(|c| format!("\n{}  {c}", c.at));
    Ok(format!("{}\n{}", budget.this_month()?, last.collect::<String>()))
}
