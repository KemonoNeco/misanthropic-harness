//! What tasks and their graphs consist of.

use crate::Brought;
use misan_database::Error;
use misan_harness::model::Model;
use misan_harness::plugin::Plugin;
use misan_harness::session::Config;
use std::fmt::Display;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

macro_rules! words {
    ($(#[$of_all:meta])* $name:ident { $($(#[$of_one:meta])* $one:ident = $word:literal,)* }) => {
        $(#[$of_all])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$of_one])* $one,)* }

        impl $name {
            pub const ALL: &[$name] = &[$($name::$one,)*];

            /// The word that stands for it in the database.
            pub fn name(self) -> &'static str {
                match self { $($name::$one => $word,)* }
            }

            /// Nothing is guessed for a word that only a later version of this program knows.
            pub(crate) fn of(word: &str) -> Result<$name, Error> {
                let is = Self::ALL.iter().find(|a| a.name() == word);
                is.copied().ok_or_else(|| Error::Other(format!("The database has something unknown in the goals: {word}")))
            }
        }

        impl Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(self.name())
            }
        }
    };
}

words!(Kind {
    /// What the user wants. Each has a [`Proof`].
    Goal = "goal",
    /// Something that has to be so for a goal to be reached. The user sets it with the goal, and it has a [`Proof`] of its own.
    Criterion = "criterion",
    /// A piece of work, for one worker.
    Item = "item",
    /// Something that was found.
    Fact = "fact",
    /// Something that the user or the planner wants others to heed.
    Hint = "hint",
    /// Stands for older nodes in an overview. They stay.
    Digest = "digest",
});

impl Kind {
    /// Whether it is something that the user wants, and so has a proof.
    pub fn is_aim(self) -> bool {
        matches!(self, Kind::Goal | Kind::Criterion)
    }
}

words!(/// What a node can be in. Which of them its kind can have is up to the database.
State {
    Open = "open",
    /// The harness found the goal proven.
    Proven = "proven",
    Dropped = "dropped",
    /// A worker is at it.
    Claimed = "claimed",
    /// Handed in, but not looked at yet.
    Reported = "reported",
    Done = "done",
    Blocked = "blocked",
    OutOfSteps = "out_of_steps",
    Stopped = "stopped",
    /// Looked at and found right.
    Counts = "counts",
    TurnedDown = "turned_down",
    Withdrawn = "withdrawn",
    Used = "used",
    Kept = "kept",
});

words!(/// What a link from one node to another says.
What {
    PartOf = "part_of",
    Supports = "supports",
    About = "about",
    Replaces = "replaces",
    Digests = "digests",
    /// From an item to an item that has to be done first, or to a fact that it follows from.
    After = "after",
});

words!(/// What ties one thing of the map to another.
Tie {
    /// Such as a service to its server.
    PartOf = "part_of",
    /// What led there, such as the page that named it.
    FoundBy = "found_by",
    /// What it works with, such as the operation of a service that a function calls.
    Uses = "uses",
});

words!(TaskState {
    Waiting = "waiting",
    Running = "running",
    Paused = "paused",
    Done = "done",
    Blocked = "blocked",
    NeedsUser = "needs_user",
    OutOfBudget = "out_of_budget",
    Stopped = "stopped",
});

words!(/// Who looked at whether a goal is reached.
Looks {
    /// By running a check or counting files.
    Harness = "harness",
    /// Another agent, which judged it.
    Judge = "judge",
    /// The agent that plans the work, which named a fact for it.
    Planner = "planner",
    User = "user",
    /// Nobody did. A fact that it rested on was withdrawn, so what was found before counts no longer.
    Fact = "fact",
});

words!(LimitState {
    /// The words for it are not the user's, so it only holds once the user says so.
    Suggested = "suggested",
    /// It holds.
    On = "on",
    /// The user doesn't want it. No agent can bring it back.
    Dropped = "dropped",
});

impl TaskState {
    /// Whether the graph can't change any more, unless the user goes on with the task.
    pub fn has_ended(self) -> bool {
        !matches!(self, TaskState::Waiting | TaskState::Running | TaskState::Paused)
    }
}

/// How a task ends. The texts are for the user. Nothing is kept about where they come from, so no model gets them.
#[derive(Clone, Debug, PartialEq)]
pub enum End {
    /// At least one goal is proven, and the user dropped all others.
    Done,
    /// With the reason.
    Blocked(String),
    /// With what the user is asked for.
    NeedsUser(String),
    OutOfBudget,
    Stopped,
}

/// How a worker leaves an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    Done,
    /// Somebody still has to look at it.
    Reported,
    Blocked,
    OutOfSteps,
    Stopped,
    /// Given back, since nothing is wrong with the item, such as when the service of the model is away.
    Open,
}

macro_rules! ids {
    ($($(#[$of:meta])* $name:ident,)*) => {$(
        $(#[$of])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub i64);

        impl Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    )*};
}
ids! {
    /// Tasks that were added earlier have lower numbers. None is used again.
    TaskId,
    NodeId,
}

/// How a goal or a criterion is proven. The user says so when they set it. A goal also needs that the planner judges it to be reached, by a fact,
/// or another agent does, unless the user looked at it themselves.
#[derive(Clone, Debug, PartialEq)]
pub enum Proof {
    /// This command, with this tool, has to end without an error within this time. Kept in whole seconds.
    Check { tool: String, command: String, time: Duration },
    /// This share of the files that fit the pattern has to be checked.
    Measure { pattern: String, percent: u8 },
    /// The user looks.
    Look,
    /// No test or number shows it. The planner judges by a fact, or another agent looks at the work and judges, or else the user does.
    Judged,
}

/// Something that has to be so for a goal to be reached, in the words of the user or ones that they agreed to.
#[derive(Clone, Debug, PartialEq)]
pub struct Criterion {
    pub text: String,
    pub proof: Proof,
}

/// What a task may use. Kept in whole seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Budget {
    pub rounds: u32,
    pub tokens: u64,
    pub time: Duration,
}

/// What a goal gets if the user says nothing else. A program shows it whenever a goal is set, see
/// [`View::report`](crate::View::report).
impl Default for Budget {
    fn default() -> Budget {
        Budget { rounds: 30, tokens: 2_000_000, time: Duration::from_secs(2 * 60 * 60) }
    }
}

impl Display for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let s = if self.rounds == 1 { "" } else { "s" };
        write!(f, "{} round{s}, {} tokens, {}", self.rounds, in_threes(self.tokens), in_words(self.time))
    }
}

/// Such as 2,000,000.
pub(crate) fn in_threes(n: u64) -> String {
    let (digits, mut out) = (n.to_string(), String::new());
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Such as `1 h 5 min`. What is left out of a second counts as a whole one.
pub(crate) fn in_words(time: Duration) -> String {
    let s = time.as_secs().saturating_add(u64::from(time.subsec_nanos() > 0));
    let parts = [(s / 3600, "h"), (s % 3600 / 60, "min"), (s % 60, "s")];
    let some: Vec<_> = parts.iter().filter(|(n, _)| *n > 0).map(|(n, unit)| format!("{n} {unit}")).collect();
    if some.is_empty() { "0 s".into() } else { some.join(" ") }
}

/// A text of an agent, with where it comes from. One of the program or the user is made from a plain text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Words {
    /// Saved as it is, so take out keys before.
    pub text: String,
    /// Whether a part of it may come from others, such as from a web page. Then no model may take it for the word of the user.
    pub from_others: bool,
    /// The folders that whoever wrote it had read from. A model whose service may not see one of them must not get the text.
    pub folders: Vec<PathBuf>,
}

impl<T: Into<String>> From<T> for Words {
    fn from(text: T) -> Words {
        Words { text: text.into(), ..Words::default() }
    }
}

/// What a session is for within a task. Its tools and rules follow from that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// One agent plans and works.
    Alone,
    Planner,
    /// On this item.
    Worker(NodeId),
    /// Only looks at what others did.
    Checks,
}

/// Is asked before a session gets a text that comes from these folders, and notes that it had to do with them from then on. An error, which
/// says why for the model, keeps the text from it.
pub type Shows = Arc<dyn Fn(&[PathBuf]) -> Result<(), String> + Send + Sync>;

/// A session as the program made it ready.
pub struct Prepared {
    pub config: Config,
    /// Who decides which folders it may hear of. Without that, a model that is not on this computer only gets texts from the project.
    pub shows: Option<Shows>,
    /// The folders that its memory is from, if it has one. All that it writes counts as from there, too.
    pub knows: Vec<PathBuf>,
    /// For the models that can take over, see [`Hand::then`].
    pub others: Option<Others>,
}

/// What the program has to say about models that take over in a session.
#[derive(Clone)]
pub struct Others {
    /// Puts around such a model what the program put around the first one, with its service.
    #[allow(clippy::type_complexity)]
    pub around: Arc<dyn Fn(Arc<dyn Model>, Option<&str>) -> Arc<dyn Model> + Send + Sync>,
    /// Whether this service may see all that the session has read by now.
    pub may_see: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

/// Adds the guards of the program to a session that is to get text from these folders. An error keeps the work from this model.
pub type Prepare = Arc<dyn Fn(Config, &[PathBuf]) -> Result<Prepared, String> + Send + Sync>;

/// A model that the program lets work on tasks, as a planner or a worker.
#[derive(Clone)]
pub struct Hand {
    pub name: String,
    /// Whether it runs on this computer. Those share what the computer has, so only so many work at once.
    pub local: bool,
    /// Where its requests go, as the user cleared it. Nothing for a local one.
    pub service: Option<String>,
    /// Whether its requests cost money. Such a one only works with a limit for that ([`Crew::money`]).
    pub paid: bool,
    /// What a million tokens of it cost, in millionths of a dollar: those it reads, those from its cache, and those it writes. Only for the log of
    /// [choices](misan_harness::choices). It is the one that the limit in money counts with. So for Claude's own API, what it reads has the quarter
    /// on top that writing to the cache costs there, since a reply doesn't tell which of it was written to the cache.
    pub price: Option<[u64; 3]>,
    pub model: Arc<dyn Model>,
    pub prepare: Prepare,
    /// The limit in money for this model, if it has another price than the others. Without it, that of the [crew](Crew::money) goes around it. Both
    /// have to count for the same goal.
    pub money: Option<Arc<dyn Money>>,
    /// Who takes over when this model can't be asked, one after another, in the order of the user. Only their names, models, services and limits in
    /// money count, unless those before one are left out, such as where only local models are allowed: then its `prepare` does as well. One whose service may not see what the session read is skipped: without a word of the program ([`Prepared::others`]), that is
    /// each one elsewhere once the session read outside of the project.
    pub then: Vec<Hand>,
}

impl Hand {
    /// The same order with only those that fit. Nothing if there is none.
    pub(crate) fn only(&self, fits: impl Fn(&Hand) -> bool) -> Option<Hand> {
        let mut all = [self].into_iter().chain(&self.then).filter(|h| fits(h)).cloned();
        let first = all.next()?;
        Some(Hand { then: all.collect(), ..first })
    }

    /// One on this computer, with nothing that the program adds.
    pub fn local(name: &str, model: Arc<dyn Model>) -> Hand {
        let prepare: Prepare = Arc::new(|config, _| Ok(Prepared { config, shows: None, knows: vec![], others: None }));
        Hand { name: name.into(), local: true, service: None, paid: false, price: None, model, prepare, money: None, then: vec![] }
    }
}

/// The limit in money of one goal. It is the fourth part of the budget, and nothing passes it at all: a request goes out only if the most that
/// it can cost is still left. Who keeps the prices and the sum is up to the program.
pub trait Money: Send + Sync {
    /// Puts the limit around a model that costs money, for one session. The plugin, if there is one, goes into that session, such as to tell the
    /// user what they should know of the costs.
    fn around(&self, model: Arc<dyn Model>) -> (Arc<dyn Model>, Option<Arc<dyn Plugin>>);
    /// Whether there is no room for a request any more. This and the next can wait for the database.
    fn is_used_up(&self) -> bool;
    /// How it stands, for the user, such as `1.20 of 5.00 EUR`.
    fn say(&self) -> String;
}

/// Other models in it, such as those for pages or summaries, draw from the budget of the task, but the limit in money is only around the one
/// that is given. If they cost money, the program puts their limit around them.
///
/// Makes a session as the program makes each: with the settings of the project, the way to the user, and where it is saved.
pub type Make = Arc<dyn Fn(Arc<dyn Model>) -> Result<Config, String> + Send + Sync>;

/// Where the calls of workers run if not on the computer itself, such as in containers. The harness's own checks of their work run there too, since they
/// run what the workers wrote.
#[derive(Clone)]
pub struct Inside {
    /// For the session of a worker: gives it its tools, and keeps it from all others.
    pub worker: Arc<dyn Plugin>,
    /// For the session that runs the checks: only the tool for commands.
    pub checks: Arc<dyn Plugin>,
    /// The names of the tools of a worker.
    pub tools: Vec<String>,
    /// The same two with a network, for a goal of which the user wants that. Without them, such a goal has none either.
    pub with_network: Option<(Arc<dyn Plugin>, Arc<dyn Plugin>)>,
    /// The one for commands, with the text in `command` and the time in `seconds`. It has the shell of a Linux.
    pub run: String,
}

impl Inside {
    /// As the user wants it for this goal. Nothing if its work is done on the computer itself.
    fn of(self, info: &TaskInfo) -> Option<Inside> {
        if info.outside {
            return None;
        }
        let (worker, checks) = self.with_network.clone().filter(|_| info.network).unwrap_or((self.worker.clone(), self.checks.clone()));
        Some(Inside { worker, checks, ..self })
    }
}

/// What the session of a worker gets beside the tools for its item, such as what the user agreed to for this goal. It hears whether the worker is
/// [inside](Inside), and gives the names of the tools that it may have there besides. It can read files, so it runs where nobody waits for it.
pub type Equips = Arc<dyn Fn(&mut Config, bool) -> Result<Vec<String>, String> + Send + Sync>;

/// Who works on a task: one that plans, and those that do the work.
#[derive(Clone)]
pub struct Crew {
    pub make: Make,
    pub planner: Hand,
    /// Who gets an item is up to chance among those that are free and may do it. At least one.
    pub workers: Vec<Hand>,
    /// Picks one of so many, from 0 on, for each item. By chance, so that what is noted about it later compares the models fairly.
    pub picks: Picks,
    /// Judges whether a goal is reached. Without one, the model of the planner does.
    pub judge: Option<Hand>,
    /// Where the calls of the workers run. Without it, on this computer.
    pub inside: Option<Inside>,
    pub equips: Option<Equips>,
    /// The user wanted containers, and there are none here. Then a check asks each time, since it runs what the workers wrote, and the user agreed to
    /// that for a container.
    pub no_containers: bool,
    /// Whether the planner is a manager: it also looks at each result before it counts, and turns down what isn't right. For a strong model
    /// that leads cheaper ones.
    pub manager: bool,
    /// So often the manager turns down an item before it is blocked.
    pub times_down: u32,
    /// How many work at once, and how many models on this computer among all, the planner too.
    pub at_once: usize,
    pub local_at_once: usize,
    /// After this time in which nothing happened, the planner looks how it stands, with one request.
    pub quiet: Duration,
    /// How long to wait before each new try when a model can't be asked.
    pub waits: Vec<Duration>,
    pub money: Option<Arc<dyn Money>>,
}

/// Picks one of so many, from 0 on.
pub type Picks = Arc<dyn Fn(usize) -> usize + Send + Sync>;

fn by_chance(of: usize) -> usize {
    // Without random numbers there is nothing to compare either, and the work goes on.
    getrandom::u64().map_or(0, |n| (n % of.max(1) as u64) as usize)
}

impl Crew {
    /// With one worker at a time.
    pub fn new(make: Make, planner: Hand, workers: Vec<Hand>) -> Crew {
        let waits = [60, 300, 900].map(Duration::from_secs).into();
        Crew { make, planner, workers, picks: Arc::new(by_chance), judge: None, inside: None, equips: None, no_containers: false, manager: false, times_down: 3, at_once: 1, local_at_once: 1, quiet: Duration::from_secs(600), waits, money: None }
    }

    /// The name of one that costs money, if there is one.
    pub fn pays(&self) -> Option<&str> {
        self.models().find(|h| h.paid).map(|h| h.name.as_str())
    }

    /// As the user wants it for this goal.
    pub(crate) fn of(self, info: &TaskInfo) -> Crew {
        Crew { inside: self.inside.and_then(|i| i.of(info)), no_containers: self.no_containers && !info.outside && !info.alone, ..self }
    }

    /// All models that can be asked, also those that only take over.
    pub fn models(&self) -> impl Iterator<Item = &Hand> {
        [&self.planner].into_iter().chain(&self.workers).chain(&self.judge).flat_map(|h| [h].into_iter().chain(&h.then))
    }

    /// Whether it can work at all. Without a limit in money, none that costs any may.
    pub(crate) fn is_allowed(&self) -> Result<(), crate::Error> {
        if self.workers.is_empty() || self.at_once == 0 || self.local_at_once == 0 {
            return crate::wrong("A task needs at least one worker, and room for it.");
        }
        if let (Some(name), None) = (self.pays(), &self.money) {
            return crate::wrong(format!("{name} costs money, and this goal has no limit for that. Set one, or use other models."));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct NewTask {
    /// Any short mark that the caller makes for this one task. Adding it again under the same mark adds nothing, so whoever is
    /// not sure whether it was saved can just say it again.
    pub by: String,
    pub project: String,
    pub title: String,
    pub goals: Vec<(String, Proof)>,
    /// For the goal at this place in `goals`. All of them have to be proven for it. If a model suggested one, it only belongs here once the
    /// user agreed to its exact words.
    pub criteria: Vec<(usize, Criterion)>,
    /// Files and folders that nobody may change while the task is worked on, such as the tests. Taken as they are given here.
    pub frozen: Vec<PathBuf>,
    pub budget: Budget,
    /// The earlier tasks that this one can read.
    pub reads: Vec<TaskId>,
    /// One agent plans and works, without a crew.
    pub alone: bool,
    /// Its workers work on the computer itself, also where they could have containers, such as for programs of Windows.
    pub outside: bool,
    /// The containers of its workers have a network.
    pub network: bool,
}

#[derive(Clone, Debug)]
pub struct NewNode {
    /// As in [`NewTask::by`], but only for this task.
    pub by: String,
    /// All but a goal and a criterion, which only come with a new task.
    pub kind: Kind,
    /// This and the next two as in [`Words`]. They hold for the names of its things too.
    pub text: String,
    pub from_others: bool,
    pub folders: Vec<PathBuf>,
    /// The saved session that it was written in.
    pub session: Option<String>,
    /// From this node to others of the same task.
    pub links: Vec<(What, NodeId)>,
    /// What it is about. Saved in the same step, so nothing counts as looked at without the node that says so. Said again, it
    /// adds what is missing. Only [`Task::about`](crate::Task::about) replaces a version.
    pub things: Vec<Pointer>,
    /// What a fact led to, for the map. One that is there already stays inside or outside as it was. Only a fact can bring these.
    pub finds: Vec<Lead>,
    /// The saved tool calls that it rests on, by their numbers. Each has to be one of this task that ran without an error. The files
    /// that they looked at, with the checksums that the harness took, become things of this node.
    pub calls: Vec<i64>,
    /// What else a fact rests on, beside its calls.
    pub brought: Vec<Brought>,
}

impl NewNode {
    pub fn new(by: &str, kind: Kind, text: &str) -> NewNode {
        let (from_others, folders, session, links, things, calls) = (false, vec![], None, vec![], vec![], vec![]);
        NewNode { by: by.into(), kind, text: text.into(), from_others, folders, session, links, things, finds: vec![], calls, brought: vec![] }
    }
}

/// Something that a goal is about, such as a file, a page or a service. It says where that is, and never what is in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Pointer {
    /// In a word, such as `file` or `page`.
    pub what: String,
    /// A path or an address, up to 2,000 bytes in one line.
    pub name: String,
    /// The SHA-256 of the version that was looked at, in small hexadecimal letters. Nothing if it wasn't looked at.
    pub sum: Option<String>,
}

/// Something new for the map, which work can follow.
#[derive(Clone, Debug, PartialEq)]
pub struct Lead {
    pub thing: Pointer,
    /// To others that are in the map already or come before this one, by what they are and their names.
    pub ties: Vec<(Tie, String, String)>,
    /// Nobody may go there yet, since it lies outside of what the user allowed.
    pub outside: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskInfo {
    pub id: TaskId,
    pub project: String,
    pub title: String,
    pub state: TaskState,
    /// Why it is in this state, if there is something to say. For the user only, see [`End`]. Where it can come from says
    /// [`View::origin`](crate::View::origin).
    pub why: String,
    pub frozen: Vec<PathBuf>,
    pub budget: Budget,
    /// What was used of the budget so far.
    pub used: Budget,
    /// As in [`NewTask::alone`].
    pub alone: bool,
    /// As in [`NewTask::outside`].
    pub outside: bool,
    /// As in [`NewTask::network`].
    pub network: bool,
    /// Whether the last round, for a summary, was given.
    pub wrapped: bool,
    /// What the planner wants to do next.
    pub todo: Words,
    pub reads: Vec<TaskId>,
    pub made: SystemTime,
    pub began: Option<SystemTime>,
    pub ended: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: NodeId,
    pub kind: Kind,
    pub state: State,
    pub text: String,
    /// Why it is in this state, if there is something to say.
    pub why: String,
    /// Of the text, and of all reasons that were ever given for a state.
    pub from_others: bool,
    /// The same.
    pub folders: Vec<PathBuf>,
    pub session: Option<String>,
    pub made: SystemTime,
    pub changed: SystemTime,
    /// Of a goal or a criterion.
    pub proof: Option<Proof>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub from: NodeId,
    pub what: What,
    pub to: NodeId,
}

/// Something that the task is about, with the nodes that deal with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Thing {
    pub what: String,
    pub name: String,
    /// Each with the checksum of the version that was looked at, if it was.
    pub by: Vec<(NodeId, Option<String>)>,
    /// What it belongs to and what led to it, each by what that is and its name.
    pub ties: Vec<(Tie, String, String)>,
    /// See [`Lead::outside`].
    pub outside: bool,
    /// Whether it was found, to be looked at. A file that only a call or a number was about is no lead.
    pub is_lead: bool,
    /// The nodes that make it a lead.
    pub found_by: Vec<NodeId>,
    /// The facts of other goals of the project that looked at it as it is now. Only for leads.
    pub before: Vec<(TaskId, NodeId)>,
}

/// See [`Graph::coverage`].
#[derive(Clone, Debug, PartialEq)]
pub struct Covered {
    pub what: String,
    pub looked: usize,
    /// Those of them that only another goal of the project looked at.
    pub before: usize,
    pub planned: usize,
    pub all: usize,
}

impl Display for Covered {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}: {} of {} looked at", self.what, self.looked, self.all)?;
        if self.before > 0 {
            write!(f, " ({} by other goals)", self.before)?;
        }
        if self.planned > 0 { write!(f, ", {} planned or set aside", self.planned) } else { Ok(()) }
    }
}

/// All of a task at one moment, the oldest first.
#[derive(Clone, Debug, PartialEq)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
    pub things: Vec<Thing>,
    /// What facts rest on beside their calls, each with the fact.
    pub brought: Vec<(NodeId, Brought)>,
}

impl Graph {
    /// What has to be so for this goal, without what the user dropped.
    pub fn criteria(&self, goal: NodeId) -> Vec<&Node> {
        let is_part = |n: &Node| self.links.iter().any(|l| l.from == n.id && l.what == What::PartOf && l.to == goal);
        self.nodes.iter().filter(|n| n.kind == Kind::Criterion && n.state != State::Dropped && is_part(n)).collect()
    }

    /// What this item still waits for: items that are not done, and facts that were turned down or withdrawn. No worker gets it before.
    pub fn waits_for(&self, item: NodeId) -> Vec<&Node> {
        let to = self.links.iter().filter(|l| l.from == item && l.what == What::After).filter_map(|l| self.nodes.iter().find(|n| n.id == l.to));
        to.filter(|n| !matches!((n.kind, n.state), (Kind::Item, State::Done) | (Kind::Fact, State::Reported | State::Counts))).collect()
    }

    /// The same in words, such as `waits for #5 (blocked)`. Nothing if it waits for nothing.
    pub fn waits(&self, item: NodeId) -> Option<String> {
        let all: Vec<_> = self.waits_for(item).iter().map(|n| format!("#{} ({})", n.id, n.state)).collect();
        (!all.is_empty()).then(|| format!("waits for {}", all.join(", ")))
    }

    /// Only what stands in the nodes that `node` lets through, and of that only the things that `thing` does. For a reader who may not know of the rest:
    /// neither a name nor a count of it is left. A thing keeps what led to it only if all nodes about it are there, since nobody notes which of them
    /// said so. What other goals looked at is up to the caller.
    pub fn only(&self, node: impl Fn(&Node) -> bool, thing: impl Fn(&Thing) -> bool) -> Graph {
        let nodes: Vec<Node> = self.nodes.iter().filter(|n| node(n)).cloned().collect();
        let has = |id: &NodeId| nodes.iter().any(|n| n.id == *id);
        let links = self.links.iter().filter(|l| has(&l.from) && has(&l.to)).cloned().collect();
        let mut things = vec![];
        for t in &self.things {
            let by: Vec<_> = t.by.iter().filter(|(id, _)| has(id)).cloned().collect();
            if by.is_empty() || !thing(t) {
                continue;
            }
            let ties = if by.len() == t.by.len() { t.ties.clone() } else { vec![] };
            let found_by: Vec<_> = t.found_by.iter().copied().filter(|id| has(id)).collect();
            things.push(Thing { by, ties, is_lead: !found_by.is_empty(), found_by, ..t.clone() });
        }
        let known: Vec<_> = things.iter().map(|t| (t.what.clone(), t.name.clone())).collect();
        things.iter_mut().for_each(|t| t.ties.retain(|(_, what, name)| known.iter().any(|(w, n)| (w, n) == (what, name))));
        let brought = self.brought.iter().filter(|(id, _)| has(id)).cloned().collect();
        Graph { nodes, links, things, brought }
    }

    /// Whether anyone looked at this thing as it is now, by its checksum. What was withdrawn, turned down or dropped since
    /// doesn't count, nor what was looked at in another version.
    pub fn is_checked(&self, thing: &Thing, now: &str) -> bool {
        thing.by.iter().any(|(node, sum)| sum.as_deref() == Some(now) && self.counting(*node).is_some())
    }

    fn counting(&self, id: NodeId) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id && !matches!(n.state, State::Withdrawn | State::TurnedDown | State::Dropped))
    }

    /// How far the map was gone through: for each kind of thing that was found, how many were looked at, how many are only planned, were done without
    /// a look or were set aside, and how many there are where the task may go.
    pub fn coverage(&self) -> Vec<Covered> {
        let mut all: Vec<Covered> = vec![];
        let leads = self.leads();
        for t in self.things.iter().filter(|t| t.is_lead && !t.outside) {
            let at = all.iter().position(|c| c.what == t.what).unwrap_or_else(|| {
                all.push(Covered { what: t.what.clone(), looked: 0, before: 0, planned: 0, all: 0 });
                all.len() - 1
            });
            let is_looked = t.by.iter().any(|(id, sum)| sum.is_some() && self.counting(*id).is_some());
            all[at].all += 1;
            let is_before = !is_looked && !t.before.is_empty();
            all[at].looked += usize::from(is_looked || is_before);
            all[at].before += usize::from(is_before);
            all[at].planned += usize::from(!is_looked && !is_before && !leads.iter().any(|l| std::ptr::eq(*l, t)));
        }
        all
    }

    /// What was found and may be followed, but nobody looked at yet, also no other goal of the project, and neither an item nor a hint is about. A hint sets it aside. A file is
    /// one if an agent named it as such, and not if a call only was about it.
    pub fn leads(&self) -> Vec<&Thing> {
        let is_followed = |t: &Thing| t.by.iter().any(|(id, sum)| self.counting(*id).is_some_and(|n| sum.is_some() || matches!(n.kind, Kind::Item | Kind::Hint)));
        self.things.iter().filter(|t| t.is_lead && !t.outside && t.before.is_empty() && !is_followed(t)).collect()
    }
}

/// A change in a task. The numbers grow in the order in which the changes were saved.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub id: i64,
    /// Who did it, by the name that they opened the task with.
    pub who: String,
    /// `added`, the new state of a node or of the task, or `linked`, `map` and `ran out`. About limits: `limit` and `changed`, if there is a
    /// change where none may be. `suggested` is a proof that an agent has in mind. About the work of one agent: `session`, with the number
    /// of the one that works on it, `said`, with its last words, `tests`, with what looks like a test and was changed, and `budget`, if the
    /// user set another one.
    pub what: String,
    pub node: Option<NodeId>,
    /// Where they come from is kept with the node. Without one, they are for the user only, see [`End`].
    pub words: String,
    pub at: SystemTime,
}

impl Change {
    /// Whether it only adds a digest ([`shorten`](crate::shorten)). It says nothing new, so nobody has to be woken by it.
    pub fn is_digest(&self) -> bool {
        self.what == "added" && self.words == Kind::Digest.name()
    }
}

/// A file or folder that nobody may change while the task is worked on, since the user said so in their own words.
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    pub id: i64,
    pub state: LimitState,
    /// The words of the user that it is made from. As long as it is [suggested](LimitState::Suggested), those of an agent.
    pub words: String,
    /// From the project folder, or in full if it lies outside. An agent wrote it, so the next two are as in [`Words`].
    pub path: String,
    pub from_others: bool,
    pub folders: Vec<PathBuf>,
    /// The deny rule that it stands for, as the user could have written it.
    pub rule: String,
}

/// What an agent says when it believes that a goal is reached. It proves nothing: only the goal's own proof closes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Claimed {
    pub goal: NodeId,
    pub words: Words,
}

/// A tool call in this task, as the harness saw it. Long texts are cut in the middle, and keys are taken out,
/// but for the command of a check, which stands there as the user gave it.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub id: i64,
    pub session: String,
    pub tool: String,
    pub input: String,
    pub output: String,
    pub error: bool,
    /// False if it was refused, by whomever.
    pub ran: bool,
    /// A tool made it, and the model did not see the output.
    pub inner: bool,
    /// The harness made it to see whether this goal is reached.
    pub by_harness: bool,
    pub goal: Option<NodeId>,
    /// The file that it was about, if it was one. From the project folder if it lies in there.
    pub path: Option<String>,
    /// The two as in [`Words`], of the input and the output.
    pub from_others: bool,
    pub folders: Vec<PathBuf>,
    pub at: SystemTime,
}

/// One look at whether a goal is reached.
#[derive(Clone, Debug, PartialEq)]
pub struct Try {
    pub passed: bool,
    pub by: Looks,
    /// What came of it. A part of it can be the output of a command, or the words of the agent that judged.
    pub said: String,
    /// This and the next as in [`Words`].
    pub from_others: bool,
    pub folders: Vec<PathBuf>,
    /// The call of the harness, for a check.
    pub call: Option<i64>,
    /// The fact that the planner named.
    pub fact: Option<NodeId>,
    pub at: SystemTime,
}

impl Tie {
    /// For a sentence, such as `part of`.
    pub fn words(self) -> &'static str {
        match self {
            Tie::PartOf => "part of",
            Tie::FoundBy => "found by",
            Tie::Uses => "uses",
        }
    }
}
