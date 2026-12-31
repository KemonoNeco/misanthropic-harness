//! How features join the base harness without changing it.
//!
//! A plugin is a crate of its own, in `plugins/`, that the program puts into [`Config::plugins`]. When the session
//! starts, the plugin registers what it adds. Everything it adds still takes the one path of every call: the guard
//! checks its tools like any other, and its rules and hooks can refuse a call but never allow one. It can only
//! pass on the yes that the user gave in person to one exact command ([`Registry::agreed`]). See docs/plugins.md.
//!
//! Plugins are code that the program was built with. Nothing loads them from a project.
//!
//! [`Config::plugins`]: crate::session::Config::plugins

use futures::future::BoxFuture;

mod adds;
mod calls;
pub(crate) mod hooks;
mod onlooker;

pub use adds::{Events, Memories, MemoryKind, Rank, Remembered, Section, Shown, Skills};
pub use calls::{Agreed, Answered, Caller};
pub(crate) use calls::Ask;
pub use hooks::{Called, Ending, Hooks, Next, Then, Told, CARRIED_BYTES};
pub use onlooker::Onlooker;
pub(crate) use onlooker::{Unasked, LOOKS, NAME as JUDGE};

use crate::place::Place;
use crate::agent::Listener;
use crate::decisions::PartOf;
use crate::local::LocalOnly;
use crate::memory::Memory;
use crate::guard::Offers;
use crate::model::{Giver, Model};
use crate::settings::Settings;
use crate::steer::Address;
use crate::store::Saver;
use crate::tools::jobs::{Jobs, Notices};
pub use crate::tools::shelf::Shelf;
use crate::tools::shelf::Shelves;
use crate::tools::{Access, Tool};
use crate::used::Used;
pub use misan_gate::XEffect;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

pub trait Plugin: Send + Sync {
    /// For messages, such as `loop-guard`.
    fn name(&self) -> &str;

    /// Registers what the plugin adds to a session. Runs once for each session, before its first message. On an error
    /// the session does not start, since a rule of the plugin would be missing without anyone noticing.
    fn register(&self, to: &mut Registry) -> io::Result<()>;
}

/// An agent of the session.
#[derive(Clone, Debug, PartialEq)]
pub struct Who {
    /// No two agents have the same, while a name can be used again.
    pub id: u64,
    /// Nothing for the main agent.
    pub name: Option<Arc<str>>,
}

/// A call as a rule sees it, after the tool worked out what it would do and before anyone is asked about it.
pub struct Look<'a> {
    pub agent: &'a Who,
    pub tool: &'a str,
    pub input: &'a Value,
    pub access: &'a Access,
    /// What the guard found that the call would do. For commands that is a guess from the text.
    pub effects: &'a [XEffect],
    /// The folder that the agent works in now, which can be a worktree.
    pub project: &'a Path,
    /// Whether something may go to another computer or service. For commands that is a guess from the text.
    pub leaves: bool,
    /// The model that makes the call. Nothing if that isn't known.
    pub by: Option<&'a Giver>,
}

/// Says why a call must not run, for the model to read, or `None` if this rule has nothing against it. Runs before
/// every call of every agent of the session, so it has to be quick.
pub type Rule = dyn Fn(&Look) -> Option<String> + Send + Sync;

/// Says why the user has to be asked before a call, for them to read, or `None`. It holds whatever the user's rules allow
/// and also where a reviewer decides.
pub type Asks = dyn Fn(&Look) -> Option<Asked> + Send + Sync;

/// Why the user has to be asked about a call.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    pub why: String,
    /// What the plugin makes of a yes holds beyond this one call. Then only the user may give it, and no model for them.
    pub lasts: bool,
}

/// Gives the yes of the user to just what this tool runs with these arguments, if they gave one in person that still holds.
pub type YesTo = dyn Fn(&str, &Value) -> BoxFuture<'static, Option<Agreed>> + Send + Sync;

/// Text by others on its way to an agent: a web page, a result of an MCP server or of another tool that reaches outside,
/// the output of a command that may get something from another computer, or what an MCP tool says about itself.
pub struct Incoming<'a> {
    pub tool: &'a str,
    /// The arguments of the call that brought it. Nothing for what a tool says about itself.
    pub input: Option<&'a Value>,
    pub text: &'a str,
}

/// Says for the user what is wrong with such a text, or `None`. The model never sees what this says.
pub type Screen = dyn Fn(&Incoming) -> Option<String> + Send + Sync;

/// What all plugins have to say about calls and turns, each with its plugin's name.
#[derive(Default)]
pub(crate) struct Say {
    pub rules: Vec<(String, Box<Rule>)>,
    pub asks: Vec<Box<Asks>>,
    pub agreed: Vec<Box<YesTo>>,
    pub screens: Vec<(String, Box<Screen>)>,
    pub hooks: Vec<(String, Box<dyn Hooks>)>,
    /// Tools that also run in a wrap-up.
    pub saves: HashSet<String>,
}

#[derive(Default)]
struct Kept {
    all: BTreeMap<String, Value>,
    /// Only as long as the session is there, since a plugin can outlive it.
    saver: Option<Weak<Saver>>,
}

/// What all plugins keep for a session, by their names.
#[derive(Clone, Default)]
pub(crate) struct States(Arc<Mutex<Kept>>);

impl States {
    fn lock(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn of(all: BTreeMap<String, Value>, saver: Option<&Arc<Saver>>) -> States {
        States(Arc::new(Mutex::new(Kept { all, saver: saver.map(Arc::downgrade) })))
    }
    pub fn saved(&self) -> crate::store::States {
        self.lock().all.iter().map(|(name, v)| (format!("{STATE}{name}"), v.to_string())).collect()
    }
}

/// The keys of these states in the store begin with this.
pub(crate) const STATE: &str = "plugin:";

/// What a plugin keeps for a session. It is data, and never counts as an approval by the user.
#[derive(Clone)]
pub struct State {
    plugin: String,
    all: States,
}

impl State {
    /// What was kept last, also in an earlier run of the session.
    pub fn get(&self) -> Option<Value> {
        self.all.lock().all.get(&self.plugin).cloned()
    }

    /// Keeps this value in place of the last one. It is saved at once if the session is, or with the agent's next step if
    /// that fails.
    pub fn set(&self, value: Value) {
        let saver = {
            let mut kept = self.all.lock();
            kept.all.insert(self.plugin.clone(), value);
            kept.saver.as_ref().and_then(Weak::upgrade)
        };
        // Read again once it is this one's turn to write, so that another value set meanwhile is not undone.
        if let Some(s) = saver {
            let state = self.clone();
            s.save_states(move || state.get().map(|v| (format!("{STATE}{}", state.plugin), v.to_string())).into_iter().collect());
        }
    }
}

/// Collects what plugins add to one session.
pub struct Registry {
    plugin: String,
    pub(crate) tools: Vec<Arc<dyn Tool>>,
    pub(crate) main_tools: Vec<Arc<dyn Tool>>,
    pub(crate) instructions: String,
    pub(crate) guarded: Vec<PathBuf>,
    pub(crate) closed: Vec<PathBuf>,
    pub(crate) locked_away: Vec<PathBuf>,
    pub(crate) hidden: Vec<PathBuf>,
    pub(crate) denied: Vec<String>,
    pub(crate) command_env: Vec<(String, String)>,
    pub(crate) sections: Vec<Section>,
    pub(crate) skills: Vec<Skills>,
    pub(crate) kinds: Vec<MemoryKind>,
    /// Names that the plugin gave which registers now.
    saves: Vec<String>,
    /// Whether a plugin adds tools while the session runs.
    pub(crate) has_shelf: bool,
    base: Base,
    say: Say,
}

/// What the session has for its plugins.
pub(crate) struct Base {
    pub settings: Arc<Settings>,
    pub notices: Notices,
    pub jobs: Arc<Jobs>,
    pub address: Address,
    pub judge: Arc<dyn Model>,
    pub states: States,
    pub events: Option<Listener>,
    /// The folder of the agent, if it has one, and the id of the session.
    pub agent: Option<PathBuf>,
    pub session: String,
    pub utc_offset: i32,
    pub memory: Option<Arc<Memory>>,
    pub place: Option<Place>,
    pub offers: Offers,
    pub part_of: PartOf,
    pub used: Used,
    pub onlooker: Onlooker,
    pub shelves: Arc<Shelves>,
}

impl Say {
    /// What the plugins have against this text, for the user.
    pub fn against(&self, text: &Incoming) -> Option<String> {
        let found = self.screens.iter().filter_map(|(plugin, s)| Some(format!("The plugin {plugin}: {}", s(text)?)));
        Some(found.collect::<Vec<_>>().join("\n")).filter(|all| !all.is_empty())
    }
}

impl Registry {
    pub(crate) fn new(base: Base) -> Registry {
        Registry {
            base,
            plugin: String::new(),
            tools: vec![],
            main_tools: vec![],
            instructions: String::new(),
            guarded: vec![],
            closed: vec![],
            locked_away: vec![],
            hidden: vec![],
            denied: vec![],
            command_env: vec![],
            sections: vec![],
            skills: vec![],
            kinds: vec![],
            saves: vec![],
            has_shelf: false,
            say: Say::default(),
        }
    }

    pub(crate) fn add(&mut self, plugin: &dyn Plugin) -> io::Result<()> {
        self.plugin = plugin.name().into();
        let failed = |e: io::Error| io::Error::new(e.kind(), format!("The plugin {}: {e}", plugin.name()));
        let (tools, main_tools) = (self.tools.len(), self.main_tools.len());
        plugin.register(self).map_err(failed)?;
        let own: Vec<_> = self.tools[tools..].iter().chain(&self.main_tools[main_tools..]).map(|t| t.spec().name.as_str()).collect();
        let saves = std::mem::take(&mut self.saves);
        if let Some(name) = saves.iter().find(|n| !own.contains(&n.as_str())) {
            let text = format!("It names {name} as a tool that saves, but adds none of that name.");
            return Err(failed(io::Error::new(io::ErrorKind::InvalidInput, text)));
        }
        self.say.saves.extend(saves);
        Ok(())
    }

    pub(crate) fn take_say(&mut self) -> Arc<Say> {
        Arc::new(std::mem::take(&mut self.say))
    }

    /// Fails if a plugin's tool has the name of another tool. The guard and the user's rules know tools by their names.
    pub(crate) fn check_names<'a>(&self, others: impl Iterator<Item = &'a str>) -> io::Result<()> {
        let mut kinds: HashSet<&str> = ["note", "profile"].into();
        if let Some(k) = self.kinds.iter().find(|k| !kinds.insert(&k.name)) {
            let text = format!("A plugin adds a kind of memory called {}, but that name is taken.", k.name);
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, text));
        }
        let mut taken: HashSet<_> = others.chain(RESERVED.iter().copied()).map(str::to_lowercase).collect();
        for tool in self.tools.iter().chain(&self.main_tools) {
            let name = &tool.spec().name;
            let lower = name.to_lowercase();
            if lower.starts_with("mcp__") || !taken.insert(lower) {
                let text = format!("A plugin adds a tool called {name}, but that name is taken.");
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, text));
            }
        }
        Ok(())
    }

    /// Marks a file or folder that says what the agent may do, such as the settings of a plugin that runs the user's
    /// programs. The user is always asked before an agent changes it.
    pub fn guard(&mut self, path: &Path) {
        self.guarded.push(path.into());
    }

    /// Closes the settings of a program that the user starts beside the harness, with all that they name. See [`Settings::close`].
    pub fn close(&mut self, file: &Path) {
        self.closed.push(file.into());
    }

    /// Refuses to read this file, or what is in this folder, and asks before a change to it. For what holds a password. See [`Settings::lock_away`].
    pub fn lock_away(&mut self, folder: &Path) {
        self.locked_away.push(folder.into());
    }

    /// Keeps a folder out of searches and scripts that work in a folder above it. See [`Settings::hide`]. For calls that name the
    /// folder itself, add a [rule](Registry::rule).
    pub fn hide(&mut self, folder: &Path) {
        self.hidden.push(folder.into());
    }

    /// Refuses calls by a rule such as the user has them: `Bash(some-program *)`. It holds whatever the user allows.
    pub fn deny(&mut self, rule: &str) {
        self.denied.push(rule.into());
    }

    /// Gives each command of an agent this variable, in place of one that it would get from the user. MCP servers and language servers
    /// don't get it. If it holds a password, that is hidden from here on.
    pub fn command_env(&mut self, name: &str, value: &str) {
        self.command_env.push((name.into(), value.into()));
    }

    /// The session's settings, such as its project folder.
    pub fn settings(&self) -> &Arc<Settings> {
        &self.base.settings
    }

    /// The folder of the agent that the session is with, if it has one.
    pub fn agent_folder(&self) -> Option<&Path> {
        self.base.agent.as_deref()
    }

    /// The larger work that the session belongs to, for the history of decisions. Whoever leads such work sets it, and takes it back after.
    pub fn part_of(&self) -> PartOf {
        self.base.part_of.clone()
    }

    /// The id of the session.
    pub fn session(&self) -> &str {
        &self.base.session
    }

    /// Where the conversation takes place, if the program says so. A plugin that recalls something has to keep to it.
    pub fn place(&self) -> Option<&Place> {
        self.base.place.as_ref()
    }

    /// How many minutes the user's clock is ahead of UTC, as the program says. See [`day`](crate::layers::day).
    pub fn utc_offset(&self) -> i32 {
        self.base.utc_offset
    }

    /// Tells the program something, for its user.
    pub fn events(&self) -> Events {
        Events { plugin: self.plugin.clone(), to: self.base.events.clone() }
    }

    /// Adds a part of the prompt that is read again whenever the conversation is summed up.
    pub fn section(&mut self, section: Section) {
        self.sections.push(section);
    }

    /// Adds a folder of skills with a heading and room of its own in the list.
    pub fn skills(&mut self, skills: Skills) {
        self.skills.push(skills);
    }

    /// Adds a kind of memory. Nothing changes if the session has no memory.
    pub fn memory_kind(&mut self, kind: MemoryKind) {
        self.kinds.push(kind);
    }

    /// Reads the memories of a kind, such as one that this plugin adds. Without a memory in the session there are none.
    pub fn memories(&self) -> Memories {
        Memories(self.base.memory.clone())
    }

    /// Sends the main agent notices, for example when long work ends.
    pub fn notices(&self) -> Notices {
        self.base.notices.clone()
    }

    /// The session's background tasks. They stop with the session. A tool that starts one reports its number in
    /// [`Output::started`](crate::tools::Output::started), so that the agent may stop it.
    pub fn jobs(&self) -> Arc<Jobs> {
        self.base.jobs.clone()
    }

    /// Where other sessions can write to this one. A plugin that lets them hands it to theirs.
    pub fn address(&self) -> Address {
        self.base.address.clone()
    }

    /// Set if only models and services on this computer may be used, or on the list in it. A plugin that asks a model by itself, or that
    /// hands work to a program which does, has to keep to it.
    pub fn local_only(&self) -> Option<&LocalOnly> {
        self.base.address.local()
    }

    /// The model that judges whether something is done: one that the user chose for this, or the session's. Its requests go
    /// into the record.
    pub fn judge(&self) -> Arc<dyn Model> {
        self.base.judge.clone()
    }

    /// Agents that judge with the same model and can look for themselves, but change nothing. There are some once the session has started.
    pub fn onlooker(&self) -> Onlooker {
        self.base.onlooker.clone()
    }

    /// How many tokens the session took so far, with those of its sub-agents and helpers. It goes on counting while the session runs.
    pub fn used(&self) -> Used {
        self.base.used.clone()
    }

    /// What this plugin keeps for the session. It is saved with it and there again when it goes on.
    pub fn state(&self) -> State {
        State { plugin: self.plugin.clone(), all: self.base.states.clone() }
    }

    /// Adds a tool for every agent of the session, sub-agents that only look around included.
    pub fn tool(&mut self, tool: impl Tool + 'static) {
        self.tools.push(Arc::new(tool));
    }

    /// Lets this plugin add tools for the main agent while the session runs, once it has begun. The start of the prompt stays as it is.
    pub fn shelf(&mut self) -> Shelf {
        self.has_shelf = true;
        Shelf::of(&self.base.shelves, &self.plugin)
    }

    /// Adds a tool for the main agent alone, for example one that starts background tasks.
    pub fn main_tool(&mut self, tool: impl Tool + 'static) {
        self.main_tools.push(Arc::new(tool));
    }

    /// Names a tool of this plugin that saves what an agent has, so that it also runs once a turn is at its
    /// [limit](crate::agent::Options::wrap_up). A tool that only touches the harness's own state does in any case, but the agent isn't
    /// told of it. The guard decides about the call as always.
    pub fn saves(&mut self, tool: &str) {
        self.saves.push(tool.into());
    }

    /// Adds to the end of the system prompt of every agent. Keep it short: every request carries it.
    pub fn instructions(&mut self, text: &str) {
        if !self.instructions.is_empty() {
            self.instructions.push_str("\n\n");
        }
        self.instructions.push_str(text.trim());
    }

    /// Adds a rule that can refuse calls. It can't allow any: the user's rules, the questions and the proven rule check
    /// stay as they are.
    pub fn rule(&mut self, rule: impl Fn(&Look) -> Option<String> + Send + Sync + 'static) {
        self.say.rules.push((self.plugin.clone(), Box::new(rule)));
    }

    /// Adds a look at calls that can have the user asked first, whatever they allowed for the tool. Several reasons stand in
    /// one question. A yes is for this call alone: what follows from it is up to the plugin, in [`Hooks::before_run`].
    pub fn asks(&mut self, asks: impl Fn(&Look) -> Option<String> + Send + Sync + 'static) {
        self.asks_more(move |look| asks(look).map(|why| Asked { why, lasts: false }));
    }

    /// The same for a question whose yes can hold beyond the one call.
    pub fn asks_more(&mut self, asks: impl Fn(&Look) -> Option<Asked> + Send + Sync + 'static) {
        self.say.asks.push(Box::new(asks));
    }

    /// The way to offer the user something, such as a rule. It takes turns with the questions of the session, so make an offer in a task
    /// of its own: one that is awaited in a hook or an [`Approver`](crate::guard::Approver) holds up the work, or waits for itself.
    pub fn offers(&self) -> Offers {
        self.base.offers.clone()
    }

    /// Looks up whether the user agreed to a command before an agent of this session runs it. It is asked about each command that no rule of
    /// theirs decides, and only an [`Agreed`] with just its tool, its words and its folder counts, as an allow rule would. Nothing of what
    /// always asks, what was declined or what is closed becomes free by it.
    pub fn agreed(&mut self, yes_to: impl Fn(&str, &Value) -> BoxFuture<'static, Option<Agreed>> + Send + Sync + 'static) {
        self.say.agreed.push(Box::new(yes_to));
    }

    /// Adds a look at text by others before an agent gets it. If it finds something, the user is asked whether the agent
    /// may have the text. Without a yes it is held back, and the model only hears that.
    pub fn screen(&mut self, screen: impl Fn(&Incoming) -> Option<String> + Send + Sync + 'static) {
        self.say.screens.push((self.plugin.clone(), Box::new(screen)));
    }

    /// Hooks for a part of the base that works like a plugin.
    pub(crate) fn base_hooks(&mut self, name: &str, hooks: impl Hooks + 'static) {
        self.say.hooks.push((name.into(), Box::new(hooks)));
    }

    /// Adds hooks: before a call runs, after it, and when a turn ends. They hold for every agent.
    pub fn hooks(&mut self, hooks: impl Hooks + 'static) {
        self.say.hooks.push((self.plugin.clone(), Box::new(hooks)));
    }
}

/// The base harness's tools that a session may lack, depending on the computer and the configuration.
pub(crate) const RESERVED: &[&str] = &[
    "Bash",
    "computer",
    "HistoryRead",
    "HistorySearch",
    "ListMcpResourcesTool",
    "LSP",
    "McpAdd",
    "MemoryAdopt",
    "MemoryDelete",
    "MemoryRead",
    "MemorySave",
    "Monitor",
    "PowerShell",
    "ReadMcpResourceDirTool",
    "ReadMcpResourceTool",
    "ReportFindings",
    "ToolSearch",
    "WebSearch",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Hidden;
    use crate::model::Message;
    use crate::store::{Line, Store};
    use serde_json::json;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn a_value_set_while_a_step_is_saved_is_not_overwritten_by_the_older_one() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("s");
        let store = Store::in_database(&folder, misan_database::testing::place(&folder)).unwrap();
        let saver = Arc::new(store.begin(dir.path(), None, Hidden::default()).unwrap());
        saver.write(&[Line::message(&Message::User("go".into()))], |_| vec![]).unwrap();
        let states = States::of(BTreeMap::new(), Some(&saver));
        let state = State { plugin: "p".into(), all: states.clone() };
        state.set(json!(1));
        let (done, is_done) = channel();
        let mut setter = None;
        let step = saver.write(&[], |_| {
            let taken = states.saved();
            let other = state.clone();
            setter = Some(std::thread::spawn(move || {
                other.set(json!(2));
                let _ = done.send(());
            }));
            while state.get() != Some(json!(2)) {
                std::thread::yield_now();
            }
            // It waits for this step. If it did not, it would be done by now, and then the older value would follow it.
            let _ = is_done.recv_timeout(Duration::from_millis(500));
            taken
        });
        step.unwrap();
        setter.unwrap().join().unwrap();
        let kept = store.db().look(|t| t.rows("SELECT data FROM state WHERE key = 'plugin:p'", &[], |r| r.text(0)));
        assert_eq!(kept.unwrap(), ["2"]);
    }
}
