//! What the planner and the tuner have to know about a model server. Each server has one file here, and nothing outside of it
//! names one. A new one needs its file and a line in [`all`].

pub mod llama;
pub mod strata;

use crate::computer::Computer;
use crate::gguf::{self, Model};
use futures::future::BoxFuture;
use misan_harness::env::Env;
use misan_harness::model::http::Api;
use misan_harness::settings::{display, native};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Output;

/// Settings by their long names without the dashes, such as `ctx-size`. A switch has an empty value.
pub type Options = BTreeMap<String, String>;

/// The servers that can be used.
pub fn all() -> Vec<Box<dyn Server>> {
    vec![Box::new(llama::Llama), Box::new(strata::Strata)]
}

/// The server with this name.
pub fn named(name: &str) -> Result<Box<dyn Server>, String> {
    let names = || all().iter().map(|s| s.name()).collect::<Vec<_>>().join(", ");
    all().into_iter().find(|s| s.name() == name).ok_or_else(|| format!("There is no server {name}, only: {}.", names()))
}

/// What a program says about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Program {
    pub build: String,
    /// The options that it knows. Names that mean the same option stand together.
    pub options: Vec<Vec<String>>,
    /// Those of the names that it only takes with one dash.
    pub short: BTreeSet<String>,
    /// The graphics cards that it finds, as it names them, with their MB. `None` if it does not say.
    pub devices: Option<Vec<(String, u64)>>,
    pub given: Given,
    /// All that this file sets, whoever chose it. What its setup chose is no wish of yours, so a plan and a tune may change it, but the
    /// server gets it all the same.
    pub written: Options,
    /// What it starts besides itself, such as an engine with its libraries, where no other file names that. No agent can change these.
    pub starts: Vec<PathBuf>,
}

/// What a file of the server itself was made to set, by hand or by a calibration of its own. A plan and a tune leave that as it is,
/// but what the user sets in `server.json` wins.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Given {
    /// What people call the file, such as `run config`.
    pub file: &'static str,
    /// With an empty value for a switch, and without any for an option that was taken out there.
    pub options: BTreeMap<String, Option<String>>,
}

impl Program {
    /// Whether these two are names of one option, also if one of them turns it off.
    pub fn same(&self, a: &str, b: &str) -> bool {
        a == b || self.options.iter().any(|all| all.iter().any(|n| n == a) && all.iter().any(|n| n == b))
    }

    /// The same, but not if one of them turns on what the other turns off.
    pub fn means(&self, a: &str, b: &str) -> bool {
        self.off(a) == self.off(b) && self.same(a, b)
    }

    /// Whether this name turns an option off, such as `no-kv-offload`, or `nkvo` where `kvo` turns it on. Some builds only have names
    /// that turn it off.
    fn off(&self, name: &str) -> bool {
        let only_off = |all: &&Vec<String>| {
            let mut off = all.iter().filter_map(|n| n.strip_prefix("no-")).peekable();
            off.peek().is_some() && off.all(|on| !all.iter().any(|n| n == on))
        };
        name.starts_with("no-")
            || name.strip_prefix('n').is_some_and(|on| !on.is_empty() && self.same(name, on))
            || self.options.iter().find(|all| all.iter().any(|n| n == name)).filter(only_off).is_some()
    }

    pub fn has(&self, option: &str) -> bool {
        self.options.iter().flatten().any(|n| n == option)
    }

    /// The name and the value under which this option is set, whichever of its names was used.
    pub fn set<'a>(&self, option: &str, options: &'a Options) -> Option<(&'a str, &'a str)> {
        options.iter().find(|(name, _)| self.same(name, option)).map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// The same for a file of the server itself. There is no value if the option was taken out there.
    pub fn in_file(&self, option: &str) -> Option<(&str, Option<&str>)> {
        self.given.options.iter().find(|(name, _)| self.same(name, option)).map(|(name, value)| (name.as_str(), value.as_deref()))
    }

    /// The name and the value that the server gets for this option: those of `options`, or else those of its own file, whoever chose
    /// them there.
    fn gets<'a>(&'a self, option: &str, options: &'a Options) -> Option<(&'a str, &'a str)> {
        self.set(option, options).or_else(|| match self.in_file(option) {
            Some((name, value)) => Some((name, value?)),
            None => self.set(option, &self.written),
        })
    }

    /// The value that the server gets for this option.
    pub fn value<'a>(&'a self, option: &str, options: &'a Options) -> Option<&'a str> {
        self.gets(option, options).map(|(_, value)| value)
    }

    /// Whether this switch is turned on or off. `None` if nothing says so.
    pub fn switch(&self, option: &str, options: &Options) -> Option<bool> {
        self.gets(option, options).map(|(name, _)| self.off(name) == self.off(option))
    }
}

/// All that a plan is made from. The same facts always give the same plan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub computer: Computer,
    pub model: Model,
    pub program: Program,
}

/// Whether a setting can change what the model answers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answers {
    /// It only moves work or memory.
    Same,
    /// Also if that is only by rounding, which can lead to another word now and then.
    CanChange,
}

/// The speed that a setting is meant to raise.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Aim {
    Read,
    Write,
    /// The time for the requests of an agent, one after another.
    Turn,
    /// It is for something else, such as memory, so tuning does not try it.
    Nothing,
}

/// What a plan makes of one setting.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Use { value: String, why: String },
    Leave { why: String },
    /// Only a measurement can tell.
    Measure,
}

impl Choice {
    pub fn set(value: impl ToString, why: impl Into<String>) -> Choice {
        Choice::Use { value: value.to_string(), why: why.into() }
    }

    pub fn leave(why: impl Into<String>) -> Choice {
        Choice::Leave { why: why.into() }
    }
}

/// One setting that can make a model faster or give it more room.
pub struct Optimization {
    pub option: &'static str,
    pub what: &'static str,
    pub answers: Answers,
    pub aim: Aim,
    /// Files of this repository that say why it helps, from the folder of this plugin, with the heading after a `#`. Without
    /// any, the setting stays off.
    pub evidence: &'static [&'static str],
    /// When to look again whether all this is still so, such as `2027-06-30`.
    pub review: &'static str,
    /// Settings of the user that make this one useless or stand in its way.
    pub blocked_by: &'static [&'static str],
    /// What a plan does with it without a measurement. It gets your settings too, with those that the plan chose before this one.
    pub choose: fn(&Facts, &Options) -> Choice,
    /// What tuning tries, one after another.
    pub tries: fn(&Facts, &Options) -> Vec<String>,
}

/// A setting that is known to do harm. It is never chosen or tried.
pub struct Harm {
    pub option: &'static str,
    /// Only with these values. Any, if there are none here.
    pub values: &'static [&'static str],
    pub why: &'static str,
}

impl Harm {
    /// Whether this setting is meant, whichever name of the option was used.
    pub fn is(&self, program: &Program, option: &str, value: &str) -> bool {
        program.means(self.option, option) && (self.values.is_empty() || self.values.contains(&value))
    }
}

/// What is needed to start a server.
pub struct Start<'a> {
    pub model: &'a Path,
    pub port: u16,
    pub options: &'a Options,
    /// See [`Program::short`].
    pub short: &'a BTreeSet<String>,
    /// A folder for files that the server needs only while it runs.
    pub scratch: &'a Path,
}

pub trait Server: Send + Sync {
    /// As it stands in the settings.
    fn name(&self) -> &'static str;

    /// Asks the program for its build and its options, without starting a server.
    fn ask<'a>(&'a self, program: &'a Path, model: &'a Path) -> BoxFuture<'a, Result<Program, String>>;

    /// The file with the weights. For a server that takes another file, that one names it.
    fn weights(&self, model: &Path) -> Result<PathBuf, String> {
        Ok(model.into())
    }

    /// The model with what lies apart from that file and is held in memory too.
    fn whole(&self, _model: &Path, read: Model) -> Model {
        read
    }

    /// All files that a result depends on, also those that are not held in memory.
    fn files(&self, model: &Path) -> Result<Vec<PathBuf>, String> {
        Ok(gguf::parts(&self.weights(model)?))
    }

    /// The option for how many tokens a conversation can have.
    fn context(&self) -> &'static str;

    fn optimizations(&self) -> &'static [Optimization];

    fn harms(&self) -> &'static [Harm];

    /// What tuning has to set along with this option, so that nothing else changes with it.
    fn along(&self, _option: &str, _facts: &Facts) -> Options {
        Options::new()
    }

    /// The arguments that start it.
    fn arguments(&self, start: &Start) -> Result<Vec<OsString>, String>;

    /// The same settings for a start that only answers the test requests, which go to this computer alone. The error says which of them
    /// would keep the requests from getting there.
    fn for_tests(&self, options: &Options) -> Result<Options, String> {
        Ok(options.clone())
    }

    /// The cards of the computer that it leaves alone with these settings, by number, as far as that is known.
    fn unused(&self, _facts: &Facts, _options: &Options) -> Vec<usize> {
        vec![]
    }

    /// Whether a variable with this name would change its settings behind the back of the user. The server is started without it.
    fn is_setting(&self, variable: &str) -> bool;

    /// Whether it can answer now.
    fn ready(&self, port: u16) -> BoxFuture<'_, bool>;

    /// A file besides the settings that it also took settings from, if what it printed says so.
    fn read_too(&self, _printed: &str) -> Option<String> {
        None
    }

    /// The key that requests have to carry.
    fn key(&self, _model: &Path, _options: &Options) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// How many bytes of the model a start with these settings holds in memory. What it only reads from the disk now and then does not
    /// count.
    fn held(&self, facts: &Facts, _options: &Options) -> u64 {
        facts.model.bytes
    }

    /// How much of the model and its conversations can be on the cards with these settings, from 0 to 1.
    fn on_cards(&self, _facts: &Facts, _options: &Options) -> f64 {
        1.0
    }

    /// How many bytes a conversation of so many tokens takes with these settings.
    fn conversation(&self, facts: &Facts, _options: &Options, tokens: u64) -> u64 {
        facts.model.token_bytes.unwrap_or(0).saturating_mul(tokens)
    }

    /// For how many tokens it makes room if [`Server::context`] is not set. Most make do with little if memory is short.
    fn unsaid(&self, _facts: &Facts, _options: &Options) -> u64 {
        LITTLE
    }

    /// Whether what it printed says that it had not enough memory.
    fn no_memory(&self, printed: &str) -> bool;

    fn api(&self) -> Api {
        Api::ChatCompletions
    }

    /// Fields that make its answers to the test requests as equal as they can be.
    fn fields(&self) -> Vec<(&'static str, Value)> {
        vec![("temperature", 0.into())]
    }
}

/// Stands where a key was.
pub const HIDDEN: &str = "(hidden)";

/// Whether the value of this option is a key, which belongs in no message and no result. The path of a file with keys is none.
pub fn is_key(option: &str) -> bool {
    // The last one is short for `hf-token`.
    option.rsplit('-').next().is_some_and(|last| ["key", "token", "secret", "password", "hft"].contains(&last))
}

/// How many tokens a conversation can have, if the settings or a file of the server itself say so.
pub fn tokens(server: &dyn Server, facts: &Facts, options: &Options) -> Option<u64> {
    facts.program.value(server.context(), options)?.parse().ok().filter(|n| *n > 0)
}

/// What a server makes room for that is not told how much, and finds little memory.
pub(crate) const LITTLE: u64 = 4_096;

/// How many tokens a start makes room for.
pub(crate) fn room(server: &dyn Server, facts: &Facts, options: &Options) -> u64 {
    tokens(server, facts, options).unwrap_or_else(|| server.unsaid(facts, options))
}

/// What the model and a conversation of so many tokens hold with these settings, in bytes.
pub(crate) fn holds(server: &dyn Server, facts: &Facts, options: &Options, tokens: u64) -> u64 {
    server.held(facts, options).saturating_add(server.conversation(facts, options, tokens))
}

/// For the work itself.
pub(crate) const WORK_MB: u64 = 512;

/// How much memory a start needs, on the cards and beside them. `None` if the model does not say how large it is.
pub fn need_mb(server: &dyn Server, facts: &Facts, options: &Options) -> Option<u64> {
    (facts.model.bytes > 0).then(|| holds(server, facts, options, room(server, facts, options)) / 1_048_576 + WORK_MB)
}

/// The options in arguments: `--name value`, or only `--name` for a switch. A name in `short` gets one dash.
pub(crate) fn written(options: &Options, short: &BTreeSet<String>) -> Vec<OsString> {
    let dashes = |name: &String| if short.contains(name) { "-" } else { "--" };
    options.iter().flat_map(|(name, value)| [Some(format!("{}{name}", dashes(name)).into()), (!value.is_empty()).then(|| value.into())]).flatten().collect()
}

fn variables() -> std::env::VarsOs {
    std::env::vars_os()
}

/// The variables of this program that would change the settings of the server.
pub fn settings_of(server: &dyn Server) -> Vec<OsString> {
    variables().map(|(name, _)| name).filter(|name| name.to_str().is_some_and(|n| server.is_setting(n))).collect()
}

/// Keeps a program of the server apart from the user who starts it. Their keys are none of its business, variables would change its
/// settings without a trace in a result, and the folder where they happen to be can hold libraries of a project.
pub(crate) fn apart(server: &dyn Server, program: &Path, start: &mut tokio::process::Command) {
    for name in Env::default().left_out(&[]) {
        start.env_remove(name);
    }
    for name in settings_of(server) {
        start.env_remove(name);
    }
    if let Some(folder) = program.parent().filter(|f| !f.as_os_str().is_empty()) {
        start.current_dir(native(folder));
    }
}

/// Why nothing can be done as long as the server takes settings from another file too.
pub(crate) fn also_reads(file: &str) -> String {
    format!("The server also takes settings from {file}, which no plan or result would show. Move them to server.json and take them out there.")
}

/// Whether this address answers with 200 at once, and with a text for which `fits` says yes.
pub(crate) async fn answers(url: &str, fits: impl Fn(&str) -> bool) -> bool {
    // It is on this computer, so no proxy may come between.
    let Ok(client) = reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(5)).build() else { return false };
    let Ok(answer) = client.get(url).send().await else { return false };
    answer.status() == 200 && answer.text().await.is_ok_and(|t| fits(&t))
}

/// Runs the program with arguments that only make it print something. It finds its libraries in the folders `libraries` first.
pub(crate) async fn asked(server: &dyn Server, program: &Path, arguments: &[&str], libraries: &[PathBuf]) -> Result<Output, String> {
    let shown = display(program);
    let mut ask = tokio::process::Command::new(native(program));
    ask.args(arguments).stdin(std::process::Stdio::null()).kill_on_drop(true);
    apart(server, program, &mut ask);
    if !libraries.is_empty() {
        let name = if cfg!(windows) { "PATH" } else if cfg!(target_os = "macos") { "DYLD_LIBRARY_PATH" } else { "LD_LIBRARY_PATH" };
        let before = variables().find(|(n, _)| n.to_str().is_some_and(|n| if cfg!(windows) { n.eq_ignore_ascii_case(name) } else { n == name }));
        let before: Vec<_> = before.iter().flat_map(|(_, all)| std::env::split_paths(all)).collect();
        if let Ok(all) = std::env::join_paths(libraries.iter().chain(&before)) {
            ask.env(name, all);
        }
    }
    #[cfg(windows)]
    ask.creation_flags(0x0800_0000); // no console window
    let out = tokio::time::timeout(std::time::Duration::from_secs(60), ask.output()).await;
    out.map_err(|_| format!("{shown} did not say anything about itself in a minute."))?.map_err(|e| format!("{shown} can't be started: {e}."))
}

/// All that it printed, if it ended well.
pub(crate) async fn printed(server: &dyn Server, program: &Path, arguments: &[&str], libraries: &[PathBuf]) -> Result<String, String> {
    let out = asked(server, program, arguments, libraries).await?;
    if !out.status.success() {
        return Err(format!("{} {} ended with {}.", display(program), arguments.join(" "), out.status));
    }
    // Some builds print it as an error, some do not.
    Ok(format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}
