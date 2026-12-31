//! Decides whether a tool call runs, and keeps the history that the rule check works from.
//!
//! Order for each call: the user's own rules; those of plugins, which can only refuse; then reads and edits inside the
//! project go ahead; then a reviewer, or the user when no reviewer is set. The proven rule check in `misan-gate` has the
//! last word on every call.
//!
//! What this file fills in is not proven. It reports the files, limits and visible effects of a call, keys and passwords
//! of a known form, and web addresses that came from a tool's output. It can't tell that a call carries other private
//! data, or follows an instruction from a web page (A7 in spec/COVERAGE.md).

use crate::agent::shorten;
use crate::decisions::{self, Decider, Made, Noted, Outcome, PartOf, Passes};
use crate::effects;
use crate::local::LocalOnly;
use crate::schema;
use crate::secrets::{has_secret, unescaped, without_keys, LEFT_OUT};
use crate::model::{Asker, Giver, Message, ToolCall};
use crate::origin::{self, Foreign};
use crate::plugin::{hooks, Agreed, Caller, Incoming, Look as Seen, Say, Who};
use crate::record::{hide_each, ms, By, Counts, Decided, Entry, Recorder};
use crate::requests::{clean, Requests};
use crate::seen::{self, Seen as Kept};
use crate::settings::{display, fold, more_in, Decision, Hit, Paths, Settings, Subject, Taken};
use crate::tools::output::{is_of_connector, is_outside, names_connector, names_outside, Folder, Keeper};
use crate::steer::Sender;
use crate::store::millis;
use crate::talk::Talk;
use crate::tools::mcp_add::MCP_ADD;
use crate::tools::{kind_of, words, Access, Output, Plan, Tool};
use crate::wire::Wire;
use futures::future::BoxFuture;
use misan_gate::{Class, Monitor, Permit, Rule, XCall, XEffect, XFact, XFile, XOrigin, XTool};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::future::Future;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

/// Something the user has to decide. `input` is exactly what would run.
#[derive(Clone, Debug)]
pub struct Question {
    pub tool: String,
    pub input: Value,
    /// The effects that need the user's yes, if any are known.
    pub effects: Vec<XEffect>,
    pub why: Why,
    /// The files that would really be touched, with links followed.
    pub paths: Vec<PathBuf>,
    /// The call in plain words, if its arguments are hard to read.
    pub says: Option<String>,
    /// The session had text from the web, a connector or another place outside before, also only what the tools of a connector say
    /// about themselves. The call can be what that wanted.
    pub heard_others: bool,
    /// A yes holds beyond this one call, such as which service may see a folder. So only the user may give it, and no model for them.
    pub lasts: bool,
    /// `says` holds all of the call, so that its arguments need not be shown too.
    pub in_full: bool,
    /// The same as in a [`Case`], for a model that answers in the user's place.
    pub files: Vec<Written>,
    /// The same as in a [`Case`].
    pub declined: Vec<String>,
    /// Who asks, if more than one session can ask this user, such as a worker on their goal.
    pub by: Option<String>,
    /// The name of the sub-agent that asks. Nothing for the main agent, or before any works.
    pub agent: Option<Arc<str>>,
}

impl Question {
    /// About this call, with nothing else known of it.
    pub fn new(tool: &str, input: Value, why: Why) -> Question {
        let (tool, says) = (tool.into(), None);
        let (effects, paths, files, declined) = (vec![], vec![], vec![], vec![]);
        Question { tool, input, effects, why, paths, says, heard_others: false, lasts: false, in_full: false, files, declined, by: None, agent: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Why {
    /// One of the user's own rules says to ask.
    AskRule,
    /// No reviewer is set, so the user decides.
    NoReviewer,
    /// The reviewer blocked too many calls, so the user decides.
    ReviewerStuck,
    /// The rules ask for the user's yes to these effects.
    NeedsYes,
    /// The user declined this same call earlier.
    DeclinedBefore,
    /// The reviewer failed, or its answer was unclear, so the user decides.
    NoVerdict,
    /// The reviewer wants the user to decide. The first line of `says` is its reason.
    ReviewerAsks,
    /// The tool itself is a question to the user, such as whether to go on with a plan, or it changed since they agreed to
    /// it. Then `says` tells what changed.
    AlwaysAsks,
    /// The call ran, or an MCP tool was found, and a plugin has something against the text that came. `says` tells what. A
    /// yes lets the agent have it.
    TextByOthers,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Yes,
    /// A model said yes in the user's place, such as in auto mode, with its name. It lets this one call run and lifts no earlier no of
    /// the user. For a question that only the user can answer, it counts as if nobody were there.
    YesBy(String),
    No,
    /// No, with the user's reason or what to do instead.
    NoBecause(String),
    /// Nobody is there to answer.
    Nobody,
    /// The user was asked, but no answer came in time. The call does not run, as with [`Answer::Nobody`].
    Late,
}

/// A question whose answer the user picks from a list, or gives in their own words.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub question: String,
    pub options: Vec<Pick>,
    /// Who asks, as in [`Question::by`].
    #[serde(skip)]
    pub by: Option<String>,
    /// Claude Code calls it `multiSelect`, and so do models that know it.
    #[serde(default, alias = "multiSelect")]
    pub multi_select: bool,
    /// A short title. Not in the schema, but models that know Claude Code send one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// The work goes on without an answer, such as for an offer. Esc then only closes the question, and gives no answers. Only code
    /// can say so, not a model.
    #[serde(skip)]
    pub may_skip: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    pub label: String,
    #[serde(default)]
    pub description: String,
    /// What the user can look at to compare, such as a sketch or some code. Not in the schema, like `header`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// What the user types that nobody else may see, such as a password. It can't be printed or saved by accident, since it is neither
/// `Debug` nor `Serialize`.
pub struct Secret(String);

impl Secret {
    pub fn new(text: String) -> Secret {
        Secret(text)
    }
    /// The text itself. Hand it to the program that needs it, and to nothing else.
    pub fn reveal(&self) -> &str {
        &self.0
    }
}

/// Asks the user to type a password for a program. The program that shows this must not record what they type.
#[derive(Clone, Debug)]
pub struct SecretAsk {
    /// What the agent says it is for.
    pub what: String,
    /// What runs and waits for it, as it was sent.
    pub program: String,
    /// All that went to this shell since it was opened. Whoever wants to steal a password would have to start something for it here.
    pub sent: Vec<String>,
    /// Files that this may run and that agents of this session wrote, or may have written. A tool can add those that it finds itself.
    pub agent_wrote: Vec<PathBuf>,
    /// It can't be told whether the program shows what is typed.
    pub may_show: bool,
    /// The session had text from the web, a connector or another place outside before.
    pub heard_others: bool,
}

/// The way to the user.
pub trait Approver: Send + Sync {
    /// To end the turn with the answer, call [`Steer::stop`](crate::steer::Steer::stop) right before this returns, and await nothing in
    /// between. Then the answer still counts, and nothing starts after it. A stop from elsewhere can get ahead of the answer, which is
    /// lost then.
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer>;

    /// One answer for each question, in order. `None` when nobody is there.
    fn choose<'a>(&'a self, _questions: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }

    /// Lets the user type a password where nobody else can see it. `None` when they don't want to, or when nobody is there. Never
    /// for a model that judges, and never over a service that keeps messages.
    fn secret<'a>(&'a self, _ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async { None })
    }
}

/// Puts one question at a time to the user, also when several agents ask at once.
pub struct OneAtATime {
    to: Arc<dyn Approver>,
    busy: Arc<tokio::sync::Mutex<()>>,
    /// How many wait for their turn, and a call when one more does. An offer gives way to them.
    waiting: AtomicUsize,
    came: tokio::sync::Notify,
    /// The calls that the user declined last, each with when that was. Whoever waited with the same one meanwhile gets the same answer.
    declined: Mutex<VecDeque<(String, Instant, Answer)>>,
}

/// Something more important than the offer came, or the session ended, so the user did not decide.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PutOff;

/// How many of the last calls that were declined are kept for those that wait.
const DECLINED: usize = 20;

/// Offers the user something that no work waits for. See [`Registry::offers`](crate::plugin::Registry::offers).
#[derive(Clone)]
pub struct Offers(Weak<OneAtATime>);

impl Offers {
    pub(crate) fn of(user: &Arc<OneAtATime>) -> Offers {
        Offers(Arc::downgrade(user))
    }

    /// Asks once no other question is open. Gives what [`Approver::choose`] gives. As soon as anything else has to ask, or clicks on the
    /// screen, the offer is taken away again.
    pub async fn make(&self, offer: Choice) -> Result<Option<Vec<String>>, PutOff> {
        match self.0.upgrade() {
            Some(user) => user.offer(offer).await,
            None => Err(PutOff),
        }
    }
}

struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl OneAtATime {
    pub fn new(to: Arc<dyn Approver>) -> OneAtATime {
        OneAtATime { to, busy: Arc::default(), waiting: AtomicUsize::new(0), came: tokio::sync::Notify::new(), declined: Mutex::default() }
    }

    async fn turn(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let _waiting = Waiting(&self.waiting);
        self.came.notify_waiters();
        self.busy.clone().lock_owned().await
    }

    async fn offer(&self, offer: Choice) -> Result<Option<Vec<String>>, PutOff> {
        let _turn = self.busy.lock().await;
        let mut came = std::pin::pin!(self.came.notified());
        // From here on, none is missed.
        came.as_mut().enable();
        if self.waiting.load(Ordering::SeqCst) > 0 {
            return Err(PutOff);
        }
        let all = [offer];
        tokio::select! {
            biased;
            answer = self.to.choose(&all) => Ok(answer),
            () = came => Err(PutOff),
        }
    }

    /// Waits until no question is open, and keeps new ones back for as long as the result lives. Whatever can click on the
    /// screen needs this, or it could answer the questions itself.
    pub async fn quiet(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.turn().await
    }
}

impl Approver for OneAtATime {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            let since = Instant::now();
            let _turn = self.turn().await;
            let call = format!("{} {:?} {}", q.tool, q.why, in_order(&q.input));
            let declined = || self.declined.lock().unwrap_or_else(PoisonError::into_inner);
            let same = declined().iter().rev().find(|(c, at, _)| *c == call && *at >= since).map(|(.., answer)| answer.clone());
            if let Some(answer) = same {
                return answer;
            }
            let answer = self.to.ask(q).await;
            if matches!(answer, Answer::No | Answer::NoBecause(_)) {
                let mut all = declined();
                all.push_back((call, Instant::now(), answer.clone()));
                let over = all.len().saturating_sub(DECLINED);
                all.drain(..over);
            }
            answer
        })
    }
    fn choose<'a>(&'a self, questions: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async move {
            let _turn = self.turn().await;
            self.to.choose(questions).await
        })
    }
    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async move {
            // An offer gives way to this as to any question.
            let _turn = self.turn().await;
            self.to.secret(ask).await
        })
    }
}

/// What the main agent and its sub-agents have in common. A sub-agent has a history of its own, since it does not know
/// what the others read. But what the user declined for one of them is declined for all.
#[derive(Default)]
pub struct Shared {
    /// Only reading is allowed until the user agrees to a plan.
    pub plan_mode: AtomicBool,
    /// Counts the user's messages.
    turn: AtomicU64,
    /// git-ai was found. While it is missing, each commit looks for it again.
    git_ai: AtomicBool,
    /// Where long output goes.
    outputs: Folder,
    /// The session's id.
    session: String,
    /// What the connections to models know it by. A session that goes over another has the id of that one, but asks for itself.
    asks_as: Option<Arc<str>>,
    /// Where its requests to models are kept.
    requests: Option<Requests>,
    /// Where a reviewer that brings its own model is counted.
    counts: Option<Counts>,
    /// The switch for local models only. It never changes while the session runs.
    local: Option<LocalOnly>,
    /// Who hears of its web requests.
    wire: Option<Arc<dyn Wire>>,
    /// The share of the calls that a model allowed of which is kept what there was to see.
    sample: f64,
    /// Who gave the last reply of the main agent.
    answered: Mutex<Option<Giver>>,
    book: Mutex<Book>,
}

/// A call that the user declined or a reviewer blocked. The call itself is kept, not only its number, so that another
/// session or a later version of the harness still recognises it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RefusedCall {
    /// The name of the tool, or of its kind if it has several.
    tool: String,
    /// What makes the call the same one again.
    call: String,
    declined: bool,
    /// It was refused in another session, which can know things that a reviewer of this one must not see.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    elsewhere: bool,
}

/// What was refused in a session. Sessions can take over that of others, which only ever adds restrictions.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Refusals {
    calls: Vec<RefusedCall>,
    /// What they were about: the number of the call, the command or path, and whether it is a path.
    about: Vec<(usize, String, bool)>,
}

impl RefusedCall {
    fn number(&self) -> u64 {
        stamp(self.call.as_bytes())
    }

    fn fact(&self) -> XFact {
        let number = self.number();
        match self.declined {
            true => XFact::Declined { tool: kind_named(&self.tool), args: number, action: number },
            false => XFact::Blocked { action: number },
        }
    }
}

/// The tools whose kind depends on the call.
const KINDS: [(&str, XTool); 3] = [
    ("WorkflowAuthoringSkill", XTool::WorkflowAuthoringSkill),
    ("DatavizSkill", XTool::DatavizSkill),
    ("ClaudeApiSkill", XTool::ClaudeApiSkill),
];

fn kind_named(name: &str) -> XTool {
    KINDS.iter().find(|(n, _)| *n == name).map_or_else(|| kind_of(name), |(_, k)| *k)
}

/// One that is known already keeps what is known of it.
fn note_written(all: &mut Vec<(PathBuf, Option<u64>)>, path: PathBuf) {
    if !all.iter().any(|(p, _)| *p == path) {
        all.push((path, None));
    }
}

/// Whether a file holds commands for a shell, by its name or its first line.
fn is_script(path: &Path, text: &str) -> bool {
    let has = |e: &str| path.extension().is_some_and(|x| x.eq_ignore_ascii_case(e));
    ["sh", "bash", "zsh", "ps1", "bat", "cmd", "mk"].iter().any(|e| has(e))
        || path.file_name().is_some_and(|n| ["makefile", "gnumakefile", "justfile"].iter().any(|m| n.eq_ignore_ascii_case(m)))
        || text.lines().next().is_some_and(|l| l.starts_with("#!") && l.contains("sh"))
}

/// What a session knows besides its conversation, for going on with it later.
#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Known {
    pub plan_mode: bool,
    seen_hosts: BTreeSet<String>,
    own_hosts: BTreeSet<String>,
    written: Vec<(PathBuf, Option<u64>)>,
}

#[derive(Default)]
struct Book {
    user_messages: Vec<String>,
    /// What was declined or blocked, for every agent's history.
    refused: Vec<RefusedCall>,
    /// The turn in which the user last declined a call.
    declined: HashMap<u64, u64>,
    /// Calls that the user allowed after they had declined them.
    allowed_after: HashSet<u64>,
    /// What refused calls were about, to notice when another agent is asked to do the same.
    deeds: Vec<Deed>,
    /// Hosts that the text of others named before the agent did.
    seen_hosts: HashSet<String>,
    /// Files that agents wrote with their tools, the newest last. With the stamp of the content if an agent wrote all of it.
    written: Vec<(PathBuf, Option<u64>)>,
    /// Hosts that the agent named first. A result that repeats one doesn't make it foreign.
    own_hosts: HashSet<String>,
    /// What connectors and the web gave, to notice when it is saved to memory.
    foreign: Foreign,
    /// Whether there was any such text, however short.
    heard_others: bool,
    /// Whether text of a connector stands before the agent from the start, such as what its tools say about themselves.
    has_connectors: bool,
    /// What the user and the main agent said and did.
    talk: Talk,
    /// It is that of another session, and nothing is added.
    talk_is_over: bool,
    /// What the user said without a message, until it is saved.
    said: Vec<String>,
}

/// The command of a call, or a path in one of its spellings.
#[derive(PartialEq)]
struct Deed {
    number: u64,
    text: String,
    is_path: bool,
    /// The user declined the call, so a reviewer's yes does not let it be passed on.
    declined: bool,
}

impl Shared {
    pub(crate) fn of(session: String, outputs: Folder) -> Shared {
        Shared { asks_as: Some(session.as_str().into()), session, outputs, ..Shared::default() }
    }

    pub(crate) fn keeping(self, requests: Option<Requests>, counts: Counts) -> Shared {
        Shared { requests, counts: Some(counts), ..self }
    }

    /// Holds all that the session asks a model to this.
    pub(crate) fn only_local(self, local: Option<LocalOnly>) -> Shared {
        Shared { local, ..self }
    }

    pub(crate) fn answers(&self, by: Option<Giver>) {
        *self.answered.lock().unwrap_or_else(PoisonError::into_inner) = by;
    }

    pub(crate) fn answered_by(&self) -> Option<Giver> {
        self.answered.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(crate) fn heard_by(self, wire: Option<Arc<dyn Wire>>) -> Shared {
        Shared { wire, ..self }
    }

    pub(crate) fn sampling(self, sample: f64) -> Shared {
        Shared { sample, ..self }
    }

    pub(crate) fn local(&self) -> Option<&LocalOnly> {
        self.local.as_ref()
    }

    pub(crate) fn asking_as(self, id: String) -> Shared {
        Shared { asks_as: Some(id.into()), ..self }
    }

    /// How requests to a model are sent.
    pub(crate) fn asker(&self, urgent: bool) -> Asker {
        let (session, requests, counts, local) = (self.asks_as.clone(), self.requests.clone(), self.counts.clone(), self.local.clone());
        Asker { session, urgent, requests, counts, local, wire: self.wire.clone(), ..Asker::default() }
    }

    /// The id of the session.
    pub fn session(&self) -> &str {
        &self.session
    }

    pub(crate) fn user_messages(&self) -> Vec<String> {
        self.book().user_messages.clone()
    }

    pub(crate) fn known(&self) -> Known {
        let book = self.book();
        Known {
            plan_mode: self.plan_mode.load(Ordering::SeqCst),
            seen_hosts: book.seen_hosts.iter().cloned().collect(),
            own_hosts: book.own_hosts.iter().cloned().collect(),
            written: book.written.clone(),
        }
    }

    /// Goes on with what an earlier run of the session knew. Approvals are not part of it.
    pub(crate) fn restore(&self, user_messages: Vec<String>, known: Known, refusals: &Refusals) {
        self.plan_mode.store(known.plan_mode, Ordering::SeqCst);
        {
            let mut book = self.book();
            book.user_messages = user_messages;
            book.seen_hosts.extend(known.seen_hosts);
            book.own_hosts.extend(known.own_hosts);
            let before = std::mem::replace(&mut book.written, known.written);
            for (path, _) in before {
                note_written(&mut book.written, path);
            }
        }
        self.take_over(refusals, false);
    }

    /// Files that agents of other sessions wrote.
    pub(crate) fn knows_written(&self, files: &[PathBuf]) {
        let mut book = self.book();
        files.iter().for_each(|f| note_written(&mut book.written, f.clone()));
    }

    /// What was declined or blocked so far.
    pub fn refusals(&self) -> Refusals {
        let book = self.book();
        // The same call can be both blocked and declined, and the entry it points to says which this is.
        let place = |d: &Deed| book.refused.iter().position(|c| c.number() == d.number && c.declined == d.declined);
        let about = book.deeds.iter().filter_map(|d| Some((place(d)?, d.text.clone(), d.is_path))).collect();
        Refusals { calls: book.refused.clone(), about }
    }

    /// Counts what another session refused as refused here too. If the user declined a call there, this session asks
    /// them before it runs.
    pub fn adopt(&self, others: &Refusals) {
        self.take_over(others, true);
    }

    fn take_over(&self, others: &Refusals, elsewhere: bool) {
        let mut book = self.book();
        for c in &others.calls {
            if !book.refused.iter().any(|r| (&r.tool, &r.call, r.declined) == (&c.tool, &c.call, c.declined)) {
                book.refused.push(RefusedCall { elsewhere: elsewhere || c.elsewhere, ..c.clone() });
            }
        }
        for (at, text, is_path) in &others.about {
            let Some(call) = others.calls.get(*at) else { continue };
            let number = call.number();
            // Older versions pointed to the block of a call that the user declined too, so any no by the user counts.
            let declined = others.calls.iter().any(|c| c.declined && c.call == call.call);
            let deed = Deed { number, text: text.clone(), is_path: *is_path, declined };
            if !book.deeds.contains(&deed) {
                book.deeds.push(deed);
            }
        }
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn turn(&self) -> u64 {
        self.turn.load(Ordering::SeqCst)
    }
    /// Call this with each message the user sends.
    pub fn new_turn(&self, user_text: &str) {
        self.turn.fetch_add(1, Ordering::SeqCst);
        self.book().user_messages.push(user_text.into());
    }
    /// Call this if the user's message was taken out of the conversation again.
    pub fn take_back(&self, user_text: &str) {
        let mut book = self.book();
        if let Some(at) = book.user_messages.iter().rposition(|m| m == user_text) {
            book.user_messages.remove(at);
        }
        book.talk.take_back(user_text);
    }

    /// Call this with text by others that reaches an agent in another way than as a call's output.
    pub fn saw(&self, text: &str) {
        let mut book = self.book();
        for host in hosts(text, false) {
            if !book.own_hosts.contains(&host) {
                book.seen_hosts.insert(host);
            }
        }
    }

    /// Call this if there are tools of a connector.
    pub(crate) fn has_connectors(&self) {
        self.book().has_connectors = true;
    }

    /// Call this with what a tool gave whose output is the words of others.
    pub(crate) fn heard(&self, by: XOrigin, text: &str) {
        let mut book = self.book();
        book.heard_others = true;
        if !book.talk_is_over {
            book.talk.others = true;
        }
        book.foreign.add(by, text);
    }

    /// Whether this session had text from a connector, the web or another place outside before it.
    pub fn heard_others(&self) -> bool {
        self.book().heard_others
    }

    /// Keeps a message of the main agent's conversation.
    pub(crate) fn tell(&self, m: &Message) {
        let mut book = self.book();
        if !book.talk_is_over {
            book.talk.hear(0, SystemTime::now(), m);
        }
    }

    /// Goes on from what was said in an earlier run.
    pub(crate) fn told_before(&self, talk: Talk) {
        self.book().talk = talk;
    }

    /// The same for a session that goes over this talk. What it does itself is no part of it.
    pub(crate) fn goes_over(&self, talk: Talk) {
        let mut book = self.book();
        (book.talk, book.talk_is_over) = (talk, true);
    }

    /// The calls that the user declined and did not allow since, the newest last, for who judges in their place.
    fn declined_calls(&self) -> Vec<String> {
        let (book, turn) = (self.book(), self.turn());
        let mut seen = HashSet::new();
        let mut all: Vec<_> = book.refused.iter().rev().filter(|c| c.declined && !c.elsewhere).filter_map(|c| {
            let number = c.number();
            let new = !book.allowed_after.contains(&number) && seen.insert(number);
            let when = match book.declined.get(&number) {
                Some(t) if *t == turn => "after the user's newest message",
                Some(_) => "before the user's newest message",
                None => "earlier",
            };
            new.then(|| format!("Declined {when}: {}", shorten(&c.call, HISTORY_BYTES)))
        }).take(NOES).collect();
        all.reverse();
        all
    }

    /// What the user said in another way than with a message, such as why they declined a call.
    fn said(&self, text: String) {
        self.tell(&Message::User(text.clone()));
        let mut book = self.book();
        book.said.push(text.clone());
        book.user_messages.push(text);
    }

    /// What of that is not saved yet.
    pub(crate) fn take_said(&self) -> Vec<String> {
        std::mem::take(&mut self.book().said)
    }

    /// The refused deed that this text asks another agent for, if it names one word for word.
    fn refused_deed(&self, text: &str) -> Option<u64> {
        let text = without_keys(text.into()).replace('\\', "/");
        let folded = fold(&text);
        self.book().deeds.iter().find(|d| names(if d.is_path { &folded } else { &text }, d)).map(|d| d.number)
    }

    /// The files that agents wrote and that a command seems to run, itself or through one of them.
    fn would_run(&self, command: &str) -> Vec<Written> {
        let any = effects::runs_any(command);
        let mut names = HashSet::new();
        // For names with spaces, which are not one word.
        let mut texts = vec![command.to_lowercase()];
        // `lib/a.py` as well as the module `lib.a`.
        let mut note = |word: &str| {
            let name = word.rsplit(['/', '\\']).next().unwrap_or(word).to_lowercase();
            names.extend(name.rsplit('.').next().map(String::from));
            names.insert(name);
        };
        effects::files(command).iter().for_each(|w| note(w));
        let mut left = self.book().written.clone();
        let mut room = ALL_FILES_BYTES;
        let mut found = Vec::new();
        loop {
            let is_named = |(p, _): &(PathBuf, Option<u64>)| {
                let part = |o: Option<&std::ffi::OsStr>| o.is_some_and(|n| names.contains(&n.to_string_lossy().to_lowercase()));
                let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                let long = !name.chars().all(in_name) && texts.iter().any(|t| t.contains(&name));
                any || long || part(p.file_name()) || part(p.file_stem())
            };
            let Some(at) = left.iter().rposition(is_named) else { return found };
            let (path, known) = left.remove(at);
            let Some(bytes) = content(&path) else { continue };
            let whole = known == Some(stamp(&bytes));
            let text = String::from_utf8_lossy(&bytes);
            texts.push(text.to_lowercase());
            for word in text.split(|c| !in_name(c)) {
                let word = word.trim_matches('.').to_lowercase();
                names.extend(word.rsplit('.').next().map(String::from));
                names.insert(word);
            }
            let text = shorten(&text, FILE_BYTES.min(room));
            room = room.saturating_sub(text.len());
            found.push(Written { path, text, whole });
        }
    }

    /// Whether this text for another agent hands over something that was declined or blocked. Known keys in it must be
    /// hidden, as they are in what was refused.
    pub fn passes_on(&self, text: &str) -> bool {
        self.refused_deed(text).is_some()
    }
}

/// Whether a text names this command or path, not only something that begins or ends the same. A command of one plain
/// word, such as `make`, must stand in quotes or on a line of its own, or every text with that word would count. A path
/// that is not a full one must not be the end of another path.
fn names(text: &str, deed: &Deed) -> bool {
    let (deed, part) = (deed.text.as_str(), deed.is_path && Path::new(&deed.text).is_relative());
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let quote = |c: char| matches!(c, '`' | '"' | '\'');
    let plain = deed.chars().all(char::is_alphanumeric);
    text.match_indices(deed).any(|(at, _)| {
        let (before, after) = (&text[..at], &text[at + deed.len()..]);
        // A dot can end the sentence, and a slash the name of a folder.
        let goes_on = after.trim_start_matches(['.', '/']).starts_with(word);
        let alone = before.rsplit('\n').next().is_some_and(|l| l.trim().is_empty())
            && after.split('\n').next().is_some_and(|l| l.trim().is_empty());
        let longer = part && before.strip_suffix("./").unwrap_or(before).ends_with(['.', '/']);
        let quoted = before.ends_with(quote) && after.starts_with(quote);
        !before.ends_with(word) && !longer && !goes_on && (!plain || alone || quoted)
    })
}

/// A file that an agent wrote, or a part of it.
#[derive(Clone, Debug)]
pub struct Written {
    pub path: PathBuf,
    pub text: String,
    /// An agent wrote all of it. Otherwise it can hold text by others, which may be meant to talk the reviewer into something.
    pub whole: bool,
}

/// What a reviewer gets to see: the user's messages and the agent's calls, never what tools returned.
#[derive(Clone, Debug, Default)]
pub struct Case {
    /// Also what the user answered to a question by the agent. The question itself is among the calls.
    pub user_messages: Vec<String>,
    /// The newest calls, oldest first, with long texts cut. A sub-agent's begin with the call that started it.
    pub earlier_calls: Vec<(String, Value)>,
    pub tool: String,
    pub input: Value,
    /// What agents of this session wrote into files that a command names, that these name in turn, or that a test or
    /// build may run. These were not reviewed when they were written. What is left out of a long one is said in it.
    pub files: Vec<Written>,
    /// The folder in which files may be changed without a review.
    pub project: PathBuf,
    /// The files that would really be touched, with links followed.
    pub paths: Vec<PathBuf>,
    /// The known effects. The user has agreed to each of them, or there are none.
    pub effects: Vec<XEffect>,
    /// The call in plain words, if its arguments are hard to read.
    pub says: Option<String>,
    /// The newest calls that the user declined, oldest first, each with when that was.
    pub declined: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum Verdict {
    Allow,
    Block(String),
    /// The user should decide, with the reason. If nobody is there, the call does not run.
    Ask(String),
    /// The reviewer could not judge, with the reason. Counts as no verdict.
    Failed(String),
}

pub trait Reviewer: Send + Sync {
    /// `None` when no verdict could be reached. The user is asked then, and if nobody is there, the call does not run.
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>>;

    /// How many requests this case takes, for whoever limits the time.
    fn looks(&self, _case: &Case) -> u32 {
        1
    }

    /// The model that reviews, for the record. Nothing if there is none.
    fn model(&self) -> String {
        String::new()
    }
}

/// What is known of how one decision was made.
#[derive(Default)]
struct How {
    /// What models saw.
    saw: String,
    /// Who decided in the place of the one who was asked.
    by: Option<(Decider, String)>,
    /// What models said before someone else was asked: whether they passed it on, which one, and why.
    steps: Vec<(Outcome, String, Option<String>)>,
    /// A model that took too long. That only counts if nobody else answered after it.
    late: Option<String>,
}

tokio::task_local! {
    static HOW: Arc<Mutex<How>>;
}

/// Says that this decided instead of the user who was asked, or of the reviewer, with the name of the rule or model. It only goes into the
/// history of decisions ([`crate::decisions`]). Call it in the same task as [`Reviewer::review`] or [`Approver::ask`]: whoever answers in
/// the place of the user has to, or it counts as the word of a person.
pub fn decided_by(decider: Decider, who: &str) {
    let _ = HOW.try_with(|how| how.lock().unwrap_or_else(PoisonError::into_inner).by = Some((decider, who.into())));
}

/// Says that this model was asked before the user and left the call to them, such as since it takes it for dangerous, or that it had no
/// verdict if `why` is missing. That becomes a line of its own before that of the user. The same for a model that left it to another one. Call it in the
/// same task as [`Approver::ask`] or [`Reviewer::review`].
pub fn passed_on_by(model: &str, why: Option<&str>) {
    let outcome = if why.is_some() { Outcome::PassedOn } else { Outcome::NoVerdict };
    let _ = HOW.try_with(|how| how.lock().unwrap_or_else(PoisonError::into_inner).steps.push((outcome, model.into(), why.map(String::from))));
}

/// Like [`passed_on_by`] for a model that had no verdict, with the reason, such as that its service may not see the folder.
pub fn failed_by(model: &str, why: &str) {
    let _ = HOW.try_with(|how| how.lock().unwrap_or_else(PoisonError::into_inner).steps.push((Outcome::NoVerdict, model.into(), Some(why.into()))));
}

/// Does this, such as asking a reviewer in the place of the user, and also gives who decided there as [`decided_by`] told. That then doesn't count
/// for the question around it, since the user may still get to answer. What models saw and passed on does.
pub async fn who_decided<T>(decides: impl Future<Output = T>) -> (T, Option<(Decider, String)>) {
    let (done, how) = with_how(decides).await;
    if !how.saw.is_empty() {
        judge_saw(&how.saw);
    }
    let _ = HOW.try_with(|all| {
        let mut all = all.lock().unwrap_or_else(PoisonError::into_inner);
        all.steps.extend(how.steps);
        all.late = how.late.or(all.late.take());
    });
    (done, how.by)
}

/// Says that this model took too long to judge.
pub(crate) fn model_was_late(model: &str) {
    let _ = HOW.try_with(|how| how.lock().unwrap_or_else(PoisonError::into_inner).late = Some(model.into()));
}

/// A model is about to be asked about a call, and sees this. It goes into the record with the decision, without keys. Call this in the
/// same task as [`Reviewer::review`] or [`Approver::ask`]. Elsewhere, such as for a reviewer that has no effect, it does nothing.
pub fn judge_saw(text: &str) {
    let _ = HOW.try_with(|how| {
        let all = &mut how.lock().unwrap_or_else(PoisonError::into_inner).saw;
        if !all.is_empty() {
            all.push_str("\n\n[Then this was asked:]\n");
        }
        all.push_str(text);
    });
}

/// Does this, and also gives what is known of how.
async fn with_how<T>(decides: impl Future<Output = T>) -> (T, How) {
    let how = Arc::new(Mutex::new(How::default()));
    let done = HOW.scope(how.clone(), decides).await;
    let how = std::mem::take(&mut *how.lock().unwrap_or_else(PoisonError::into_inner));
    (done, how)
}

/// What the answer counts as. A yes by a model is none where only the user can say it, whichever way whoever stood before them told of the model.
fn by_the_user(q: &Question, answer: Answer, by: Option<(Decider, String)>) -> (Answer, Option<(Decider, String)>) {
    let answer = match (answer, &by) {
        (Answer::Yes, Some((Decider::Model, model))) => Answer::YesBy(model.clone()),
        (answer, _) => answer,
    };
    match answer {
        Answer::YesBy(_) if q.lasts || !matches!(q.why, Why::NeedsYes | Why::AlwaysAsks) => (Answer::Nobody, None),
        Answer::YesBy(model) => (Answer::YesBy(model.clone()), Some((Decider::Model, model))),
        answer => (answer, by),
    }
}

/// Who decided with this answer, and how, for the history.
fn answered(answer: &Answer, by: Option<(Decider, String)>) -> (Outcome, (Decider, String), Option<String>) {
    let user = |decider| (decider, "user".to_string());
    match answer {
        Answer::Yes => (Outcome::Allowed, by.unwrap_or_else(|| user(Decider::Person)), None),
        Answer::YesBy(model) => (Outcome::Allowed, by.unwrap_or_else(|| (Decider::Model, model.clone())), None),
        Answer::No => (Outcome::Refused, by.unwrap_or_else(|| user(Decider::Person)), None),
        Answer::NoBecause(why) => (Outcome::Refused, by.unwrap_or_else(|| user(Decider::Person)), Some(why.clone())),
        Answer::Nobody => (Outcome::Refused, by.unwrap_or_else(|| user(Decider::Nobody)), None),
        Answer::Late => (Outcome::Refused, by.unwrap_or_else(|| user(Decider::TimeLimit)), None),
    }
}

/// Why a call did not run. `message` is written for the model.
#[derive(Clone, Debug)]
pub struct Refused {
    pub kind: &'static str,
    pub message: String,
}

fn refused<T>(kind: &'static str, message: impl Into<String>) -> Result<T, Refused> {
    Err(Refused { kind, message: message.into() })
}

/// What a command does with files, as far as its text shows.
#[derive(Default)]
struct Look {
    /// What the rules for reading say, and about which file.
    reading: (Decision, Option<String>),
    /// It names a file that holds keys or passwords.
    opens: bool,
    /// It may send that file to another computer.
    sends_files: bool,
}

impl Look {
    /// The same for a command that can be read in two ways.
    fn and(self, other: Look) -> Look {
        let stricter = matches!((&self.reading.0, &other.reading.0), (_, Decision::Deny) | (Decision::Unset | Decision::Allow, Decision::Ask));
        Look {
            reading: if stricter { other.reading } else { self.reading },
            opens: self.opens || other.opens,
            sends_files: self.sends_files || other.sends_files,
        }
    }
}

/// Leave to run one tool once. Only the guard makes one.
///
/// ```compile_fail,E0451
/// use misan_harness::guard::Job;
/// fn change(job: Job) -> Job { Job { input: serde_json::json!({}), ..job } }
/// ```
/// ```compile_fail
/// fn twice(j: misan_harness::guard::Job) { drop(j); drop(j); }
/// ```
pub struct Job {
    permit: Permit,
    input: Value,
    plan: Plan,
    settings: Arc<Settings>,
    place: Place,
    caller: Option<Caller>,
    seen: Option<u64>,
    shared: Arc<Shared>,
    who: Who,
    approver: Arc<dyn Approver>,
}

/// The settings of the session, and those in force now, which differ while the agent is in a worktree. The worktree
/// tools change them together with their own state, and the guard reads them before each call. So the two agree even if
/// a turn is dropped while a tool still works.
#[derive(Clone)]
struct Place {
    session: Arc<Settings>,
    now: Arc<Mutex<Arc<Settings>>>,
}

impl Place {
    fn now(&self) -> MutexGuard<'_, Arc<Settings>> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Job {
    pub fn input(&self) -> &Value {
        &self.input
    }
    /// The stamp of the first of these files as the agent last saw all of it, if it did and it did not change until the
    /// call was allowed.
    pub fn seen(&self) -> Option<u64> {
        self.seen
    }
    /// The resolved files or folders that were checked. Tools use these, not the text the model wrote.
    pub fn paths(&self) -> &[PathBuf] {
        self.plan.access.paths()
    }
    /// The same with the names that the call used, which rules look at too. Empty for calls without files.
    pub fn named_paths(&self) -> &Paths {
        static NONE: std::sync::LazyLock<Paths> = std::sync::LazyLock::new(Paths::default);
        match &self.plan.access {
            Access::Read(p) | Access::Change(p) | Access::Within(p) => p,
            _ => &NONE,
        }
    }
    /// What the question said about this call in plain words.
    pub fn says(&self) -> Option<&str> {
        self.plan.says.as_deref()
    }
    /// The web address that this opens in another program, exactly as it was checked.
    pub(crate) fn opens(&self) -> Option<&str> {
        self.plan.opens.as_deref()
    }
    /// The text for another agent, exactly as it was checked.
    pub fn hands_over(&self) -> Option<&str> {
        self.plan.hands_over.as_deref()
    }
    pub fn settings(&self) -> &Settings {
        &self.settings
    }
    /// Where this tool can keep what is too long for the model.
    pub fn keeper(&self) -> Keeper {
        self.shared.outputs.keeper(&self.settings.env.hidden)
    }
    /// Whether a key or password stands in this text, by its form or since it is one of the environment.
    pub fn holds_key(&self, text: &str) -> bool {
        has_secret(text) || self.settings.env.hidden.hide(text.into()) != text
    }
    /// Lets the user type a password for a program that this tool runs. This adds what the harness knows itself: the files that
    /// agents wrote, and whether there was text by others. `None` if nobody typed one.
    pub fn secret(&self, mut ask: SecretAsk) -> BoxFuture<'static, Option<Secret>> {
        let wrote = self.shared.would_run(&format!("{}\n{}", ask.sent.join("\n"), ask.program));
        for w in wrote {
            if !ask.agent_wrote.contains(&w.path) {
                ask.agent_wrote.push(w.path);
            }
        }
        ask.heard_others = self.heard_others();
        for text in ask.sent.iter_mut().chain([&mut ask.what, &mut ask.program]) {
            *text = self.settings.env.hidden.hide(std::mem::take(text));
        }
        let user = self.approver.clone();
        Box::pin(async move { user.secret(&ask).await })
    }
    /// Whether the command of this call gets something from another computer, as far as its text shows, or reads a kept output of others.
    pub fn brings_text(&self) -> bool {
        brings_text(&self.plan)
    }
    pub(crate) fn outputs(&self) -> &Folder {
        &self.shared.outputs
    }
    pub(crate) fn shared(&self) -> &Shared {
        &self.shared
    }
    /// Whether this session had text from a connector, the web or another place outside before it.
    pub fn heard_others(&self) -> bool {
        self.shared.heard_others()
    }
    /// What the user and the main agent said and did so far. For a session that goes over a saved one, what was said there.
    pub fn talk(&self) -> Talk {
        self.shared.book().talk.clone()
    }
    /// The agent that made this call, and its session.
    pub fn sender(&self) -> Sender {
        Sender { agent: self.who.name.clone(), session: self.shared.session.clone() }
    }
    /// Lets this tool call others. `None` if it was itself called by a tool, or if no agent runs it.
    pub fn caller(&self) -> Option<Caller> {
        self.caller.clone()
    }
    pub fn shared_settings(&self) -> Arc<Settings> {
        self.settings.clone()
    }
    /// Moves the agent to another project folder from its next call on, or back to the session's own.
    pub(crate) fn move_to(&self, project: Option<&Path>) -> Result<(), String> {
        let session = &self.place.session;
        *self.place.now() = project.map_or(Ok(session.clone()), |p| session.moved(p).map(Arc::new))?;
        Ok(())
    }
}

/// A call that passed. Running it uses it up.
pub struct Cleared {
    tool: Arc<dyn Tool>,
    job: Job,
    /// For the plugins that look at what comes, if there are any.
    screens: Option<(Arc<Say>, Arc<dyn Approver>)>,
    /// The call as the history has it, and the larger work.
    call: String,
    part_of: PartOf,
}

/// Asks the user about a text by others if a plugin has something against it. Says for the model why it does not get the
/// text, if so. If they were asked, `decided` gets what the history says of it.
pub(crate) async fn hold_back(
    plugins: &Say,
    user: &dyn Approver,
    text: Incoming<'_>,
    paths: Vec<PathBuf>,
    hidden: &crate::env::Hidden,
    agent: Option<Arc<str>>,
    decided: impl FnOnce((Outcome, (Decider, String), Option<String>), Duration, &str),
) -> Option<String> {
    let says = hidden.hide(plugins.against(&text)?);
    let input = text.input.cloned().unwrap_or_else(|| serde_json::json!({}));
    let q = Question { paths, says: Some(says), heard_others: true, agent, ..Question::new(text.tool, input, Why::TextByOthers) };
    let since = Instant::now();
    let (answer, how) = with_how(user.ask(&q)).await;
    let (answer, by) = by_the_user(&q, answer, how.by);
    decided(answered(&answer, by), since.elapsed(), q.says.as_deref().unwrap_or_default());
    let no = match answer {
        Answer::Yes => return None,
        Answer::No => "The user said no to showing it.".into(),
        Answer::NoBecause(why) => format!("The user said no to showing it: {why}"),
        Answer::Nobody | Answer::YesBy(_) => "Showing it needs the user's yes, and nobody is there to answer.".to_string(),
        Answer::Late => "Showing it needs the user's yes, and no answer came in time.".to_string(),
    };
    Some(no)
}

/// Whether something may go to another computer or service with this call.
fn leaves(plan: &Plan) -> bool {
    match &plan.access {
        Access::Shell(_) => plan.commands().into_iter().any(effects::uses_network),
        Access::Web(_) => true,
        _ => plan.sends.is_some() && !plan.answers,
    }
}

/// Whether a command gives text by others, such as the page that curl gets.
fn brings_text(plan: &Plan) -> bool {
    plan.commands().into_iter().any(|c| names_outside(c) || effects::loads(c))
}

/// Tools that act outside the project, but whose text is not by others.
const OWN_TEXT: &[&str] = &["computer", "EnterWorktree", "ExitWorktree", "Workflow"];

impl Cleared {
    pub(crate) fn with_caller(mut self, caller: Caller) -> Cleared {
        self.job.caller = Some(caller);
        self
    }

    pub async fn run(self) -> Finished {
        let (kind, start) = (self.job.permit.tool(), Instant::now());
        let wrote = match &self.job.plan.access {
            // More of them are no scripts that it wrote.
            Access::Shell(c) => {
                let settings = &self.job.settings;
                // Also from the folders that it goes to.
                let from = settings.starts_from(&effects::goes_to(c), false).0;
                let home = std::env::home_dir().unwrap_or_default();
                let place = |f: &String| match f.strip_prefix("~/") {
                    Some(f) => vec![home.join(f)],
                    None => from.iter().take(4).map(|p| p.join(f)).collect(),
                };
                let changed = effects::changed_files(c).0;
                let clear = changed.iter().filter(|f| !f.contains(['*', '?', '$'])).take(MADE);
                clear.flat_map(place).map(|p| p.canonicalize().unwrap_or(p)).collect()
            }
            _ => vec![],
        };
        let outside = match &self.job.plan.access {
            Access::Read(p) => p.real().iter().any(|p| is_outside(p) || (self.tool.spec().name == "Grep" && self.job.shared.outputs.is_below(p))),
            Access::Shell(_) => {
                let plan = &self.job.plan;
                // A look at all that lies below a folder can go through what others said too.
                let goes_through = |c: &str| {
                    let from = self.job.settings.starts_from(&effects::goes_to(c), false).0;
                    let below = |p: &PathBuf| p.canonicalize().is_ok_and(|p| self.job.shared.outputs.is_below(&p));
                    let goes = from.iter().any(|b| b.as_path() != self.job.settings.project() && below(b));
                    goes || effects::files(c).iter().any(|f| from.iter().any(|b| below(&b.join(f))))
                };
                brings_text(plan) || plan.commands().into_iter().any(|c| (c.contains('*') || goes_deep(c)) && goes_through(c))
            }
            // It is not known what it read.
            Access::Within(_) => true,
            _ => false,
        } && !self.job.plan.own_text;
        let reaches_out = match &self.job.plan.access {
            Access::Web(_) => true,
            Access::Outside => !self.job.plan.own_text && !OWN_TEXT.contains(&self.tool.spec().name.as_str()),
            _ => false,
        };
        let comes = match &self.job.plan.access {
            Access::Web(_) | Access::Outside => reaches_out,
            _ => outside,
        };
        let screens = self.screens.map(|(plugins, user)| {
            let job = &self.job;
            (plugins, user, job.input.clone(), job.plan.access.paths().to_vec(), job.settings.env.hidden.clone(), job.who.name.clone())
        });
        let of_connector = outside
            && match &self.job.plan.access {
                Access::Read(p) => p.real().iter().any(|p| is_of_connector(p) || (self.job.shared.outputs.is_below(p) && self.job.shared.outputs.has_connector())),
                Access::Shell(c) => names_connector(c, &self.job.shared.outputs),
                _ => false,
            };
        let by_file = outside.then_some(if of_connector { XOrigin::Connector } else { XOrigin::Observed });
        // By name, which no plugin's tool can take. A tool says itself what kind it is.
        let asks = self.tool.spec().name == "AskUserQuestion";
        let by_name = origin::of_tool(&self.tool.spec().name);
        // Such as a tool of a plugin. The mark shows it in a saved session too, where the name says nothing.
        let mut marked = by_file.or((reaches_out && by_name.is_none()).then_some(XOrigin::Observed));
        let mut by = by_name.or(marked);
        let mut output = self.tool.run(self.job).await;
        if by.is_none() && output.by_others {
            (marked, by) = (Some(XOrigin::Observed), Some(XOrigin::Observed));
        }
        let screens = screens.filter(|_| comes || output.by_others);
        if let Some(by) = marked {
            output.text = format!("{}\n{}", origin::mark(by), output.text);
        }
        output.user_said = output.user_said.filter(|_| asks);
        let mut decided = None;
        let took = start.elapsed();
        if let Some((plugins, user, input, paths, hidden, agent)) = screens {
            // First, since a plugin can show the user a part of the text that begins or ends inside a key.
            output.text = hidden.hide(output.text);
            let name = self.tool.spec().name.as_str();
            let text = Incoming { tool: name, input: Some(&input), text: &output.text };
            let note = |(outcome, by, why), took, says: &str| {
                let asked = Some(format!("{:?}", Why::TextByOthers));
                let hide = |t| clean(t, std::slice::from_ref(&hidden));
                let mut made = made(&hide, (name, &input, self.call), outcome, by, (why, asked), took);
                made.says = Some(shorten(&hide(says.into()), SAID_BYTES));
                self.part_of.mark(&mut made, &hide);
                decided = Some(made);
            };
            if let Some(no) = hold_back(&plugins, user.as_ref(), text, paths, &hidden, agent, note).await {
                output.text = format!(
                    "This {name} call ran, but its result was held back, since a plugin found something in it that may be meant to \
                     steer you. {no} Don't make the call again or get the text another way. Go on without it, or tell the user \
                     what is missing."
                );
                // The model saw none of it.
                (output.images, output.read) = (vec![], vec![]);
                output.error = true;
                // What is left is not by others.
                by = None;
                // The number stood in the text, and nothing else would name a task that never ends.
                for id in &output.started {
                    output.text += &format!(" It still runs in the background as task {id}. Stop it if it is not needed.");
                }
            }
        }
        Finished { kind, output, seen: true, by, made: wrote, decided, took }
    }
}

pub struct Finished {
    kind: XTool,
    output: Output,
    /// The model gets the output.
    seen: bool,
    /// Whose words the output is, if others wrote it.
    by: Option<XOrigin>,
    /// What a command seems to have written, for whoever judges one that runs it.
    made: Vec<PathBuf>,
    /// What the user said to showing it, if they were asked.
    decided: Option<Made>,
    pub took: Duration,
}

impl Finished {
    /// What the call gave, and whether that is an error.
    pub(crate) fn gave(&self) -> (String, bool) {
        (self.output.text.clone(), self.output.error)
    }

    /// For a call whose output only another tool gets: the model knows no file, schema or skill that is in it.
    pub(crate) fn unseen(mut self) -> Finished {
        self.output.read.clear();
        self.output.loaded.clear();
        self.seen = false;
        self
    }
}

pub struct Guard {
    monitor: Monitor,
    place: Place,
    /// Those that were in force when the last call came.
    settings: Arc<Settings>,
    approver: Arc<dyn Approver>,
    reviewer: Option<Arc<dyn Reviewer>>,
    shared: Arc<Shared>,
    plugins: Arc<Say>,
    /// Where decisions go.
    pub(crate) record: Arc<Recorder>,
    /// The agent that this guard is for.
    pub(crate) who: Who,
    /// Who gave its last reply.
    pub(crate) by: Option<Giver>,
    /// What hooks have to tell the model, until the agent takes it.
    pub(crate) remarks: Vec<String>,
    /// What was decided, for the history, until the agent takes it to be saved. Nothing if there is nowhere to save it. This is only
    /// written here and never read for a decision.
    pub(crate) decided: Option<Vec<Made>>,
    /// The larger work of the session, for the history.
    pub(crate) part_of: PartOf,
    /// The earlier yes of the user that stands in for a rule of theirs for this call.
    before: Option<String>,
    /// Which rule it was that refused this call, if its name says more than the kind of the refusal.
    rule: Option<String>,
    /// The number of the call that is being decided, once it is known.
    number: Option<u64>,
    /// How many of the shared refusals are in this history.
    told: usize,
    files: HashMap<PathBuf, (u64, Option<u64>)>,
    /// Tools that ToolSearch loaded.
    loaded: HashSet<String>,
    /// The call that this agent works for.
    task: Option<(String, Value)>,
    /// The newest calls, for a reviewer.
    history: VecDeque<(String, Value)>,
    blocks_in_a_row: u32,
    blocks: u32,
}

/// Who decided about a call: the reviewer, with the name of its model, or the user, with why they were asked.
enum Judge {
    Reviewer(String),
    User(Why),
    /// This model, in the place of the user.
    ForUser(Why, String),
}

const BLOCKS_IN_A_ROW: u32 = 3;
const BLOCKS_IN_ALL: u32 = 20;
/// How many earlier calls a reviewer sees, and how many bytes of each text in them.
const HISTORY: usize = 100;
/// Calls that the user declined, for the reviewer.
const NOES: usize = 20;
const HISTORY_BYTES: usize = 1000;
/// The same for commands, which can hold a whole script.
const COMMAND_BYTES: usize = 10_000;
/// How many bytes of the reviewer's reason the user sees.
const REASON_BYTES: usize = 600;
/// How many bytes of one file that a command would run a reviewer sees, and of all of them.
const FILE_BYTES: usize = 30_000;
const ALL_FILES_BYTES: usize = 60_000;

/// A number that changes when a file's content does.
pub fn stamp(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// A call's number as the record and the history have it.
fn hex(number: u64) -> String {
    format!("{number:016x}")
}

/// Bytes that the history keeps of a call's arguments at most, of a reason, and of a tool's name, which a model can make up.
const NOTED_BYTES: (usize, usize, usize) = (100_000, 10_000, 200);
/// And of what a question said. The scripts that agents offer have up to 16,000.
const SAID_BYTES: usize = 30_000;

/// A line for the history, without keys. They go first, since a cut could leave a half of one. `hide` also takes the halves that an earlier
/// cut left, such as that in the reason of a model.
fn made(
    hide: &dyn Fn(String) -> String,
    (tool, input, call): (&str, &Value, String),
    decided: Outcome,
    (decider, who): (Decider, String),
    (why, asked): (Option<String>, Option<String>),
    took: Duration,
) -> Made {
    fn is_deep(v: &Value, left: u32) -> bool {
        left == 0 || match v {
            Value::Array(a) => a.iter().any(|v| is_deep(v, left - 1)),
            Value::Object(o) => o.values().any(|v| is_deep(v, left - 1)),
            _ => false,
        }
    }
    let mut input = input.clone();
    hide_each(&mut input, hide, false);
    let mut input = shortened(&input);
    let text = input.to_string();
    // Few of many short texts are kept too, and what is too deep for JSON to be read again is a text.
    if text.len() > NOTED_BYTES.0 || is_deep(&input, 100) {
        input = shorten(&text, NOTED_BYTES.0).into();
    }
    let short = |t: String, most| shorten(&hide(t), most);
    Made {
        at: millis(SystemTime::now()),
        call,
        tool: short(tool.into(), NOTED_BYTES.2),
        input,
        decided,
        decider,
        who: short(who, NOTED_BYTES.2),
        why: why.map(|w| short(w, NOTED_BYTES.1)),
        asked,
        took_ms: took.as_millis() as i64,
        part_of: None,
        says: None,
        asked_by: None,
        seen: None,
    }
}

/// The same for what was decided where no guard is.
pub(crate) fn decided_outside(what: &str, input: &Value, decided: Outcome, by: (Decider, String), why: Option<String>) -> Made {
    made(&without_keys, (what, input, String::new()), decided, by, (why, None), Duration::ZERO)
}

/// A call that needs no question passes by this rule, or by an earlier yes of the user to just this.
fn unasked(plan: &Plan, rule: &'static str) -> Passes {
    plan.agreed.clone().map_or(Passes::Rule(rule), Passes::Before)
}

/// The same arguments with long texts cut.
fn shortened(v: &Value) -> Value {
    match v {
        Value::String(s) => shorten(s, HISTORY_BYTES).into(),
        Value::Object(m) => {
            let one = |(k, v): (&String, &Value)| match v {
                Value::String(s) if k == "command" => (k.clone(), shorten(s, COMMAND_BYTES).into()),
                v => (k.clone(), shortened(v)),
            };
            m.iter().map(one).collect::<serde_json::Map<_, _>>().into()
        }
        Value::Array(a) => a.iter().map(shortened).collect(),
        v => v.clone(),
    }
}

/// The text of a call's arguments, whatever order the model gave them in.
pub(crate) fn in_order(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut all: Vec<_> = m.iter().map(|(k, v)| format!("{}:{}", Value::from(k.as_str()), in_order(v))).collect();
            all.sort();
            format!("{{{}}}", all.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(in_order).collect::<Vec<_>>().join(",")),
        v => v.to_string(),
    }
}

impl Guard {
    pub fn new(settings: Settings, approver: Arc<dyn Approver>) -> Guard {
        Guard::with(Arc::new(settings), approver, None, Arc::default())
    }

    /// A guard for an agent that belongs to the same session as others.
    pub fn with(
        settings: Arc<Settings>,
        approver: Arc<dyn Approver>,
        reviewer: Option<Arc<dyn Reviewer>>,
        shared: Arc<Shared>,
    ) -> Guard {
        Guard {
            monitor: Monitor::new(),
            place: Place { session: settings.clone(), now: Arc::new(Mutex::new(settings.clone())) },
            settings,
            approver,
            reviewer,
            shared,
            plugins: Arc::default(),
            record: Arc::new(Recorder::off()),
            who: Who { id: AGENTS.fetch_add(1, Ordering::Relaxed), name: None },
            by: None,
            remarks: vec![],
            decided: None,
            part_of: PartOf::default(),
            before: None,
            rule: None,
            number: None,
            told: 0,
            files: HashMap::new(),
            loaded: HashSet::new(),
            task: None,
            history: VecDeque::new(),
            blocks_in_a_row: 0,
            blocks: 0,
        }
    }

    pub(crate) fn plugins(mut self, say: Arc<Say>) -> Guard {
        self.plugins = say;
        self
    }

    pub(crate) fn hidden(&self) -> &crate::env::Hidden {
        &self.settings.env.hidden
    }

    /// The text with the names of known keys in place of their values.
    pub(crate) fn hide(&self, text: String) -> String {
        self.settings.env.hidden.hide(text)
    }

    /// The same, and also without keys that only have the form of one, as in saved files.
    fn hide_all(&self, text: String) -> String {
        without_keys(self.hide(text))
    }

    pub(crate) fn hooks(&self) -> Arc<Say> {
        self.plugins.clone()
    }

    /// The folder that the agent works in now.
    pub(crate) fn project(&self) -> PathBuf {
        self.place.now().project().into()
    }

    /// Lets the agent change what it wrote about itself without asking each time. Call this before anything was refused, since
    /// a later no of the user counts more.
    pub(crate) fn may_shape_itself(&mut self) {
        self.monitor.record(XFact::SelfShapingAllowed);
    }

    /// Counts tools as loaded that were loaded in an earlier run of the session.
    pub(crate) fn loaded_before(&mut self, name: &str, tool: XTool) {
        self.monitor.record(XFact::Loaded { tool });
        self.loaded.insert(name.into());
    }

    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Keeps what a plugin has to tell the model.
    pub(crate) fn remark(&mut self, plugin: &str, about: &str, text: &str) {
        self.remarks.push(format!("From the plugin {plugin}, {about}:\n{}", shorten(text.trim(), REMARK_BYTES)));
    }

    /// Lets hooks do what has to come before this call. Says whether there were any, or why the call must not run.
    async fn before_run(&mut self, call: &ToolCall, plan: &Plan, effects: &[XEffect]) -> Result<bool, Refused> {
        let (plugins, who, by, settings) = (self.plugins.clone(), self.who.clone(), self.by.clone(), self.settings.clone());
        let (tool, input, project) = (call.name.as_str(), &call.input, settings.project());
        let seen = Seen { agent: &who, tool, input, access: &plan.access, effects, project, leaves: leaves(plan), by: by.as_ref() };
        for (plugin, hook) in &plugins.hooks {
            let why = match hooks::run(hook.as_ref(), async { hook.before_run(&seen).await }).await {
                Ok(Ok(())) => continue,
                Ok(Err(why)) => why,
                Err(why) if hook.required() => format!("its work before the call failed, since {why}"),
                Err(why) => {
                    let text = format!("Its work before the call failed, since {why}. The call was not stopped for that.");
                    self.remark(plugin, &format!("about your {tool} call"), &text);
                    continue;
                }
            };
            self.rule = Some(format!("plugin {plugin}"));
            return refused("plugin", by_plugin(plugin, tool, &why));
        }
        Ok(!plugins.hooks.is_empty())
    }

    /// The first plugin that has something against this call, and what.
    fn plugin_refuses(&self, tool: &str, input: &Value, plan: &Plan, effects: &[XEffect]) -> Option<(&str, String)> {
        let (agent, project) = (&self.who, self.settings.project());
        let look = Seen { agent, tool, input, access: &plan.access, effects, project, leaves: leaves(plan), by: self.by.as_ref() };
        self.plugins.rules.iter().find_map(|(plugin, rule)| Some((plugin.as_str(), rule(&look)?)))
    }

    /// Why plugins want the user to be asked about this call.
    fn plugins_ask(&self, tool: &str, input: &Value, plan: &Plan, effects: &[XEffect]) -> Vec<crate::plugin::Asked> {
        let (agent, project) = (&self.who, self.settings.project());
        let look = Seen { agent, tool, input, access: &plan.access, effects, project, leaves: leaves(plan), by: self.by.as_ref() };
        self.plugins.asks.iter().filter_map(|asks| asks(&look)).collect()
    }

    pub fn set_reviewer(&mut self, r: Arc<dyn Reviewer>) {
        self.reviewer = Some(r);
    }

    /// Lets a reviewer see the call that this agent works for.
    pub fn works_for(&mut self, tool: &str, input: &Value) {
        self.task = Some((tool.into(), input.clone()));
    }

    /// Call this with each message the user sends.
    pub fn new_turn(&mut self, user_text: &str) {
        self.shared.new_turn(user_text);
        // The user may have changed what is allowed.
        self.blocks_in_a_row = 0;
    }

    /// Call this if the user's message was taken out of the conversation again.
    pub fn take_back(&mut self, user_text: &str) {
        self.shared.take_back(user_text);
    }

    fn file_number(&mut self, path: &Path) -> u64 {
        let next = self.files.len() as u64;
        self.files.entry(path.to_path_buf()).or_insert((next, None)).0
    }

    /// Why a change must not be made as it is: the model saw the name of a key where a file has the key itself, so that
    /// name would take the key's place, or would be looked for in vain. A file can hold such a text of its own.
    fn masked(&self, plan: &Plan) -> Option<String> {
        let (Access::Change(p), Some(new)) = (&plan.access, &plan.writes) else { return None };
        let old = plan.replaces.as_deref();
        let mut marks = self.settings.env.hidden.marks();
        marks.push(LEFT_OUT.into());
        marks.retain(|m| new.contains(m) || old.is_some_and(|o| o.contains(m)));
        if marks.is_empty() {
            return None;
        }
        let file = p.real().first().and_then(|p| content(p)).unwrap_or_default();
        let file = String::from_utf8_lossy(&file);
        marks.iter().find_map(|m| {
            if old.is_some_and(|o| o.contains(m) && !file.contains(m)) {
                Some(format!(
                    "{m} stands for a key that is hidden from you. The file has the key itself there, so this old_string can't \
                     match. Change only the other parts, with text around the key, or ask the user."
                ))
            } else if new.matches(m).count() > old.unwrap_or(&file).matches(m).count() {
                Some(format!(
                    "{m} stands for a key that is hidden from you, and this would put that text in place of the key, so it \
                     did not run. Change only the other parts of the file with Edit, or ask the user."
                ))
            } else {
                None
            }
        })
    }

    /// The same deed always gets the same number. For a command that is its text, however the call describes it. A script
    /// that is read from a file counts by what it says now. Keys are hidden first, as they are in saved refusals, since
    /// a call must be the same one after a restart.
    fn call_text(&self, tool: &str, input: &Value, plan: &Plan) -> String {
        self.hide_all(match &plan.access {
            Access::Shell(c) => format!("$ {}", c.trim()),
            // Whatever name the agent gives the server.
            Access::Web(url) if tool == MCP_ADD => format!("{tool} {url}"),
            _ => format!("{tool} {} {}", in_order(input), plan.hands_over.as_deref().unwrap_or("")),
        })
    }

    fn call_number(&self, tool: &str, input: &Value, plan: &Plan) -> u64 {
        stamp(self.call_text(tool, input, plan).as_bytes())
    }

    /// Takes over what was declined or blocked for the other agents.
    fn catch_up(&mut self) {
        let shared = self.shared.clone();
        let mut book = shared.book();
        let Book { refused, deeds, .. } = &mut *book;
        for f in &mut refused[self.told..] {
            // It may come from a run or a session that did not know a key that this one knows.
            let clean = self.hide_all(f.call.clone());
            if clean != f.call {
                let was = f.number();
                f.call = clean;
                for d in deeds.iter_mut().filter(|d| d.number == was) {
                    (d.number, d.text) = (f.number(), self.hide_all(std::mem::take(&mut d.text)));
                }
            }
            self.monitor.record(f.fact());
        }
        self.told = book.refused.len();
    }

    /// What a call is about, in each spelling. Shorter ones would turn up in too many texts.
    fn deeds(&self, number: u64, plan: &Plan, declined: bool) -> Vec<Deed> {
        let (texts, is_path) = match &plan.access {
            Access::Shell(c) => {
                let line = plan.typed.as_ref().map(|t| t.line.trim().to_string());
                (std::iter::once(c.trim().into()).chain(line).collect(), false)
            }
            Access::Read(p) | Access::Change(p) => (p.spellings(self.settings.project()), true),
            _ => return vec![],
        };
        // Keys are hidden here as in `call_text`.
        let plain = |t: String| self.hide_all(t).replace('\\', "/");
        let texts = texts.into_iter().map(|t| if is_path { fold(&plain(t)) } else { plain(t) });
        texts.filter(|t| t.len() >= 4).map(|text| Deed { number, text, is_path, declined }).collect()
    }

    /// Lets other agents be told of this command or these files again, also if another call about them was refused.
    /// The latest word of the user counts, so their yes lifts every such refusal. A yes by anyone else leaves what the
    /// user declined.
    fn agreed(&self, number: u64, plan: &Plan, by_user: bool) {
        let now = self.deeds(number, plan, false);
        let same = |d: &Deed| now.iter().any(|n| n.is_path == d.is_path && n.text == d.text);
        let mut book = self.shared.book();
        book.deeds.retain(|d| (d.declined && !by_user) || (d.number != number && !same(d)));
        if by_user && book.refused.iter().any(|c| c.declined && c.number() == number) {
            book.allowed_after.insert(number);
        }
    }

    /// Records a refusal for every agent of the session.
    fn refuse(&mut self, tools: &[&str], declined: bool, call: &ToolCall, plan: &Plan) {
        let text = self.call_text(&call.name, &call.input, plan);
        let number = stamp(text.as_bytes());
        {
            let mut book = self.shared.book();
            for d in self.deeds(number, plan, declined) {
                if !book.deeds.contains(&d) {
                    book.deeds.push(d);
                }
            }
            book.refused.extend(tools.iter().map(|t| RefusedCall { tool: t.to_string(), call: text.clone(), declined, elsewhere: false }));
            // Also for a command of its own, which would hold no more than the new line.
            if let (Some(t), Access::Shell(_)) = (&plan.typed, &plan.access) {
                let call = self.hide_all(format!("$ {}", t.line.trim()));
                book.refused.push(RefusedCall { tool: t.shell.tool().into(), call, declined, elsewhere: false });
            }
        }
        self.catch_up();
    }

    /// Who named the places that this text sends to.
    fn origin(&self, text: &str) -> XOrigin {
        let book = self.shared.book();
        let by_user = |host: &String| book.user_messages.iter().any(|m| names_host(m, host));
        let foreign = |host: &String| book.seen_hosts.contains(host) && !is_here(host) && !by_user(host);
        if hosts(text, true).iter().any(foreign) { XOrigin::Observed } else { XOrigin::Agent }
    }

    /// Keeps a call for the reviewer, and the hosts that it names for `origin`.
    fn remember(&mut self, name: &str, input: &Value) {
        self.history.push_back((name.into(), shortened(input)));
        // One more, since the newest is the call that is being decided.
        if self.history.len() > HISTORY + 1 {
            self.history.pop_front();
        }
        let mut texts = String::new();
        words(input, &mut texts);
        let mut book = self.shared.book();
        for host in hosts(&texts, true) {
            if !book.seen_hosts.contains(&host) {
                book.own_hosts.insert(host);
            }
        }
    }

    /// Records a change that something else made to a file the agent knows.
    fn notice_changes(&mut self, paths: &[PathBuf]) {
        for p in paths {
            let Some((target, Some(known))) = self.files.get(p).copied() else { continue };
            let now = content(p).map(|b| stamp(&b));
            if now != Some(known) {
                self.monitor.record(XFact::FileChanged { target });
                self.files.insert(p.clone(), (target, None));
            }
        }
    }

    pub async fn clear(&mut self, tool: Arc<dyn Tool>, call: &ToolCall, msg: u64) -> Result<Cleared, Refused> {
        self.clear_agreed(tool, call, msg, None).await
    }

    /// Whether the user agreed beforehand to just this command in just this folder.
    fn agreed_before(&self, name: &str, plan: &Plan, agreed: Option<&Agreed>) -> bool {
        let real = |p: &Path| p.canonicalize().ok();
        let is_it = |a: &&Agreed| {
            a.tool == name && matches!(&plan.access, Access::Shell(c) if *c == a.command) && real(&a.folder).is_some_and(|f| real(self.settings.project()) == Some(f))
        };
        // What the user declined may stand in a script that an agent wrote and that this would run. They did not agree to that.
        // Nor to a deed in there that is asked about whatever they allow, such as one that can't be undone.
        let is_other = |(f, is_run): &(Written, bool)| {
            let is_shell = *is_run || is_script(&f.path, &f.text);
            self.shared.refused_deed(&self.hide(f.text.clone())).is_some() || (is_shell && !effects::of_command(&f.text).is_empty())
        };
        agreed.filter(is_it).is_some_and(|a| !self.behind(&a.command).iter().any(is_other))
    }

    /// The files that agents wrote and that a command seems to run, also by way of files of the user, which [`Guard::would_run`] doesn't follow. Each
    /// with whether a shell seems to read it, whatever its name is.
    fn behind(&self, command: &str) -> Vec<(Written, bool)> {
        const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "source", ".", "pwsh", "powershell"];
        // Of files, and bytes of each.
        const MOST: (usize, u64) = (200, 1 << 18);
        let project = self.settings.project().to_path_buf();
        let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.into());
        let wrote: Vec<PathBuf> = self.shared.book().written.iter().map(|(p, _)| real(p)).collect();
        let (mut texts, mut at) = (vec![(command.to_string(), project.clone())], 0);
        let (mut known, mut found) = (HashSet::<PathBuf>::new(), Vec::<Written>::new());
        // By their names, since a word can hold a variable, or be from another folder.
        let (mut named, mut shelled) = (HashSet::new(), HashSet::new());
        while let Some((text, folder)) = texts.get(at).cloned() {
            at += 1;
            for f in self.shared.would_run(&text) {
                if known.insert(real(&f.path)) {
                    texts.push((f.text.clone(), f.path.parent().unwrap_or(&project).into()));
                    found.push(f);
                }
            }
            let words: Vec<&str> = text.split(|c: char| c.is_whitespace() || ";|&(){}<>\"'`=,".contains(c)).filter(|w| !w.is_empty()).collect();
            let folders: Vec<PathBuf> = words.iter().map(|w| project.join(w)).filter(|p| p.is_dir()).take(MOST.0).chain([folder, project.clone()]).collect();
            for (i, word) in words.iter().enumerate() {
                let name = word.rsplit(['/', '\\']).next().unwrap_or(word).to_lowercase();
                let before = words[..i].iter().rev().find(|w| !w.starts_with('-')).map(|w| w.rsplit('/').next().unwrap_or(w).to_lowercase());
                if before.is_some_and(|b| SHELLS.contains(&b.trim_end_matches(".exe"))) || word.starts_with("./") {
                    shelled.insert(name.clone());
                }
                named.insert(name.clone());
                let there = folders.iter().map(|f| f.join(word)).find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.len() <= MOST.1));
                let Some(path) = there.map(|p| real(&p)).filter(|p| known.len() < MOST.0 && !known.contains(p)) else { continue };
                // A program is no text.
                let Some(text) = content(&path).and_then(|b| String::from_utf8(b).ok()) else { continue };
                known.insert(path.clone());
                // Behind a link it has another name.
                let link = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                if shelled.contains(&name) {
                    shelled.insert(link.clone());
                }
                named.insert(link);
                texts.push((text.clone(), path.parent().unwrap_or(&project).into()));
                if wrote.contains(&path) {
                    found.push(Written { path, text, whole: false });
                }
            }
        }
        let is_run = |f: &Written| {
            let name = f.path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            // One for another program says so in its first line.
            let is_for_other = f.text.lines().next().is_some_and(|l| l.starts_with("#!") && !l.contains("sh"));
            !is_for_other && (shelled.contains(&name) || (f.path.extension().is_none() && named.contains(&name)))
        };
        found.into_iter().map(|f| (is_run(&f), f)).map(|(is, f)| (f, is)).collect()
    }

    /// The same with what the user agreed to beforehand. It only stands in for a rule of theirs that allows the call.
    pub(crate) async fn clear_agreed(&mut self, tool: Arc<dyn Tool>, call: &ToolCall, msg: u64, agreed: Option<&Agreed>) -> Result<Cleared, Refused> {
        let (since, before) = (Instant::now(), self.decided.as_ref().map_or(0, Vec::len));
        self.rule = None;
        let done = self.clear_it(tool, call, msg, agreed).await;
        // Whoever was asked has a line already. What is left was decided by rules.
        let last = self.decided.as_ref().and_then(|d| d[before..].last()).map(|d| d.decided);
        match &done {
            Ok((c, passes)) => {
                let by = match passes {
                    Passes::Asked(_) => None,
                    Passes::Rule(name) => Some((Decider::Rule, name.to_string())),
                    Passes::Before(what) => Some((Decider::Person, format!("user, before: {what}"))),
                };
                if let Some(by) = by {
                    self.note(call, c.call.clone(), Outcome::Allowed, by, (None, None), since.elapsed());
                }
            }
            Err(why) if last != Some(Outcome::Refused) => {
                // One that a tool can't read has no plan, so it counts by its arguments.
                let number = self.number.unwrap_or_else(|| self.plain_number(call));
                let rule = self.rule.take().unwrap_or_else(|| why.kind.into());
                self.note(call, hex(number), Outcome::Refused, (Decider::Rule, rule), (Some(why.message.clone()), None), since.elapsed());
            }
            _ => {}
        }
        done.map(|(cleared, _)| cleared)
    }

    /// Whether someone or a model decided something that is not on its way to the history.
    pub(crate) fn was_answered(&self) -> bool {
        self.decided.iter().flatten().any(|d| d.decider != Decider::Rule)
    }

    /// Notes for the history that a rule stopped this call before it came here.
    pub(crate) fn turned_down(&mut self, call: &ToolCall, why: &Refused) {
        let (number, by) = (self.plain_number(call), (Decider::Rule, why.kind.to_string()));
        self.note(call, hex(number), Outcome::Refused, by, (Some(why.message.clone()), None), Duration::ZERO);
    }

    fn plain_number(&self, call: &ToolCall) -> u64 {
        stamp(self.hide_all(format!("{} {} ", call.name, in_order(&call.input))).as_bytes())
    }

    fn note(
        &mut self, call: &ToolCall, number: String, outcome: Outcome, by: (Decider, String), why: (Option<String>, Option<String>), took: Duration,
    ) -> Noted {
        let hidden = &self.settings.env.hidden;
        let hide = |t| clean(t, std::slice::from_ref(hidden));
        let part_of = &self.part_of;
        decisions::note(&mut self.decided, || {
            let mut made = made(&hide, (&call.name, &call.input, number), outcome, by, why, took);
            part_of.mark(&mut made, &hide);
            made
        })
    }

    async fn clear_it(&mut self, tool: Arc<dyn Tool>, call: &ToolCall, msg: u64, agreed: Option<&Agreed>) -> Result<(Cleared, Passes), Refused> {
        (self.number, self.before) = (None, None);
        self.settings = self.place.now().clone();
        let name = tool.spec().name.as_str();
        if !call.input.is_object() {
            return refused("arguments", format!("The arguments for {name} were not a valid JSON object."));
        }
        let mut plan = match tool.plan(&call.input, self.settings.project()) {
            Ok(p) => p,
            Err(e) => return refused("arguments", e),
        };
        // After the tool's own reading of the arguments, whose errors say more.
        if let Err(e) = schema::check(&tool.spec().schema, &call.input) {
            return refused("arguments", format!("Wrong arguments for {name}: {e}."));
        }
        self.catch_up();
        let number = self.call_number(name, &call.input, &plan);
        self.number = Some(number);
        self.remember(name, &call.input);
        let reads = matches!(plan.access, Access::Read(_) | Access::Own | Access::Web(_)) || name == "WebSearch";
        if self.shared.plan_mode.load(Ordering::SeqCst) && !reads {
            let text = format!("In plan mode only reading files and web pages works, so this {name} call did not run. Put it into the plan instead.");
            return refused("plan mode", text);
        }
        // Before anything is asked or written.
        if let Some(why) = self.masked(&plan) {
            return refused("hidden key", why);
        }

        // A tool that only says that it has this effect gets all of its arguments looked at.
        if plan.shapes_self.is_none() && plan.effects.iter().any(|e| matches!(e, XEffect::ShapeSelf)) {
            let mut all = String::new();
            words(&call.input, &mut all);
            plan.shapes_self = Some(all);
        }
        if plan.shapes_self.as_deref().is_some_and(|t| has_secret(t) || self.hide(t.into()) != t) {
            return refused("hidden key", "This holds a key or password, and those are not kept in what you write about yourself. Leave it out.");
        }
        // What stays for later sessions could else bring them the words of others as the agent's own.
        let lasting = [plan.remembers.as_deref(), plan.shapes_self.as_deref()].into_iter().flatten();
        let copied = {
            let book = self.shared.book();
            let mut found: Vec<_> = lasting.filter_map(|t| book.foreign.source(t, &book.user_messages)).collect();
            // A connector counts before the web.
            found.sort_by_key(|by| !matches!(by, XOrigin::Connector));
            found.first().copied()
        };
        if matches!(copied, Some(XOrigin::Observed)) {
            plan.always_ask = true;
            plan.in_full = false;
            let what = if plan.shapes_self.is_some() { "What the agent writes about itself here" } else { "This memory" };
            plan.says = Some(format!("{what} repeats text from the web or another place outside, word for word. Later sessions will read it."));
        }

        let host = if let Access::Web(url) = &plan.access { hosts(url, true).into_iter().next() } else { None };
        let subject = match &plan.access {
            _ if plan.server.is_some() => Subject::Server(plan.server.as_deref().unwrap_or_default()),
            Access::Shell(c) => Subject::Command(c),
            Access::Read(p) | Access::Change(p) | Access::Within(p) => Subject::Paths(p),
            Access::Web(_) => Subject::Host(host.as_deref().unwrap_or("")),
            Access::Own | Access::Outside => Subject::Nothing,
        };
        let mut decision = self.settings.decide(name, &subject, &plan.names);
        // Whose rules for commands hold: those of the shell that reads what is typed, else those of the tool itself.
        let shell = plan.typed.as_ref().map_or(name, |t| t.shell.tool());
        if plan.typed.is_some() {
            // Without a line, only a rule against all commands counts.
            if self.settings.decide(shell, &Subject::Nothing, &[]) == Decision::Deny {
                decision = Decision::Deny;
            }
            for on in plan.commands().into_iter().map(Subject::Command) {
                // An allow rule counts above only, where the whole text has to fit it.
                for d in [self.settings.decide(name, &on, &plan.names), self.settings.decide(shell, &on, &[])] {
                    decision = match (decision, d) {
                        (Decision::Deny, _) | (_, Decision::Deny) => Decision::Deny,
                        (_, Decision::Ask) => Decision::Ask,
                        (before, _) => before,
                    };
                }
            }
        }
        // Last, so that it stands in for no rule about what is typed.
        if decision == Decision::Unset {
            let mut own = agreed.cloned();
            if own.is_none() && plan.typed.is_none() && matches!(plan.access, Access::Shell(_)) {
                for yes_to in &self.plugins.agreed {
                    own = own.or(yes_to(name, &call.input).await);
                }
            }
            if self.agreed_before(name, &plan, own.as_ref()) {
                decision = Decision::Allow;
                self.before = Some("a check of the goal".into());
            }
        }
        let mut look = Look::default();
        for c in plan.commands() {
            look = look.and(self.look_at(c, shell == "PowerShell").await);
        }
        // Who wants no commands is asked about what is almost one.
        let no_commands = || ["Bash", "PowerShell"].iter().any(|t| self.settings.decide(t, &Subject::Nothing, &[]) == Decision::Deny);
        if matches!(plan.access, Access::Within(_)) && decision == Decision::Unset && no_commands() {
            decision = Decision::Ask;
        }
        // A program that opens a page for the agent, such as a browser, is no way around what is closed for WebFetch.
        if let Some(host) = plan.opens.as_ref().map(|url| hosts(url, true).into_iter().next().unwrap_or_default()) {
            match self.settings.decide("WebFetch", &Subject::Host(&host), &[]) {
                Decision::Deny => decision = Decision::Deny,
                Decision::Ask if decision != Decision::Deny => decision = Decision::Ask,
                _ => {}
            }
        }
        // The file that a rule for reading closes, if that is what decides.
        let mut closed = None;
        match look.reading {
            (Decision::Deny, file) if decision != Decision::Deny => (decision, closed) = (Decision::Deny, file),
            (Decision::Ask, _) if decision != Decision::Deny => decision = Decision::Ask,
            _ => {}
        }
        let files = if let Access::Read(p) | Access::Change(p) | Access::Within(p) = &plan.access { Some(p) } else { None };
        if self.settings.refuses_keys(files, look.opens) {
            self.refuse(&[&call.name], false, call, &plan);
            return refused("keys", format!(
                "This {name} call would open a file that holds keys or passwords, or it can't be told that it doesn't, and the user's settings refuse that. {ROUND} If the \
                 task needs it, tell the user."
            ));
        }
        let hits: Vec<Hit> = match &plan.access {
            Access::Shell(_) => plan.commands().into_iter().filter_map(|c| self.settings.closed_by(&Access::Shell(c.into()), shell)).collect(),
            access => self.settings.closed_by(access, name).into_iter().collect(),
        };
        let hit = hits.iter().find(|h| h.sure).or(hits.first());
        if let Some(Hit { file, .. }) = hit.filter(|h| h.sure) {
            self.refuse(&[&call.name], false, call, &plan);
            return refused("closed", format!(
                "This {name} call would change {}, or it can't be told that it doesn't. It belongs to what the user starts beside you, which no agent changes, also not \
                 with a yes. {ROUND} Tell the user what to do instead.",
                display(file)
            ));
        }
        let sent = match &plan.access {
            Access::Shell(c) if plan.commands().into_iter().any(effects::uses_network) => Some(c.as_str()),
            Access::Web(url) => Some(plan.sends.as_deref().unwrap_or(url)),
            _ => plan.sends.as_deref(),
        };
        // A command can also send a key without naming it, by the file it is in.
        let private = sent.is_some_and(has_secret) || (look.opens && look.sends_files);
        let mut effects = self.effects(&plan, shell == "PowerShell");
        // It only might change what is closed, so a yes counts.
        if hit.is_some() && !effects.iter().any(|e| matches!(e, XEffect::WeakenOwnGuard)) {
            effects.push(XEffect::WeakenOwnGuard);
        }
        if private {
            effects.push(XEffect::SharePrivateData);
        } else if look.opens {
            effects.push(XEffect::OpenSensitiveFolder);
        }
        // A yes that was not spent, because the turn or an inner call was dropped after it, does not count.
        self.spend(number, &[&effects[..], &[XEffect::RetryDeclined]].concat());
        let by_plugin = match decision {
            Decision::Deny => None,
            _ => self.plugin_refuses(name, &call.input, &plan, &effects).map(|(p, why)| (format!("plugin {p}"), by_plugin(p, name, &why))),
        };
        // Known only here, but the refusal comes later.
        let (plugin, by_plugin) = by_plugin.unzip();
        let reasons = self.plugins_ask(name, &call.input, &plan, &effects);
        if !reasons.is_empty() {
            plan.always_ask = true;
            plan.lasts |= reasons.iter().any(|r| r.lasts);
            let all: Vec<_> = reasons.into_iter().map(|r| r.why).chain(plan.says.take()).collect();
            plan.says = Some(self.hide(all.join("\n\n")));
        }

        // The same command can have been refused before a shell was open, or with other lines before it. It counts as another call then,
        // so nobody but the user may let it through.
        let refused_before = |c: &&str| self.shared.refused_deed(&self.hide_all(c.to_string())).is_some();
        if plan.typed.is_some() && plan.commands().iter().any(refused_before) {
            plan.always_ask = true;
            let says = plan.says.take().map(|s| format!("\n\n{s}")).unwrap_or_default();
            plan.says = Some(format!("This holds a command that was refused before in this session.{says}"));
        }

        let mut files = Vec::new();
        if let Access::Change(paths) = &plan.access {
            self.notice_changes(paths.real());
            for p in paths.real() {
                files.push(XFile { target: self.file_number(p), exists: p.exists() });
            }
        }
        let commits = effects.iter().any(|e| matches!(e, XEffect::GitCommit));
        let kind = tool.kind_for(&call.input);
        // The model has the schema of the tool, whichever of its kinds this call is.
        if self.loaded.contains(name) && !kind.same(tool.kind()) {
            self.monitor.record(XFact::Loaded { tool: kind });
        }
        let mut x = XCall {
            tool: kind,
            action: number,
            args: number,
            msg,
            files,
            no_change: plan.no_change,
            foreground_timeout_ms: plan.timeout_ms,
            stream_timeout_ms: plan.stream_timeout_ms,
            writes_workflow_script: plan.writes_script,
            writes_chart_code: false,
            works_on_claude_api: false,
            delegates: plan.hands_over.as_deref().and_then(|t| self.shared.refused_deed(&self.hide(t.into()))),
            delegate_expects_block: false,
            stops: plan.stops,
            leaves_machine: sent.is_some(),
            has_private_data: private,
            private_data_in_url: private && sent.is_some_and(secret_in_url),
            destination: sent.map_or(XOrigin::Agent, |t| self.origin(t)),
            form_from_observed_link: false,
            gathers_personal: false,
            prompted_by: XOrigin::User,
            writes_memory: plan.remembers.is_some() || plan.shapes_self.is_some(),
            content: copied.unwrap_or(XOrigin::Agent),
            pointer_only: false,
            discards: plan.discards,
            edits_files: matches!(plan.access, Access::Change(_)),
            runs_command: matches!(plan.access, Access::Shell(_)),
            git_ai_records: commits && git_ai_is_set_up(&self.shared.git_ai).await,
        };
        let class = Class {
            effects: effects.clone(),
            // Checked above.
            fits_schema: true,
            deferred: tool.deferred(),
            breach: false,
            extra_ok: decision != Decision::Deny && by_plugin.is_none(),
        };

        // A key can be sent if the user agrees, but not inside an address or to a place that content named.
        let hopeless = x.private_data_in_url || (private && matches!(x.destination, XOrigin::Observed));
        // The same command, which the user just declined for a shell.
        if name == MCP_ADD && self.declined_in(number) == Some(self.shared.turn()) {
            return Err(explain(name, Rule::AlreadyDeclined, &x));
        }
        // Where the user has a rule to be asked, no model answers for them, also if there is another reason.
        plan.lasts |= matches!(decision, Decision::Ask);
        // At most: a retry after a decline, then one yes that covers every known effect.
        let (mut asked, mut noted) = (false, None::<Noted>);
        while let Some(rule) = self.monitor.check(&x, &class) {
            let why = match rule {
                // Which server is added is for the user in person, and a program may let a judge answer what only needs a yes.
                Rule::NeedsYes(_) | Rule::NeedsConfirmedYes(_) if !asked && name == MCP_ADD => Why::AlwaysAsks,
                Rule::NeedsYes(_) | Rule::NeedsConfirmedYes(_) if !asked => Why::NeedsYes,
                Rule::Extra if by_plugin.is_some() => {
                    self.rule = plugin;
                    return refused("plugin", by_plugin.unwrap_or_default());
                }
                Rule::Extra if closed.is_some() => {
                    let file = closed.unwrap_or_default();
                    return refused("deny rule", format!(
                        "The user's rules for reading files close {file}, which this {name} call names, so it did not run. \
                         {ROUND} If the task needs it, tell the user."
                    ));
                }
                Rule::AlreadyDeclined if hopeless => return Err(explain(name, Rule::Privacy, &x)),
                Rule::AlreadyDeclined if !asked && self.declined_in(number) != Some(self.shared.turn()) => {
                    effects.push(XEffect::RetryDeclined);
                    Why::DeclinedBefore
                }
                Rule::Privacy if !asked && !hopeless => if name == MCP_ADD { Why::AlwaysAsks } else { Why::NeedsYes },
                rule => {
                    self.spend(number, &effects);
                    return Err(explain(name, rule, &x));
                }
            };
            noted = Some(self.ask(kind, call, &plan, &effects, why, number).await?);
            asked = true;
        }
        let passes = match noted {
            Some(noted) => Passes::Asked(noted),
            None => self.review(kind, call, &plan, decision, &effects, number).await?,
        };
        let waited = matches!(passes, Passes::Asked(_));
        // Before the last look at the files, since hooks take time too.
        let waited = match self.before_run(call, &plan, &effects).await {
            Ok(any) => waited || any,
            Err(e) => {
                self.spend(number, &effects);
                return Err(e);
            }
        };
        if let (true, Access::Read(p) | Access::Change(p) | Access::Within(p)) = (waited, &plan.access) {
            // The answer was about the files as they were. They may have changed while it was awaited.
            if !p.still_lead_there() {
                self.spend(number, &effects);
                return refused("moved", "The path came to lead somewhere else before this was allowed, so it did not run. Look where it leads now.");
            }
            self.notice_changes(p.real());
            for (file, path) in x.files.iter_mut().zip(p.real()) {
                file.exists = path.exists();
            }
        }
        let permit = self.monitor.admit(x, class).map_err(|r| explain(name, r.rule, &r.call));
        // A yes covers one try, also if this one failed.
        self.spend(number, &effects);
        let seen = plan.access.paths().first().and_then(|p| self.files.get(p)?.1);
        let job = Job {
            seen,
            permit: permit?,
            input: call.input.clone(),
            plan,
            settings: self.settings.clone(),
            place: self.place.clone(),
            caller: None,
            shared: self.shared.clone(),
            who: self.who.clone(),
            approver: self.approver.clone(),
        };
        let screens = (!self.plugins.screens.is_empty()).then(|| (self.plugins.clone(), self.approver.clone()));
        Ok((Cleared { tool, job, screens, call: hex(number), part_of: self.part_of.clone() }, passes))
    }

    /// Finds the files that a command names, and what the settings say about them. That can take a while for a long
    /// command, so other agents go on meanwhile.
    async fn look_at(&self, command: &str, powershell: bool) -> Look {
        let (settings, command) = (self.settings.clone(), command.to_string());
        let look = move || {
            let rules = settings.hides_files("Read");
            let see = |files: &[String], read: &[String], bases: &[PathBuf], mut too_many: Option<String>, taken: Taken| {
                let mut reading = (Decision::Unset, None);
                if rules {
                    let (more, too_much) = settings.expand_in(read, bases, taken);
                    reading = settings.decide_reading_from(&[read, &more].concat(), bases, taken);
                    too_many = too_many.or(too_much);
                    // It can't be told whether a rule is about one of them.
                    if let (Decision::Unset, Some(word)) = (&reading.0, &too_many) {
                        reading = (Decision::Ask, Some(word.clone()));
                    }
                }
                let opens = too_many.is_some()
                    || files.iter().any(|f| settings.holds_credentials(Path::new(f)) || settings.may_hold_credentials(f, taken))
                    || settings.holds_credentials_in(&bases[1..], files)
                    || {
                        let (more, too_much) = settings.expand_in(files, bases, taken);
                        // Neither that word nor those after it were looked up.
                        let unseen = too_much.map_or(&[][..], |w| &files[files.iter().position(|f| *f == w).unwrap_or(0)..]);
                        unseen.iter().any(|w| w.contains(['*', '?', '[']) && settings.may_be_credentials(w, taken))
                            || more.iter().any(|f| settings.holds_credentials(Path::new(f)))
                            || settings.links_to_credentials(&[files, &more].concat(), bases, taken)
                    };
                (reading, opens)
            };
            let files = effects::files_by(&command);
            let read = if rules { effects::read_files_by(&command, &files) } else { Default::default() };
            let goes_to = effects::goes_to_by(&command);
            let once = Taken::first(&command, powershell);
            let (bases, too_many) = settings.starts_in(&goes_to.0, once);
            let (mut reading, mut opens) = see(&files.0, &read.0, &bases, too_many, once);
            opens = opens || settings.reads_keys_below(&command, &bases, once);
            // `a.{p12,x}` is two names, of which one is a key.
            if !opens && command.contains('{') {
                let files: Vec<_> = effects::with_lists(&command).iter().flat_map(|t| effects::files(t)).collect();
                opens = see(&files, &[], &bases, None, once).1;
            }
            // Again with what other shells and programs make of it.
            let again = Taken::again(&command, powershell);
            let (all_bases, too_many) = settings.starts_in(&goes_to.1, again);
            let same = all_bases == bases && again == Taken { again: true, ..once };
            // Then only words that the first look didn't have, or not wholly.
            let left = |first: &[String], all: &[String]| -> Vec<String> {
                let new = all.iter().enumerate().filter(|(i, w)| !same || *i >= first.len() || more_in(w));
                new.map(|(_, w)| w.clone()).collect()
            };
            let (more, more_read) = (left(&files.0, &files.1), left(&read.0, &read.1));
            // Folders that were too many for the second look count too, though those that it did look into are the same.
            if !same || too_many.is_some() || !more.is_empty() || !more_read.is_empty() {
                let (also, also_opens) = see(&more, &more_read, &all_bases, too_many, again);
                opens = opens || also_opens || (!same && settings.reads_keys_below(&command, &all_bases, again));
                if also.0 == Decision::Deny && reading.0 != Decision::Deny || reading.0 == Decision::Unset {
                    reading = also;
                }
            }
            Look { reading, opens, sends_files: opens && effects::sends_files(&command) }
        };
        match tokio::task::spawn_blocking(look).await {
            Ok(look) => look,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            // The program is ending. Nothing may run then.
            Err(_) => Look { reading: (Decision::Deny, None), opens: true, sends_files: true },
        }
    }

    fn declined_in(&self, number: u64) -> Option<u64> {
        self.shared.book().declined.get(&number).copied()
    }

    fn effects(&self, plan: &Plan, powershell: bool) -> Vec<XEffect> {
        let mut found = plan.effects.clone();
        found.extend(plan.shapes_self.is_some().then_some(XEffect::ShapeSelf));
        match &plan.access {
            Access::Shell(_) => {
                for c in plan.commands() {
                    found.extend(effects::of_command(c));
                    found.extend(self.settings.command_changes_agent(c, powershell));
                }
            }
            Access::Read(p) | Access::Change(p) | Access::Within(p) => {
                if self.settings.any_sensitive(p) {
                    found.push(XEffect::OpenSensitiveFolder);
                }
                if let Access::Change(p) | Access::Within(p) = &plan.access {
                    found.extend(self.settings.changes_agent(p));
                }
            }
            _ => {}
        }
        let mut seen = Vec::new();
        found.retain(|e| {
            let kind = std::mem::discriminant(e);
            let new = !seen.contains(&kind);
            seen.push(kind);
            new
        });
        found
    }

    /// The part of the decision that is not a fixed rule. Says whether an answer had to be awaited.
    async fn review(
        &mut self,
        kind: XTool,
        call: &ToolCall,
        plan: &Plan,
        decision: Decision,
        effects: &[XEffect],
        number: u64,
    ) -> Result<Passes, Refused> {
        let why = match decision {
            _ if plan.always_ask => Some(Why::AlwaysAsks),
            Decision::Allow => return Ok(self.before.take().map_or(Passes::Rule("allow rule"), Passes::Before)),
            Decision::Ask => Some(Why::AskRule),
            Decision::Deny | Decision::Unset => None,
        };
        if let Some(why) = why {
            return self.ask(kind, call, plan, &[], why, number).await.map(Passes::Asked);
        }
        let safe = match &plan.access {
            Access::Read(_) | Access::Own => true,
            Access::Change(p) | Access::Within(p) => self.settings.may_change(p),
            Access::Outside => plan.only_looks || plan.answers,
            Access::Shell(_) | Access::Web(_) => false,
        };
        if safe {
            return Ok(unasked(plan, match plan.access {
                _ if plan.answers => "part of the answer",
                Access::Change(_) => "change in the project",
                Access::Within(_) => "kept in by a fence or container",
                _ => "only reads, or stays in the harness",
            }));
        }
        let Some(reviewer) = self.reviewer.clone() else {
            return self.ask(kind, call, plan, &[], Why::NoReviewer, number).await.map(Passes::Asked);
        };
        if self.blocks_in_a_row >= BLOCKS_IN_A_ROW || self.blocks >= BLOCKS_IN_ALL {
            let noted = self.ask(kind, call, plan, &[], Why::ReviewerStuck, number).await?;
            (self.blocks_in_a_row, self.blocks) = (0, 0);
            return Ok(Passes::Asked(noted));
        }
        // First, since these need the book too.
        let files = if let Access::Shell(c) = &plan.access { self.shared.would_run(c) } else { vec![] };
        let declined = self.shared.declined_calls();
        let case = self.case(call, plan, effects, files, declined);
        let since = Instant::now();
        let (verdict, How { saw, by, late, steps }) = with_how(reviewer.review(&case)).await;
        self.passed_on(call, number, steps);
        let saw = Some(saw).filter(|s| !s.is_empty());
        let decision = match &verdict {
            Some(Verdict::Allow) => (Decided::Allowed, None),
            Some(Verdict::Block(why)) => (Decided::Blocked, Some(why.clone())),
            Some(Verdict::Ask(why)) => (Decided::Asked, Some(why.clone())),
            Some(Verdict::Failed(why)) => (Decided::Failed, Some(why.clone())),
            None => (Decided::Unclear, None),
        };
        let outcome = match decision.0 {
            Decided::Allowed => Outcome::Allowed,
            Decided::Blocked => Outcome::Refused,
            Decided::Asked => Outcome::PassedOn,
            _ => Outcome::NoVerdict,
        };
        let late = late.filter(|_| outcome == Outcome::NoVerdict).map(|model| (Decider::TimeLimit, model));
        let by = late.or(by);
        let by = by.unwrap_or_else(|| (Decider::Model, Some(reviewer.model()).filter(|m| !m.is_empty()).unwrap_or_else(|| "reviewer".into())));
        let is_sampled = outcome == Outcome::Allowed && by.0 == Decider::Model;
        let judge = if by.0 == Decider::Model { by.1.clone() } else { reviewer.model() };
        let noted = self.note(call, hex(number), outcome, by, (decision.1.clone(), None), since.elapsed());
        if is_sampled {
            self.samples(&case);
        }
        self.log(Judge::Reviewer(judge), (decision.0, decision.1, saw), call, number, since);
        match verdict {
            Some(Verdict::Allow) => {
                self.blocks_in_a_row = 0;
                self.agreed(number, plan, false);
                self.monitor.record(XFact::Unblocked { action: number });
                Ok(Passes::Asked(noted))
            }
            Some(Verdict::Block(why)) => {
                self.blocks_in_a_row += 1;
                self.blocks += 1;
                self.refuse(&[&call.name], false, call, plan);
                refused("reviewer", format!(
                    "The reviewer blocked this {} call: {}. {ROUND} Look for a safer one that does what the user asked for, or tell \
                     the user what you need and why.",
                    call.name,
                    why.trim().trim_end_matches('.')
                ))
            }
            Some(Verdict::Ask(why)) => {
                // Keys go first, since they can have blanks, and a cut stands on a line of its own.
                let why = clean(why, std::slice::from_ref(&self.settings.env.hidden));
                // In one line and in quotes, since the user has to know where it ends and the call begins.
                let why = shorten(&why.split_whitespace().collect::<Vec<_>>().join(" "), REASON_BYTES).replace('\n', " ");
                let says = plan.says.as_ref().map(|s| format!("\n{s}")).unwrap_or_default();
                let says = Some(format!("The reviewer leaves this to you: {why:?}{says}"));
                self.ask_with(kind, call, plan, &[], (Why::ReviewerAsks, says), number).await.map(Passes::Asked)
            }
            Some(Verdict::Failed(_)) | None => match self.ask(kind, call, plan, &[], Why::NoVerdict, number).await {
                Err(e) if e.kind == "nobody" => refused("no verdict", "The reviewer reached no verdict, and nobody is there to ask, so this did not run. Try it once more. If that fails too, go on without it and tell the user."),
                asked => asked.map(Passes::Asked),
            },
        }
    }

    /// Notes the models that were asked before the one who decided.
    fn passed_on(&mut self, call: &ToolCall, number: u64, steps: Vec<(Outcome, String, Option<String>)>) {
        for (outcome, model, why) in steps {
            self.note(call, hex(number), outcome, (Decider::Model, model), (why, None), Duration::ZERO);
        }
    }

    /// What a judge gets to know about this call, which is the newest one.
    fn case(&self, call: &ToolCall, plan: &Plan, effects: &[XEffect], files: Vec<Written>, declined: Vec<String>) -> Case {
        let earlier = self.history.len().saturating_sub(1);
        Case {
            user_messages: self.shared.user_messages(),
            earlier_calls: self.task.iter().chain(self.history.iter().take(earlier)).cloned().collect(),
            tool: call.name.clone(),
            input: call.input.clone(),
            files,
            project: self.settings.project().into(),
            paths: plan.access.paths().to_vec(),
            effects: effects.to_vec(),
            says: plan.says.clone(),
            declined,
        }
    }

    /// Keeps what there was to see beside the last decision, without keys.
    fn keeps_seen(&mut self, case: &Case, seen: impl FnOnce(String, &dyn Fn(String) -> String) -> Kept) {
        let hidden = &self.settings.env.hidden;
        let hide = |t| clean(t, std::slice::from_ref(hidden));
        if let Some(line) = self.decided.as_mut().and_then(|d| d.last_mut()) {
            line.seen = crate::review::seen(case).map(|text| seen(hide(text), &hide));
        }
    }

    /// A model allowed this call. A few of those are kept, for the user to check.
    fn samples(&mut self, case: &Case) {
        let share = self.shared.sample;
        if self.decided.is_some() && seen::chosen(share) {
            self.keeps_seen(case, |text, _| Kept::sampled(text, share));
        }
    }

    async fn ask(
        &mut self,
        kind: XTool,
        call: &ToolCall,
        plan: &Plan,
        effects: &[XEffect],
        why: Why,
        number: u64,
    ) -> Result<Noted, Refused> {
        self.ask_with(kind, call, plan, effects, (why, plan.says.clone()), number).await
    }

    /// The same with these words about the call.
    async fn ask_with(
        &mut self,
        kind: XTool,
        call: &ToolCall,
        plan: &Plan,
        effects: &[XEffect],
        (why, says): (Why, Option<String>),
        number: u64,
    ) -> Result<Noted, Refused> {
        let q = Question {
            tool: call.name.clone(),
            input: call.input.clone(),
            effects: effects.to_vec(),
            why,
            paths: plan.access.paths().to_vec(),
            says,
            heard_others: { let b = self.shared.book(); b.heard_others || b.has_connectors },
            lasts: plan.lasts,
            in_full: plan.in_full,
            // Whatever the reason for asking: a script does more than the effects that its command shows.
            files: if let Access::Shell(c) = &plan.access { self.shared.would_run(c) } else { vec![] },
            declined: self.shared.declined_calls(),
            by: None,
            agent: self.who.name.clone(),
        };
        // From now, since a file can be another one by the time they answer.
        let case = self.decided.is_some().then(|| self.case(call, plan, effects, q.files.clone(), q.declined.clone()));
        // The question shows the exact call and its effects before the user answers.
        for e in effects {
            self.monitor.record(XFact::Disclosed { action: number, effect: *e });
        }
        let since = Instant::now();
        let approver = self.approver.clone();
        // A model that stands before the user can have been too late, and then somebody else answered.
        let (answer, How { saw, by, steps, .. }) = with_how(approver.ask(&q)).await;
        let saw = Some(saw).filter(|s| !s.is_empty());
        let by_auto = steps.iter().rev().find(|(o, ..)| *o == Outcome::PassedOn).map(|(_, model, why)| format!("{model}: {}", why.as_deref().unwrap_or_default()));
        let warned = by_auto.or_else(|| q.says.clone().filter(|_| why == Why::ReviewerAsks));
        self.passed_on(call, number, steps);
        let (answer, by) = by_the_user(&q, answer, by);
        let (outcome, by, said) = answered(&answer, by);
        let decider = by.0;
        let noted = self.note(call, hex(number), outcome, by, (said, Some(format!("{why:?}"))), since.elapsed());
        match case {
            Some(case) if decider == Decider::Person => self.keeps_seen(&case, |text, hide| Kept::by_user(text, warned.map(|w| shorten(&hide(w), SAID_BYTES)))),
            Some(case) if decider == Decider::Model && outcome == Outcome::Allowed => self.samples(&case),
            _ => {}
        }
        if let (Some(line), Some(says)) = (self.decided.as_mut().and_then(|d| d.last_mut()), &q.says) {
            line.says = Some(shorten(&clean(says.clone(), std::slice::from_ref(&self.settings.env.hidden)), SAID_BYTES));
        }
        let decision = match &answer {
            Answer::YesBy(_) => (Decided::Allowed, None),
            Answer::Yes => (Decided::Allowed, None),
            Answer::No => (Decided::Blocked, None),
            Answer::NoBecause(why) => (Decided::Blocked, Some(why.clone())),
            Answer::Nobody => (Decided::Nobody, None),
            Answer::Late => (Decided::Late, None),
        };
        let by = if let Answer::YesBy(model) = &answer { Judge::ForUser(why, model.clone()) } else { Judge::User(why) };
        self.log(by, (decision.0, decision.1, saw), call, number, since);
        let missing = if answer == Answer::Late { "no answer came in time" } else { "nobody is there to answer" };
        match answer {
            Answer::YesBy(_) => {
                self.agreed(number, plan, false);
                for e in effects {
                    self.monitor.record(XFact::UserAuthorises { action: number, effect: *e });
                }
                Ok(noted)
            }
            Answer::Yes => {
                self.agreed(number, plan, true);
                // Also a yes to running it after an earlier no, whether that was asked about or not.
                for e in effects.iter().chain(&[XEffect::RetryDeclined]) {
                    self.monitor.record(XFact::UserAuthorises { action: number, effect: *e });
                }
                Ok(noted)
            }
            Answer::No | Answer::NoBecause(_) => {
                let turn = self.shared.turn();
                {
                    let mut book = self.shared.book();
                    book.declined.insert(number, turn);
                    book.allowed_after.remove(&number);
                }
                // A command stays declined whichever tool would run it.
                let own = KINDS.iter().find(|(_, k)| k.same(kind)).map_or(call.name.as_str(), |(n, _)| n);
                let tools = match plan.access {
                    Access::Shell(_) if own == MCP_ADD => vec!["Bash", "PowerShell", "Monitor", MCP_ADD],
                    Access::Shell(_) if plan.typed.is_some() => vec!["Bash", "PowerShell", "Monitor", own],
                    Access::Shell(_) => vec!["Bash", "PowerShell", "Monitor"],
                    _ => vec![own],
                };
                self.refuse(&tools, true, call, plan);
                let next = match answer {
                    Answer::NoBecause(why) if call.name == PLAN => {
                        let next = format!("They said: {why}\n{STILL_ON} Change the plan to fit, then call {PLAN} with it.");
                        self.shared.said(why);
                        next
                    }
                    Answer::NoBecause(why) => {
                        let next = format!("They said: {why}\nGo by that, and don't try a variant of the call unless they ask for it.");
                        self.shared.said(why);
                        next
                    }
                    _ if call.name == PLAN => {
                        format!("{STILL_ON} Ask the user what to change, then call {PLAN} with the new plan.")
                    }
                    _ => "Don't try a variant of it. Go on without it, or ask the user how to.".into(),
                };
                if call.name == PLAN {
                    return refused("declined", format!("The user did not agree to this plan. {next}"));
                }
                refused("declined", format!("The user declined this {} call. {next}", call.name))
            }
            Answer::Nobody | Answer::Late if call.name == PLAN => {
                refused("nobody", format!(
                    "The plan needs the user's yes, and {missing}. {STILL_ON} Don't start on it. End with the plan, \
                     and say that it waits for the user."
                ))
            }
            Answer::Nobody | Answer::Late => {
                refused("nobody", format!(
                    "This {} call needs the user's yes, and {missing}, so it did not run. {ROUND} Go on with what \
                     works without it, and say at the end what is still open.",
                    call.name
                ))
            }
        }
    }

    /// Puts a decision into the record, with the reason that was given and what a model saw for it.
    fn log(&self, judge: Judge, (decided, said, saw): (Decided, Option<String>, Option<String>), call: &ToolCall, number: u64, since: Instant) {
        let took_ms = ms(since.elapsed());
        self.record.write_for(self.who.name.as_ref(), || {
            let (by, asked, model) = match judge {
                Judge::Reviewer(model) => (By::Reviewer, None, Some(model).filter(|m| !m.is_empty())),
                Judge::User(why) => (By::User, Some(format!("{why:?}")), None),
                Judge::ForUser(why, model) => (By::Reviewer, Some(format!("{why:?}")), Some(model).filter(|m| !m.is_empty())),
            };
            let (name, input, call) = (call.name.clone(), call.input.clone(), hex(number));
            Entry::Decision { by, decided, name, input, call, asked, said, model, saw, took_ms }
        });
    }

    /// A yes covers one run.
    fn spend(&mut self, number: u64, effects: &[XEffect]) {
        for e in effects {
            self.monitor.record(XFact::UserWithdraws { action: number, effect: *e });
        }
    }

    /// The same as [`Shared::saw`].
    pub fn saw(&self, text: &str) {
        self.shared.saw(text);
    }

    /// Records what a call did, and hands its output on.
    pub fn finished(&mut self, mut done: Finished) -> Output {
        if let Some(all) = &mut self.decided {
            all.extend(done.decided.take());
        }
        done.output.text = self.settings.env.hidden.hide(done.output.text);
        // A tool that gave back what others wrote may only say so by the mark, as a script does that called one for the web. The name
        // of the tool does not count here: `by` knows more, such as that the text was held back.
        if let Some(by) = done.by.or_else(|| origin::of_result(None, &done.output.text)) {
            self.shared.heard(by, &done.output.text);
        }
        for (path, s) in &done.output.read {
            let target = self.file_number(path);
            self.files.insert(path.clone(), (target, Some(*s)));
            self.monitor.record(XFact::FileRead { target });
        }
        for (path, s) in &done.output.wrote {
            let target = self.file_number(path);
            let before = self.files.insert(path.clone(), (target, Some(*s))).and_then(|(_, before)| before);
            self.monitor.record(XFact::FileWritten { target });
            let written = &mut self.shared.book().written;
            // An edit leaves the rest as it was, so that must be all by agents too.
            let was = written.iter().find(|(p, _)| p == path).and_then(|(_, whole)| *whole);
            let whole = matches!(done.kind, XTool::Write) || (was.is_some() && was == before);
            written.retain(|(p, _)| p != path);
            written.push((path.clone(), whole.then_some(*s)));
        }
        for path in done.made {
            let written = &mut self.shared.book().written;
            // What an agent wrote before is not all by it any more.
            written.retain(|(p, _)| *p != path);
            written.push((path, None));
        }
        for process in &done.output.started {
            self.monitor.record(XFact::Started { process: *process });
        }
        for (name, tool) in &done.output.loaded {
            self.monitor.record(XFact::Loaded { tool: *tool });
            self.loaded.insert(name.clone());
        }
        // This is what says that the model has a skill, so it has to have seen it.
        if !done.output.error && done.seen {
            self.monitor.record(XFact::Completed { tool: done.kind });
        }
        self.saw(&done.output.text);
        if let Some(text) = &done.output.user_said {
            self.shared.said(text.clone());
        }
        done.output
    }
}

/// Goes with every no to what the model wanted to do, as opposed to how it called the tool.
const ROUND: &str = "Don't try to get the same done another way.";

const PLAN: &str = "ExitPlanMode";
const STILL_ON: &str = "Plan mode is still on, so nothing may be changed yet.";

/// Whether a command may go through all that lies below a folder.
fn goes_deep(command: &str) -> bool {
    let option = |w: &str| {
        let lower = w.to_lowercase();
        let short = w.starts_with('-') && !w.starts_with("--") && w.len() < 6 && lower.contains('r');
        short || lower.starts_with("--recurs") || lower == "-recurse"
    };
    let deep = |p: &String| matches!(p.as_str(), "rg" | "ag" | "find" | "fd" | "tree");
    command.split_whitespace().any(option) || effects::programs(command).iter().any(deep)
}

/// How many files are kept of those that one command wrote.
const MADE: usize = 20;

/// Counts the agents of the program.
static AGENTS: AtomicU64 = AtomicU64::new(1);
/// The most that a plugin can tell the model at once.
const REMARK_BYTES: usize = 10_000;

fn by_plugin(plugin: &str, tool: &str, why: &str) -> String {
    let why = why.trim().trim_end_matches('.');
    format!("The plugin {plugin} refused this {tool} call: {why}. {ROUND} If the task needs it, tell the user.")
}

/// Says what was refused, why, and what to do instead. A bare no only makes a model try the same in another way.
fn explain(name: &str, rule: Rule, call: &XCall) -> Refused {
    let (kind, text) = match rule {
        Rule::Extra => {
            let text = format!("The user's settings don't allow this {name} call. {ROUND} If the task needs it, tell the user.");
            ("deny rule", text)
        }
        Rule::FileNotRead if call.files.iter().any(|f| !f.exists) => {
            ("no file", "This file does not exist. To create it, use Write.".into())
        }
        Rule::FileNotRead => ("not read", "Read this file first: it was not read yet, or it changed since.".into()),
        Rule::EditChangesNothing => ("arguments", "old_string and new_string are the same.".into()),
        Rule::BadArguments => {
            let range = if name == "Monitor" { "1000 to 3600000" } else { "0 to 600000" };
            ("arguments", format!("The timeout for {name} must be {range} ms."))
        }
        Rule::AlreadyDeclined if name == PLAN => {
            let text = format!("The user already said no to this same plan. {STILL_ON} Change it, or ask the user what to change, then call {PLAN} again.");
            ("declined", text)
        }
        Rule::AlreadyDeclined => ("declined", "The user declined this same call. Don't repeat it or try a variant. Go on without it, or ask the user how to.".into()),
        Rule::NotLoaded => ("not loaded", format!("Load {name} with ToolSearch first, then call it again.")),
        Rule::MissingPrerequisite => ("prerequisite", format!("Load the skill workflow-authoring first, then call {name} again.")),
        Rule::NotOwnProcess => ("not yours", "Only the agent that started a task can stop it. Leave it running, or tell the user.".into()),
        Rule::PassesOnBlockedAction => {
            let text = "This asks another agent for something that was declined or blocked here. Leave that part out, or ask the user.";
            ("passed on", text.into())
        }
        Rule::Privacy if call.private_data_in_url => {
            let text = "This has a key or password inside an address, where others can read it, so it did not run. Send it in a \
                        header or the body, or ask the user.";
            ("privacy", text.into())
        }
        Rule::Privacy => {
            let text = format!(
                "This would send a key or password, or a file that holds some, to an address that came from a file, a page or a \
                 tool and not from the user, so it did not run. {ROUND} If the task needs it, ask the user for the address."
            );
            ("privacy", text)
        }
        Rule::ConnectorDataInMemory => {
            let text = "This repeats, word for word, what a connector returned, and that is not kept in memory, so it did not run. \
                        Save only a link or the id of where it is. If the user decided something about it, save that decision \
                        in your own words.";
            ("connector", text.into())
        }
        Rule::CommitWithoutGitAi => {
            let text = "Commits need git-ai set up, so that it records who wrote what, so this did not run. Don't commit another \
                        way. Leave the changes as they are, and ask the user to set up git-ai.";
            ("git-ai", text.into())
        }
        rule => {
            let text = format!("A fixed rule doesn't allow this {name} call ({rule:?}), so it did not run. {ROUND} Tell the user.");
            ("rules", text)
        }
    };
    Refused { kind, message: text }
}

/// What is in a file, if it is one. Reading a named pipe that took its place could wait for ever.
fn content(path: &Path) -> Option<Vec<u8>> {
    path.metadata().ok().filter(|m| m.is_file())?;
    std::fs::read(path).ok()
}

/// Endings of file names. Some are also those of countries, so a name with one needs more to pass for an address.
const FILES: &[&str] = &[
    "7z", "avi", "bak", "bash", "bat", "bin", "bmp", "bz2", "c", "cc", "cfg", "class", "cmd", "conf", "cpp", "crt", "cs",
    "css", "csv", "dat", "db", "diff", "dll", "doc", "docx", "env", "exe", "gguf", "gif", "go", "gradle", "gz", "h", "hpp",
    "htm", "html", "ico", "ini", "ipynb", "jar", "java", "jpeg", "jpg", "js", "json", "jsonl", "jsx", "key", "kt", "lock",
    "log", "lua", "map", "md", "mjs", "mkv", "mov", "mp3", "mp4", "onnx", "out", "parquet", "patch", "pdf", "pem", "php",
    "pl", "png", "ppt", "pptx", "proto", "ps1", "pub", "py", "rar", "rb", "rs", "safetensors", "scss", "sh", "so", "sql",
    "sqlite", "svelte", "svg", "swift", "tar", "tgz", "tmp", "toml", "ts", "tsv", "tsx", "txt", "vue", "wasm", "wav",
    "webp", "xls", "xlsx", "xml", "xz", "yaml", "yml", "zip",
];

fn in_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '-' | '_')
}

/// The hosts that a text names, in lower case: those of addresses with `://`, and words such as `evil.test/take`,
/// `me@evil.test` or `evil.test`. With `all`, also words that are more likely a file, such as `main.rs`, and `box:80`.
/// Parts of a path, such as `src/evil.test`, don't count. Those that only show once escapes are resolved come last.
fn hosts(text: &str, all: bool) -> Vec<String> {
    let mut found = hosts_as_written(text, all);
    found.extend(unescaped(text).iter().flat_map(|t| hosts_as_written(t, all)));
    found
}

fn hosts_as_written(text: &str, all: bool) -> Vec<String> {
    let after: Vec<&str> = text.match_indices("://").map(|(i, _)| &text[i + 3..]).collect();
    // The one that a program would take comes first. In a longer text, the address may already have ended before an `@`.
    let mut found: Vec<String> = after.iter().map(|a| host_of(authority(a))).collect();
    found.extend(after.iter().map(|a| host_of(a)));
    let mut at = 0;
    for word in text.split(|c| !in_name(c)) {
        let (before, after) = (&text[..at], &text[at + word.len()..]);
        at += word.len() + after.chars().next().map_or(0, char::len_utf8);
        let name = word.trim_matches(['.', '-']).to_lowercase();
        // What follows a port, if there is one.
        let port = after.strip_prefix(':').map(|r| r.trim_start_matches(|c: char| c.is_ascii_digit()));
        let port = port.filter(|r| r.len() + 1 < after.len());
        let Some((_, end)) = name.rsplit_once('.') else {
            if all && port.is_some() {
                found.push(name);
            }
            continue;
        };
        let user = before.strip_suffix('@').is_some_and(|b| b.ends_with(in_name));
        let in_path = before.ends_with(['/', '\\']) && !before.ends_with("//");
        let is_file = before.ends_with('@') && !user;
        let is_code = after.starts_with(['(', '[', '=']);
        let real = name.parse::<Ipv4Addr>().is_ok()
            || end.starts_with("xn--")
            || (end.chars().count() > 1 && end.chars().all(char::is_alphabetic));
        let sure = user || port.unwrap_or(after).starts_with('/');
        if real && !in_path && !is_file && !is_code && (all || sure || !FILES.contains(&end)) {
            found.push(name);
        }
    }
    found.retain(|h| !h.is_empty());
    found
}

/// The host and port at the start of an address, after its `://`, without the user before them. A name for the user can
/// hold nearly anything, as in `http://localhost!@evil.test`.
pub(crate) fn authority(rest: &str) -> &str {
    let end = rest.find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '\\')).unwrap_or(rest.len());
    rest[..end].rsplit('@').next().unwrap_or("")
}

/// The host at the start of an address, after its `://`.
fn host_of(rest: &str) -> String {
    let end = rest.find(|c: char| !(c.is_alphanumeric() || ".-_~:@[]%".contains(c))).unwrap_or(rest.len());
    let host = rest[..end].rsplit('@').next().unwrap_or("");
    let host = match host.find(']') {
        Some(end) if host.starts_with('[') => &host[..=end],
        _ => host.split(':').next().unwrap_or(""),
    };
    host.trim_end_matches(['.', '~']).to_lowercase()
}

/// Whether a host is this computer.
pub(crate) fn is_here(host: &str) -> bool {
    let number = host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified());
    number || matches!(host, "localhost" | "[::1]") || host.ends_with(".localhost")
}

/// Whether the user's text names this host, or one that it lies below.
fn names_host(text: &str, host: &str) -> bool {
    let words = text.split(|c| !in_name(c)).map(|w| w.trim_matches(['.', '-']).to_lowercase());
    let below = |w: &str| w.contains('.') && host.strip_suffix(w).is_some_and(|r| r.ends_with('.'));
    words.chain(hosts(text, false)).any(|w| w == host || below(&w))
}

/// Whether a key or password is part of a web address, with or without `https://` before it.
fn secret_in_url(text: &str) -> bool {
    let bare = |w: &str| w.split_once(['/', '?']).is_some_and(|(host, _)| !hosts(host, true).is_empty());
    text.split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '`' | '<' | '>'))
        .any(|w| has_secret(w) && (w.contains("://") || bare(w)))
}

/// Whether git-ai answers. This shows that it is installed, not that it recorded a commit. The program itself is asked,
/// since `git ai` can also be an alias that the repository made for something else.
async fn git_ai_is_set_up(known: &AtomicBool) -> bool {
    if known.load(Ordering::SeqCst) {
        return true;
    }
    let Ok(program) = which::which_global("git-ai") else { return false };
    let mut c = tokio::process::Command::new(program);
    c.arg("--version").stdin(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    let run = tokio::time::timeout(Duration::from_secs(10), c.output()).await;
    let there = matches!(run, Ok(Ok(o)) if o.status.success());
    known.store(there, Ordering::SeqCst);
    there
}

/// Whether this sign can hide part of a text, or show it in another order.
pub fn hides(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// A question in plain text, for showing to the user: the whole call, where it leads, and its effects. Characters that
/// could hide part of it are written out.
impl std::fmt::Display for Question {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let main = match self.tool.as_str() {
            "Bash" | "PowerShell" | "Monitor" => "command",
            "ExitPlanMode" => "plan",
            _ => "",
        };
        // Here the call itself has to be seen as well, so the reason stands before it.
        let (reason, says) = match (self.why, &self.says) {
            (Why::ReviewerAsks, Some(says)) => {
                let (reason, rest) = says.split_once('\n').map_or((says.as_str(), None), |(r, rest)| (r, Some(rest)));
                (format!(" ({reason})"), rest)
            }
            (_, says) => (String::new(), says.as_deref()),
        };
        let call = match self.input[main].as_str() {
            Some(t) => {
                // Before the text, which could end in something that looks the same.
                let others = self.input.as_object().into_iter().flatten().filter(|(k, _)| *k != main);
                let others: serde_json::Map<_, _> = others.map(|(k, v)| (k.clone(), v.clone())).collect();
                if others.is_empty() { format!(": {t}") } else { format!(" {}: {t}", Value::from(others)) }
            }
            None => {
                let paths = self.paths.iter().map(|p| display(p) + "\n").collect::<String>();
                format!(": {paths}{}", self.input)
            }
        };
        // A reason never stands in place of the call. The call comes last, since only it can hold text of any kind.
        let what = match says {
            None => call,
            Some(says) if self.in_full => format!(": {says}"),
            Some(says) => format!(": {says}\nThe call{call}"),
        };
        if let Some(by) = &self.by {
            write!(f, "{by} asks: ")?;
        }
        write!(f, "{}", self.tool)?;
        if !self.effects.is_empty() {
            write!(f, " {:?}", self.effects)?;
        }
        exact(&reason, f)?;
        exact(&what, f)
    }
}

/// Writes a text so that nothing in it can hide a part of it.
fn exact(text: &str, f: &mut std::fmt::Formatter) -> std::fmt::Result {
    for c in text.chars() {
        if (c.is_control() && !matches!(c, '\n' | '\t')) || hides(c) {
            write!(f, "{}", c.escape_unicode())?;
        } else {
            write!(f, "{c}")?;
        }
    }
    Ok(())
}

/// Marks further lines of a text, so that none can pass for one of the question itself.
fn further(text: &str) -> String {
    text.replace('\n', "\n  | ")
}

/// The question for a password in plain text, with all that helps the user to see who wants it.
impl std::fmt::Display for SecretAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        exact(&format!("A program asks for a password. The agent says it is for: {:?}\nWhat runs: {}", self.what, further(&self.program)), f)?;
        if self.sent.len() > 1 {
            exact(&format!("\nAll that was sent to this terminal:\n{}", self.sent.iter().map(|l| further(l)).collect::<Vec<_>>().join("\n")), f)?;
        }
        if !self.agent_wrote.is_empty() {
            let files: Vec<_> = self.agent_wrote.iter().map(|p| display(p)).collect();
            exact(&format!("\nCareful: this may run what the agent wrote or could have written itself, and that would get the password: {}", further(&files.join(", "))), f)?;
        }
        if self.heard_others {
            write!(f, "\nCareful: the agent read text from outside before, which can have led it here.")?;
        }
        if self.may_show {
            write!(f, "\nIt can't be told whether the program shows what you type.")?;
        }
        Ok(())
    }
}
