//! What agents bring into their sessions, for the user: the tools that they wrote and the MCP servers that they proposed. The user
//! can look at them, remove them, and keep a yes to one for later sessions.
//!
//! A yes that lasts is made here by the user, and nowhere else. No tool offers it, no agent can change the files that hold it, and it is
//! tied to what the user was shown: the exact text of a tool, or the exact program with its arguments, or address. A program puts it
//! together with one [`Keep`] for each home:
//!
//! ```no_run
//! # fn f(mut config: misan_harness::session::Config) -> Result<(), String> {
//! let keep = misan_plugin_keep::Keep::new("/home/me/.misan");
//! keep.keeps_from(&mut config.settings);
//! keep.joins(&mut config);
//! // What the user types after /tools and /mcp.
//! println!("{}", keep.for_tools("")?);
//! # Ok(()) }
//! ```

mod book;
mod goals;
mod servers;

use book::Book;
use goals::{Goals, Round, What, Whose};
use misan_harness::decisions::{Outcome, Outside};
use misan_harness::session::Config;
use misan_harness::settings::{display, Settings};
use misan_harness::store::Store;
use misan_plugin_own_tools::{remove, saved, OwnTools, Saved, Turns};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

/// The user's yes to a tool.
#[derive(Deserialize, Serialize)]
struct Yes {
    name: String,
    version: u64,
    fingerprint: String,
}

/// All of this for one home. Copies share it.
#[derive(Clone)]
pub struct Keep {
    home: PathBuf,
    texts: Book,
    servers: Book,
    /// What the user was shown last under each name, since a yes can only be kept for that.
    shown: Arc<Mutex<HashMap<String, String>>>,
    sessions: servers::Sessions,
    goals: Goals,
    /// Where the history of decisions is.
    store: Arc<Mutex<Option<Store>>>,
}

impl Keep {
    /// Everything lies in this folder, which must not lie in a project. Nothing is made there before it is needed.
    pub fn new(home: impl Into<PathBuf>) -> Keep {
        let home = home.into();
        let book = |name: &str, head| Book { file: home.join("kept").join(name), head };
        let texts = book("tools.txt", "The tools by agents that run without a question. /tools changes this.");
        let servers = book("servers.txt", "The MCP servers proposed by agents that start with each session. /mcp changes this.");
        Keep { texts, servers, shown: Arc::default(), sessions: Arc::default(), goals: Goals::default(), store: Arc::default(), home }
    }

    /// Has the history of decisions in this store say what the user keeps and takes back with commands.
    pub fn notes_in(&self, store: &Store) {
        *self.store.lock().unwrap_or_else(PoisonError::into_inner) = Some(store.clone());
    }

    /// Notes it once it is done, and gives what to tell the user.
    fn noted(&self, what: &str, input: Value, decided: Outcome, said: String) -> String {
        // Not for as long as the database needs.
        let store = self.store.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let done = store.map_or(Ok(()), |s| s.note_decision(&Outside::user(what, &input, decided)));
        done.err().map(|e| format!("{said}\nBut the history of decisions could not note it: {e}")).unwrap_or(said)
    }

    fn folder(&self) -> PathBuf {
        self.home.join("tools")
    }

    /// Lets the agent of a session in which the user types write tools and propose MCP servers, and starts the servers that the user keeps.
    /// Tools can also change files and run commands, each time as if the agent did it itself. Call it once all rules of the user are in the
    /// settings, since what they deny doesn't start.
    pub fn joins(&self, c: &mut Config) {
        self.round(c, Whose::User(Arc::default()));
    }

    /// The same without the tools that agents wrote.
    pub fn serves(&self, c: &mut Config) {
        self.serves_as(c, Round { goals: self.goals.clone(), whose: Whose::User(Arc::default()) });
    }

    /// The same for an agent that works on a goal: a worker of this goal, or with none another agent of any goal, such as the planner. What
    /// the user agreed to in the session in which they [began](Keep::begins) the goal, and what they agreed to when one of its workers
    /// asked, all workers have without a question until the goal [is over](Keep::is_over).
    pub fn joins_goal(&self, c: &mut Config, worker_of: Option<i64>) {
        self.round(c, self.goals.whose(worker_of));
    }

    /// The same without the tools that agents wrote.
    pub fn serves_goal(&self, c: &mut Config, worker_of: Option<i64>) {
        self.serves_as(c, Round { goals: self.goals.clone(), whose: self.goals.whose(worker_of) });
    }

    /// The same for a worker in a container: its tools make their calls there, as `turns` says, and it has no servers, which would run outside of it. From
    /// here on the question about a server says so. Gives the names of the tools, for a session that only has those of a list.
    pub fn joins_inside(&self, c: &mut Config, worker_of: i64, turns: Turns) -> Vec<String> {
        self.goals.in_containers();
        let round = Round { goals: self.goals.clone(), whose: self.goals.whose(Some(worker_of)) };
        let tools = self.tools().along_with(Arc::new(round)).turning(turns);
        let names = tools.names();
        c.plugins.push(Arc::new(tools));
        names
    }

    /// Workers of goals work in containers in this program, or some of them. For a program that knows it before the first one does.
    pub fn has_containers(&self) {
        self.goals.in_containers();
    }

    fn round(&self, c: &mut Config, whose: Whose) {
        let round = Round { goals: self.goals.clone(), whose };
        c.plugins.push(Arc::new(self.tools().along_with(Arc::new(round.clone()))));
        self.serves_as(c, round);
    }

    /// The user can begin goals in this program, so each question from now on says that a yes holds for their workers too.
    pub fn has_goals(&self) {
        self.goals.can_begin();
    }

    /// The user began this goal in the session that they are in, which is the one that began last, or went on with it there. If it isn't over,
    /// what they agreed to where it began stays what counts.
    pub fn begins(&self, goal: i64) {
        if let Some(yeses) = self.of_the_user() {
            self.goals.begins(goal, yeses);
        }
    }

    /// The goal ended, however it did. If the user goes on with it later, that is as if they began it then.
    pub fn is_over(&self, goal: i64) {
        self.goals.is_over(goal);
    }

    /// The tools that agents write, as a plugin for one session.
    fn tools(&self) -> OwnTools {
        let texts = self.texts.clone();
        // One that can't be read holds no yes.
        let is_kept = move |print: &str| texts.all::<Yes>().unwrap_or_default().iter().any(|y| y.fingerprint == print);
        OwnTools::new(self.folder()).that_can_act().keeping_by(is_kept)
    }

    /// Keeps all agents from changing what the user keeps, and has them ask before they change a tool. For each session that could reach
    /// the home, also one without the rest of this.
    pub fn keeps_from(&self, settings: &mut Settings) {
        settings.close(&self.texts.file);
        settings.guard(&self.home.join(servers::FOLDER));
        self.tools().keeps_from(settings);
    }

    /// Whether the user was shown just this under the name already. If not, they are now.
    fn was_shown(&self, name: String, what: &str) -> bool {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner).insert(name, what.into()).is_some_and(|w| w == what)
    }

    /// Has the user see everything anew before they can keep it, since what was given last did not reach them.
    pub fn was_not_shown(&self) {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// The versions of all tools, each tool's newest last, and what is wrong with others.
    fn all(&self) -> (Vec<Saved>, Vec<String>) {
        let (fine, wrong): (Vec<_>, Vec<_>) = saved(&self.folder()).into_iter().partition(Result::is_ok);
        (fine.into_iter().flatten().collect(), wrong.into_iter().filter_map(Result::err).collect())
    }

    /// The tools that there are, for the user. This changes nothing.
    pub fn list_tools(&self) -> String {
        let ((all, wrong), kept) = (self.all(), self.texts.all::<Yes>());
        let is_kept = |s: &Saved| kept.as_ref().is_ok_and(|k| k.iter().any(|y| y.fingerprint == s.fingerprint));
        let newest = all.iter().enumerate().filter(|(i, s)| all.get(i + 1).is_none_or(|next| next.name != s.name));
        let line = |(_, s): (usize, &Saved)| {
            let asks = if is_kept(s) { "runs without a question" } else { "asks once in each session" };
            let goals = self.goals.with(|g| g.has_text(&s.fingerprint)).filter(|_| !is_kept(s));
            let but = goals.map(|g| format!(", but not for the workers of {g} until that ends")).unwrap_or_default();
            format!("{}, version {}, {asks}{but}: {}", s.name, s.version, s.about)
        };
        let mut lines: Vec<_> = newest.map(line).collect();
        if lines.is_empty() {
            lines.push("There is no tool that an agent wrote.".into());
        }
        lines.extend(wrong);
        lines.extend(kept.err());
        lines.join("\n")
    }

    /// The whole text of a tool, for the user: its newest version, or this one. This changes nothing.
    pub fn show_tool(&self, name: &str, version: Option<u64>) -> Result<String, String> {
        let s = self.one(name, version)?;
        Ok(format!("Version {}\n{}", s.version, s.text))
    }

    fn one(&self, name: &str, version: Option<u64>) -> Result<Saved, String> {
        let (all, wrong) = self.all();
        let name = if name.starts_with("own_") { name.into() } else { format!("own_{name}") };
        let found = all.into_iter().rfind(|s| s.name == name && version.is_none_or(|v| v == s.version));
        let why = || wrong.iter().find(|w| w.contains(&name)).cloned();
        found.ok_or_else(|| why().unwrap_or_else(|| format!("There is no such version of {name}, or no such tool. /tools shows all.")))
    }

    /// Does what the user typed after `/tools`, and gives what to tell them. Never for an agent.
    pub fn for_tools(&self, typed: &str) -> Result<String, String> {
        let words: Vec<_> = typed.split_whitespace().collect();
        let number = |v: &str| v.parse().map(Some).map_err(|_| format!("{v} is no version. That is a number, such as 2."));
        match words[..] {
            [] => Ok(format!(
                "{}\n\n/tools show NAME [VERSION] shows all of one, /tools keep NAME [VERSION] lets that text run without a question from \
                 now on, /tools ask NAME takes that back, and /tools remove NAME takes the tool away.",
                self.list_tools()
            )),
            ["show", name] => self.show_tool(name, None),
            ["show", name, v] => self.show_tool(name, number(v)?),
            ["keep", name] => self.keep_tool(name, None),
            ["keep", name, v] => self.keep_tool(name, number(v)?),
            ["ask", name] => {
                let said = self.ask_again(name)?;
                Ok(self.noted("/tools ask", json!({ "name": name }), Outcome::Refused, said))
            }
            ["remove", name] => {
                let to = remove(&self.folder(), name)?;
                let kept = self.ask_again(name).err().filter(|_| self.texts.all::<Yes>().is_err());
                let more = kept.map(|e| format!("\nBut your yes to it could not be taken back: {e}")).unwrap_or_default();
                let said = format!("It is gone, and can't be used any more. Its files are in {} now.{more}", display(&to));
                Ok(self.noted("/tools remove", json!({ "name": name }), Outcome::Refused, said))
            }
            _ => Err("Say /tools, or /tools with show, keep, ask or remove and the name of a tool.".into()),
        }
    }

    fn keep_tool(&self, name: &str, version: Option<u64>) -> Result<String, String> {
        let s = self.one(name, version)?;
        let what = format!("{} version {}", s.name, s.version);
        if self.texts.all::<Yes>()?.iter().any(|y| y.fingerprint == s.fingerprint) {
            return Ok(format!("{what} runs without a question already."));
        }
        if !self.was_shown(what.clone(), &s.fingerprint) {
            return Ok(format!(
                "Version {}\n{}\n\nThis runs without a question in all later sessions if you type the same once more: /tools keep {} {}",
                s.version, s.text, s.name, s.version
            ));
        }
        self.texts.change(|all: &mut Vec<Yes>| {
            all.push(Yes { name: s.name.clone(), version: s.version, fingerprint: s.fingerprint.clone() });
        })?;
        let said = format!(
            "{what} runs without a question from now on, as long as not one byte of it changes. What it does is still asked about as if \
             the agent did it itself. /tools ask {} takes this back.",
            s.name
        );
        // With the text, since a file can be another one later.
        let input = json!({"name": s.name, "version": s.version, "text": s.text});
        Ok(self.noted("/tools keep", input, Outcome::Allowed, said))
    }

    /// Has all open sessions and all goals ask again about this. Says whether one had a yes.
    fn takes_back(&self, what: What) -> bool {
        let had = self.goals.takes_back(what);
        self.open().iter().filter_map(|o| o.yeses()).fold(had, |had, y| goals::takes_back(&y, what) || had)
    }

    fn ask_again(&self, name: &str) -> Result<String, String> {
        let was_open = self.takes_back(What::Tool(name.strip_prefix("own_").unwrap_or(name)));
        let name = if name.starts_with("own_") { name.into() } else { format!("own_{name}") };
        let mut had = false;
        self.texts.change(|all: &mut Vec<Yes>| {
            let before = all.len();
            all.retain(|y| y.name != name);
            had = all.len() < before;
        })?;
        if !had && !was_open {
            return Err(format!("There is no yes to {name}. /tools shows all tools."));
        }
        Ok(format!("{name} asks again, also in the sessions that are open now and for goals."))
    }
}
