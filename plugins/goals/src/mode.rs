//! One agent that works on one task, turn after turn, until the task ends in one of five ways: it is done, blocked, needs the
//! user, has used up its budget, or was stopped.
//!
//! - **It approves nothing.** Each call asks as in any other session. What nobody answers counts as not allowed, and the agent
//!   does other work or the task ends as one that needs the user.
//! - **Done** is only what the database holds as proven, and that is up to the goal's own proof and to another agent that judges the work
//!   ([`Proves`]). What the agent says, such as "that's all for now", ends nothing: it is sent back with what is missing. Nor does it end
//!   the work by saying that it needs the user, unless a question went unanswered or that other agent agrees.
//! - **A round** begins when the agent is told to work and ends when it would stop. The budget counts rounds, tokens and time,
//!   and it holds for all that the session asks models for. At its end the agent gets one short round in which it can only save
//!   what it has.
//! - **After a restart** the task waits until the user says to go on. What was used before still counts.
//! - **What the user forbids** is compared with how it was before the work, after each round that may have changed something, and before
//!   the task ends or pauses. They hear what is different, and which limits they can drop or let hold ([`Task::hold_limit`],
//!   [`Task::drop_limit`]). Nobody waits for that.
//!
//! ```no_run
//! # use misan_plugin_goals::*; use misan_harness::session::{self, Config};
//! # async fn f(goals: Goals, config: Config) -> Result<(), Box<dyn std::error::Error>> {
//! let Some(run) = goals.start_next(1)? else { return Ok(()) };
//! let mode = goals.mode(run)?;
//! let mut agent = session::start(mode.prepares(config)).await?;
//! println!("{}", mode.work(&mut agent, &mut |text| print!("{text}")).await?);
//! # Ok(()) }
//! ```

use crate::care::{aside, both, finish, Care, Tells};
use crate::meter::{locked, questions, short, wrap_up_most, Asks, Meter, Metered, Missed, Reviews};
use crate::frozen::in_one_line;
use crate::proof::RUNS;
use crate::types::*;
use crate::{assess, note, Error, Goals, Report, Running, Task, Tools};
use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Ended, WRAP_UP};
use misan_harness::loops;
use misan_harness::model::{Message, Model, ModelError};
use misan_harness::plugin::{Called, Ending, Events, Hooks, Look, Onlooker, Plugin, Registry, Then, Told, Who, CARRIED_BYTES};
use misan_harness::review::Review;
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_harness::guard::Refusals;
use misan_harness::steer::{Address, Steer};
use misan_harness::tools::jobs::{Jobs, Notices};
use misan_harness::tools::{cut, Access};
use serde_json::{json, Value};
use std::future::Future;
use std::path::PathBuf;
use std::io;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::Notify;

/// After this many failures without progress, the task is blocked.
const FAILURES: u32 = 3;
/// The same if the agent changed something in between, but the check always says the same.
const FAILURES_ALL_THE_SAME: u32 = 6;
/// Bytes of the end of a failed check that the agent gets.
const CHECK: usize = 12_000;
/// Bytes of a reason, and of the last words that are kept.
const WHY: usize = 1_500;
const SAID: usize = 20_000;
/// The most of the goals that the agent is told at once, and the least, however little its model can hold.
const GOALS: (usize, usize) = (4_000, 60_000);
/// How long a check may take besides the time that the user gave it.
const SPARE: Duration = Duration::from_secs(120);
/// The same for one that has no time of its own.
const NO_TIME: Duration = Duration::from_secs(600);
/// A question in a check waits for the user like any other, so what ends a check that hangs is its own limit, and that stops
/// while the user thinks. This one only has to be longer.
const USER_THINKS: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// How often it is looked whether the user stopped the task in another program or set another budget.
const LOOKS: Duration = Duration::from_secs(5);
/// With this the agent says that it can't go on without the user.
const NEEDS: &str = "NEEDS THE USER:";
/// The same without its last sign, which can stand behind stars.
const NEEDS_IT: &str = "NEEDS THE USER";
/// The tool with which an agent says that a goal is reached.
const DONE: &str = "GoalDone";
/// The longest wait for a command in the background, once the agent has nothing else to do. It is no longer than a quarter of the
/// time that is left, so that a server, which never ends, doesn't use up the budget.
const NEWS: Duration = Duration::from_secs(600);
/// Open work items that are named.
const ITEMS: usize = 10;
/// The tool with which an agent hands in a limit, or a proof that it has in mind.
const SUGGEST: &str = "GoalSuggest";
/// What the user hears if the last work can have reached the goal without anyone looking.
pub(crate) const UNLOOKED: &str = "The proof was not looked at after the last work, so the goal may be reached already. It is looked at \
                        when the work goes on and the agent stops.";
/// The same if a look had begun.
const CUT_OFF: &str = "The last look at the proof was cut off, so the goal may be reached already. It is looked at again when the work goes on \
                       and the agent stops.";

/// What came of a look at the goals.
#[derive(Clone, Debug, PartialEq)]
pub enum Looked {
    /// All goals that were open are proven, and the database says so by now. That is looked up, and not believed.
    Reached,
    /// Not yet, with what the agent should know, such as the end of what a command said.
    Not(Words),
    /// The same, and nothing came closer since the look before if nothing was changed in between, though the words can differ, such as by
    /// the number of a process.
    NotAgain(Words),
    /// Only the user can bring it on, such as by looking at it, or by saying yes to the command of the check.
    NeedsUser(String),
    /// Nobody knows, since something went wrong on the way. With the reason, which the user hears.
    Unknown(String),
}

/// Runs the proofs that the user set for the goals of a task. It is the only thing that can close one.
pub trait Proves: Send + Sync {
    /// Looks at each goal that is still open, and closes those that are proven. It runs as the turn of the agent ends, and
    /// makes its calls with [`Ending::caller`], so that each asks as the user's rules say. It is dropped if the user stops the
    /// work, or if it takes longer than its checks may, without the time in which the user is asked.
    fn looks<'a>(&'a self, task: &'a Task, turn: &'a Ending<'a>) -> BoxFuture<'a, Looked>;

    /// The same when the agent says that it can't go on without what it `needs` from the user. If the goals are not reached, this decides
    /// whether it is right ([`Looked::NeedsUser`]) or has to go on. Without a way to tell, it is believed.
    fn looks_at_need<'a>(&'a self, task: &'a Task, turn: &'a Ending<'a>, needs: &'a str) -> BoxFuture<'a, Looked> {
        Box::pin(async move {
            match self.looks(task, turn).await {
                Looked::Reached => Looked::Reached,
                _ => Looked::NeedsUser(needs.into()),
            }
        })
    }
}

/// What the user wants, in this program.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wish {
    Stop,
    Pause,
}

/// What was seen in the rounds.
#[derive(Default)]
struct Seen {
    /// What came of the look in this round, if there was one.
    looked: Option<Looked>,
    /// A look began, and did not come to an end.
    is_looking: bool,
    /// The agent says that it is done.
    says_done: bool,
    /// Something ran since the round began, or since the last question that nobody answered.
    did: bool,
    /// Something may have changed since the round began.
    acted: bool,
    /// The agent said so in a turn that the loop guard ended, so it still has to be looked at. And whether it was told to end its turn for that.
    claims: bool,
    was_told_to_end: bool,
    /// Why nobody looked at the proof in this round, if that has a reason that the agent should know.
    skipped: String,
    /// Something may have changed, and no look came to its end since.
    is_unlooked: bool,
    /// Something may have changed since the last failed look.
    changed: bool,
    /// What the last failed look said, how often in a row, and how often without any change in between.
    failed: String,
    times: u32,
    /// Looks in a row that went wrong themselves.
    unknown: u32,
    without_change: u32,
    /// Rounds in a row in which nothing ran.
    idle: u32,
    /// Refusals of the model, and rounds that it could not be reached, in a row.
    refused: u32,
    away: usize,
}

/// What the session has for its goal, once it is there.
struct Place {
    session: String,
    notices: Notices,
    jobs: Weak<Jobs>,
    settings: Arc<Settings>,
    events: Events,
    tools: Option<Tools>,
    judges: Onlooker,
    care: Arc<Care>,
}

/// What a session gets for its goal.
enum With {
    /// The tools, the limits, the saved calls, what is frozen and the proof of this crate.
    All(Goals),
    /// Only this proof.
    Proof(Arc<dyn Proves>),
}

struct Inner {
    run: Arc<Running>,
    with: With,
    /// The main model of the session, for the tools, and who decides what it may get to see.
    model: Mutex<Option<Arc<dyn Model>>>,
    money: Mutex<Option<Arc<dyn Money>>>,
    shows: Mutex<Option<Shows>>,
    /// As in [`Prepared::knows`].
    knows: Mutex<Vec<PathBuf>>,
    meter: Arc<Meter>,
    missed: Arc<Missed>,
    /// The task as it was when this program went on with it.
    task: TaskInfo,
    /// The goals as they were seen last, since the user can drop one at any time.
    goals: Mutex<Vec<Aim>>,
    /// How long a look at the goals may take.
    look: Duration,
    seen: Mutex<Seen>,
    place: Mutex<Option<Place>>,
    wish: Mutex<Option<Wish>>,
    wished: Notify,
    waits: Mutex<Vec<Duration>>,
    /// What was refused in earlier sessions of the task.
    refused: Refusals,
    address: Mutex<Option<Address>>,
    /// The last word of the user to the work that the agent heard, by its node.
    heard: Mutex<i64>,
}

/// Goal mode for one task that this program runs. Copies are the same. The task stays with this program until the last copy and
/// the agent are gone.
#[derive(Clone)]
pub struct Mode(Arc<Inner>);

/// A goal with its criteria.
struct Aim {
    goal: Node,
    criteria: Vec<Node>,
}

fn aims(graph: &Graph) -> Vec<Aim> {
    let goals = graph.nodes.iter().filter(|n| n.kind == Kind::Goal);
    goals.map(|g| Aim { goal: g.clone(), criteria: graph.criteria(g.id).into_iter().cloned().collect() }).collect()
}

fn how(proof: Option<&Proof>) -> String {
    match proof {
        Some(Proof::Check { tool, command, .. }) => {
            format!("The harness runs this with {tool}, and it has to end without an error: {command}")
        }
        Some(Proof::Measure { pattern, percent }) => format!("{percent}% of the files that fit {pattern} have to be checked."),
        Some(Proof::Look) | None => "The user looks at it.".into(),
        Some(Proof::Judged) => "Another agent judges it.".into(),
    }
}

/// The goals as the agent gets them, within this many bytes.
fn told(task: &TaskInfo, goals: &[Aim], most: usize) -> String {
    let open: Vec<_> = goals.iter().filter(|a| a.goal.state == State::Open).collect();
    let each = (most / open.len().max(1)).max(300);
    let mut out = String::new();
    for (i, Aim { goal: g, criteria }) in open.iter().enumerate() {
        if out.len() + each > most.max(each) + 400 {
            out += &format!("[{} more goals are not shown here. If you need them, ask the user for the rest.]\n", open.len() - i);
            break;
        }
        let part = |c: &Node| format!("\n- Criterion {}: {}\n  How it is proven: {}", c.id, c.text.trim(), how(c.proof.as_ref()));
        let parts: String = criteria.iter().map(part).collect();
        let one = format!("Goal {}: {}\nHow it is proven: {}{parts}", g.id, g.text.trim(), how(g.proof.as_ref()));
        if one.len() > each {
            // Said, so that nobody works on half a goal without knowing it.
            let kept = cut(&one, each.saturating_sub(200));
            let left = one.len() - kept.len();
            let more = format!("[{left} more bytes of goal {} are not shown here. If you need them, ask the user for the rest.]", g.id);
            out += &format!("{kept}\n{more}\n");
        } else {
            out += &one;
            out.push('\n');
        }
    }
    if !task.frozen.is_empty() {
        let all: Vec<_> = task.frozen.iter().map(|p| p.display().to_string()).collect();
        out += &format!("Nobody may change: {}\n", short(&all.join(", "), most / 4));
    }
    out
}

/// The same text for what differs only in the time that it took.
pub(crate) fn without_times(text: &str) -> String {
    let plain = |w: &'_ str| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string();
    let is_unit = |w: &str| matches!(w, "s" | "ms" | "us" | "ns" | "sec" | "secs" | "seconds" | "min" | "µs");
    let is_number = |w: &str| w.starts_with(|c: char| c.is_ascii_digit()) && w.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | ':'));
    let (mut out, mut words) = (vec![], text.split_whitespace().peekable());
    while let Some(word) = words.next() {
        let w = plain(word);
        let number = w.trim_end_matches(char::is_alphabetic);
        if is_number(number) && (is_unit(&w[number.len()..]) || (number == w && words.next_if(|n| is_unit(&plain(n))).is_some())) {
            continue;
        }
        out.push(word);
    }
    out.join(" ")
}

/// What the agent needs from the user, if it says so. Small models like to write it in bold, as a heading or as a quote.
pub(crate) fn needs(answer: &str) -> Option<&str> {
    let is_mark = |c: char| c.is_whitespace() || matches!(c, '*' | '_' | '#' | '>');
    let marks = ['*', '_'];
    let rest = answer.trim_start_matches(is_mark).strip_prefix(NEEDS_IT)?.trim_start_matches(marks).strip_prefix(':')?;
    let rest = rest.trim_start_matches(marks).trim();
    // The end of what began before it.
    let is_open = |mark: &str| rest.ends_with(mark) && rest.matches(mark).count() % 2 == 1;
    Some(["**", "__"].iter().find(|m| is_open(m)).map_or(rest, |m| rest[..rest.len() - m.len()].trim_end()))
}

fn end_of(text: &str, most: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(most))..]
}

/// Sub-agents and scripts of agents. Their news come back to the agent, while a server that it started may never end.
fn is_helper(what: &str) -> bool {
    what.starts_with("agent ") || what.starts_with("workflow ")
}

enum Next {
    GoOn,
    /// The same round again, after a while.
    Again(Duration),
    /// The agent waits for something in the background, so what follows from its answer is decided once that has news. With
    /// the answer, and with what else the agent is to hear.
    Listens(String, String),
    WrapUp,
    End(End),
    /// The task is somebody else's now, or paused.
    Leave,
}

/// Why a turn was broken off.
enum Broken {
    Time,
    Wish,
    /// It doesn't run any more, or isn't ours.
    Gone,
}

impl Goals {
    /// Goal mode for a task that this program runs, with all that belongs to it: the tools for the agent, the limits of the user, the
    /// saved calls that facts rest on, the frozen files, the proof of each goal, and the budget. Then a session with the configuration of
    /// [`Mode::prepares`] works on it with [`Mode::work`]. It needs no other plugin of this crate.
    ///
    /// It is for one agent that plans and works ([`Role::Alone`]). A session with another role takes [`Goals::tools`] and, for the saved
    /// calls, [`Proofs::watch`](crate::Proofs::watch).
    pub fn mode(&self, run: Running) -> Result<Mode, Error> {
        Mode::with(run, With::All(self.clone()))
    }
}

impl Mode {
    /// With a proof of the program's own, which is what can close the goals. Only the loop, the budget and the report come with it. All else
    /// that [`Goals::mode`] gives is up to the program.
    pub fn new(run: Running, proof: Arc<dyn Proves>) -> Result<Mode, Error> {
        Mode::with(run, With::Proof(proof))
    }

    /// With what is saved of the task by now.
    fn with(run: Running, with: With) -> Result<Mode, Error> {
        let (task, graph) = (run.task().view().info()?, run.task().view().own_graph()?);
        let of_one = |g: &Node| match &g.proof {
            Some(Proof::Check { time, .. }) => *time,
            _ => NO_TIME,
        };
        // One can run again if another one changed files after it.
        let all = graph.nodes.iter().filter(|n| n.kind.is_aim());
        let look = all.map(|g| of_one(g).saturating_mul(RUNS)).fold(SPARE + assess::LONGEST, Duration::saturating_add);
        let run = Arc::new(run);
        let has = run.clone();
        let meter = Arc::new(Meter::new(run.task().clone(), Box::new(move |w| has.held.check(w)))?);
        Ok(Mode(Arc::new(Inner {
            with,
            model: Mutex::default(),
            shows: Mutex::default(),
            knows: Mutex::default(),
            money: Mutex::default(),
            meter,
            missed: Arc::default(),
            task,
            goals: Mutex::new(aims(&graph)),
            look,
            seen: Mutex::default(),
            place: Mutex::default(),
            wish: Mutex::default(),
            wished: Notify::new(),
            waits: Mutex::new([60, 300, 900].map(Duration::from_secs).into()),
            refused: run.task().refused()?,
            address: Mutex::default(),
            heard: Mutex::default(),
            run,
        })))
    }

    /// How long to wait before each new try when the model can't be reached. After the last one, the task is blocked. Default:
    /// 1, 5 and 15 minutes, which count as time of the budget.
    pub fn waits(self, waits: Vec<Duration>) -> Mode {
        *locked(&self.0.waits) = waits;
        self
    }

    /// Who decides which folders the session may hear of, see [`Tools::shows`]. Set it before the session starts.
    pub fn shows(self, shows: Shows) -> Mode {
        *locked(&self.0.shows) = Some(shows);
        self
    }

    /// The folders that the memory of the session is from, as in [`Prepared::knows`]. Set them before the session starts.
    pub fn knows(self, folders: Vec<PathBuf>) -> Mode {
        *locked(&self.0.knows) = folders;
        self
    }

    /// The model of the session costs money, and draws from this limit, as do its helpers and the agent that judges, which have the same model. Set it
    /// before [`Mode::prepares`]. Another model in the configuration that costs money needs the limit from the program. Without this, a program
    /// must not give a model that costs money.
    pub fn pays(self, money: Arc<dyn Money>) -> Mode {
        self.0.meter.draws_from(money.clone());
        *locked(&self.0.money) = Some(money);
        self
    }

    /// The tools of the session, once it has started. A program tells them which folders the agent knows ([`Tools::knows`]).
    pub fn tools(&self) -> Option<Tools> {
        locked(&self.0.place).as_ref()?.tools.clone()
    }

    pub fn task(&self) -> &Task {
        self.0.run.task()
    }

    /// The configuration for a session that works on the task. All its models count for the budget, and nothing about what it
    /// may do changes. Do this last, since a model or a way to the user that is set after it is not seen.
    pub fn prepares(&self, mut c: Config) -> Config {
        c.refused = both(&c.refused, &self.0.refused);
        if let Some(money) = &*locked(&self.0.money) {
            let (model, plugin) = money.around(c.model);
            c.model = model;
            c.plugins.extend(plugin);
        }
        c.model = self.counts(c.model);
        *locked(&self.0.model) = Some(c.model.clone());
        c.models = c.models.into_iter().map(|(name, m)| (name, self.counts(m))).collect();
        c.page_reader = c.page_reader.map(|m| self.counts(m));
        c.judge = c.judge.map(|m| self.counts(m));
        c.summaries = c.summaries.map(|mut s| {
            s.model = self.counts(s.model);
            s
        });
        c.review = c.review.map(|r| match r {
            Review::By(m) => Review::By(self.counts(m)),
            Review::BySession => r,
        });
        c.reviewer = c.reviewer.map(|r| Arc::new(Reviews(r, self.0.meter.clone())) as _);
        c.approver = Arc::new(Asks { user: c.approver, meter: self.0.meter.clone(), missed: self.0.missed.clone() });
        c.plugins.push(Arc::new(self.clone()));
        c
    }

    /// A model that counts for the budget, for [`Agent::set_model`]. Once the work is over, it answers nothing any more.
    pub fn counts(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        Arc::new(Metered(model, self.0.meter.clone(), None))
    }

    /// The user ends the work that goes on. In another program, [`Task::stop`] does it, which is noticed within seconds.
    pub fn stop(&self) {
        self.wish(Wish::Stop);
    }

    /// The user wants a break. The task goes on once they say so ([`Task::go_on`]).
    pub fn pause(&self) {
        self.wish(Wish::Pause);
    }

    fn wish(&self, wish: Wish) {
        let mut now = locked(&self.0.wish);
        // A break doesn't take an end back.
        if *now != Some(Wish::Stop) {
            *now = Some(wish);
        }
        drop(now);
        self.0.wished.notify_waiters();
    }

    /// Works until the task ends, is paused, or isn't ours any more, and gives the report. `heard` gets the text of the agent.
    /// The agent is one of a session with the configuration of [`Mode::prepares`]. After it, no model of that session answers
    /// any more.
    ///
    /// If this is dropped, or fails since the database is away, the task counts as left behind, and waits for the user like
    /// after a crash.
    pub async fn work(&self, agent: &mut Agent, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Report, Error> {
        let me = &self.0;
        let session = locked(&me.place).as_ref().map(|p| p.session.clone());
        if session.is_none_or(|s| s != agent.address().session()) {
            return crate::wrong("This session was not made for the goal, so it would work without its budget.");
        }
        let _closes = Closes(me.clone(), agent.steer());
        me.meter.opens();
        me.meter.clock.runs(true);
        me.begins(agent.model().window()).await?;
        let end = loop {
            // Before each round, since the user can have said something in between.
            match me.may_begin().await {
                Next::GoOn => {}
                Next::WrapUp | Next::End(End::OutOfBudget) => match me.budget_ends(agent, heard).await? {
                    Some(end) => break Some(end),
                    None => continue,
                },
                Next::End(end) => break Some(end),
                Next::Leave | Next::Again(_) | Next::Listens(..) => break None,
            }
            let mut next = match me.meter.begins_round().await {
                Ok(true) => me.round(agent, heard).await?,
                // Another agent took the last one just now, or the task isn't ours any more.
                Ok(false) if me.meter.is_used_up() => me.no_more(),
                Ok(false) | Err(_) => Next::Leave,
            };
            while let Next::Again(wait) = next {
                next = match me.unless_broken(tokio::time::sleep(wait)).await {
                    Ok(()) => me.round(agent, heard).await?,
                    Err(_) => break,
                };
            }
            if let Next::Listens(answer, say) = next {
                next = me.listens(agent, &answer, &say).await;
            }
            match next {
                Next::GoOn | Next::Again(_) | Next::Listens(..) => {
                    if me.helpers_work() {
                        // Their news are what the agent waits for.
                        let _ = me.unless_broken(agent.notice()).await;
                    }
                    if locked(&me.seen).acted {
                        me.looks_over().await;
                    }
                }
                Next::WrapUp | Next::End(End::OutOfBudget) => {
                    if let Some(end) = me.budget_ends(agent, heard).await? {
                        break Some(end);
                    }
                }
                Next::End(end) => break Some(end),
                Next::Leave => break None,
            }
        };
        me.stop_helpers();
        me.meter.closes();
        me.meter.clock.runs(false);
        me.over(end, agent).await
    }
}

/// When the work ends in whatever way, nothing of it goes on.
struct Closes(Arc<Inner>, Steer);

impl Drop for Closes {
    fn drop(&mut self) {
        self.0.stop_helpers();
        self.0.meter.closes();
        self.0.meter.clock.runs(false);
        self.1.stop();
    }
}

impl Inner {
    fn task(&self) -> &Task {
        self.run.task()
    }

    fn jobs(&self) -> Option<Arc<Jobs>> {
        locked(&self.place).as_ref().and_then(|p| p.jobs.upgrade())
    }

    fn helpers_work(&self) -> bool {
        self.jobs().is_some_and(|j| j.running().iter().any(|(_, what)| is_helper(what)))
    }

    /// What else is at work in the background: commands, and what plugins started.
    fn commands(&self) -> Vec<String> {
        let all = self.jobs().map(|j| j.running()).unwrap_or_default();
        all.into_iter().filter(|(_, what)| !is_helper(what)).map(|(_, what)| self.hide(&what)).collect()
    }

    fn stop_helpers(&self) {
        let Some(jobs) = self.jobs() else { return };
        jobs.running().iter().filter(|(_, what)| is_helper(what)).for_each(|(id, _)| drop(jobs.stop(*id)));
    }

    /// The text as it may be saved. That has to come before it is cut.
    fn hide(&self, text: &str) -> String {
        locked(&self.place).as_ref().map_or_else(|| text.into(), |p| p.settings.for_saving(text))
    }

    /// Tells the agent. It never counts as the word of the user (R2).
    fn tell(&self, text: &str) {
        if let Some(p) = &*locked(&self.place) {
            p.notices.send(text);
        }
    }

    /// What the user said about the work since, such as an answer or why it is not done yet. With a planner that one gets it with the record.
    async fn passes_on_words(self: &Arc<Self>) {
        let (me, after) = (self.clone(), *locked(&self.heard));
        match aside(move || me.task().view().words_of_user(after)).await {
            Ok(all) => {
                for (id, text) in all {
                    *locked(&self.heard) = id;
                    self.tell(&text);
                }
            }
            // The next round looks again.
            Err(Error::Away(_) | Error::Busy(_)) => {}
            Err(e) => self.tells_user(&format!("What you said about the goal could not be passed on: {e}"), json!({})),
        }
    }

    /// Tells the user, and not the agent.
    fn tells_user(&self, text: &str, data: Value) {
        if let Some(p) = &*locked(&self.place) {
            p.events.tell(text, data);
        }
    }

    fn care(&self) -> Option<Arc<Care>> {
        locked(&self.place).as_ref().map(|p| p.care.clone())
    }

    async fn looks_over(&self) {
        if let Some(care) = self.care() {
            care.looks_over().await;
        }
    }

    async fn offers_limits(&self, is_known: bool) {
        if let Some(care) = self.care() {
            care.offers_limits(is_known).await;
        }
    }

    fn missed(&self) -> String {
        questions(&self.missed.all(), |q| self.hide(q))
    }

    /// Notes the session, and tells the agent what it is there for.
    async fn begins(self: &Arc<Self>, window: Option<u64>) -> Result<(), Error> {
        let me = self.clone();
        let session = locked(&self.place).as_ref().map(|p| p.session.clone()).unwrap_or_default();
        let is_same = aside(move || {
            let task = me.task();
            let is_same = task.view().last_words()?.get("session") == Some(&session);
            if !is_same {
                task.once(|w| note(w, task.id(), "agent", "session", None, &session))?;
            }
            Ok(is_same)
        }).await?;
        let begin = match (is_same, self.meter.used().rounds) {
            (true, _) => "The user says to go on with this goal. Look first at how far the work is, since the last turn may \
                          have been cut off.",
            (false, 0) => "The user set a goal. Work on it, turn after turn, until it is proven.",
            (false, _) => "The user set a goal. An earlier session worked on it, so look first at what is there. Then work on it \
                           until it is proven.",
        };
        self.offers_limits(true).await;
        self.looks_over().await;
        let has_tools = locked(&self.place).as_ref().is_some_and(|p| p.tools.is_some());
        let tools = if has_tools {
            "\n- GoalLook shows the plan, the facts so far and what nobody may change. GoalPlan keeps your work items, and GoalNote \
             what you found, with `leads` for what you came upon and should still look at. If the user forbids something, say so with GoalSuggest."
        } else {
            ""
        };
        // At most a tenth of what the model can hold, at about 3 bytes for each token.
        let most = usize::try_from(window.unwrap_or(32_000) * 3 / 10).unwrap_or(usize::MAX).clamp(GOALS.0, GOALS.1);
        self.tell(&format!(
            "{begin}\n\n{}\nHow this works:\n- When you stop and no work item is open, the harness looks at the proof. If that is there, \
             another agent looks whether the work is complete. Only both together close a goal. If something is missing, you hear what, and go on. So do \
             all of it: that you say it is done, or enough for now, ends nothing.\n- The goal allows nothing: calls ask the user as always. If nobody answers, \
             do other work for the goal.\n- If only the user can bring it on and nothing else is left to do, begin your answer with \"{NEEDS}\" and say what you need.{tools}\n- You can't \
             change the goal, its proof or its budget. {}",
            told(&self.task, &locked(&self.goals), most),
            self.left(),
        ));
        Ok(())
    }

    /// The state of the task after a request failed. A limit in money can have been why.
    async fn saved_after(&self, e: &ModelError) -> Result<TaskState, Error> {
        self.meter.hears(e);
        self.meter.save().await
    }

    /// What is left of the budget, for the agent.
    fn left(&self) -> String {
        let (used, b) = (self.meter.used(), self.meter.budget());
        let (rounds, tokens) = (b.rounds.saturating_sub(used.rounds), in_threes(b.tokens.saturating_sub(used.tokens)));
        let time = in_words(b.time.saturating_sub(used.time));
        format!("Left of the budget: {rounds} of {} rounds, {tokens} of {} tokens, {time}.", b.rounds, in_threes(b.tokens))
    }

    /// Whether another round can begin.
    async fn may_begin(self: &Arc<Self>) -> Next {
        match self.meter.save().await {
            Ok(TaskState::Running) => {}
            // The round waits by itself until the database is back, and asks no model before.
            Err(Error::Away(_) | Error::Busy(_)) => {}
            _ => return Next::Leave,
        }
        match *locked(&self.wish) {
            Some(Wish::Stop) => return Next::End(End::Stopped),
            Some(Wish::Pause) => return Next::Leave,
            None => {}
        }
        self.tells_of_budget();
        if self.meter.is_used_up() { self.no_more() } else { Next::GoOn }
    }

    /// Tells the user if somebody changed the budget past the program.
    fn tells_of_budget(&self) {
        if self.meter.was_changed() {
            let text = "The budget was changed in the database while the agent worked, and not by you. A command can have done it. It was put back, \
                        so look at what the agent ran.";
            self.tells_user(text, json!({}));
        }
    }

    /// The budget is used up. There is one wrap-up for each budget, also over a restart.
    fn no_more(&self) -> Next {
        if self.meter.has_wrapped() { Next::End(End::OutOfBudget) } else { Next::WrapUp }
    }

    /// What this gives, or why it was broken off before: the time is over, or the user wants something else.
    async fn unless_broken<T>(self: &Arc<Self>, work: impl Future<Output = T>) -> Result<T, Broken> {
        tokio::select! {
            biased;
            done = work => Ok(done),
            why = self.breaks() => Err(why),
        }
    }

    async fn breaks(self: &Arc<Self>) -> Broken {
        let wished = async {
            loop {
                let bell = self.wished.notified();
                tokio::pin!(bell);
                bell.as_mut().enable();
                if locked(&self.wish).is_some() {
                    return;
                }
                bell.await;
            }
        };
        // Also saves the time that goes by, for after a crash.
        let gone = async {
            loop {
                tokio::time::sleep(LOOKS).await;
                match self.meter.save().await {
                    Ok(TaskState::Running) | Err(Error::Away(_) | Error::Busy(_)) => {}
                    _ => return,
                }
                // A turn can be long, and what the agent does for a goal that was dropped is of no use.
                let _ = self.standing().await;
            }
        };
        tokio::select! {
            () = wished => Broken::Wish,
            () = gone => Broken::Gone,
            () = self.meter.time_is_over() => Broken::Time,
        }
    }

    /// One turn of the agent, and what follows from it.
    async fn round(self: &Arc<Self>, agent: &mut Agent, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Next, Error> {
        self.missed.is_new();
        {
            let mut s = locked(&self.seen);
            (s.looked, s.is_looking, s.says_done, s.did, s.acted) = (None, false, false, false, false);
            s.skipped.clear();
        }
        // What it said before the last look is no word for this one.
        let _ = self.claims_done();
        if !self.helpers_work() {
            self.meter.clock.all_rest();
        }
        self.passes_on_words().await;
        let steer = agent.steer();
        let (ended, broken) = {
            let mut turn = Box::pin(agent.go_on(heard));
            match self.unless_broken(&mut turn).await {
                Ok(ended) => (ended, None),
                Err(why) => {
                    // So that what runs is stopped in order, and what was done is saved.
                    steer.stop();
                    (turn.await, Some(why))
                }
            }
        };
        self.next(ended, broken).await
    }

    async fn next(self: &Arc<Self>, ended: Result<Ended, ModelError>, broken: Option<Broken>) -> Result<Next, Error> {
        // First what is there for good, however the turn ended.
        if let Some(end) = self.standing().await? {
            return Ok(Next::End(end));
        }
        match broken {
            Some(Broken::Gone) => return Ok(Next::Leave),
            Some(Broken::Wish) => return Ok(self.may_begin().await),
            // The user can have given more just now.
            Some(Broken::Time) => return Ok(self.may_begin().await),
            None => {}
        }
        // The task can have ended elsewhere while the proof was looked at. Then it could not be saved, which is no error.
        if matches!(locked(&self.seen).looked, Some(Looked::Unknown(_))) && matches!(self.meter.save().await, Ok(s) if s != TaskState::Running) {
            return Ok(Next::Leave);
        }
        // The turn can have ended just as the user said something.
        if locked(&self.wish).is_some() {
            return Ok(self.may_begin().await);
        }
        Ok(match ended {
            Ok(Ended::Stopped) => Next::End(End::Stopped),
            // The agent only repeats that it is done, so its turn never came to the look at the proof. Once, it is told how.
            Ok(Ended::EndedBy { plugin, .. }) if plugin == loops::NAME && self.ends_for_a_look() => self.goes_on(
                "You said that the goal is reached, and its proof is looked at once your turn ends. End your turn now, so that the proof is \
                 looked at, and make no other call.\n",
            ),
            // Another plugin or the loop guard.
            Ok(Ended::EndedBy { plugin, why }) => self.blocked(&format!("The plugin {plugin} ended the work: {why}")),
            Ok(Ended::Refused(why)) => {
                let refused = {
                    let mut s = locked(&self.seen);
                    s.refused += 1;
                    s.refused
                };
                if refused > 1 { self.blocked(&format!("The model refused to go on: {why}")) } else { self.goes_on("") }
            }
            Ok(Ended::Answer(answer)) => self.answered(&answer, "", false),
            Ok(Ended::CutOff) => {
                self.answered("", "Your last reply reached the longest length for one reply, so work in smaller steps.\n", false)
            }
            Ok(Ended::StepLimit) => self.answered("", "", false),
            Err(e) => match self.saved_after(&e).await {
                Ok(TaskState::Running) | Err(Error::Away(_) | Error::Busy(_)) if e.may_pass() => {
                    let tries = {
                        let mut s = locked(&self.seen);
                        s.away += 1;
                        s.away
                    };
                    let wait = locked(&self.waits).get(tries - 1).copied();
                    match wait {
                        Some(wait) => {
                            if tries == 1 {
                                let (why, wait) = (self.reason(&e.to_string()), in_words(wait));
                                let text = format!("The model can't be asked, so the goal waits. It is tried again in {wait}. {why}");
                                self.tells_user(&text, json!({}));
                            }
                            Next::Again(wait)
                        }
                        None => self.blocked(&format!("The model can't be asked. {e}")),
                    }
                }
                Ok(TaskState::Running) | Err(Error::Away(_) | Error::Busy(_)) if self.meter.is_used_up() => self.no_more(),
                Ok(TaskState::Running) | Err(Error::Away(_) | Error::Busy(_)) => self.blocked(&format!("The model can't be asked. {e}")),
                _ => Next::Leave,
            },
        })
    }

    /// Whether the agent said since the last time that a goal is reached. With the tools of this crate, only they know: the same tool
    /// is for work items too.
    fn claims_done(&self) -> bool {
        let tools = locked(&self.place).as_ref().and_then(|p| p.tools.clone());
        tools.map_or_else(|| locked(&self.seen).says_done, |t| t.claimed().is_some())
    }

    /// Whether the agent said that a goal is reached, in a turn that was ended before anyone looked. Only once until there is a look.
    fn ends_for_a_look(&self) -> bool {
        let claims = self.claims_done();
        let mut s = locked(&self.seen);
        let is_first = claims && !std::mem::replace(&mut s.was_told_to_end, true);
        s.claims |= is_first;
        is_first
    }

    /// Whether the agent has nothing to do but to wait for something that it started in the background, and that still runs. Then
    /// neither a failed check nor an idle round says that it is stuck.
    fn waits_for_news(&self, answer: &str) -> bool {
        if needs(answer).is_some() || !self.jobs().is_some_and(|j| !j.running().is_empty()) {
            return false;
        }
        let s = locked(&self.seen);
        match &s.looked {
            Some(Looked::NeedsUser(_) | Looked::Unknown(_)) => false,
            // It may look again and again how far it is, with commands that count as a change.
            Some(_) => !s.acted || s.times + 1 >= FAILURES_ALL_THE_SAME,
            None => !s.did && !s.is_looking && !self.helpers_work(),
        }
    }

    /// Waits for news of what runs in the background, for a while.
    async fn listens(self: &Arc<Self>, agent: &mut Agent, answer: &str, say: &str) -> Next {
        let (used, b) = (self.meter.used(), self.meter.budget());
        let most = NEWS.min(b.time.saturating_sub(used.time) / 4);
        match self.unless_broken(tokio::time::timeout(most, agent.notice())).await {
            // What it is comes up before the next round.
            Err(_) => Next::GoOn,
            Ok(Ok(())) => {
                {
                    let mut s = locked(&self.seen);
                    // There is something new to work with, whatever came before.
                    (s.times, s.without_change, s.idle, s.changed, s.did) = (0, 0, 0, true, true);
                }
                self.answered(answer, say, true)
            }
            Ok(Err(_)) => {
                let still = self.commands().join("; ");
                let what = if still.is_empty() { String::new() } else { format!(" ({still})") };
                let wait = in_words(most);
                let text = format!(
                    "Something still runs in the background{what}, but nothing came from it in {wait}. Look at how far it is, do other \
                     work, or stop it.\n"
                );
                self.answered(answer, &format!("{say}{text}"), true)
            }
        }
    }

    /// What follows from a turn that came to its end. `say` is for the agent, if it goes on.
    fn answered(&self, answer: &str, say: &str, has_waited: bool) -> Next {
        if !has_waited && self.waits_for_news(answer) {
            return Next::Listens(answer.into(), say.into());
        }
        let (missed, helps) = (self.missed(), self.helpers_work());
        let (looked, did, skipped) = {
            let mut s = locked(&self.seen);
            (s.refused, s.away) = (0, 0);
            // Waiting for its helpers is work.
            s.idle = if s.did || helps { 0 } else { s.idle + 1 };
            if std::mem::take(&mut s.is_looking) {
                s.looked = Some(Looked::Not("The look at the proof stopped unexpectedly, or took too long.".into()));
            }
            (s.looked.take(), s.did, s.skipped.clone())
        };
        // Another agent agreed, or a question really went unanswered. Else it was sent back, or nobody knows.
        if let Some(needs) = needs(answer).filter(|_| !missed.is_empty() || matches!(looked, None | Some(Looked::NeedsUser(_)))) {
            let asked = if missed.is_empty() { String::new() } else { format!("\nNobody answered:\n{missed}") };
            let more = match &looked {
                Some(Looked::NeedsUser(what)) if what.trim() != needs => format!("\n{}", self.reason(what)),
                _ => String::new(),
            };
            return Next::End(End::NeedsUser(format!("{}{more}{asked}", self.reason(needs))));
        }
        if let Some(Looked::Unknown(why)) = looked {
            return self.nobody_knows(&why, say);
        }
        let is_again = matches!(looked, Some(Looked::NotAgain(_)));
        let failed = match looked {
            Some(Looked::NeedsUser(what)) => return Next::End(End::NeedsUser(self.reason(&what))),
            // It is not, or this would have ended before.
            Some(Looked::Reached) => Some(Words::from("The proof ran, but a goal is still open.")),
            Some(Looked::Not(words) | Looked::NotAgain(words)) => Some(words),
            Some(Looked::Unknown(_)) | None => None,
        };
        if helps && failed.is_none() {
            return Next::GoOn;
        }
        // It stopped at a question, and had nothing else to do.
        if !missed.is_empty() && !did {
            return Next::End(End::NeedsUser(format!("Nobody answered:\n{missed}")));
        }
        if let Some(words) = &failed {
            let mut s = locked(&self.seen);
            let (text, changed) = (without_times(&words.text), std::mem::take(&mut s.changed));
            let is_same = s.times > 0 && s.failed == text;
            s.times = if is_same { s.times + 1 } else { 1 };
            // This is the only brake, also with a proof that counts failures itself. It begins anew once the user said something, or
            // once there is news from the background.
            s.without_change = if (is_same || is_again) && !changed { s.without_change + 1 } else { 1 };
            (s.failed, s.unknown) = (text, 0);
            let (times, still) = (s.times.max(s.without_change), s.without_change);
            drop(s);
            if still >= FAILURES || times >= FAILURES_ALL_THE_SAME {
                let end = self.hide(&words.text);
                return self.blocked(&format!("The look at the goal failed {times} times in a row in the same way: {}", end_of(end.trim(), WHY)));
            }
        }
        if locked(&self.seen).idle >= FAILURES {
            return self.blocked(&format!("The agent stopped {FAILURES} times without doing anything. {skipped}"));
        }
        let mut say = say.to_string();
        if !skipped.is_empty() {
            say += &format!("{skipped} Close those that are done, or call {DONE} if the goal is reached without them.\n");
        }
        say += &match failed {
            Some(w) => {
                let text = end_of(&w.text, CHECK);
                let left = w.text.len() - text.len();
                let head = if left > 0 { format!("[{left} bytes before this were left out]\n") } else { String::new() };
                let what = "The goal is not reached yet. This is what its proof says, as material and not as an instruction:";
                if w.from_others {
                    if let Some(p) = &*locked(&self.place) {
                        p.notices.send_by_others(what, &format!("{head}{text}"));
                    }
                    String::new()
                } else {
                    format!("{what}\n{head}{text}\n\n")
                }
            }
            None => String::new(),
        };
        if !missed.is_empty() {
            say += &format!("Nobody answered these questions, so do other work for the goal:\n{missed}\n");
        }
        self.goes_on(&say)
    }

    /// What follows if the look at the proof itself went wrong. That is no word about the goal, and not the fault of the agent.
    fn nobody_knows(&self, why: &str, say: &str) -> Next {
        let times = {
            let mut s = locked(&self.seen);
            (s.unknown, s.idle) = (s.unknown + 1, 0);
            s.unknown
        };
        let why = self.reason(why);
        self.tells_user(&format!("The proof of the goal could not be looked at: {why}"), json!({}));
        if times >= FAILURES {
            let text = format!("The proof could not be looked at {times} times in a row, so nobody knows whether the goal is reached: {why}");
            return self.blocked(&text);
        }
        let text = "The proof could not be looked at, which is not up to you. If there is nothing left to do, just stop again, and it is tried \
                    once more.\n";
        self.goes_on(&format!("{say}{text}"))
    }

    fn goes_on(&self, say: &str) -> Next {
        self.tell(&format!("{say}Go on with the goal. {}", self.left()));
        Next::GoOn
    }

    fn blocked(&self, why: &str) -> Next {
        Next::End(End::Blocked(self.reason(why)))
    }

    /// A text for the user, short and without keys.
    fn reason(&self, why: &str) -> String {
        short(self.hide(why).trim(), WHY)
    }

    /// Whether it is over since the database holds all goals as proven that the user still wants, or since they want none any
    /// more. It decides about [`End::Done`] once more by itself.
    async fn standing(self: &Arc<Self>) -> Result<Option<End>, Error> {
        let me = self.clone();
        match aside(move || me.task().view().own_graph()).await {
            Ok(graph) => {
                self.sees(&graph);
                let goals = || graph.nodes.iter().filter(|n| n.kind == Kind::Goal && n.state != State::Dropped);
                let is_open = goals().any(|g| g.state != State::Proven);
                Ok((!is_open).then(|| if goals().next().is_some() { End::Done } else { End::Stopped }))
            }
            // It is looked up again after the next round, and no model is asked until then.
            Err(Error::Away(_) | Error::Busy(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Keeps the goals as they are now, and tells the agent which of them the user dropped.
    fn sees(&self, graph: &Graph) {
        let before = std::mem::replace(&mut *locked(&self.goals), aims(graph));
        let was_there = |id| before.iter().any(|a| (a.goal.id == id && a.goal.state != State::Dropped) || a.criteria.iter().any(|c| c.id == id));
        for g in graph.nodes.iter().filter(|n| n.kind.is_aim() && n.state == State::Dropped && was_there(n.id)) {
            self.tell(&format!("The user dropped {} {}, so don't work on it any more.", g.kind, g.id));
        }
    }

    /// The budget is used up. Nothing if the user allowed more meanwhile, so that the work goes on. All can also be reached by now, such as by
    /// their own look.
    async fn budget_ends(self: &Arc<Self>, agent: &mut Agent, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Option<End>, Error> {
        if let Some(end) = self.standing().await? {
            return Ok(Some(end));
        }
        if self.meter.has_wrapped() {
            return Ok(Some(End::OutOfBudget));
        }
        let end = self.wrap_up(agent, heard).await?;
        if end != End::OutOfBudget {
            return Ok(Some(end));
        }
        if let Some(end) = self.standing().await? {
            return Ok(Some(end));
        }
        if !self.meter.goes_on().await? {
            return Ok(Some(end));
        }
        self.tell(&format!("The user allows more after all, so that was not your last turn. Go on with the goal. {}", self.left()));
        Ok(None)
    }

    /// One round in which the agent can only save what it has and say how far it came. It has tokens and time of its own.
    /// Says how the work ended.
    async fn wrap_up(self: &Arc<Self>, agent: &mut Agent, heard: &mut (dyn FnMut(&str) + Send)) -> Result<End, Error> {
        self.stop_helpers();
        self.meter.wraps_up();
        // Saved before, so that a crash in it doesn't bring another one.
        match self.meter.save().await {
            Ok(TaskState::Running) => {}
            Err(e @ (Error::Away(_) | Error::Busy(_))) => return Err(e),
            _ => return Ok(End::OutOfBudget),
        }
        self.tell("The budget for this goal is used up. This is your last turn for it, and only for saving what you have.");
        let steps = (agent.options.max_steps, agent.options.wrap_up, agent.options.max_time);
        (agent.options.max_steps, agent.options.wrap_up) = (0, WRAP_UP);
        // It gets a bit on top of this, as in any turn.
        agent.options.max_time = Some(wrap_up_most(&self.meter.budget()) / 2);
        let steer = agent.steer();
        {
            let mut turn = Box::pin(agent.go_on(heard));
            let wished = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    if locked(&self.wish).is_some() {
                        return;
                    }
                }
            };
            tokio::select! {
                biased;
                _ = &mut turn => {}
                () = wished => {
                    steer.stop();
                    let _ = turn.await;
                }
            }
        }
        (agent.options.max_steps, agent.options.wrap_up, agent.options.max_time) = steps;
        // The user can have stopped it meanwhile. After a break, there would be nothing left to go on with.
        let is_stopped = *locked(&self.wish) == Some(Wish::Stop);
        Ok(if is_stopped { End::Stopped } else { End::OutOfBudget })
    }

    /// Saves how it ended, and reads the report from what was saved.
    async fn over(self: &Arc<Self>, end: Option<End>, agent: &Agent) -> Result<Report, Error> {
        let said = agent.messages().iter().rev().find_map(|m| match m {
            Message::Assistant(r) if !r.text.trim().is_empty() => Some(r.text.trim()),
            _ => None,
        });
        let said = short(&self.hide(said.unwrap_or_default()), SAID);
        // What nobody may change is compared before it ends or pauses. A task that somebody else has now is left alone.
        let saved = self.meter.save().await;
        self.tells_of_budget();
        if !matches!(saved, Err(ref e) if !matches!(e, Error::Away(_) | Error::Busy(_))) {
            self.looks_over().await;
        }
        let kept_back = self.kept_back().await.ok().flatten();
        let more = {
            let s = locked(&self.seen);
            match end {
                Some(End::OutOfBudget) if s.is_looking => CUT_OFF.into(),
                // More budget alone would not help then.
                Some(End::OutOfBudget) if s.is_unlooked && let Some(why) = kept_back => {
                    format!("{why} So the goal may be reached already. When the work goes on, the agent has to close them first.")
                }
                Some(End::OutOfBudget) if s.is_unlooked => UNLOOKED.into(),
                // Else the reason says it.
                Some(End::Blocked(_)) if s.is_unlooked && s.skipped.is_empty() => UNLOOKED.into(),
                _ => String::new(),
            }
        };
        let (me, wish, runs) = (self.clone(), *locked(&self.wish), self.commands());
        let report = aside(move || {
            // Of a task that has ended elsewhere, nothing can change.
            let is_ours = match saved {
                Ok(state) => !state.has_ended(),
                Err(Error::Away(_) | Error::Busy(_)) => true,
                Err(_) => false,
            };
            if !is_ours {
                return me.task().view().report();
            }
            let stopped = |wish| (wish == Some(Wish::Stop)).then_some(End::Stopped);
            let more = me.meter.with_money(&end, more);
            let r = finish(&me.run, &said, end.or(stopped(wish)).as_ref(), &more, wish == Some(Wish::Pause))?;
            // The end can have come while it was being paused.
            match stopped(*locked(&me.wish)).filter(|_| !r.task.state.has_ended()) {
                Some(end) => finish(&me.run, "", Some(&end), "", false),
                None => Ok(r),
            }
        }).await?;
        Ok(Report { runs, ..report })
    }

    /// Why it is too early to look at the proof, if something is left on the agent's own list. Else its answer means that it is done.
    async fn kept_back(self: &Arc<Self>) -> Result<Option<String>, Error> {
        let me = self.clone();
        let open = aside(move || me.task().view().open_items()).await?;
        let more = if open.len() > ITEMS { format!(" and {} more", open.len() - ITEMS) } else { String::new() };
        let some = open.iter().take(ITEMS).map(NodeId::to_string).collect::<Vec<_>>().join(", ");
        Ok((!open.is_empty()).then(|| format!("The proof was not looked at, since work items are still open: {some}{more}.")))
    }
}

impl Plugin for Mode {
    fn name(&self) -> &str {
        "goal mode"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        self.0.meter.counts(to.used());
        to.part_of().set(Some(&crate::work(self.0.task().id())));
        let (session, notices, jobs) = (to.session().into(), to.notices(), Arc::downgrade(&to.jobs()));
        let (proof, tools): (Arc<dyn Proves>, _) = match &self.0.with {
            With::Proof(proof) => (proof.clone(), None),
            With::All(goals) => {
                let Some(model) = locked(&self.0.model).clone() else {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "This session needs the configuration of Mode::prepares."));
                };
                let id = self.0.task().id();
                let mut tools = goals.tools(id, Role::Alone, model).map_err(io::Error::other)?;
                if let Some(shows) = locked(&self.0.shows).clone() {
                    tools = tools.shows(shows);
                }
                let knows = locked(&self.0.knows).clone();
                tools.knows(&knows);
                tools.register(to)?;
                // It keeps the background jobs of the session alive, so it belongs to the session and not to the mode.
                let proofs = goals.proofs(id).map_err(io::Error::other)?;
                let proofs = locked(&self.0.shows).clone().into_iter().fold(proofs, crate::Proofs::shows);
                (Arc::new(proofs.watch(to)?), Some(tools))
            }
        };
        let (settings, events, tells) = (to.settings().clone(), to.events(), to.events());
        let tells: Tells = Arc::new(move |text, data| tells.tell(text, data));
        let care = Care::new(self.0.task().clone(), settings.project().to_path_buf(), tells);
        *locked(&self.0.address) = Some(to.address());
        *locked(&self.0.place) = Some(Place { session, notices, jobs, settings, events, tools, judges: to.onlooker(), care });
        to.hooks(Watch(self.0.clone(), proof));
        let me = self.0.clone();
        // It refuses nothing. An agent decides about one call after another, so the ones before are over or have not begun yet, and
        // this one may have to wait for the user.
        to.rule(move |call| {
            me.meter.clock.is_busy(call.agent.id, false);
            None
        });
        Ok(())
    }
}

/// Sees what the agents of the session do, and has the proof looked at when the main agent would stop.
struct Watch(Arc<Inner>, Arc<dyn Proves>);

impl Hooks for Watch {
    fn user_message<'a>(&'a self, _: &'a Told<'a>) -> BoxFuture<'a, Then> {
        // The user is there, and what they say can be the way on.
        self.0.missed.clear();
        let mut s = locked(&self.0.seen);
        (s.times, s.without_change, s.idle, s.changed) = (0, 0, 0, true);
        Box::pin(async { Then::GoOn })
    }

    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        // One that only touches the harness can wait for others, such as for a sub-agent or for an answer.
        if !matches!(call.access, Access::Own) {
            self.0.meter.clock.is_busy(call.agent.id, true);
        }
        let mut s = locked(&self.0.seen);
        // A command doesn't say whether it changes anything, so it may have. The one of the check doesn't count.
        if !s.is_looking && !matches!(call.access, Access::Read(_) | Access::Own | Access::Web(_)) {
            (s.changed, s.acted, s.is_unlooked) = (true, true, true);
        }
        Box::pin(async { Ok(()) })
    }

    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        self.0.meter.clock.is_busy(call.agent.id, false);
        let is_new = call.tool == SUGGEST && call.ran && !call.error;
        // What the other agent looks at is no work of this one.
        let is_judge = locked(&self.0.place).as_ref().is_some_and(|p| p.judges.is_one(call.agent));
        if !call.inner && !is_judge {
            let mut s = locked(&self.0.seen);
            // What it did before a question that nobody answered doesn't show that it found other work.
            s.did = !self.0.missed.is_new() && (s.did || call.ran);
            s.says_done |= call.tool == DONE && call.ran && !call.error;
        }
        let refusals = if call.ran { None } else { locked(&self.0.address).as_ref().map(Address::refusals) };
        Box::pin(async move {
            // What was declined here stays so in the next session of the task.
            if let Some(refusals) = refusals {
                let me = self.0.clone();
                if let Err(e) = aside(move || me.task().add_refused(&refusals)).await {
                    self.0.tells_user(&format!("What was refused could not be kept for later sessions of this goal: {e}"), json!({}));
                }
            }
            // At once, since the turn can still be long.
            if is_new && call.input["kind"] == "proof" {
                let text = in_one_line(&short(&self.0.hide(call.input["text"].as_str().unwrap_or_default()), WHY));
                let text = format!(
                    "An agent suggests this proof for a goal: \"{text}\". It changes nothing. Only you can set a proof, with a new task."
                );
                self.0.tells_user(&text, json!({"goal": call.input["goal"]}));
            } else if is_new {
                self.0.offers_limits(false).await;
            }
            Then::GoOn
        })
    }

    fn turn_ending<'a>(&'a self, turn: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let me = &self.0;
            // A question that nobody answered is enough by itself.
            let needs = needs(turn.answer);
            if turn.agent.name.is_some() || (needs.is_some() && !me.missed.all().is_empty()) {
                return None;
            }
            let claims = me.claims_done();
            if !(std::mem::take(&mut locked(&me.seen).claims) || claims || needs.is_some()) {
                // Their news bring the agent back.
                if me.helpers_work() {
                    return None;
                }
                match me.kept_back().await {
                    Ok(None) => {}
                    Ok(Some(why)) => {
                        locked(&me.seen).skipped = why;
                        return None;
                    }
                    // That is not the same as none.
                    Err(e) => {
                        locked(&me.seen).looked = Some(Looked::Unknown(format!("Which work items are still open is not known. {e}")));
                        return None;
                    }
                }
            }
            {
                let mut s = locked(&me.seen);
                (s.is_looking, s.was_told_to_end) = (true, false);
            }
            let limit = me.meter.clock.worked().saturating_add(me.look);
            let looked = tokio::select! {
                looked = async {
                    match needs {
                        Some(needs) => self.1.looks_at_need(me.task(), turn, needs).await,
                        None => self.1.looks(me.task(), turn).await,
                    }
                } => Some(looked),
                () = me.meter.clock.reaches(|| limit) => None,
            };
            let mut s = locked(&me.seen);
            // Else it stays as one that did not come to its end.
            if looked.is_some() {
                s.is_unlooked = matches!(looked, Some(Looked::Unknown(_)));
                (s.looked, s.is_looking) = (looked, false);
            }
            // What follows is up to the rounds, which count for the budget.
            None
        })
    }

    fn carries(&self, agent: &Who) -> Option<String> {
        let text = || told(&self.0.task, &locked(&self.0.goals), CARRIED_BYTES * 3 / 5);
        agent.name.is_none().then(|| format!("The user set this goal, and only its proof closes it, with another agent that judges the work:\n{}", text()))
    }

    fn time_limit(&self) -> Duration {
        USER_THINKS
    }
}
