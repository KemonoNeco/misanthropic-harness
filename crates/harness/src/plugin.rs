//! How features join the base harness without changing it.
//!
//! A plugin is a crate of its own, in `plugins/`, that the program puts into [`Config::plugins`]. When the session
//! starts, the plugin registers what it adds. Everything it adds still takes the one path of every call: the guard
//! checks its tools like any other, and its rules and hooks can refuse a call but never allow one. See docs/plugins.md.
//!
//! Plugins are code that the program was built with. Nothing loads them from a project.
//!
//! [`Config::plugins`]: crate::session::Config::plugins

mod calls;
pub(crate) mod hooks;

pub use calls::{Answered, Caller};
pub(crate) use calls::Ask;
pub use hooks::{Called, Ending, Hooks, Then};

use crate::settings::Settings;
use crate::tools::jobs::{Jobs, Notices};
use crate::tools::{Access, Tool};
pub use misan_gate::XEffect;
use serde_json::Value;
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::Arc;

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
}

/// Says why a call must not run, for the model to read, or `None` if this rule has nothing against it. Runs before
/// every call of every agent of the session, so it has to be quick.
pub type Rule = dyn Fn(&Look) -> Option<String> + Send + Sync;

/// What all plugins have to say about calls and turns, each with its plugin's name.
#[derive(Default)]
pub(crate) struct Say {
    pub rules: Vec<(String, Box<Rule>)>,
    pub hooks: Vec<(String, Box<dyn Hooks>)>,
}

/// Collects what plugins add to one session.
pub struct Registry {
    settings: Arc<Settings>,
    notices: Notices,
    jobs: Arc<Jobs>,
    plugin: String,
    pub(crate) tools: Vec<Arc<dyn Tool>>,
    pub(crate) main_tools: Vec<Arc<dyn Tool>>,
    pub(crate) instructions: String,
    say: Say,
}

impl Registry {
    pub(crate) fn new(settings: Arc<Settings>, notices: Notices, jobs: Arc<Jobs>) -> Registry {
        Registry {
            settings,
            notices,
            jobs,
            plugin: String::new(),
            tools: vec![],
            main_tools: vec![],
            instructions: String::new(),
            say: Say::default(),
        }
    }

    pub(crate) fn add(&mut self, plugin: &dyn Plugin) -> io::Result<()> {
        self.plugin = plugin.name().into();
        plugin.register(self).map_err(|e| io::Error::new(e.kind(), format!("The plugin {}: {e}", self.plugin)))
    }

    pub(crate) fn take_say(&mut self) -> Arc<Say> {
        Arc::new(std::mem::take(&mut self.say))
    }

    /// Fails if a plugin's tool has the name of another tool. The guard and the user's rules know tools by their names.
    pub(crate) fn check_names<'a>(&self, others: impl Iterator<Item = &'a str>) -> io::Result<()> {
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

    /// The session's settings, such as its project folder.
    pub fn settings(&self) -> &Arc<Settings> {
        &self.settings
    }

    /// Sends the main agent notices, for example when long work ends.
    pub fn notices(&self) -> Notices {
        self.notices.clone()
    }

    /// The session's background tasks. They stop with the session. A tool that starts one reports its number in
    /// [`Output::started`](crate::tools::Output::started), so that the agent may stop it.
    pub fn jobs(&self) -> Arc<Jobs> {
        self.jobs.clone()
    }

    /// Adds a tool for every agent of the session, sub-agents that only look around included.
    pub fn tool(&mut self, tool: impl Tool + 'static) {
        self.tools.push(Arc::new(tool));
    }

    /// Adds a tool for the main agent alone, for example one that starts background tasks.
    pub fn main_tool(&mut self, tool: impl Tool + 'static) {
        self.main_tools.push(Arc::new(tool));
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

    /// Adds hooks: before a call runs, after it, and when a turn ends. They hold for every agent.
    pub fn hooks(&mut self, hooks: impl Hooks + 'static) {
        self.say.hooks.push((self.plugin.clone(), Box::new(hooks)));
    }
}

/// The base harness's tools that a session may lack, depending on the computer and the configuration.
const RESERVED: &[&str] = &[
    "Bash",
    "computer",
    "ListMcpResourcesTool",
    "LSP",
    "Monitor",
    "PowerShell",
    "ReadMcpResourceDirTool",
    "ReadMcpResourceTool",
    "ReportFindings",
    "ToolSearch",
    "WebSearch",
];
