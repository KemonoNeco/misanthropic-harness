//! The core loop: ask the model, run the tools it calls, give it the results, until it answers.

use crate::guard::{Cleared, Guard, Refused};
use crate::model::{end_mark, stopped, ErrorKind, Message, Model, ModelError, Reply, Request, Stop, ToolCall, ToolResult};
use crate::record::{ms, Entry, Recorder};
use crate::tools::jobs::Jobs;
use crate::tools::worktree::Place;
use crate::tools::{cut, Spec, Tool};
use futures::stream::{FuturesUnordered, StreamExt};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;
use tokio::sync::mpsc::UnboundedReceiver;

#[derive(Clone, Debug)]
pub struct Options {
    pub system: String,
    /// The most tokens for each reply. Unset, the service decides, which suits models of any size. Claude's service
    /// needs a number and gets 32,000 then.
    pub max_output: Option<u32>,
    /// Replies per turn, as a stop for a model that loops.
    pub max_steps: u32,
    /// Sums up the conversation before a request of about this many tokens. Set it below what the model can hold, with
    /// room for its reply. Without it, that only happens when the service rejects a conversation with large results.
    pub compact_at: Option<u64>,
}

impl Default for Options {
    fn default() -> Options {
        Options { system: String::new(), max_output: None, max_steps: 200, compact_at: None }
    }
}

const SUM_UP: &str = "Sum up this conversation so that you can go on with the work from the summary alone. Include what I \
    asked for and any limits I set, what was done and decided and why, files with full paths, errors and how they were \
    solved, and the exact next step. Answer with the summary only, and call no tools.";
/// Bytes of the user's own messages that stay after summing up, and how many messages.
const USER_WORDS: usize = 40_000;
const USER_MESSAGES: usize = 200;
/// Bytes of notices that the model is told at once.
const NEWS: usize = 100_000;
/// What a result is cut to when the service does not take the conversation.
const LARGE: usize = 2_000;
/// For guessing the size of text that no service has counted yet.
const BYTES_PER_TOKEN: usize = 3;
/// What a picture counts as.
const PICTURE_BYTES: usize = 1_500 * BYTES_PER_TOKEN;
const INTERRUPTED: &str = "The call was interrupted. It may have done part of its work.";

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
    StepLimit,
}

/// Something about a reply that the model can't see in the conversation.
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
}

impl Drop for AtWork {
    fn drop(&mut self) {
        let Some(ToolCall { name, input, .. }) = self.call.take() else { return };
        let took_ms = ms(self.since.elapsed());
        let entry = || Entry::Tool { name, input, output: INTERRUPTED.into(), error: true, took_ms };
        self.record.write_for(self.agent.as_ref(), entry);
    }
}

/// Cuts a text in the middle if it is longer than `most`, and says so.
pub(crate) fn shorten(text: &str, most: usize) -> String {
    if text.len() <= most {
        return text.into();
    }
    let (start, end) = (cut(text, most / 2), &text[text.ceil_char_boundary(text.len() - most / 2)..]);
    format!("{start}\n[{} bytes were left out here]\n{end}", text.len() - start.len() - end.len())
}

/// The user's messages, oldest first. The longest are cut if there is too little room, so that none hides another.
fn in_short(words: &[String]) -> String {
    let older = words.len().saturating_sub(USER_MESSAGES);
    let words = &words[older..];
    let mut sizes: Vec<_> = words.iter().map(String::len).collect();
    sizes.sort();
    // What one message may take: an equal share, and what shorter ones leave of theirs.
    let (mut most, mut room) = (USER_WORDS, USER_WORDS);
    for (i, size) in sizes.iter().enumerate() {
        most = room / (sizes.len() - i);
        if *size > most {
            break;
        }
        room -= size;
    }
    let left_out = (older > 0).then(|| format!("[{older} older messages were left out]"));
    let all: Vec<_> = left_out.into_iter().chain(words.iter().map(|w| shorten(w, most))).collect();
    all.join("\n---\n")
}

/// Leaves out pictures, and if `short` most of each long result. A summary can do without them.
fn lighten(m: &mut Message, short: bool) {
    let Message::Results(all) = m else { return };
    for r in all {
        if !std::mem::take(&mut r.images).is_empty() {
            r.text.push_str("\n[Its pictures were left out]");
        }
        if short {
            r.text = shorten(&r.text, LARGE);
        }
    }
}

/// About how much room a message takes. A reply whose tokens were counted is part of that count.
fn bytes(m: &Message) -> usize {
    match m {
        Message::User(t) | Message::Note(t) => t.len(),
        Message::Assistant(r) if r.usage.input > 0 => 0,
        Message::Assistant(r) => r.text.len() + r.calls.iter().map(|c| c.input.to_string().len()).sum::<usize>(),
        Message::Results(all) => all.iter().map(|r| r.text.len() + r.images.len() * PICTURE_BYTES).sum(),
    }
}

pub struct Agent {
    model: Arc<dyn Model>,
    /// Where the rest of the session looks for its model, and the worktree it is in. Only the main agent has these.
    session: Option<(Slot, Place)>,
    tools: Vec<Arc<dyn Tool>>,
    specs: Vec<Spec>,
    guard: Guard,
    record: Arc<Recorder>,
    /// The name of a sub-agent.
    name: Option<Arc<str>>,
    /// Only ever added to until it is summed up, so that a service can reuse its cache of the earlier part.
    messages: Vec<Message>,
    /// Each message that the user sent, as it was. After summing up, they are taken from here.
    words: Vec<String>,
    /// The calls of the last reply, until the model gets their results.
    open: Vec<Open>,
    replies: u64,
    /// The size of the last request with its reply, as the service counted it, and how many messages that request had.
    tokens: u64,
    counted: usize,
    /// Below this many tokens, summing up is not tried again.
    next_try: u64,
    /// The first message is a summary.
    summed: bool,
    /// What the model has to know about its last reply.
    halted: Option<Halted>,
    /// What it was told of that. It stands in the conversation as notices.
    told: Vec<Halted>,
    /// News from background tasks. The tasks stop when the agent goes away.
    news: Option<News>,
    /// News that the model has not been told yet.
    untold: Vec<String>,
    pub options: Options,
}

impl Agent {
    pub fn new(
        model: Arc<dyn Model>,
        tools: Vec<Arc<dyn Tool>>,
        guard: Guard,
        record: impl Into<Arc<Recorder>>,
        options: Options,
    ) -> Agent {
        let specs = tools.iter().filter(|t| !t.deferred()).map(|t| t.spec().clone()).collect();
        Agent {
            model,
            tools,
            specs,
            guard,
            record: record.into(),
            session: None,
            name: None,
            messages: vec![],
            words: vec![],
            open: vec![],
            replies: 0,
            tokens: 0,
            counted: 0,
            next_try: 0,
            summed: false,
            halted: None,
            told: vec![],
            news: None,
            untold: vec![],
            options,
        }
    }

    /// Marks this as a sub-agent: what it is told comes from another agent and never counts as the user's word.
    pub fn sub_agent(mut self, name: &str) -> Agent {
        self.name = Some(name.into());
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

    /// The worktree that the agent is in. If it is still in one at the end, the user should hear of it, since nothing
    /// removes it.
    pub fn worktree(&self) -> Option<PathBuf> {
        let (_, place) = self.session.as_ref()?;
        let place = place.lock().unwrap_or_else(PoisonError::into_inner);
        place.as_ref().map(|t| t.path().into())
    }

    /// Waits until there is news from a background task. Then `go_on` tells the model. Waits for ever if nothing runs,
    /// and before the user's first message, since the model should not start on its own.
    pub async fn notice(&mut self) {
        if self.messages.is_empty() {
            return std::future::pending().await;
        }
        if !self.untold.is_empty() {
            return;
        }
        match &mut self.news {
            Some(n) => match n.from.recv().await {
                Some(t) => self.untold.push(t),
                None => std::future::pending().await,
            },
            None => std::future::pending().await,
        }
    }

    fn tell_news(&mut self) {
        while let Some(t) = self.news.as_mut().and_then(|n| n.from.try_recv().ok()) {
            self.untold.push(t);
        }
        let mut news = std::mem::take(&mut self.untold);
        let mut room = self.options.compact_at.map_or(NEWS, |t| NEWS.min(t as usize));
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
        self.guard.saw(&text);
        self.log(|| Entry::Notice { text: text.clone() });
        self.messages.push(Message::Note(text));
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
        self.untell(self.unanswered(), |h| h.stopped);
        self.model = model;
    }

    /// Sends a message from the user and works until the turn ends. `heard` gets the text as it arrives.
    pub async fn say(&mut self, text: &str, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Ended, ModelError> {
        self.close_open_calls();
        if self.name.is_none() {
            self.guard.new_turn(text);
        }
        self.tell_halt();
        self.log(|| Entry::Prompt { text: text.into() });
        self.words.push(text.into());
        self.messages.push(Message::User(text.into()));
        self.go_on(heard).await
    }

    /// Takes the user's last message out of the conversation, if nothing answered it yet. For one that the service
    /// rejects, because it is too long for example: every later request would hold it too.
    pub fn take_back(&mut self) -> Option<String> {
        let open = self.unanswered();
        let last = open + self.messages[open..].iter().rposition(|m| matches!(m, Message::User(_)))?;
        let text = self.words.pop()?;
        if self.name.is_none() {
            self.guard.take_back(&text);
        }
        // A notice before the message is about an earlier one.
        self.untell(last, |_| true);
        self.leave_out(last);
        self.halted = None;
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
        self.counted -= (at < self.counted) as usize;
    }

    /// Goes on with a turn that stopped on an error or a limit. Tools that already ran are not run again.
    pub async fn go_on(&mut self, heard: &mut (dyn FnMut(&str) + Send)) -> Result<Ended, ModelError> {
        self.close_open_calls();
        self.tell_halt();
        self.tell_news();
        // Services want the last word to be someone else's.
        if let Some(Message::Assistant(_)) = self.messages.last() {
            self.note("Go on from where you stopped.".into());
        }
        for _ in 0..self.options.max_steps {
            self.tell_news();
            let full = |a: &Agent| a.options.compact_at.is_some_and(|most| a.size() >= most);
            if full(self) && self.size() >= self.next_try {
                // If that fails, the long conversation goes on. The service will say when it is too long.
                self.sum_up(false).await;
            }
            let mut reply = match self.ask(None, heard).await {
                Err(e) if e.kind == ErrorKind::Rejected && (full(self) || self.holds_large_results()) => {
                    if !self.sum_up(true).await {
                        return Err(e);
                    }
                    self.ask(None, heard).await?
                }
                r => r?,
            };
            let stop = std::mem::take(&mut reply.stop);
            if stop != Stop::Tools {
                self.halted = Halted::new(&reply, &stop);
                // Such calls may be incomplete. They must not run, and services reject calls without results.
                if !reply.calls.is_empty() {
                    reply.calls.clear();
                    reply.native = None;
                }
                let text = reply.text.clone();
                if !matches!(stop, Stop::Refused(_)) && !text.trim().is_empty() {
                    self.messages.push(Message::Assistant(reply));
                }
                return Ok(match stop {
                    Stop::Refused(why) => Ended::Refused(why),
                    Stop::MaxTokens => Ended::CutOff,
                    Stop::Done | Stop::Tools => Ended::Answer(text),
                });
            }
            let calls = reply.calls.clone();
            self.messages.push(Message::Assistant(reply));
            self.run(calls).await;
            self.close_open_calls();
        }
        Ok(Ended::StepLimit)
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
        let Some(Message::Assistant(r)) = self.messages.last() else { return };
        if r.calls.is_empty() {
            return;
        }
        let failed = |c: &ToolCall, why: &str| ToolResult { id: c.id.clone(), text: why.into(), error: true, images: vec![] };
        let mut open = std::mem::take(&mut self.open).into_iter();
        let one = |c| match open.next() {
            Some(Open::Done(r)) => r,
            Some(Open::Started) => failed(c, INTERRUPTED),
            Some(Open::Waits) | None => failed(c, "The turn was stopped before this call, so it did not start."),
        };
        let results = r.calls.iter().map(one).collect();
        self.messages.push(Message::Results(results));
    }

    /// About how many tokens the next request takes.
    fn size(&self) -> u64 {
        self.tokens + (self.messages[self.counted..].iter().map(bytes).sum::<usize>() / BYTES_PER_TOKEN) as u64
    }

    fn holds_large_results(&self) -> bool {
        let large = |r: &ToolResult| r.text.len() > LARGE || !r.images.is_empty();
        self.messages.iter().any(|m| matches!(m, Message::Results(all) if all.iter().any(large)))
    }

    /// Replaces the conversation by a summary and the user's own words. Says whether that worked. If not, everything
    /// stays as it was. With `short`, the summary is made from a copy whose long results are cut.
    async fn sum_up(&mut self, short: bool) -> bool {
        // A message that was not answered yet stays as it is.
        let answered = self.messages.iter().rposition(|m| matches!(m, Message::Assistant(_) | Message::Results(_)));
        let Some(old) = answered.map(|i| i + 1) else { return false };
        // On a copy, since the turn may be dropped before the summary is there.
        let mut talk = self.messages[..old].to_vec();
        talk.iter_mut().for_each(|m| lighten(m, short));
        talk.push(Message::User(SUM_UP.into()));
        let reply = self.ask(Some(&talk), &mut |_| {}).await;
        let summary = reply.ok().filter(|r| r.stop == Stop::Done && !r.text.trim().is_empty()).map(|r| r.text);
        let done = summary.is_some();
        if let Some(summary) = summary {
            self.replace(old, summary);
        }
        // Once the conversation has grown clearly.
        self.next_try = self.size() + self.size() / 10;
        done
    }

    fn replace(&mut self, old: usize, summary: String) {
        let unanswered = self.messages[old..].iter().filter(|m| matches!(m, Message::User(_))).count();
        let said = in_short(&self.words[..self.words.len() - unanswered]);
        let mark = end_mark(&summary);
        let text = format!(
            "[The conversation so far was summed up to make room. The files and results in it are no longer visible to you.]\n\n\
             My messages so far, oldest first:\n{said}\n\nYour summary, up to the mark {mark}:\n{summary}\n[{mark}]"
        );
        self.log(|| Entry::Compacted { summary });
        self.messages.splice(..old, [Message::User(text)]);
        (self.tokens, self.counted) = (0, 0);
        self.summed = true;
    }

    /// Asks about the conversation, or about `other` instead.
    async fn ask(
        &mut self,
        other: Option<&[Message]>,
        heard: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Reply, ModelError> {
        let request = Request {
            system: &self.options.system,
            tools: &self.specs,
            messages: other.unwrap_or(&self.messages),
            max_output: self.options.max_output,
        };
        let start = Instant::now();
        let mut pass = |t: &str| heard(t);
        let result = self.model.reply(request, &mut pass).await;
        let took = start.elapsed();
        self.replies += 1;
        // Some services don't count.
        if let Some(r) = result.as_ref().ok().filter(|r| other.is_none() && r.usage.input > 0) {
            // The first count after a summary says how much is left with the system prompt and the tools.
            let first = self.summed && self.tokens == 0;
            (self.tokens, self.counted) = (r.usage.input + r.usage.output, self.messages.len());
            if first {
                self.next_try = self.tokens + self.tokens / 10;
            }
        }
        self.log(|| Entry::reply(self.model.name(), &result, took));
        result
    }

    /// Runs calls in order. Neighbours that only read run at the same time. What they gave stands in `open`, where it is
    /// safe if the turn is dropped.
    async fn run(&mut self, calls: Vec<ToolCall>) {
        self.open = calls.iter().map(|_| Open::Waits).collect();
        let mut ready = Vec::new();
        for (i, call) in calls.into_iter().enumerate() {
            let tool = self.tools.iter().find(|t| t.spec().name == call.name).cloned();
            let parallel = tool.as_ref().is_some_and(|t| t.parallel());
            if !parallel {
                self.finish(&mut ready).await;
            }
            let cleared = match tool {
                Some(t) => self.guard.clear(t, &call, self.replies).await,
                None => {
                    let names: Vec<_> = self.specs.iter().map(|s| s.name.as_str()).collect();
                    let message = format!("There is no tool called {}. The tools are: {}.", call.name, names.join(", "));
                    Err(Refused { kind: "unknown tool", message })
                }
            };
            match cleared {
                Ok(c) => ready.push((i, call, c)),
                Err(Refused { kind, message }) => {
                    let ToolCall { id, name, input } = call;
                    self.log(|| Entry::Refusal { name, input, why: kind.into(), message: message.clone() });
                    self.open[i] = Open::Done(ToolResult { id, text: message, error: true, images: vec![] });
                }
            }
            if !parallel {
                self.finish(&mut ready).await;
            }
        }
        self.finish(&mut ready).await;
    }

    async fn finish(&mut self, ready: &mut Vec<(usize, ToolCall, Cleared)>) {
        let mut at_work = FuturesUnordered::new();
        for (i, call, cleared) in ready.drain(..) {
            self.open[i] = Open::Started;
            let (agent, record) = (self.name.clone(), self.record.clone());
            let call = AtWork { call: Some(call), since: Instant::now(), agent, record };
            at_work.push(async move {
                let done = cleared.run().await;
                (i, call, done)
            });
        }
        while let Some((i, mut call, done)) = at_work.next().await {
            let Some(ToolCall { id, name, input }) = call.call.take() else { continue };
            let took_ms = ms(done.took);
            let out = self.guard.finished(done);
            self.log(|| Entry::Tool { name, input, output: out.text.clone(), error: out.error, took_ms });
            for (name, _) in &out.loaded {
                let new = self.tools.iter().find(|t| t.spec().name == *name).map(|t| t.spec().clone());
                self.specs.extend(new.filter(|s| self.specs.iter().all(|old| old.name != s.name)));
            }
            self.open[i] = Open::Done(ToolResult { id, text: out.text, error: out.error, images: out.images });
        }
    }
}
