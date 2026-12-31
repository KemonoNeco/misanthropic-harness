//! The local record: what was asked, said and done, and how long it took. It stays on this computer and the model
//! never sees it. Entries are written by a thread of their own, so that the loop does not wait for the disk.
//!
//! The files hold prompts and file contents in full, so they need the same care as the project itself. Known keys are
//! hidden in them, and so is what has the form of a key though nobody knows it.

use crate::env::Hidden;
use crate::secrets::{is_key, without_keys};
use crate::model::{Asker, ErrorKind, Giver, ModelError, Reply, Request, Speed, Stop};
use crate::decisions::PartOf;
use crate::place::Place;
use crate::plugin::JUDGE;
use crate::used;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    /// The first line: which session this file is about, and the label of the [place](crate::place) where it was held.
    Session {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<String>,
    },
    Prompt { text: String },
    /// A message from the harness to the model.
    Notice { text: String },
    /// The conversation was summed up to make room.
    Compacted { summary: String },
    Reply {
        model: String,
        text: String,
        calls: u64,
        stop: String,
        refused: bool,
        input: u64,
        /// `None` if the service did not say.
        cached: Option<u64>,
        output: u64,
        first_ms: Option<f64>,
        took_ms: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed: Option<Speed>,
        /// What the request was for, and which try it was, from 1. Older records have neither.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about: Option<About>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<u32>,
        /// The model that answered, and where. `model` is the name by which it was asked, which can stand for several.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<Giver>,
    },
    ModelError { model: String, error: String, took_ms: f64 },
    Tool { name: String, input: Value, output: String, error: bool, took_ms: f64 },
    Refusal { name: String, input: Value, why: String, message: String },
    /// What the reviewer or the user decided about a call. What fixed rules decide is not here.
    Decision {
        by: By,
        decided: Decided,
        name: String,
        input: Value,
        /// The same for each try of the same call, so that a later decision can be found.
        call: String,
        /// Why the user was asked. Nothing for a reviewer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked: Option<String>,
        /// The reason that was given.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<String>,
        /// The model that reviewed, if the reviewer names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// All that a model saw which judged this call, for the reviewer or in the place of the user.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saw: Option<String>,
        took_ms: f64,
    },
    /// A call that went on in the background failed there. Its own entry is older, and only says that it was started.
    FailedLater { name: String, error: String },
}

/// What a request says that nobody waited for any more, such as when the user stops a turn or a time limit is over.
pub(crate) fn stopped() -> ModelError {
    ModelError::new(ErrorKind::Connection, "It was stopped before the reply was there.")
}

/// What a request to a model was for.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum About {
    /// The conversation itself.
    Talk,
    /// Summing it up to make room.
    Summary,
    /// A side task, such as a review. The entry has its name in the place of an agent's.
    Helper,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    Reviewer,
    User,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decided {
    Allowed,
    Blocked,
    /// The reviewer answered, but not with a clear verdict.
    Unclear,
    /// The reviewer could not answer.
    Failed,
    /// No user was there.
    Nobody,
    /// The user gave no answer in time.
    Late,
    /// The reviewer left it to the user.
    Asked,
}

impl Entry {
    /// What came of one request to a model. `attempt` counts the tries of the same request, from 1.
    pub fn reply(model: &str, about: About, attempt: u32, result: &Result<Reply, ModelError>, took: Duration) -> Entry {
        let (model, took_ms) = (model.into(), ms(took));
        match result {
            Ok(r) => Entry::Reply {
                model,
                text: r.text.clone(),
                calls: r.calls.len() as u64,
                stop: format!("{:?}", r.stop),
                refused: matches!(r.stop, Stop::Refused(_)),
                input: r.usage.input,
                cached: r.usage.cached,
                output: r.usage.output,
                first_ms: r.first.map(ms),
                took_ms,
                speed: r.speed,
                about: Some(about),
                attempt: Some(attempt),
                by: r.giver().cloned(),
            },
            Err(e) => Entry::ModelError { model, error: e.to_string(), took_ms },
        }
    }

    /// Takes the keys out with `hide`. All fields are named here, so that a new one is not missed.
    fn hide(&mut self, hide: &dyn Fn(String) -> String) {
        let text = |t: &mut String| *t = hide(std::mem::take(t));
        match self {
            // The harness made the id, and an id with a gap would be of no use. The label has a rule of its own for what stands in it.
            Entry::Session { id: _, place } => place.iter_mut().for_each(text),
            Entry::Prompt { text: t } | Entry::Notice { text: t } | Entry::Compacted { summary: t } => text(t),
            Entry::Reply {
                model, text: said, stop, calls: _, refused: _, input: _, cached: _, output: _, first_ms: _, took_ms: _,
                speed: _, about: _, attempt: _, by,
            } => {
                [model, said, stop].into_iter().for_each(text);
                if let Some(Giver { model, local: _, service, given: _ }) = by {
                    std::iter::once(model).chain(service).for_each(text);
                }
            }
            Entry::ModelError { model, error, took_ms: _ } => [model, error].into_iter().for_each(text),
            Entry::FailedLater { name, error } => [name, error].into_iter().for_each(text),
            Entry::Tool { name, input, output, error: _, took_ms: _ } => {
                [name, output].into_iter().for_each(text);
                hide_in(input, hide);
            }
            Entry::Refusal { name, input, why, message } => {
                [name, why, message].into_iter().for_each(text);
                hide_in(input, hide);
            }
            Entry::Decision { by: _, decided: _, name, input, call: _, asked, said, model, saw, took_ms: _ } => {
                if let Some(s) = saw {
                    *s = without_halves(std::mem::take(s));
                }
                [Some(name), asked.as_mut(), said.as_mut(), model.as_mut(), saw.as_mut()].into_iter().flatten().for_each(text);
                hide_in(input, hide);
            }
        }
    }
}

/// One request to a model, and what came of it.
pub(crate) struct Asked<'a> {
    pub model: &'a str,
    pub about: About,
    /// Counts the tries of the same request, from 1.
    pub attempt: u32,
    pub request: &'a Request<'a>,
    pub result: &'a Result<Reply, ModelError>,
    pub took: Duration,
    /// How many bytes of the reply arrived, also if it broke off.
    pub heard: usize,
}

/// What the main agent of a session is, for the counts of a program with several sessions. See [`Config::counts_as`](crate::session::Config::counts_as).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum CountsAs {
    /// The user talks with it.
    #[default]
    Talk,
    /// What it works as, such as `planner`.
    Named(Arc<str>),
    /// Its [judge](crate::session::Config::judge) works as this, and it only repeats what was said, with no model behind it. Such a reply is
    /// written down, but not counted, since nobody was asked.
    Judge(Arc<str>),
}

impl CountsAs {
    /// How a reply of this agent is marked in the record, if its own name doesn't say what it counts as. Empty if it isn't counted.
    fn mark(&self, agent: Option<&str>, result: &Result<Reply, ModelError>) -> Option<Arc<str>> {
        match (self, agent) {
            (CountsAs::Named(name), None) | (CountsAs::Judge(name), Some(JUDGE)) => Some(name.clone()),
            // Whatever took tokens is counted.
            (CountsAs::Judge(_), None) if result.as_ref().is_ok_and(|r| r.usage.input == 0 && r.usage.output == 0) => Some("".into()),
            _ => None,
        }
    }
}

/// Who asked, as the counts call them. `named` is what the line says that it counts as.
fn role(about: Option<About>, agent: Option<&str>, named: Option<&str>) -> String {
    match (about, agent) {
        (Some(About::Summary), _) => "summaries".into(),
        (Some(About::Helper), Some(name)) => named.unwrap_or(name).into(),
        (_, None) => named.unwrap_or("talk").into(),
        (Some(About::Talk), Some(_)) => "sub-agents".into(),
        (None, Some(_)) => "sub-agents and side tasks".into(),
    }
}

/// Which side of a cut a text is on.
pub(crate) enum Side {
    Before,
    After,
}

/// Leaves out what stands right before and after a cut in a text and can be a part of a key: a word, or lines of a private key.
/// Without the rest of it, nothing would recognise that as one.
pub(crate) fn without_halves(text: String) -> String {
    halves(text, &|_, word, _| if word.len() < 8 { 0 } else { word.len() })
}

/// The same, but `half` says how many bytes beside a cut go. It gets all of the text on that side, and the word at the cut.
pub(crate) fn halves(text: String, half: &dyn Fn(&str, &str, Side) -> usize) -> String {
    const CUT: &str = " bytes were left out here]";
    const HALF: &str = "[a part of a word]";
    let of_key = |c: char| c.is_ascii_alphanumeric() || "+/=_-.:".contains(c);
    // Within a call, the line break stands as an escape.
    let breaks = ["\\n", "\n"];
    let (mut all, mut left) = (String::with_capacity(text.len()), text.as_str());
    while let Some(at) = left.find(CUT) {
        let (before, after) = left.split_at(at + CUT.len());
        let mark = before[..at].rfind('[').filter(|m| before[m + 1..at].bytes().all(|b| b.is_ascii_digit())).unwrap_or(at);
        let mark = breaks.iter().find_map(|b| before[..mark].strip_suffix(b)).map_or(mark, str::len);
        let start = before[..mark].trim_end_matches(of_key).len();
        let gone = half(&before[..mark], &before[start..mark], Side::Before);
        all += &before[..mark - gone];
        if gone > 0 {
            all += HALF;
        }
        all += &before[mark..];
        let line = breaks.iter().find_map(|b| after.strip_prefix(b)).unwrap_or(after);
        all += &after[..after.len() - line.len()];
        // The end of a private key whose beginning is gone.
        let key = line.split_once("-----END ").filter(|(lines, end)| {
            let in_lines = |c: char| of_key(c) || c.is_whitespace() || c == '\\';
            let is_private = end.split("-----").next().is_some_and(|t| t.contains("PRIVATE KEY"));
            is_private && lines.chars().all(in_lines) && !lines.contains("-----BEGIN ")
        });
        let word = line.len() - line.trim_start_matches(of_key).len();
        let gone = key.map_or(0, |(lines, _)| lines.len()).max(half(line, &line[..word], Side::After));
        if gone > 0 {
            all += HALF;
        }
        left = &line[gone..];
    }
    all + left
}

/// The same for each text and number of a JSON value and each name of a field, so that it stays valid JSON.
pub(crate) fn hide_in(v: &mut Value, hide: &dyn Fn(String) -> String) {
    hide_each(v, hide, true);
}

/// The same. Without `pictures`, a text counts as any other, though it seems to be a picture: what a model sends can only look so.
pub(crate) fn hide_each(v: &mut Value, hide: &dyn Fn(String) -> String, pictures: bool) {
    match v {
        Value::String(s) => *s = hide(std::mem::take(s)),
        Value::Number(n) => {
            let n = n.to_string();
            let clean = hide(n.clone());
            if clean != n {
                *v = clean.into();
            }
        }
        Value::Array(all) => all.iter_mut().for_each(|v| hide_each(v, hide, pictures)),
        Value::Object(all) => {
            // A picture can hold the letters of a key by chance, and one that was changed is refused by every service.
            let in_base64 = |d: &str| d.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)) && !is_key(d);
            let picture = pictures
                && all.len() == 2
                && all.get("media").and_then(Value::as_str).is_some_and(|m| m.starts_with("image/"))
                && all.get("data").and_then(Value::as_str).is_some_and(in_base64);
            let one = |(name, mut v): (String, Value)| {
                if !(picture && name == "data") {
                    hide_each(&mut v, hide, pictures);
                }
                (hide(name), v)
            };
            *all = std::mem::take(all).into_iter().map(one).collect();
        }
        Value::Null | Value::Bool(_) => {}
    }
}

#[derive(Deserialize, Serialize)]
struct Line {
    /// Milliseconds since 1970.
    at: u64,
    /// The sub-agent this is about. Nothing for the main agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<Arc<str>>,
    /// What a reply counts as, if `agent` doesn't say so. Empty if no model gave it. A summary
    /// has it too, but counts as that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<Arc<str>>,
    /// The work that it belongs to, such as a goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    part_of: Option<String>,
    /// The labels of who speaks and of what was recalled from elsewhere, in a place that others can read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    labels: Vec<String>,
    #[serde(flatten)]
    entry: Entry,
}

/// Entries that may wait for the disk. More than this are dropped and counted.
const WAITING: usize = 10_000;

pub struct Recorder {
    to: Option<SyncSender<Line>>,
    thread: Option<JoinHandle<()>>,
    lost: Arc<AtomicU64>,
    /// The keys to hide, of each agent that writes here.
    keys: Mutex<Vec<Hidden>>,
    /// The tokens of all requests that are told here, also if nothing is kept.
    used: used::Used,
    /// What the main agent is.
    main: CountsAs,
    /// Where it is written.
    file: Option<PathBuf>,
    place: Option<Place>,
    part_of: PartOf,
}

pub fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Recorder {
    /// Starts a new file in `dir` for this session.
    pub fn to(dir: &Path) -> io::Result<Recorder> {
        static N: AtomicU64 = AtomicU64::new(0);
        // Only for this user, since other users of the computer may not read what is in the files.
        let mut folder = std::fs::DirBuilder::new();
        folder.recursive(true);
        let mut file = std::fs::OpenOptions::new();
        file.create_new(true).append(true);
        #[cfg(unix)]
        {
            std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
            std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
        }
        folder.create(dir)?;
        let name = format!("{}-{}-{}.jsonl", now(), std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let path = std::path::absolute(dir.join(name))?;
        let file = file.open(&path)?;
        let (to, from) = sync_channel::<Line>(WAITING);
        let lost = Arc::new(AtomicU64::new(0));
        let missed = lost.clone();
        let thread = std::thread::Builder::new().name("record".into()).spawn(move || {
            let mut out = BufWriter::new(file);
            let write = |line: &Line, out: &mut BufWriter<_>| {
                let done = serde_json::to_writer(&mut *out, line).is_ok() && out.write_all(b"\n").is_ok();
                if !done {
                    missed.fetch_add(1, Ordering::Relaxed);
                }
            };
            while let Ok(line) = from.recv() {
                let mut batch = 1;
                write(&line, &mut out);
                // Write what is waiting in one go, then hand it to the disk.
                while let Ok(line) = from.try_recv() {
                    batch += 1;
                    write(&line, &mut out);
                }
                if out.flush().is_err() {
                    missed.fetch_add(batch, Ordering::Relaxed);
                }
            }
        })?;
        let mut new = Recorder::off();
        (new.to, new.thread, new.lost, new.file) = (Some(to), Some(thread), lost, Some(path));
        Ok(new)
    }

    /// Keeps nothing.
    pub fn off() -> Recorder {
        let (keys, used, main) = (Mutex::default(), used::Used::default(), CountsAs::Talk);
        Recorder { to: None, thread: None, lost: Arc::default(), keys, used, main, file: None, place: None, part_of: PartOf::default() }
    }

    /// The file that it writes to.
    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// Says which session this is, where it is held and what it works on.
    pub(crate) fn about(mut self, session: &str, place: Option<Place>, part_of: PartOf) -> Recorder {
        self.write(|| Entry::Session { id: session.into(), place: place.as_ref().map(|p| p.label().into()) });
        (self.place, self.part_of) = (place, part_of);
        self
    }

    /// What the main agent is that writes here.
    pub(crate) fn of(mut self, main: CountsAs) -> Recorder {
        // In a line, an empty name says that nobody was asked.
        self.main = match main {
            CountsAs::Named(name) if name.is_empty() => CountsAs::Talk,
            CountsAs::Judge(name) if name.is_empty() => CountsAs::Judge(JUDGE.into()),
            main => main,
        };
        self
    }

    /// Hides these keys in all entries from here on, also those that become known later.
    pub(crate) fn hides(&self, keys: &Hidden) {
        let mut all = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if !all.iter().any(|k| k.same(keys)) {
            all.push(keys.clone());
        }
    }

    /// Never waits. If the disk can't keep up, the entry is dropped and counted.
    pub fn write(&self, entry: impl FnOnce() -> Entry) {
        self.write_for(None, entry);
    }

    /// The same for a sub-agent.
    pub fn write_for(&self, agent: Option<&Arc<str>>, entry: impl FnOnce() -> Entry) {
        self.write_as(agent, None, entry);
    }

    fn write_as(&self, agent: Option<&Arc<str>>, role: Option<Arc<str>>, entry: impl FnOnce() -> Entry) {
        let Some(to) = &self.to else { return };
        let mut entry = entry();
        self.keys.lock().unwrap_or_else(PoisonError::into_inner).iter().for_each(|k| entry.hide(&|t| k.hide(t)));
        entry.hide(&without_keys);
        let labels = self.place.as_ref().filter(|p| p.is_shared()).map(Place::labels).unwrap_or_default();
        if to.try_send(Line { at: now(), agent: agent.cloned(), role, part_of: self.part_of.now(), labels, entry }).is_err() {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Counts a request to a model and writes it down. All requests of a session come here.
    pub(crate) fn asked(&self, who: Option<&Arc<str>>, a: Asked) {
        let agent = who.map(|name| &**name);
        let named = self.main.mark(agent, a.result);
        if named.as_deref() != Some("") {
            self.used.add(role(Some(a.about), agent, named.as_deref()), a.request, a.result, a.heard);
        }
        self.write_as(who, named, || Entry::reply(a.model, a.about, a.attempt, a.result, a.took));
    }

    pub(crate) fn used(&self) -> used::Used {
        self.used.clone()
    }

    /// How many entries could not be kept, at most.
    pub fn lost(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }
}

impl Drop for Recorder {
    /// Waits until everything is written.
    fn drop(&mut self) {
        self.to = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Where a reviewer's model is counted when the session doesn't ask it itself, and as what. It does not keep the record open, so what
/// is answered after the end of the session is missing in it.
#[derive(Clone)]
pub struct Counts {
    record: Weak<Recorder>,
    role: Arc<str>,
}

tokio::task_local! {
    /// Whether the request that runs now is in the record already.
    static COUNTED: Cell<bool>;
}

impl fmt::Debug for Counts {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Counts({})", self.role)
    }
}

impl Counts {
    pub(crate) fn of(record: &Arc<Recorder>, role: &str) -> Counts {
        Counts { record: Arc::downgrade(record), role: role.into() }
    }

    pub(crate) fn named(self, role: &str) -> Counts {
        Counts { role: role.into(), ..self }
    }

    /// The request that runs now is written down by whoever says this.
    pub(crate) fn is_done() {
        let _ = COUNTED.try_with(|c| c.set(true));
    }

    /// Does this one request to the model with this name, and writes down what it took, if it runs for a session and nobody else
    /// does that.
    pub(crate) async fn one(
        model: String,
        request: Request<'_>,
        ask: impl Future<Output = Result<Reply, ModelError>>,
    ) -> Result<Reply, ModelError> {
        let Some(to) = Asker::now().and_then(|a| a.counts) else { return ask.await };
        let start = Instant::now();
        let asked = async {
            let mut open = Open(Some(|result: &Result<Reply, ModelError>| {
                if let Some(record) = to.record.upgrade().filter(|_| !COUNTED.with(Cell::get)) {
                    let (model, request, took) = (model.as_str(), &request, start.elapsed());
                    record.asked(Some(&to.role), Asked { model, about: About::Helper, attempt: 1, request, result, took, heard: 0 });
                }
            }));
            let reply = ask.await;
            open.ends(&reply);
            reply
        };
        COUNTED.scope(Cell::new(false), asked).await
    }
}

/// A request on its way. If it is dropped before it ends, it counts as failed: it took tokens, and nobody knows how many.
pub(crate) struct Open<F: FnMut(&Result<Reply, ModelError>)>(pub Option<F>);

impl<F: FnMut(&Result<Reply, ModelError>)> Open<F> {
    pub fn ends(&mut self, how: &Result<Reply, ModelError>) {
        if let Some(mut told) = self.0.take() {
            told(how);
        }
    }
}

impl<F: FnMut(&Result<Reply, ModelError>)> Drop for Open<F> {
    fn drop(&mut self) {
        if self.0.is_some() {
            self.ends(&Err(stopped()));
        }
    }
}

/// Times in milliseconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Times {
    pub count: usize,
    pub median: f64,
    pub p95: f64,
}

impl Times {
    fn of(mut all: Vec<f64>) -> Times {
        all.sort_by(f64::total_cmp);
        let at = |q: f64| all.get(((all.len() as f64 * q).ceil() as usize).max(1) - 1).copied().unwrap_or(0.0);
        Times { count: all.len(), median: at(0.5), p95: at(0.95) }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolSummary {
    pub time: Times,
    /// Calls that failed, also those that did so later in the background.
    pub errors: usize,
    /// Calls that did not run, such as those that were declined or blocked.
    pub not_run: usize,
}

/// The tokens that one role took.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tokens {
    pub replies: usize,
    pub input: u64,
    /// What of the input came from the cache, as far as services said so.
    pub cached: u64,
    pub output: u64,
    /// Replies whose service did not count, so that their tokens are missing here.
    pub uncounted: usize,
}

impl Tokens {
    fn add(&mut self, input: u64, cached: Option<u64>, output: u64) {
        self.replies += 1;
        self.input += input;
        self.cached += cached.unwrap_or(0);
        self.output += output;
        // No request is without input.
        self.uncounted += (input == 0) as usize;
    }
}

impl fmt::Display for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} in, ", self.input)?;
        if self.cached > 0 {
            write!(f, "{} of them from the cache, ", self.cached)?;
        }
        write!(f, "{} out", self.output)?;
        match self.uncounted {
            0 => Ok(()),
            1 => write!(f, ", and 1 reply whose service did not count"),
            n => write!(f, ", and {n} replies whose service did not count"),
        }
    }
}

/// How one model did at one kind of work.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Work {
    pub replies: usize,
    /// Replies that came only after another try.
    pub retried: usize,
    /// Replies whose service said how much came from its cache, their input, and what of that came from there.
    pub cache_told: usize,
    pub input: u64,
    pub cached: u64,
    /// Replies whose server said how fast it was, and all of their tokens and times together.
    pub speed_told: usize,
    pub speed: Speed,
}

impl Work {
    fn add(&mut self, input: u64, cached: Option<u64>, speed: Option<Speed>, again: bool) {
        self.replies += 1;
        self.retried += again as usize;
        // No request is without input, so a service that names none has not counted.
        if let Some(cached) = cached.filter(|_| input > 0) {
            self.cache_told += 1;
            self.input += input;
            self.cached += cached.min(input);
        }
        if let Some(s) = speed {
            let sum = |a: Option<u64>, b: Option<u64>| a.map_or(b, |a| Some(a + b.unwrap_or(0)));
            let all = &mut self.speed;
            self.speed_told += 1;
            *all = Speed {
                read: all.read + s.read,
                read_ms: all.read_ms + s.read_ms,
                wrote: all.wrote + s.wrote,
                wrote_ms: all.wrote_ms + s.wrote_ms,
                drafted: sum(all.drafted, s.drafted),
                accepted: sum(all.accepted, s.accepted),
            };
        }
    }
}

/// `part` of `all` in percent.
fn share(part: u64, all: u64) -> Option<f64> {
    (all > 0).then(|| part as f64 * 100.0 / all as f64)
}

impl fmt::Display for Work {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let told = |n: usize| match n {
            n if n == self.replies => String::new(),
            n => format!(" (told for {n} of {})", self.replies),
        };
        write!(f, "{} {}", self.replies, if self.replies == 1 { "reply" } else { "replies" })?;
        if self.retried > 0 {
            write!(f, ", {} after another try", self.retried)?;
        }
        if self.speed_told == 0 {
            write!(f, "; speed not known")?;
        } else {
            let rate = |r: Option<f64>| r.map_or("nothing".into(), |r| format!("{r:.1} tokens/s"));
            write!(f, "; reads {}, writes {}{}", rate(self.speed.reads()), rate(self.speed.writes()), told(self.speed_told))?;
        }
        match share(self.cached, self.input) {
            Some(s) => write!(f, "; {s:.0}% of the input from the cache{}", told(self.cache_told))?,
            None => write!(f, "; cache not known")?,
        }
        if let Some(s) = share(self.speed.accepted.unwrap_or(0), self.speed.drafted.unwrap_or(0)) {
            write!(f, "; {s:.0}% of the guessed tokens were right")?;
        }
        Ok(())
    }
}

/// Figures over all sessions in a folder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub replies: Times,
    pub first: Times,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    /// By model, and by what it worked at: `talk` or what the session [is for](crate::session::Config::counts_as), `summaries`,
    /// `sub-agents` or the name of a side task.
    pub work: BTreeMap<(String, String), Work>,
    /// The tokens by role, whatever model it had: the same names as in `work`. Together they are the three figures above.
    pub roles: BTreeMap<String, Tokens>,
    /// Requests that failed, or were stopped before the reply was there.
    pub model_errors: usize,
    /// How often a conversation was summed up to make room.
    pub compactions: usize,
    /// Replies in which the model itself refused.
    pub model_refusals: usize,
    pub tools: BTreeMap<String, ToolSummary>,
    /// Tool calls that the harness did not run, by reason.
    pub refusals: BTreeMap<String, usize>,
    /// What the reviewer decided, and how often.
    pub reviews: BTreeMap<Decided, usize>,
    /// Lines that could not be read, such as one cut short by a power failure.
    pub unreadable: usize,
}

impl Summary {
    pub fn read(dir: &Path) -> io::Result<Summary> {
        Summary::between(dir, 0, u64::MAX)
    }

    /// Only entries from `from` up to `to`, in milliseconds since 1970. Two calls compare two periods.
    pub fn between(dir: &Path, from: u64, to: u64) -> io::Result<Summary> {
        let mut s = Summary::default();
        let (mut replies, mut first) = (vec![], vec![]);
        let mut tools: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        for file in std::fs::read_dir(dir)? {
            let path = file?.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            for line in BufReader::new(std::fs::File::open(path)?).split(b'\n') {
                let Ok(line) = serde_json::from_slice::<Line>(&line?) else {
                    s.unreadable += 1;
                    continue;
                };
                if line.at < from || line.at >= to {
                    continue;
                }
                match line.entry {
                    Entry::Reply { .. } if line.role.as_deref() == Some("") => {}
                    Entry::Session { .. } | Entry::Prompt { .. } | Entry::Notice { .. } => {}
                    Entry::Compacted { .. } => s.compactions += 1,
                    Entry::Reply { model, refused, input, cached, output, first_ms, took_ms, speed, about, attempt, .. } => {
                        // Before there were attempts, 0 was also written when the service did not say.
                        let cached = cached.filter(|n| *n > 0 || attempt.is_some());
                        let at = role(about, line.agent.as_deref(), line.role.as_deref());
                        s.roles.entry(at.clone()).or_default().add(input, cached, output);
                        s.work.entry((model, at)).or_default().add(input, cached, speed, attempt.is_some_and(|n| n > 1));
                        replies.push(took_ms);
                        first.extend(first_ms);
                        s.input_tokens += input;
                        s.cached_tokens += cached.unwrap_or(0);
                        s.output_tokens += output;
                        s.model_refusals += refused as usize;
                    }
                    Entry::ModelError { .. } => s.model_errors += 1,
                    Entry::Tool { name, error, took_ms, .. } => {
                        s.tools.entry(name.clone()).or_default().errors += error as usize;
                        tools.entry(name).or_default().push(took_ms);
                    }
                    Entry::FailedLater { name, .. } => s.tools.entry(name).or_default().errors += 1,
                    Entry::Refusal { name, why, .. } => {
                        s.tools.entry(name).or_default().not_run += 1;
                        *s.refusals.entry(why).or_default() += 1;
                    }
                    Entry::Decision { by: By::Reviewer, decided, .. } => *s.reviews.entry(decided).or_default() += 1,
                    Entry::Decision { by: By::User, .. } => {}
                }
            }
        }
        for (name, times) in tools {
            s.tools.entry(name).or_default().time = Times::of(times);
        }
        (s.replies, s.first) = (Times::of(replies), Times::of(first));
        Ok(s)
    }
}

/// The tokens of each role, and how often each tool ran and failed.
pub struct Used<'a>(&'a Summary);

impl Summary {
    /// Only these counts, for a report that has more to say.
    pub fn used(&self) -> Used<'_> {
        Used(self)
    }
}

impl fmt::Display for Used<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let s = self.0;
        if !s.roles.is_empty() {
            write!(f, "\nTokens by role:")?;
            let mut all = Tokens::default();
            for (role, t) in &s.roles {
                write!(f, "\n  {role}: {t}")?;
                all = Tokens {
                    replies: all.replies + t.replies,
                    input: all.input + t.input,
                    cached: all.cached + t.cached,
                    output: all.output + t.output,
                    uncounted: all.uncounted + t.uncounted,
                };
            }
            write!(f, "\n  all: {all}")?;
        }
        if !s.tools.is_empty() {
            write!(f, "\nTools:")?;
        }
        for (name, t) in &s.tools {
            write!(f, "\n  {name}: {} {}", t.time.count, if t.time.count == 1 { "call" } else { "calls" })?;
            for (n, what) in [(t.errors, "failed"), (t.not_run, "not run")] {
                if n > 0 {
                    write!(f, ", {n} {what}")?;
                }
            }
        }
        Ok(())
    }
}

/// How fast the models were and what came from the cache, the tokens of each role, and how often each tool ran and failed.
impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.work.is_empty() {
            write!(f, "There are no replies in the record.")?;
        }
        let mut last = None;
        for ((model, at), work) in &self.work {
            if last != Some(model) {
                write!(f, "{}{model}", if last.is_some() { "\n" } else { "" })?;
                last = Some(model);
            }
            write!(f, "\n  {at}: {work}")?;
        }
        write!(f, "{}", self.used())?;
        if self.model_errors > 0 {
            write!(f, "\nRequests that failed: {}, with those that were stopped. No service said what they took", self.model_errors)?;
        }
        if self.compactions > 0 {
            write!(f, "\nConversations summed up: {}", self.compactions)?;
        }
        if self.unreadable > 0 {
            write!(f, "\nLines that can't be read: {}", self.unreadable)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_stands_at_a_cut_and_can_be_half_a_key_is_left_out() {
        let cut = |a: &str, b: &str| format!("{a}\n[12 bytes were left out here]\n{b}");
        let half = "[a part of a word]";
        for (a, b, to) in [
            ("the end", "of it", ("the end", "of it")),
            ("k=hunter2hunter", "2hunter2 and", (half, &format!("{half} and"))),
            ("say \"sk-a1b2a1b2", "x", (&format!("say \"{half}"), "x")),
            ("", "Zm9vZm9v\nZm9v\n-----END RSA PRIVATE KEY----- \u{e9}", ("", &format!("{half}-----END RSA PRIVATE KEY----- \u{e9}"))),
            ("a", "b -----BEGIN PRIVATE KEY----- x -----END PRIVATE KEY-----", ("a", "b -----BEGIN PRIVATE KEY----- x -----END PRIVATE KEY-----")),
        ] {
            assert_eq!(without_halves(cut(a, b)), cut(to.0, to.1), "{a:?} {b:?}");
            // As it stands in a call, twice.
            let json = |a: &str, b: &str| cut(a, b).replace('\n', "\\n");
            assert_eq!(without_halves(json(a, b) + " \u{e9} " + &json(a, b)), json(to.0, to.1) + " \u{e9} " + &json(to.0, to.1), "{a:?} {b:?}");
        }
        for same in ["", " bytes were left out here]", "[ bytes were left out here]", "[x bytes were left out here]\u{e9}", "\n[1 bytes were left out here]\n"] {
            assert_eq!(without_halves(same.into()), same);
        }
    }
}
