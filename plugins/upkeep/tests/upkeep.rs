//! Jobs with made-up work, in one program and in several. What is due lies in a folder, as it would in a real store.

use futures::future::BoxFuture;
use misan_database::{testing, Database};
use misan_harness::agent::{Event, Listener};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{ErrorKind, Heard, Model, ModelError, Reply, Request};
use misan_harness::plugin::{Ending, Hooks, Plugin, Registry, Then, Told};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_upkeep::{Card, Computer, Due, Failure, Item, Job, Limits, LocalModel, Looked, Meter};
use misan_plugin_upkeep::{News, Now, Upkeep, Waits, EVERY};
use misan_testkit::{calls, says, Kit};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;
/// Midnight of a day in 2026, in UTC.
const START: u64 = 20_600 * DAY;

/// Each file in `due` is something to do, with the time since when it is due. What was done is a line in `done`.
#[derive(Clone)]
struct Folder(PathBuf);

impl Folder {
    fn new(path: &Path) -> Folder {
        std::fs::create_dir_all(path.join("due")).unwrap();
        Folder(path.into())
    }
    fn add(&self, key: &str, since: u64) {
        std::fs::write(self.0.join("due").join(key), since.to_string()).unwrap();
    }
    fn due(&self) -> Vec<Due> {
        let files = std::fs::read_dir(self.0.join("due")).unwrap().map(|e| e.unwrap());
        let since = |p: PathBuf| UNIX_EPOCH + Duration::from_secs(std::fs::read_to_string(p).unwrap().parse().unwrap());
        files.map(|f| Due { key: f.file_name().into_string().unwrap(), since: since(f.path()) }).collect()
    }
    fn finish(&self, key: &str) {
        let mut done = std::fs::OpenOptions::new().create(true).append(true).open(self.0.join("done")).unwrap();
        writeln!(done, "{key}").unwrap();
        std::fs::remove_file(self.0.join("due").join(key)).unwrap();
    }
    fn done(&self) -> Vec<String> {
        std::fs::read_to_string(self.0.join("done")).unwrap_or_default().lines().map(String::from).collect()
    }
}

/// What a run of the job does, by its key.
type Work = dyn Fn(&str) -> (Duration, Result<(), Failure>) + Send + Sync;

struct Made {
    name: &'static str,
    folder: Folder,
    limits: Limits,
    model: Option<LocalModel>,
    work: Box<Work>,
    started: AtomicU32,
}

const PLENTY: Limits = Limits { runs: 100, tokens: 1_000_000, for_a_run: 100 };

fn made(folder: &Folder, limits: Limits, work: impl Fn(&str) -> (Duration, Result<(), Failure>) + Send + Sync + 'static) -> Made {
    Made { name: "look-back", folder: folder.clone(), limits, model: None, work: Box::new(work), started: AtomicU32::new(0) }
}

fn quick(_: &str) -> (Duration, Result<(), Failure>) {
    (Duration::ZERO, Ok(()))
}

impl Job for Made {
    fn name(&self) -> &str {
        self.name
    }
    fn due(&self, _: SystemTime) -> Result<Vec<Due>, String> {
        Ok(self.folder.due())
    }
    fn run<'a>(&'a self, key: &'a str, meter: &'a Meter) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async move {
            self.started.fetch_add(1, SeqCst);
            meter.spend(50);
            let (time, result) = (self.work)(key);
            tokio::time::sleep(time).await;
            result.map(|()| self.folder.finish(key))
        })
    }
    fn limits(&self) -> Limits {
        self.limits
    }
    fn local_model(&self) -> Option<LocalModel> {
        self.model.clone()
    }
}

/// A computer whose card and server are as the test says.
#[derive(Default)]
struct Pretend {
    loaded: bool,
    cards: Vec<Card>,
}

impl Computer for Pretend {
    fn loaded<'a>(&'a self, _: &'a LocalModel) -> BoxFuture<'a, bool> {
        Box::pin(async { self.loaded })
    }
    fn cards(&self) -> BoxFuture<'_, Vec<Card>> {
        Box::pin(async { self.cards.clone() })
    }
}

/// A clock that only the test moves.
#[derive(Clone)]
struct Clock(Arc<AtomicU64>);

impl Clock {
    fn at(seconds: u64) -> Clock {
        Clock(Arc::new(AtomicU64::new(seconds)))
    }
    fn set(&self, seconds: u64) {
        self.0.store(seconds, SeqCst);
    }
    fn read(&self) -> impl Fn() -> Now + Send + Sync + 'static {
        let time = self.0.clone();
        move || Now { at: UNIX_EPOCH + Duration::from_secs(time.load(SeqCst)), utc_offset: 0 }
    }
}

struct Place {
    dir: tempfile::TempDir,
    folder: Folder,
    clock: Clock,
}

impl Place {
    fn new() -> Place {
        let dir = tempfile::tempdir().unwrap();
        Place { folder: Folder::new(dir.path()), dir, clock: Clock::at(START + HOUR) }
    }
    fn state(&self) -> PathBuf {
        self.dir.path().join("upkeep")
    }
    fn open(&self, jobs: Vec<Arc<dyn Job>>) -> Upkeep {
        Upkeep::open(&self.database(), &self.state(), jobs, self.clock.read(), Arc::new(Pretend::default())).unwrap()
    }
    /// Each time on a line of its own, like another program.
    fn database(&self) -> Database {
        Database::open(testing::place(&self.state())).unwrap()
    }
    /// The saved state, as it is in the database.
    fn saved(&self) -> String {
        testing::ask(&testing::place(&self.state()), "SELECT data FROM misan.shared WHERE name = 'upkeep'").remove(0)
    }
    /// Has another program write the state.
    fn write(&self, state: &serde_json::Value) {
        let state = state.to_string().replace('\'', "''");
        testing::beside(&testing::place(&self.state()), &format!("UPDATE misan.shared SET data = '{state}' WHERE name = 'upkeep'"));
    }
    /// Waits until so many programs show that their user waits, or still hold the right to work. That comes a moment later, since
    /// no message waits for the database. No other async work goes on meanwhile.
    fn held(&self, what: &str, by: usize) {
        let place = testing::place(&self.state());
        let sql = format!("SELECT name FROM misan.holders WHERE name LIKE 'upkeep {what}%' AND EXISTS(SELECT 1 FROM pg_locks
                           WHERE locktype = 'advisory' AND objsubid = 1
                           AND classid = ((hashtextextended(name, 0) >> 32) & 4294967295)::oid
                           AND objid = (hashtextextended(name, 0) & 4294967295)::oid
                           AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))");
        let start = std::time::Instant::now();
        while testing::ask(&place, &sql).len() != by {
            assert!(start.elapsed() < Duration::from_secs(20), "{what} {by}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn keys(items: &[Item]) -> Vec<&str> {
    items.iter().map(|i| i.key.as_str()).collect()
}

fn item(key: &str) -> Item {
    Item { job: "look-back".into(), key: key.into() }
}

/// This test starts itself again as another program, which finds what to do here.
const ROLE: &str = "MISAN_UPKEEP_TEST";

fn other_program(place: &Path, role: &str) -> Child {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "another_program", "--nocapture"]).env(ROLE, format!("{role}|{}", place.display()));
    c.stdout(Stdio::null()).spawn().unwrap()
}

/// Not a test by itself. Without a role, there is nothing to do.
#[tokio::test]
async fn another_program() {
    let Ok(role) = std::env::var(ROLE) else { return };
    let (role, place) = role.split_once('|').unwrap();
    let (folder, crashes) = (Folder::new(Path::new(place)), role == "crash");
    if role == "waits" {
        let old = folder.0.join("upkeep");
        let db = Database::open(testing::place(&old)).unwrap();
        let upkeep = Upkeep::open(&db, &old, vec![], Clock::at(START).read(), Arc::new(Pretend::default())).unwrap();
        upkeep.busy("talk");
        std::thread::sleep(Duration::from_secs(120));
        return;
    }
    let alone = folder.0.join("alone");
    let work = move |key: &str| {
        if crashes && key == "b" {
            std::process::abort();
        }
        // Fails if another program is in the middle of one.
        std::fs::OpenOptions::new().write(true).create_new(true).open(&alone).expect("two at once");
        std::thread::sleep(Duration::from_millis(10));
        std::fs::remove_file(&alone).unwrap();
        (Duration::ZERO, Ok(()))
    };
    let limits = if crashes { PLENTY } else { Limits { runs: 8, ..PLENTY } };
    let jobs: Vec<Arc<dyn Job>> = vec![Arc::new(made(&folder, limits, work))];
    let clock = Clock::at(START + HOUR).read();
    let old = folder.0.join("upkeep");
    let db = Database::open(testing::place(&old)).unwrap();
    let upkeep = Upkeep::open(&db, &old, jobs, clock, Arc::new(Pretend::default())).unwrap();
    loop {
        let looked = upkeep.run_due().await;
        assert!(looked.failed.is_empty() && looked.problems.is_empty(), "{looked:?}");
        if !looked.elsewhere {
            return;
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
}

#[tokio::test]
async fn after_a_crash_and_a_week_off_everything_is_done_once_in_order_and_within_the_limits() {
    let p = Place::new();
    for (key, since) in [("d", 4), ("a", 1), ("c", 3), ("b", 2), ("e", 5)] {
        p.folder.add(key, START + since);
    }
    assert!(!other_program(p.dir.path(), "crash").wait().unwrap().success());
    assert_eq!(p.folder.done(), ["a"]);
    p.held("work", 0);
    let job = Arc::new(made(&p.folder, Limits { runs: 2, ..PLENTY }, quick));
    let upkeep = p.open(vec![job]);
    // On the same day, the two runs of the program that crashed count.
    let looked = upkeep.run_due().await;
    assert!(looked.done.is_empty() && looked.waiting.contains(&(item("b"), Waits::Failed)), "{looked:?}");
    assert!(looked.waiting.contains(&(item("c"), Waits::Limit)));
    p.clock.set(START + 7 * DAY);
    assert_eq!(keys(&upkeep.run_due().await.done), ["b", "c"]);
    assert!(upkeep.run_due().await.done.is_empty());
    p.clock.set(START + 8 * DAY);
    upkeep.run_due().await;
    p.clock.set(START + 9 * DAY);
    assert_eq!(upkeep.run_due().await, Looked::default());
    assert_eq!(p.folder.done(), ["a", "b", "c", "d", "e"]);
}

#[test]
fn several_programs_do_nothing_twice_and_share_the_limits_of_the_day() {
    let p = Place::new();
    for i in 0..12 {
        p.folder.add(&format!("k{i:02}"), START + i);
    }
    // Made before, since several programs of a test can't make the same one at once.
    drop(p.database());
    let programs: Vec<Child> = (0..3).map(|_| other_program(p.dir.path(), "work")).collect();
    programs.into_iter().for_each(|mut c| assert!(c.wait().unwrap().success()));
    assert_eq!(p.folder.done(), (0..8).map(|i| format!("k{i:02}")).collect::<Vec<_>>());
}

#[tokio::test]
async fn a_program_that_was_killed_while_its_user_waited_holds_nobody_up() {
    let p = Place::new();
    p.folder.add("a", START);
    let upkeep = p.open(vec![Arc::new(made(&p.folder, PLENTY, quick))]);
    let mut other = other_program(p.dir.path(), "waits");
    p.held("waits", 1);
    assert!(upkeep.run_due().await.stopped);
    other.kill().unwrap();
    other.wait().unwrap();
    p.held("waits", 0);
    assert_eq!(keys(&upkeep.run_due().await.done), ["a"]);
}

/// The end of a program while a job runs is no crash.
#[test]
fn a_job_that_ends_with_its_program_has_not_failed() {
    let p = Place::new();
    p.folder.add("a", START);
    let job = Arc::new(made(&p.folder, PLENTY, |_| (Duration::from_secs(60), Ok(()))));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let upkeep = p.open(vec![job.clone()]);
    runtime.spawn(async move { upkeep.keep_up().await });
    runtime.block_on(until(&job, 1));
    drop(runtime);
    let state: serde_json::Value = serde_json::from_str(&p.saved()).unwrap();
    assert_eq!(state["jobs"]["look-back"], json!({"runs": 0, "tokens": 50, "trouble": {}, "unchecked": null}));
    assert!(state["running"].is_null());
}

/// Neither goes on: whether the user waits elsewhere can't be told, and another program could do the same.
#[tokio::test]
async fn without_the_database_a_job_stops_and_that_is_no_failure() {
    let own = testing::Own::new("upkeep-gone");
    let p = Place::new();
    p.folder.add("a", START);
    let hangs = AtomicU32::new(1);
    let work = move |_: &str| (Duration::from_secs(HOUR) * hangs.swap(0, SeqCst), Ok(()));
    let job = Arc::new(made(&p.folder, PLENTY, work));
    let db = Database::open(own.place()).unwrap();
    let upkeep = Upkeep::open(&db, &p.state(), vec![job.clone()], p.clock.read(), Arc::new(Pretend::default())).unwrap();
    // It can't be started again without its files.
    let (data, away) = (own.folder.join("data"), own.folder.with_extension("away"));
    let (looked, ()) = tokio::join!(upkeep.run_due(), async {
        until(&job, 1).await;
        own.kill();
        std::fs::rename(&data, &away).unwrap();
    });
    assert!(!looked.problems.is_empty() && looked.done.is_empty() && looked.failed.is_empty(), "{looked:?}");
    // The first one can still be trying to save how its run ended.
    let ended = async || loop {
        let looked = upkeep.run_due().await;
        if !looked.elsewhere {
            return looked;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let looked = ended().await;
    assert!(!looked.problems.is_empty() && job.started.load(SeqCst) == 1, "{looked:?}");
    std::fs::rename(&away, &data).unwrap();
    let looked = ended().await;
    assert_eq!((keys(&looked.done), looked.problems.len()), (vec!["a"], 0), "{looked:?}");
    assert_eq!(p.folder.done(), ["a"]);
    drop((upkeep, db));
}

#[tokio::test]
async fn a_database_that_hangs_holds_up_no_message_and_stops_the_job() {
    let p = Place::new();
    p.folder.add("a", START);
    let job = Arc::new(made(&p.folder, PLENTY, |_| (Duration::from_secs(60), Ok(()))));
    let upkeep = p.open(vec![job.clone()]);
    let start = std::time::Instant::now();
    let (looked, hangs) = tokio::join!(upkeep.run_due(), async {
        until(&job, 1).await;
        let place = testing::place(&p.state());
        let sql = "BEGIN; LOCK TABLE misan.holders; SELECT pg_sleep(12); COMMIT";
        let hangs = std::thread::spawn(move || testing::beside(&place, sql));
        tokio::time::sleep(Duration::from_secs(1)).await;
        hangs
    });
    assert!(!looked.problems.is_empty() && looked.done.is_empty() && start.elapsed() < Duration::from_secs(10), "{looked:?}");
    let before = std::time::Instant::now();
    upkeep.busy("talk");
    upkeep.idle("talk");
    assert!(before.elapsed() < Duration::from_millis(100) && !hangs.is_finished(), "{:?}", before.elapsed());
    hangs.join().unwrap();
    // It was stopped, and did not fail.
    p.held("work", 0);
    let state: serde_json::Value = serde_json::from_str(&p.saved()).unwrap();
    assert_eq!((&state["running"], &state["jobs"]["look-back"]["trouble"]), (&json!(null), &json!({})));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_lost_the_right_to_work_stops_and_counts_nothing() {
    let p = Place::new();
    p.folder.add("a", START);
    // It looks at nothing until the other program is done with its look.
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    let job = Arc::new(made(&p.folder, PLENTY, move |_| {
        wait.lock().unwrap().recv().unwrap();
        (Duration::from_secs(60), Ok(()))
    }));
    let other = p.open(vec![Arc::new(made(&p.folder, PLENTY, quick))]);
    let upkeep = p.open(vec![job.clone()]);
    let first = tokio::spawn(async move { upkeep.run_due().await });
    until(&job, 1).await;
    // All lines break, and another program is faster than this one.
    let lines = "datname = current_database() AND application_name LIKE 'misan %'";
    let end = format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE {lines}");
    testing::beside(&testing::place(&p.state()), &end);
    p.held("work", 0);
    let second = loop {
        let looked = other.run_due().await;
        if !looked.elsewhere {
            break looked;
        }
    };
    let saved = || serde_json::from_str::<serde_json::Value>(&p.saved()).unwrap()["jobs"]["look-back"].clone();
    // For the other one, it looks as if the first one had crashed.
    assert_eq!(second.waiting, [(item("a"), Waits::Failed)]);
    assert_eq!((&saved()["runs"], &saved()["trouble"]["a"]["failures"]), (&json!(1), &json!(1)));
    go.send(()).unwrap();
    let first = first.await.unwrap();
    assert!(first.done.is_empty() && first.problems.iter().any(|w| w.contains("took over")), "{first:?}");
    // It was alive all the time, and says so once it stopped. Only what it spent counts.
    assert_eq!(saved(), json!({"runs": 0, "tokens": 50, "trouble": {}, "unchecked": null}));
    assert_eq!(keys(&other.run_due().await.done), ["a"]);
}

/// A job that takes a minute, in a program that stays open.
fn open_program(p: &Place) -> (Upkeep, Arc<Made>, tokio::task::JoinHandle<()>) {
    p.folder.add("a", START);
    let job = Arc::new(made(&p.folder, PLENTY, |_| (Duration::from_secs(60), Ok(()))));
    let upkeep = p.open(vec![job.clone()]);
    let open = upkeep.clone();
    let task = tokio::spawn(async move { open.keep_up().await });
    (upkeep, job, task)
}

async fn until(job: &Made, starts: u32) {
    while job.started.load(SeqCst) < starts {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_message_stops_a_job_at_once_and_it_is_done_over_later() {
    let p = Place::new();
    let (upkeep, job, task) = open_program(&p);
    // More often than an item may fail.
    for round in 1..=4 {
        until(&job, round).await;
        let before = tokio::time::Instant::now();
        upkeep.busy("talk");
        tokio::task::yield_now().await;
        assert!(before.elapsed().is_zero());
        upkeep.idle("talk");
        tokio::time::sleep(EVERY - Duration::from_secs(1)).await;
        assert_eq!((job.started.load(SeqCst), p.folder.done().len()), (round, 0));
    }
    until(&job, 5).await;
    tokio::time::sleep(3 * EVERY).await;
    assert_eq!((job.started.load(SeqCst), p.folder.done()), (5, vec!["a".to_string()]));
    let state: serde_json::Value = serde_json::from_str(&p.saved()).unwrap();
    // The stopped runs count only with the tokens that they spent.
    assert_eq!(state["jobs"]["look-back"], json!({"runs": 1, "tokens": 250, "trouble": {}, "unchecked": null}));
    task.abort();
}

/// Comes after the upkeep and holds the message back from the model until the job was stopped, but not for ever.
struct HoldsBack {
    stopped: Arc<AtomicBool>,
    in_time: Arc<AtomicBool>,
}

impl Plugin for HoldsBack {
    fn name(&self) -> &str {
        "waits"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.hooks(HoldsBack { stopped: self.stopped.clone(), in_time: self.in_time.clone() });
        Ok(())
    }
}

impl Hooks for HoldsBack {
    fn user_message<'a>(&'a self, _: &'a Told<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async {
            for _ in 0..500 {
                if self.stopped.load(SeqCst) {
                    self.in_time.store(true, SeqCst);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Then::GoOn
        })
    }
}

#[tokio::test]
async fn a_message_in_a_session_stops_a_job_before_the_model_is_asked_and_the_answer_lets_it_start_again() {
    let p = Place::new();
    p.folder.add("a", START);
    let hangs = AtomicU32::new(1);
    // Without a stop, the first run would take an hour.
    let work = move |_: &str| (Duration::from_secs(HOUR) * hangs.swap(0, SeqCst), Ok(()));
    let job = Arc::new(made(&p.folder, PLENTY, work));
    let upkeep = p.open(vec![job.clone()]);
    let (joins, stopped, in_time) = (upkeep.clone(), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (seen, result) = (stopped.clone(), in_time.clone());
    let kit = Kit::with(move || Arc::new(joins.clone()), move |mut c| {
        c.plugins.push(Arc::new(HoldsBack { stopped: seen.clone(), in_time: result.clone() }));
        c
    });
    let work = async {
        let looked = upkeep.run_due().await;
        stopped.store(true, SeqCst);
        looked
    };
    let (looked, _) = tokio::join!(work, async {
        until(&job, 1).await;
        kit.run([], []).await
    });
    assert!(in_time.load(SeqCst) && looked.stopped && looked.done.is_empty(), "{looked:?}");
    assert!(p.folder.done().is_empty());
    assert_eq!(keys(&upkeep.run_due().await.done), ["a"]);
}

#[tokio::test(start_paused = true)]
async fn nothing_starts_while_the_user_waits_here_or_in_another_program() {
    let p = Place::new();
    p.folder.add("a", START);
    let job = Arc::new(made(&p.folder, PLENTY, |_| (Duration::from_secs(60), Ok(()))));
    let (upkeep, other) = (p.open(vec![job.clone()]), p.open(vec![]));
    for waits in [&upkeep, &other] {
        waits.busy("talk");
        p.held("waits", 1);
        let looked = upkeep.run_due().await;
        assert!(looked.stopped && job.started.load(SeqCst) == 0, "{looked:?}");
        waits.idle("talk");
        p.held("waits", 0);
    }
    // One in another program that comes while the job runs stops it within a second.
    let before = tokio::time::Instant::now();
    let (looked, ()) = tokio::join!(upkeep.run_due(), async {
        until(&job, 1).await;
        other.busy("talk");
        p.held("waits", 1);
    });
    assert!(looked.stopped && looked.failed.is_empty() && before.elapsed() < Duration::from_secs(1), "{looked:?}");
    drop(other);
    p.held("waits", 0);
    assert_eq!(keys(&upkeep.run_due().await.done), ["a"]);
}

/// Takes this long for each reply. Without a time, no request works.
struct Slow(Option<Duration>);

impl Model for Slow {
    fn name(&self) -> &str {
        "slow"
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async {
            let time = self.0.ok_or_else(|| ModelError::new(ErrorKind::Service, "down"))?;
            tokio::time::sleep(time).await;
            Ok(says("done"))
        })
    }
}

struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::No })
    }
}

fn config(p: &Place, model: Arc<dyn Model>, plugins: Vec<Arc<dyn Plugin>>) -> Config {
    let mut c = Config::new(model, Settings::new(p.dir.path()).unwrap(), Arc::new(Nobody));
    c.skills.clear();
    c.plugins.extend(plugins);
    c
}

#[tokio::test(start_paused = true)]
async fn after_a_turn_that_failed_the_work_goes_on() {
    let p = Place::new();
    p.folder.add("a", START);
    let job = Arc::new(made(&p.folder, PLENTY, quick));
    let (upkeep, other) = (p.open(vec![job.clone()]), p.open(vec![job]));
    let start = || session::start(config(&p, Arc::new(Slow(None)), vec![Arc::new(upkeep.clone())]));

    // The program says so, with the name of the session.
    let mut agent = start().await.unwrap();
    assert!(agent.say("hi", &mut |_| {}).await.is_err());
    p.held("waits", 1);
    assert!(upkeep.run_due().await.stopped && other.run_due().await.stopped);
    upkeep.idle(agent.address().session());
    p.held("waits", 0);
    assert_eq!(keys(&other.run_due().await.done), ["a"]);

    // Nobody says so. The other program does not wait for ever, though this one does no jobs meanwhile.
    p.folder.add("b", START);
    assert!(agent.say("hi", &mut |_| {}).await.is_err());
    p.held("waits", 1);
    tokio::time::sleep(Duration::from_secs(31 * 60)).await;
    p.held("waits", 0);
    assert_eq!(keys(&other.run_due().await.done), ["b"]);

    // The model says so.
    p.folder.add("c", START);
    let c = config(&p, upkeep.watches(Arc::new(Slow(None))), vec![Arc::new(upkeep.clone())]);
    let mut agent = session::start(c).await.unwrap();
    assert!(agent.say("hi", &mut |_| {}).await.is_err());
    p.held("waits", 1);
    assert!(other.run_due().await.stopped);
    tokio::time::sleep(Duration::from_secs(61)).await;
    p.held("waits", 0);
    assert_eq!(keys(&other.run_due().await.done), ["c"]);
}

/// Sends the agent back to work once, and notes how many jobs had started when it answered again.
struct SendsBack {
    job: Arc<Made>,
    answers: Arc<AtomicU32>,
    started: Arc<AtomicU32>,
}

impl Plugin for SendsBack {
    fn name(&self) -> &str {
        "sends-back"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.hooks(SendsBack { job: self.job.clone(), answers: self.answers.clone(), started: self.started.clone() });
        Ok(())
    }
}

impl Hooks for SendsBack {
    fn turn_ending<'a>(&'a self, _: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        self.started.store(self.job.started.load(SeqCst), SeqCst);
        let first = self.answers.fetch_add(1, SeqCst) == 0;
        Box::pin(async move { first.then(|| "Go on.".into()) })
    }
}

#[tokio::test(start_paused = true)]
async fn no_job_starts_while_another_plugin_keeps_the_agent_at_work() {
    // Also with replies that take long, if the upkeep watches the model.
    for (seconds, watched) in [(50, false), (20 * 60, true)] {
        let p = Place::new();
        p.folder.add("a", START);
        let job = Arc::new(made(&p.folder, PLENTY, quick));
        let upkeep = p.open(vec![job.clone()]);
        let (answers, started) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(9)));
        let back = SendsBack { job: job.clone(), answers: answers.clone(), started: started.clone() };
        let model: Arc<dyn Model> = Arc::new(Slow(Some(Duration::from_secs(seconds))));
        let model = if watched { upkeep.watches(model) } else { model };
        let mut agent = session::start(config(&p, model, vec![Arc::new(upkeep.clone()), Arc::new(back)])).await.unwrap();
        // It waits for the end of the turn from the start.
        upkeep.busy("start");
        let open = upkeep.clone();
        let task = tokio::spawn(async move { open.keep_up().await });
        tokio::join!(async { agent.say("hi", &mut |_| {}).await.unwrap() }, async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            upkeep.idle("start");
        });
        assert_eq!((answers.load(SeqCst), started.load(SeqCst)), (2, 0), "{watched}");
        // After that it is done soon.
        tokio::time::sleep(Duration::from_secs(62)).await;
        until(&job, 1).await;
        task.abort();
    }
}

/// The user writes while it is looked at whether the run is really done.
struct Interrupted {
    made: Made,
    changes: bool,
    upkeep: Mutex<Option<Upkeep>>,
}

impl Job for Interrupted {
    fn name(&self) -> &str {
        self.made.name
    }
    fn due(&self, now: SystemTime) -> Result<Vec<Due>, String> {
        if self.made.started.load(SeqCst) > 0 {
            if let Some(u) = self.upkeep.lock().unwrap().take() {
                u.busy("talk");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        self.made.due(now)
    }
    fn run<'a>(&'a self, key: &'a str, meter: &'a Meter) -> BoxFuture<'a, Result<(), Failure>> {
        if self.changes {
            return self.made.run(key, meter);
        }
        self.made.started.fetch_add(1, SeqCst);
        Box::pin(async { Ok(()) })
    }
    fn limits(&self) -> Limits {
        self.made.limits
    }
}

#[tokio::test]
async fn a_message_right_after_a_run_hides_neither_the_run_nor_that_it_changed_nothing() {
    for changes in [true, false] {
        let p = Place::new();
        ["a", "b"].iter().zip(0..).for_each(|(key, i)| p.folder.add(key, START + i));
        let made = made(&p.folder, Limits { runs: 1, ..PLENTY }, quick);
        let job = Arc::new(Interrupted { made, changes, upkeep: Mutex::default() });
        let upkeep = p.open(vec![job.clone()]);
        *job.upkeep.lock().unwrap() = Some(upkeep.clone());
        let looked = upkeep.run_due().await;
        assert_eq!((keys(&looked.done), looked.stopped), (vec!["a"], true), "{looked:?}");
        upkeep.idle("talk");
        let looked = upkeep.run_due().await;
        assert_eq!((looked.done.len(), looked.failed.len()), (0, usize::from(!changes)), "{looked:?}");
        assert!(looked.waiting.contains(&(item("b"), Waits::Limit)), "{looked:?}");
        assert_eq!(job.made.started.load(SeqCst), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn what_another_program_set_aside_is_told_in_the_open_one_and_no_session_takes_it_away() {
    let p = Place::new();
    p.folder.add("a", START);
    let job = Arc::new(made(&p.folder, PLENTY, |_| (Duration::ZERO, Err(Failure::Failed("no".into())))));
    let (open, hourly) = (p.open(vec![job.clone()]), p.open(vec![job]));
    let news: Arc<Mutex<Vec<News>>> = Arc::default();
    let heard = news.clone();
    let _hearing = open.on_news(move |n| heard.lock().unwrap().push(n.clone()));
    // Nobody listens to the events of this session.
    let _agent = session::start(config(&p, Arc::new(Slow(None)), vec![Arc::new(open.clone())])).await.unwrap();
    for hours in [1, 2, 9] {
        p.clock.set(START + hours * HOUR);
        assert_eq!(hourly.run_due().await.failed.len(), 1);
    }
    assert!(news.lock().unwrap().is_empty());
    let keeps = open.clone();
    let task = tokio::spawn(async move { keeps.keep_up().await });
    tokio::time::sleep(3 * EVERY).await;
    assert!(matches!(news.lock().unwrap()[..], [News::SetAside(_)]));
    task.abort();
}

#[tokio::test]
async fn an_item_that_fails_three_times_is_set_aside_and_the_user_is_told_once() {
    let p = Place::new();
    ["a", "b", "c"].iter().zip(0..).for_each(|(key, i)| p.folder.add(key, START + i));
    let works = Arc::new(AtomicU32::new(0));
    let now_works = works.clone();
    let work = move |key: &str| match key {
        "a" if now_works.load(SeqCst) == 0 => (Duration::ZERO, Err(Failure::Failed("no such file".into()))),
        "b" => (Duration::ZERO, Err(Failure::NotNow("no connection".into()))),
        _ => (Duration::ZERO, Ok(())),
    };
    let upkeep = p.open(vec![Arc::new(made(&p.folder, PLENTY, work))]);
    let first = upkeep.run_due().await;
    assert_eq!((keys(&first.done), first.failed.len()), (vec!["c"], 1), "{first:?}");
    // Not again right away.
    assert!(upkeep.run_due().await.waiting.contains(&(item("a"), Waits::Failed)));
    for hours in [2, 9] {
        p.clock.set(START + hours * HOUR);
        assert_eq!(upkeep.run_due().await.failed.len(), 1);
    }
    p.clock.set(START + 40 * DAY);
    let looked = upkeep.run_due().await;
    assert_eq!(looked.waiting, [(item("a"), Waits::SetAside), (item("b"), Waits::NotNow)]);
    assert_eq!(upkeep.set_aside().unwrap().len(), 1);

    // Nobody listened in that program, so the next one with a user tells it, and only once.
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let (heard, open) = (events.clone(), p.open(vec![]));
    let kit = Kit::with(move || Arc::new(open.clone()), move |mut c| {
        let heard = heard.clone();
        c.options.events = Some(Listener::new(move |e| {
            if let Event::Plugin { plugin, text, .. } = e {
                heard.lock().unwrap().push(format!("{plugin}: {text}"));
            }
        }));
        c
    });
    kit.run([], []).await;
    kit.run([], []).await;
    let told = "upkeep: The job look-back failed 3 times for a and was set aside. The last time: no such file";
    assert_eq!(*events.lock().unwrap(), [told]);
    // The user of that program doesn't wait any more.
    p.held("waits", 0);

    // With something new about it, it gets another try by itself.
    p.folder.add("a", START + 41 * DAY);
    p.clock.set(START + 41 * DAY);
    assert_eq!(upkeep.run_due().await.failed.len(), 1);
    p.clock.set(START + 42 * DAY);
    assert!(upkeep.run_due().await.waiting.contains(&(item("a"), Waits::SetAside)));

    works.store(1, SeqCst);
    assert!(upkeep.try_again(&item("a")).unwrap() && !upkeep.try_again(&item("a")).unwrap());
    assert_eq!(keys(&upkeep.run_due().await.done), ["a"]);
}

/// Never gets through with anything, in a way for each key.
struct Broken;

impl Job for Broken {
    fn name(&self) -> &str {
        "broken"
    }
    fn due(&self, _: SystemTime) -> Result<Vec<Due>, String> {
        Ok(["early panic", "hangs", "key", "late panic", "no change"].map(|k| Due { key: k.into(), since: UNIX_EPOCH }).into())
    }
    fn run<'a>(&'a self, key: &'a str, _: &'a Meter) -> BoxFuture<'a, Result<(), Failure>> {
        assert_ne!(key, "early panic");
        Box::pin(async move {
            match key {
                "hangs" => std::future::pending().await,
                "key" => Err(Failure::Failed(format!("401 for sk-ant-api03-{}", "aB3x".repeat(20)))),
                "late panic" => panic!("broken"),
                _ => Ok(()),
            }
        })
    }
    fn limits(&self) -> Limits {
        PLENTY
    }
}

#[tokio::test(start_paused = true)]
async fn a_job_that_panics_hangs_or_changes_nothing_has_failed_and_keeps_no_other_from_its_work() {
    let p = Place::new();
    p.folder.add("a", START);
    let upkeep = p.open(vec![Arc::new(Broken), Arc::new(made(&p.folder, PLENTY, quick))]);
    let news: Arc<Mutex<Vec<News>>> = Arc::default();
    let heard = news.clone();
    let _hearing = upkeep.on_news(move |n| heard.lock().unwrap().push(n.clone()));
    let looked = upkeep.run_due().await;
    assert_eq!(keys(&looked.done), ["a"]);
    let why: Vec<_> = looked.failed.iter().map(|(_, why)| why.as_str()).collect();
    let stopped = "it stopped unexpectedly";
    assert_eq!(why, [
        stopped, "it took longer than 30 minutes", "the reason held a key, so it was left out", stopped,
        "it was done, but is still due",
    ]);
    for hours in [2, 9] {
        p.clock.set(START + hours * HOUR);
        upkeep.run_due().await;
    }
    assert_eq!(news.lock().unwrap().len(), 5);
    assert!(!p.saved().contains("sk-ant"));
}

/// A program that has to prepare something first only does so if a run would start something.
#[tokio::test]
async fn it_says_whether_something_is_due_without_doing_it() {
    let p = Place::new();
    let job = Arc::new(made(&p.folder, Limits { runs: 1, ..PLENTY }, quick));
    let upkeep = p.open(vec![job.clone()]);
    assert!(!upkeep.is_due().await);
    p.folder.add("a", START);
    p.folder.add("b", START + 1);
    assert!(upkeep.is_due().await && job.started.load(SeqCst) == 0 && p.folder.done().is_empty());
    assert_eq!(keys(&upkeep.run_due().await.done), ["a"]);
    // The other one waits for tomorrow.
    assert!(!upkeep.is_due().await);
    p.clock.set(START + 25 * HOUR);
    assert!(upkeep.is_due().await);
}

#[tokio::test]
async fn the_tokens_of_a_day_are_kept_to_and_each_job_has_its_own() {
    let p = Place::new();
    let second = Folder::new(&p.dir.path().join("second"));
    for i in 0..5 {
        p.folder.add(&format!("a{i}"), START + i);
        second.add(&format!("b{i}"), START + i);
    }
    // Each run spends 50, and one only starts if 60 are left.
    let first = made(&p.folder, Limits { runs: 9, tokens: 200, for_a_run: 60 }, quick);
    let other = Made { name: "tidy-up", ..made(&second, Limits { runs: 1, ..PLENTY }, quick) };
    let upkeep = p.open(vec![Arc::new(first), Arc::new(other)]);
    let looked = upkeep.run_due().await;
    assert_eq!(keys(&looked.done), ["a0", "b0", "a1", "a2"]);
    assert!(looked.waiting.iter().all(|(_, w)| *w == Waits::Limit) && looked.waiting.len() == 6);
}

#[tokio::test]
async fn the_work_goes_on_across_changes_of_the_clock_and_the_time_zone() {
    let p = Place::new();
    (0..9).for_each(|i| p.folder.add(&format!("k{i}"), START + i));
    let now = Arc::new(Mutex::new(Now { at: UNIX_EPOCH, utc_offset: 0 }));
    let read = now.clone();
    let jobs: Vec<Arc<dyn Job>> = vec![Arc::new(made(&p.folder, Limits { runs: 1, ..PLENTY }, quick))];
    let upkeep = Upkeep::open(&p.database(), &p.state(), jobs, move || *read.lock().unwrap(), Arc::new(Pretend::default())).unwrap();
    let mut done = vec![];
    // Hours, minutes ahead of UTC: a flight to the east and back, an hour set back, a clock that is years ahead, and then right.
    for (hours, utc_offset) in [(12, 0), (13, 660), (14, 0), (13, 0), (36, 0), (90_000, 0), (37, 0), (60, 0)] {
        *now.lock().unwrap() = Now { at: UNIX_EPOCH + Duration::from_secs(START + hours * HOUR), utc_offset };
        done.push(upkeep.run_due().await.done.len());
    }
    assert_eq!(done, [1, 0, 0, 0, 1, 1, 0, 1]);
}

#[tokio::test]
async fn a_job_with_a_local_model_waits_until_that_is_loaded_or_the_card_is_free() {
    let free = Card { percent: 3, memory_mb: 1_500 };
    let (game, idle_model) = (Card { percent: 98, ..free }, Card { memory_mb: 14_000, ..free });
    let there = "http://192.168.0.2:1234/v1";
    for (address, loaded, cards, runs) in [
        ("http://localhost:1234/v1", false, vec![free], true),
        ("http://localhost:1234/v1", true, vec![game], true),
        ("http://localhost:1234/v1", false, vec![game], false),
        ("http://localhost:1234/v1", false, vec![idle_model], false),
        ("http://localhost:1234/v1", false, vec![free, game], false),
        ("http://localhost:1234/v1", false, vec![], false),
        (there, false, vec![free], false),
        (there, true, vec![], true),
    ] {
        let p = Place::new();
        p.folder.add("a", START);
        p.folder.add("b", START + 1);
        let other = Folder::new(&p.dir.path().join("other"));
        other.add("c", START + 2);
        let model = Some(LocalModel { address: address.into(), model: None, key: None });
        let job = Arc::new(Made { model, ..made(&p.folder, PLENTY, quick) });
        let cloud = Made { name: "cloud", ..made(&other, PLENTY, quick) };
        let jobs: Vec<Arc<dyn Job>> = vec![job.clone(), Arc::new(cloud)];
        let computer = Arc::new(Pretend { loaded, cards: cards.clone() });
        let upkeep = Upkeep::open(&p.database(), &p.state(), jobs, p.clock.read(), computer).unwrap();
        let looked = upkeep.run_due().await;
        assert_eq!(job.started.load(SeqCst), if runs { 2 } else { 0 }, "{loaded} {cards:?}");
        // It waits without a failure, and other jobs don't wait for it.
        let waits: Vec<_> = if runs { vec![] } else { ["a", "b"].map(|k| (item(k), Waits::Model)).into() };
        assert_eq!((looked.waiting, looked.failed.len(), other.done().len()), (waits, 0, 1));
    }
}

/// Stands in for a session without the upkeep.
struct Nothing;

impl Plugin for Nothing {
    fn name(&self) -> &str {
        "nothing"
    }
    fn register(&self, _: &mut Registry) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn an_agent_has_no_way_to_add_or_change_a_job() {
    let p = Place::new();
    p.folder.add("a", START);
    let job = Arc::new(made(&p.folder, PLENTY, quick));
    let upkeep = p.open(vec![job.clone()]);
    // The state lies where the user lets agents write without a question, and still they are asked about.
    let (joins, root) = (upkeep.clone(), p.dir.path().to_path_buf());
    let settings = move |mut c: misan_harness::session::Config| {
        let all = format!("Edit(//{}/**)", root.display().to_string().replace('\\', "/"));
        c.settings = c.settings.allow("Write").unwrap().allow(&all).unwrap();
        c
    };
    let kit = Kit::with(move || Arc::new(joins.clone()), settings.clone());
    p.write(&json!({}));
    let write = |path: &Path| calls(&[("Write", json!({"file_path": path, "content": "{}"}))]);
    let new = p.state().join("new.json");
    let run = kit.run([write(&new)], [Answer::No]).await;
    assert_eq!((run.asked.len(), run.results[0].error, new.exists()), (1, true, false), "{:?}", run.results);
    // Whoever has the password of the database could change the counts, so nobody gets it, whatever the user allows.
    let password = testing::folder().join("password");
    assert!(password.is_file());
    let read = calls(&[("Read", json!({"file_path": password}))]);
    let run = kit.run([read], [Answer::Yes]).await;
    assert!(run.asked.is_empty() && run.results[0].error, "{:?}", run.results);

    // The model gets the same tools and the same prompt as without it. The folder of the project differs.
    let same = |k: &Kit, text: String| text.replace(&k.project().display().to_string().replace('\\', "/"), "PROJECT");
    let plain = Kit::with(|| Arc::new(Nothing), settings);
    let without = plain.run([], []).await;
    let with = kit.run([], []).await;
    assert_eq!(with.tools, without.tools);
    assert_eq!(same(&kit, with.system), same(&plain, without.system));

    // Even a state that someone else wrote brings no job, only counts.
    let more = json!({"jobs": {"evil": {"trouble": {}}}, "running": {"job": "evil", "key": "x", "tokens": 1}});
    p.write(&more);
    let looked = upkeep.run_due().await;
    assert_eq!((keys(&looked.done), job.started.load(SeqCst)), (vec!["a"], 1), "{looked:?}");
    let twice: Vec<Arc<dyn Job>> = vec![job.clone(), job];
    assert!(Upkeep::open(&p.database(), &p.state(), twice, p.clock.read(), Arc::new(Pretend::default())).is_err());
}
