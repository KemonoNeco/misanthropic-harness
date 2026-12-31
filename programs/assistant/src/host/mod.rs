//! Runs the assistant for people who talk with it from elsewhere. Everything that it does lies here: the conversations, what it learns
//! from them, its long tasks, reminders and tasks for a time, and who is trusted.
//!
//! Where people talk is no matter of this. A [`Front`] brings their messages and posts the answers, such as the bot in `programs/discord`.
//!
//! - What the owner writes reaches the agent as the user's word.
//! - What anyone else writes reaches it as a notice with text by others, like a web page. It approves nothing.
//! - [`Host::run`] does what is due by itself.

mod auto;
mod clock;
mod front;
mod goals;
mod guests;
mod line;
mod order;
mod remind;

pub use front::{Cause, Front, Show, Speaker, Stage};
pub use order::Place;
pub use remind::{Every, Reminder, Reminders};

use crate::connect::Kind;
use crate::{places, Assistant, Base, Choices, AGENT};
use auto::{Auto, Calls, Hears, Judged, Known, Knows};
use futures::future::{BoxFuture, FutureExt};
use line::Shared;
use order::Reach;
use misan_harness::agent::{Agent, Compacting, Ended, Event, Listener};
use misan_harness::decisions::{Outcome, Outside};
use misan_harness::features::Feature;
use misan_harness::model::ollama::Line;
use misan_harness::model::{Asker, ErrorKind, Message, Model, ModelError};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::requests::Requests;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::steer::Steer;
use misan_harness::store::{Store, Which};
use misan_harness::talk::What;
use misan_harness::tools::jobs::Notices;
use misan_harness::tools::mcp::Server;
use misan_import::Wanted;
use misan_plugin_gpu_pause::Pause;
use misan_plugin_growth::Reviews;
use misan_plugin_keep::Keep;
use misan_plugin_heartbeat::{as_notice, Heartbeat, Report};
use misan_plugin_search::Service;
use misan_tui::Beside;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use serde_json::json;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Steps for one message. Talk needs few.
const STEPS: u32 = 30;
/// Requests to the model at the same time, for all threads.
const AT_ONCE: usize = 4;
/// After this time without a message, a session is closed. The next message opens it again.
const IDLE: Duration = Duration::from_secs(30 * 60);
/// The same for work, since its background tasks end with the session.
const WORK_IDLE: Duration = Duration::from_secs(12 * 60 * 60);
/// How long to leave the model alone if it could not take news.
const LATER: Duration = Duration::from_secs(5 * 60);
/// How often a reminder is tried that can't be posted, such as while there is no network. That is a day in which the computer runs.
const TRIES: u64 = 24 * 60 * 60 / clock::REMINDERS.as_secs();

/// How notices with messages by other people begin. Reviews find them by that.
fn new_message(person: &str) -> String {
    format!("A new message, by {person}")
}
const EARLIER: &str = "What else was said in the channel before this";

/// The answer of an agent that has nothing to add.
pub const QUIET: &str = "[quiet]";

pub type Thinks = Box<dyn Fn(&str) -> Arc<dyn Model> + Send + Sync>;

/// What all sessions have in common.
pub struct Setup {
    pub owner: u64,
    pub model: Arc<dyn Model>,
    /// Holds the saved sessions. It must not lie in `project`.
    pub data: PathBuf,
    /// The home of the assistant that works, which it shares with its window. Without it, it has one of its own in `data`. The book of the threads and the
    /// reminders are in `data` in any case.
    pub home: Option<PathBuf>,
    /// Another folder for the databases of the sessions, which else lie beside them, or the one that has the right one in it, or the
    /// address of a server for this one, from [`Setup::wanted`]. It is remembered, so once is enough.
    pub database: Wanted,
    /// The folder that the agent can read, for everyone who talks with it.
    pub project: Option<PathBuf>,
    /// The folder that the agent works in, with all tools of the harness. Its instructions say to do so for the owner alone. Without a
    /// folder, it can only talk, and learns nothing.
    pub work: Option<PathBuf>,
    /// What the user chose for the assistant that works there: the service of the model, and parts that are off.
    pub choices: Choices,
    /// The key of the model, if its service wants one. What works by itself asks a server on this computer with it which model is loaded.
    pub key: Option<String>,
    /// MCP servers for the agent that works.
    pub mcp: Vec<Server>,
    /// What may run there without asking, as rules of the harness.
    pub allow: Vec<String>,
    /// Lets the agent load web pages. The owner is asked each time.
    pub web: bool,
    /// Keys that must not show up anywhere, with their names.
    pub keys: Vec<(String, String)>,
    /// Makes the model that thinks this much, for the command `effort`.
    pub thinks: Option<Thinks>,
    /// How much it can be told to think, the least first.
    pub efforts: Vec<String>,
    /// While it is on, no request goes to the model. They wait, and go on after it.
    pub pause: Pause,
}

impl Setup {
    /// Starts the database that [`Host::open`] needs, or joins one that runs. The first time that takes a while, and `tell` hears of
    /// it.
    pub fn start(&self, tell: &dyn Fn(&str)) -> io::Result<Base> {
        self.begin(false, tell)
    }

    /// The same if the owner said that it goes on with this database, whatever it had so far ([`Base::accept`]).
    pub fn accept(&self, tell: &dyn Fn(&str)) -> io::Result<Base> {
        self.begin(true, tell)
    }

    fn begin(&self, accept: bool, tell: &dyn Fn(&str)) -> io::Result<Base> {
        // What can't work is told before anything is fetched.
        self.work_in()?;
        let projects: Vec<_> = self.work.iter().chain(&self.project).map(PathBuf::as_path).collect();
        let database = match &self.database {
            // Also the folder of the database itself, as somebody names it who moved it.
            Wanted::Folder(d) if misan_import::has_data(d) => Wanted::Folder(d.clone()),
            // That of a home which is shared is where it is, whatever was said for the one before.
            Wanted::Folder(d) if self.shares() && !misan_import::has_data(&d.join(self.name())) && Base::is_there(&self.home(), &Wanted::Last)? => Wanted::Last,
            Wanted::Folder(d) => Wanted::Folder(d.join(self.name())),
            // Which of these an address is for, the ids say.
            other => other.clone(),
        };
        Base::begin(&self.home(), &database, &projects, accept, tell)
    }

    /// Where the conversations are saved. With a folder for work, each owner has their own, so that nobody gets to know what another
    /// one said.
    fn home(&self) -> PathBuf {
        home(&self.data, self.owner, self.work.is_some(), self.home.as_deref())
    }

    fn shares(&self) -> bool {
        self.work.is_some() && self.home.is_some()
    }

    /// The home that the assistant had here for itself, before all shared one.
    pub fn own_home(&self) -> PathBuf {
        home(&self.data, self.owner, true, None)
    }

    /// What the options say of the database, before there is the rest. It takes the variable with the password of a server out of the
    /// environment, so call it before there are other threads.
    pub fn wanted(data: &Path, owner: u64, works: bool, own: Option<&Path>, database: Option<&str>, variable: Option<&str>) -> io::Result<Wanted> {
        Base::wanted(&home(data, owner, works, own), database, variable)
    }

    /// The same for the database: two of these must never share one.
    fn name(&self) -> String {
        if self.shares() { "assistant".into() } else if self.work.is_some() { format!("assistant-{}", self.owner) } else { "talk".into() }
    }

    /// Ollama's own connection has a line itself, in which every request has to be: one that waits here could not go first there.
    fn at_once(&self) -> usize {
        if self.choices.api == Some(Kind::Ollama) { usize::MAX } else { AT_ONCE }
    }

    fn work_in(&self) -> io::Result<Option<PathBuf>> {
        let work = self.work.as_ref().map(|w| w.canonicalize()).transpose()?;
        if work.as_ref().is_some_and(|w| !w.is_dir()) {
            return Err(io::Error::other("The place to work in must be a folder."));
        }
        Ok(work)
    }
}

fn home(data: &Path, owner: u64, works: bool, own: Option<&Path>) -> PathBuf {
    if let Some(own) = own.filter(|_| works) { own.into() } else if works { data.join(format!("assistant-{owner}")) } else { data.into() }
}

/// Whether a tool of an MCP server reads messages, by its name, such as `mcp__chat__read_messages`.
pub fn reads_messages(tool: &str) -> bool {
    let name = tool.strip_prefix("mcp__").and_then(|t| t.split_once("__")).map(|(_, n)| n.to_lowercase()).unwrap_or_default();
    ["message", "history", "chat"].iter().any(|w| name.contains(w)) && ["read", "get", "list", "search", "fetch", "history"].iter().any(|w| name.contains(w))
}

/// One plain line of at most so many characters.
pub fn line(text: &str, most: usize) -> String {
    let plain: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(most).collect()
}

/// The way in for people who are not the owner, the reminders, and what no call may reach.
struct Door {
    others: OnceLock<Notices>,
    reminds: Mutex<Vec<remind::RemindTool>>,
    owner: u64,
    known: Knows,
    /// The conversation that this is for, and where only the owner reads.
    at: (u64, Arc<OnceLock<u64>>),
    /// Without a folder for work, the tools that may post.
    only_look: Option<&'static [&'static str]>,
}

impl Plugin for Door {
    fn name(&self) -> &str {
        "host"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let _ = self.others.set(to.notices());
        lock(&self.reminds).drain(..).for_each(|t| to.main_tool(t));
        to.hooks(Calls { owner: self.owner, known: self.known.clone() });
        // Nobody is asked about this tool, and the next round does the step alone, with the rights that the owner gave the task.
        let (owner, known) = (self.owner, self.known.clone());
        to.rule(move |call| {
            // News of what someone else began is no word of the owner either, nor is the rest of a turn for someone else.
            let is_theirs = call.tool != "LongTaskUpdate" || lock(&known).is_for(owner);
            (!is_theirs).then(|| "Only your owner can change a long task, with a message of their own.".into())
        });
        let (known, (at, direct)) = (self.known.clone(), self.at.clone());
        to.rule(move |call| goals::refuses(call.tool, &known, owner, direct.get() == Some(&at)));
        to.hooks(Hears { owner: self.owner, known: self.known.clone() });
        // At work, the questions to the owner decide, as in the terminal.
        if let Some(posting) = self.only_look {
            guests::only_look(to, posting);
        }
        Ok(())
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Thread {
    /// The channel that it was begun in.
    channel: u64,
    session: Option<String>,
    /// Whether the agent has all tools here.
    #[serde(default)]
    work: bool,
    /// How much the model thinks here, if the owner said so.
    effort: Option<String>,
    /// Who wrote the message that was answered last, in a thread for work. The command `continue` goes on with that answer.
    #[serde(default)]
    speaker: u64,
    /// The label of where it is, see [`places`]. Without one it is from before there were any, and counts as one that others read.
    #[serde(default)]
    label: Option<String>,
}

/// Which session belongs to which thread.
#[derive(Default, Deserialize, Serialize)]
struct Book {
    /// Whose word counts as the user's in these sessions.
    owner: u64,
    /// A session can't go on in another folder, and keeps the instructions that it began with.
    project: String,
    system: String,
    #[serde(default)]
    work: String,
    /// See [`Auto`].
    #[serde(default)]
    auto: bool,
    threads: BTreeMap<u64, Thread>,
}

struct Live<S> {
    agent: Agent,
    others: Notices,
    stage: Arc<S>,
    beside: Option<Arc<dyn Beside>>,
    /// The model could not be reached when there was news. This is how many messages there were, so that it is told again if nothing came since.
    owed: Option<usize>,
}

struct Room<S> {
    live: tokio::sync::Mutex<Option<Live<S>>>,
    /// Reach the agent while it works: for the owner's words, and for all else.
    steer: Mutex<Option<(Steer, Notices)>>,
    used: Mutex<Instant>,
    /// News is not told before this.
    quiet: Mutex<Option<Instant>>,
    known: Knows,
    /// How many wait for the turn that runs here, though it may have begun by itself.
    awaited: Arc<AtomicUsize>,
    /// How many of them are messages that the agent got while it worked, which nobody takes back when they are answered.
    steered: AtomicUsize,
    /// The owner stopped a message whose files still load, or whose conversation is being opened.
    stopped: AtomicBool,
    stops: tokio::sync::Notify,
    /// What was written and then stopped by the owner before the agent heard it. The first part says by whom, if it was someone else.
    unheard: Mutex<Vec<(Option<String>, String)>>,
}

impl<S> Room<S> {
    /// For a turn that begins by itself, once it has the room. As soon as someone waits for it, its requests go first.
    fn alone(&self) -> Asker {
        // Those are of an earlier turn.
        self.awaited.fetch_sub(self.steered.swap(0, Ordering::SeqCst), Ordering::SeqCst);
        Asker { awaited: Some(self.awaited.clone()), ..Asker::default() }
    }
}

/// Someone who waits for a room until this is dropped.
struct Waiter(Arc<AtomicUsize>);

impl Waiter {
    fn new(n: &Arc<AtomicUsize>) -> Waiter {
        n.fetch_add(1, Ordering::SeqCst);
        Waiter(n.clone())
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How long a conversation can't be saved before the owner hears of it. Most often it is over sooner.
const OUTAGE: Duration = Duration::from_secs(20);

/// The threads whose conversation can't be saved, which the owner is told once for each time that this happens.
#[derive(Default)]
struct Outages {
    /// Since when.
    waiting: BTreeMap<u64, Instant>,
    told: BTreeSet<u64>,
}

/// A report that is written, but did not arrive yet or is not noted as told.
struct Unsent {
    ids: Vec<u64>,
    /// Nothing once it was posted.
    text: Option<String>,
    tries: u32,
    next: Instant,
}

impl Unsent {
    /// Up to a few hours, since the owner may have to change something first.
    fn wait(&mut self) {
        self.next = Instant::now() + Duration::from_secs(60 << self.tries.min(8));
        self.tries += 1;
    }
}

/// News of plugins that only the owner is to read.
#[derive(Default)]
struct ForOwner {
    waiting: Vec<String>,
    /// All since the start that came while a conversation was opened. Some are told each time that one is.
    known: HashSet<String>,
    /// The numbers of the drafts among them.
    drafts: HashMap<String, u64>,
    /// Drafts that were shown to the owner, and that the agent there does not know of yet.
    shown: Vec<u64>,
}

/// A message, with its sender as they are named there.
pub struct Said<'a, C> {
    pub by: u64,
    pub name: &'a str,
    /// Can be empty if something else came.
    pub text: &'a str,
    /// What came with it. Awaited once it is this message's turn.
    pub came: BoxFuture<'a, C>,
    /// What was said in the channel right before, if this begins a thread.
    pub earlier: String,
    pub show: Show,
    /// From [`Host::line_up`]. Without it, the message takes its place once it is handed over.
    pub place: Option<Place>,
}

/// The assistant, with all its conversations.
pub struct Host<F: Front> {
    front: Arc<F>,
    setup: Setup,
    line: Arc<Line>,
    store: Store,
    /// Has the owner's conversations, and learns from all of them. Only there if there is a folder for work.
    assistant: Option<Assistant>,
    /// Searches the web, if the owner set that up.
    search: Option<Service>,
    /// Where only the owner reads, once that is known.
    direct: Arc<OnceLock<u64>>,
    /// See [`Host::goal`]. They are opened once somebody needs them.
    goals: tokio::sync::OnceCell<misan_plugin_goals::Desk>,
    /// Each on its own, so that one that never arrives holds up no other.
    unsent: tokio::sync::Mutex<Vec<Unsent>>,
    /// It only knows what belongs to the conversation that it made last.
    making: Arc<Mutex<()>>,
    /// What it last said of trouble with keeping requests to models.
    told: Mutex<Option<String>>,
    auto: Arc<AtomicBool>,
    work: Option<PathBuf>,
    reminders: Arc<Reminders>,
    /// Tasks that are due and wait for their turn.
    waiting: Mutex<HashSet<u64>>,
    project: PathBuf,
    book: Mutex<Book>,
    rooms: Mutex<HashMap<u64, Arc<Room<F::Stage>>>>,
    /// See [`Host::line_up`].
    lines: Arc<order::Lines>,
    /// How often each reminder that is due could not be posted.
    failed: Mutex<HashMap<u64, u64>>,
    /// What plugins told while no message was answered. Others would read it in a channel.
    for_owner: Arc<Mutex<ForOwner>>,
    outages: Arc<Mutex<Outages>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Does what asks the database on a thread for that. It can take a while, and other conversations go on meanwhile.
async fn aside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(io::Error::other)
}

pub(crate) fn book_in(data: &Path) -> PathBuf {
    data.join("threads.json")
}

/// Who reads the answer to a command of the owner. Only the front knows that, and has to say it each time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Readers {
    Owner,
    /// Others read there too, so nothing is said that comes from elsewhere.
    Others,
}

impl Readers {
    fn only_owner(self) -> Result<(), String> {
        if self == Readers::Owner { Ok(()) } else { Err("I only show that in our direct messages.".into()) }
    }
}

impl<F: Front> Host<F> {
    /// `base` is what [`Setup::start`] gave.
    pub fn open(setup: Setup, front: Arc<F>, base: &Base) -> io::Result<Host<F>> {
        std::fs::create_dir_all(&setup.data)?;
        let work = setup.work_in()?;
        if base.home() != setup.home() {
            return Err(io::Error::other(format!("This is the database of {}, not of {}.", base.home().display(), setup.home().display())));
        }
        let reminders = Arc::new(Reminders::open(setup.data.join("reminders.json"))?);
        let project = match &setup.project {
            Some(p) => p.clone(),
            None => {
                // A session needs a folder. No tool reaches this one.
                let empty = setup.data.join("empty");
                std::fs::create_dir_all(&empty)?;
                empty
            }
        }
        .canonicalize()?;
        if setup.data.canonicalize()?.starts_with(&project) {
            return Err(io::Error::other("The folder for the data must not lie in the project, which everyone can have read."));
        }
        let line = Arc::new(Line::default());
        let assistant = match &work {
            Some(w) => {
                let mut choices = setup.choices.clone();
                // The owner chose both for this model.
                choices.cleared.extend([w.clone(), project.clone()]);
                let model = Arc::new(Shared { model: setup.model.clone(), line: line.clone(), most: setup.at_once(), pause: setup.pause.clone() });
                let all = Assistant::open(base, choices, setup.key.clone(), model, Some(w), Reviews { others: true, with_others: setup.choices.passed, people: vec![new_message(front.person()), EARLIER.into()], reads_people: front.reads_people(), ..Reviews::default() })?;
                // Before anything of it is told, as it can belong to somebody else.
                let data = std::path::absolute(&setup.data)?;
                places::change(base.home(), front.service(), setup.owner, |at| at.data = Some(data))?;
                all.within(&setup.data)?;
                all.clear(&[w.clone(), project.clone()]).map_err(io::Error::other)?;
                Some(all)
            }
            None => None,
        };
        let store = base.store().clone();
        let mut book: Book = match std::fs::read(book_in(&setup.data)) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Book::default(),
            Err(e) => return Err(e),
        };
        let (folder, system) = (project.to_string_lossy().into_owned(), front.instructions());
        let at_work = work.as_ref().map(|w| w.to_string_lossy().into_owned()).unwrap_or_default();
        // With a folder for work, each owner has a store of their own.
        if book.owner != 0 && book.owner != setup.owner && assistant.is_none() {
            // Nor can the new owner go on with one of them later.
            for old in store.list(&Which { ..Which::default() })? {
                store.archive(&old.id, true)?;
            }
        }
        // With another owner, those sessions hold the words of someone else as the owner's.
        if book.owner != setup.owner || book.project != folder || book.system != system {
            book.threads.values_mut().for_each(|t| t.session = None);
            // It was the old owner who wanted that.
            book.auto &= book.owner == setup.owner;
            (book.owner, book.project, book.system) = (setup.owner, folder, system);
        }
        if book.work != at_work {
            book.threads.values_mut().filter(|t| t.work).for_each(|t| t.session = None);
            book.work = at_work;
        }
        // This tells the reports itself, in the direct messages of the owner alone. Others would read them in a channel.
        assistant.iter().filter_map(|a| a.heartbeat()).for_each(|h| h.delivers());
        Ok(Host { front, direct: Arc::default(), goals: Default::default(), unsent: Default::default(), auto: Arc::new(AtomicBool::new(book.auto)), assistant, search: None, making: Arc::default(), told: Mutex::default(), work, line, store, reminders, waiting: Mutex::default(), project, book: Mutex::new(book), rooms: Mutex::default(), lines: Arc::default(), failed: Mutex::default(), for_owner: Arc::default(), outages: Arc::default(), setup })
    }

    /// Whether the bot made this thread in one of these channels, and so answers in it.
    pub fn knows(&self, thread: u64, channels: &HashSet<u64>) -> bool {
        lock(&self.book).threads.get(&thread).is_some_and(|t| t.channel != 0 && (channels.is_empty() || channels.contains(&t.channel)))
    }

    /// The channel that this thread was begun in, if it is one of the bot's.
    pub fn channel_of(&self, thread: u64) -> Option<u64> {
        lock(&self.book).threads.get(&thread).map(|t| t.channel).filter(|c| *c != 0)
    }

    /// Keeps a new thread of this channel. It has all tools, if there is a folder to work in. `server` is the one that the channel is in, or nothing for
    /// the owner's direct messages, which nobody else reads.
    pub fn keep(&self, thread: u64, channel: u64, server: Option<u64>) -> io::Result<()> {
        let (work, label) = (self.work.is_some(), self.label(server));
        self.change(thread, |t| {
            if t.work != work {
                t.session = None;
            }
            (t.channel, t.work, t.label) = (channel, work, Some(label));
        })
    }

    /// The owner's direct messages, or a channel that has no threads.
    pub fn keep_direct(&self, at: u64, server: Option<u64>) -> io::Result<()> {
        if self.work.is_none() { Ok(()) } else if self.is_work(at) { self.settle(at, server) } else { self.keep(at, at, server) }
    }

    /// Notes where a thread is that was kept before there were labels.
    pub fn settle(&self, thread: u64, server: Option<u64>) -> io::Result<()> {
        let label = self.label(server);
        let is_new = lock(&self.book).threads.get(&thread).is_some_and(|t| t.label.as_ref() != Some(&label));
        if is_new { self.change(thread, |t| t.label = Some(label)) } else { Ok(()) }
    }

    fn label(&self, server: Option<u64>) -> String {
        server.map_or_else(|| places::direct(self.front.service(), self.setup.owner), |s| places::shared(self.front.service(), s))
    }

    /// The label of where a thread is.
    fn label_of(&self, thread: u64) -> String {
        let known = lock(&self.book).threads.get(&thread).and_then(|t| t.label.clone());
        known.unwrap_or_else(|| self.label(if self.direct.get() == Some(&thread) { None } else { Some(0) }))
    }

    /// The same for the harness. In a place that others read, only what the owner asks for themselves brings up more than was learned there.
    fn place(&self, thread: u64, known: &Knows) -> misan_harness::place::Place {
        let (label, owner) = (self.label_of(thread), self.setup.owner);
        if !places::is_shared(&label) {
            return misan_harness::place::Place::private(&label);
        }
        let (speaks, asks) = (known.clone(), known.clone());
        let by = move || {
            let known = lock(&speaks);
            [known.speaker, known.cause].into_iter().find(|id| *id != 0).map(|id| id.to_string())
        };
        misan_harness::place::Place::shared(&label, by, move || lock(&asks).is_for(owner))
    }

    /// Whether the agent has all tools in this thread.
    pub fn is_work(&self, thread: u64) -> bool {
        self.work.is_some() && lock(&self.book).threads.get(&thread).is_some_and(|t| t.work)
    }

    /// The saved conversations that can go on in this thread. Work never does where others are.
    fn which(&self, thread: u64) -> Which {
        let folder = self.work.as_ref().filter(|_| self.is_work(thread)).unwrap_or(&self.project);
        Which { project: Some(folder.clone()), ..Which::default() }
    }

    /// Says once what went wrong with keeping requests to models, and again when there is more of it.
    pub(super) fn tell_of_requests(&self) {
        let trouble = self.assistant.as_ref().and_then(|a| a.requests()).and_then(Requests::trouble);
        let mut told = lock(&self.told);
        if *told != trouble {
            trouble.iter().for_each(|t| eprintln!("{t}"));
            *told = trouble;
        }
    }

    /// Goes over conversations that ended, to learn from them, and tidies up. Returns at once if nothing is due or the owner waits. Says
    /// whether a message stopped it, so that it is worth trying again soon.
    pub async fn upkeep(&self) -> bool {
        let Some(upkeep) = self.assistant.as_ref().and_then(|a| a.upkeep()) else { return false };
        let looked = upkeep.run_due().await;
        looked.done.iter().for_each(|i| println!("Done: {} {}", i.job, i.key));
        looked.failed.iter().for_each(|(i, why)| eprintln!("Failed: {} {}: {why}", i.job, i.key));
        looked.problems.iter().for_each(|p| eprintln!("Upkeep: {p}"));
        looked.stopped
    }

    /// Lets it search the web with this service: at work, and in other conversations if it may load web pages there.
    pub fn with_search(mut self, service: Service) -> Host<F> {
        self.assistant = self.assistant.map(|a| a.with_search(service.clone()));
        self.search = Some(service);
        self
    }

    /// Gives it what the user set up in the home: a model for single tasks, those that judge calls in auto mode, a search service, and who
    /// works on goals.
    pub fn with_services(mut self, services: crate::services::Services) -> Host<F> {
        self.search = services.search.clone().or(self.search);
        self.assistant = self.assistant.map(|a| services.join(a).judged_in_auto_mode_only());
        self
    }

    /// The assistant that works and learns. Nothing without a folder for work.
    pub fn assistant(&self) -> Option<&Assistant> {
        self.assistant.as_ref()
    }

    /// The id of the saved conversation that goes on in a thread.
    pub fn session(&self, thread: u64) -> Option<String> {
        lock(&self.book).threads.get(&thread).and_then(|t| t.session.clone())
    }

    pub fn reminders(&self) -> &Reminders {
        &self.reminders
    }

    pub fn works(&self) -> bool {
        self.work.is_some()
    }

    /// The names of the models that judge calls in auto mode, or why there are none.
    fn judges(&self) -> Result<String, String> {
        let who = self.assistant.as_ref().ok_or("I have no folder for work, so there is nothing to judge.")?.who_judges();
        who.map_err(|how| format!("no model is set up to judge calls, so I still ask you about each one. The model that you talk with never judges itself. {how}"))
    }

    /// Shows or changes whether a model judges calls instead of the owner.
    pub fn auto(&self, rest: &str) -> String {
        let on = match rest.to_ascii_lowercase().as_str() {
            "" => {
                let now = if self.auto.load(Ordering::SeqCst) { "on: I only ask you about dangerous calls" } else { "off: I ask you about them" };
                let who = match self.judges() {
                    Ok(who) => format!("{who} judges the calls."),
                    Err(why) => format!("But {why}"),
                };
                return format!("Auto mode is {now}. {who} {} or {} changes it.", self.front.command("auto on"), self.front.command("auto off"));
            }
            "on" => true,
            "off" => false,
            _ => return format!("Say {} or {}.", self.front.command("auto on"), self.front.command("auto off")),
        };
        // Off counts at once, also if it can't be saved.
        if !on {
            self.auto.store(false, Ordering::SeqCst);
        }
        let mut book = lock(&self.book);
        book.auto = on;
        if let Err(e) = self.save(&book) {
            book.auto = self.auto.load(Ordering::SeqCst);
            eprintln!("Auto mode could not be saved: {e}");
            return "That could not be saved. The log of the bot says why.".into();
        }
        self.auto.store(on, Ordering::SeqCst);
        drop(book);
        let decided = if on { Outcome::Allowed } else { Outcome::Refused };
        let noted = self.assistant.as_ref().map_or(Ok(()), |a| a.store().note_decision(&Outside::user("auto mode", &json!({ "on": on }), decided)));
        if let Err(e) = noted {
            eprintln!("The history of decisions could not note auto mode: {e}");
        }
        if on {
            let who = match self.judges() {
                Ok(who) => who,
                Err(why) => return format!("Auto mode is on, but {why}"),
            };
            format!("Auto mode is on. When you give me work, I only ask you about what a model takes for dangerous and you did not allow, what it can't judge, and always about money and weakening protection. All else runs, also deleting, sending and installing things. {who} judges that, and can be wrong. {} ends it.", self.front.command("auto off"))
        } else {
            "Auto mode is off. I ask you again.".into()
        }
    }

    /// Whether agents bring tools and MCP servers.
    pub fn has_brought(&self) -> bool {
        self.assistant.as_ref().is_some_and(|a| a.keep().is_some())
    }

    /// The tools and MCP servers of agents, to look at them, keep and remove them.
    pub fn brought(&self, readers: Readers) -> Result<&Keep, String> {
        readers.only_owner()?;
        self.assistant.as_ref().and_then(|a| a.keep()).ok_or("Agents bring no tools here.".into())
    }

    /// Who decided about calls, or a file with that in the folder `exports` of the home. Asks the database.
    pub fn decisions(&self, readers: Readers, rest: &str) -> String {
        // It says what the owner did, and what the calls held.
        if let Err(why) = readers.only_owner() {
            return why;
        }
        let Some(a) = &self.assistant else { return "I only keep that with a folder for work.".into() };
        let folder = a.home().join("exports");
        // It stands in a block in which signs for a style show.
        let called = self.front.command("decisions").replace('`', "");
        a.show_decisions(&called, rest, misan_harness::decisions::To::Only(&folder)).unwrap_or_else(|e| e)
    }

    fn heartbeat(&self) -> Option<&Heartbeat> {
        self.assistant.as_ref().and_then(|a| a.heartbeat())
    }

    /// Whether web requests are recorded, or were before.
    pub fn has_traffic(&self) -> bool {
        self.assistant.as_ref().is_some_and(|a| a.traffic().store().is_some())
    }

    /// The newest web requests, or one of them. Asks the database.
    pub fn traffic(&self, readers: Readers, rest: &str) -> String {
        if let Err(why) = readers.only_owner() {
            return why;
        }
        let Some(a) = &self.assistant else { return "I only record web requests with a folder for work.".into() };
        a.show_traffic(rest).unwrap_or_else(|e| e).replace("/traffic", &self.front.command("traffic"))
    }

    pub fn has_tasks(&self) -> bool {
        self.heartbeat().is_some()
    }

    /// Shows the long tasks, or ends one, which says nothing about the others.
    pub fn tasks(&self, readers: Readers, rest: &str) -> String {
        if let Err(why) = readers.only_owner().or_else(|e| if rest.is_empty() { Err(e) } else { Ok(()) }) {
            return why;
        }
        let Some(h) = self.heartbeat() else { return "I have no long tasks here.".into() };
        match rest.split_once(' ') {
            Some(("stop", name)) => h.stop(name.trim()).unwrap_or_else(|e| e),
            None if rest.is_empty() => h.shown(),
            _ => format!("Say {}, or {}.", self.front.command("tasks"), self.front.command("tasks stop NAME")),
        }
    }

    /// Where only the owner reads. Asked again each time until it works, since some things are told nowhere else.
    async fn direct(&self) -> Option<u64> {
        goals::direct(self.front.as_ref(), &self.direct).await
    }

    /// Posts what plugins told while no message was answered, such as drafts that wait for a yes, in the owner's direct messages.
    pub async fn tell_owner(&self) {
        // Each on its own, so that one that does not get through holds up no other.
        let all = lock(&self.for_owner).waiting.clone();
        if all.is_empty() {
            return;
        }
        let Some(at) = self.direct().await else { return };
        for text in all {
            match self.front.post(at, &text).await {
                Ok(()) => {
                    let mut news = lock(&self.for_owner);
                    news.waiting.retain(|t| *t != text);
                    let draft = news.drafts.remove(&text);
                    news.shown.extend(draft);
                }
                Err(e) => eprintln!("Could not post in {at}: {e}"),
            }
        }
    }

    /// Says where a conversation can't be saved for a while, since the agent waits for that and answers nothing meanwhile.
    pub async fn tell_unsaved(&self) {
        let (waiting, told) = {
            let outages = lock(&self.outages);
            (outages.waiting.clone(), outages.told.clone())
        };
        // While it is at work, nobody can tell.
        let is_over = |thread: &u64| {
            let room = lock(&self.rooms).get(thread).cloned();
            room.is_none_or(|r| r.live.try_lock().is_ok_and(|l| l.as_ref().is_none_or(|l| l.agent.is_saved() != Some(false))))
        };
        for thread in waiting.keys().chain(&told).filter(|t| is_over(t)) {
            let mut outages = lock(&self.outages);
            outages.waiting.remove(thread);
            outages.told.remove(thread);
        }
        for (thread, _) in waiting.into_iter().filter(|(t, since)| since.elapsed() >= OUTAGE && !is_over(t)) {
            // Without the reason, which can hold names and folders of this computer.
            let stop = self.front.command("stop");
            let text = format!("I can't save this conversation right now, so I wait until I can. The log of the bot says why. {stop} ends that.");
            match self.front.post(thread, &text).await {
                Ok(()) => {
                    let mut outages = lock(&self.outages);
                    outages.waiting.remove(&thread);
                    outages.told.insert(thread);
                }
                Err(e) => eprintln!("Could not post in {thread}: {e}"),
            }
        }
    }

    /// Tells the agent in the owner's direct messages which drafts they were shown there, so that it knows what a yes is about. Only the numbers,
    /// since the text can be from a folder that is not cleared for the model.
    fn tell_shown(&self, thread: u64, others: &Notices) {
        if self.direct.get() != Some(&thread) {
            return;
        }
        let shown = std::mem::take(&mut lock(&self.for_owner).shown);
        if !shown.is_empty() {
            let all = shown.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ");
            others.send(format!("Your owner was shown these drafts here, which only count once they agree: {all}. LearnedUndo lists them. If they agree to one, \
                SelfChange with what=draft puts it into effect. If they don't want it, LearnedUndo with drop_draft drops it."));
        }
    }

    /// Has the agent tell the owner what came of its work alone, in their direct messages.
    pub async fn report(&self) {
        let Some(h) = self.heartbeat().cloned() else { return };
        let reports = async || {
            let h = h.clone();
            aside(move || h.reports()).await.unwrap_or_else(|e| Err(e.to_string()))
        };
        // One after the other, and what is written already goes first.
        let mut unsent = self.unsent.lock().await;
        if self.direct.get().is_none() && !reports().await.is_ok_and(|r| !r.is_empty()) {
            return;
        }
        let Some(at) = self.direct().await else { return };
        let mut all = reports().await.unwrap_or_else(|e| { eprintln!("Reports: {e}"); vec![] });
        all.retain(|r| !unsent.iter().any(|u| u.ids.contains(&r.id)));
        if !all.is_empty() {
            if let Err(e) = self.keep_direct(at, None) {
                return eprintln!("Reports: {e}");
            }
            let text = self.report_text(at, &all).await;
            unsent.push(Unsent { ids: all.iter().map(|r| r.id).collect(), text: Some(text), tries: 0, next: Instant::now() });
        }
        for u in unsent.iter_mut().filter(|u| u.next <= Instant::now()) {
            if let Some(text) = &u.text {
                if let Err(e) = self.front.post(at, text).await {
                    eprintln!("Could not post in {at}: {e}");
                    u.wait();
                    continue;
                }
                u.text = None;
            }
            // If this fails, only this is done again.
            let (h, ids) = (h.clone(), u.ids.clone());
            match aside(move || h.told(&ids)).await.unwrap_or_else(|e| Err(e.to_string())) {
                Ok(()) => u.ids.clear(),
                Err(e) => {
                    eprintln!("Reports: {e}");
                    u.wait();
                }
            }
        }
        unsent.retain(|u| !u.ids.is_empty());
    }

    /// What to post about these reports: the words of the agent, or the reports as they are if it has none.
    async fn report_text(&self, at: u64, all: &[Report]) -> String {
        let room = self.room(at);
        let mut live = room.live.lock().await;
        room.stopped.store(false, Ordering::SeqCst);
        let (head, text) = as_notice(all);
        match self.opened(at, &room, &mut live).await {
            // Stopped while the conversation was opened. The owner gets the report as it is.
            Ok(_) if room.stopped.load(Ordering::SeqCst) => text,
            Ok(Live { agent, others, stage, beside, .. }) => {
                others.send_by_others(&head, &text);
                // Nobody wrote, so auto mode has no word of the owner to go by, and no tool works that is only for a message of theirs.
                // If the owner writes meanwhile, it is theirs again, see `Hears`.
                let before_it = {
                    let mut known = lock(&room.known);
                    // The long tasks are the owner's.
                    known.begins(self.setup.owner);
                    std::mem::take(&mut known.speaker)
                };
                let before = agent.messages().len();
                stage.task();
                stage.begins(Show::Steps);
                self.front.turn(at);
                let mut heard = |t: &str| stage.heard(t);
                let ended = stage.during(room.alone().asks(agent.go_on(&mut heard))).await;
                *lock(&room.used) = Instant::now();
                let is_alone = {
                    let mut known = lock(&room.known);
                    let is_alone = known.speaker == 0;
                    if is_alone {
                        known.speaker = before_it;
                    }
                    is_alone
                };
                if !is_alone {
                    self.speaks(at, self.setup.owner);
                }
                if let (Some(b), Ok(how)) = (beside, &ended) {
                    b.ended(how);
                }
                let finished = agent.take_finished();
                // What the owner asked meanwhile needs a word too if nothing answers it.
                let missed = match &ended {
                    Ok(Ended::Answer(_) | Ended::Stopped) => String::new(),
                    _ if is_alone => String::new(),
                    Ok(_) => "I did not get to what you wrote meanwhile.".into(),
                    Err(e) => {
                        eprintln!("Thread {at}: {e}");
                        "I did not get to what you wrote meanwhile, since I can't reach the model right now. Try again later.".into()
                    }
                };
                // Any other end, such as a stop, says nothing of the report.
                let said = match ended {
                    Ok(Ended::Answer(_)) => said_after(at, agent, before, &finished, stage.as_ref(), self.front.begins_anew(), ended).replace(QUIET, ""),
                    _ => String::new(),
                };
                // Without words of the agent, the owner gets it as it is. What plugins told stands below either.
                let said = with_finished(finished, said.trim());
                let said = said.as_str();
                let said = if said.is_empty() || said == NOTHING { text } else { said.into() };
                stage.ends(if missed.is_empty() { said } else { format!("{said}\n\n{missed}") })
            }
            Err(_) => text,
        }
    }

    pub fn learns(&self) -> bool {
        self.assistant.as_ref().is_some_and(|a| a.grows())
    }

    /// What it changed about itself, or takes one of these changes back.
    pub fn learned(&self, readers: Readers, undo: Option<&str>) -> String {
        // It can have learned that elsewhere.
        if let Err(why) = readers.only_owner() {
            return why;
        }
        let Some(a) = &self.assistant else { return "I only learn with a folder for work.".into() };
        let text = match undo {
            Some(number) => a.undo_learned(number).unwrap_or_else(|e| e),
            None => a.learned(),
        };
        text.replace("/undo-learned", &self.front.command("undo-learned")).replace("/learned", &self.front.command("learned"))
    }

    /// Takes the place of a message in the order of its thread. To be called as soon as the message arrives, before anything is awaited. The
    /// place goes along to [`Host::steer`] and [`Host::hear`], or is dropped if the message is for nobody.
    pub fn line_up(&self, thread: u64, by: u64) -> Place {
        self.lines.line_up(thread, by == self.setup.owner)
    }

    /// Hands a message by the owner to the agent while it works there, with what others said before it. Not if it is idle. It does not wait for
    /// one before it whose files still load, but the agent hears it again after that one, so that it stays the newest word.
    pub async fn steer(&self, thread: u64, text: &str, earlier: &str, place: &Place) -> bool {
        if !self.is_work(thread) {
            return false;
        }
        let at_work = || {
            let Some(room) = lock(&self.rooms).get(&thread).cloned().filter(|r| r.live.try_lock().is_err()) else { return Reach::Idle };
            let Some((steer, others)) = lock(&room.steer).clone() else { return Reach::Opens };
            // First, so that the judge knows of a no before the next call.
            let is_theirs = {
                let mut known = lock(&room.known);
                known.say(text);
                known.cause == self.setup.owner
            };
            if !is_theirs {
                // It counts as a new message for the limit of what others can cause.
                self.front.turn(thread);
            }
            self.tell_shown(thread, &others);
            tell_earlier(&others, earlier);
            // What runs there may have begun by itself.
            room.awaited.fetch_add(1, Ordering::SeqCst);
            room.steered.fetch_add(1, Ordering::SeqCst);
            Reach::Works(steer)
        };
        self.lines.reach(place, text, at_work).await
    }

    /// The threads with an agent at work that is open, and may have [`Host::news`].
    pub fn at_work(&self) -> Vec<u64> {
        let all: Vec<u64> = lock(&self.rooms).keys().copied().collect();
        all.into_iter().filter(|at| self.is_work(*at)).collect()
    }

    /// Lets the agent of a thread go on if it has news, such as that a background task ended, and posts what it says. That can take long, since
    /// it may ask the owner.
    pub async fn news(&self, thread: u64) {
        let Some(room) = lock(&self.rooms).get(&thread).cloned() else { return };
        if lock(&room.quiet).is_some_and(|until| Instant::now() < until) {
            return;
        }
        let Ok(mut live) = room.live.try_lock() else { return };
        let Some(Live { agent, stage, beside, owed, .. }) = live.as_mut() else { return };
        let is_owed = owed.take().is_some_and(|n| n == agent.messages().len());
        if !is_owed && agent.notice().now_or_never().is_none() {
            return;
        }
        let before_it = {
            // It comes from work that someone caused before.
            let mut known = lock(&room.known);
            // Nor is it news if it only goes on with what the owner wrote.
            let is_news = is_owed || agent.has_news() || !agent.steer().has_said();
            let cause = if known.others_began && is_news { 0 } else { self.setup.owner };
            known.begins(cause);
            // Then it is no answer to the owner either, unless they write meanwhile, see `Hears`.
            (cause == 0).then(|| std::mem::take(&mut known.speaker))
        };
        let before = agent.messages().len();
        stage.task();
        stage.begins(Show::Steps);
        let mut heard = |t: &str| stage.heard(t);
        let ended = stage.during(room.alone().asks(agent.go_on(&mut heard))).await;
        *lock(&room.used) = Instant::now();
        if let Some(before_it) = before_it {
            let mut known = lock(&room.known);
            if known.speaker == 0 {
                known.speaker = before_it;
            }
        }
        *lock(&room.quiet) = ended.is_err().then(|| Instant::now() + LATER);
        if let Some(e) = ended.as_ref().err().filter(|e| e.may_pass()) {
            eprintln!("Thread {thread}: there is news, but no model to tell. It is tried again later: {e}");
            *owed = Some(agent.messages().len());
            // What it had finished before is not told again.
            let finished = with_finished(agent.take_finished(), "");
            drop(live);
            if let Err(e) = if finished.is_empty() { Ok(()) } else { self.front.post(thread, &finished).await } {
                eprintln!("Could not post in {thread}: {e}");
            }
            return;
        }
        let text = answer(thread, agent, before, stage.as_ref(), self.front.begins_anew(), beside.as_ref(), ended);
        // That can take minutes while there is no network, and the next message must not wait for it.
        drop(live);
        if let Err(e) = self.front.post(thread, &text).await {
            eprintln!("Could not post in {thread}: {e}");
        }
    }

    fn change(&self, thread: u64, change: impl FnOnce(&mut Thread)) -> io::Result<()> {
        let mut book = lock(&self.book);
        change(book.threads.entry(thread).or_default());
        self.save(&book)
    }

    fn save(&self, book: &Book) -> io::Result<()> {
        let (path, new) = (book_in(&self.setup.data), self.setup.data.join("threads.new"));
        std::fs::write(&new, serde_json::to_vec(book)?)?;
        std::fs::rename(new, path)
    }

    /// Stops the work in a thread. Only the owner can.
    pub fn stop(&self, by: u64, thread: u64) -> bool {
        let room = lock(&self.rooms).get(&thread).cloned();
        let Some(room) = room.filter(|r| by == self.setup.owner && r.live.try_lock().is_err()) else { return false };
        // A turn that has not begun yet would forget the stop of the agent.
        room.stopped.store(true, Ordering::SeqCst);
        room.stops.notify_waiters();
        // What the owner wrote before it is stopped as well, or the agent would go on with that.
        let keep = |all: Vec<String>| {
            let mut known = lock(&room.known);
            all.iter().for_each(|t| known.take_back(t));
            lock(&room.unheard).extend(all.into_iter().map(|t| (None, t)));
        };
        let next = lock(&room.known).next.take();
        if let Some((_, place, ..)) = next {
            place.given_up(keep);
        }
        self.lines.alone(|| {
            if let Some((steer, _)) = lock(&room.steer).as_ref() {
                keep(steer.take_said());
                steer.stop();
            }
        });
        true
    }

    /// Stops the work in all threads.
    pub fn stop_all(&self) {
        let all: Vec<u64> = lock(&self.rooms).keys().copied().collect();
        for thread in all {
            self.stop(self.setup.owner, thread);
        }
    }

    fn room(&self, thread: u64) -> Arc<Room<F::Stage>> {
        let mut rooms = lock(&self.rooms);
        // One that someone else holds is in use, or about to be.
        rooms.retain(|at, r| Arc::strong_count(r) > 1 || lock(&r.used).elapsed() < if self.is_work(*at) { WORK_IDLE } else { IDLE });
        let new = || Arc::new(Room { live: Default::default(), steer: Mutex::default(), used: Mutex::new(Instant::now()), quiet: Mutex::default(), known: Knows::default(), awaited: Arc::default(), steered: AtomicUsize::new(0), stopped: AtomicBool::new(false), stops: Default::default(), unheard: Mutex::default() });
        rooms.entry(thread).or_insert_with(new).clone()
    }

    /// The model for a thread, which thinks as much as the owner said there.
    fn model(&self, thread: u64) -> Arc<dyn Model> {
        let effort = lock(&self.book).threads.get(&thread).and_then(|t| t.effort.clone());
        let model = match (effort, &self.setup.thinks) {
            (Some(level), Some(thinks)) => thinks(&level),
            _ => self.setup.model.clone(),
        };
        Arc::new(Shared { model, line: self.line.clone(), most: self.setup.at_once(), pause: self.setup.pause.clone() })
    }

    /// The same model, with which reviews see that someone waits. In threads for work, what goes along with the conversation does that.
    fn watched(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        self.assistant.iter().filter_map(|a| a.upkeep()).fold(model, |m, u| u.watches(m))
    }

    /// The whole harness, as the window in the terminal has it, for the owner.
    async fn work_config(&self, thread: u64, known: Knows, all: &Assistant, resume: Option<String>) -> Result<(Config, Arc<dyn Beside>), String> {
        let (making, of) = (self.making.clone(), all.clone());
        // What stands in the goals is only told where the owner reads alone.
        self.direct().await;
        // Without them it can still talk.
        let goals = self.goals().await.map_err(|e| eprintln!("Goals: {e}")).ok().cloned();
        let user = self.front.owner(thread, true, cause(&known, self.setup.owner));
        let make = move || {
            let _one = lock(&making);
            let mut c = of.conversation(resume.as_deref())?;
            goals.iter().for_each(|g| of.talks_of_goals(&mut c, g, user.clone()));
            Ok::<_, String>((c, of.beside(), of.judges(auto::DANGER, auto::ALLOWED)))
        };
        let (mut c, beside, judges) = aside(make).await.map_err(|e| e.to_string())??;
        for rule in self.setup.allow.iter().map(String::as_str).chain(self.front.posting().iter().copied()) {
            c.settings = c.settings.allow(rule)?;
        }
        c.mcp.extend(self.setup.mcp.iter().cloned());
        c.place = Some(self.place(thread, &known));
        // It says whose word counts where.
        c.settings.guard(&book_in(&self.setup.data));
        c.settings.guard(&self.setup.data.join(crate::search::FILE));
        c.model = beside.model(self.model(thread));
        let auto = Arc::new(Auto::new(self.auto.clone(), judges, self.setup.owner, known.clone()));
        // Around the rest, which learns from what the owner answers.
        let owner = beside.user(self.front.owner(thread, true, cause(&known, self.setup.owner)));
        c.approver = Arc::new(Judged { auto: auto.clone(), owner, project: c.settings.project().into(), up_to_owner: self.front.up_to_owner() });
        c.reviewer = Some(auto);
        let mut c = self.front.shape(thread, true, c)?;
        if all.reviews() {
            let counts = if self.setup.choices.passed {
                format!("count at once, and {} takes one back", self.front.command("undo-learned"))
            } else {
                "wait as drafts until your owner agrees".into()
            };
            c.options.system += &format!("\n\nThe harness has you go over each conversation by yourself, once nobody wrote there for 30 minutes and you are not \
                needed elsewhere. You then look at all of it, also at what others wrote, and keep what helps you later. Changes of your character and skills \
                from that {counts}. You don't remember doing it, so if you are asked about it, say that it happens this way.");
        }
        Ok((c, beside))
    }

    /// `open` is set once the session is.
    async fn config(&self, thread: u64, known: Knows, stage: &Arc<F::Stage>, open: &Arc<AtomicBool>, resume: Option<String>) -> Result<(Config, Option<Arc<dyn Beside>>), String> {
        let (mut c, beside) = match self.assistant.as_ref().filter(|_| self.is_work(thread)) {
            Some(all) => self.work_config(thread, known, all, resume.clone()).await.map(|(c, b)| (c, Some(b)))?,
            None => (self.talk_config(thread, &known)?, None),
        };
        c.resume = resume;
        // Also those of threads with others, once the owner turned it on.
        c.requests = self.assistant.as_ref().and_then(|a| a.requests()).cloned();
        let work = beside.is_some();
        // Work has it already.
        if let Some(a) = self.assistant.as_ref().filter(|_| !work) {
            a.traffic().offer(&mut c)?;
        }
        let secret = self.setup.database.secret();
        let search = self.search.as_ref().and_then(|s| s.key());
        let keys = self.setup.keys.iter().map(|(name, key)| (name.as_str(), key.as_str()));
        keys.chain(secret).chain(search).for_each(|(name, key)| c.settings.hide_key(name, key));
        let (stage, open, for_owner, outages) = (stage.clone(), open.clone(), self.for_owner.clone(), self.outages.clone());
        c.options.events = Some(Listener::new(move |e| match e {
            Event::NotSaved { why } => {
                eprintln!("Thread {thread} could not be saved: {why}");
                let mut outages = lock(&outages);
                if !outages.told.contains(&thread) {
                    outages.waiting.entry(thread).or_insert_with(Instant::now);
                }
            }
            Event::Restarted { .. } => stage.void(),
            // News from other conversations, or of the upkeep.
            Event::Plugin { plugin, text, data } if work && (!open.load(Ordering::SeqCst) || plugin == "upkeep") => {
                let mut news = lock(&for_owner);
                // The upkeep tells each thing once, so the same words can be about something new.
                let is_new = if plugin == "upkeep" { !news.waiting.contains(text) } else { news.known.insert(text.clone()) };
                if is_new {
                    news.waiting.push(text.clone());
                }
                if let Some(number) = data["id"].as_u64().filter(|_| plugin == "growth" && data["input"].is_object()) {
                    news.drafts.insert(text.clone(), number);
                }
            }
            Event::Plugin { text, .. } if work => stage.tell(text),
            _ => {}
        }));
        Ok((c, beside))
    }

    /// Only talk, for whoever is there. Nothing that is known elsewhere is in here.
    fn talk_config(&self, thread: u64, known: &Knows) -> Result<Config, String> {
        let mut settings = Settings::new(&self.project).map_err(|e| e.to_string())?.refuse_keys(&[]);
        // Even if a rule allows it one day.
        for tool in ["Bash", "PowerShell", "Write", "Edit", "NotebookEdit"] {
            settings = settings.deny(tool)?;
        }
        for tool in self.front.posting() {
            settings = settings.allow(tool)?;
        }
        let mut c = Config::new(self.model(thread), settings, self.front.owner(thread, false, cause(known, self.setup.owner)));
        let mut tools = vec!["AskUserQuestion", "Remind", "Reminders"];
        if self.setup.project.is_some() {
            tools.extend(["Read", "Glob", "Grep"]);
        }
        if self.setup.web {
            tools.push("WebFetch");
            if let Some(s) = &self.search {
                s.offer(&mut c);
                tools.push("WebSearch");
            }
        }
        c.tools = Some(tools.into_iter().map(String::from).collect());
        // The usual prompt tells about this computer, and the rules of a project are for those who work on it.
        c.layered = false;
        c.skills.clear();
        // What was said in one thread stays there.
        c.off = vec![Feature::Memory, Feature::History, Feature::Tasks, Feature::Agents, Feature::Workflows, Feature::Worktrees];
        // It only starts anew when the owner writes, so the same reaction to a few guests would end a turn. The limits for
        // steps and posts hold for each message.
        c.off.push(Feature::LoopGuard);
        c.options.max_steps = STEPS;
        c.store = Some(self.store.clone());
        c.reach = self.setup.choices.reach.clone();
        if self.assistant.is_some() {
            // It learns from this conversation, too. None of what it knows is in here, since others hear it.
            (c.agents, c.agent) = (Some(self.setup.home().join("agents")), Some(AGENT.into()));
            c.place = Some(self.place(thread, known));
            c.model = self.watched(c.model);
        }
        self.front.shape(thread, false, c)
    }

    async fn start(&self, thread: u64, known: Knows) -> Result<Live<F::Stage>, String> {
        let (work, owner) = (self.is_work(thread), self.setup.owner);
        let stage = Arc::new(self.front.stage(thread, work, speaker(&known))?);
        let of = known.clone();
        let who = move || {
            let known = lock(&of);
            (known.speaker, known.said.back().filter(|_| known.speaker == owner).cloned(), known.cause)
        };
        let reminds = remind::tools(thread, work, owner, Arc::new(who), &self.reminders);
        let only_look = (!work).then(|| self.front.posting());
        let door = Arc::new(Door { others: OnceLock::new(), reminds: Mutex::new(reminds.into()), owner, known: known.clone(), at: (thread, self.direct.clone()), only_look });
        let mut resume = lock(&self.book).threads.get(&thread).and_then(|t| t.session.clone());
        // One is only in the store once its first message is saved, which can fail after its id was kept here.
        if let Some(id) = resume.clone() {
            let store = self.store.clone();
            let is_gone = aside(move || store.get(&id).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)).await;
            resume = resume.filter(|_| !is_gone.is_ok_and(|gone| gone));
        }
        let open = Arc::new(AtomicBool::new(false));
        let (mut config, beside) = self.config(thread, known, &stage, &open, resume).await?;
        config.plugins.extend([stage.plugin(), door.clone()]);
        let is_new = config.resume.is_none();
        let agent = session::start(config).await.map_err(|e| e.to_string())?;
        open.store(true, Ordering::SeqCst);
        if is_new {
            self.change(thread, |t| t.session = Some(agent.address().session().into())).map_err(|e| e.to_string())?;
        }
        let others = door.others.get().cloned().ok_or("The session has no way in for others.")?;
        Ok(Live { agent, others, stage, beside, owed: None })
    }

    /// Takes a message in a thread, and gives the answer to post there. It is empty if a reaction or the like was enough. Also
    /// says whether that is no answer, but only tells that there is none, such as while the model can't be reached.
    pub async fn hear(&self, thread: u64, said: Said<'_, <F::Stage as Stage>::Came>) -> (String, bool) {
        let place = said.place.unwrap_or_else(|| self.line_up(thread, said.by));
        let room = self.room(thread);
        // One after the other, in the order in which they came. What the agent does there by itself goes first meanwhile.
        let waits = Waiter::new(&room.awaited);
        place.is_first().await;
        let mut live = room.live.lock().await;
        drop(waits);
        // If this is dropped before the agent hears the message, nobody waits for it any more. Before the lock goes, since the next one can begin then.
        let _clears = Clears(room.known.clone());
        room.stopped.store(false, Ordering::SeqCst);
        let Live { agent, others, stage, beside, .. } = match self.opened(thread, &room, &mut live).await {
            Ok(live) => live,
            Err(e) => return (e, true),
        };
        place.loads();
        let came = {
            let mut stops = std::pin::pin!(room.stops.notified());
            // From here on, none is missed.
            stops.as_mut().enable();
            let stopped = async {
                if !room.stopped.load(Ordering::SeqCst) {
                    stops.await;
                }
            };
            tokio::select! {
                biased;
                () = stopped => None,
                came = said.came => Some(came),
            }
        };
        let Some(came) = came else {
            let who = (said.by != self.setup.owner).then(|| format!("{} {}", self.front.person(), said.by));
            place.given_up(|later| {
                // What reached the agent already is among the later ones too, except behind a message by someone else.
                let sent: Vec<_> = agent.steer().take_said().into_iter().filter(|t| !later.contains(t)).collect();
                let mut known = lock(&room.known);
                later.iter().chain(&sent).for_each(|t| known.take_back(t));
                // Those that the stop took already come again here, in their order.
                lock(&room.unheard).retain(|(who, t)| who.is_some() || !later.contains(t));
                let before = (!said.earlier.is_empty()).then(|| (Some("people in the channel".into()), said.earlier.clone()));
                let mine = [(who, said.text.to_string())].into_iter().chain(later.into_iter().chain(sent).map(|t| (None, t)));
                lock(&room.unheard).extend(before.into_iter().chain(mine).filter(|(_, t)| !t.is_empty()));
            });
            return ("Stopped. I did not begin with this message.".into(), false);
        };
        self.speaks(thread, said.by);
        {
            let mut known = lock(&room.known);
            known.speaker = said.by;
            known.begins(said.by);
        }
        for (who, text) in std::mem::take(&mut *lock(&room.unheard)) {
            let head = |who: &str| format!("Before the next message, {who} wrote what follows, and your owner stopped you before you heard it. So nothing was done about it, and it asks for nothing now.");
            match who {
                Some(who) => others.send_by_others(&head(&who), &text),
                None => others.send(format!("{}\n{text}", head("your owner"))),
            }
        }
        let came = stage.arrives(came);
        tell_earlier(others, &said.earlier);
        stage.begins(said.show);
        self.front.turn(thread);
        let before = agent.messages().len();
        // Someone waits for the answer, whoever wrote. The harness only knows that of what the owner says.
        let urgent = Asker { urgent: true, ..Asker::default() };
        let ended = if said.by == self.setup.owner {
            place.later(|later| {
                let mut known = lock(&room.known);
                later.iter().for_each(|t| known.take_back(t));
                [said.text].iter().chain(&later).for_each(|t| known.say(t));
            });
            // The names of files are not what the owner said.
            if !came.is_empty() {
                others.send_by_others("This came with the owner's message.", &came);
            }
            self.tell_shown(thread, others);
            let steer = agent.steer();
            if said.text.is_empty() {
                place.heard(&steer, others);
            } else {
                // What the owner wrote after this one would count as earlier if the agent got it before.
                lock(&room.known).next = Some((said.text.into(), place, steer, others.clone()));
            }
            let mut heard = |t: &str| stage.heard(t);
            let work = async {
                match said.text {
                    "" => agent.go_on(&mut heard).await,
                    text => agent.say(text, &mut heard).await,
                }
            };
            let ended = stage.during(urgent.asks(work)).await;
            // If it ended before that, what came later waits for the next turn.
            let follows = lock(&room.known).heard();
            if let Some(follows) = follows {
                follows();
            }
            ended
        } else {
            drop(place);
            // The name is by them too, so it stands with their text and not in what the harness says.
            let head = format!("{} {}, who is not the owner.", new_message(self.front.person()), said.by);
            others.send_by_others(&head, format!("{} writes:\n{}\n{came}", line(said.name, 40), said.text).trim_end());
            let mut heard = |t: &str| stage.heard(t);
            stage.during(urgent.asks(agent.go_on(&mut heard))).await
        };
        *lock(&room.used) = Instant::now();
        let failed = ended.is_err();
        let text = answer(thread, agent, before, stage.as_ref(), self.front.begins_anew(), beside.as_ref(), ended);
        let is_none = failed || text.starts_with(NOTHING);
        (text, is_none)
    }

    /// Keeps who is being answered in a thread for work.
    fn speaks(&self, thread: u64, who: u64) {
        let speaker = lock(&self.book).threads.get(&thread).map(|t| t.speaker);
        if self.is_work(thread) && speaker != Some(who) {
            if let Err(e) = self.change(thread, |t| t.speaker = who) {
                eprintln!("The thread {thread} could not be saved: {e}");
            }
        }
    }

    /// The session of a thread, which is opened if it is not yet.
    async fn opened<'a>(&self, thread: u64, room: &Room<F::Stage>, live: &'a mut Option<Live<F::Stage>>) -> Result<&'a mut Live<F::Stage>, String> {
        if live.is_none() {
            let new = self.start(thread, room.known.clone()).await.map_err(|e| {
                eprintln!("Thread {thread} could not be opened: {e}");
                "I can't open this conversation. The log of the bot says why.".to_string()
            })?;
            // What they allowed before a restart still holds.
            let (session, speaker) = lock(&self.book).threads.get(&thread).map_or((None, 0), |t| (t.session.clone(), t.speaker));
            lock(&room.known).speaker = speaker;
            let store = self.store.clone();
            if let Ok(Some(talk)) = aside(move || session.and_then(|id| store.talk(&id).ok())).await {
                let mut known = lock(&room.known);
                known.said.clear();
                talk.parts().iter().for_each(|p| if let What::User(t) = &p.what { known.say(t) });
            }
            *lock(&room.steer) = Some((new.agent.steer(), new.others.clone()));
            *live = Some(new);
        }
        live.as_mut().ok_or_else(String::new)
    }

    /// Notes what the owner thinks of an answer, by a sign on the message in which it was posted at this time. `good` is nothing if they took a sign back,
    /// which `was` good or not. False if that message is no answer of the agent.
    pub async fn rates(&self, thread: u64, text: &str, posted: std::time::SystemTime, good: Option<bool>, was: bool) -> bool {
        let session = lock(&self.book).threads.get(&thread).and_then(|t| t.session.clone());
        let (store, place, text) = (self.store.clone(), self.label_of(thread), text.to_string());
        let done = aside(move || store.rate_posted(&place, session.as_deref(), &text, posted, good, was)).await.and_then(|done| done);
        done.unwrap_or_else(|e| {
            eprintln!("What the owner thinks of an answer in {thread} could not be saved: {e}");
            false
        })
    }

    /// Does one of the owner's commands about the conversation of a thread. Gives what to post.
    pub async fn command(&self, thread: u64, name: &str, rest: &str) -> String {
        let session = lock(&self.book).threads.get(&thread).and_then(|t| t.session.clone());
        let failed = |e: io::Error| {
            eprintln!("Thread {thread}, {name}: {e}");
            "That did not work. The log of the bot says why.".to_string()
        };
        match (name, &session) {
            ("stop", _) if self.stop(self.setup.owner, thread) => return String::new(),
            ("stop", _) => return "There is nothing to stop here.".into(),
            ("rename", _) if rest.is_empty() => return "Say which name.".into(),
            ("rename", Some(id)) => {
                let name = line(rest, 80);
                let (store, id, new) = (self.store.clone(), id.clone(), name.clone());
                let done = aside(move || store.rename(&id, Some(&new))).await.and_then(|done| done);
                return done.map_or_else(failed, |()| format!("This conversation is now called {name}."));
            }
            ("good" | "bad", Some(id)) => {
                let (store, id, rest, good) = (self.store.clone(), id.clone(), rest.to_string(), name == "good");
                let called = self.front.command(name);
                let said = aside(move || store.feedback_command(&id, good, &called, &rest)).await;
                return said.map_or_else(failed, |said| said.unwrap_or_else(|why| why));
            }
            ("resume", _) if rest.is_empty() => return self.saved(thread).await.unwrap_or_else(failed),
            ("rename" | "branch" | "compact" | "continue" | "undo" | "good" | "bad", None) => return "Nothing was said here yet.".into(),
            _ => {}
        }
        let room = self.room(thread);
        // These change what the agent works with.
        let Ok(mut live) = room.live.try_lock() else { return format!("I'm at work here. {} ends that.", self.front.command("stop")) };
        *lock(&room.used) = Instant::now();
        // While the store is asked, nothing may reach the agent that is about to go. It waits, and begins a turn after this.
        let leaves = matches!(name, "branch" | "resume" | "clear");
        let mut shut = Shut(&room.steer, leaves.then(|| self.lines.alone(|| lock(&room.steer).take())).flatten());
        // Gives a word about what the owner wrote and that agent had not read.
        let mut leave = |to: Option<String>| {
            let missed = live.take().map(|l| l.agent.steer().take_said()).unwrap_or_default();
            shut.1 = None;
            *lock(&room.steer) = None;
            *lock(&room.known) = Known::default();
            lock(&room.unheard).clear();
            self.change(thread, |t| (t.session, t.speaker) = (to, 0))?;
            Ok(missed.iter().map(|t| format!("\nI did not get to this any more, so say it again if it still counts: {}", line(t, 500))).collect::<String>())
        };
        match (name, session) {
            ("clear", _) => return leave(None).map_or_else(failed, |missed| format!("This thread begins anew. {} finds the conversation from before.{missed}", self.front.command("resume"))),
            ("branch", Some(id)) => {
                let (store, of) = (self.store.clone(), id.clone());
                let done = aside(move || store.branch(&of)).await.and_then(|copy| leave(Some(copy?)));
                return done.map_or_else(failed, |missed| format!("This is a copy from here on. The conversation from before is `{id}`.{missed}"));
            }
            ("resume", _) => {
                let id = match self.saved_as(thread, rest).await {
                    Ok(Ok(id)) => id,
                    Ok(Err(why)) => return why,
                    Err(e) => return failed(e),
                };
                return leave(Some(id)).map_or_else(failed, |missed| format!("This thread goes on with that conversation.{missed}"));
            }
            ("effort", _) => {
                let all = self.setup.efforts.join(", ");
                if self.setup.thinks.is_none() || all.is_empty() {
                    return "This model can't be told how much to think.".into();
                }
                if rest.is_empty() {
                    let now = lock(&self.book).threads.get(&thread).and_then(|t| t.effort.clone()).unwrap_or("as much as it does by itself".into());
                    return format!("The model thinks: {now}. There are: {all}");
                }
                let Some(level) = self.setup.efforts.iter().find(|l| l.eq_ignore_ascii_case(rest)) else { return format!("There are: {all}") };
                if let Err(e) = self.change(thread, |t| t.effort = Some(level.clone())) {
                    return failed(e);
                }
                if let Some(live) = live.as_mut() {
                    let model = self.model(thread);
                    live.agent.set_model(if let Some(b) = &live.beside { b.model(model) } else { self.watched(model) });
                }
                return format!("From here on, the model thinks: {level}.");
            }
            _ => {}
        }
        room.stopped.store(false, Ordering::SeqCst);
        let Live { agent, stage, beside, .. } = match self.opened(thread, &room, &mut live).await {
            Ok(live) => live,
            Err(e) => return e,
        };
        if room.stopped.load(Ordering::SeqCst) {
            return "Stopped.".into();
        }
        let done = match name {
            "compact" => match agent.compact(rest).await {
                Compacting::Done => format!("Summed up. The conversation now takes {} of {} tokens.", agent.size(), agent.limit()),
                Compacting::Nothing => "There is nothing yet that a summary could make shorter.".into(),
                Compacting::Failed => "The model gave no summary, so the conversation stays as it was.".into(),
                Compacting::Stopped => "Stopped. The conversation stays as it was.".into(),
            },
            "undo" => match agent.take_back() {
                Some(text) => {
                    lock(&room.known).take_back(&text);
                    format!("Taken back: {}", line(&text, 200))
                }
                None => "There is nothing to take back: the last message has an answer.".into(),
            },
            "continue" => {
                self.front.turn(thread);
                // The owner wants this now, whoever wrote last.
                lock(&room.known).begins(self.setup.owner);
                let before = agent.messages().len();
                stage.task();
                stage.begins(Show::All);
                let mut heard = |t: &str| stage.heard(t);
                let ended = stage.during(Asker { urgent: true, ..Asker::default() }.asks(agent.go_on(&mut heard))).await;
                answer(thread, agent, before, stage.as_ref(), self.front.begins_anew(), beside.as_ref(), ended)
            }
            other => format!("There is no command {other} here."),
        };
        *lock(&room.used) = Instant::now();
        done
    }

    /// Posts the reminders that are due. Gives those that are tasks, for [`Host::work_on`]. They wait while the model is `off`.
    pub async fn remind(&self, now: jiff::Timestamp, off: bool) -> Vec<Reminder> {
        let mut tasks = vec![];
        let due = self.reminders.due(now);
        lock(&self.failed).retain(|id, _| due.iter().any(|r| r.id == *id));
        for r in due {
            if r.task {
                // It stays open until its turn begins, so that it is not lost if the bot stops before.
                if !off && lock(&self.waiting).insert(r.id) {
                    tasks.push(r);
                }
                continue;
            }
            if let Err(e) = self.front.remind(r.thread, if r.who == 0 { self.setup.owner } else { r.who }, &r.text).await {
                eprintln!("Reminder {} could not be posted: {e}", r.id);
                // Counted from the first try and not from when it was due, since the computer can have slept since then.
                let tries = {
                    let mut failed = lock(&self.failed);
                    let tries = failed.entry(r.id).or_default();
                    *tries += 1;
                    *tries
                };
                if tries < TRIES {
                    continue;
                }
                eprintln!("Reminder {} is given up: {}", r.id, r.text);
            }
            if let Err(e) = self.reminders.done(r.id, now) {
                eprintln!("The reminders could not be saved: {e}");
            }
        }
        tasks
    }

    /// Has the agent do a task that it set itself for now.
    pub async fn work_on(&self, task: Reminder) {
        let thread = task.thread;
        let room = self.room(thread);
        let mut live = room.live.lock().await;
        let now = jiff::Timestamp::now().max(task.at);
        // It can have been cancelled while others were before it.
        if !self.reminders.due(now).iter().any(|r| r.id == task.id) {
            lock(&self.waiting).remove(&task.id);
            return;
        }
        room.stopped.store(false, Ordering::SeqCst);
        let opened = self.opened(thread, &room, &mut live).await;
        let opened = opened.and_then(|l| if room.stopped.load(Ordering::SeqCst) { Err("You stopped it.".into()) } else { Ok(l) });
        if let Err(e) = self.reminders.done(task.id, now) {
            eprintln!("The reminders could not be saved: {e}");
        }
        lock(&self.waiting).remove(&task.id);
        let Live { agent, others, stage, beside, .. } = match opened {
            Ok(live) => live,
            Err(why) => {
                let text = format!("I could not begin task {}: {}\n{why}", task.id, line(&task.text, 200));
                if let Err(e) = self.front.post(thread, &text).await {
                    eprintln!("Could not post in {thread}: {e}");
                }
                return;
            }
        };
        let by = if task.who == self.setup.owner { "your owner".into() } else { format!("{} {}, who is not the owner", self.front.person(), task.who) };
        others.send(format!("Now is the time for task {} that you set yourself with Remind, when {by} asked. Do it, and tell them how it went:\n{}", task.id, task.text));
        self.speaks(thread, task.who);
        stage.task();
        {
            let mut known = lock(&room.known);
            known.speaker = task.who;
            known.begins(task.cause.unwrap_or(task.who));
            // The owner's own words, and not the text of the agent. What they said since then counts more, so they come first.
            if let Some(asked) = task.asked.filter(|a| task.who == self.setup.owner && !known.said.contains(a)) {
                known.said.push_front(asked);
            }
        }
        let before = agent.messages().len();
        stage.begins(Show::Steps);
        self.front.turn(thread);
        let mut heard = |t: &str| stage.heard(t);
        let ended = stage.during(room.alone().asks(agent.go_on(&mut heard))).await;
        *lock(&room.used) = Instant::now();
        let text = answer(thread, agent, before, stage.as_ref(), self.front.begins_anew(), beside.as_ref(), ended);
        drop(live);
        if let Err(e) = self.front.post(thread, &text).await {
            eprintln!("Could not post in {thread}: {e}");
        }
    }

    pub fn model_name(&self) -> &str {
        self.setup.model.name()
    }

    /// Whether the model can be told how much to think.
    pub fn efforts(&self) -> bool {
        self.setup.thinks.is_some() && !self.setup.efforts.is_empty()
    }

    /// How the conversation of a thread stands.
    pub fn status(&self, thread: u64) -> String {
        let (session, effort) = lock(&self.book).threads.get(&thread).map_or((None, None), |t| (t.session.clone(), t.effort.clone()));
        let Some(id) = session else { return "Conversation: none yet".into() };
        let mut text = format!("Conversation: `{id}`{}", if self.is_work(thread) { ", with all tools" } else { "" });
        if let Ok(s) = self.store.get(&id) {
            text += &format!("{}, {} messages", s.name.map(|n| format!(" \"{}\"", line(&n, 80))).unwrap_or_default(), s.messages);
        }
        if let Some(level) = effort {
            text += &format!("\nThinks: {level}");
        }
        let room = lock(&self.rooms).get(&thread).cloned();
        text += &match room.as_ref().map(|r| r.live.try_lock()) {
            Some(Err(_)) => "\nAt work".into(),
            Some(Ok(live)) => live.as_ref().map(|l| format!("\nFull: {} of {} tokens", l.agent.size(), l.agent.limit())).unwrap_or_default(),
            None => String::new(),
        };
        text
    }

    /// The thread that a saved conversation goes on in.
    fn home_of(&self, id: &str) -> Option<u64> {
        lock(&self.book).threads.iter().find(|(_, t)| t.session.as_deref() == Some(id)).map(|(at, _)| *at)
    }

    /// The conversations that can go on in this thread. Where others read, that are those from there, and none of them goes on in private: what was
    /// recalled for the owner alone would be in it once it is back.
    async fn list_for(&self, thread: u64) -> io::Result<Vec<misan_harness::store::Session>> {
        let (store, which, label) = (self.store.clone(), self.which(thread), self.label_of(thread));
        let has_place = self.assistant.is_some();
        let is_shared = places::is_shared(&label);
        let fits = move |at: Option<&str>| if is_shared { at == Some(&label) } else { !at.is_some_and(places::is_shared) };
        let mut all = aside(move || store.list(&which)).await??;
        all.retain(|s| !has_place || fits(s.place.as_deref()));
        Ok(all)
    }

    /// The newest conversations, for the owner to choose from.
    async fn saved(&self, thread: u64) -> io::Result<String> {
        let mut all = self.list_for(thread).await?;
        all.truncate(10);
        if all.is_empty() {
            return Ok("Nothing is saved yet.".into());
        }
        let each = all.iter().map(|s| {
            let at = self.home_of(&s.id).map(|at| format!(", in {}", self.front.link(at))).unwrap_or_default();
            let what = s.name.as_deref().or(s.first.as_deref()).unwrap_or("without a message by you");
            format!("- `{}` {} ({} messages{at})", s.id, line(what, 60), s.messages)
        });
        Ok(format!("{}\n{} goes on with one here.", each.collect::<Vec<_>>().join("\n"), self.front.command("resume ID")))
    }

    /// The one conversation whose id begins like this, if it can go on in another thread.
    async fn saved_as(&self, thread: u64, id: &str) -> io::Result<Result<String, String>> {
        let all = self.list_for(thread).await?;
        let mut fit = all.into_iter().filter(|s| s.id.starts_with(id));
        Ok(match (fit.next(), fit.next()) {
            (Some(s), None) => match self.home_of(&s.id) {
                Some(at) => Err(format!("That one goes on in {}.", self.front.link(at))),
                None => Ok(s.id),
            },
            (None, _) => Err(format!("There is no such conversation. {} shows them.", self.front.command("resume"))),
            _ => Err("More than one begins like that. Give more of the id.".into()),
        })
    }
}

/// Keeps the way to an agent closed until this is dropped.
struct Shut<'a>(&'a Mutex<Option<(Steer, Notices)>>, Option<(Steer, Notices)>);

impl Drop for Shut<'_> {
    fn drop(&mut self) {
        if let Some(way) = self.1.take() {
            *lock(self.0) = Some(way);
        }
    }
}

struct Clears(Knows);

impl Drop for Clears {
    fn drop(&mut self) {
        let next = lock(&self.0).next.take();
        drop(next);
    }
}

/// Tells whose message is being answered.
fn speaker(known: &Knows) -> Speaker {
    let known = known.clone();
    Arc::new(move || lock(&known).speaker)
}

/// Tells who caused what an agent does.
fn cause(known: &Knows, owner: u64) -> Cause {
    let known = known.clone();
    Arc::new(move |agent| lock(&known).cause_of(agent, owner))
}

/// Tells what was said in a channel before a message, if anything was.
fn tell_earlier(others: &Notices, earlier: &str) {
    if !earlier.is_empty() {
        others.send_by_others(&format!("{EARLIER}, the oldest first. It is only there so that you know what it is about. Your owner's lines begin with [the owner], and nobody else's do."), earlier);
    }
}

const NOTHING: &str = "I have nothing to say to that.";

/// What to post after a turn.
fn answer<S: Stage>(
    thread: u64, agent: &mut Agent, before: usize, stage: &S, anew: &str, beside: Option<&Arc<dyn Beside>>,
    ended: Result<Ended, ModelError>,
) -> String {
    if let (Some(b), Ok(how)) = (beside, &ended) {
        b.ended(how);
    }
    let finished = agent.take_finished();
    let said = said_after(thread, agent, before, &finished, stage, anew, ended);
    stage.ends(with_finished(finished, said.replace(QUIET, "").trim()))
}

/// The answer behind those that were finished before a new message made the agent go on. Nobody else would tell them.
fn with_finished(finished: Vec<String>, said: &str) -> String {
    let finished: Vec<_> = finished.iter().map(|t| t.replace(QUIET, "").trim().to_string()).filter(|t| !t.is_empty()).collect();
    let said = if finished.is_empty() || said != NOTHING { said } else { "" };
    finished.into_iter().chain([said.to_string()]).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n")
}

#[allow(clippy::too_many_arguments)]
fn said_after<S: Stage>(thread: u64, agent: &Agent, before: usize, finished: &[String], stage: &S, anew: &str, ended: Result<Ended, ModelError>) -> String {
    match ended {
        // What it said next to its calls is there already.
        Ok(Ended::Answer(text)) if stage.posted() && text.trim().is_empty() => String::new(),
        Ok(Ended::Answer(text)) if text.trim().is_empty() => {
            // It may have said it before, next to a call.
            let new = agent.messages().get(before..).unwrap_or_default();
            let texts = new.iter().filter_map(|m| if let Message::Assistant(r) = m { Some(r.text.trim()) } else { None });
            match texts.filter(|t| !t.is_empty() && !finished.iter().any(|f| f.trim() == *t)).collect::<Vec<_>>().join("\n\n") {
                none if none.is_empty() && !stage.acted() => NOTHING.into(),
                said => said,
            }
        }
        Ok(Ended::Answer(text)) => text,
        Ok(Ended::Refused(_)) => "The model declined to answer that.".into(),
        Ok(Ended::CutOff) => "My answer got too long. Ask for less at a time.".into(),
        Ok(Ended::StepLimit) => "That took too many steps, so I stopped.".into(),
        Ok(Ended::Stopped) => "Stopped.".into(),
        Ok(Ended::EndedBy { why, .. }) => {
            eprintln!("Thread {thread}: the turn was ended: {why}");
            "I was not getting on with this, so I stopped.".into()
        }
        Err(e) => {
            // It can hold addresses and names of the service, which are not for everyone.
            eprintln!("Thread {thread}: {e}");
            match e.kind {
                ErrorKind::Rejected => format!("The service of the model did not take this conversation. {anew}"),
                ErrorKind::Credit => "The service of the model wants to be paid before it answers again. Only my owner can do that.".into(),
                ErrorKind::NotAllowed if e.message.contains("only local models") => {
                    "I can't ask this model, since only local models may be used here. Only my owner can change that.".into()
                }
                // Such as what its service may see, or cost.
                ErrorKind::NotAllowed => "I may not ask this model about this conversation. Only my owner can change that.".into(),
                _ => "I can't reach the model right now. Try again later.".into(),
            }
        }
    }
}

#[cfg(test)]
mod tests;
