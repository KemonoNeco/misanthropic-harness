//! The core loop: ask the model, run the tools it calls, give it the results, until it answers.

use crate::compact::{self, bytes, whole_bytes, Block, Gist, Room, BYTES_PER_TOKEN, LARGE};
use crate::decisions::PartOf;
use crate::facts::Facts;
use crate::guard::{Cleared, Finished, Guard, Refused};
use crate::local::LocalOnly;
use crate::model::{says_no_pictures, stopped, ErrorKind, Message, Model, ModelError, Reply, Request, Stop, ToolCall, ToolResult};
use crate::plugin::{hooks, Agreed, Answered, Ask, Called, Caller, Ending, Hooks, Next, Then, Told, CARRIED_BYTES};
use crate::record::{self, ms, Asked, Entry, Recorder};
use crate::origin::LETTER;
use crate::retry::{self, Retries, Tries, Try};
use crate::layers::{self, Source};
use crate::steer::{Address, Steer, Word};
use crate::store::{self, json, new_id, Line, Old, Saved, Saver, States, Trouble, LONGEST_PAUSE, PAUSE};
use crate::tools::jobs::Jobs;
use crate::tools::mcp;
use crate::tools::shelf::Shelves;
use crate::tools::worktree::{free, Place};
use crate::tools::{cut, todo, Access, Spec, Tool};
use crate::used::Used;
use futures::future::BoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use misan_gate::{XEffect, XOrigin};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::future::Future;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::io;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use tokio::sync::oneshot;

#[derive(Clone, Debug)]
pub struct Options {
    pub system: String,
    /// The most tokens for each reply. Unset, the service decides, which suits models of any size. Claude's service
    /// needs a number and gets 32,000 then.
    pub max_output: Option<u32>,
    /// Replies per turn, as a stop for a model that loops.
    pub max_steps: u32,
    /// Replies on top, for saving what there is once a turn reached its limit of steps or time. Only calls run then that save
    /// something in the harness itself, such as a memory or a task, and those that a plugin
    /// [named](crate::plugin::Registry::saves). With 0, the turn just ends. Sub-agents always get at least [`WRAP_UP`].
    pub wrap_up: u32,
    /// How long a turn may take. What still runs then is stopped, also a question to the user, and the turn ends like at its limit of
    /// steps. Background tasks go on. The replies for saving get [a bit more](wrap_up_time) on top. A message by the user begins
    /// the time and the steps anew. A sub-agent that another agent waits for ends sooner, so that its report still arrives.
    pub max_time: Option<Duration>,
    /// Sums up the conversation before a request of about this many tokens. Unset, that follows from what the
    /// [model](Model::window) can hold: an eighth of it stays free, and it is never more than 256,000. `u64::MAX` waits
    /// until the service rejects the conversation as too long.
    pub compact_at: Option<u64>,
    /// How often to ask again when a reply breaks off or the service is busy.
    pub retries: Retries,
    /// Hears of what happens between the lines, such as a reply that starts over.
    pub events: Option<Listener>,
}

/// Something that a program may want to show.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The reply broke off, none came, or the conversation had to be summed up for it. The text of it that was heard so
    /// far is void: the model is asked again after this wait.
    Restarted { why: String, wait: Duration },
    /// The conversation was summed up to make room. Without a summary, no model could make one, and the agent goes on
    /// with a note about its newest steps.
    Compacted { summary: bool },
    /// The session could not be saved, and why. It comes again when the reason becomes another one. What is missing is saved once
    /// that works again. As long as the database can't be reached or is busy, the turn waits. If another program took the
    /// session over, the turn ends with an error, and so does each later one.
    NotSaved { why: String },
    /// A plugin kept back a message that waited when [`Agent::say`] was called. The model never gets it and it is not saved.
    /// `say` goes on with the rest, so this is the only way to hear of it. Elsewhere the turn ends with [`Ended::EndedBy`].
    KeptBack { plugin: String, why: String },
    /// A plugin has something to tell the user, such as a change that it made. The model does not hear it.
    Plugin { plugin: String, text: String, data: Value },
    /// The same, but no news for the user: a plugin only wrote something down for later. A program may leave it out.
    Noted { plugin: String, text: String, data: Value },
}

/// Gets the events of an agent. It is called while the agent works, so it has to be quick.
#[derive(Clone)]
pub struct Listener(Arc<dyn Fn(&Event) + Send + Sync>);

impl Listener {
    pub fn new(to: impl Fn(&Event) + Send + Sync + 'static) -> Listener {
        Listener(Arc::new(to))
    }

    pub fn hear(&self, e: &Event) {
        (self.0)(e);
    }
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Listener")
    }
}

/// A model that sums up long conversations instead of the session's own.
#[derive(Clone)]
pub struct Summaries {
    pub model: Arc<dyn Model>,
    /// Lets the session's model do it when this one fails. Leave it off if the text of the conversation must not reach
    /// that model. The agent then goes on with a note that no model wrote.
    pub fall_back: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            system: String::new(),
            max_output: None,
            max_steps: 200,
            wrap_up: 0,
            max_time: None,
            compact_at: None,
            retries: Retries::default(),
            events: None,
        }
    }
}

/// The replies for saving that a sub-agent gets at its limit.
pub const WRAP_UP: u32 = 3;
/// Bytes of notices that the model is told at once.
const NEWS: usize = 100_000;
/// The tools of the base that the model is told of when only saving is left.
const SAVERS: [&str; 3] = ["MemorySave", "TaskCreate", "TaskUpdate"];
/// Those that touch only the harness's own state, but wait for the user or change how the agent works.
const NO_SAVERS: [&str; 2] = ["AskUserQuestion", "EnterPlanMode"];
const WRAPPED_UP: &str = "The wrap-up of your last turn is over. All your tools work again, also for calls that did not run then.";
const SKIPPED: &str = "This call did not start, since a new message arrived. Make it again if it still fits what is wanted.";
const STOPPED: &str = "The turn was stopped before this call, so it did not start.";
/// What a hook's remark says that it is about.
const MESSAGE: &str = "about the last message";
/// How long a service is taken to keep a conversation in its cache. Claude's does for this long, and few for less.
const CACHED: Duration = Duration::from_secs(5 * 60);
/// Room for the instructions of a summary and the summary itself, in tokens.
const SUMMARY_TOKENS: u64 = 6_000;
const INTERRUPTED: &str = "The call was interrupted. It may have done part of its work.";

/// The time that the replies for saving get after a [limit of time](Options::max_time): a tenth of it, but at least 3 seconds and at
/// most 5 minutes.
pub fn wrap_up_time(max: Duration) -> Duration {
    (max / 10).clamp(Duration::from_secs(3), Duration::from_secs(5 * 60))
}

tokio::task_local! {
    /// When the step ends in which this runs, if it has an end. An agent that the step waits for looks here.
    static STEP_ENDS: Option<tokio::time::Instant>;
}

/// The time for an agent that another one waits for: when its work ends, and when its wrap-up does. Both come before the step of the
/// other one ends, since everything that is still at work then is dropped, with what it found.
fn within_step() -> Option<(tokio::time::Instant, tokio::time::Instant)> {
    let ends = STEP_ENDS.try_with(|t| *t).ok().flatten()?;
    let left = ends.saturating_duration_since(tokio::time::Instant::now());
    let wrap_up = wrap_up_time(left).min(left / 2);
    Some((ends - wrap_up, ends - wrap_up / 10))
}

/// What the work gives, or nothing if the time is over before. Dropping it stops what it waits for.
async fn within<T>(until: Option<tokio::time::Instant>, work: impl Future<Output = T>) -> Option<T> {
    match until {
        Some(t) => tokio::time::timeout_at(t, work).await.ok(),
        None => Some(work.await),
    }
}

/// The model of a session. Sub-agents and other helpers look here when they start.
pub type Slot = Arc<Mutex<Arc<dyn Model>>>;

/// How a turn ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Ended {
    Answer(String),
    /// The model or its service refused. The reason is the service's own. The model hears of it with the next request:
    /// `go_on` lets it tell the user and do the rest. Or drop the message with `take_back`, or let another model answer
    /// it with `set_model` and `go_on`.
    Refused(String),
    /// The reply reached its longest length. Calls in it were not run.
    CutOff,
    /// The turn reached its limit of steps or time, with or without replies for saving after it.
    StepLimit,
    /// The turn was stopped with [`Steer::stop`].
    Stopped,
    /// A plugin ended the turn after a call, or the loop guard did. The model hears of it with the next request. After a
    /// message by the user it means that the message was kept back.
    EndedBy { plugin: String, why: String },
}

/// What came of [`Agent::compact`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Compacting {
    Done,
    /// There is nothing yet that a summary could make shorter.
    Nothing,
    /// No model gave a summary. The conversation stays as it was.
    Failed,
    /// It was stopped with [`Steer::stop`]. The conversation stays as it was.
    Stopped,
}

/// Something about a reply that the model can't see in the conversation.
#[derive(Clone, Deserialize, Serialize)]
struct Halted {
    /// What the model is told.
    text: String,
    /// The service stopped the reply. Else it was cut off.
    stopped: bool,
}

impl Halted {
    fn new(reply: &Reply, stop: &Stop) -> Option<Halted> {
        let text = match stop {
            Stop::Refused(why) => stopped("your last reply, which was not kept. Calls in it did not run", why),
            Stop::MaxTokens if !reply.calls.is_empty() => {
                let names: Vec<_> = reply.calls.iter().map(|c| c.name.as_str()).collect();
                format!(
                    "Your last reply reached the longest length for one reply, so its calls ({}) did not run. Go on in \
                     smaller steps, such as a file in several parts.",
                    names.join(", ")
                )
            }
            Stop::MaxTokens if reply.text.trim().is_empty() => "Your last reply reached the longest length for one reply \
                before it said anything. Think less, and go on in smaller steps."
                .into(),
            _ => return None,
        };
        Some(Halted { text, stopped: matches!(stop, Stop::Refused(_)) })
    }
}

struct News {
    from: UnboundedReceiver<String>,
    jobs: Arc<Jobs>,
}

impl Drop for News {
    fn drop(&mut self) {
        self.jobs.stop_all();
    }
}

/// What a request is about.
#[derive(Clone, Copy)]
enum About<'a> {
    /// The conversation as it is.
    Talk,
    /// A shorter one, which takes its place only if the service takes it.
    Shorter(&'a [Message]),
    /// A summary, which is no part of the turn.
    Summary(&'a [Message]),
}

/// A summed up conversation that has not taken the place of the old one yet.
struct Shorter {
    messages: Vec<Message>,
    facts: Facts,
    /// What the model wrote, or the newest steps.
    gist: String,
    summary: bool,
}

/// A call of the last reply.
enum Open {
    Waits,
    Started,
    Done(ToolResult),
}

/// A call at work. Its record is written here if the turn or the agent goes away before it ends.
struct AtWork {
    call: Option<ToolCall>,
    since: Instant,
    agent: Option<Arc<str>>,
    record: Arc<Recorder>,
    /// What it gave and whether that is an error, if it ended but was not taken yet.
    gave: Option<(String, bool)>,
}

impl Drop for AtWork {
    fn drop(&mut self) {
        let Some(ToolCall { name, input, .. }) = self.call.take() else { return };
        let took_ms = ms(self.since.elapsed());
        let (output, error) = self.gave.take().unwrap_or_else(|| (INTERRUPTED.into(), true));
        let entry = || Entry::Tool { name, input, output, error, took_ms };
        self.record.write_for(self.agent.as_ref(), entry);
    }
}

/// A call on its way through [`Agent::finish`].
struct Ran {
    /// Its place in the reply. Nothing for one that a tool or a hook made.
    at: Option<usize>,
    call: AtWork,
    /// Nothing if whoever made it no longer wants it.
    done: Option<Finished>,
    to: Option<oneshot::Sender<Answered>>,
}

/// A call that is over, for the hooks.
struct Over {
    tool: String,
    input: serde_json::Value,
    output: String,
    error: bool,
    ran: bool,
    wrote: Vec<PathBuf>,
    inner: bool,
}

/// Whether a service seems to say that a request was too long for its model. Each has its own words for it.
fn says_too_long(message: &str) -> bool {
    let m = message.to_lowercase();
    let is = |words: &[&str]| words.iter().all(|w| m.contains(w));
    // A limit on the length of the reply is no matter of the conversation, and a summary would fail on it too.
    if !m.contains("context") && ["max_tokens", "output", "completion"].into_iter().any(|w| m.contains(w)) {
        return false;
    }
    [&["too long"][..], &["too large"], &["too many"], &["context", "length"], &["context", "exceed"], &["context", "size"],
        &["context", "window"], &["maximum", "tokens"], &["exceeds", "tokens"], &["reduce", "length"]].into_iter().any(is)
}

/// Why a call must wait for a later turn, while the agent may only save what it has. Decided before the guard hears of the call, so
/// that it counts as no refusal there and nobody is asked. What passes here still goes to the guard.
fn waits(guard: &Guard, tool: &dyn Tool, call: &ToolCall) -> Option<Refused> {
    let name = tool.spec().name.as_str();
    if guard.hooks().saves.contains(name) {
        return None;
    }
    // Without a plan, the guard has the better words for what is wrong, and runs nothing.
    let plan = tool.plan(&call.input, &guard.project()).ok()?;
    let saves = matches!(plan.access, Access::Own)
        && !NO_SAVERS.contains(&name)
        && !plan.always_ask
        // Another agent could do what this one may not.
        && plan.hands_over.is_none()
        && plan.stops.is_none()
        && plan.effects.iter().all(|e| matches!(e, XEffect::ShapeSelf));
    (!saves).then(|| Refused {
        kind: "wrap-up",
        message: format!(
            "Your turn is at its limit, and only calls that save something in the harness itself run now, so this {name} call did not \
             run. It is not a no by the user: make it in a later turn if it still fits."
        ),
    })
}

/// Decides about a call. It borrows only what that needs, so that calls at work can be noted meanwhile.
async fn clear(
    guard: &mut Guard,
    wraps: bool,
    tool: Option<Arc<dyn Tool>>,
    specs: &[Spec],
    call: &ToolCall,
    msg: u64,
    agreed: Option<&Agreed>,
) -> Result<Cleared, Refused> {
    match tool {
        Some(t) => match waits(guard, t.as_ref(), call).filter(|_| wraps) {
            Some(no) => {
                guard.turned_down(call, &no);
                Err(no)
            }
            None => guard.clear_agreed(t, call, msg, agreed).await,
        },
        None => {
            let names: Vec<_> = specs.iter().map(|s| s.name.as_str()).collect();
            if names.contains(&call.name.as_str()) {
                let message = format!("The tool {} is gone, so this call did not run. Go on without it.", call.name);
                let no = Refused { kind: "unknown tool", message };
                guard.turned_down(call, &no);
                return Err(no);
            }
            let message = format!("There is no tool called {}. The tools are: {}.", call.name, names.join(", "));
            let no = Refused { kind: "unknown tool", message };
            guard.turned_down(call, &no);
            Err(no)
        }
    }
}

/// Whether this is what a hook had to say about a message.
fn about_message(remark: &str) -> bool {
    remark.lines().next().is_some_and(|l| l.ends_with(&format!("{MESSAGE}:")))
}

/// Cuts a text in the middle if it is longer than `most`, and says so.
pub(crate) fn shorten(text: &str, most: usize) -> String {
    if text.len() <= most {
        return text.into();
    }
    let (start, end) = (cut(text, most / 2), &text[text.ceil_char_boundary(text.len() - most / 2)..]);
    format!("{start}\n[{} bytes were left out here]\n{end}", text.len() - start.len() - end.len())
}

/// The instructions and tools of a model, as they were last saved.
struct Given {
    number: String,
    system: String,
    tools: Vec<Spec>,
}

pub struct Agent {
    model: Arc<dyn Model>,
    /// Where the rest of the session looks for its model, and the worktree it is in. Only the main agent has these.
    session: Option<(Slot, Place)>,
    tools: Vec<Arc<dyn Tool>>,
    /// Those that came since the session began, if any can.
    shelves: Option<Arc<Shelves>>,
    specs: Vec<Spec>,
    /// Tools that it had loaded in an earlier run and that are not there now, until the model heard so.
    missing: Vec<String>,
    guard: Guard,
    record: Arc<Recorder>,
    /// The name of a sub-agent.
    name: Option<Arc<str>>,
    /// It does a side task, and what it takes counts under its name.
    is_helper: bool,
    /// The service said that the model can't see pictures, so none are sent to it.
    blind: bool,
    /// Only ever added to until it is summed up, so that a service can reuse its cache of the earlier part.
    messages: Vec<Message>,
    /// Each message that the user sent, as it was. After summing up, they are taken from here.
    words: Vec<String>,
    /// The user waits for this turn, or for the one that broke off and may go on.
    awaited: bool,
    /// The calls of the last reply, until the model gets their results.
    open: Vec<Open>,
    /// Calls that ended while the guard decided about another one. They stay here if the turn is dropped then.
    ended: Vec<Ran>,
    replies: u64,
    /// What the model had with its last reply that is saved.
    given: Option<Given>,
    /// The size of the last request with its reply, as the service counted it, and how many messages that request had.
    tokens: u64,
    counted: usize,
    /// When the last request with the conversation as it is was sent. The service has it in its cache for a while.
    asked: Option<Instant>,
    /// The same as of the last reply that is part of the conversation.
    kept: (u64, usize),
    /// Below this many tokens, summing up is not tried again.
    next_try: u64,
    /// The first message is a summary.
    summed: bool,
    /// The last summary that a model made, to carry along when a later one fails.
    last_summary: String,
    /// What the block in the first message was made from.
    gist: Option<Gist>,
    /// See [`Agent::take_finished`].
    finished: Vec<String>,
    /// What the model has to know about its last reply.
    halted: Option<Halted>,
    /// What it was told of that. It stands in the conversation as notices.
    told: Vec<Halted>,
    /// News from background tasks. The tasks stop when the agent goes away.
    news: Option<News>,
    /// News that the model has not been told yet.
    untold: Vec<String>,
    /// Calls that hooks have not seen yet.
    over: Vec<Over>,
    /// The plugin that ends this turn, and why.
    ended_by: Option<(String, String)>,
    /// The answer that hooks look at while the turn would end, unless one of them sent it back, and the plugin that is at it.
    looked_at: Option<(String, Option<String>)>,
    /// How often each hook sent the agent back since the last message to it.
    rounds: HashMap<usize, u32>,
    /// What was tried again in this turn.
    tries: Tries,
    /// Exact details of the conversation so far, from before the last summary.
    facts: Facts,
    /// The last summary failed. If the next one does too, the agent goes on without.
    no_summary: bool,
    summaries: Option<Summaries>,
    /// What the model hears first in the next turn, though it is no reason to start one.
    first: Vec<String>,
    /// The files that the system prompt was made from.
    sources: Vec<Source>,
    /// Makes the system prompt again, with what plugins have for it now.
    renew: Option<Arc<Renew>>,
    /// Messages from outside the turn.
    steer: Steer,
    /// A message that the hooks have not decided on. It stays here if the turn is dropped meanwhile.
    unheard: Option<String>,
    /// The turn is at its limit and only saves what it has. It stays set until the model hears that this is over.
    wraps: bool,
    /// What the agent said meanwhile.
    last_words: String,
    /// Calls of the last reply were skipped for a new message.
    skipped: bool,
    /// Where the agent is saved, and what of it is not yet.
    keep: Option<Keep>,
    unsaved: Vec<Line>,
    /// Why saving failed the last time, if it did.
    behind: Option<Trouble>,
    pub options: Options,
}

/// What the session wants saved besides an agent. It is told whether the model has yet to hear what `first` holds.
pub(crate) type More = dyn Fn(bool, &Saved) -> States + Send + Sync;

/// Gives the system prompt as it should be from now on.
pub(crate) type Renew = dyn Fn() -> String + Send + Sync;

/// Where an agent is saved.
pub(crate) struct Keep {
    pub saver: Arc<Saver>,
    pub more: Arc<More>,
    /// Whether to save what the user said without a message. Only plugins ask for that, so without any it is left out.
    pub said: bool,
    /// For the history of decisions.
    pub part_of: PartOf,
}

/// What an agent needs to go on after its program ended, besides its messages, the user's words and the facts.
#[derive(Default, Deserialize, Serialize)]
struct Rest {
    replies: u64,
    tokens: u64,
    counted: usize,
    kept: (u64, usize),
    next_try: u64,
    summed: bool,
    /// Not in sessions that were saved before it was kept.
    #[serde(default)]
    last_summary: String,
    halted: Option<Halted>,
    told: Vec<Halted>,
    /// The tools that it loaded, in order.
    loaded: Vec<String>,
    /// Left out if not, as in sessions that were saved before there was a wrap-up.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    wraps: bool,
}

impl Agent {
    pub fn new(
        model: Arc<dyn Model>,
        tools: Vec<Arc<dyn Tool>>,
        mut guard: Guard,
        record: impl Into<Arc<Recorder>>,
        options: Options,
    ) -> Agent {
        let specs = tools.iter().filter(|t| !t.deferred()).map(|t| t.spec().clone()).collect();
        let record: Arc<Recorder> = record.into();
        record.hides(guard.hidden());
        guard.record = record.clone();
        Agent {
            model,
            tools,
            shelves: None,
            specs,
            missing: vec![],
            guard,
            record,
            session: None,
            name: None,
            is_helper: false,
            messages: vec![],
            words: vec![],
            awaited: false,
            open: vec![],
            ended: vec![],
            replies: 0,
            given: None,
            tokens: 0,
            counted: 0,
            asked: None,
            kept: (0, 0),
            next_try: 0,
            summed: false,
            last_summary: String::new(),
            gist: None,
            finished: vec![],
            blind: false,
            halted: None,
            told: vec![],
            news: None,
            untold: vec![],
            over: vec![],
            ended_by: None,
            looked_at: None,
            rounds: HashMap::new(),
            tries: Tries::default(),
            facts: Facts::default(),
            no_summary: false,
            summaries: None,
            first: vec![],
            sources: vec![],
            renew: None,
            steer: Steer::default(),
            unheard: None,
            wraps: false,
            last_words: String::new(),
            skipped: false,
            keep: None,
            unsaved: vec![],
            behind: None,
            options,
        }
    }

    /// Marks this as a sub-agent: what it is told comes from another agent and never counts as the user's word. At its limit it can
    /// still report what it has.
    pub fn sub_agent(mut self, name: &str) -> Agent {
        self.options.wrap_up = self.options.wrap_up.max(WRAP_UP);
        self.name = Some(name.into());
        self.guard.who.name = self.name.clone();
        self
    }

    /// The number by which hooks know this agent.
    pub(crate) fn id(&self) -> u64 {
        self.guard.who.id
    }

    /// Counts what this sub-agent takes for the side task of its name.
    pub(crate) fn helps(mut self) -> Agent {
        self.is_helper = true;
        self
    }

    /// Connects the agent to its background tasks.
    pub fn background(mut self, news: UnboundedReceiver<String>, jobs: Arc<Jobs>) -> Agent {
        self.news = Some(News { from: news, jobs });
        self
    }

    /// Makes this the main agent of a session, whose model and worktree others share.
    pub fn in_session(mut self, model: Slot, place: Place) -> Agent {
        self.session = Some((model, place));
        self
    }

    /// Lets another model sum up long conversations.
    pub fn summaries(mut self, by: Option<Summaries>) -> Agent {
        self.summaries = by;
        self
    }

    /// Lets it find the tools that come while it works.
    pub(crate) fn with_shelves(mut self, shelves: Option<Arc<Shelves>>) -> Agent {
        self.shelves = shelves;
        self
    }

    /// The MCP servers that were added while the session ran, each with the exact program or address that the user agreed to. They end
    /// with the session. A program can offer its user to put one into [`Config::mcp`](crate::session::Config::mcp) from now on. That is
    /// up to the user alone, never to the agent, and a program such as `npx` may load another version of the server each time.
    pub fn added_servers(&self) -> Vec<mcp::Server> {
        // From then on it is the user's own.
        let plain = |s: mcp::Server| {
            mcp::Server { name: s.name.strip_prefix(mcp::ADDED).unwrap_or(&s.name).into(), proposed: false, ..s }
        };
        self.shelves.iter().flat_map(|s| s.servers()).map(plain).collect()
    }

    fn find(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let own = self.tools.iter().find(|t| t.spec().name == name).cloned();
        own.or_else(|| self.shelves.as_ref()?.find(name))
    }

    pub(crate) fn steered_by(mut self, steer: Steer) -> Agent {
        self.steer = steer;
        self
    }

    /// Says when one of these files has changed.
    pub(crate) fn made_from(mut self, sources: Vec<Source>) -> Agent {
        self.sources = sources;
        self
    }

    /// Makes the prompt again after each summary, when the service has to read everything anew anyway.
    pub(crate) fn renewed_by(mut self, renew: Option<Arc<Renew>>) -> Agent {
        self.renew = renew;
        self
    }

    /// Something that the model hears first in the next turn, such as a task by the program. It never counts as the user's
    /// word. With it, [`Agent::go_on`] can begin a conversation in which the user says nothing.
    pub fn hears_first(mut self, text: String) -> Agent {
        self.first.push(text);
        self
    }

    /// Where other sessions can write to this one.
    pub fn address(&self) -> Address {
        let saver = self.keep.as_ref().map(|k| Arc::downgrade(&k.saver));
        Address { steer: self.steer.clone(), shared: self.guard.shared().clone(), saver }
    }

    /// The switch for local models only, if the session is under it.
    pub fn local_only(&self) -> Option<&LocalOnly> {
        self.guard.shared().local()
    }

    /// How many tokens the session took so far, with those of its sub-agents and helpers.
    pub fn used(&self) -> Used {
        self.record.used()
    }

    /// The way to reach the agent while a turn runs.
    pub fn steer(&self) -> Steer {
        self.steer.clone()
    }

    /// The model that answers now.
    pub fn model(&self) -> &Arc<dyn Model> {
        &self.model
    }

    /// The system prompt, as every request has it.
    pub fn system(&self) -> &str {
        &self.options.system
    }

    /// Whether the first message is a summary of what was said before, which the harness wrote.
    pub fn is_summed_up(&self) -> bool {
        self.summed
    }

    /// What the agent said after its last turn had reached its limit, while it saved what it had. Empty if it said nothing.
    pub fn last_words(&self) -> &str {
        &self.last_words
    }

    /// The conversation as the model sees it now.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Whether everything so far is saved. `None` if the session has no store.
    pub fn is_saved(&self) -> Option<bool> {
        self.keep.as_ref().map(|k| (self.behind.is_none() || k.saver.has_saved(&self.unsaved)) && self.unheard.is_none())
    }

    /// Saves the agent from here on.
    pub(crate) fn kept_by(mut self, keep: Keep) -> Agent {
        self.guard.decided = Some(vec![]);
        self.guard.part_of = keep.part_of.clone();
        self.keep = Some(keep);
        self.save();
        self
    }

    /// Goes on where an earlier run of the program left off.
    pub(crate) fn resume(mut self, old: Old) -> io::Result<Agent> {
        let rest: Rest = old.state("agent")?.unwrap_or_default();
        self.words = old.state("words")?.unwrap_or_default();
        self.facts = old.state("facts")?.unwrap_or_default();
        for name in &rest.loaded {
            if let Some(t) = self.tools.iter().find(|t| t.spec().name == *name) {
                self.guard.loaded_before(name, t.kind());
                if self.specs.iter().all(|s| s.name != *name) {
                    self.specs.push(t.spec().clone());
                }
            } else {
                self.missing.push(name.clone());
            }
        }
        if !self.missing.is_empty() {
            self.first.push(format!("These tools that you loaded are not there any more: {}.", cut(&self.missing.join(", "), 2_000)));
        }
        let calls = match old.messages.last() {
            Some(Message::Assistant(r)) => r.calls.len(),
            _ => 0,
        };
        self.open.resize_with(calls, || Open::Waits);
        for (i, result) in old.begun {
            if let Some(o) = self.open.get_mut(i) {
                *o = result.map_or(Open::Started, Open::Done);
            }
        }
        let known = rest.counted.min(old.messages.len());
        (self.messages, self.replies) = (old.messages, rest.replies);
        (self.tokens, self.counted, self.kept) = (rest.tokens, known, rest.kept);
        (self.next_try, self.summed, self.last_summary) = (rest.next_try, rest.summed, rest.last_summary);
        (self.halted, self.told, self.wraps) = (rest.halted, rest.told, rest.wraps);
        Ok(self)
    }

    /// Saves what is new. If that takes too long, it goes on beside the agent, and what comes next waits for it. If it fails, the
    /// program hears of it, and the agent goes on.
    fn save(&mut self) {
        let Some(keep) = &self.keep else { return };
        self.unsaved.extend(self.guard.decided.iter_mut().flat_map(std::mem::take).map(|d| Line::decided(&d)));
        let (saver, more, untold) = (keep.saver.clone(), keep.more.clone(), !self.first.is_empty());
        self.behind = saver.came_of(&mut self.unsaved).map_or(self.behind, Result::err);
        let mut own = vec![];
        // No one goes on with a sub-agent.
        if saver.is_main() {
            let at_start: BTreeSet<_> = self.tools.iter().filter(|t| !t.deferred()).map(|t| t.spec().name.as_str()).collect();
            let loaded = self.specs.iter().map(|s| s.name.as_str()).filter(|n| !at_start.contains(n)).map(String::from);
            // Until the model has heard that they are gone, the next run has to know it too.
            let loaded = loaded.chain(self.missing.iter().filter(|_| untold).cloned()).collect();
            let rest = Rest {
                replies: self.replies,
                tokens: self.tokens,
                counted: self.counted,
                kept: self.kept,
                next_try: self.next_try,
                summed: self.summed,
                last_summary: self.last_summary.clone(),
                halted: self.halted.clone(),
                told: self.told.clone(),
                loaded,
                wraps: self.wraps,
            };
            own = vec![("agent".into(), json(&rest)), ("words".into(), json(&self.words)), ("facts".into(), json(&self.facts))];
        }
        let states = Arc::new(move |saved: &Saved| more(untold, saved).into_iter().chain(own.iter().cloned()).collect());
        // What can't be saved now waits for the next time.
        saver.save(&self.unsaved, states);
        self.behind = saver.came_of(&mut self.unsaved).unwrap_or(Err(Trouble::Away)).err();
    }

    /// Waits for what is saved beside the agent. The program was told if it failed.
    async fn settle(&mut self) {
        let Some(saver) = self.keep.as_ref().map(|k| k.saver.clone()) else { return };
        saver.settled().await;
        self.behind = saver.came_of(&mut self.unsaved).map_or(self.behind, Result::err);
    }

    /// The same at the end of a turn, but not longer than the user wants to wait.
    async fn settle_unless_stopped(&mut self) {
        let steer = self.steer.clone();
        if steer.clone().unless_stopped(self.settle()).await.is_none() {
            steer.begin();
        }
    }

    /// Whether calls need not wait for the store. What it refused stays unsaved, however long one waits.
    fn may_start(&self) -> bool {
        matches!(self.behind, None | Some(Trouble::Refused))
    }

    /// If something is not saved yet, that comes first: until then no model is asked and no call runs, since what comes of it
    /// could be lost. An error if another program has the session now, which waiting doesn't change.
    async fn wait_for_store(&mut self) -> Result<(), ModelError> {
        let mut pause = PAUSE;
        self.settle().await;
        // What it refused doesn't change by waiting either. The user knows, and the next step tries it again.
        while let Some(saver) = self.keep.as_ref().filter(|_| !self.may_start()).map(|k| k.saver.clone()) {
            saver.ready().await?;
            self.save();
            self.settle().await;
            if let Some(Trouble::Away | Trouble::Busy) = self.behind {
                tokio::time::sleep(pause).await;
            }
            pause = (pause * 2).min(LONGEST_PAUSE);
        }
        Ok(())
    }

    /// Tells the program that the text of the reply so far is void, since it is asked for again at once.
    fn void(&self, why: String) {
        self.tell(Event::Restarted { why, wait: Duration::ZERO });
    }

    fn tell(&self, e: Event) {
        if let Some(l) = &self.options.events {
            l.hear(&e);
        }
    }

    /// Adds to the conversation.
    fn push(&mut self, m: Message) {
        if self.name.is_none() {
            // What the user said in between, such as why they declined a call, is in no message.
            let said = self.guard.shared().take_said();
            if self.keep.as_ref().is_some_and(|k| k.said) {
                self.unsaved.extend(said.iter().map(|t| Line::said(t)));
            }
            self.guard.shared().tell(&m);
        }
        if self.keep.is_some() {
            self.unsaved.push(Line::message(&m));
        }
        self.messages.push(m);
    }

    /// The worktree that the agent is in. If it is still in one at the end, the user should hear of it, since nothing
    /// removes it. `None` too while a call that was stopped still makes or removes one, which nobody should wait for.
    pub fn worktree(&self) -> Option<PathBuf> {
        let (_, place) = self.session.as_ref()?;
        free(place)?.as_ref().map(|t| t.path().into())
    }

    /// Whether a call that was stopped still makes or removes a worktree, so that nobody knows yet what will be there.
    pub fn is_between_worktrees(&self) -> bool {
        self.session.as_ref().is_some_and(|(_, place)| free(place).is_none())
    }

    /// Waits until there is news from a background task, or a message that came through [`Agent::steer`]. Then `go_on` tells
    /// the model. Waits for ever if nothing runs. News from tasks also waits for the user's first message, since the model
    /// should not start on its own.
    pub async fn notice(&mut self) {
        let steer = self.steer.clone();
        let begun = !self.messages.is_empty();
        if steer.has_any() || (begun && !self.untold.is_empty()) {
            return;
        }
        let news = async {
            match self.news.as_mut().filter(|_| begun) {
                Some(n) => match n.from.recv().await {
                    Some(t) => t,
                    None => std::future::pending().await,
                },
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            text = news => self.untold.push(text),
            () = steer.arrived() => {}
        }
    }

    /// Whether there is news from a background task that the model was not told yet.
    pub fn has_news(&mut self) -> bool {
        while let Some(t) = self.news.as_mut().and_then(|n| n.from.try_recv().ok()) {
            self.untold.push(t);
        }
        !self.untold.is_empty()
    }

    fn tell_news(&mut self) {
        self.has_news();
        let mut news = std::mem::take(&mut self.untold);
        let mut room = NEWS.min(usize::try_from(self.limit()).unwrap_or(NEWS));
        let mut told = vec![];
        // The newest first, since they tell how things are now.
        while let Some(text) = news.pop() {
            if text.len() > room && !told.is_empty() {
                news.push(text);
                break;
            }
            told.push(shorten(&text, room));
            room = room.saturating_sub(text.len());
        }
        if !news.is_empty() {
            let from: BTreeSet<_> = news.iter().map(|t| cut(t.lines().next().unwrap_or(""), 100)).collect();
            let from = from.into_iter().collect::<Vec<_>>().join(" / ");
            let n = news.len();
            self.note(format!("[{n} older notices were left out, since it was too much. They began: {}]", cut(&from, 2000)));
        }
        while let Some(text) = told.pop() {
            self.note(text);
        }
    }

    /// Tells the model something that is not from the user.
    fn note(&mut self, text: String) {
        let text = self.guard.hide(text);
        self.guard.saw(&text);
        if let Some((by, theirs)) = crate::origin::of_notice(&text) {
            self.guard.shared().heard(by, theirs);
        }
        self.log(|| Entry::Notice { text: text.clone() });
        self.push(Message::Note(text));
    }

    fn log(&self, entry: impl FnOnce() -> Entry) {
        self.record.write_for(self.name.as_ref(), entry);
    }

    /// Hands the conversation to another model from here on. In a session, agents that start later get it too, and so
    /// does the reading of web pages, unless that has a model of its own. Agents that were started before keep theirs.
    pub fn set_model(&mut self, model: Arc<dyn Model>) {
        if let Some((slot, _)) = &self.session {
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = model.clone();
        }
        // Another one may answer what this one was stopped at.
        self.halted.take_if(|h| h.stopped);
        self.blind = false;
        self.untell(self.unanswered(), |h| h.stopped);
        // It can hold more or less than the old one, and has not failed to sum up.
        (self.next_try, self.no_summary) = (0, false);
        // Its service has not seen the conversation.
        self.asked = None;
        self.model = model;
    }

    /// Sends a message from the user and works until the turn ends. `heard` gets the text as it arrives.
    pub async fn say(&mut self, text: &str, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Ended, ModelError> {
        self.close_open_calls();
        self.steer.begin();
        // Those came earlier. One that is kept back has no turn to end yet, and those behind it still come first.
        while let (_, Some(Ended::EndedBy { plugin, why })) = self.take_messages(true).await {
            self.tell(Event::KeptBack { plugin, why });
        }
        self.start_on(text, heard).await
    }

    /// The same for what was said before any message that waits.
    pub(crate) async fn start_on(&mut self, text: &str, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Ended, ModelError> {
        self.close_open_calls();
        if let Some(end) = self.hear(text).await {
            return Ok(end);
        }
        self.proceed(heard).await
    }

    /// Takes a message by whoever gives this agent its tasks. A hook can end the turn for it, and then nothing keeps it.
    async fn hear(&mut self, text: &str) -> Option<Ended> {
        self.rounds.clear();
        if self.name.is_none() {
            // The hooks come first, so that a message that one keeps back is never logged or saved. If the turn is dropped
            // meanwhile, the next one hears it first. What hooks said of it until then, they say again.
            self.unheard = Some(text.into());
            self.guard.remarks.retain(|r| !about_message(r));
            let (plugins, who, project) = (self.guard.hooks(), self.guard.who.clone(), self.guard.project());
            let told = Told { agent: &who, project: &project, text };
            for (plugin, hook) in &plugins.hooks {
                let work = hooks::run(hook.as_ref(), async { hook.user_message(&told).await });
                match self.guard.shared().asker(true).asks(work).await {
                    Ok(Then::GoOn) => {}
                    Ok(Then::Note(text)) => self.guard.remark(plugin, MESSAGE, &text),
                    Ok(Then::EndTurn(why)) => {
                        self.unheard = None;
                        self.guard.remarks.clear();
                        self.log(|| Entry::Notice { text: format!("The plugin {plugin} kept the message back: {why}") });
                        return Some(Ended::EndedBy { plugin: plugin.clone(), why });
                    }
                    Err(why) => self.guard.remark(plugin, MESSAGE, &format!("Its work on the message failed, since {why}.")),
                }
            }
            self.unheard = None;
            self.guard.new_turn(text);
            self.awaited = true;
        }
        self.tell_halt();
        self.log(|| Entry::Prompt { text: text.into() });
        self.words.push(text.into());
        self.push(Message::User(text.into()));
        self.save();
        if self.name.is_none() {
            self.tell_remarks();
        }
        None
    }

    /// Takes the messages that came through [`Steer`]: those for now, or all of them. Says whether there were any by whoever
    /// gives this agent its tasks, and how the turn ends if a hook ends it.
    async fn take_messages(&mut self, all: bool) -> (bool, Option<Ended>) {
        let mut any = false;
        // One that a dropped turn was still hearing comes first.
        while let Some(word) = self.unheard.take().map(Word::Said).or_else(|| self.steer.next(all)) {
            match word {
                Word::Said(text) => {
                    any = true;
                    if let Some(end) = self.hear(&text).await {
                        return (any, Some(end));
                    }
                }
                Word::Letter(from, text) => {
                    self.tell_halt();
                    let agent = from.agent.map_or("the main agent".into(), |n| format!("the agent {n}"));
                    let text = shorten(&text, NEWS);
                    // The other session may have it from a page.
                    self.guard.shared().heard(XOrigin::Observed, &text);
                    self.note(format!("A message from {agent} of the session {}. {LETTER}{text}", from.session));
                }
            }
        }
        (any, None)
    }

    /// What the agent had answered in this turn before a new message made it go on, the oldest first. The end of the turn doesn't have it.
    pub fn take_finished(&mut self) -> Vec<String> {
        std::mem::take(&mut self.finished)
    }

    /// Takes the user's last message out of the conversation, if nothing answered it yet. For one that the service
    /// rejects, because it is too long for example: every later request would hold it too. The store loses its text as well.
    pub fn take_back(&mut self) -> Option<String> {
        // One that a dropped turn was still hearing is the last, and was not saved.
        if let Some(text) = self.unheard.take() {
            self.guard.remarks.retain(|r| !about_message(r));
            return Some(text);
        }
        let open = self.unanswered();
        let last = open + self.messages[open..].iter().rposition(|m| matches!(m, Message::User(_)))?;
        let text = self.words.pop()?;
        if self.name.is_none() {
            self.guard.take_back(&text);
            self.awaited = false;
        }
        // A notice before the message is about an earlier one.
        self.untell(last, |_| true);
        if self.keep.is_some() {
            store::forget(&mut self.unsaved, &self.messages[last]);
        }
        // A service that refused to answer has counted the message all the same.
        if last < self.counted {
            (self.tokens, self.counted) = self.kept;
        }
        self.leave_out(last);
        // What hooks had to say about it.
        while matches!(self.messages.get(last), Some(Message::Note(t)) if about_message(t)) {
            self.leave_out(last);
        }
        self.halted = None;
        self.save();
        Some(text)
    }

    /// Where the part of the conversation starts that nothing answered yet.
    fn unanswered(&self) -> usize {
        let answered = |m: &Message| matches!(m, Message::Assistant(_) | Message::Results(_));
        self.messages.iter().rposition(answered).map_or(self.summed as usize, |i| i + 1)
    }

    /// Takes notices about halted replies out of the conversation, from a message on that nothing answered yet.
    fn untell(&mut self, from: usize, which: impl Fn(&Halted) -> bool) {
        for at in (from..self.messages.len()).rev() {
            let Message::Note(text) = &self.messages[at] else { continue };
            if self.told.iter().any(|h| which(h) && h.text == *text) {
                self.leave_out(at);
            }
        }
    }

    fn leave_out(&mut self, at: usize) {
        self.messages.remove(at);
        if self.keep.is_some() {
            self.unsaved.push(Line::left_out(at));
        }
        self.counted -= (at < self.counted) as usize;
    }

    /// Goes on with a turn that stopped on an error or a limit, or with news. Tools that already ran are not run again.
    pub async fn go_on(&mut self, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Ended, ModelError> {
        self.close_open_calls();
        self.steer.begin();
        // What the user wrote can be about the news that came before it.
        let from = self.messages.len();
        self.tell_news();
        let to = self.messages.len();
        if let (_, Some(end)) = self.take_messages(true).await {
            // The model heard nothing, so the news is still to be told.
            let mut news = vec![];
            for at in (from..to.min(self.messages.len())).rev() {
                if let Message::Note(text) = &self.messages[at] {
                    news.push(text.clone());
                    self.leave_out(at);
                }
            }
            news.reverse();
            self.untold.splice(0..0, news);
            return Ok(end);
        }
        self.proceed(heard).await
    }

    async fn proceed(&mut self, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Ended, ModelError> {
        self.over.clear();
        self.finished.clear();
        self.ended_by = None;
        self.looked_at = None;
        self.tries = Tries::default();
        self.last_words.clear();
        self.tell_halt();
        self.end_wrap_up();
        let changed = layers::changed(&mut self.sources);
        if !changed.is_empty() {
            self.first.push(format!(
                "These files with instructions changed: {}. What you have from them stays as it was. The change counts from the next \
                 session on.",
                changed.join(", ")
            ));
        }
        std::mem::take(&mut self.first).into_iter().for_each(|t| self.note(t));
        self.tell_news();
        // Services want the last word to be someone else's.
        if let Some(Message::Assistant(_)) = self.messages.last() {
            self.note("Go on from where you stopped.".into());
        }
        let begin = |max: Option<Duration>| {
            let own = max.and_then(|t| tokio::time::Instant::now().checked_add(t));
            own.into_iter().chain(within_step().map(|(work, _)| work)).min()
        };
        let (mut steps, mut until, mut is_late) = (0, begin(self.options.max_time), false);
        let end = loop {
            match self.take_messages(false).await {
                (_, Some(end)) => break Ok(end),
                (true, None) => {
                    self.end_wrap_up();
                    self.last_words.clear();
                    (steps, until, is_late) = (0, begin(self.options.max_time), false);
                }
                _ => {}
            }
            is_late |= until.is_some_and(|t| t <= tokio::time::Instant::now());
            if is_late || steps == if self.wraps { self.options.wrap_up } else { self.options.max_steps } {
                if self.wraps || self.options.wrap_up == 0 {
                    break Ok(Ended::StepLimit);
                }
                self.begin_wrap_up(is_late);
                let last = within_step().map(|(_, wrap_up)| wrap_up);
                // From now on if the time is over, and else from when it would be.
                let from = until.map(|t| t.max(tokio::time::Instant::now()));
                let own = from.zip(self.options.max_time).and_then(|(t, max)| t.checked_add(wrap_up_time(max)));
                until = own.into_iter().chain(last).min();
                (steps, is_late) = (0, false);
            }
            steps += 1;
            self.save();
            let stopped = self.steer.clone();
            let mut some_text = false;
            let mut hear = |t: &str| {
                some_text |= !t.is_empty();
                heard(t)
            };
            // On the heap, since agents that work for agents would else fill the stack.
            let step = Box::pin(async {
                self.wait_for_store().await?;
                // Also for the reviewer, the helpers and the sub-agents that it waits for.
                STEP_ENDS.scope(until, self.guard.shared().asker(self.awaited).asks(self.step(&mut hear))).await
            });
            let came = stopped.unless_stopped(within(until, step)).await;
            let looked_at = self.looked_at.take();
            let mut done = match came {
                Some(Some(done)) => Some(done),
                // The answer was there in time, so what still looked at it has failed, as if it took too long by itself.
                Some(None) if let Some((answer, plugin)) = looked_at => {
                    if let Some(plugin) = plugin {
                        let text = format!("The plugin {plugin} was broken off at the end of a turn, since the time for the turn was over.");
                        self.log(|| Entry::Notice { text });
                    }
                    self.take_ended();
                    self.tell_remarks();
                    self.ended_by = None;
                    Some(Ok(Some(Ended::Answer(answer))))
                }
                Some(None) => {
                    // The reply that was under way is lost, and another one follows.
                    let is_half = some_text && !matches!(self.messages.last(), Some(Message::Assistant(_)));
                    if is_half && !self.wraps && self.options.wrap_up > 0 {
                        self.void("The time for the turn was over.".into());
                    }
                    self.close_open_calls();
                    // What hooks found before the time was over.
                    self.tell_remarks();
                    // What a plugin wanted to end is over anyway.
                    self.ended_by = None;
                    is_late = true;
                    continue;
                }
                None => None,
            };
            // A stop that came with the last answer in the step, which had to be heard first.
            if matches!(done, Some(Ok(None))) && self.is_stopped().await {
                done = None;
            }
            match done {
                Some(Ok(None)) => {}
                Some(Ok(Some(end))) => {
                    // What the user said meanwhile may change what is wanted.
                    if self.steer.has_now() && !matches!(end, Ended::EndedBy { .. }) {
                        // A stop that came with it was for the reply that has ended.
                        self.steer.begin();
                        self.tell_halt();
                        // Only the last answer ends the turn, and nobody would hear of this one.
                        if let Ended::Answer(text) = end {
                            self.finished.extend(Some(text).filter(|t| !t.trim().is_empty()));
                        }
                    } else if !self.wraps {
                        break Ok(end);
                    } else if end == Ended::CutOff {
                        // It may have been the call that saves, so what is left of the replies is for a shorter one.
                        self.tell_halt();
                        if let Some(Message::Assistant(_)) = self.messages.last() {
                            self.note("Your last reply reached the longest length for one reply. Save what is missing, in short.".into());
                        }
                    } else {
                        break Ok(Ended::StepLimit);
                    }
                }
                Some(Err(e)) => {
                    // The turn is at its limit in any case, unless another program has the session now.
                    if !self.wraps || matches!(within(until, self.wait_for_store()).await, Some(Err(_))) {
                        break Err(e);
                    }
                    self.note(format!("The wrap-up of your turn broke off, so something may not be saved. {e}"));
                    break Ok(Ended::StepLimit);
                }
                None => {
                    self.steer.begin();
                    self.close_open_calls();
                    if !self.steer.has_now() {
                        break Ok(Ended::Stopped);
                    }
                    // What a plugin wanted to end is over, and the new message is for a new start.
                    self.ended_by = None;
                }
            }
        };
        // Else it is over, and the next one is the user's only if they say something.
        self.awaited &= matches!(end, Err(_) | Ok(Ended::StepLimit | Ended::CutOff));
        self.save();
        if !matches!(end, Ok(Ended::Stopped)) {
            // A store that is away must not hold up a turn whose time is over. The next step saves what is left.
            let until = until.map(|t| t.max(tokio::time::Instant::now() + wrap_up_time(Duration::ZERO)));
            within(until, self.settle_unless_stopped()).await;
        }
        end
    }

    /// Has the model save what it has with the replies that it gets for that.
    fn begin_wrap_up(&mut self, is_late: bool) {
        self.wraps = true;
        let saves = &self.guard.hooks().saves;
        let names = self.tools.iter().map(|t| t.spec().name.as_str());
        let names: Vec<_> = names.filter(|n| SAVERS.contains(n) || saves.contains(*n)).collect();
        let limit = match is_late {
            true => "The time for this turn is over".into(),
            false => format!("This turn reached its limit of {} steps", self.options.max_steps),
        };
        let how = match names.is_empty() {
            true => "say in your answer what is worth keeping".into(),
            false => format!("use {}", cut(&names.join(", "), 1_000)),
        };
        self.note(format!(
            "{limit}. Replies that are left for you to save what you have: {}. Now {how}. Then end with a short answer: what is done, what \
             you found, and what is missing. Other calls, such as commands and changes of files, don't run until your next turn.",
            self.options.wrap_up
        ));
    }

    fn end_wrap_up(&mut self) {
        if std::mem::take(&mut self.wraps) {
            self.note(WRAPPED_UP.into());
        }
    }

    /// One request, and the calls of the reply. Says how the turn ends, if it does.
    async fn step(&mut self, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Option<Ended>, ModelError> {
        self.tell_news();
        // Asked in any case, since a plugin may note what it sees.
        let wanted = self.is_summary_wanted();
        if self.size() >= self.limit() && self.size() >= self.next_try {
            // If that fails, the long conversation goes on. The service will say when it is too long.
            self.sum_up(None).await;
        } else if wanted {
            // A failure here says nothing about the time when room is needed.
            let before = (std::mem::take(&mut self.no_summary), self.next_try);
            if !self.sum_up(None).await {
                (self.no_summary, self.next_try) = before;
            }
        }
        // Whether the program got text of a reply that may still be asked for again.
        let mut said = false;
        let mut hear = |t: &str| {
            said |= !t.is_empty();
            heard(t)
        };
        let mut asked = self.ask(About::Talk, &mut hear).await;
        let sees_none = |e: &&ModelError| !self.blind && says_no_pictures(&e.message) && self.holds_pictures();
        if let Some(why) = asked.as_ref().err().filter(sees_none).map(ToString::to_string) {
            self.blind = true;
            if said {
                self.void(why);
                said = false;
            }
            asked = self.ask(About::Talk, &mut |t: &str| {
                said |= !t.is_empty();
                heard(t)
            }).await;
        }
        let mut reply = match asked {
            // The block that stands for the conversation has no answer yet, so it can be what is too long.
            Err(e) if e.kind == ErrorKind::Rejected && self.summed && self.answered().is_none() && says_too_long(&e.message) => {
                if said {
                    self.void(e.to_string());
                }
                self.ask_smaller(e, heard).await?
            }
            Err(e) if e.kind == ErrorKind::Rejected => {
                let too_long = self.size() >= self.limit() || says_too_long(&e.message);
                // Else what is too long came last, and a summary makes no room.
                let old = self.answered().map_or(0, |n| self.messages[..n].iter().map(whole_bytes).sum());
                if !(self.holds_large_results() || (too_long && old > LARGE)) {
                    return Err(e);
                }
                let Some(shorter) = self.summed_up(Some(too_long), "").await else { return Err(e) };
                if said {
                    self.void(e.to_string());
                }
                if too_long {
                    self.replace(shorter);
                    match self.ask(About::Talk, heard).await {
                        Err(new) if new.kind == ErrorKind::Rejected && (says_too_long(&new.message) || new.message == e.message) => {
                            self.ask_smaller(new, heard).await?
                        }
                        r => r?,
                    }
                } else {
                    // It may have been rejected for something else, such as an unpaid account. So the conversation stays
                    // as it was unless the service takes the shorter one.
                    let reply = self.ask(About::Shorter(&shorter.messages), heard).await?;
                    self.replace(shorter);
                    self.count(&reply);
                    reply
                }
            }
            // Room is made and it is asked once more. A reply that is full again ends the turn as cut off.
            Ok(r) if r.full => {
                if self.sum_up(Some(true)).await {
                    if said {
                        self.void("The window of the model was full.".into());
                    }
                    self.ask(About::Talk, heard).await?
                } else {
                    r
                }
            }
            r => r?,
        };
        let stop = std::mem::take(&mut reply.stop);
        if self.wraps && !matches!(stop, Stop::Refused(_)) && !reply.text.trim().is_empty() {
            let before = if self.last_words.is_empty() { "" } else { "\n\n" };
            self.last_words += &format!("{before}{}", reply.text.trim());
        }
        if stop != Stop::Tools {
            self.halted = Halted::new(&reply, &stop);
            // Such calls may be incomplete. They must not run, and services reject calls without results.
            if !reply.calls.is_empty() {
                reply.calls.clear();
                reply.native = None;
            }
            if let (Stop::Refused(why), true) = (&stop, self.keep.is_some()) {
                self.unsaved.push(Line::refused(why, &reply));
                self.save();
            }
            let text = reply.text.clone();
            if !matches!(stop, Stop::Refused(_)) && !text.trim().is_empty() {
                self.kept = (self.tokens, self.counted);
                self.push(Message::Assistant(reply));
                self.save();
            }
            // At its limit, the turn ends whatever a hook has to say.
            if stop == Stop::Done && !self.wraps {
                self.looked_at = Some((text.clone(), None));
                let back = self.sent_back(&text).await;
                self.looked_at = None;
                // A look at a call that a hook made then can end the turn as well. Without more work, the answer has ended it already.
                let ended = self.ended_by.take().map(|(plugin, why)| self.is_ended_by(plugin, why));
                if back {
                    return Ok(ended);
                }
            }
            return Ok(Some(match stop {
                Stop::Refused(why) => Ended::Refused(why),
                Stop::MaxTokens => Ended::CutOff,
                Stop::Done | Stop::Tools => Ended::Answer(text),
            }));
        }
        let calls = reply.calls.clone();
        self.kept = (self.tokens, self.counted);
        self.push(Message::Assistant(reply));
        // Before anything runs, so that it is known that it may have.
        self.open = calls.iter().map(|_| Open::Waits).collect();
        self.save();
        self.wait_for_store().await?;
        self.run(calls).await;
        self.close_open_calls();
        Ok(self.ended_by.take().map(|(plugin, why)| self.is_ended_by(plugin, why)))
    }

    /// Tells the model that a plugin ended its turn.
    fn is_ended_by(&mut self, plugin: String, why: String) -> Ended {
        self.note(format!("The plugin {plugin} ended your turn: {why}"));
        Ended::EndedBy { plugin, why }
    }

    fn tell_halt(&mut self) {
        if let Some(h) = self.halted.take() {
            self.note(h.text.clone());
            self.told.push(h);
        }
    }

    /// Gives the model the results of its calls. If the turn was dropped while tools ran, some have none, but need an
    /// answer all the same.
    fn close_open_calls(&mut self) {
        self.take_ended();
        let Some(Message::Assistant(r)) = self.messages.last() else { return };
        if r.calls.is_empty() {
            return;
        }
        let failed = |c: &ToolCall, why: &str| ToolResult { id: c.id.clone(), text: why.into(), error: true, images: vec![], loaded: vec![] };
        let skipped = std::mem::take(&mut self.skipped);
        let mut open = std::mem::take(&mut self.open).into_iter();
        let one = |c| match open.next() {
            Some(Open::Done(r)) => r,
            Some(Open::Started) => failed(c, INTERRUPTED),
            Some(Open::Waits) | None if skipped => failed(c, SKIPPED),
            Some(Open::Waits) | None => failed(c, STOPPED),
        };
        let results = r.calls.iter().map(one).collect();
        self.push(Message::Results(results));
        self.tell_remarks();
        self.save();
    }

    /// Tells the model what hooks had to say.
    fn tell_remarks(&mut self) {
        for text in std::mem::take(&mut self.guard.remarks) {
            self.note(text);
        }
    }

    /// Lets hooks look at an answer that would end the turn. Says whether one of them sends the agent back to work.
    async fn sent_back(&mut self, answer: &str) -> bool {
        self.settle().await;
        let (plugins, who, project) = (self.guard.hooks(), self.guard.who.clone(), self.guard.project());
        let mut back = false;
        for (i, (plugin, hook)) in plugins.hooks.iter().enumerate() {
            let used = self.rounds.get(&i).copied().unwrap_or(0);
            let rounds_left = hook.most_rounds().saturating_sub(used);
            self.looked_at = (!back).then(|| (answer.into(), Some(plugin.clone())));
            let (to, mut asks) = unbounded_channel::<Ask>();
            let turn = Ending { agent: &who, project: &project, answer, rounds_left, caller: Some(Caller(to)) };
            // Its calls run beside it. Whatever way it ends, those that are left end with it, and a caller that it kept is of no use.
            let came = tokio::select! {
                biased;
                came = hooks::run(hook.as_ref(), async { hook.turn_ending(&turn).await }) => came,
                () = self.serve(&mut asks, FuturesUnordered::new(), true) => Err("its calls ended before it did".into()),
            };
            self.take_ended();
            match came {
                Ok(None) => {}
                Ok(Some(text)) if rounds_left > 0 => {
                    self.rounds.insert(i, used + 1);
                    self.guard.remark(plugin, "since your turn would end", &text);
                    back = true;
                }
                Ok(Some(text)) => {
                    let text = format!("The plugin {plugin} could not send the agent back again, its limit is reached: {text}");
                    self.log(|| Entry::Notice { text });
                }
                // Not worth another request, so only the record has it if no hook sends the agent back.
                Err(why) => {
                    let text = format!("The plugin {plugin} failed at the end of a turn, since {why}.");
                    self.log(|| Entry::Notice { text });
                }
            }
            if back {
                self.looked_at = None;
            }
            // After it is known what the hook said, or that would be lost if the time ends here.
            self.look_back().await;
        }
        self.tell_remarks();
        back
    }

    /// The number of tokens from which the conversation is summed up.
    pub fn limit(&self) -> u64 {
        self.options.compact_at.unwrap_or_else(|| compact::limit(self.model.window()))
    }

    /// About how many tokens the next request takes.
    pub fn size(&self) -> u64 {
        self.tokens + (self.messages[self.counted..].iter().map(bytes).sum::<usize>() / BYTES_PER_TOKEN) as u64
    }

    fn holds_large_results(&self) -> bool {
        let large = |r: &ToolResult| r.text.len() > LARGE || !r.images.is_empty();
        self.messages.iter().any(|m| matches!(m, Message::Results(all) if all.iter().any(large)))
    }

    fn holds_pictures(&self) -> bool {
        self.messages.iter().any(|m| matches!(m, Message::Results(all) if all.iter().any(|r| !r.images.is_empty())))
    }

    /// How many messages were answered. What came after them stays as it is when the conversation is summed up.
    fn answered(&self) -> Option<usize> {
        self.messages.iter().rposition(|m| matches!(m, Message::Assistant(_) | Message::Results(_))).map(|i| i + 1)
    }

    /// Sums up the conversation now, however short it is. `keep` is what the user wants the summary to hold above all, or
    /// empty. Unlike when room is needed, nothing is cut if no model can sum it up.
    pub async fn compact(&mut self, keep: &str) -> Compacting {
        self.close_open_calls();
        self.steer.begin();
        if self.answered().is_none_or(|n| n <= self.summed as usize) {
            return Compacting::Nothing;
        }
        self.tries = Tries::default();
        // A failure here says nothing about the time when room is needed.
        let before = (std::mem::take(&mut self.no_summary), self.next_try);
        let steer = self.steer.clone();
        let shorter = async {
            self.wait_for_store().await.ok()?;
            // The user asked for it.
            self.guard.shared().asker(true).asks(self.summed_up(None, keep)).await
        };
        let shorter = steer.unless_stopped(shorter).await;
        if let Some(Some(shorter)) = shorter {
            self.replace(shorter);
            self.settle_unless_stopped().await;
            return Compacting::Done;
        }
        (self.no_summary, self.next_try) = before;
        self.steer.begin();
        if shorter.is_none() { Compacting::Stopped } else { Compacting::Failed }
    }

    /// Whether a plugin wants the conversation summed up now, and there is something new to sum up.
    fn is_summary_wanted(&self) -> bool {
        if self.answered().is_none_or(|n| n <= self.summed as usize) {
            return false;
        }
        let next = Next { agent: &self.guard.who, messages: &self.messages };
        // One that panics wants nothing.
        let wants = |hook: &dyn Hooks| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook.sums_up(&next))).unwrap_or(false);
        self.guard.hooks().hooks.iter().fold(false, |any, (_, hook)| wants(hook.as_ref()) || any)
    }

    /// Replaces the conversation by a summary, the user's own words and what else must not get lost. Says whether it did.
    async fn sum_up(&mut self, rejected: Option<bool>) -> bool {
        let Some(shorter) = self.summed_up(rejected, "").await else { return false };
        self.replace(shorter);
        true
    }

    /// The conversation as it would be after summing up. `rejected` says that the service did not take it, and whether
    /// that was for its length. If no model can sum up, a note takes the place of the summary: at once for a conversation
    /// that is too long, else at the second try. `keep` is what the user wants kept above all, if they said so.
    async fn summed_up(&mut self, rejected: Option<bool>, keep: &str) -> Option<Shorter> {
        let old = self.answered()?;
        let (mut limit, size) = (self.limit(), self.size());
        // An earlier summary is no step, and nothing that the user said.
        let first = (self.summed as usize).min(old);
        let over = size > limit.saturating_add(limit / 10);
        let cuts = rejected.is_some() || over;
        let fits = self.model.window().is_none_or(|w| size.saturating_add(SUMMARY_TOKENS) <= w);
        let whole = !cuts && fits && self.is_cached();
        if rejected == Some(true) {
            // The model holds less than was thought, or than anyone said.
            limit = limit.min(size);
        }
        let gist = match self.summary(old, rejected, cuts, whole, keep).await {
            Some(summary) => Gist::Summary(summary),
            None if rejected == Some(true) || (rejected.is_none() && self.no_summary) => {
                Gist::Steps(compact::steps(&self.messages[first..old], Room::of(limit).steps))
            }
            None => {
                // A request that may have been rejected for something else puts nothing off.
                if rejected.is_none() {
                    self.no_summary = true;
                    // Once the conversation has grown clearly.
                    self.next_try = size + size / 10;
                }
                return None;
            }
        };
        let mut facts = self.facts.clone();
        facts.collect(&self.messages[first..old], self.guard.hidden());
        let mut messages = vec![Message::User(self.block(&gist, &facts, old, limit, None))];
        messages.extend_from_slice(&self.messages[old..]);
        let summary = matches!(gist, Gist::Summary(_));
        let (Gist::Summary(gist) | Gist::Steps(gist)) = gist;
        Some(Shorter { messages, facts, gist, summary })
    }

    /// What takes the place of the first messages, up to `old`, for a model with this limit. `most` is how many bytes its
    /// parts may take together, if the service found it too long before.
    fn block(&self, gist: &Gist, facts: &Facts, old: usize, limit: u64, most: Option<usize>) -> String {
        let room = Room::of(limit);
        let unanswered = self.messages[old..].iter().filter(|m| matches!(m, Message::User(_))).count();
        let words = &self.words[..self.words.len() - unanswered];
        let said = compact::in_short(words, room.words);
        let mut carried = vec![];
        for (plugin, hook) in &self.guard.hooks().hooks {
            // One that panics has nothing to bring along, but the summary goes on.
            let text = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook.carries(&self.guard.who)));
            let is_list = plugin == todo::NAME;
            let most = if is_list { room.tasks } else { CARRIED_BYTES };
            let text = text.ok().flatten().filter(|t| !t.trim().is_empty());
            carried.extend(text.map(|t| {
                let t = self.guard.hide(t);
                match is_list {
                    true => ("The task list".into(), todo::fit(t.trim(), most)),
                    false => (format!("From the plugin {plugin}"), shorten(t.trim(), most)),
                }
            }));
        }
        let history = match &self.keep {
            Some(k) => {
                let can_search = self.tools.iter().any(|t| t.spec().name == crate::tools::history::SEARCH);
                let how = if can_search { " HistorySearch finds what is not in here." } else { "" };
                format!("The whole conversation is saved with the session {}.{how}", k.saver.session())
            }
            None => "The rest of it is not saved.".into(),
        };
        let earlier = match gist {
            Gist::Summary(_) => String::new(),
            Gist::Steps(_) => shorten(&self.last_summary, room.summary),
        };
        let mut block = Block { said, carried, facts: facts.list(room.facts), gist: Cow::Borrowed(gist), earlier, history };
        if let Some(most) = most {
            block.within(most, words);
        }
        block.text()
    }

    /// Asks with a smaller and smaller block in the place of the one that stands for the conversation, since the service
    /// found that too long, and nothing was answered after it. Nothing changes unless it takes one: what is too long can
    /// also be the last message.
    async fn ask_smaller(&mut self, mut e: ModelError, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Reply, ModelError> {
        let Some(Message::User(block)) = self.messages.first() else { return Err(e) };
        let mut most = block.len() / 2;
        // After a restart, it is only known if a model wrote it.
        let gist = self.gist.clone().unwrap_or_else(|| match &self.last_summary {
            none if none.is_empty() => Gist::Steps("They are not known here any more.".into()),
            known => Gist::Summary(known.clone()),
        });
        while most >= compact::SMALLEST {
            let mut messages = vec![Message::User(self.block(&gist, &self.facts, 1, self.limit(), Some(most)))];
            messages.extend_from_slice(&self.messages[1..]);
            match self.ask(About::Shorter(&messages), heard).await {
                Err(again) if again.kind == ErrorKind::Rejected => e = again,
                Err(other) => return Err(other),
                Ok(reply) => {
                    let summary = matches!(gist, Gist::Summary(_));
                    let (Gist::Summary(text) | Gist::Steps(text)) = &gist;
                    // The facts and the summary stay whole for the next time.
                    self.replace(Shorter { messages, facts: self.facts.clone(), gist: text.clone(), summary });
                    self.count(&reply);
                    return Ok(reply);
                }
            }
            most /= 2;
        }
        Err(e)
    }

    /// Whether the service probably still has the conversation in its cache.
    fn is_cached(&self) -> bool {
        self.asked.is_some_and(|t| t.elapsed() < CACHED)
    }

    /// A copy of the first messages without what a summary can do without. `cuts` says that they have to get much shorter.
    fn lighter(&self, old: usize, rejected: Option<bool>, cuts: bool) -> Vec<Message> {
        let limit = self.limit();
        let mut talk = self.messages[..old].to_vec();
        match talk.split_last_mut() {
            // No reply followed these results, so they have not been read. What is cut from them now is never seen.
            Some((unread @ Message::Results(_), older)) if cuts => {
                compact::lighten(older, true);
                let most = usize::try_from(limit).unwrap_or(usize::MAX).saturating_mul(BYTES_PER_TOKEN);
                let before = older.iter().map(whole_bytes).sum();
                // At most two thirds of the limit, and a sixth stays for the instructions and the summary. A service
                // that rejected the request holds less than was thought.
                let room = match rejected {
                    Some(_) => 0,
                    None => (most / 6 * 5).saturating_sub(before).min(most / 3 * 2),
                };
                compact::fit(std::slice::from_mut(unread), room);
            }
            _ => compact::lighten(&mut talk, cuts),
        }
        talk
    }

    /// Asks the model for summaries, or the session's own, to sum up the first messages. `whole` says that the conversation
    /// can go to the session's model as it is. The service then reads nearly all of it from its cache, which costs far less
    /// than a shorter one that is new to it. `keep` is what the user wants kept above all.
    async fn summary(&mut self, old: usize, rejected: Option<bool>, cuts: bool, whole: bool, keep: &str) -> Option<String> {
        let with_wish = |text: &str| match keep.trim() {
            "" => text.to_string(),
            keep => format!("{text}\n\nThe user wants the summary to keep this above all: {keep}"),
        };
        let useful = |r: Reply| Some(r.text).filter(|t| r.stop == Stop::Done && !t.trim().is_empty());
        if let Some(by) = self.summaries.clone() {
            // Room for the instructions and the answer.
            let tokens = by.model.window().unwrap_or(self.limit()).clamp(8_192, 256_000) as usize;
            let messages = [Message::User(compact::transcript(&self.lighter(old, rejected, cuts), (tokens - 4_096) * BYTES_PER_TOKEN))];
            let system = with_wish(compact::HELPER);
            let request = Request { system: &system, tools: &[], messages: &messages, max_output: None };
            let (record, name) = (self.record.clone(), Some("summaries".into()));
            let mut attempt = 0;
            let mut each = |Try { result, took, heard, .. }: Try<'_>| {
                attempt += 1;
                let (model, about, request) = (by.model.name(), record::About::Summary, &request);
                record.asked(name.as_ref(), Asked { model, about, attempt, request, result, took, heard });
            };
            let (plan, mut tries) = (self.few_tries(), Tries::default());
            let saver = self.keep.as_ref().map(|k| k.saver.as_ref());
            let reply = retry::ask(saver, by.model.as_ref(), request, &plan, &mut tries, &mut |_: &str| {}, &mut each).await;
            let summary = reply.ok().and_then(useful);
            if summary.is_some() || !by.fall_back {
                return summary;
            }
        }
        if whole {
            let mut talk = self.messages[..old].to_vec();
            talk.push(Message::User(with_wish(compact::SUM_UP)));
            match self.ask(About::Summary(&talk), &mut |_| {}).await {
                // There was too little room after all, so a shorter one may do.
                Err(e) if e.kind == ErrorKind::Rejected => {}
                Ok(r) if r.stop == Stop::MaxTokens => {}
                r => return r.ok().and_then(useful),
            }
        }
        // On a copy, since the turn may be dropped before the summary is there.
        let mut talk = self.lighter(old, rejected, cuts);
        talk.push(Message::User(with_wish(compact::SUM_UP)));
        self.ask(About::Summary(&talk), &mut |_| {}).await.ok().and_then(useful)
    }

    /// A summary is not worth a long wait, since there is another way to go on.
    fn few_tries(&self) -> Retries {
        let mut plan = self.options.retries.clone();
        plan.waits.truncate(2);
        plan
    }

    fn replace(&mut self, Shorter { messages, facts, gist, summary }: Shorter) {
        if summary {
            self.last_summary = shorten(&gist, compact::KEPT_SUMMARY);
        }
        self.gist = Some(if summary { Gist::Summary(gist.clone()) } else { Gist::Steps(gist.clone()) });
        self.log(|| Entry::Compacted { summary: gist });
        (self.messages, self.facts) = (messages, facts);
        (self.tokens, self.counted) = (0, 0);
        self.asked = None;
        self.kept = (0, 0);
        self.summed = true;
        self.no_summary = false;
        if let Some(renew) = &self.renew {
            self.options.system = renew();
        }
        self.next_try = self.size() + self.size() / 10;
        if self.keep.is_some() {
            self.unsaved.push(Line::fresh(&self.messages));
        }
        self.save();
        self.tell(Event::Compacted { summary });
    }

    /// Asks the model, and asks again if the reply breaks off.
    async fn ask(
        &mut self,
        about: About<'_>,
        heard: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Reply, ModelError> {
        self.wait_for_store().await?;
        let side = matches!(about, About::Summary(_));
        let plan = if side { self.few_tries() } else { self.options.retries.clone() };
        let messages = match about {
            About::Talk => &self.messages,
            About::Shorter(m) | About::Summary(m) => m,
        };
        let seen = self.blind.then(|| compact::without_pictures(messages));
        let request = Request {
            system: &self.options.system,
            tools: &self.specs,
            messages: seen.as_deref().unwrap_or(messages),
            max_output: self.options.max_output,
        };
        let (model, record, name) = (self.model.clone(), self.record.clone(), self.name.clone());
        let events = self.options.events.clone().filter(|_| !side);
        let purpose = if side { record::About::Summary } else if self.is_helper { record::About::Helper } else { record::About::Talk };
        let mut attempt = 0;
        let mut each = |Try { result, took, heard, wait }: Try<'_>| {
            attempt += 1;
            let (model, about, request) = (model.name(), purpose, &request);
            record.asked(name.as_ref(), Asked { model, about, attempt, request, result, took, heard });
            if let (Some(l), Err(e), Some(wait)) = (&events, result, wait) {
                l.hear(&Event::Restarted { why: e.to_string(), wait });
            }
        };
        let since = Instant::now();
        let mut tries = std::mem::take(&mut self.tries);
        let saver = self.keep.as_ref().map(|k| k.saver.as_ref());
        let mut result = retry::ask(saver, model.as_ref(), request, &plan, &mut tries, &mut |t: &str| heard(t), &mut each).await;
        self.tries = tries;
        self.replies += 1;
        if let (false, Ok(r)) = (side, &mut result) {
            r.by = r.giver().cloned();
            self.keeps_given(r);
            self.guard.by.clone_from(&r.by);
            if self.name.is_none() {
                self.guard.shared().answers(r.by.clone());
            }
        }
        if let (About::Talk, Ok(r)) = (about, &result) {
            self.asked = Some(since);
            self.count(r);
        }
        result
    }

    /// Notes with a reply which instructions and tools the model had, and saves them when they are new.
    fn keeps_given(&mut self, r: &mut Reply) {
        let (Some(_), Some(by)) = (&self.keep, &mut r.by) else { return };
        let (system, tools) = (&self.options.system, &self.specs);
        let last = self.given.as_ref().filter(|g| g.system == *system && tools.starts_with(&g.tools));
        if last.is_none_or(|g| g.tools.len() < tools.len()) {
            let number = new_id();
            // Tools come one by one as they are loaded, and all others would be written again each time.
            let line = match last {
                Some(g) => Line::given(&number, Some(&g.number), None, &tools[g.tools.len()..]),
                None => Line::given(&number, None, Some(system), tools),
            };
            self.unsaved.push(line);
            self.given = Some(Given { number, system: system.clone(), tools: tools.clone() });
        }
        by.given = self.given.as_ref().map(|g| g.number.clone());
    }

    /// Takes over what the service counted for the conversation and this reply.
    fn count(&mut self, r: &Reply) {
        // Some services don't count.
        if r.usage.input > 0 {
            // The first count after a summary says how much is left with the system prompt and the tools.
            let first = self.summed && self.tokens == 0;
            (self.tokens, self.counted) = (r.usage.input + r.usage.output, self.messages.len());
            if first {
                self.next_try = self.tokens + self.tokens / 10;
            }
        }
    }

    /// The tool of this name, and whether it may run beside others.
    fn tool(&self, name: &str) -> Option<(Arc<dyn Tool>, bool)> {
        self.find(name).map(|t| (t.clone(), t.parallel()))
    }

    /// Records a refusal, and returns what the caller is told.
    fn refused(&mut self, call: ToolCall, Refused { kind, message }: Refused, inner: bool) -> String {
        let ToolCall { name, input, .. } = call;
        self.keep(|| Over {
            tool: name.clone(),
            input: input.clone(),
            output: message.clone(),
            error: true,
            ran: false,
            wrote: vec![],
            inner,
        });
        self.log(|| Entry::Refusal { name, input, why: kind.into(), message: message.clone() });
        message
    }

    /// Keeps a call for the hooks, if there are any.
    fn keep(&mut self, over: impl FnOnce() -> Over) {
        if !self.guard.hooks().hooks.is_empty() {
            self.over.push(over());
        }
    }

    /// Keeps the result of a call until the model gets it.
    fn give(&mut self, i: usize, r: ToolResult) {
        if self.keep.is_some() {
            self.unsaved.push(Line::done(i, &r));
        }
        self.open[i] = Open::Done(r);
    }

    /// Whether the turn was stopped. The user's answer to a question can bring a stop along, and nothing may start after it. With a
    /// sub-agent's question, it is the agent that waits for this one that is stopped. That one sees it while this yields, and drops
    /// this work.
    async fn is_stopped(&mut self) -> bool {
        if self.name.is_some() {
            tokio::task::yield_now().await;
        }
        self.steer.is_stopped()
    }

    /// Runs calls in order. Neighbours that only read run at the same time. What they gave stands in `open`, where it is
    /// safe if the turn is dropped.
    async fn run(&mut self, calls: Vec<ToolCall>) {
        let mut ready = Vec::new();
        for (i, call) in calls.into_iter().enumerate() {
            let parallel = self.tool(&call.name).is_some_and(|(_, parallel)| parallel);
            if !parallel {
                self.finish(&mut ready).await;
            }
            if self.ended_by.is_some() {
                return;
            }
            // The guard may ask a reviewer.
            if self.wait_for_store().await.is_err() {
                return;
            }
            if self.steer.has_now() {
                self.skipped = true;
                break;
            }
            if self.is_stopped().await {
                break;
            }
            let tool = self.tool(&call.name).map(|(t, _)| t);
            match clear(&mut self.guard, self.wraps, tool, &self.specs, &call, self.replies, None).await {
                Ok(c) => {
                    ready.push((i, call, c));
                    // The next one can wait for an answer for long, and the program can end meanwhile.
                    if parallel && self.guard.was_answered() {
                        self.save();
                    }
                }
                Err(e) => {
                    let id = call.id.clone();
                    let text = self.refused(call, e, false);
                    self.give(i, ToolResult { id, text, error: true, images: vec![], loaded: vec![] });
                    self.save();
                }
            }
            if !parallel {
                self.finish(&mut ready).await;
            }
        }
        self.finish(&mut ready).await;
    }

    /// Runs these calls to their end, with those that they make themselves, and then the hooks.
    async fn finish(&mut self, ready: &mut Vec<(usize, ToolCall, Cleared)>) {
        let at_work = FuturesUnordered::new();
        let (to, mut asks) = unbounded_channel::<Ask>();
        // A message can arrive while the guard decides, which may take long. What it allowed has not started then, and
        // waits like the calls after it. A yes for it is used up all the same.
        if !ready.is_empty() {
            self.skipped |= self.steer.has_now();
            // The same goes for a stop.
            if self.skipped || self.is_stopped().await {
                ready.clear();
            }
        }
        if self.keep.is_some() {
            self.unsaved.extend(ready.iter().map(|(i, ..)| Line::started(*i)));
        }
        self.save();
        // Until this is saved, they have not started. The turn can end meanwhile, or be stopped.
        if self.wait_for_store().await.is_err() || self.is_stopped().await {
            ready.clear();
        }
        // The same if one arrived meanwhile. That they start is saved already, so this is too.
        if !ready.is_empty() && self.steer.has_now() {
            self.skipped = true;
            for (i, call, _) in ready.drain(..) {
                self.give(i, ToolResult { id: call.id, text: SKIPPED.into(), error: true, images: vec![], loaded: vec![] });
            }
            self.save();
        }
        for (i, call, cleared) in ready.drain(..) {
            self.open[i] = Open::Started;
            at_work.push(self.work(Some(i), call, cleared.with_caller(Caller(to.clone())), None));
        }
        self.serve(&mut asks, at_work, false).await;
        self.look_back().await;
    }

    /// Runs these calls to their end, with those that they ask for. With `goes_on` it also waits for more when none is left, and so
    /// never ends by itself.
    async fn serve(&mut self, asks: &mut UnboundedReceiver<Ask>, mut at_work: FuturesUnordered<BoxFuture<'static, Ran>>, goes_on: bool) {
        // Calls that tools or hooks make. One whose tool can't run beside others waits until it is alone among them.
        let (mut waiting, mut inner, mut alone) = (VecDeque::<Ask>::new(), 0, false);
        // Those that may run, but whose decision is not saved yet.
        let mut cleared_ones = VecDeque::<(ToolCall, Cleared, oneshot::Sender<Answered>)>::new();
        let mut back: Option<BoxFuture<'static, Result<(), ModelError>>> = None;
        let no = |text: &str| Answered { text: text.into(), error: true, images: vec![], ran: false, in_plan_mode: false };
        loop {
            // New calls can come faster than `back` gets to its end, so this doesn't wait for that.
            if let (false, Some(keep)) = (self.may_start(), &self.keep) {
                self.behind = keep.saver.came_of(&mut self.unsaved).map_or(self.behind, Result::err);
            }
            if self.may_start() {
                // The answer to a question can bring a stop along, and nothing may start after it.
                let is_stopped = !cleared_ones.is_empty() && self.is_stopped().await;
                for (call, cleared, to) in cleared_ones.drain(..) {
                    if is_stopped || to.is_closed() {
                        inner -= 1;
                        let _ = to.send(no(STOPPED));
                    } else {
                        at_work.push(self.work(None, call, cleared, Some(to)));
                    }
                }
            }
            // None starts before all is saved.
            while let Some(ask) = self.may_start().then(|| waiting.pop_front()).flatten() {
                // As with the calls of a reply: those that have not started wait for what the message wants.
                if self.steer.has_now() {
                    let _ = ask.to.send(no(SKIPPED));
                    continue;
                }
                let parallel = self.tool(&ask.tool).is_some_and(|(_, parallel)| parallel);
                if inner > 0 && (alone || !parallel) {
                    waiting.push_front(ask);
                    break;
                }
                if ask.to.is_closed() {
                    continue;
                }
                let call = ToolCall { id: "inner".into(), name: ask.tool, input: ask.input };
                let (mut to, tool) = (ask.to, self.tool(&call.name).map(|(t, _)| t));
                // Calls at work go on meanwhile: one of them may have a question open, which this one's would wait for.
                let cleared = {
                    let clearing = clear(&mut self.guard, self.wraps, tool, &self.specs, &call, self.replies, ask.agreed.as_ref());
                    tokio::pin!(clearing);
                    loop {
                        tokio::select! {
                            cleared = &mut clearing => break Some(cleared),
                            // Nobody waits for it any more, so its question is taken back.
                            _ = to.closed() => break None,
                            Some(mut ran) = at_work.next() => {
                                ran.call.gave = ran.done.as_ref().map(Finished::gave);
                                self.ended.push(ran);
                            }
                        }
                    }
                };
                // The answer to a question can bring a stop along, and nothing may start after it.
                let is_stopped = self.is_stopped().await;
                match cleared {
                    // The stop or the message came while the guard decided. Who made the call hears which.
                    Some(Ok(_)) if is_stopped || self.steer.has_now() => {
                        let text = if is_stopped { STOPPED } else { SKIPPED };
                        let _ = to.send(no(text));
                    }
                    Some(Ok(cleared)) => {
                        (inner, alone) = (inner + 1, !parallel);
                        cleared_ones.push_back((call, cleared, to));
                    }
                    Some(Err(e)) => {
                        let in_plan_mode = e.kind == "plan mode";
                        let text = self.refused(call, e, true);
                        let _ = to.send(Answered { in_plan_mode, ..no(&text) });
                    }
                    None => {}
                }
                inner -= self.take_ended();
                self.save();
                if !cleared_ones.is_empty() {
                    break;
                }
            }
            if !cleared_ones.is_empty() && self.may_start() {
                continue;
            }
            let store = self.keep.as_ref().map(|k| k.saver.clone()).filter(|_| !(waiting.is_empty() && cleared_ones.is_empty() || self.may_start()));
            back = match (store, back) {
                (None, _) => None,
                // It goes on also if new calls come meanwhile, or its pause would never end.
                (Some(_), Some(goes)) => Some(goes),
                (Some(s), None) => Some(Box::pin(async move {
                    s.settled().await;
                    tokio::time::sleep(PAUSE).await;
                    s.ready().await
                })),
            };
            tokio::select! {
                Some(ask) = asks.recv() => waiting.push_back(ask),
                is_back = async { back.as_mut().expect("it is there").await }, if back.is_some() => {
                    back = None;
                    match is_back {
                        Ok(()) => {
                            self.settle().await;
                            if !self.may_start() {
                                self.save();
                            }
                        }
                        Err(e) => {
                            inner -= cleared_ones.len();
                            for to in waiting.drain(..).map(|a| a.to).chain(cleared_ones.drain(..).map(|c| c.2)) {
                                let _ = to.send(no(&e.message));
                            }
                        }
                    }
                }
                ran = at_work.next(), if !(goes_on && at_work.is_empty()) => {
                    let Some(ran) = ran else { break };
                    inner -= ran.at.is_none() as usize;
                    self.take(ran);
                    self.save();
                }
            }
        }
    }

    /// One call at work. An inner one stops when the tool that made it no longer waits for it.
    fn work(
        &self,
        at: Option<usize>,
        call: ToolCall,
        cleared: Cleared,
        mut to: Option<oneshot::Sender<Answered>>,
    ) -> BoxFuture<'static, Ran> {
        let (agent, record) = (self.name.clone(), self.record.clone());
        let call = AtWork { call: Some(call), since: Instant::now(), agent, record, gave: None };
        Box::pin(async move {
            let done = match &mut to {
                None => Some(cleared.run().await),
                Some(to) => tokio::select! {
                    done = cleared.run() => Some(done),
                    _ = to.closed() => None,
                },
            };
            Ran { at, call, done, to }
        })
    }

    /// Takes the calls that ended while another was decided. Says how many of them a tool had made.
    fn take_ended(&mut self) -> usize {
        let ended = std::mem::take(&mut self.ended);
        let inner = ended.iter().filter(|r| r.at.is_none()).count();
        ended.into_iter().for_each(|r| self.take(r));
        inner
    }

    /// Records what a call gave, and hands it to whoever made it.
    fn take(&mut self, Ran { at, mut call, done, to }: Ran) {
        // Dropping the call records that it was interrupted.
        let Some(done) = done else { return };
        let Some(ToolCall { id, name, input }) = call.call.take() else { return };
        let took_ms = ms(done.took);
        let out = self.guard.finished(if at.is_some() { done } else { done.unseen() });
        self.keep(|| Over {
            tool: name.clone(),
            input: input.clone(),
            output: out.text.clone(),
            error: out.error,
            ran: true,
            wrote: out.wrote.iter().map(|(p, _)| p.clone()).collect(),
            inner: at.is_none(),
        });
        self.log(|| Entry::Tool { name, input, output: out.text.clone(), error: out.error, took_ms });
        let mut loaded = vec![];
        for (name, _) in &out.loaded {
            let new = self.find(name).map(|t| t.spec().clone());
            if let Some(new) = new.filter(|s| self.specs.iter().all(|old| old.name != s.name)) {
                loaded.push(new.name.clone());
                self.specs.push(new);
            }
        }
        if let Some(i) = at {
            self.give(i, ToolResult { id, text: out.text, error: out.error, images: out.images, loaded });
        } else if let Some(to) = to {
            let _ = to.send(Answered { text: out.text, error: out.error, images: out.images, ran: true, in_plan_mode: false });
        }
    }

    /// Lets hooks look at the calls that are over. Their results are safe by now, also if the turn is dropped here.
    async fn look_back(&mut self) {
        if self.over.is_empty() {
            return;
        }
        self.settle().await;
        let over = std::mem::take(&mut self.over);
        let (plugins, who, project) = (self.guard.hooks(), self.guard.who.clone(), self.guard.project());
        let by = self.messages.iter().rev().find_map(|m| if let Message::Assistant(r) = m { r.by.clone() } else { None });
        for o in &over {
            let call = Called {
                agent: &who,
                tool: &o.tool,
                input: &o.input,
                project: &project,
                output: &o.output,
                error: o.error,
                ran: o.ran,
                wrote: &o.wrote,
                inner: o.inner,
                step: self.replies,
                by: by.as_ref(),
            };
            for (plugin, hook) in &plugins.hooks {
                let about = format!("about your {} call", o.tool);
                match hooks::run(hook.as_ref(), async { hook.after_call(&call).await }).await {
                    Ok(Then::GoOn) => {}
                    Ok(Then::Note(text)) => self.guard.remark(plugin, &about, &text),
                    Ok(Then::EndTurn(why)) => {
                        self.ended_by.get_or_insert_with(|| (plugin.clone(), why));
                    }
                    Err(why) => self.guard.remark(plugin, &about, &format!("Its work after the call failed, since {why}.")),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_of_the_context_count_as_too_long_also_if_they_name_the_reply() {
        assert!(says_too_long("This model's maximum context length is 8192 tokens. You asked for 9000 (1000 in the completion)."));
        assert!(says_too_long("input length and `max_tokens` exceed context limit: 188240 + 21333 > 200000"));
        assert!(says_too_long("prompt is too long: 210000 tokens > 200000 maximum"));
        assert!(!says_too_long("max_tokens: 32000 > 8192, which is the maximum allowed number of output tokens for m"));
        assert!(!says_too_long("max_tokens is too large: 32000. This model supports at most 8192 completion tokens."));
    }
}
