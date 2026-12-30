//! A model at a service that the assistant can send a task to, besides Claude Code. All else is done by the one model that was
//! chosen with the options. The user sets it in `cloud.json` in the home:
//!
//! ```json
//! {
//!   "model": "deepseek-chat", "url": "https://api.deepseek.com/v1", "key_env": "DEEPSEEK_KEY", "window": 128000,
//!   "dollars": { "input": 0.28, "cached": 0.03, "output": 0.42 },
//!   "dollars_a_month": 50
//! }
//! ```
//!
//! `dollars_a_month` can be left out for what `--dollars-a-month` says, or 50. If both say something, the smaller one counts, so that nothing
//! costs more than the user ever allowed. It is one limit for this model and for all goals of the assistant together: see [`limit`].
//!
//! `dollars` is the price of a million tokens. If the service charges more for writing to its cache, `input` has to be that higher one. For
//! Claude without a `url`, that is taken care of. The assistant starts it as an agent of its own, called `cloud`, that knows nothing but
//! its task. It gets nothing from a folder that the user did not clear for its service.

use crate::{Base, Choices};
use misan_harness::layers;
use misan_harness::model::Model;
use misan_plugin_budget::{Budget, Money, Month, Paid, Price};
use serde::Deserialize;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

pub(crate) const FILE: &str = "cloud.json";
/// What the agent is called that works with it, and the model in the settings of that agent.
pub(crate) const NAME: &str = "cloud";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    model: String,
    /// As in [`Choices`]: nothing for Claude through its own API.
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    key_env: Option<String>,
    window: u64,
    #[serde(default = "reply")]
    max_output: u32,
    dollars: Dollars,
    #[serde(default)]
    dollars_a_month: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dollars {
    input: f64,
    cached: Option<f64>,
    output: f64,
}

fn reply() -> u32 {
    8_192
}

/// What can be spent in a month, by what the user said with an option and in the file.
pub(crate) fn limit(option: Option<u64>, file: Option<u64>) -> Money {
    option.into_iter().chain(file).min().map_or(Budget::DEFAULT, Money::dollars)
}

impl File {
    fn read(home: &Path) -> Result<Option<File>, String> {
        let failed = |e: &dyn std::fmt::Display| format!("{FILE} can't be read: {e}");
        match std::fs::read(home.join(FILE)) {
            Ok(t) => serde_json::from_slice(&t).map(Some).map_err(|e| failed(&e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(failed(&e)),
        }
    }

    fn choices(&self) -> Choices {
        Choices { model: Some(self.model.clone()), url: self.url.clone(), window: Some(self.window), ..Choices::default() }
    }

    fn service(&self) -> Result<String, String> {
        self.choices().service().ok_or(format!("The model in {FILE} is on this computer. Set that one with --model and --url."))
    }
}

/// The model that the user set.
pub struct Cloud {
    pub(crate) service: String,
    /// The variable with its key, and the key.
    pub(crate) key: Option<(String, String)>,
    model: Arc<dyn Model>,
    price: Price,
    /// What the file says that can be spent in a month.
    pub(crate) limit: Option<u64>,
    window: u64,
    max_output: u32,
}

impl Cloud {
    /// Reads what the user set, or nothing if they set none. `key` gives the value of a variable.
    pub fn read(home: &Path, key: impl FnOnce(&str) -> Result<String, String>) -> Result<Option<Cloud>, String> {
        let Some(file) = File::read(home)? else { return Ok(None) };
        let service = file.service()?;
        let d = &file.dollars;
        let all = [d.input, d.cached.unwrap_or(d.input), d.output];
        if all.iter().any(|d| !d.is_finite() || !(0.0..10_000.0).contains(d)) {
            return Err(format!("The price in {FILE} makes no sense."));
        }
        if file.max_output == 0 || u64::from(file.max_output) > file.window {
            return Err(format!("In {FILE}, max_output must be between 1 and what the model holds."));
        }
        // Claude's own API charges a quarter more for what goes into its cache, and a reply does not tell that apart here.
        let all = if file.url.is_none() { [all[0] * 1.25, all[1], all[2]] } else { all };
        // Rounded up, so that nothing costs more than it was thought to.
        let [input, cached, output] = all.map(|d| (d * 1e6).ceil() as u64);
        file.key_env.as_ref().map_or(Ok(()), |name| crate::can_be_variable(name, FILE))?;
        let given = file.key_env.clone().map(|name| key(&name).map(|k| (name, k))).transpose()?;
        let model = file.choices().model(None, given.as_ref().map(|(_, k)| k.as_str())).map_err(|e| format!("The model in {FILE}: {e}"))?;
        let limit = file.dollars_a_month;
        Ok(Some(Cloud { service, key: given, model, price: Price { input, cached, output }, limit, window: file.window, max_output: file.max_output }))
    }

    /// The variable that holds its key.
    pub fn key_env(&self) -> Option<&str> {
        self.key.as_ref().map(|(name, _)| name.as_str())
    }

    /// Puts another model in the place of this one. For tests.
    #[doc(hidden)]
    pub fn with(mut self, model: Arc<dyn Model>) -> Cloud {
        self.model = model;
        self
    }

    /// The same for work on goals, where the limit of each goal is put around it.
    pub(crate) fn for_goals(&self) -> misan_plugin_crew::Own {
        let sizes = Some((self.window, self.max_output));
        misan_plugin_crew::Own { name: NAME.into(), model: self.model.clone(), service: Some(self.service.clone()), url: None, price: Some(self.price), sizes }
    }

    /// The model for one session, within the limit of the month.
    pub(crate) fn paid(&self, budget: Budget) -> Paid {
        Paid::new(NAME, &self.service, self.model.clone(), budget, self.price).holds(self.window).replies(self.max_output)
    }
}

/// The first line of the settings of the agent, by which it is known whatever the user changed below.
const MARK: &str = "# Made by the assistant for the model in cloud.json, and removed with that.";
/// How what the agent is for begins, which others read before they start it.
const ABOUT: &str = "Another model, at ";
const WORK: &str = "Do the task that you are given. Then say what you did and what is open.";

/// Makes the agent that works with this model, or removes it if there is none. An agent that the user made stays. What they
/// changed in this one holds as long as there is a model for it.
pub(crate) fn agent(home: &Path, cloud: Option<&Cloud>) -> Result<(), String> {
    let folder = home.join("agents").join(NAME);
    let (settings, about) = (folder.join("agent.toml"), folder.join("IDENTITY.md"));
    let failed = |e: io::Error| format!("{}: {e}", folder.display());
    let (its, text) = (read(&settings).map_err(failed)?, read(&about).map_err(failed)?);
    let is_ours = match (&its, &text) {
        (Some(s), _) => s.starts_with(MARK),
        (None, Some(t)) => t.starts_with(ABOUT),
        (None, None) => true,
    };
    let Some(cloud) = cloud else {
        if !is_ours {
            return Ok(());
        }
        // The settings first, since an agent whose model is gone keeps every conversation from starting.
        remove(&settings).and_then(|()| remove(&about)).map_err(failed)?;
        // Unless something else is in it.
        let _ = std::fs::remove_dir(&folder);
        return Ok(());
    };
    if !is_ours {
        return Err(format!("There is an agent {NAME:?} already, and the model in {FILE} needs that name. Rename the folder {}.", folder.display()));
    }
    let first = format!("{ABOUT}{}, which costs money. For a task that you can't do and Claude Code refused or can't take, or if the user asks for it", cloud.service);
    let rest = match &text {
        Some(t) if t.starts_with(ABOUT) => t.split_once('\n').map_or("", |(_, r)| r).to_string(),
        Some(t) => format!("\n{t}"),
        None => format!("\n{WORK}\n"),
    };
    let new = format!("{first}\n{rest}");
    std::fs::create_dir_all(&folder).map_err(failed)?;
    if its.is_none() {
        write(&settings, &format!("{MARK}\nmodel = \"{NAME}\"\n")).map_err(failed)?;
    }
    if text.as_ref() != Some(&new) {
        write(&about, &new).map_err(failed)?;
    }
    Ok(())
}

fn read(path: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// It is there whole or not at all, also if another program does the same.
pub(crate) fn write(path: &Path, text: &str) -> io::Result<()> {
    let new = path.with_extension(format!("{}.new", std::process::id()));
    std::fs::write(&new, text).and_then(|()| std::fs::rename(&new, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&new);
    })
}

fn remove(path: &Path) -> io::Result<()> {
    std::fs::remove_file(path).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

/// Whether an earlier version counted costs here.
pub fn has_old_count(home: &Path) -> bool {
    home.join("budget/budget.json").exists()
}

/// What this model and the goals cost this month. Without the database, nothing was counted yet.
pub fn costs(home: &Path, base: Option<&Base>, choices: &Choices, utc_offset: i32) -> Result<String, String> {
    let file = File::read(home)?;
    let can_cost = file.is_some() || choices.price.is_some() || choices.dollars_a_month.is_some();
    let nothing = || format!("There is no model whose price is known, so nothing was counted. {FILE} in {} sets one, and --price says what the chosen one costs for goals.", home.display());
    let limit = limit(choices.dollars_a_month, file.and_then(|f| f.dollars_a_month));
    let Some(base) = base else {
        let mut month = layers::day(SystemTime::now(), utc_offset);
        month.truncate(7);
        if !can_cost {
            return Err(nothing());
        }
        return Ok(Month { month, limit, ..Month::default() }.to_string());
    };
    let budget = Budget::open(&base.shared, &home.join("budget"), limit, utc_offset).map_err(|e| e.to_string())?;
    let month = budget.this_month()?;
    // One that costs money may just have been in use until now.
    if !can_cost && month.models.is_empty() && month.missing.is_none() {
        return Err(nothing());
    }
    Ok(month.to_string())
}
