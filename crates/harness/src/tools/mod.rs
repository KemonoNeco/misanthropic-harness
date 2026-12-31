//! The tools. Names and arguments follow Claude Code's; nothing in them depends on the model that calls them.

pub mod agents;
pub mod background;
pub mod browser;
pub mod computer;
#[cfg(all(windows, feature = "computer"))]
pub mod desktop;
pub mod files;
pub mod findings;
pub mod jobs;
pub mod lsp;
pub(crate) mod history;
pub(crate) mod memory;
pub mod mcp;
pub(crate) mod mcp_add;
mod mcp_schema;
pub mod notebook;
pub mod output;
mod pdf;
pub mod picture;
pub mod search;
pub(crate) mod shelf;
pub mod shell;
pub mod skill;
pub mod talk;
pub mod todo;
pub mod web;
pub mod workflow;
pub mod worktree;

use crate::guard::Job;
pub use crate::settings::Paths;
use futures::future::BoxFuture;
use misan_gate::{XEffect, XTool};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

/// What the model is told about a tool.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

impl Spec {
    pub fn new(name: &str, description: impl Into<String>, schema: Value) -> Spec {
        Spec { name: name.into(), description: description.into(), schema }
    }
}

/// What a call would do, worked out before it runs. Whatever a tool leaves out here, the guard can't know.
pub struct Plan {
    pub access: Access,
    /// How long a command may run while the agent waits.
    pub timeout_ms: Option<u64>,
    /// How long Monitor may watch.
    pub stream_timeout_ms: Option<u64>,
    /// An edit that would leave the file as it is.
    pub no_change: bool,
    /// The text that a change puts into a file.
    pub writes: Option<String>,
    /// The text that it looks for there and takes out. Without this, it replaces what the file has.
    pub replaces: Option<String>,
    /// Effects that the tool knows it has. Effects of shell commands are found by the guard.
    pub effects: Vec<XEffect>,
    /// Always put to the user, whatever the rules allow.
    pub always_ask: bool,
    /// The background task that this call stops.
    pub stops: Option<u64>,
    /// ExitWorktree throws work away.
    pub discards: bool,
    /// Workflow gets a script that the model wrote.
    pub writes_script: bool,
    /// What another agent is asked to do.
    pub hands_over: Option<String>,
    /// Text that goes to another computer or program, if that is more than the web address.
    pub sends: Option<String>,
    /// [`Plan::sends`] goes only where the answer of the agent goes anyway, such as into the chat that it was asked in. So nothing leaves
    /// by this call that could not by answering. Keys in it are looked for all the same.
    pub answers: bool,
    /// The web address that another program opens for this call. What the user's rules close or put to a question for WebFetch, they
    /// also do here. A rule that allows it there does not count.
    pub opens: Option<String>,
    /// The MCP server that this goes to, if the agent proposed it. Then a rule only allows the call if it names exactly this.
    pub server: Option<String>,
    /// Text that goes into the agent's memory, for later sessions.
    pub remembers: Option<String>,
    /// Text by which the agent changes what it wrote about itself, such as how it talks, notes on its work, and skills that
    /// it learned. The user is asked, unless the program set [`Config::shapes_self`]. Never for files of the user.
    ///
    /// [`Config::shapes_self`]: crate::session::Config::shapes_self
    pub shapes_self: Option<String>,
    /// The call in plain words for the user, if its arguments are hard to read.
    pub says: Option<String>,
    /// `says` holds all of the call. Else its arguments are shown to the user as well.
    pub in_full: bool,
    /// A yes to this question holds beyond the one call, so no model may give it for the user.
    pub lasts: bool,
    /// What this gives back is not by others, whatever it touches: it only says what the tool did. Else the result of a call that
    /// reaches out is marked as text from outside.
    pub own_text: bool,
    /// The user agreed in person to exactly this at an earlier time, and to what, such as "version 2 of the tool x". If that was in another
    /// session, or for a goal, it says that too. It allows nothing: a
    /// call that needs a yes still asks. It only says for the history whose decision it was if the call needs none for that reason.
    pub agreed: Option<String>,
    /// It reaches out, but only looks at what is open there already, and sends and changes nothing. So nobody is asked, unless a rule of the user says so.
    /// What it gives back is by others all the same. For the harness's own [browser](browser); a plugin's tool that asks nobody is [`Access::Own`].
    pub only_looks: bool,
    /// Names that rules can put in brackets, such as `computer(left_click)` or `Skill(deploy)`. Deny and ask rules look
    /// at all of them, allow rules only at the first, but a look at MCP resources needs one for each server.
    pub names: Vec<String>,
    /// For a tool that types into an open shell, or into a program that runs there. What the shell remembers belongs in the text of
    /// [`Access::Shell`], before the new line.
    pub typed: Option<Typed>,
}

/// What goes to an open shell. The guard looks at it as it would at a command for that shell: a rule by which the user refuses a
/// command or wants to be asked holds here too. A rule that allows one does not, since an open shell has other folders and
/// variables than a command that starts afresh.
#[derive(Clone, Debug)]
pub struct Typed {
    pub shell: ShellKind,
    /// The new text alone.
    pub line: String,
    /// Other ways in which the shell can read the text, such as with its variables filled in. The strictest answer counts.
    pub also: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShellKind {
    Bash,
    PowerShell,
}

impl ShellKind {
    /// The tool that runs commands with this shell, whose rules hold.
    pub fn tool(self) -> &'static str {
        match self {
            ShellKind::Bash => "Bash",
            ShellKind::PowerShell => "PowerShell",
        }
    }
}

impl Plan {
    /// The command of this call in each way in which it can be read, the whole text first. Nothing if it runs none.
    pub(crate) fn commands(&self) -> Vec<&str> {
        let Access::Shell(whole) = &self.access else { return vec![] };
        let mut all = vec![whole.as_str()];
        for one in self.typed.iter().flat_map(|t| std::iter::once(&t.line).chain(&t.also)) {
            if !one.trim().is_empty() && !all.contains(&one.as_str()) {
                all.push(one);
            }
        }
        all
    }
}

/// What a call touches. This decides which rules match it and whether it may run without asking.
pub enum Access {
    /// Looks at files or folders.
    Read(Paths),
    /// Changes files.
    Change(Paths),
    /// Runs a command line.
    Shell(String),
    /// Runs something that is held in these folders by a fence: it can change files there, but reach nothing else, and no
    /// network. Runs without asking where files may be changed without asking. Only for a tool that makes sure of this, and that
    /// asks [`Settings::stays_closed`] and [`Settings::stays_as_it_is`] about each file.
    ///
    /// [`Settings::stays_closed`]: crate::settings::Settings::stays_closed
    /// [`Settings::stays_as_it_is`]: crate::settings::Settings::stays_as_it_is
    Within(Paths),
    /// Fetches from this web address.
    Web(String),
    /// Touches only the harness's own state, such as the task list. Runs without asking.
    Own,
    /// Acts on something else, such as another program or service.
    Outside,
}

impl Access {
    pub fn paths(&self) -> &[PathBuf] {
        match self {
            Access::Read(p) | Access::Change(p) | Access::Within(p) => p.real(),
            _ => &[],
        }
    }
}

impl From<Access> for Plan {
    fn from(access: Access) -> Plan {
        Plan {
            access,
            timeout_ms: None,
            stream_timeout_ms: None,
            no_change: false,
            writes: None,
            replaces: None,
            effects: vec![],
            always_ask: false,
            stops: None,
            discards: false,
            writes_script: false,
            hands_over: None,
            sends: None,
            answers: false,
            opens: None,
            server: None,
            remembers: None,
            shapes_self: None,
            says: None,
            in_full: false,
            lasts: false,
            own_text: false,
            agreed: None,
            only_looks: false,
            names: vec![],
            typed: None,
        }
    }
}

/// A picture for the model, as base64.
#[derive(Clone, Debug, serde::Deserialize, PartialEq, serde::Serialize)]
pub struct Image {
    /// Such as `image/png`.
    pub media: String,
    pub data: Arc<str>,
}

/// What the model gets back, and what the guard should know happened.
#[derive(Debug, Default)]
pub struct Output {
    pub text: String,
    pub error: bool,
    pub images: Vec<Image>,
    /// Files whose content the agent now knows, each with its stamp.
    pub read: Vec<(PathBuf, u64)>,
    pub wrote: Vec<(PathBuf, u64)>,
    /// Background tasks that were started.
    pub started: Vec<u64>,
    /// Tools whose schema the model now has.
    pub loaded: Vec<(String, XTool)>,
    /// What the user answered. Only taken from AskUserQuestion.
    pub user_said: Option<String>,
    /// Whether some of the text may be by others though the call itself did not reach out, such as what another session or an earlier
    /// command got from a web page. It is marked and counts as theirs then, also when an agent copies it. This only ever restricts.
    pub by_others: bool,
}

impl Output {
    pub fn ok(text: impl Into<String>) -> Output {
        Output { text: text.into(), ..Output::default() }
    }
    pub fn error(text: impl Into<String>) -> Output {
        Output { text: text.into(), error: true, ..Output::default() }
    }
}

impl From<Result<String, String>> for Output {
    fn from(r: Result<String, String>) -> Output {
        r.map_or_else(Output::error, Output::ok)
    }
}

pub trait Tool: Send + Sync {
    fn spec(&self) -> &Spec;

    /// How the rule check knows this tool.
    fn kind(&self) -> XTool {
        kind_of(&self.spec().name)
    }

    /// The same for one call, for a tool that stands for several, such as Skill.
    fn kind_for(&self, _input: &Value) -> XTool {
        self.kind()
    }

    /// Checks the arguments and says what the call would do, without doing any of it. The error is for the model.
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String>;

    /// Whether calls may run at the same time as others that say so too.
    fn parallel(&self) -> bool {
        false
    }

    /// Whether the model only gets this tool's schema after ToolSearch loaded it.
    fn deferred(&self) -> bool {
        false
    }

    /// Needs a [`Job`], which only the guard can make.
    fn run(&self, job: Job) -> BoxFuture<'static, Output>;
}

/// The tools for files and commands on this computer.
pub fn base() -> Vec<Arc<dyn Tool>> {
    let mut all: Vec<Arc<dyn Tool>> = vec![
        Arc::new(files::Read::new()),
        Arc::new(files::Write::new()),
        Arc::new(files::Edit::new()),
        Arc::new(notebook::NotebookEdit::default()),
        Arc::new(search::Glob::new()),
        Arc::new(search::Grep::new()),
    ];
    all.extend(shell::Shell::bash().map(|s| Arc::new(s) as Arc<dyn Tool>));
    all.extend(shell::Shell::powershell().map(|s| Arc::new(s) as Arc<dyn Tool>));
    all
}

/// The rule check's name for a tool. Tools that no rule singles out each get a number of their own.
pub(crate) fn kind_of(name: &str) -> XTool {
    static OTHERS: LazyLock<Mutex<HashMap<String, u32>>> = LazyLock::new(Mutex::default);
    match name {
        "Read" => XTool::Read,
        "Write" => XTool::Write,
        "Edit" => XTool::Edit,
        "NotebookEdit" => XTool::NotebookEdit,
        "Bash" => XTool::Bash,
        "PowerShell" => XTool::PowerShell,
        "Monitor" => XTool::Monitor,
        "ToolSearch" => XTool::ToolSearch,
        "Workflow" => XTool::Workflow,
        "EnterWorktree" => XTool::EnterWorktree,
        "ExitWorktree" => XTool::ExitWorktree,
        _ => {
            let mut others = OTHERS.lock().unwrap_or_else(PoisonError::into_inner);
            let next = others.len() as u32;
            XTool::Other(*others.entry(name.into()).or_insert(next))
        }
    }
}

/// A property that is null counts as not there, at any depth. A null item of a list stays.
fn drop_unused(v: &mut Value) {
    match v {
        Value::Object(o) => {
            o.retain(|_, v| !v.is_null());
            o.values_mut().for_each(drop_unused);
        }
        Value::Array(a) => a.iter_mut().for_each(drop_unused),
        _ => {}
    }
}

/// Reads the arguments, or says what is wrong with them. Models write null for arguments they don't use. A tool that
/// passes a value on as it is takes it from the input, not from here.
pub fn args<T: DeserializeOwned>(name: &str, input: &Value) -> Result<T, String> {
    let mut given = input.clone();
    drop_unused(&mut given);
    T::deserialize(given).map_err(|e| format!("Wrong arguments for {name}: {e}."))
}

/// Runs work that blocks on a thread made for that.
pub fn blocking(f: impl FnOnce() -> Output + Send + 'static) -> BoxFuture<'static, Output> {
    Box::pin(async {
        tokio::task::spawn_blocking(f).await.unwrap_or_else(|_| Output::error("The tool stopped unexpectedly."))
    })
}

/// The texts in a value, keys included, each on a line of its own. Unlike JSON, this joins no line break to the word
/// after it, so the guard sees a key there.
pub(crate) fn words(v: &Value, to: &mut String) {
    match v {
        Value::String(s) => {
            to.push('\n');
            to.push_str(s);
        }
        Value::Array(a) => a.iter().for_each(|v| words(v, to)),
        Value::Object(o) => o.iter().for_each(|(k, v)| {
            to.push('\n');
            to.push_str(k);
            words(v, to);
        }),
        _ => {}
    }
}

/// Cuts to at most `max` bytes at a character boundary.
pub fn cut(s: &str, max: usize) -> &str {
    &s[..s.floor_char_boundary(max)]
}
