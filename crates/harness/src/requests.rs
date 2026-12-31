//! Keeps each request to a model exactly as it went out, and what came back, to find out why a model did what it did. Off unless
//! the program turns it on for its user, see [`Config::requests`](crate::session::Config::requests).
//!
//! These files hold whole conversations. So they lie outside the project, only the user can open them, no agent can read them,
//! and each goes after a set time. Its name says when, so that the next start can still delete it if no program ran then.
//! Keys are taken out as in the [`record`](crate::record), and in addresses and headers too. Each file has one line with the
//! request, and one with the reply once that is over. If the program ends before that, there is no second line. A request that failed
//! or was stopped before it went out is there too, with `"sent": false` and without a body. If the [switch for local models
//! only](crate::local) held it back, it also has `refused`.

use crate::env::{can_be_hidden, Hidden, Veil};
use crate::model::{Asker, ErrorKind, ModelError, Reply};
use crate::record::{halves, hide_in, ms, now, without_halves, Side};
use crate::secrets::{can_be_part, without_keys};
use reqwest::header::HeaderMap;
use reqwest::Url;
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{json, Map, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What may wait for the disk. More than this is dropped and counted.
const WAITING: usize = 64;
/// How often to look for old files at least, since other programs use the folder too and the computer can sleep.
const LOOK: Duration = Duration::from_secs(600);
/// When to try again to delete what could not be deleted.
const AGAIN: Duration = Duration::from_secs(60);
const SECRET: &str = "[hidden]";

/// The folder with the requests. Copies share it.
#[derive(Clone)]
pub struct Requests(Arc<Inner>);

struct Inner {
    folder: PathBuf,
    /// `None` keeps nothing new.
    keep: Option<Duration>,
    to: Option<SyncSender<Job>>,
    thread: Option<JoinHandle<()>>,
    /// The keys to hide, of each session that writes here.
    keys: Keys,
    count: Arc<Count>,
}

type Keys = Arc<Mutex<Vec<Hidden>>>;

#[derive(Default)]
struct Count {
    lost: AtomicU64,
    /// Files that are too old and could not be deleted.
    stuck: AtomicU64,
}

/// Work for the thread that writes. It also takes the keys out, so that nobody waits for that.
enum Job {
    Sent { file: PathBuf, sent: Box<Sent> },
    Over { file: PathBuf, of: Hidden, line: Value },
    /// Says that all before it is done.
    Say(SyncSender<()>),
}

struct Sent {
    at: u64,
    model: String,
    method: String,
    url: String,
    headers: Map<String, Value>,
    body: Vec<u8>,
    /// The keys of the service.
    of: Hidden,
    /// Whether it went out at all.
    sent: bool,
    /// The switch for local models only held it back.
    refused: bool,
}

#[derive(Serialize)]
struct Line {
    at: u64,
    model: Value,
    method: String,
    url: Value,
    headers: Value,
    body: Box<RawValue>,
    #[serde(skip_serializing_if = "Clone::clone")]
    sent: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    refused: bool,
}

impl std::fmt::Debug for Requests {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Requests").field("folder", &self.0.folder).field("keep", &self.0.keep).finish_non_exhaustive()
    }
}

impl Requests {
    /// Deletes what is too old in this folder, now and as long as any copy of this is there. With `keep`, also keeps the requests
    /// of the sessions that get this, each for so long. Without it, nothing is written and no folder made.
    pub fn open(folder: &Path, keep: Option<Duration>) -> io::Result<Requests> {
        let mut folder = std::path::absolute(folder)?;
        if keep.is_some() {
            let mut new = std::fs::DirBuilder::new();
            new.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
            new.create(&folder)?;
        }
        let is_there = folder.is_dir();
        if is_there {
            folder = folder.canonicalize()?;
        }
        let (keys, count) = (Keys::default(), Arc::<Count>::default());
        let (mut to, mut thread) = (None, None);
        if is_there {
            let next = tidy(&folder, &count)?;
            let (send, jobs) = sync_channel(WAITING);
            let (at, keys, count) = (folder.clone(), keys.clone(), count.clone());
            thread = Some(std::thread::Builder::new().name("requests".into()).spawn(move || works(&at, &jobs, next, &keys, &count))?);
            to = Some(send);
        }
        Ok(Requests(Arc::new(Inner { folder, keep, to, thread, keys, count })))
    }

    /// Whether requests are kept.
    pub fn is_on(&self) -> bool {
        self.0.keep.is_some()
    }

    pub fn folder(&self) -> &Path {
        &self.0.folder
    }

    /// What the user has to know, if something went wrong: what is missing, and what is still there though its time is over. It waits
    /// until all so far is written.
    pub fn trouble(&self) -> Option<String> {
        let (say, done) = sync_channel(1);
        if self.0.to.as_ref().is_some_and(|to| to.send(Job::Say(say)).is_ok()) {
            let _ = done.recv();
        }
        let (lost, stuck) = (self.0.count.lost.load(Ordering::Relaxed), self.0.count.stuck.load(Ordering::Relaxed));
        let mut all = vec![];
        if lost > 0 {
            all.push(format!("Requests or replies that could not be kept: {lost}."));
        }
        if stuck > 0 {
            all.push(format!("Kept requests whose time is over, but that could not be deleted: {stuck}. They are in {}.", self.0.folder.display()));
        }
        (!all.is_empty()).then(|| all.join(" "))
    }

    /// Hides these keys from here on, also those that become known later.
    pub(crate) fn hides(&self, keys: &Hidden) {
        if !self.is_on() {
            return;
        }
        let mut all = lock(&self.0.keys);
        // Those of sessions that are over become one list without doubles, or each request would take longer than the one before.
        let (left, mut others): (Vec<_>, Vec<_>) = all.drain(..).partition(Hidden::is_left);
        if let Some(one) = left.first() {
            left[1..].iter().for_each(|k| one.joins(k));
            others.push(one.clone());
        }
        *all = others;
        if !all.iter().any(|k| k.same(keys)) {
            all.push(keys.clone());
        }
    }

    fn give(&self, job: Job) {
        if self.0.to.as_ref().is_none_or(|to| to.try_send(job).is_err()) {
            self.0.count.lost.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A new name, which says when the file has to go.
    fn name(&self, at: u64) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let keep = self.0.keep.map_or(0, |k| u64::try_from(k.as_millis()).unwrap_or(u64::MAX));
        let (until, n) = (at.saturating_add(keep), N.fetch_add(1, Ordering::Relaxed));
        self.0.folder.join(format!("{BEGIN}{until}-{at}-{}-{n}{END}", std::process::id()))
    }
}

impl Drop for Inner {
    /// Waits until everything is written.
    fn drop(&mut self) {
        self.to = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

const BEGIN: &str = "until-";
const END: &str = ".jsonl";

/// When this file has to go, in milliseconds since 1970. Nothing for a file that is not from here.
fn until(file: &Path) -> Option<u64> {
    let name = file.file_name()?.to_str()?.strip_prefix(BEGIN)?.strip_suffix(END)?;
    name.split('-').next()?.parse().ok()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Deletes the files whose time is over. Says when to look again.
fn tidy(folder: &Path, count: &Count) -> io::Result<u64> {
    let now = now();
    let after = |d: Duration| now + d.as_millis() as u64;
    let (mut next, mut stuck) = (after(LOOK), 0);
    let all = match std::fs::read_dir(folder) {
        Ok(all) => all,
        // The user deleted it all.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(next),
        Err(e) => return Err(e),
    };
    for file in all {
        let file = file?.path();
        match until(&file) {
            Some(until) if until <= now => match std::fs::remove_file(&file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    stuck += 1;
                    next = next.min(after(AGAIN));
                }
                _ => {}
            },
            Some(until) => next = next.min(until),
            None => {}
        }
    }
    count.stuck.store(stuck, Ordering::Relaxed);
    Ok(next)
}

/// The thread that writes and deletes, until nobody has a copy any more.
fn works(folder: &Path, jobs: &Receiver<Job>, mut next: u64, keys: &Keys, count: &Count) {
    loop {
        let job = match jobs.recv_timeout(Duration::from_millis(next.saturating_sub(now()))) {
            Ok(job) => Some(job),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Some(job) = job {
            let all = lock(keys).clone();
            let (file, done) = match job {
                Job::Say(to) => {
                    let _ = to.send(());
                    continue;
                }
                Job::Sent { file, sent } => {
                    let done = begin(&file, *sent, &all);
                    (file, done)
                }
                Job::Over { file, of, line } => {
                    let done = end(&file, line, &with(&all, of));
                    (file, done)
                }
            };
            let until = until(&file).unwrap_or(0);
            // A reply that comes when the time is over has no place any more.
            if done.is_err_and(|e| e.kind() != io::ErrorKind::NotFound || until > now()) {
                count.lost.fetch_add(1, Ordering::Relaxed);
            }
            next = next.min(until);
        }
        if next <= now() {
            next = tidy(folder, count).unwrap_or_else(|_| {
                count.stuck.fetch_max(1, Ordering::Relaxed);
                now() + AGAIN.as_millis() as u64
            });
        }
    }
}

fn with(all: &[Hidden], of: Hidden) -> Vec<Hidden> {
    all.iter().cloned().chain([of]).collect()
}

fn begin(file: &Path, s: Sent, keys: &[Hidden]) -> io::Result<()> {
    let keys = with(keys, s.of);
    let hide = |t: String| clean(t, &keys);
    let body = match serde_json::from_slice::<Value>(&s.body) {
        Ok(body) => {
            let mut hidden = body.clone();
            clean_in(&mut hidden, &hide);
            // Byte for byte as it went out, if there was nothing to hide.
            let same = (hidden == body).then(|| String::from_utf8(s.body).ok()).flatten().filter(|t| !t.contains('\n'));
            RawValue::from_string(same.unwrap_or_else(|| hidden.to_string()))?
        }
        Err(_) => RawValue::from_string(json!(hide(String::from_utf8_lossy(&s.body).into_owned())).to_string())?,
    };
    let mut headers = Value::Object(s.headers);
    hide_in(&mut headers, &hide);
    let (model, url) = (hide(s.model).into(), hide(s.url).into());
    let line = Line { at: s.at, model, method: s.method, url, headers, body, sent: s.sent, refused: s.refused };
    let mut new = std::fs::OpenOptions::new();
    new.create_new(true).append(true);
    // Only for this user, whatever the folder allows.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
    let mut line = serde_json::to_vec(&line)?;
    line.push(b'\n');
    new.open(file)?.write_all(&line)
}

/// Adds how it ended. The file is not made anew, since it may be gone for good reason.
fn end(file: &Path, mut line: Value, keys: &[Hidden]) -> io::Result<()> {
    if let Some(Value::String(part)) = line.get_mut("part") {
        *part = without_begun(std::mem::take(part), keys);
    }
    clean_in(&mut line, &|t| clean(t, keys));
    std::fs::OpenOptions::new().append(true).open(file)?.write_all(format!("{line}\n").as_bytes())
}

/// A text without keys, nor halves of them where an earlier cut went through one. The harness makes such cuts itself, and what
/// stands beside one is what the model got, so it only goes if it can be a part of a key.
pub(crate) fn clean(text: String, keys: &[Hidden]) -> String {
    // Fewer letters of a key tell nothing about it.
    const TELLS: usize = 4;
    let half = |text: &str, word: &str, side: Side| {
        let known = keys.iter().map(|k| if matches!(side, Side::Before) { k.begun(text) } else { k.ended(text) }).max();
        known.filter(|n| *n >= TELLS).unwrap_or(0).max(if can_be_part(word) { word.len() } else { 0 })
    };
    without_keys(keys.iter().fold(halves(text, &half), |t, k| k.hide(t)))
}

/// A text that broke off, without what can be the start of a key at its end.
fn without_begun(text: String, keys: &[Hidden]) -> String {
    const CUT: &str = "\n[0 bytes were left out here]";
    let shown = keys.iter().fold(clean(text, keys), |t, k| Veil::new(k).add(&t));
    let shown = without_halves(shown + CUT);
    shown.strip_suffix(CUT).unwrap_or(&shown).into()
}

/// The same for a whole JSON value. Services take and give a text in several pieces too, and a key can lie across two of them. Then
/// the first piece gets the whole text.
fn clean_in(v: &mut Value, hide: &dyn Fn(String) -> String) {
    pieces(v, hide);
    hide_in(v, hide);
}

fn pieces(v: &mut Value, hide: &dyn Fn(String) -> String) {
    match v {
        Value::Object(all) => all.values_mut().for_each(|v| pieces(v, hide)),
        Value::Array(all) => {
            all.iter_mut().for_each(|v| pieces(v, hide));
            let text = |v: &Value| v.get("text").and_then(Value::as_str).map(String::from);
            let each: Vec<String> = all.iter().filter_map(text).collect();
            if each.len() < 2 {
                return;
            }
            let whole = hide(each.concat());
            if whole != each.into_iter().map(hide).collect::<String>() {
                let mut whole = Some(whole);
                let texts = all.iter_mut().filter_map(|v| v.get_mut("text")).filter(|t| t.is_string());
                texts.for_each(|t| *t = whole.take().unwrap_or_default().into());
            }
        }
        _ => {}
    }
}

/// The address without its password. What stands behind a question mark is often a key, so only the names stay.
pub(crate) fn address(url: &str) -> String {
    let Ok(mut u) = Url::parse(url) else { return url.into() };
    let _ = (u.set_username(""), u.set_password(None));
    if u.query().is_some() {
        let names: Vec<_> = u.query_pairs().map(|(n, _)| (n.into_owned(), SECRET)).collect();
        u.query_pairs_mut().clear().extend_pairs(names);
    }
    u.into()
}

/// What stands behind the question mark of an address and may be a key, as it is there and as it is meant.
pub(crate) fn in_query(url: &str) -> Vec<String> {
    let Ok(u) = Url::parse(url) else { return vec![] };
    // The version of an interface is no key, and would be hidden wherever it is said.
    let is_key = |name: &str, value: &str| !name.to_lowercase().ends_with("version") && can_be_hidden(value);
    let raw = u.query().unwrap_or_default().split('&').map(|p| p.split_once('=').unwrap_or(("", p)));
    let raw = raw.filter(|(n, v)| is_key(n, v)).map(|(_, v)| v.to_string());
    raw.chain(u.query_pairs().filter(|(n, v)| is_key(n, v)).map(|(_, v)| v.into_owned())).collect()
}

/// Whether a header with this name lets someone in.
fn opens(name: &str) -> bool {
    ["auth", "key", "token", "secret", "cookie", "password", "credential"].iter().any(|w| name.contains(w))
}

/// The headers, without those that let someone in.
fn plain(headers: &HeaderMap) -> Map<String, Value> {
    let mut all = Map::new();
    for name in headers.keys() {
        let one = |v: &reqwest::header::HeaderValue| match opens(name.as_str()) || v.is_sensitive() {
            true => SECRET.into(),
            false => String::from_utf8_lossy(v.as_bytes()).into_owned(),
        };
        all.insert(name.to_string(), headers.get_all(name).iter().map(one).collect::<Vec<_>>().join(", ").into());
    }
    all
}

/// One request on its way, for the connection that sends it. It costs nothing if requests are not kept.
#[derive(Clone)]
pub(crate) struct Note(Option<Arc<Open>>);

struct Open {
    to: Requests,
    model: String,
    since: Instant,
    way: Mutex<Way>,
}

#[derive(Default)]
struct Way {
    /// Where it is kept, once it was sent, and the keys of the service.
    file: Option<(PathBuf, Hidden)>,
    /// What was heard of the reply so far.
    heard: String,
    /// Whether how it ended is known.
    over: bool,
}

impl Note {
    /// Does this one request to a model, and keeps how it ended. Whoever asks now decides whether it is kept at all.
    pub async fn keeps(model: &str, ask: impl AsyncFnOnce(&Note) -> Result<Reply, ModelError>) -> Result<Reply, ModelError> {
        let to = Asker::now().and_then(|a| a.requests).filter(Requests::is_on);
        let note = Note(to.map(|to| Arc::new(Open { to, model: model.into(), since: Instant::now(), way: Mutex::default() })));
        let reply = ask(&note).await;
        note.ended(&reply);
        reply
    }

    #[cfg(feature = "claude")]
    pub fn is_on(&self) -> bool {
        self.0.is_some()
    }

    /// It goes out now, like this. `keys` are those of the service.
    pub fn sent<'a>(&self, method: &str, url: &str, headers: &HeaderMap, body: &[u8], keys: impl Iterator<Item = &'a String>) {
        let Some(o) = &self.0 else { return };
        let (at, of) = (now(), Hidden::default());
        keys.for_each(|k| of.add("key", k));
        in_query(url).iter().for_each(|k| of.add("key", k));
        // What let it in can stand elsewhere too, also that of a library that adds it by itself.
        let sent = headers.iter().filter(|(name, _)| opens(name.as_str())).filter_map(|(_, v)| v.to_str().ok());
        sent.for_each(|v| of.add("key", v.rsplit(' ').next().unwrap_or(v)));
        let file = o.to.name(at);
        lock(&o.way).file = Some((file.clone(), of.clone()));
        let (model, method, url) = (o.model.clone(), method.into(), address(url));
        let sent = Box::new(Sent { at, model, method, url, headers: plain(headers), body: body.into(), of, sent: true, refused: false });
        o.to.give(Job::Sent { file, sent });
    }

    pub fn hears(&self, text: &str) {
        if let Some(o) = &self.0 {
            lock(&o.way).heard.push_str(text);
        }
    }

    fn ended(&self, how: &Result<Reply, ModelError>) {
        let Some(o) = &self.0 else { return };
        match how {
            Ok(reply) => o.over("reply", || json!(reply), false),
            Err(e) => {
                o.never_sent(e.kind == ErrorKind::NotAllowed);
                o.over("error", || e.to_string().into(), true);
            }
        }
    }
}

impl Open {
    /// If nothing went out, there is only the model that was to be asked, and the next line says why. It counts as failed, so it must
    /// not be missing here. If the name of the service turned out to lead elsewhere, the request is already here as it would have
    /// gone out.
    fn never_sent(&self, refused: bool) {
        let mut way = lock(&self.way);
        if way.over || way.file.is_some() {
            return;
        }
        let (at, of) = (now(), Hidden::default());
        let file = self.to.name(at);
        way.file = Some((file.clone(), of.clone()));
        let (model, body) = (self.model.clone(), b"null".to_vec());
        let sent = Sent { at, model, method: String::new(), url: String::new(), headers: Map::new(), body, of, sent: false, refused };
        self.to.give(Job::Sent { file, sent: Box::new(sent) });
    }

    /// Counts once. What broke off keeps the part that was heard.
    fn over(&self, how: &str, what: impl FnOnce() -> Value, broke: bool) {
        let mut way = lock(&self.way);
        way.over = true;
        let Some((file, of)) = way.file.take() else { return };
        let mut line = json!({"at": now(), "took_ms": ms(self.since.elapsed()), how: what()});
        if broke {
            line["part"] = std::mem::take(&mut way.heard).into();
        }
        self.to.give(Job::Over { file, of, line });
    }
}

impl Drop for Open {
    /// Nobody waited for the reply any more, as when the user stops a turn.
    fn drop(&mut self) {
        self.never_sent(false);
        self.over("stopped", || true.into(), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Else each request takes longer the longer the program runs.
    #[test]
    fn the_keys_of_sessions_that_are_over_are_kept_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let of = |r: &Requests, n: usize| {
            let keys = Hidden::default();
            r.hides(&keys);
            keys.add("SAME", "the-same-key-1");
            keys.add("OWN", if n == 7 { "of-the-seventh-1" } else { "of-the-others-1" });
        };
        let on = Requests::open(&dir.path().join("kept"), Some(Duration::from_secs(3600))).unwrap();
        (0..50).for_each(|n| of(&on, n));
        let all = lock(&on.0.keys).clone();
        assert!(all.len() <= 3, "{all:?}");
        assert_eq!(clean("the-same-key-1 of-the-seventh-1 of-the-others-1".into(), &all), "[hidden: SAME] [hidden: OWN] [hidden: OWN]");
        // Without new requests there is nothing to hide them in.
        let off = Requests::open(&dir.path().join("kept"), None).unwrap();
        (0..50).for_each(|n| of(&off, n));
        assert_eq!(lock(&off.0.keys).len(), 0);
    }
}
