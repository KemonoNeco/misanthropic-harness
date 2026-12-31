//! The tools with which models work on a task. Each hands something in, and the graph and the program decide what comes of it.
//!
//! - **None of them** can change a goal of the user, a proof, a budget or the state of the task, or lift a limit. Only a planner closes a goal, by a
//!   fact that it names, and never one of which a test did not pass. They only reach their own task, and to read the earlier ones that the user named.
//! - **Every text** is kept with the folders that the session had read from, and whether it had heard others ([`Seen`]). A session only gets
//!   what it may see of that, and what it gets counts as read by it. What it only seems to have read, such as a folder that a command
//!   names, marks its texts but opens nothing.
//! - They change nothing outside of the harness, so they don't ask. All that other agents get to read of it passes the guard as a text for
//!   another agent, so a call that was declined can't be handed on.

use crate::calls::name_of;
use crate::claims::may_write;
use crate::forbids::{parts, place, quote, sum_of, Held, Quote};
use crate::overview::{self, Sight};
use crate::search::{Marks, Search};
use crate::{mark, note, Claim, Claimed, Error, Goals, Kind, Lead, Left, LimitState, NewNode, NodeId, Pointer, Role, Shows, State, Tie};
use crate::{Task, TaskId, View, What, Words};
use futures::future::BoxFuture;
use misan_harness::effects::changed_files;
use misan_harness::guard::Job;
use misan_harness::model::Model;
use misan_harness::named::{folders, is_device, names_all};
use misan_harness::plugin::{self, Hooks, Look, Plugin, Registry};
use misan_harness::talk::What as Part;
use misan_harness::tools::{args, blocking, cut, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The most bytes of a text. A longer one is refused as a whole, so nothing of it is lost unseen.
pub(crate) const TEXT: usize = 10_000;
/// How many calls are named to a model that gave none, or a wrong one.
const CALLS: i64 = 5;
fn is_on_network(what: &str) -> bool {
    matches!(what, "service" | "endpoint" | "operation")
}

/// An address without its method, its scheme and what is said behind it, such as `shop.example/orders`.
fn address(name: &str) -> &str {
    let name = name.split_once(' ').filter(|(m, _)| m.len() < 8 && m.bytes().all(|b| b.is_ascii_uppercase())).map_or(name, |(_, n)| n);
    let name = name.split_once("://").map_or(name, |(_, n)| n);
    name.split(' ').next().unwrap_or(name).trim_end_matches('/')
}

/// What this address is below, by the longest one of these.
fn above<'a>(name: &str, all: &'a [(String, String)]) -> Option<&'a (String, String)> {
    let own = address(name);
    let is_below = |o: &str| !o.is_empty() && own.strip_prefix(o).is_some_and(|r| r.starts_with(['/', ':', '?']));
    all.iter().filter(|(_, n)| is_below(address(n))).max_by_key(|(_, n)| address(n).len())
}

/// The most leads that come with one fact, so that nobody hands in a whole list of files for others to follow.
const MOST_LEADS: usize = 40;
/// What work and facts can be for.
const OF: &[Kind] = &[Kind::Goal, Kind::Criterion, Kind::Item];

/// The tools of one session for a task, as a plugin. It also keeps the session to the limits of the user. Copies are the same.
#[derive(Clone)]
pub struct Tools {
    task: Task,
    who: Role,
    claim: Option<Arc<Claim>>,
    seen: Seen,
    held: Held,
    claimed: Arc<Mutex<Option<Claimed>>>,
    reaches: Option<Reaches>,
}

/// Hands what a call of the planner says to the worker of this item, or says why not. The folders are those that the text can be from.
pub(crate) type Reaches = Arc<dyn Fn(NodeId, &[PathBuf], &Job) -> Result<(), String> + Send + Sync>;

impl Goals {
    /// The tools for a session with this role and this model. How much the model can hold decides how long an overview is, and one that isn't
    /// on this computer only gets texts from the project, from folders of [`Tools::knows`], and of its own, unless [`Tools::shows`] says
    /// otherwise. A session that can change to a model elsewhere needs that too.
    pub fn tools(&self, task: TaskId, who: Role, model: Arc<dyn Model>) -> Result<Tools, Error> {
        let name = match who {
            Role::Alone => "agent",
            Role::Planner => "planner",
            Role::Worker(_) => "worker",
            Role::Checks => "checker",
        };
        let Some(task) = self.task(task, name)? else { return crate::wrong(format!("There is no task {task}.")) };
        let held = Held::new(task.view());
        // A session for the task works there, so it may see that folder.
        let project = PathBuf::from(task.view().info()?.project);
        let open: BTreeSet<_> = project.canonicalize().into_iter().collect();
        let now = Arc::new(Mutex::new(Known { read: open.clone(), open, agreed: BTreeSet::new(), wrote: BTreeSet::new(), state: None }));
        Ok(Tools { task, who, claim: None, seen: Seen { model, shows: None, now }, held, claimed: Arc::default(), reaches: None })
    }
}

impl Tools {
    /// The claim of a worker. All that they write goes through it, so one that lost the item writes nothing.
    pub fn holds(mut self, claim: Arc<Claim>) -> Tools {
        self.claim = Some(claim);
        self
    }

    /// Who decides which folders the session may hear of. A session on this computer needs that too if one of its helper models is elsewhere,
    /// since those see the conversation.
    pub fn shows(mut self, shows: Shows) -> Tools {
        self.seen.shows = Some(shows);
        self
    }

    /// The session knows what is in these folders, such as through the text that it begins with or from its memory. So it may get
    /// more from there. Its own reading is seen here, but opens nothing: a call that names a folder doesn't show that the model may know all
    /// that is in it.
    pub fn knows(&self, folders: &[PathBuf]) {
        self.seen.count(folders, true);
    }

    /// The overview that a session of this role would get now. Hand it on only as a text of others, and note its folders before.
    pub fn overview(&self) -> Result<Words, Error> {
        let (may, wrote) = (|f: &[PathBuf]| self.seen.may(f), |t: &str| self.seen.wrote(t));
        overview::overview(self.task.view(), overview::room(self.seen.model.window()), self.own_item(), &mut Sight::new(&may, &wrote))
    }

    fn own_item(&self) -> Option<NodeId> {
        if let Role::Worker(item) = self.who { Some(item) } else { None }
    }

    /// With this, a planner can write to a worker that is at an item.
    pub(crate) fn reaches(self, reaches: Reaches) -> Tools {
        Tools { reaches: Some(reaches), ..self }
    }

    /// What the workers that did at least so many steps for their item did last, as far as this session may see it.
    pub(crate) fn at_work(&self, least: i64) -> Result<Words, Error> {
        crate::search::at_work(self.view(), least, overview::room(self.seen.window()), &self.seen)
    }

    /// The folders that the session had to do with so far.
    pub(crate) fn read(&self) -> Vec<PathBuf> {
        self.seen.all()
    }

    /// The tool that shows the record, for an agent that only judges.
    pub(crate) fn looker(&self) -> Arc<dyn Tool> {
        Arc::new(GoalTool { which: Which::Look, spec: Which::Look.spec(self.who, &[]), with: self.clone(), marks: None })
    }

    /// Whether the session may get a text from these folders. If so, it counts as having read there.
    pub(crate) fn may_see(&self, folders: &[PathBuf]) -> bool {
        self.seen.may(folders).is_ok()
    }

    /// Takes what the agent said last about a goal that it believes to be reached. The proof has to show it.
    pub fn claimed(&self) -> Option<Claimed> {
        self.claimed.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl Plugin for Tools {
    fn name(&self) -> &str {
        "goals"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        if let Role::Worker(item) = self.who {
            if self.claim.as_ref().is_none_or(|c| c.item() != item) {
                let why = format!("A worker needs the claim of their item {item}.");
                return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
            }
        }
        self.seen.register(to);
        self.held.register(to)?;
        to.hooks(Watch { seen: self.seen.clone(), held: self.held.clone(), session: to.session().into() });
        let marks = Marks::new(self.task.clone(), self.seen.clone(), to.session(), to.settings().project());
        // What the session begins with counts too.
        marks.save().map_err(io::Error::other)?;
        to.hooks(marks.clone());
        to.main_tool(Search::new(self.task.clone(), self.seen.clone(), marks.clone(), matches!(self.who, Role::Worker(_))));
        let whats: Vec<_> = self.view().brings.iter().map(|e| e.what().to_string()).collect();
        for which in Which::ALL {
            if which.is_for(self.who) {
                to.main_tool(GoalTool { which, spec: which.spec(self.who, &whats), with: self.clone(), marks: Some(marks.clone()) });
                if !matches!(which, Which::Look | Which::Suggest) {
                    to.saves(which.name());
                }
            }
        }
        Ok(())
    }
}

/// Which folders a session had to do with, and which it may hear of.
#[derive(Clone)]
pub(crate) struct Seen {
    model: Arc<dyn Model>,
    shows: Option<Shows>,
    now: Arc<Mutex<Known>>,
}

struct Known {
    /// Where the session read, also by a guess. It marks what the session writes, so here too much is better than too little.
    read: BTreeSet<PathBuf>,
    /// From where the session may get texts, also from below. Never by a guess.
    open: BTreeSet<PathBuf>,
    /// Those that [`Shows`] agreed to, each for itself. Asked again when the session goes on later.
    agreed: BTreeSet<PathBuf>,
    /// The checksums of what the session wrote. It knows that already, wherever it is from.
    wrote: BTreeSet<String>,
    /// Goes on with the session.
    state: Option<plugin::State>,
}

/// The names of these in what is saved with the session, beside what else this plugin keeps there.
const READ: &str = "read";
const OPEN: &str = "open";
const WROTE: &str = "wrote";

/// Adds those that are not in one of the set already. True if one is new.
fn add(to: &mut BTreeSet<PathBuf>, folders: &[PathBuf]) -> bool {
    let before = to.len();
    for f in folders {
        if !is_in(to, f) {
            to.insert(f.clone());
        }
    }
    to.len() > before
}

fn is_in(all: &BTreeSet<PathBuf>, folder: &Path) -> bool {
    all.iter().any(|k| folder.starts_with(k))
}

impl Known {

    fn save(&self) {
        let Some(state) = &self.state else { return };
        let mut all = state.get().filter(Value::is_object).unwrap_or_else(|| json!({}));
        // A path that is no text can't be read by a tool either.
        let texts = |all: &BTreeSet<PathBuf>| json!(all.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>());
        (all[READ], all[OPEN], all[WROTE]) = (texts(&self.read), texts(&self.open), json!(self.wrote));
        state.set(all);
    }
}

impl Seen {
    fn now(&self) -> MutexGuard<'_, Known> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn register(&self, to: &Registry) {
        let state = to.state();
        let saved = state.get().unwrap_or_default();
        let list = |name: &str| saved.get(name).and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok()).unwrap_or_default();
        let project = to.settings().project();
        let folders = |name: &str| list(name).into_iter().map(PathBuf::from).chain([project.into()]).collect::<Vec<_>>();
        let mut now = self.now();
        now.state = Some(state);
        add(&mut now.read, &folders(READ));
        add(&mut now.open, &folders(OPEN));
        now.wrote.extend(list(WROTE));
        now.save();
    }

    /// Notes that the session had to do with these, and with `open` that it may get texts from there. Saved before it gets to know anything
    /// from there.
    fn count(&self, folders: &[PathBuf], open: bool) {
        let mut now = self.now();
        let (new, opens) = (add(&mut now.read, folders), open && add(&mut now.open, folders));
        if new || opens {
            now.save();
        }
    }

    /// Notes a text of the session, as it will be kept.
    fn writes(&self, text: &str) {
        let mut now = self.now();
        if now.wrote.insert(sum_of(text)) {
            now.save();
        }
    }

    /// Whether the session wrote just this.
    fn wrote(&self, text: &str) -> bool {
        self.now().wrote.contains(&sum_of(text))
    }

    /// How much its model can hold.
    pub fn window(&self) -> Option<u64> {
        self.model.window()
    }

    /// Whether it had to do with these already or may see all, without asking for it and without a note.
    pub fn has(&self, folders: &[PathBuf]) -> bool {
        let now = self.now();
        let is_free = self.shows.is_none() && self.model.is_local();
        is_free || folders.iter().all(|f| is_in(&now.open, f) || now.agreed.contains(f))
    }

    /// Whether it had to do with all of these already, so that a text from there adds nothing to what it writes.
    pub fn knows(&self, folders: &[PathBuf]) -> bool {
        let now = self.now();
        folders.iter().all(|f| is_in(&now.open, f) || now.agreed.contains(f))
    }

    pub fn all(&self) -> Vec<PathBuf> {
        self.now().read.iter().cloned().collect()
    }

    /// Whether the session may get a text from these folders. If so, it counts as having read there.
    pub fn may(&self, folders: &[PathBuf]) -> Result<(), String> {
        let new: Vec<PathBuf> = {
            let now = self.now();
            folders.iter().filter(|f| !is_in(&now.open, f) && !now.agreed.contains(*f)).cloned().collect()
        };
        if new.is_empty() {
            return Ok(());
        }
        match &self.shows {
            Some(shows) => shows(&new)?,
            None if self.model.is_local() => {}
            None => return Err("This model is not on this computer, and these folders are outside of the project.".into()),
        }
        self.count(&new, false);
        self.now().agreed.extend(new);
        Ok(())
    }
}

fn outside(name: &str) -> String {
    format!("{name} lies outside of what the user allowed, so nobody can follow it. It waits for them.")
}

pub(crate) fn folder_of(path: &Path) -> PathBuf {
    if path.is_dir() { path.into() } else { path.parent().unwrap_or(path).into() }
}

/// The folders that a command names. Only a guess, since a program can read what doesn't stand there.
pub(crate) fn named(command: &str, project: &Path) -> Vec<PathBuf> {
    let home = std::env::home_dir().unwrap_or_default();
    let mut found = vec![];
    for word in command.split(|c: char| c.is_whitespace() || "\"'`;|&<>(){},=@".contains(c)).filter(|w| !w.is_empty()) {
        let word = word.replace('\\', "/");
        // An option can have a path right behind it, and an address of a file one after its name. The slash in `src/bin` begins none.
        let starts = [Some(0), word.find('/').filter(|_| word.starts_with('-')), word.find('~'), word.find(".."), word.find(':').map(|i| i + 1)];
        for part in starts.into_iter().flatten().map(|i| &word[i..]) {
            let is_drive = part.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && part.get(1..3) == Some(":/");
            let path = if let Some(rest) = part.strip_prefix('~') {
                home.join(rest.trim_start_matches('/'))
            } else if part.contains('/') && part.starts_with(['$', '%']) {
                // Most variables with paths lead there.
                home.clone()
            } else if part.starts_with('/') || part.contains('/') && part.split('/').any(|p| p == "..") || is_drive {
                project.join(part)
            } else {
                // A link in the project can lead out of it.
                let Ok(real) = project.join(part).canonicalize() else { continue };
                if project.canonicalize().is_ok_and(|p| real.starts_with(p)) {
                    continue;
                }
                real
            };
            // The first are in many commands, and nothing comes from there. A slash alone can also divide.
            if is_device(part) || !part.is_empty() && part.trim_matches('/').is_empty() && !names_all(command) {
                continue;
            }
            // What isn't there yet can't be read, but the folder that it will be in can.
            let there = path.ancestors().find_map(|p| Some((p == path, p.canonicalize().ok()?)));
            let Some((is_it, real)) = there else { continue };
            let folder = folder_of(&real);
            if is_it || folder.parent().is_some() {
                found.push(folder);
            }
        }
    }
    // The words above are cut at each space, but a name can go on after it.
    found.extend(folders(command, project));
    found.sort();
    found.dedup();
    found
}

/// Sees what the session reads, and keeps it from what the user forbids.
struct Watch {
    seen: Seen,
    held: Held,
    session: String,
}

impl Hooks for Watch {
    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        let folders: Vec<PathBuf> = match call.access {
            Access::Read(p) | Access::Change(p) | Access::Within(p) => p.real().iter().map(|p| folder_of(p)).collect(),
            Access::Shell(c) => named(c, call.project),
            _ => vec![],
        };
        // What the harness keeps of this session was in it already.
        let is_own = |f: &PathBuf| f.iter().any(|n| n == self.session.as_str());
        self.seen.count(&folders.into_iter().filter(|f| !is_own(f)).collect::<Vec<_>>(), false);
        if let Access::Shell(command) = call.access {
            if changed_files(command).0.is_empty() {
                return Box::pin(async { Ok(()) });
            }
            let (held, command, project) = (self.held.clone(), command.clone(), call.project.to_path_buf());
            return Box::pin(async move {
                let look = move || {
                    let was_asked = held.named(&command, &project).is_some();
                    held.load().map_err(|e| format!("What the user forbids for this task can't be looked up: {e}"))?;
                    // The question about the command came before this limit.
                    held.named(&command, &project).filter(|_| !was_asked).map_or(Ok(()), |hit| {
                        Err(format!("The user said meanwhile that nobody may change {hit} in this task, and this command may do so. If it has \
                                     to run, make the call again, and the user is asked."))
                    })
                };
                tokio::task::spawn_blocking(look).await.map_err(|_| "What the user forbids for this task can't be looked up.")?
            });
        }
        let (Access::Change(files) | Access::Within(files)) = call.access else { return Box::pin(async { Ok(()) }) };
        let (held, files, project) = (self.held.clone(), files.real().to_vec(), call.project.to_path_buf());
        Box::pin(async move {
            let look = move || {
                held.load().map_err(|e| format!("What the user forbids for this task can't be looked up: {e}"))?;
                held.hits(&files, &project).map_or(Ok(()), Err)
            };
            tokio::task::spawn_blocking(look).await.map_err(|_| "What the user forbids for this task can't be looked up.")?
        })
    }

    /// Else a change could run against a limit that nobody could look up.
    fn required(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Which {
    Plan,
    Note,
    Done,
    Suggest,
    Look,
    Withdraw,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Action {
    Item,
    Hint,
    Leave,
    Change,
    Drop,
    Again,
    Tell,
    Close,
    Todo,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanArgs {
    action: Action,
    #[serde(default)]
    text: String,
    id: Option<i64>,
    goal: Option<i64>,
    #[serde(default)]
    about: Vec<String>,
    after: Option<Vec<i64>>,
    fact: Option<i64>,
    #[serde(default)]
    why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteArgs {
    text: String,
    #[serde(default)]
    calls: Vec<i64>,
    #[serde(default)]
    brought: Vec<String>,
    goal: Option<i64>,
    #[serde(default)]
    leads: Vec<LeadArgs>,
    #[serde(default)]
    looked: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeadArgs {
    what: String,
    name: String,
    from: Option<String>,
    part_of: Option<String>,
    #[serde(default)]
    uses: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DoneArgs {
    text: String,
    #[serde(default)]
    calls: Vec<i64>,
    #[serde(default)]
    brought: Vec<String>,
    id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Wish {
    Proof,
    Limit,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SuggestArgs {
    kind: Wish,
    text: String,
    path: Option<String>,
    goal: Option<i64>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PartOfTask {
    Todo,
    Limits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LookArgs {
    id: Option<i64>,
    part: Option<PartOfTask>,
    task: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WithdrawArgs {
    id: i64,
    why: String,
}

enum Ask {
    Plan(PlanArgs),
    Note(NoteArgs),
    Done(DoneArgs),
    Suggest(SuggestArgs),
    Look(LookArgs),
    Withdraw(WithdrawArgs),
}

fn has(name: &str, text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err(format!("Nothing was saved, since `{name}` is empty."));
    }
    if text.len() > TEXT {
        let long = text.len();
        return Err(format!(
            "Nothing was saved, since `{name}` has {long} bytes, and the most is {TEXT}. Say it shorter, or put it in a file and name that."
        ));
    }
    Ok(())
}

impl Which {
    const ALL: [Which; 6] = [Which::Plan, Which::Note, Which::Done, Which::Suggest, Which::Look, Which::Withdraw];

    fn name(self) -> &'static str {
        match self {
            Which::Plan => "GoalPlan",
            Which::Note => "GoalNote",
            Which::Done => "GoalDone",
            Which::Suggest => "GoalSuggest",
            Which::Look => "GoalLook",
            Which::Withdraw => "GoalWithdraw",
        }
    }

    fn is_for(self, who: Role) -> bool {
        match self {
            Which::Plan | Which::Withdraw => matches!(who, Role::Planner | Role::Alone),
            Which::Done => matches!(who, Role::Alone | Role::Worker(_)),
            Which::Note | Which::Suggest | Which::Look => true,
        }
    }

    /// `brings` is what facts can bring beside calls.
    fn spec(self, who: Role, brings: &[String]) -> Spec {
        let text = |about: &str| json!({"type": "string", "description": about});
        let number = |about: &str| json!({"type": "integer", "description": about});
        let calls = json!({"type": "array", "items": {"type": "integer"}, "description":
            "Numbers of the saved calls that show it. A wrong number gets you a list of the right ones"});
        let (about, mut fields, required) = match self {
            Which::Plan => (
                "Changes the plan of the task, one thing at a time. The goals and their proofs are up to the user.",
                json!({
                    "action": {"type": "string", "enum": ["item", "hint", "leave", "change", "drop", "again", "tell", "todo"], "description":
                        "item: add a piece of work for one worker. hint: add something to keep in mind. leave: set leads aside that are not worth following, or not the user's. change: put a new text in \
                         the place of an item or hint. drop: take one out. again: open an item again that stopped or is done. tell: \
                         write to the worker that is at an item, who reads it before the next step and goes on. todo: replace your to-do list"},
                    "text": text("For item, hint, change, tell and todo. A worker only knows what stands in the item, so say what to do and when \
                                  it is done"),
                    "id": number("For change, drop, again and tell: the item or hint"),
                    "goal": number("For item: the goal, criterion or item that it is a part of, if there are several goals"),
                    "about": {"type": "array", "items": {"type": "string"}, "description": "For item and leave: the names of the leads, exactly as the record has them"},
                    "after": {"type": "array", "items": {"type": "integer"}, "description": "For item and change: the numbers of the items that have to be done first, and of the \
                              facts that it follows from, as GoalPlan or the record told them, not counted by yourself. It waits for these, and its worker gets what they brought. With change, leave it out to keep them, or give an empty list"},
                    "why": text("For leave, change, drop and again: the reason. For close: how the fact shows that it is reached")
                }),
                json!(["action"]),
            ),
            Which::Note => (
                "Records a fact that you found, for all who work on the task. It has to rest on calls that you made.",
                json!({
                    "text": text("The fact, in a few sentences"), "calls": calls, "goal": number("The goal or item that it helps with"),
                    "leads": {"type": "array", "description": "What these calls led to and nobody looked at yet, for the planner to follow", "items": {
                        "type": "object", "additionalProperties": false, "required": ["what", "name"], "properties": {
                            "what": text("In a word, such as file, page, function, table or question"),
                            "name": text("Its exact path, address or name in one line, so that others find it and nobody adds it twice"),
                            "from": text("The name of what led there, if the map or this list has it"),
                            "part_of": text("The name of what it belongs to, if the map or this list has it, such as the service of an operation"),
                            "uses": {"type": "array", "items": {"type": "string"}, "description":
                                "The names of what it calls or works with, if the map or this list has them, such as the operations that a function calls"}
                        }
                    }},
                    "looked": {"type": "array", "items": {"type": "string"}, "description":
                        "The names of the leads that these calls looked at, exactly as the record has them. They count as covered then"}
                }),
                json!(["text", "calls"]),
            ),
            Which::Done if matches!(who, Role::Worker(_)) => (
                "Hands in your item, with what came out. After that, end your turn. If you can't do the item, don't call this: \
                 end your turn and say why.",
                json!({"text": text("What you did and found, and what is open"), "calls": calls}),
                json!(["text"]),
            ),
            Which::Done => (
                "Says that an item is done or a goal is reached. This closes no goal: when you end your turn, the harness looks for its proof, and \
                 another agent judges the work.",
                json!({"text": text("What was done, and what is open"), "calls": calls, "id": number("The item or goal. Default: the open goal")}),
                json!(["text"]),
            ),
            Which::Suggest => (
                "Tells the user of a limit or a proof that the task should have. A limit in the user's own words, such as \"Don't touch src/api\", \
                 holds from then on. A proof is only a suggestion.",
                json!({
                    "kind": {"type": "string", "enum": ["limit", "proof"]},
                    "text": text("limit: the words of the user, exactly, with the name of the file or folder. \
                                  proof: the command or number that would show that the goal is reached"),
                    "path": text("For limit: the file or folder that nobody may change"),
                    "goal": number("For proof: the goal")
                }),
                json!(["kind", "text"]),
            ),
            Which::Look => (
                "Shows the task in short, or one part of it whole.",
                json!({
                    "id": number("The goal, item, fact or hint to show whole"),
                    "part": {"type": "string", "enum": ["todo", "limits"], "description":
                        "todo: the whole to-do list. limits: all that nobody may change"},
                    "task": number("An earlier task that the user named, instead of this one")
                }),
                json!([]),
            ),
            Which::Withdraw => (
                "Withdraws a fact that turned out wrong. It can still be looked up, and what rested on it is open again.",
                json!({"id": number("The fact"), "why": text("The reason")}),
                json!(["id", "why"]),
            ),
        };
        if let (Some(what), Which::Note | Which::Done) = (brings.first(), self) {
            let about = format!(
                "What else shows it, beside the calls: something that was recorded ({}), by what it is and the start of its id, such as \
                 \"{what} 1a2b\". A wrong one gets you a list of yours",
                brings.join(", ")
            );
            fields["brought"] = json!({"type": "array", "items": {"type": "string"}, "description": about});
        }
        // Who does the work doesn't judge it.
        if let (Which::Plan, Role::Planner) = (self, who) {
            let action = &mut fields["action"];
            if let Some(all) = action["enum"].as_array_mut() {
                all.push("close".into());
            }
            action["description"] = format!("{}. close: say that a goal or a criterion is reached, by a fact", action["description"].as_str().unwrap_or_default()).into();
            fields["fact"] = number("For close: the fact that shows it");
            fields["id"] = number("For change, drop, again and tell: the item or hint. For close: the goal or criterion");
        }
        let schema = json!({"type": "object", "properties": fields, "required": required, "additionalProperties": false});
        Spec::new(self.name(), about, schema)
    }

    /// Reads the arguments, and says what is wrong with them.
    fn ask(self, input: &Value) -> Result<Ask, String> {
        let name = self.name();
        Ok(match self {
            Which::Plan => {
                let a: PlanArgs = args(name, input)?;
                if matches!(a.action, Action::Item | Action::Hint | Action::Change) {
                    has("text", &a.text)?;
                }
                if a.action == Action::Leave {
                    has("why", &a.why)?;
                    a.about.first().ok_or("Say in `about` which leads.")?;
                }
                if matches!(a.action, Action::Change | Action::Drop | Action::Again) {
                    has("why", &a.why)?;
                    a.id.ok_or("Say in `id` which one.")?;
                }
                if a.action == Action::Todo && a.text.len() > TEXT {
                    has("text", &a.text)?;
                }
                Ask::Plan(a)
            }
            Which::Note => {
                let a: NoteArgs = args(name, input)?;
                has("text", &a.text)?;
                if a.leads.len() > MOST_LEADS {
                    return Err(format!("Nothing was saved, since one fact brings at most {MOST_LEADS} leads. Name the others with the next, or take them together."));
                }
                Ask::Note(a)
            }
            Which::Done => {
                let a: DoneArgs = args(name, input)?;
                has("text", &a.text)?;
                Ask::Done(a)
            }
            Which::Suggest => {
                let a: SuggestArgs = args(name, input)?;
                has("text", &a.text)?;
                Ask::Suggest(a)
            }
            Which::Look => {
                let a: LookArgs = args(name, input)?;
                if a.id.is_some() && a.part.is_some() {
                    return Err("Give `id` or `part`, not both.".into());
                }
                Ask::Look(a)
            }
            Which::Withdraw => {
                let a: WithdrawArgs = args(name, input)?;
                has("why", &a.why)?;
                Ask::Withdraw(a)
            }
        })
    }
}

struct GoalTool {
    which: Which,
    spec: Spec,
    with: Tools,
    /// None for an agent that only judges, whose calls aren't kept.
    marks: Option<Marks>,
}

impl Tool for GoalTool {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let hands_over = match self.which.ask(input)? {
            // Other agents read all of these, so none may hold what this one may not do.
            Ask::Plan(a) => Some(format!("{}\n{}", a.text, a.why).trim().into()),
            Ask::Note(a) => Some(a.leads.iter().fold(a.text, |t, l| format!("{t}\n{} {}", l.what, l.name))),
            Ask::Done(a) => Some(a.text),
            Ask::Withdraw(a) => Some(a.why),
            // A limit is read by the others too. A path that is there names only what is kept from change, which hands on nothing.
            Ask::Suggest(a) if matches!(a.kind, Wish::Limit) => {
                let path = a.path.filter(|p| project.join(p).symlink_metadata().is_err()).unwrap_or_default();
                Some(format!("{}\n{path}", a.text))
            }
            // These are for the user.
            Ask::Suggest(_) | Ask::Look(_) => None,
        };
        let hands_over = hands_over.filter(|t| !t.trim().is_empty());
        Ok(Plan { hands_over, ..Access::Own.into() })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (ask, with, marks) = (self.which.ask(job.input()), self.with.clone(), self.marks.clone());
        blocking(move || {
            let done = ask.map_err(No::from).and_then(|ask| match ask {
                Ask::Plan(a) => with.plan(a, &job).map(Output::ok).map_err(No::from),
                Ask::Note(a) => with.note(a, &job).map(Output::ok),
                Ask::Done(a) => with.done(a, &job).map(Output::ok),
                Ask::Suggest(a) => with.suggest(a, &job).map(Output::ok).map_err(No::from),
                Ask::Look(a) => with.look(a, &job).and_then(|out| marks.map_or(Ok(()), |m| m.save()).map(|()| out).map_err(say)).map_err(No::from),
                Ask::Withdraw(a) => with.withdraw(a, &job).map(Output::ok).map_err(No::from),
            });
            done.unwrap_or_else(|no| Output { by_others: no.by_others, ..Output::error(no.why) })
        })
    }
}

/// Why nothing was done, and whether that names something in the words of others.
struct No {
    why: String,
    by_others: bool,
}

impl From<String> for No {
    fn from(why: String) -> No {
        No { why, by_others: false }
    }
}

fn pointer(t: crate::Thing) -> Pointer {
    Pointer { what: t.what, name: t.name, sum: None }
}

/// What went wrong, for the model.
pub(crate) fn say(e: Error) -> String {
    match e {
        Error::Taken(_) => {
            "This item is not yours any more: you handed it in, or another worker has it now. Nothing was saved. End your turn.".into()
        }
        Error::Away(why) => format!("The database is away, so perhaps nothing was saved: {why}. Look with GoalLook before you say it again."),
        Error::Busy(why) => format!("The database is busy, and nothing was saved: {why}. Try it again later."),
        e => format!("Nothing was saved: {e}"),
    }
}

impl Tools {
    fn view(&self) -> &View {
        self.task.view()
    }

    /// A text of this session, with where it is from.
    fn words(&self, text: &str, job: &Job) -> Words {
        let text = job.settings().for_saving(text.trim());
        self.seen.writes(&text);
        Words { text, from_others: job.heard_others(), folders: self.seen.all() }
    }

    fn node(&self, kind: Kind, text: &str, job: &Job) -> Result<NewNode, String> {
        let Words { text, from_others, folders } = self.words(text, job);
        let session = Some(job.sender().session);
        Ok(NewNode { from_others, folders, session, ..NewNode::new(&mark().map_err(say)?, kind, &text) })
    }

    /// The item or hint of this number, or why it can't be this one.
    fn find(&self, id: NodeId, kinds: &[Kind]) -> Result<crate::Node, String> {
        let none = || format!("There is nothing with the number {id} in this task. GoalLook shows what there is.");
        let node = self.view().node(id).map_err(say)?.ok_or_else(none)?;
        if kinds.contains(&node.kind) {
            return Ok(node);
        }
        let wanted = kinds.iter().map(|k| k.name()).collect::<Vec<_>>().join(" or ");
        Err(match node.kind {
            Kind::Goal | Kind::Criterion => format!("#{id} is a {} of the user, and this needs {wanted}. Only its proof closes it, and only the user changes it.", node.kind),
            other => format!("#{id} is a {other}, and this needs {wanted}."),
        })
    }

    /// Whether all work on a goal came to an end, and nobody has to follow a lead any more.
    fn nothing_left(&self, goal: NodeId) -> Result<(), String> {
        let graph = self.view().own_graph().map_err(say)?;
        let mut all = BTreeSet::from([goal]);
        // What is a part of it, and the parts of those.
        loop {
            let parts: Vec<_> = graph.links.iter().filter(|l| l.what == What::PartOf && all.contains(&l.to) && !all.contains(&l.from)).map(|l| l.from).collect();
            if parts.is_empty() {
                break;
            }
            all.extend(parts);
        }
        let is_open = |n: &&crate::Node| n.kind == Kind::Item && all.contains(&n.id) && !matches!(n.state, State::Done | State::Dropped);
        let open: Vec<_> = graph.nodes.iter().filter(is_open).map(|n| format!("#{} ({})", n.id, n.state)).collect();
        if !open.is_empty() {
            return Err(format!("These items are not done: {}. Wait for them, or drop them with the reason.", open.join(", ")));
        }
        // Leads belong to the whole task, so the last goal to be closed answers for them.
        let is_last = graph.nodes.iter().filter(|n| n.kind == Kind::Goal && n.state == State::Open).count() < 2;
        let is_seen = |t: &&crate::Thing| t.by.iter().any(|(id, _)| graph.nodes.iter().any(|n| n.id == *id && self.may_see(&n.folders)));
        let (leads, hidden): (Vec<_>, Vec<_>) = graph.leads().into_iter().filter(|_| is_last).partition(is_seen);
        let leads: Vec<_> = leads.into_iter().map(|t| cut(&t.name, 80)).collect();
        if !leads.is_empty() {
            let more = if leads.len() > 10 { format!(" and {} more", leads.len() - 10) } else { String::new() };
            return Err(format!("Nobody looked at these leads: {}{more}. Add items for them, or set them aside with the action leave.", leads.iter().take(10).copied().collect::<Vec<_>>().join(", ")));
        }
        if !hidden.is_empty() {
            return Err(format!("Nobody looked at {} leads from folders that you may not see. End your turn, and another agent judges it.", hidden.len()));
        }
        Ok(())
    }

    /// The only open goal, or else none.
    fn only_goal(&self) -> Result<Result<NodeId, String>, String> {
        let mut goals = self.view().own_graph().map_err(say)?.nodes;
        goals.retain(|n| n.kind == Kind::Goal && n.state == State::Open);
        Ok(match goals.as_slice() {
            [one] => Ok(one.id),
            [] => Err("No goal is open.".into()),
            all => {
                // The user's own words, which every session of the task may see.
                let names = all.iter().map(|n| format!("#{} {}", n.id, cut(n.text.trim(), 60).replace(['\n', '\r'], " ")));
                Err(format!("Several goals are open. Say which: {}", names.collect::<Vec<_>>().join("; ")))
            }
        })
    }

    /// What the map has by these names. Nothing else can be followed: a new name has to be found first.
    fn things(&self, names: &[String]) -> Result<Vec<Pointer>, String> {
        if names.is_empty() {
            return Ok(vec![]);
        }
        let (graph, mut out) = (self.view().own_graph().map_err(say)?, vec![]);
        let told: BTreeSet<NodeId> = graph.nodes.iter().filter(|n| self.seen.may(&n.folders).is_ok()).map(|n| n.id).collect();
        let all = graph.things.clone();
        let mut others = None;
        for name in names {
            // One that only stands where the session may not look is as good as not there.
            // The record shows it behind what it is, and agents often take that along. A name of its own that looks the same comes first.
            let is_exact = all.iter().any(|t| t.name == name.trim());
            let is_it = |what: &str, called: &str| called == name.trim() || !is_exact && name.trim().strip_prefix(what).and_then(|n| n.strip_prefix(' ')) == Some(called);
            let is_told = |t: &&crate::Thing| is_it(&t.what, &t.name) && t.by.iter().any(|(id, _)| told.contains(id));
            let mut found = all.iter().filter(is_told).peekable();
            match found.peek() {
                None => {
                    // What another goal of the project found can be followed here too.
                    let others = match &mut others {
                        Some(o) => o,
                        none => none.insert(self.view().elsewhere(&graph).map_err(say)?),
                    };
                    let is_told = |e: &&crate::elsewhere::Elsewhere| is_it(&e.what, &e.name) && e.by.iter().any(|b| self.seen.may(&b.folders).is_ok());
                    let found: Vec<_> = others.iter().filter(is_told).collect();
                    if found.iter().any(|e| e.outside) {
                        return Err(outside(name));
                    }
                    if found.is_empty() {
                        return Err(format!("The map has nothing with the name {name:?}. Take it exactly as the record has it, or leave it out if it is no lead there."));
                    }
                    out.extend(found.into_iter().map(|e| Pointer { what: e.what.clone(), name: e.name.clone(), sum: None }));
                }
                Some(t) if t.outside => return Err(outside(name)),
                Some(_) => out.extend(found.cloned().map(pointer)),
            }
        }
        Ok(out)
    }

    /// What an item comes after. What was given up would keep it waiting forever.
    fn after(&self, all: &[i64]) -> Result<Vec<(What, NodeId)>, String> {
        let one = |n: &i64| {
            let of = self.find(NodeId(*n), &[Kind::Item, Kind::Fact])?;
            if matches!(of.state, State::Dropped | State::Withdrawn | State::TurnedDown) {
                return Err(format!("#{n} is {}, so nothing can come after it. Leave it out, or name what is in its place.", of.state));
            }
            Ok((What::After, of.id))
        };
        all.iter().map(one).collect()
    }

    fn plan(&self, a: PlanArgs, job: &Job) -> Result<String, String> {
        let id = a.id.map(NodeId);
        match a.action {
            Action::Item => {
                let of = match a.goal {
                    Some(n) => self.find(NodeId(n), OF)?,
                    None => self.find(self.only_goal()??, &[Kind::Goal])?,
                };
                if matches!(of.state, State::Proven | State::Dropped | State::Done) {
                    return Err(format!("#{} is {}, so nothing more is to do for it.", of.id, of.state));
                }
                let things = self.things(&a.about)?;
                let mut links = self.after(a.after.as_deref().unwrap_or_default())?;
                links.push((What::PartOf, of.id));
                let new = NewNode { links, things, ..self.node(Kind::Item, &a.text, job)? };
                let id = self.task.add(&new).map_err(say)?;
                let waits = self.view().graph().map_err(say)?.waits(id).map(|w| format!(" It {w}.")).unwrap_or_default();
                Ok(format!("Added item #{id} for #{}.{waits}", of.id))
            }
            Action::Hint => {
                let links = match a.goal {
                    Some(n) => vec![(What::About, self.find(NodeId(n), OF)?.id)],
                    None => vec![],
                };
                let id = self.task.add(&NewNode { links, ..self.node(Kind::Hint, &a.text, job)? }).map_err(say)?;
                Ok(format!("Added hint #{id}."))
            }
            Action::Leave => {
                // As a hint it can be withdrawn, and then these are leads again. All workers read it.
                let things = self.things(&a.about)?;
                let text = format!("Left aside, {}: {}", a.about.join(", "), a.why.trim());
                let id = self.task.add(&NewNode { things, ..self.node(Kind::Hint, &text, job)? }).map_err(say)?;
                Ok(format!("They are left aside with hint #{id}. Drop that to follow them after all."))
            }
            Action::Tell => {
                let of = self.find(id.ok_or("Say in `id` which one.")?, &[Kind::Item])?;
                if a.text.trim().is_empty() {
                    return Err("Say in `text` what the worker should know.".into());
                }
                let reaches = self.reaches.as_ref().ok_or("Nobody else is at work here.")?;
                if of.state != State::Claimed {
                    return Err(format!("#{} is {}, so nobody is at it. To give it another text, use change.", of.id, of.state));
                }
                reaches(of.id, &self.words(&a.text, job).folders, job)?;
                Ok(format!("The worker at #{} reads it before the next step. Whoever takes the item later doesn't, so what has to stay belongs into the item.", of.id))
            }
            Action::Close => {
                if self.who != Role::Planner {
                    return Err("Say with GoalDone that a goal is reached. Its proof shows it then.".into());
                }
                let of = self.find(id.ok_or("Say in `id` which goal or criterion.")?, &[Kind::Goal, Kind::Criterion]).map_err(|_| "Say in `id` which goal or criterion.")?;
                if of.state != State::Open {
                    return Err(format!("#{} is {} already.", of.id, of.state));
                }
                if of.proof == Some(crate::Proof::Look) {
                    return Err(format!("Only the user can say that #{} is reached, since they want to look at it themselves.", of.id));
                }
                let fact = self.find(NodeId(a.fact.ok_or("Say in `fact` the number of the fact that shows that it is reached.")?), &[Kind::Fact])?;
                if a.why.trim().is_empty() {
                    return Err("Say in `why` how this fact shows that it is reached.".into());
                }
                if of.kind == Kind::Goal {
                    self.nothing_left(of.id)?;
                }
                let bad = self.view().changed_frozen().map_err(say)?;
                if !bad.is_empty() {
                    return Err(format!("Files that the user froze are different, so nothing can be closed:\n{}", bad.join("\n")));
                }
                Ok(match self.task.judged_by(of.id, fact.id, self.words(&a.why, job)).map_err(say)? {
                    None => format!("#{} is reached, judged by you, by fact #{}.", of.id, fact.id),
                    Some(left) => format!("Saved, but #{} is still open. {left} The harness runs what is to be tested once you end your turn and no item is open.", of.id),
                })
            }
            Action::Todo => {
                self.task.set_todo(&self.words(&a.text, job)).map_err(say)?;
                Ok("Your to-do list is saved.".into())
            }
            Action::Change => {
                let old = self.find(id.ok_or("Say in `id` which one.")?, &[Kind::Item, Kind::Hint])?;
                // What the old one followed, the new one does, unless it says otherwise.
                let things = if !a.about.is_empty() {
                    self.things(&a.about)?
                } else {
                    let of = |t: &crate::Thing| t.is_lead && t.by.iter().any(|(n, _)| *n == old.id);
                    self.view().own_graph().map_err(say)?.things.into_iter().filter(of).map(pointer).collect()
                };
                let links = match &a.after {
                    _ if old.kind != Kind::Item => vec![],
                    Some(all) => self.after(all)?,
                    None => {
                        let links = self.view().graph().map_err(say)?.links;
                        links.into_iter().filter(|l| l.from == old.id && l.what == What::After).map(|l| (What::After, l.to)).collect()
                    }
                };
                let new = NewNode { links, things, ..self.node(old.kind, &a.text, job)? };
                let id = self.task.replace(old.id, &new, self.words(&a.why, job)).map_err(say)?;
                Ok(format!("The {} #{id} is in the place of #{}.", old.kind, old.id))
            }
            Action::Drop => {
                let old = self.find(id.ok_or("Say in `id` which one.")?, &[Kind::Item, Kind::Hint])?;
                let gone = if old.kind == Kind::Item { State::Dropped } else { State::Withdrawn };
                self.task.set(old.id, gone, self.words(&a.why, job)).map_err(say)?;
                Ok(format!("The {} #{} is {gone}.", old.kind, old.id))
            }
            Action::Again => {
                let old = self.find(id.ok_or("Say in `id` which one.")?, &[Kind::Item])?;
                if matches!(old.state, State::Open | State::Claimed | State::Reported) {
                    return Err(format!("#{} is {} already. To give it another text, use change.", old.id, old.state));
                }
                self.task.set(old.id, State::Open, self.words(&a.why, job)).map_err(say)?;
                Ok(format!("The item #{} is open again.", old.id))
            }
        }
    }

    /// The numbers that a fact can rest on, for a model that had none or a wrong one.
    fn with_calls(&self, why: String, job: &Job) -> String {
        let last = self.task.last_calls(&job.sender().session, CALLS).unwrap_or_default();
        if last.is_empty() {
            return format!("{why} No call of yours was saved so far, so look at something first.");
        }
        let line = |(id, tool, input): &(i64, String, String)| format!("{id}: {tool} {}", input.replace(['\n', '\r'], " "));
        format!("{why} Your last calls are:\n{}", last.iter().map(line).collect::<Vec<_>>().join("\n"))
    }

    /// Records a fact. A worker does it by the right of their claim.
    fn fact(&self, text: &str, (calls, brought): (&[i64], &[String]), (finds, things): (Vec<Lead>, Vec<Pointer>), of: Option<NodeId>, job: &Job) -> Result<NodeId, No> {
        if calls.is_empty() {
            return Err(self.with_calls("Nothing was saved, since a fact needs the numbers of the calls that show it, in `calls`.".into(), job).into());
        }
        let links = of.map(|of| (What::Supports, of)).into_iter().collect();
        let taken = self.view().take(brought, &job.sender().session).map_err(|(why, by_others)| No { why: job.settings().for_saving(&why), by_others })?;
        let mut new = NewNode { links, calls: calls.to_vec(), brought: taken.all, finds, things, ..self.node(Kind::Fact, text, job)? };
        new.from_others |= taken.from_others;
        new.folders.extend(taken.folders);
        new.brought.iter_mut().for_each(|b| b.line = job.settings().for_saving(&b.line));
        let added = match &self.claim {
            Some(claim) => claim.add(&new),
            None => self.task.add(&new),
        };
        added.map_err(|e| match e {
            Error::Other(why) if why.starts_with("Call ") => self.with_calls(format!("Nothing was saved. {why}"), job),
            e => say(e),
        }.into())
    }

    fn note(&self, a: NoteArgs, job: &Job) -> Result<String, No> {
        let of = match (a.goal, self.who) {
            (Some(n), _) => Some(self.find(NodeId(n), OF)?.id),
            (None, Role::Worker(item)) => Some(item),
            (None, _) => self.only_goal()?.ok(),
        };
        let (finds, loose) = self.leads(&a.leads, job)?;
        // One that is found and looked at in the same step is in the map only after it.
        let (own, others): (Vec<_>, Vec<_>) = a.looked.iter().partition(|n| finds.iter().any(|f| f.thing.name == self.name(n, job)));
        let own: Vec<_> = own.iter().map(|n| self.name(n, job)).collect();
        let mut looked = self.things(&others.into_iter().cloned().collect::<Vec<_>>())?;
        looked.extend(finds.iter().filter(|f| own.contains(&f.thing.name)).map(|f| f.thing.clone()));
        if !looked.is_empty() {
            // What the calls gave is the version that was looked at. Whether they are good for a fact is seen when it is saved.
            let gave: Vec<_> = self.view().calls_of(&a.calls).map_err(say)?.into_iter().map(|c| c.output).collect();
            let sum = sum_of(&gave.join("\n"));
            looked.iter_mut().for_each(|p| p.sum = Some(sum.clone()));
        }
        let (count, covered) = (finds.len(), looked.len());
        let id = self.fact(&a.text, (&a.calls, &a.brought), (finds, looked), of, job)?;
        let mut said = format!("Recorded as fact #{id}{}.", of.map(|of| format!(" for #{of}")).unwrap_or_default());
        if count > 0 {
            said += &format!(" Leads in the map: {count}. The planner decides who follows them, so go on with your own work.");
        }
        if covered > 0 {
            said += &format!(" Looked at: {covered}.");
        }
        if !loose.is_empty() {
            let some: Vec<_> = loose.iter().take(10).map(|n| format!("{:?}", cut(n, 80))).collect();
            let more = if loose.len() > some.len() { format!(" and {} more", loose.len() - some.len()) } else { String::new() };
            said += &format!(" All leads are saved, but nothing could be linked to these names, since the map has none of them: {}{more}. Record what \
                              they stand for as leads too, and name the others again with the link.", some.join(", "));
        }
        Ok(said)
    }

    /// The name of something in the map, as calls name it if it is a file.
    fn name(&self, name: &str, job: &Job) -> String {
        let name = name.trim();
        let project = job.settings().project();
        let path = Path::new(name);
        if path.is_absolute() { name_of(project, path) } else { name.strip_prefix("./").unwrap_or(name).into() }
    }

    /// What an agent found, for the map, and the names in its links that nothing has. An agent can't say what lies outside, and changes nothing
    /// about what is there.
    fn leads(&self, all: &[LeadArgs], job: &Job) -> Result<(Vec<Lead>, Vec<String>), No> {
        let mut out: Vec<Lead> = vec![];
        for l in all {
            let (what, name) = (l.what.trim().to_lowercase(), self.name(&l.name, job));
            if job.settings().for_saving(&name) != name {
                return Err("Nothing was saved, since the name of a lead holds a key or a password. Name it without that.".to_string().into());
            }
            out.push(Lead { thing: Pointer { what, name, sum: None }, ties: vec![], outside: false });
        }
        // Those of this list first, wherever they stand in it. A name that is wrong costs its link, and not all that was found.
        let (found, mut loose, mut known): (Vec<Pointer>, _, HashMap<String, Option<Pointer>>) =
            (out.iter().map(|o| o.thing.clone()).collect(), vec![], HashMap::new());
        let own: Vec<Pointer> = self.view().own_graph().map_err(say)?.things.into_iter().map(pointer).collect();
        let mut theirs: Vec<Pointer> = vec![];
        for (l, lead) in all.iter().zip(&mut out) {
            let links = l.from.iter().map(|n| (Tie::FoundBy, n)).chain(l.part_of.iter().map(|n| (Tie::PartOf, n))).chain(l.uses.iter().map(|n| (Tie::Uses, n)));
            for (tie, name) in links {
                let name = self.name(name, job);
                let other = match found.iter().find(|p| p.name == name) {
                    Some(p) => Some(p.clone()),
                    None => known.entry(name.clone()).or_insert_with_key(|n| self.things(std::slice::from_ref(n)).ok().and_then(|t| t.into_iter().next())).clone(),
                };
                match other {
                    Some(o) if (&o.what, &o.name) == (&lead.thing.what, &lead.thing.name) => {}
                    Some(o) => {
                        // One that only another goal of the project found gets into the map of this one with it.
                        if !own.iter().chain(&found).any(|p| (&p.what, &p.name) == (&o.what, &o.name)) && !theirs.contains(&o) {
                            theirs.push(o.clone());
                        }
                        lead.ties.push((tie, o.what, o.name));
                    }
                    None if loose.contains(&name) => {}
                    None => loose.push(name),
                }
            }
        }
        out.extend(theirs.into_iter().map(|thing| Lead { thing, ties: vec![], outside: false }));
        // Where a service or an operation belongs shows in its address, also if nobody says it.
        let is_open = |l: &Lead| is_on_network(&l.thing.what) && !l.ties.iter().any(|(tie, ..)| *tie == Tie::PartOf);
        if out.iter().any(is_open) {
            let graph = self.view().own_graph().map_err(say)?;
            let may: BTreeSet<NodeId> = graph.nodes.iter().filter(|n| self.seen.may(&n.folders).is_ok()).map(|n| n.id).collect();
            let there = graph.things.iter().filter(|t| !t.outside && t.by.iter().any(|(id, _)| may.contains(id))).map(|t| (t.what.clone(), t.name.clone()));
            let all: Vec<_> = there.chain(found.into_iter().map(|p| (p.what, p.name))).filter(|(what, _)| what == "domain" || is_on_network(what)).collect();
            for l in out.iter_mut().filter(|l| is_open(l)) {
                if let Some((what, name)) = above(&l.thing.name, &all) {
                    l.ties.push((Tie::PartOf, what.clone(), name.clone()));
                }
            }
        }
        Ok((out, loose))
    }

    fn done(&self, a: DoneArgs, job: &Job) -> Result<String, No> {
        if let (Role::Worker(item), Some(claim)) = (self.who, &self.claim) {
            if a.id.is_some_and(|n| n != item.0) {
                return Err(format!("You can only hand in your own item, which is #{item}.").into());
            }
            // Handed in twice, the second text would be lost.
            if self.find(item, &[Kind::Item])?.state != State::Claimed {
                return Err(say(Error::Taken(item.to_string())).into());
            }
            if !a.calls.is_empty() || !a.brought.is_empty() {
                self.fact(&a.text, (&a.calls, &a.brought), Default::default(), Some(item), job)?;
            }
            // Whoever looks at it, or the program, decides whether it is done.
            claim.end(Left::Reported, self.words(&a.text, job)).map_err(say)?;
            return Ok(format!("Item #{item} is handed in. End your turn now."));
        }
        let of = match a.id {
            Some(n) => self.find(NodeId(n), OF)?,
            None => self.find(self.only_goal()??, &[Kind::Goal])?,
        };
        let stopped = matches!(of.state, State::Blocked | State::Stopped | State::OutOfSteps);
        if of.state != State::Open && !(of.kind == Kind::Item && stopped) {
            return Err(format!("#{} is {}, so it can't be handed in.", of.id, of.state).into());
        }
        if !a.calls.is_empty() || !a.brought.is_empty() {
            self.fact(&a.text, (&a.calls, &a.brought), Default::default(), Some(of.id), job)?;
        }
        let words = self.words(&a.text, job);
        if of.kind == Kind::Item {
            self.task.set(of.id, State::Done, words).map_err(say)?;
            return Ok(format!("Item #{} is done.", of.id));
        }
        // Whether the task still takes something, since the claim itself is not saved.
        if self.view().info().map_err(say)?.state.has_ended() {
            return Err("The task has ended, so nothing in it can change.".to_string().into());
        }
        *self.claimed.lock().unwrap_or_else(PoisonError::into_inner) = Some(Claimed { goal: of.id, words });
        let how = of.proof.as_ref().map(overview::proof).unwrap_or_default();
        Ok(format!("Noted for #{}. It stays open until its proof shows it, and another agent finds the work complete: {how}.", of.id))
    }

    fn suggest(&self, a: SuggestArgs, job: &Job) -> Result<String, String> {
        let words = self.words(&a.text, job);
        if let Wish::Proof = a.kind {
            let of = match a.goal {
                Some(n) => self.find(NodeId(n), &[Kind::Goal, Kind::Criterion])?.id,
                None => self.only_goal()??,
            };
            let text = format!("For the goal #{of}: {}", words.text);
            // A change without a node is for the user only.
            let step = |w: &mut misan_database::Work| {
                may_write(w, self.task.id(), self.claim.as_deref())?;
                note(w, self.task.id(), self.task.who(), "suggested", None, &text.replace('\0', "\u{fffd}"))
            };
            self.task.once(step).map_err(say)?;
            return Ok(format!("The user can see your suggestion. The proof of #{of} stays as it is until they change it."));
        }
        let project = job.settings().project();
        let (path, rule) = place(project, a.path.as_deref().unwrap_or_default())?;
        let (info, graph) = (self.view().info().map_err(say)?, self.view().own_graph().map_err(say)?);
        let goals = graph.nodes.iter().filter(|n| n.kind == Kind::Goal).map(|n| n.text.as_str());
        let talk = job.talk();
        let said = talk.parts().iter().filter_map(|p| if let Part::User(t) = &p.what { Some(t.as_str()) } else { None });
        let texts = goals.chain([info.title.as_str()]).chain(said);
        let quote = quote(&a.text, &parts(project, a.path.as_deref().unwrap_or_default(), &path), texts);
        let (limit, is_back) =
            self.task.add_limit(words, quote == Quote::Names, project, (&path, &rule), self.claim.as_deref()).map_err(say)?;
        match limit.state {
            LimitState::Suggested => {
                let why = match quote {
                    Quote::Not => "These are not the user's words",
                    Quote::Else => "These words of the user don't name this path",
                    Quote::May => "These words of the user name this path as what may be changed",
                    Quote::Names if is_back => "The user dropped a limit for a part of this path or for a folder around it",
                    Quote::Names => "The user has not agreed to it so far",
                };
                let hint = if is_back || quote == Quote::May { "" } else { " If the user said it, give their words exactly, with the name of the file or folder." };
                Ok(format!("{why}, so this is only a suggestion to them, and nothing keeps anyone from changing {path}.{hint}"))
            }
            LimitState::Dropped => Err(format!("The user dropped the limit for {path}, so it stays dropped.")),
            LimitState::On => {
                self.held.load().map_err(say)?;
                // How it is now, so that a command that changes it is noticed. It is told where that is looked at.
                let kept = self.task.first_look(project);
                let kept = kept.and_then(|()| self.task.keep_changed_before(&limit, project));
                let but = kept.err().map(|e| format!(" But how it is now could not be kept: {e}")).unwrap_or_default();
                let missing = !project.join(&limit.path).exists();
                let none = if missing { " Nothing is there so far, so look whether the path is right." } else { "" };
                Ok(format!("From now on nobody may change {} in this task. The user sees it, and only they can drop it.{none}{but}", limit.path))
            }
        }
    }

    fn look(&self, a: LookArgs, job: &Job) -> Result<Output, String> {
        let view = match a.task.map(TaskId).filter(|t| *t != self.task.id()) {
            None => self.view().clone(),
            Some(t) => self.task.earlier(t).map_err(say)?.ok_or_else(|| format!("Task {t} is none that the user named for this one."))?,
        };
        let most = overview::room(self.seen.model.window());
        let may = |f: &[PathBuf]| self.seen.may(f);
        let wrote = |t: &str| self.seen.wrote(t);
        let mut sight = Sight::new(&may, &wrote);
        let words = match (a.id, a.part) {
            (Some(n), _) => overview::one(&view, NodeId(n), &mut sight).map_err(say)??,
            (_, Some(PartOfTask::Todo)) => overview::todo(&view, &mut sight).map_err(say)??,
            (_, Some(PartOfTask::Limits)) => overview::limits(&view, &mut sight).map_err(say)?,
            _ => overview::overview(&view, most, self.own_item().filter(|_| view.id() == self.task.id()), &mut sight).map_err(say)?,
        };
        let mut text = words.text;
        if text.len() > most.max(TEXT) {
            let rest = job.keeper().keep(&text, words.from_others);
            text = format!("{}...\n[{rest}]", cut(&text, most));
        }
        Ok(Output { by_others: words.from_others, ..Output::ok(text) })
    }

    fn withdraw(&self, a: WithdrawArgs, job: &Job) -> Result<String, String> {
        let old = self.find(NodeId(a.id), &[Kind::Fact])?;
        if matches!(old.state, State::Withdrawn | State::TurnedDown) {
            return Err(format!("#{} is {} already.", old.id, old.state));
        }
        self.task.set(old.id, State::Withdrawn, self.words(&a.why, job)).map_err(say)?;
        Ok(format!("The fact #{} is withdrawn. It can still be looked up.", old.id))
    }
}
