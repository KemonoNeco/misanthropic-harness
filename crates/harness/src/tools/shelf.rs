//! Tools that come while a session runs.
//!
//! The list of tools at the start of each request stays as it was, and so does what ToolSearch says about itself, so that the
//! service's cache stays good. ToolSearch looks here each time that it is called, and the model hears of a new tool by a notice or a
//! result. Only the main agent has these tools. They go with the session, and the guard decides about each call as always.

use super::jobs::Notices;
use super::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{MutexGuard, Weak};

/// The longest tool name that all model services take.
pub(crate) const NAME: usize = 64;
/// The owner of what no plugin brought.
const HARNESS: &str = "";

/// A tool whose schema is held back, and whether it was taken away.
pub(crate) struct Held(pub Arc<dyn Tool>, pub Arc<AtomicBool>);

impl Tool for Held {
    fn spec(&self) -> &Spec {
        self.0.spec()
    }
    fn kind(&self) -> XTool {
        self.0.kind()
    }
    fn kind_for(&self, input: &Value) -> XTool {
        self.0.kind_for(input)
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        self.0.plan(input, project)
    }
    fn parallel(&self) -> bool {
        self.0.parallel()
    }
    fn deferred(&self) -> bool {
        true
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        // A question about the call can have been open when it went.
        if self.1.load(Ordering::SeqCst) {
            let text = format!("The tool {} was taken away, so it did not run.", self.0.spec().name);
            return Box::pin(async { Output::error(text) });
        }
        self.0.run(job)
    }
}

/// Whether the program and the agent's settings let the session have a tool of this name.
type May = dyn Fn(&str) -> bool + Send + Sync;

/// A tool here, with the plugin that brought it, and what says to calls under way that it is gone.
type Shelved = (Arc<str>, Arc<dyn Tool>, Arc<AtomicBool>);

#[derive(Default)]
struct Stock {
    /// The names that the session began with, in small letters, and which others it may have. Nothing before it began.
    begun: Option<(HashSet<String>, Box<May>)>,
    tools: Vec<Shelved>,
    /// What each name stood for so far, also of tools that are gone. The model may have loaded it, and what it has must not change.
    known: HashMap<String, Spec>,
    /// The MCP servers that were added, as the user agreed to them.
    servers: Vec<mcp::Server>,
}

/// All shelves of a session. Only the agent keeps this, so that the tools end with it.
pub(crate) struct Shelves {
    stock: Mutex<Stock>,
    notices: Notices,
}

impl Shelves {
    pub fn new(notices: Notices) -> Arc<Shelves> {
        Arc::new(Shelves { stock: Mutex::default(), notices })
    }

    fn stock(&self) -> MutexGuard<'_, Stock> {
        self.stock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tools can come from now on.
    pub fn open(&self, taken: impl Iterator<Item = String>, may: Box<May>) {
        self.stock().begun = Some((taken.map(|n| n.to_lowercase()).collect(), may));
    }

    pub fn all(&self) -> Vec<Arc<dyn Tool>> {
        self.stock().tools.iter().map(|(_, t, _)| t.clone()).collect()
    }

    pub fn find(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.stock().tools.iter().find(|(_, t, _)| t.spec().name == name).map(|(_, t, _)| t.clone())
    }

    pub fn may_have(&self, name: &str) -> bool {
        self.stock().begun.as_ref().is_some_and(|(_, may)| may(name))
    }

    pub fn servers(&self) -> Vec<mcp::Server> {
        self.stock().servers.clone()
    }

    /// Puts all tools of an MCP server here, or none of them.
    pub fn serve(&self, server: mcp::Server, tools: Vec<Arc<dyn Tool>>) -> Result<(), String> {
        let mut stock = self.stock();
        stock.add(HARNESS, tools)?;
        stock.servers.push(server);
        Ok(())
    }

    /// Takes a server away that was added, with its tools. It ends once no call uses it any more.
    pub fn end_server(&self, name: &str) -> bool {
        let mut stock = self.stock();
        let before = stock.servers.len();
        stock.servers.retain(|s| s.name != name);
        if stock.servers.len() == before {
            return false;
        }
        let begin = format!("mcp__{name}__");
        let is_its = |(owner, t, _): &Shelved| &**owner == HARNESS && t.spec().name.starts_with(&begin);
        let (gone, left) = std::mem::take(&mut stock.tools).into_iter().partition::<Vec<_>, _>(is_its);
        stock.tools = left;
        gone.iter().for_each(|(.., gone)| gone.store(true, Ordering::SeqCst));
        // The program may take a while to end.
        drop(stock);
        drop(gone);
        self.notices.send(format!("The user took the MCP server {name} away. Calls to its tools do nothing now."));
        true
    }
}

impl Stock {
    /// All of these or none.
    fn add(&mut self, owner: &str, tools: Vec<Arc<dyn Tool>>) -> Result<(), String> {
        let (taken, may) = self.begun.as_ref().ok_or("The session has not begun yet.")?;
        let mut new = HashSet::new();
        for t in &tools {
            let Spec { name, description, schema } = t.spec();
            // A service that refuses one tool refuses every request that holds it, and so the rest of the session.
            let plain = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            if !plain || name.is_empty() || name.len() > NAME {
                return Err(format!("{name:?} can't be the name of a tool. It takes 1 to {NAME} letters, digits, _ and -."));
            }
            if schema["type"] != "object" {
                return Err(format!("The schema of {name} is not one for an object."));
            }
            let lower = name.to_lowercase();
            let is_there = self.tools.iter().any(|(_, t, _)| t.spec().name.eq_ignore_ascii_case(name));
            if taken.contains(&lower) || is_there || !new.insert(name) {
                return Err(format!("There is a tool called {name} already."));
            }
            if !may(name) {
                return Err(format!("This session may not have a tool called {name}."));
            }
            if self.known.get(name).is_some_and(|k| (&k.description, &k.schema) != (description, schema)) {
                return Err(format!(
                    "The name {name} stood for a tool with another description or other arguments in this session, which the model \
                     may still have. A changed tool needs a new name."
                ));
            }
        }
        for t in tools {
            self.known.insert(t.spec().name.clone(), t.spec().clone());
            let gone = Arc::<AtomicBool>::default();
            self.tools.push((owner.into(), Arc::new(Held(t, gone.clone())), gone));
        }
        Ok(())
    }
}

/// Lets a plugin add tools while the session runs, from [`Registry::shelf`](crate::plugin::Registry::shelf). It does not keep the
/// session alive.
#[derive(Clone)]
pub struct Shelf {
    owner: Arc<str>,
    all: Weak<Shelves>,
}

impl Shelf {
    pub(crate) fn of(all: &Arc<Shelves>, plugin: &str) -> Shelf {
        Shelf { owner: plugin.into(), all: Arc::downgrade(all) }
    }

    /// Adds a tool for the main agent, which hears of it by a notice and loads it with ToolSearch. Says why, if that can't be: the name
    /// is taken, the session may not have the tool, or it is over or has not begun. A name that is free again only stands for a tool
    /// with the same description and arguments.
    pub fn put(&self, tool: Arc<dyn Tool>) -> Result<(), String> {
        let all = self.all.upgrade().ok_or("The session is over.")?;
        let name = tool.spec().name.clone();
        if name.to_lowercase().starts_with("mcp__") {
            return Err(format!("{name} is a name for a tool of an MCP server."));
        }
        all.stock().add(&self.owner, vec![tool])?;
        all.notices.send(format!("There is a new tool now: {name}. Load it with ToolSearch before you call it."));
        Ok(())
    }

    /// The MCP servers that were added while the session runs, as the user agreed to them. For a program that shows them to its user.
    pub fn servers(&self) -> Vec<mcp::Server> {
        self.all.upgrade().map(|a| a.servers()).unwrap_or_default()
    }

    /// Takes such a server away, with its tools. Only for the user, never for the agent. Says whether there was one.
    pub fn end_server(&self, name: &str) -> bool {
        self.all.upgrade().is_some_and(|a| a.end_server(name))
    }

    /// Whether the session is there. Before that it still starts, which can take long and can fail.
    pub fn has_begun(&self) -> bool {
        self.all.upgrade().is_some_and(|a| a.stock().begun.is_some())
    }

    /// Whether the session is over.
    pub fn is_over(&self) -> bool {
        self.all.strong_count() == 0
    }

    /// Takes a tool away that this plugin added. Says whether there was one. A call that runs already goes on.
    pub fn take(&self, name: &str) -> bool {
        let Some(all) = self.all.upgrade() else { return false };
        let mut stock = all.stock();
        let Some(at) = stock.tools.iter().position(|(owner, t, _)| *owner == self.owner && t.spec().name == name) else { return false };
        let gone = stock.tools.remove(at);
        gone.2.store(true, Ordering::SeqCst);
        // The tool may do something of its own when it goes.
        drop(stock);
        drop(gone);
        all.notices.send(format!("The tool {name} is gone. Calls to it do nothing now."));
        true
    }
}
