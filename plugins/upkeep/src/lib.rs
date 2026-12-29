//! Does work that the program itself defines, such as looking back at finished conversations, when it is due.
//!
//! - **What is due** follows from what is saved, never from a timer. A crash or a computer that was off loses nothing.
//! - **One at a time:** a lock keeps two programs from doing the same work, and the limits of a day count for all of them.
//! - **The user comes first:** a message stops a job at once, in whichever program the user writes it. The job starts over later.
//! - **What keeps failing** is set aside after three times, and the user is told.
//! - **Jobs come from the program's code alone.** They are given to [`Upkeep::open`], and nothing can add one later. The saved
//!   state only holds counts.
//!
//! A program that stays open spawns [`Upkeep::keep_up`] and puts the [`Upkeep`] into `Config::plugins`, so that it knows when
//! the user waits. It should also pass the model of its sessions through [`Upkeep::watches`]. A program that was started for
//! this alone calls [`Upkeep::run_due`] once. See [`hourly`] for how Windows can start it.

mod busy;
pub mod hourly;
mod local;
mod plugin;
mod state;

pub use local::{Card, Computer, LocalModel, ThisComputer};
pub use state::Limits;

use busy::{Busy, Wait};
use futures::future::{BoxFuture, FutureExt};
use misan_harness::secrets::has_secret;
use state::{End, Files, Running};
use std::collections::HashSet;
use std::io;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

/// How often an open program looks whether something is due.
pub const EVERY: Duration = Duration::from_secs(5 * 60);
/// After this many failures, an item is set aside.
pub const FAILURES: u32 = 3;
/// How often a running job looks whether the user waits in another program.
const OTHERS: Duration = Duration::from_millis(500);
/// Bytes that are kept of the reason for a failure.
const REASON: usize = 300;

/// Something that a job has to do, such as one conversation to look back at.
#[derive(Clone, Debug, PartialEq)]
pub struct Due {
    /// Always the same for the same thing. It is saved and shown to the user, so it must hold nothing secret.
    pub key: String,
    /// Since when it is due, from what is saved. The oldest is done first.
    pub since: SystemTime,
}

/// Work that the program does by itself.
pub trait Job: Send + Sync {
    /// Its counts are saved under this name.
    fn name(&self) -> &str;

    /// What is due now, worked out from what is saved. What was done must not be due any more, unless there is something new
    /// about it, with a later `since`. Runs on a thread where it may block, and often, so it should be quick.
    fn due(&self, now: SystemTime) -> Result<Vec<Due>, String>;

    /// Does one of them. The future is dropped where it waits when the user writes something, and the item is done over later.
    /// So save everything in one step at the end, and start nothing that goes on by itself. Report tokens to the meter as they
    /// are spent, since they count then too.
    fn run<'a>(&'a self, key: &'a str, meter: &'a Meter) -> BoxFuture<'a, Result<(), Failure>>;

    fn limits(&self) -> Limits;

    /// The local model that it needs, if any. The job then waits until that is loaded or the graphics card is free.
    fn local_model(&self) -> Option<LocalModel> {
        None
    }

    /// A run that takes longer has failed.
    fn time_limit(&self) -> Duration {
        Duration::from_secs(30 * 60)
    }
}

/// Why a job did not get done.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// Counts. After three of these, the item is set aside.
    Failed(String),
    /// It could not be tried, for example without a connection. Does not count, and is tried again at the next look.
    NotNow(String),
}

/// Counts the tokens of a run.
#[derive(Debug)]
pub struct Meter {
    spent: AtomicU64,
    most: u64,
}

impl Meter {
    pub fn spend(&self, tokens: u64) {
        self.spent.fetch_add(tokens, Ordering::Relaxed);
    }

    /// What the job may still spend today. It has to stop before it spends more.
    pub fn left(&self) -> u64 {
        self.most.saturating_sub(self.spent())
    }

    fn spent(&self) -> u64 {
        self.spent.load(Ordering::Relaxed)
    }
}

/// The time, and how many minutes the user's clock is ahead of UTC.
#[derive(Clone, Copy, Debug)]
pub struct Now {
    pub at: SystemTime,
    pub utc_offset: i32,
}

/// An item, by the name of its job and its key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Item {
    pub job: String,
    pub key: String,
}

/// An item that failed three times. It is not tried again until [`Upkeep::try_again`], or until it is due with a later
/// `since`. If that try fails too, the user is told again.
#[derive(Clone, Debug, PartialEq)]
pub struct SetAside {
    pub item: Item,
    /// What was wrong the last time.
    pub why: String,
}

impl std::fmt::Display for SetAside {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let Item { job, key } = &self.item;
        write!(f, "The job {job} failed {FAILURES} times for {key} and was set aside. The last time: {}", self.why)
    }
}

/// What the user should hear about.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// Told once, by one program, also if it happened in one that nobody saw.
    SetAside(SetAside),
    /// Several looks in a row found something wrong, such as a state that can't be read.
    Problem(String),
}

/// Why an item that is due was not done.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Waits {
    /// The limit for the day is reached.
    Limit,
    /// It failed a short while ago.
    Failed,
    SetAside,
    /// Its local model is not loaded, and the graphics card is in use.
    Model,
    /// The job said that it could not be tried now.
    NotNow,
}

/// What came of one look.
#[derive(Debug, Default, PartialEq)]
pub struct Looked {
    pub done: Vec<Item>,
    /// With the reasons.
    pub failed: Vec<(Item, String)>,
    pub waiting: Vec<(Item, Waits)>,
    /// The user wrote something or waits for an answer, so the rest is left for later.
    pub stopped: bool,
    /// Another program is doing the work now.
    pub elsewhere: bool,
    /// What kept a job from being looked at, or all of them.
    pub problems: Vec<String>,
}

type Hear = Arc<dyn Fn(&News) + Send + Sync>;

struct Hearer {
    id: u64,
    /// A session, which may have nobody who listens to its events. The program itself comes first.
    session: bool,
    hear: Hear,
}

const STILL_DUE: &str = "it was done, but is still due";

struct Inner {
    files: Files,
    jobs: Vec<Arc<dyn Job>>,
    clock: Box<dyn Fn() -> Now + Send + Sync>,
    computer: Arc<dyn Computer>,
    busy: Arc<Busy>,
    hear: Mutex<Vec<Hearer>>,
    next: AtomicU64,
}

/// Does the jobs of a program. Copies share everything.
#[derive(Clone)]
pub struct Upkeep(Arc<Inner>);

/// Someone who hears the news. Dropping it ends that.
#[must_use = "dropping this ends it"]
pub struct Hearing {
    of: Upkeep,
    id: u64,
}

impl Drop for Hearing {
    fn drop(&mut self) {
        self.of.hear().retain(|h| h.id != self.id);
    }
}

impl Upkeep {
    /// `folder` is for the counts and locks, and has to be the same for all programs that do these jobs. It should not lie in
    /// a project. `clock` is asked again each time, so that it can follow a change of the time zone.
    pub fn open(
        folder: &Path,
        jobs: Vec<Arc<dyn Job>>,
        clock: impl Fn() -> Now + Send + Sync + 'static,
        computer: Arc<dyn Computer>,
    ) -> io::Result<Upkeep> {
        let mut names = HashSet::new();
        if let Some(twice) = jobs.iter().find(|j| !names.insert(j.name())) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("Two jobs are called {}.", twice.name())));
        }
        let files = Files::open(folder)?;
        let busy = Arc::new(Busy::new(files.busy()));
        let (hear, next) = (Mutex::default(), AtomicU64::new(0));
        Ok(Upkeep(Arc::new(Inner { files, jobs, clock: Box::new(clock), computer, busy, hear, next })))
    }

    /// Looks every five minutes and does what is due, as long as the user is not waiting for an answer. Never returns, so
    /// spawn it. Dropping it stops a running job like a message does.
    pub async fn keep_up(&self) {
        let mut in_a_row = 0;
        loop {
            self.0.busy.quiet().await;
            let looked = self.run_due().await;
            in_a_row = if looked.problems.is_empty() { 0 } else { in_a_row + 1 };
            if in_a_row == FAILURES {
                self.tell(&News::Problem(looked.problems.join(" ")));
            }
            tokio::time::sleep(EVERY).await;
        }
    }

    /// Whether something is due that may be done now, for a program that has to prepare something first. It does nothing, and what
    /// goes wrong here is told by [`run_due`](Upkeep::run_due).
    pub async fn is_due(&self) -> bool {
        let now = (self.0.clock)();
        for job in &self.0.jobs {
            let list = due(job, now.at).await.unwrap_or_default();
            let may = self.0.files.change(|s| {
                s.new_day(now);
                list.iter().any(|d| s.may(job.name(), d, job.limits(), now).is_ok())
            });
            if may.unwrap_or(false) {
                return true;
            }
        }
        false
    }

    /// Does what is due, the oldest first, within the limits of the day. Returns at once if the user waits for an answer or
    /// another program is at it.
    pub async fn run_due(&self) -> Looked {
        let mut looked = Looked::default();
        // Another program may have set something aside that nobody saw there.
        self.tell_aside();
        let ended = tokio::select! {
            biased;
            _ = self.0.busy.starts() => None,
            _ = self.others_wait() => None,
            ended = self.pass(&mut looked) => Some(ended),
        };
        match ended {
            Some(Ok(())) => {}
            Some(Err(why)) => looked.problems.push(why),
            None => looked.stopped = true,
        }
        looked
    }

    /// Says that the user waits for an answer, under any name. A running job is stopped, without waiting for it. The plugin
    /// does this by itself for its session. Without another sign it ends after half an hour.
    pub fn busy(&self, name: &str) {
        self.0.busy.start(Wait::Program(name.into()));
    }

    /// Says that the user does not wait any more. The name is one that was given to [`busy`](Upkeep::busy) or the id of a
    /// session with the plugin, as `agent.address().session()` gives it. Call this after each turn if you can: the plugin
    /// does not hear of a turn that ended with an error or was stopped, and after an answer it waits for a minute.
    pub fn idle(&self, name: &str) {
        self.0.busy.end(|w| matches!(w, Wait::Program(n) | Wait::Session(n, _) if n == name));
    }

    /// Hands news for the user to this. If there are several, the newest one gets them. Sessions with the plugin tell them as
    /// events, but only while there is none of these. What was set aside while nobody listened comes at once.
    pub fn on_news(&self, hear: impl Fn(&News) + Send + Sync + 'static) -> Hearing {
        self.listen(false, Arc::new(hear))
    }

    fn listen(&self, session: bool, hear: Hear) -> Hearing {
        let id = self.number();
        self.hear().push(Hearer { id, session, hear });
        self.tell_aside();
        Hearing { of: self.clone(), id }
    }

    /// What was set aside.
    pub fn set_aside(&self) -> Result<Vec<SetAside>, String> {
        self.0.files.change(|s| s.aside())
    }

    /// Lets an item be tried again that was set aside or failed, at the next look. False if there is none.
    pub fn try_again(&self, item: &Item) -> Result<bool, String> {
        self.0.files.change(|s| s.forgive(item))
    }

    fn hear(&self) -> std::sync::MutexGuard<'_, Vec<Hearer>> {
        self.0.hear.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn number(&self) -> u64 {
        self.0.next.fetch_add(1, Ordering::Relaxed)
    }

    fn tell(&self, news: &News) {
        // The last one that is not a session, if there is any.
        let newest = self.hear().iter().max_by_key(|h| (!h.session, h.id)).map(|h| h.hear.clone());
        if let Some(hear) = newest {
            hear(news);
        }
    }

    /// Tells what was set aside and not told yet. If nobody listens here, that is left for a program where someone does.
    fn tell_aside(&self) {
        if self.hear().is_empty() {
            return;
        }
        let untold = self.0.files.change(|s| s.take_untold()).unwrap_or_default();
        untold.into_iter().for_each(|a| self.tell(&News::SetAside(a)));
    }

    /// Returns once the user waits in another program. Only the one that works asks this.
    async fn others_wait(&self) {
        loop {
            tokio::time::sleep(OTHERS).await;
            if self.0.busy.elsewhere() {
                return;
            }
        }
    }

    async fn pass(&self, looked: &mut Looked) -> Result<(), String> {
        // Held until all is done. What is due is only asked after this, so nothing is done that another program just did.
        let Some(_working) = self.0.files.work()? else {
            looked.elsewhere = true;
            return Ok(());
        };
        if self.0.busy.elsewhere() {
            looked.stopped = true;
            return Ok(());
        }
        let now = (self.0.clock)();
        if self.0.files.change(|s| s.after_a_crash(now))? {
            self.tell_aside();
        }
        let mut seen = Seen::default();
        while let Some((job, due)) = self.next(&mut seen, looked).await? {
            let item = Item { job: job.name().into(), key: due.key.clone() };
            match self.run(job.as_ref(), &item, &due).await? {
                Ok(()) => looked.done.push(item),
                Err(Failure::NotNow(_)) => looked.waiting.push((item, Waits::NotNow)),
                Err(Failure::Failed(why)) => {
                    looked.failed.push((item, why));
                    self.tell_aside();
                }
            }
        }
        Ok(())
    }

    /// The oldest item that may be done now and was not seen yet. Also finds out whether the last one is really done: else it
    /// would be done again and again, until the limit of each day.
    async fn next(&self, seen: &mut Seen, looked: &mut Looked) -> Result<Option<(Arc<dyn Job>, Due)>, String> {
        let now = (self.0.clock)();
        let mut lists = vec![];
        for (i, job) in self.0.jobs.iter().enumerate().filter(|(i, _)| !seen.broken.contains(i)).collect::<Vec<_>>() {
            match due(job, now.at).await {
                Ok(list) => lists.push((i, list)),
                Err(why) => {
                    looked.problems.push(format!("The job {} can't say what is due: {why}", job.name()));
                    seen.broken.insert(i);
                }
            }
        }
        let mut all: Vec<_> = lists.iter().flat_map(|(i, list)| list.iter().map(|d| (*i, d.clone()))).collect();
        all.retain(|(i, d)| !seen.items.contains(&(*i, d.key.clone())));
        all.sort_by(|(i, a), (j, b)| (a.since, i, &a.key).cmp(&(b.since, j, &b.key)));
        let jobs = &self.0.jobs;
        let (undone, may) = self.0.files.change(|s| {
            s.new_day(now);
            let undone = lists.iter().filter_map(|(i, list)| Some((*i, s.check(jobs[*i].name(), list, STILL_DUE, now)?)));
            let undone: Vec<_> = undone.collect();
            (undone, all.iter().map(|(i, d)| s.may(jobs[*i].name(), d, jobs[*i].limits(), now)).collect::<Vec<_>>())
        })?;
        for (i, key) in undone {
            let item = Item { job: jobs[i].name().into(), key };
            looked.done.retain(|d| *d != item);
            looked.failed.push((item, STILL_DUE.into()));
            self.tell_aside();
        }
        for ((i, due), may) in all.into_iter().zip(may) {
            let job = &jobs[i];
            // The same key twice in one answer.
            if !seen.items.insert((i, due.key.clone())) {
                continue;
            }
            let waits = match (may, job.local_model()) {
                (Err(why), _) => Some(why),
                (Ok(()), None) => None,
                (Ok(()), Some(_)) if seen.no_model.contains(&i) => Some(Waits::Model),
                (Ok(()), Some(model)) => (!local::may_run(self.0.computer.as_ref(), &model).await).then_some(Waits::Model),
            };
            let Some(waits) = waits else { return Ok(Some((job.clone(), due))) };
            if waits == Waits::Model {
                seen.no_model.insert(i);
            }
            looked.waiting.push((Item { job: job.name().into(), key: due.key }, waits));
        }
        Ok(None)
    }

    /// Runs a job for one item. Dropping this stops it, and that does not count as a failure.
    async fn run(&self, job: &dyn Job, item: &Item, due: &Due) -> Result<Result<(), Failure>, String> {
        let limits = job.limits();
        let (running, most) = self.0.files.change(|s| s.begin(&item.job, due, limits))?;
        let meter = Meter { spent: AtomicU64::new(0), most };
        let mut started = Started { of: self, running: Some(running), meter: &meter };
        let limit = job.time_limit();
        // Made inside, since a job can also panic before it returns its future.
        let work = AssertUnwindSafe(async { job.run(&item.key, &meter).await }).catch_unwind();
        let result = match tokio::time::timeout(limit, work).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(Failure::Failed("it stopped unexpectedly".into())),
            Err(_) => Err(Failure::Failed(format!("it took longer than {} minutes", limit.as_secs_f32() / 60.0))),
        };
        let result = match result {
            Err(Failure::Failed(why)) => Err(Failure::Failed(fit(why))),
            other => other,
        };
        // Right after it ended, with nothing to wait for in between. Else a message could hide a run that is done.
        started.end(match &result {
            Ok(()) => End::Done,
            Err(Failure::NotNow(_)) => End::Stopped,
            Err(Failure::Failed(why)) => End::Failed(why.clone()),
        })?;
        Ok(result)
    }
}

/// What one look is through with. Jobs are named by their place.
#[derive(Default)]
struct Seen {
    items: HashSet<(usize, String)>,
    /// Can't say what is due.
    broken: HashSet<usize>,
    no_model: HashSet<usize>,
}

/// A job that runs. If this is dropped before its end, the job was stopped.
struct Started<'a> {
    of: &'a Upkeep,
    running: Option<Running>,
    meter: &'a Meter,
}

impl Started<'_> {
    fn end(&mut self, end: End) -> Result<(), String> {
        let Some(running) = self.running.take() else { return Ok(()) };
        let now = (self.of.0.clock)();
        self.of.0.files.change(|s| s.end(&running, self.meter.spent(), end, now))
    }
}

impl Drop for Started<'_> {
    fn drop(&mut self) {
        // If this can't be saved, the next look takes it for a crash.
        let _ = self.end(End::Stopped);
    }
}

async fn due(job: &Arc<dyn Job>, now: SystemTime) -> Result<Vec<Due>, String> {
    let job = job.clone();
    tokio::task::spawn_blocking(move || job.due(now)).await.unwrap_or_else(|_| Err("it stopped unexpectedly".into()))
}

/// A reason as it is saved and shown.
fn fit(why: String) -> String {
    if has_secret(&why) {
        return "the reason held a key, so it was left out".into();
    }
    why[..why.floor_char_boundary(REASON)].into()
}
