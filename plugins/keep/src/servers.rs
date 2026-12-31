//! The MCP servers that an agent proposed and the user keeps.
//!
//! A kept one starts with each session, exactly as the user agreed to it, but in a folder of its own and not in the project. There an
//! agent could put files that change what the same command does. Its tools still ask before each call, as any do.

use crate::goals::{notes, Round, What, Whose, Yeses};
use crate::Keep;
use futures::future::BoxFuture;
use misan_harness::decisions::Outcome;
use misan_harness::plugin::{Called, Hooks, Look, Plugin, Registry, Shelf, Then};
use misan_harness::session::Config;
use misan_harness::settings::{display, Decision, Paths, Settings, Subject};
use misan_harness::tools::mcp::{Agreed, At, Server};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Where kept servers start, each in a folder of its name.
pub const FOLDER: &str = "servers";
/// `npx` may have to load the program first.
const CONNECT: Duration = Duration::from_secs(120);

/// A session of the program that is open.
#[derive(Clone)]
pub struct Open {
    shelf: Shelf,
    settings: Arc<Settings>,
    round: Round,
}

impl Open {
    /// What the user agreed to there.
    pub fn yeses(&self) -> Option<Yeses> {
        self.round.yeses()
    }
}

pub type Sessions = Arc<Mutex<Vec<Open>>>;

/// A server that the user keeps, or that they agreed to for a goal.
#[derive(Clone, Deserialize, Serialize)]
pub struct Kept {
    pub name: String,
    #[serde(flatten)]
    at: Where,
    /// The files that it names, with what was in them.
    files: Vec<(PathBuf, String)>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Where {
    Program(Vec<String>),
    Url(String),
}

impl Kept {
    /// Without looking into its files, which can take long. It only serves to tell where it could start.
    fn unread(s: &Server, home: &Path) -> Kept {
        let at = match &s.at {
            At::Command { program, args, .. } => Where::Program(std::iter::once(program).chain(args).cloned().collect()),
            At::Url { url, .. } => Where::Url(url.clone()),
        };
        let mut kept = Kept { name: s.name.clone(), at, files: vec![] };
        for path in kept.names(home).into_iter().filter(|p| p.is_file()) {
            kept.files.push((path, String::new()));
        }
        kept
    }

    fn of(s: &Server, home: &Path) -> Result<Kept, String> {
        let mut kept = Kept::unread(s, home);
        for (path, was) in &mut kept.files {
            *was = stamp(path).map_err(|e| format!("{} can't be read: {e}", path.display()))?;
        }
        Ok(kept)
    }

    pub fn exactly(&self) -> String {
        self.server(Path::new("")).exactly()
    }

    pub fn is(&self, other: &Kept) -> bool {
        self.name == other.name && self.exactly() == other.exactly()
    }

    fn server(&self, home: &Path) -> Server {
        let server = match &self.at {
            Where::Program(all) => {
                let (program, args) = all.split_first().map_or(("", &[][..]), |(p, a)| (p.as_str(), a));
                Server::command(&self.name, program, args)
            }
            Where::Url(url) => Server::url(&self.name, url),
        };
        let folder = matches!(self.at, Where::Program(_)).then(|| home.join(FOLDER).join(&self.name));
        Server { connect_time: CONNECT, deferred: Some(true), proposed: true, folder, ..server }
    }

    /// All that can be a path in its command, also after an option, as in `--config=/a/b`.
    fn words(&self) -> impl Iterator<Item = &str> {
        let all = if let Where::Program(all) = &self.at { &all[..] } else { &[] };
        all.iter().flat_map(|w| [Some(w.as_str()), w.split_once('=').map(|(_, v)| v)]).flatten()
    }

    /// All files and folders that it names, wherever in a word, as in `--config=/a/b` or a line for a shell, and those that lead
    /// up from the folder in which it starts.
    fn names(&self, home: &Path) -> Vec<PathBuf> {
        let Where::Program(all) = &self.at else { return vec![] };
        let folder = home.join(FOLDER).join(&self.name);
        let mut found = vec![];
        for w in all {
            for (i, _) in w.match_indices('/') {
                let rest = &w[i..];
                let end = rest.find(|c: char| c.is_whitespace() || "\"'`,;:|&<>()".contains(c)).unwrap_or(rest.len());
                found.extend([PathBuf::from(rest), PathBuf::from(&rest[..end])]);
            }
            found.extend(w.match_indices("..").map(|(i, _)| folder.join(&w[i..])));
            // Those of Windows, which begin with a letter and a colon.
            let drive = |i: &usize| w[..*i].ends_with(|c: char| c.is_ascii_alphabetic()) && w[*i + 1..].starts_with(['\\', '/']);
            found.extend(w.match_indices(':').map(|(i, _)| i).filter(drive).map(|i| PathBuf::from(&w[i - 1..])));
        }
        found.retain(|p| p.is_absolute() && p.parent().is_some() && p.exists());
        found.sort();
        found.dedup();
        found
    }

    /// A path that only means something in this project. A kept server doesn't start there.
    fn only_there(&self, project: &Path) -> Option<&str> {
        let leads = |w: &&str| [".", ".."].contains(w) || ["./", "../", ".\\", "..\\"].iter().any(|s| w.starts_with(s));
        // An interpreter also takes a folder, a module or a file without its ending, as in `python -m server` and `node server`.
        let runs = self.server(Path::new("")).is_interpreted();
        let is_module = |w: &str| {
            let path = project.join(w.replace('.', "/"));
            project.join(w).exists() || path.is_dir() || ["py", "js", "mjs", "cjs", "ts"].iter().any(|e| path.with_extension(e).is_file())
        };
        let is_there = |w: &&str| leads(w) || project.join(w).is_file() || runs && !w.starts_with('-') && is_module(w);
        self.words().filter(|w| !Path::new(w).is_absolute() && !w.is_empty()).find(is_there)
    }

    /// Says why the user's yes to it can't hold in other sessions.
    fn stays_here(&self, home: &Path, settings: &Settings) -> Option<String> {
        let there = |w: &str| format!("{w} is a path in this project, and it would start elsewhere");
        self.only_there(settings.project()).map(there).or_else(|| self.trouble(home, settings))
    }

    /// Says why it must not start in a session with these settings.
    fn trouble(&self, home: &Path, settings: &Settings) -> Option<String> {
        let server = self.server(home);
        if let Err(e) = server.may_last() {
            return Some(e);
        }
        let line = server.exactly();
        let host = line.split_once("://").and_then(|(_, r)| r.split(['/', '?', '#']).next()).unwrap_or_default();
        let subject = match &self.at {
            Where::Program(_) => Subject::Command(&line),
            // Without the port, as rules for web pages have it.
            Where::Url(_) if host.starts_with('[') => Subject::Host(host.split_inclusive(']').next().unwrap_or_default()),
            Where::Url(_) => Subject::Host(host.split(':').next().unwrap_or_default().trim_end_matches('.')),
        };
        let paths = self.names(home);
        let words: Vec<_> = paths.iter().map(|p| display(p)).collect();
        let denied = settings.decide("McpAdd", &subject, std::slice::from_ref(&server.name)) == Decision::Deny
            || settings.decide_reading(&words).0 == Decision::Deny;
        if denied {
            return Some("your rules deny it".into());
        }
        for (path, word) in paths.iter().zip(&words) {
            let changes = match Paths::of(settings.project(), [word.as_str()]) {
                Ok(p) => settings.may_change(&p) || p.real().iter().any(|p| settings.in_project(p)),
                Err(_) => true,
            };
            if changes || settings.in_project(path) {
                return Some(format!("an agent may change {word} without a question"));
            }
        }
        if let Some(new) = paths.iter().find(|p| p.is_file() && self.files.iter().all(|(f, _)| f != *p)) {
            return Some(format!("{} was not there as you kept it", display(new)));
        }
        // Which of the files there it starts with, and whether that is still the same, can't be told.
        if let Some(folder) = paths.iter().find(|p| p.is_dir()).filter(|_| server.is_interpreted()) {
            return Some(format!("it runs what lies in the folder {}. Name the file there", display(folder)));
        }
        let is_same = |(path, was): &&(PathBuf, String)| was.is_empty() || stamp(path).is_ok_and(|now| now == *was);
        let other = self.files.iter().find(|f| !is_same(f));
        other.map(|(path, _)| format!("{} changed since you kept it. /mcp remove and a new proposal make it right", display(path)))
    }
}

/// Tells the content of a file from every other.
fn stamp(path: &Path) -> io::Result<String> {
    let (mut file, mut all, mut part) = (File::open(path)?, Sha256::new(), vec![0; 1 << 16]);
    loop {
        match file.read(&mut part)? {
            0 => return Ok(all.finalize().iter().map(|b| format!("{b:02x}")).collect()),
            n => all.update(&part[..n]),
        }
    }
}

/// Notes the session and what the user agrees to there, and tells the user which servers did not start.
struct Here {
    keep: Keep,
    round: Round,
    left_out: Vec<String>,
}

/// Notes a server right after the yes, so that it holds for a goal also once this session is over, and only for what the files are now.
struct Notes(Keep);

impl Hooks for Notes {
    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async move {
            if call.tool == "McpAdd" && call.ran && !call.error {
                let keep = self.0.clone();
                // It reads whole programs.
                let _ = tokio::task::spawn_blocking(move || keep.notes_servers()).await;
            }
            Then::GoOn
        })
    }
}

impl Plugin for Here {
    fn name(&self) -> &str {
        "keep"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        for text in &self.left_out {
            to.events().tell(text, json!({"left_out": text}));
        }
        let open = Open { shelf: to.shelf(), settings: to.settings().clone(), round: self.round.clone() };
        let mut all = self.keep.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|o| !o.shelf.is_over());
        all.push(open.clone());
        drop(all);
        to.hooks(Notes(self.keep.clone()));
        let home = self.keep.home.clone();
        // It is asked about each time anyway. This only says what else the yes is for.
        to.asks(move |look: &Look| {
            let server = Some(look).filter(|l| l.tool == "McpAdd").and_then(|l| Server::proposed_by(l.input, l.project))?;
            let kept = Kept::unread(&server, &home);
            let other = open.round.has_other(&kept).then(|| "the goal has another server of that name".into());
            open.round.about_server(other.or_else(|| kept.stays_here(&home, &open.settings)))
        });
        Ok(())
    }
}

impl Keep {
    /// Lets the agent of this session propose MCP servers, and starts those that the user agreed to for it.
    pub(crate) fn serves_as(&self, c: &mut Config, round: Round) {
        c.mcp_add = true;
        let mut left_out = vec![];
        match self.servers.all::<Kept>() {
            Ok(all) => {
                for kept in all {
                    match kept.trouble(&self.home, &c.settings) {
                        None => c.mcp.push(kept.server(&self.home)),
                        Some(why) => left_out.push(format!("The MCP server {}, which you keep, did not start: {why}.", kept.name)),
                    }
                }
            }
            Err(e) => left_out.push(format!("The MCP servers that you keep did not start. {e}")),
        }
        if let Whose::Worker(goal, _) = round.whose {
            self.notes_servers();
            for given in round.goals.servers(goal) {
                let server = given.server(&self.home);
                let same = c.mcp.iter().chain(c.mcp_agreed.iter().map(|a| &a.server)).find(|s| s.name == server.name);
                let why = match same {
                    Some(s) if s.exactly() == server.exactly() => continue,
                    Some(_) => Some("there is another one of that name".into()),
                    None => given.stays_here(&self.home, &c.settings),
                };
                match why {
                    None => {
                        let round = round.clone();
                        c.mcp_agreed.push(Agreed { server, holds: Arc::new(move || round.has(&given)) });
                    }
                    Some(why) => left_out.push(format!("The MCP server {} did not start for this worker of goal {goal}: {why}.", given.name)),
                }
            }
        }
        c.plugins.push(Arc::new(Here { keep: self.clone(), round, left_out }));
    }

    pub(crate) fn open(&self) -> Vec<Open> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The yeses of the session in which the user is.
    pub(crate) fn of_the_user(&self) -> Option<Yeses> {
        let of = |o: Open| if let Whose::User(yeses) = o.round.whose { Some(yeses) } else { None };
        self.open().into_iter().filter(|o| o.shelf.has_begun()).filter_map(of).next_back()
    }

    /// Notes the servers that were added in the open sessions, as their files are now. What can't be read is asked about again.
    fn notes_servers(&self) {
        for o in self.open() {
            let Some(yeses) = o.yeses() else { continue };
            let is_new = |s: &Server| Some(Kept::unread(s, &self.home)).is_some_and(|k| !o.round.has(&k) && !(o.round.is_worker() && o.round.has_other(&k)));
            for s in o.shelf.servers().iter().filter(|s| is_new(s)) {
                if let Ok(kept) = Kept::of(s, &self.home) {
                    let is_there = || o.shelf.servers().iter().any(|now| now.name == s.name && now.exactly() == s.exactly());
                    notes(&yeses, kept, is_there);
                }
            }
        }
    }

    /// Those that were added in the open sessions, each with the settings there.
    fn added(&self) -> Vec<(Server, Shelf, Arc<Settings>)> {
        let of = |o: Open| -> Vec<_> { o.shelf.servers().into_iter().map(|s| (s, o.shelf.clone(), o.settings.clone())).collect() };
        self.open().into_iter().flat_map(of).collect()
    }

    /// The servers that agents proposed, for the user. This changes nothing.
    pub fn list_servers(&self) -> Result<String, String> {
        let kept = self.servers.all::<Kept>()?;
        let is_kept = |s: &Server| kept.iter().any(|k| k.name == s.name && k.server(&self.home).exactly() == s.exactly());
        let line = |k: &Kept| format!("{}, starts with each session: {}", k.name, k.server(&self.home).exactly());
        let mut lines: Vec<_> = kept.iter().map(line).collect();
        // What a worker got by a yes for its goal is named with the goal.
        let of = |o: &Open| o.shelf.servers().into_iter().filter(|s| !o.round.is_worker() || !o.round.has(&Kept::unread(s, &self.home))).collect::<Vec<_>>();
        let added = self.open().iter().flat_map(of).filter(|s| !is_kept(s)).collect::<Vec<_>>();
        lines.extend(added.iter().map(|s| format!("{}, until this session ends: {}", s.name, s.exactly())));
        for s in self.goals.all_servers() {
            let goals = self.goals.with(|g| g.has_server(&s)).unwrap_or_default();
            lines.push(format!("{}, for the workers of {goals} until that ends: {}", s.name, s.exactly()));
        }
        if lines.is_empty() {
            lines.push("There is no MCP server that an agent proposed.".into());
        }
        Ok(lines.join("\n"))
    }

    /// Does what the user typed after `/mcp`, and gives what to tell them. Never for an agent.
    pub fn for_servers(&self, typed: &str) -> Result<String, String> {
        match typed.split_whitespace().collect::<Vec<_>>()[..] {
            [] => Ok(format!(
                "{}\n\n/mcp show NAME shows what one is, /mcp keep NAME starts one with each later session, and /mcp remove NAME takes one \
                 away.",
                self.list_servers()?
            )),
            ["show", name] => self.show_server(&full(name)),
            ["keep", name] => self.keep_server(&full(name)),
            ["remove", name] => self.remove_server(&full(name)),
            _ => Err("Say /mcp, or /mcp with show, keep or remove and the name of a server.".into()),
        }
    }

    /// The one of this name. Two conversations can each have another one.
    fn one_added(&self, name: &str) -> Result<(Server, Arc<Settings>), String> {
        let mut all = self.added().into_iter().filter(|(s, ..)| s.name == name);
        let (first, _, settings) = all.next().ok_or_else(|| none(name))?;
        if all.any(|(s, ..)| s.exactly() != first.exactly()) {
            return Err(format!("Two open conversations have different servers called {name}. /mcp shows both."));
        }
        Ok((first, settings))
    }

    fn show_server(&self, name: &str) -> Result<String, String> {
        let kept = self.servers.all::<Kept>()?.into_iter().find(|k| k.name == name).map(|k| k.server(&self.home));
        kept.map_or_else(|| self.one_added(name).map(|(s, _)| s), Ok).map(|s| told(&s))
    }

    fn keep_server(&self, name: &str) -> Result<String, String> {
        if self.servers.all::<Kept>()?.iter().any(|k| k.name == name) {
            return Err(format!("You keep a server {name} already. /mcp remove {name} takes that away first."));
        }
        let (server, settings) = self.one_added(name)?;
        let kept = Kept::of(&server, &self.home)?;
        if let Some(word) = kept.only_there(settings.project()) {
            return Err(format!("{name} can't be kept: {word} is a path in this project, and a kept server starts elsewhere. It needs whole paths."));
        }
        if let Some(why) = kept.trouble(&self.home, &settings) {
            return Err(format!("{name} can't be kept: {why}."));
        }
        let what = json!(kept).to_string();
        if !self.was_shown(format!("server {name}"), &what) {
            let folder = match kept.at {
                Where::Program(_) => "\nIt starts in a folder of its own then and not in the project, so it needs whole paths. It has all your \
                                      rights, and the questions about the agent's calls don't cover what it does by itself.",
                Where::Url(_) => "",
            };
            return Ok(format!(
                "{}{folder}\n\nIt starts with each later session, and without a question, if you type the same once more: /mcp keep {name}",
                told(&server)
            ));
        }
        let input = json!({"name": name, "server": server.exactly()});
        self.servers.change(|all: &mut Vec<Kept>| {
            if all.iter().all(|k| k.name != name) {
                all.push(kept);
            }
        })?;
        let said = format!(
            "{name} starts with each later session, exactly like this. Its tools still ask before they run, unless one of your rules allows \
             them. /mcp remove {name} takes it away."
        );
        Ok(self.noted("/mcp keep", input, Outcome::Allowed, said))
    }

    fn remove_server(&self, name: &str) -> Result<String, String> {
        // From the sessions first, see `notes`.
        let ended = self.added().into_iter().filter(|(_, shelf, _)| shelf.end_server(name)).count() > 0;
        let in_goals = self.takes_back(What::Server(name));
        let mut had = false;
        self.servers.change(|all: &mut Vec<Kept>| {
            let before = all.len();
            all.retain(|k| k.name != name);
            had = all.len() < before;
        })?;
        let said = match (had || in_goals, ended) {
            (_, true) => format!("{name} is gone."),
            (true, false) => format!("{name} does not start any more. If this session began with it, it is there until the session ends."),
            (false, false) => return Err(none(name)),
        };
        Ok(self.noted("/mcp remove", json!({ "name": name }), Outcome::Refused, said))
    }
}

/// The name as sessions have it.
fn full(name: &str) -> String {
    if name.starts_with("added-") { name.into() } else { format!("added-{name}") }
}

fn none(name: &str) -> String {
    format!("There is no MCP server {name} that an agent proposed. /mcp shows all.")
}

/// All that says which server this is.
fn told(s: &Server) -> String {
    match &s.at {
        At::Command { program, args, .. } => {
            let args: String = args.iter().map(|a| format!("\n  {a:?}")).collect();
            format!("{} is this program.\nProgram: {program}\nArguments:{}", s.name, if args.is_empty() { " none" } else { &args })
        }
        At::Url { url, .. } => format!("{} is at this address: {url}", s.name),
    }
}
