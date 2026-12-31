//! Records the web requests of a session: those of the harness itself, and those of its commands that go through the
//! [proxy](crate::proxy) of this plugin. Off unless the program adds it.
//!
//! ```no_run
//! # use misan_plugin_traffic::{Store, Traffic}; use misan_database::Database; use misan_harness::session::Config; use std::path::Path;
//! # fn f(mut config: Config, db: Database) -> std::io::Result<()> {
//! // Also while nothing is recorded, so that what is there already is deleted in time.
//! let store = Store::open(&db, Path::new("/home/me/.misan/traffic"))?;
//! // One for each session.
//! Traffic::new(&store)?.offer(&mut config);
//! # Ok(()) }
//! ```
//!
//! - Keys, cookies and passwords are [taken out](crate::clean) before anything is saved, and only the cleaned text gets a hash.
//! - Of requests to models, only the address, the status, the sizes and the times are kept. Of MCP servers, the calls are.
//! - After a set time, 7 days by default, all goes that is no [evidence](Store::keep) for a goal.
//!
//! **Recording is no protection.** A program that ignores the variables for proxies isn't recorded, and nothing says so. MCP servers and
//! language servers that run on this computer don't get the variables.

pub mod clean;
pub mod proxy;
pub mod setting;
mod store;

pub use store::{By, Kept, Limits, Store, Tidied, Which};

pub use setting::Recording;

use clean::Cleaner;
use futures::future::BoxFuture;
use misan_harness::plugin::{Called, Events, Hooks, Plugin, Registry, Then};
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_harness::wire::{Exchange, Part, Wire};
use proxy::{Ear, Gate, News, Options, Outcome, Passed, Proxy};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::CertificateDer;
use serde_json::json;
use std::collections::HashSet;
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use store::Trusted;

/// How many requests may wait to be saved, and how much memory they may take. What is more is dropped and told.
const WAITING: usize = 1024;
const ROOM: usize = 128 << 20;
/// After so many that were lost, the user hears of it again.
const AGAIN: u64 = 100;
/// How many notes the agent gets after a call.
const NOTES: usize = 5;
/// How long the end of a session waits until all is saved. What is left after that is told as lost.
const ENDS: Duration = Duration::from_secs(10);
/// The variables for the file with the authorities. `NODE_EXTRA_CA_CERTS` adds to those of the program, the others replace them.
const AUTHORITIES: [&str; 5] = ["SSL_CERT_FILE", "CURL_CA_BUNDLE", "REQUESTS_CA_BUNDLE", "NODE_EXTRA_CA_CERTS", "GIT_SSL_CAINFO"];
/// Curl only knows the first one in small letters.
const PROXIES: [&str; 4] = ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"];
/// Those that say that the user has a proxy already. Some programs take the last ones for all that has no other.
const THEIRS: [&str; 6] = ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"];
/// Hosts that the user reaches without a proxy are recorded too.
const EXCEPT: [&str; 2] = ["no_proxy", "NO_PROXY"];

/// What the user hears if they have a proxy.
pub(crate) const BESIDE: &str = "The requests of commands are not recorded: your variables name a proxy, and commands go on using that one.";

/// Whether the variables of this program name a proxy.
pub(crate) fn has_proxy() -> bool {
    THEIRS.iter().any(|n| std::env::var_os(n).is_some_and(|v| !v.is_empty()))
}

/// Records the requests of one session. Copies share it.
#[derive(Clone)]
pub struct Traffic {
    recorder: Arc<Recorder>,
    gate: Option<Arc<dyn Gate>>,
    roots: Vec<CertificateDer<'static>>,
    /// Whether the user has a proxy of their own.
    beside: bool,
}

struct Recorder {
    store: Store,
    to: Option<SyncSender<Job>>,
    thread: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
}

/// What the thread that saves has too.
#[derive(Default)]
struct Shared {
    /// Those of the sessions that record here, whose keys are hidden.
    settings: Mutex<Vec<Arc<Settings>>>,
    events: Mutex<Option<Events>>,
    waiting: AtomicUsize,
    /// When to stop, once nobody records any more.
    ends: Mutex<Option<Instant>>,
    lost: AtomicU64,
}

enum Job {
    Save(Box<Raw>),
    /// Says that all before it is done.
    Say(SyncSender<()>),
}

struct Raw {
    by: By,
    session: Option<String>,
    passed: Passed,
    size: usize,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn tell(&self, text: &str, what: &str) {
        let events = lock(&self.events).clone();
        events.into_iter().for_each(|e| e.tell(text, json!({"traffic": what})));
    }

    fn lost(&self, why: &str) {
        let before = self.lost.fetch_add(1, Ordering::Relaxed);
        if before.is_multiple_of(AGAIN) {
            self.tell(&format!("A web request could not be recorded: {why} So far that happened {} times.", before + 1), "lost");
        }
    }
}

/// Cleans and saves one after the other, on a thread of its own, since both take time.
fn works(store: &Store, jobs: &Receiver<Job>, shared: &Shared) {
    let mut cleaner = Cleaner::default();
    for job in jobs {
        let raw = match job {
            Job::Say(to) => {
                let _ = to.send(());
                continue;
            }
            Job::Save(raw) => *raw,
        };
        let size = raw.size;
        if lock(&shared.ends).is_some_and(|at| Instant::now() > at) {
            shared.lost("The session ended before it was saved.");
            continue;
        }
        let settings = lock(&shared.settings).clone();
        let save = || {
            let hide = |text: String| settings.iter().fold(text, |t, s| s.for_saving(&t));
            let (at, took, status) = (raw.passed.at, raw.passed.took, raw.passed.status);
            let what = cleaner.clean(raw.passed, &hide);
            store.add(&Kept { id: store::new_id(), at, session: raw.session, by: raw.by, status, took, what })
        };
        // A text that nobody thought of must not end the recording without a word.
        match catch_unwind(AssertUnwindSafe(save)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => shared.lost(&e.to_string()),
            Err(_) => shared.lost("It has something in it that could not be read."),
        }
        shared.waiting.fetch_sub(size, Ordering::Relaxed);
    }
}

impl Recorder {
    fn give(&self, by: By, session: Option<String>, mut passed: Passed) {
        let most = self.store.limits().most;
        for h in [&mut passed.sent, &mut passed.got] {
            h.body.take_if(|b| b.len() > most);
        }
        let size = [&passed.sent, &passed.got].iter().filter_map(|h| Some(h.body.as_ref()?.len())).sum();
        if self.shared.waiting.fetch_add(size, Ordering::Relaxed) + size > ROOM {
            self.shared.waiting.fetch_sub(size, Ordering::Relaxed);
            return self.shared.lost("There were too many at once.");
        }
        let job = Job::Save(Box::new(Raw { by, session, passed, size }));
        if self.to.as_ref().is_none_or(|to| to.try_send(job).is_err()) {
            self.shared.waiting.fetch_sub(size, Ordering::Relaxed);
            self.shared.lost("There were too many at once.");
        }
    }
}

impl Drop for Recorder {
    /// Waits until everything is saved, for a while.
    fn drop(&mut self) {
        *lock(&self.shared.ends) = Some(Instant::now() + ENDS);
        self.to.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Wire for Recorder {
    fn went(&self, e: Exchange) {
        let by = match e.part {
            Part::Model => By::Model,
            Part::Page => By::Page,
            Part::Search => By::Search,
            Part::Service => By::Service,
            Part::Mcp => By::Mcp,
        };
        let came = e.status.is_some() || (e.part == Part::Mcp && e.got.whole);
        let outcome = if came { Outcome::Read } else { Outcome::Failed("No answer came.".into()) };
        let passed = Passed { at: e.at, took: e.took, method: e.method, address: e.address, status: e.status, outcome, sent: e.sent, got: e.got };
        self.give(by, e.session.map(|s| s.to_string()), passed);
    }
}

impl Traffic {
    pub fn new(store: &Store) -> io::Result<Traffic> {
        let (to, jobs) = sync_channel(WAITING);
        let (theirs, shared) = (store.clone(), Arc::<Shared>::default());
        let its = shared.clone();
        let thread = std::thread::Builder::new().name("traffic record".into()).spawn(move || works(&theirs, &jobs, &its))?;
        let recorder = Arc::new(Recorder { store: store.clone(), to: Some(to), thread: Some(thread), shared });
        Ok(Traffic { recorder, gate: None, roots: vec![], beside: has_proxy() })
    }

    /// Lets this decide about each request of a command before it goes out. See [`Gate`].
    pub fn gate(mut self, gate: Arc<dyn Gate>) -> Traffic {
        self.gate = Some(gate);
        self
    }

    /// Trusts these authorities for servers too, besides those that this computer trusts. Take them only from the user.
    pub fn trust(mut self, roots: Vec<CertificateDer<'static>>) -> Traffic {
        self.roots = roots;
        self
    }

    /// Whether the user has a proxy of their own, whatever the variables of this program say. Only for tests.
    #[doc(hidden)]
    pub fn beside_proxy(mut self, is_there: bool) -> Traffic {
        self.beside = is_there;
        self
    }

    /// Hears the requests of the harness itself, for [`Config::wire`].
    pub fn wire(&self) -> Arc<dyn Wire> {
        self.recorder.clone()
    }

    /// Records the requests of the session that is started with this.
    pub fn offer(&self, to: &mut Config) {
        to.wire = Some(self.wire());
        to.plugins.push(Arc::new(self.clone()));
    }

    /// Waits until all that went through so far is saved.
    pub fn flush(&self) {
        let (say, done) = sync_channel(1);
        if self.recorder.to.as_ref().is_some_and(|to| to.send(Job::Say(say)).is_ok()) {
            let _ = done.recv();
        }
    }

    /// What the user has to know if something went wrong: what is missing, and what is still there though its time is over.
    pub fn trouble(&self) -> Option<String> {
        let lost = self.recorder.shared.lost.load(Ordering::Relaxed);
        let lost = (lost > 0).then(|| format!("Web requests that could not be recorded: {lost}."));
        let all: Vec<_> = lost.into_iter().chain(self.recorder.store.trouble()).collect();
        (!all.is_empty()).then(|| all.join(" "))
    }
}

/// Hears the proxy of one session.
struct Commands {
    recorder: Arc<Recorder>,
    session: String,
    /// Hosts whose certificate was refused, and connections that were ended, which the user heard of.
    refused: Mutex<HashSet<String>>,
    /// What the agent hears after its next call.
    notes: Mutex<Vec<String>>,
}

impl Ear for Commands {
    fn passed(&self, passed: Passed) {
        self.recorder.give(By::Command, Some(self.session.clone()), passed);
    }

    fn news(&self, news: News) {
        match news {
            News::PassesUnread(host) => {
                let text = format!(
                    "A program did not take the certificate of the traffic recording for {host}. From now on, what goes there passes unread, and \
                     only its size is recorded. The program checks the server by itself then."
                );
                self.recorder.shared.tell(&text, "unreadable");
                lock(&self.notes).push(format!("{text} If a command failed because of that, run it again."));
            }
            News::NeedsUnread(host, why) => {
                let text = format!(
                    "What goes to {host} can't be recorded: {why}. From now on, it passes unread, and only its size is recorded. The program checks \
                     the server by itself then."
                );
                self.recorder.shared.tell(&text, "unreadable");
                lock(&self.notes).push(format!("{text} If a command failed because of that, run it again."));
            }
            News::NotReached(host, why) => {
                let text = format!("{host} can't be reached while traffic is recorded: {why}. A program could reach it without the recording.");
                if lock(&self.refused).insert(text.clone()) {
                    self.recorder.shared.tell(&text, "unreachable");
                }
                lock(&self.notes).push(text);
            }
            News::NotUnderstood(host) => {
                let text = format!(
                    "A request to {host} was turned away by the traffic recording, since it is no HTTP that can be read here. An address must have \
                     signs such as \" and < escaped."
                );
                if lock(&self.refused).insert(text.clone()) {
                    self.recorder.shared.tell(&text, "refused");
                }
                lock(&self.notes).push(text);
            }
            News::Ended(host, what) => {
                let text = format!("A connection to {host} was ended, since nothing may pass unread there. It was {what}.");
                if lock(&self.refused).insert(text.clone()) {
                    self.recorder.shared.tell(&text, "ended");
                }
                lock(&self.notes).push(text);
            }
            News::BadCertificate(host, why) => {
                let text = format!("The certificate of {host} was refused: {why}. Nothing was sent there.");
                if lock(&self.refused).insert(host) {
                    self.recorder.shared.tell(&text, "certificate");
                }
                lock(&self.notes).push(text);
            }
        }
    }
}

/// What lasts as long as the session.
struct Runs {
    commands: Arc<Commands>,
    // In this order: the proxy ends before the file that programs need for it.
    _proxy: Proxy,
    _trusted: Trusted,
}

impl Hooks for Runs {
    /// A program says little about why its request failed.
    fn after_call<'a>(&'a self, _: &'a Called<'a>) -> BoxFuture<'a, Then> {
        let mut notes = std::mem::take(&mut *lock(&self.commands.notes));
        notes.sort();
        notes.dedup();
        if notes.len() > NOTES {
            let more = notes.len() - NOTES;
            notes.truncate(NOTES);
            notes.push(format!("And {more} more like these."));
        }
        Box::pin(async move { if notes.is_empty() { Then::GoOn } else { Then::Note(notes.join("\n")) } })
    }
}

/// Those that the user named for single programs, such as the one of a company. Their variables get another file while this records, so
/// all commands trust them then. The computer's own way to look for authorities knows `SSL_CERT_FILE` already.
///
/// Also gives what could not be read, for the user.
fn named() -> (Vec<CertificateDer<'static>>, Vec<String>) {
    let (mut all, mut wrong) = (vec![], vec![]);
    for (name, file) in AUTHORITIES[1..].iter().filter_map(|n| Some((n, std::env::var_os(n).filter(|f| !f.is_empty())?))) {
        // Some files of the system call themselves empty and never end.
        if !std::fs::metadata(&file).is_ok_and(|m| m.is_file() && (1..32 << 20).contains(&m.len())) {
            wrong.push(format!("{name} names no file that can be read as certificates, so commands don't trust what is there while traffic is recorded."));
            continue;
        }
        match CertificateDer::pem_file_iter(&file).and_then(|some| some.collect::<Result<Vec<_>, _>>()) {
            // One that nobody can use must not keep the session from starting.
            Ok(some) => all.extend(some.into_iter().filter(|c| rustls::RootCertStore::empty().add(c.clone()).is_ok())),
            Err(e) => wrong.push(format!("The certificates that {name} names can't be read, so commands don't trust them while traffic is recorded: {e}.")),
        }
    }
    all.sort_by(|a, b| a[..].cmp(&b[..]));
    all.dedup();
    (all, wrong)
}

/// The authorities that this computer trusts, those that the user named, and ours, for programs that take only one file.
fn authorities(named: &[CertificateDer], own: &str) -> String {
    let all = rustls_native_certs::load_native_certs().certs;
    all.iter().chain(named).map(proxy::pem).chain([own.to_string()]).collect()
}

impl Plugin for Traffic {
    fn name(&self) -> &str {
        "traffic"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let store = &self.recorder.store;
        let project = to.settings().project().canonicalize()?;
        if [Some(store.folder()), store.server()].into_iter().flatten().any(|f: &Path| f.starts_with(&project)) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Recorded requests must not lie in the project."));
        }
        // They hold what the user did elsewhere, and an agent that could change them could make up evidence.
        to.lock_away(store.folder());
        if let Some(server) = store.server() {
            to.lock_away(server);
        }
        lock(&self.recorder.shared.settings).push(to.settings().clone());
        *lock(&self.recorder.shared.events) = Some(to.events());
        if self.beside {
            // Going around it could mean no network, or be what a company forbids. Without its proxy, a gate would let everything through.
            if self.gate.is_some() {
                return Err(io::Error::other(format!("{BESIDE} So what they ask of the web can't be checked here either.")));
            }
            self.recorder.shared.tell(BESIDE, "proxy");
            return Ok(());
        }
        let (recorder, session) = (self.recorder.clone(), to.session().to_string());
        let commands = Arc::new(Commands { recorder, session, refused: Mutex::default(), notes: Mutex::default() });
        let (named, wrong) = named();
        wrong.iter().for_each(|w| self.recorder.shared.tell(w, "certificate"));
        let roots = [&self.roots[..], &named].concat();
        let proxy = Proxy::start(Options { ear: commands.clone(), gate: self.gate.clone(), roots, leaves_silently: cfg!(windows) })?;
        // Curl shows it in this form if it is asked to say much.
        to.settings().hide_key("http_proxy", &proxy.key());
        let trusted = Trusted::new(store, &authorities(&named, proxy.authority()))?;
        let file = trusted.path.to_str().ok_or_else(|| io::Error::other("The folder for recorded requests has a name that is no text."))?;
        PROXIES.iter().for_each(|n| to.command_env(n, &proxy.address()));
        EXCEPT.iter().for_each(|n| to.command_env(n, ""));
        AUTHORITIES.iter().for_each(|n| to.command_env(n, file));
        to.hooks(Runs { commands, _proxy: proxy, _trusted: trusted });
        Ok(())
    }
}
