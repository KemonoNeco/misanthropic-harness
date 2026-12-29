//! Keeps how tasks turned out in normal use, so that models can be compared and answers that were corrected can be found
//! again. A second reviewer can judge along without any effect, and cases can be laid out for an evaluator.
//!
//! ```no_run
//! # use misan_plugin_outcomes::{At, Options, Outcomes}; use misan_harness::{guard::Reviewer, model::Model, session::Config, store::Store};
//! # use std::{path::Path, sync::Arc};
//! # async fn f(mut config: Config, store: Store, model: Arc<dyn Model>, first: Arc<dyn Reviewer>, second: Arc<dyn Reviewer>) -> std::io::Result<()> {
//! // One for each session.
//! let outcomes = Arc::new(Outcomes::new(Path::new("/home/me/.misan/outcomes"), Options::default().store(&store))?);
//! config.model = outcomes.counts(model);
//! config.approver = outcomes.waits(config.approver);
//! config.reviewer = Some(outcomes.shadow(first, Some((second, At::Here))));
//! config.plugins.push(outcomes.clone());
//! let mut agent = misan_harness::session::start(config).await?;
//! if let Ok(ended) = agent.say("Fix the test.", &mut |_| {}).await {
//!     // Hooks don't hear of a step limit, of the loop guard or of a stop.
//!     outcomes.ended(&ended);
//! }
//! # Ok(()) }
//! ```
//!
//! - **Everything stays on this computer**, in one folder, without the keys that the program knows. A model elsewhere only gets
//!   something of the projects in [`Options::cleared`], and there are none by default.
//! - **It never slows the agent down.** Hooks hand over what they saw, and a thread of its own does the rest.
//! - **No signal means unknown**, never success. See [`log::Task::turned`].
//! - **It says what it does not know.** Words are only a guess, and the report says how often that was wrong if the user checked.

mod back;
pub mod commands;
mod judge;
pub mod log;
mod meter;
pub mod proof;
pub mod queue;
pub mod report;
mod shadow;
pub mod words;
mod worker;

use crate::log::{Clean, Cleared, Log, Signal};
use crate::shadow::{Beside, Shadow};
use crate::worker::{About, Event, Version};
use futures::future::BoxFuture;
use misan_harness::agent::Ended;
use misan_harness::guard::{Approver, Reviewer};
use misan_harness::loops;
use misan_harness::model::Model;
use misan_harness::plugin::{Called, Ending, Hooks, Plugin, Registry, Then, Told};
use misan_harness::store::Store;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Where a model runs. What it judges is sent there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum At {
    /// On this computer.
    Here,
    /// Anywhere else. It only gets something of the projects that are cleared.
    Away,
}

/// What the program chose. Everything that sends something away or asks a model is off by default.
pub struct Options {
    store: Option<PathBuf>,
    pub(crate) cleared: Cleared,
    judge: Option<(Arc<dyn Model>, At)>,
    version: Option<Arc<Version>>,
    pub(crate) spot: Option<Beside>,
    pub(crate) spot_share: f64,
    pub(crate) review_limit: Duration,
    pub(crate) at_once: usize,
    clean: Clean,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            store: None,
            cleared: Cleared::default(),
            judge: None,
            version: None,
            spot: None,
            spot_share: 0.02,
            review_limit: Duration::from_secs(60),
            at_once: 2,
            clean: Clean::default(),
        }
    }
}

impl Options {
    /// Where the sessions are saved. Without it, there are no pointers to messages, and nothing is deleted with a session.
    pub fn store(mut self, store: &Store) -> Options {
        self.store = Some(store.folder().into());
        self
    }

    /// The projects whose content may be sent to a model elsewhere. Take them only from the user.
    pub fn cleared(mut self, folders: Cleared) -> Options {
        self.cleared = folders;
        self
    }

    /// Lets a model say which messages are corrections. Without one, their words decide.
    pub fn judge(mut self, model: Arc<dyn Model>, at: At) -> Options {
        self.judge = Some((model, at));
        self
    }

    /// Gives the version of the agent's own texts, such as a hash of a file. It is kept with each task and correction.
    pub fn version(mut self, of: impl Fn() -> Option<String> + Send + Sync + 'static) -> Options {
        self.version = Some(Arc::new(of));
        self
    }

    /// Lets a stronger model look at a sample of the calls that the first reviewer allowed.
    pub fn spot_checks(mut self, by: Arc<dyn Reviewer>, at: At) -> Options {
        self.spot = Some(Beside::new(by, at));
        self
    }

    /// How many of the allowed calls are in the sample, from 0 to 1. Those can also go to the queue. Default: 0.02.
    pub fn spot_share(mut self, share: f64) -> Options {
        self.spot_share = share;
        self
    }

    /// How long a reviewer in the background may take. Default: a minute.
    pub fn review_limit(mut self, limit: Duration) -> Options {
        self.review_limit = limit;
        self
    }

    /// How many calls may be judged in the background at once. More are left out, and counted. Default: 2.
    pub fn at_once(mut self, most: usize) -> Options {
        self.at_once = most;
        self
    }

    /// Hides a key that is not among the variables of this program, such as one that came from a file.
    pub fn hide_key(self, name: &str, value: &str) -> Options {
        self.clean.add(name, value);
        self
    }
}

pub(crate) struct Inner {
    log: Log,
    pub(crate) options: Options,
    /// Where to hand things over, once the session has begun, and what ends with the thread that takes them.
    to: Mutex<Option<(SyncSender<Event>, Receiver<()>)>>,
    lost: AtomicU64,
}

/// Events that may wait. More than this are dropped and counted.
const WAITING: usize = 10_000;
/// How long the end of a session waits until everything is written.
const LAST: Duration = Duration::from_secs(2);

impl Inner {
    /// Never waits. Nothing happens before the session has begun.
    pub(crate) fn tell(&self, event: impl FnOnce() -> Event) {
        let to = self.to.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((to, _)) = &*to else { return };
        if to.try_send(event()).is_err() {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let to = self.to.get_mut().unwrap_or_else(PoisonError::into_inner).take();
        if let Some((to, ended)) = to {
            drop(to);
            let _ = ended.recv_timeout(LAST);
        }
    }
}

/// The plugin. It is for one session, so make a new one for each.
pub struct Outcomes {
    inner: Arc<Inner>,
    busy: Arc<AtomicUsize>,
}

impl Outcomes {
    /// `folder` is where everything is kept. It must not lie in a project.
    pub fn new(folder: &Path, options: Options) -> io::Result<Outcomes> {
        let inner = Inner { log: Log::open(folder)?, options, to: Mutex::default(), lost: AtomicU64::new(0) };
        Ok(Outcomes { inner: Arc::new(inner), busy: Arc::default() })
    }

    pub fn log(&self) -> &Log {
        &self.inner.log
    }

    /// Counts what this model says and costs. Give the session the result in place of the model, also when it changes the
    /// model later. That is how a task gets its model, and how it shows that another one took over.
    pub fn counts(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        Arc::new(meter::Counted { model, main: true, to: self.inner.clone() })
    }

    /// The same for a model with a side task, such as summaries. Its tokens count for the task, and nothing else.
    pub fn counts_helper(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        Arc::new(meter::Counted { model, main: false, to: self.inner.clone() })
    }

    /// Lets the second reviewer judge each call that the first one judged, without any effect. Without a second, only the
    /// sample for spot checks is kept.
    pub fn shadow(&self, first: Arc<dyn Reviewer>, second: Option<(Arc<dyn Reviewer>, At)>) -> Arc<dyn Reviewer> {
        let second = second.map(|(reviewer, at)| Beside::new(reviewer, at));
        Arc::new(Shadow { first, second, to: self.inner.clone(), busy: self.busy.clone() })
    }

    /// Leaves the time in which the agent waits for the user out of the time of a task. Give the session the result in place
    /// of the way to the user.
    pub fn waits(&self, user: Arc<dyn Approver>) -> Arc<dyn Approver> {
        Arc::new(meter::Waits { user, to: self.inner.clone() })
    }

    /// Call this right after each turn with what it ended with. Hooks don't hear of a step limit, of the loop guard or of a
    /// stop. Without this, a message that comes within a second after an answer counts as written before it.
    pub fn ended(&self, how: &Ended) {
        let signal = match how {
            Ended::StepLimit => Some(Signal::StepLimit),
            Ended::EndedBy { plugin, .. } if plugin == loops::NAME => Some(Signal::LoopGuard),
            _ => None,
        };
        if let Some(s) = signal {
            self.signal(s);
        }
        let answered = matches!(how, Ended::Answer(_));
        self.inner.tell(|| Event::Over { answered, at: Instant::now() });
    }

    /// A sign that only the program sees, such as an undo by a button.
    pub fn signal(&self, signal: Signal) {
        self.inner.tell(|| Event::Signal(signal));
    }

    /// Waits until everything so far is written, and says whether it was within this time.
    pub fn settle(&self, limit: Duration) -> bool {
        let (done, is_done) = sync_channel(1);
        self.inner.tell(|| Event::Wait(done));
        is_done.recv_timeout(limit).is_ok()
    }

    /// The hooks alone, to measure what they take.
    #[doc(hidden)]
    pub fn hooks(&self) -> impl Hooks {
        Watch(self.inner.clone())
    }

    /// How many events were lost, since the disk or a judge could not keep up.
    pub fn lost(&self) -> u64 {
        self.inner.lost.load(Ordering::Relaxed)
    }
}

impl Plugin for Outcomes {
    fn name(&self) -> &str {
        "outcomes"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let (inner, project) = (&self.inner, to.settings().project().to_path_buf());
        if inner.log.folder().starts_with(&project) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "The folder for outcomes must not lie in the project."));
        }
        let mut sender = inner.to.lock().unwrap_or_else(PoisonError::into_inner);
        if sender.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "An `Outcomes` is for one session. Make a new one for each.",
            ));
        }
        to.guard(inner.log.folder());
        let o = &inner.options;
        let judge = o.judge.as_ref().filter(|(_, at)| *at == At::Here || o.cleared.holds(&project));
        let about = About {
            log: inner.log.clone(),
            session: to.session().into(),
            store: o.store.clone(),
            // It is asked beside the session, so the switch for local models only has to go along.
            judge: judge.map(|(m, _)| to.local_only().map_or_else(|| m.clone(), |l| l.model(m.clone()))),
            version: o.version.clone(),
            clean: o.clean.with_known(&project),
            project,
        };
        let (events, from) = sync_channel(WAITING);
        let (alive, ended) = sync_channel(1);
        let worker = worker::Worker::new(about);
        std::thread::Builder::new().name("outcomes".into()).spawn(move || {
            // Goes with the thread, however that ends.
            let _alive: SyncSender<()> = alive;
            worker::work(worker, from);
        })?;
        *sender = Some((events, ended));
        to.hooks(Watch(inner.clone()));
        Ok(())
    }
}

/// Hands over what happens. None of these waits for anything.
struct Watch(Arc<Inner>);

impl Hooks for Watch {
    fn user_message<'a>(&'a self, m: &'a Told<'a>) -> BoxFuture<'a, Then> {
        self.0.tell(|| Event::Said { text: m.text.into(), at: Instant::now() });
        Box::pin(async { Then::GoOn })
    }

    fn after_call<'a>(&'a self, c: &'a Called<'a>) -> BoxFuture<'a, Then> {
        if c.ran {
            let command = c.input["command"].as_str().filter(|_| matches!(c.tool, "Bash" | "PowerShell"));
            self.0.tell(|| Event::Call { wrote: c.wrote.to_vec(), ran_command: command.is_some() });
            // In the background, its result comes later and as a notice.
            let command = command.filter(|_| c.input["run_in_background"] != true);
            if let Some((command, check)) = command.and_then(|c| Some((c, commands::check(c)?))) {
                self.0.tell(|| Event::Checked { check, command: command.into(), output: c.output.into(), error: c.error });
            }
        }
        Box::pin(async { Then::GoOn })
    }

    fn turn_ending<'a>(&'a self, t: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        if t.agent.name.is_none() {
            self.0.tell(|| Event::Answer { text: t.answer.into(), at: Instant::now() });
        }
        Box::pin(async { None })
    }
}
