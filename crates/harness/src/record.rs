//! The local record: what was asked, said and done, and how long it took. It stays on this computer and the model
//! never sees it. Entries are written by a thread of their own, so that the loop does not wait for the disk.
//!
//! The files hold prompts and file contents in full, so they need the same care as the project itself.

use crate::model::{ModelError, Reply, Stop};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    /// What the model was given before the first message. Training on a session needs it.
    Setup { system: String, tools: Vec<Value> },
    Prompt { text: String },
    /// A message from the harness to the model.
    Notice { text: String },
    /// The conversation was summed up to make room.
    Compacted { summary: String },
    Reply {
        model: String,
        text: String,
        /// The model's reasoning, if the service sends it as plain text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning: Option<String>,
        calls: u64,
        stop: String,
        refused: bool,
        input: u64,
        cached: u64,
        output: u64,
        first_ms: Option<f64>,
        took_ms: f64,
    },
    ModelError { model: String, error: String, took_ms: f64 },
    Tool { name: String, input: Value, output: String, error: bool, took_ms: f64 },
    Refusal { name: String, input: Value, why: String, message: String },
}

impl Entry {
    /// What came of one request to a model.
    pub fn reply(model: &str, result: &Result<Reply, ModelError>, took: Duration) -> Entry {
        let (model, took_ms) = (model.into(), ms(took));
        match result {
            Ok(r) => Entry::Reply {
                model,
                text: r.text.clone(),
                reasoning: r.native.as_ref().and_then(|n| n.value.as_str()).map(String::from),
                calls: r.calls.len() as u64,
                stop: format!("{:?}", r.stop),
                refused: matches!(r.stop, Stop::Refused(_)),
                input: r.usage.input,
                cached: r.usage.cached,
                output: r.usage.output,
                first_ms: r.first.map(ms),
                took_ms,
            },
            Err(e) => Entry::ModelError { model, error: e.to_string(), took_ms },
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Line {
    /// Milliseconds since 1970.
    pub at: u64,
    /// The sub-agent this is about. Nothing for the main agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Arc<str>>,
    #[serde(flatten)]
    pub entry: Entry,
}

/// Entries that may wait for the disk. More than this are dropped and counted.
const WAITING: usize = 10_000;

pub struct Recorder {
    to: Option<SyncSender<Line>>,
    thread: Option<JoinHandle<()>>,
    lost: Arc<AtomicU64>,
}

pub fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Recorder {
    /// Starts a new file in `dir` for this session.
    pub fn to(dir: &Path) -> io::Result<Recorder> {
        static N: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir)?;
        let name = format!("{}-{}-{}.jsonl", now(), std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let file = std::fs::OpenOptions::new().create_new(true).append(true).open(dir.join(name))?;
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
        Ok(Recorder { to: Some(to), thread: Some(thread), lost })
    }

    /// Keeps nothing.
    pub fn off() -> Recorder {
        Recorder { to: None, thread: None, lost: Arc::default() }
    }

    /// Never waits. If the disk can't keep up, the entry is dropped and counted.
    pub fn write(&self, entry: impl FnOnce() -> Entry) {
        self.write_for(None, entry);
    }

    /// The same for a sub-agent.
    pub fn write_for(&self, agent: Option<&Arc<str>>, entry: impl FnOnce() -> Entry) {
        let Some(to) = &self.to else { return };
        if to.try_send(Line { at: now(), agent: agent.cloned(), entry: entry() }).is_err() {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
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

#[derive(Clone, Debug, Default)]
pub struct ToolSummary {
    pub time: Times,
    pub errors: usize,
}

/// Figures over all sessions in a folder.
#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub replies: Times,
    pub first: Times,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub model_errors: usize,
    /// How often a conversation was summed up to make room.
    pub compactions: usize,
    /// Replies in which the model itself refused.
    pub model_refusals: usize,
    pub tools: BTreeMap<String, ToolSummary>,
    /// Tool calls that the harness did not run, by reason.
    pub refusals: BTreeMap<String, usize>,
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
                    Entry::Setup { .. } | Entry::Prompt { .. } | Entry::Notice { .. } => {}
                    Entry::Compacted { .. } => s.compactions += 1,
                    Entry::Reply { refused, input, cached, output, first_ms, took_ms, .. } => {
                        replies.push(took_ms);
                        first.extend(first_ms);
                        s.input_tokens += input;
                        s.cached_tokens += cached;
                        s.output_tokens += output;
                        s.model_refusals += refused as usize;
                    }
                    Entry::ModelError { .. } => s.model_errors += 1,
                    Entry::Tool { name, error, took_ms, .. } => {
                        s.tools.entry(name.clone()).or_default().errors += error as usize;
                        tools.entry(name).or_default().push(took_ms);
                    }
                    Entry::Refusal { why, .. } => *s.refusals.entry(why).or_default() += 1,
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
