//! How long recorded requests stay, and what happens to them if a program dies.

mod common;

use common::*;
use misan_database::{testing, Database};
use misan_harness::wire::{Exchange, Half, Part};
use misan_plugin_traffic::clean::Body;
use misan_plugin_traffic::{Limits, Store, Tidied, Traffic};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);
const HOUR: Duration = Duration::from_secs(3600);

/// A clock that only goes on when it is told to.
#[derive(Clone, Default)]
struct Clock(Arc<AtomicU64>);

impl Clock {
    fn now(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000 + self.0.load(Ordering::SeqCst))
    }
    fn goes_on(&self, by: Duration) {
        self.0.fetch_add(by.as_secs(), Ordering::SeqCst);
    }
}

struct Home {
    dir: tempfile::TempDir,
    clock: Clock,
    db: Database,
}

impl Home {
    fn new() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(testing::place(&dir.path().join("traffic"))).unwrap();
        Home { dir, clock: Clock::default(), db }
    }

    fn folder(&self) -> PathBuf {
        self.dir.path().join("traffic")
    }

    fn open(&self) -> Store {
        let clock = self.clock.clone();
        Store::with(&self.db, &self.folder(), Limits::default(), move || clock.now()).unwrap()
    }

    fn bodies(&self) -> PathBuf {
        self.folder().join("bodies").join(&self.ask("SELECT folder FROM misan.traffic_files")[0])
    }

    fn ask(&self, sql: &str) -> Vec<String> {
        testing::ask(self.db.place(), sql)
    }
}

/// Records one page with this text, and gives its id.
fn page(store: &Store, clock: &Clock, name: &str, text: &str) -> String {
    let t = Traffic::new(store).unwrap();
    let half = |t: &str| Half { body: Some(t.into()), size: t.len() as u64, whole: true, ..Half::default() };
    t.wire().went(Exchange {
        part: Part::Page, session: Some("s".into()), at: clock.now(), took: Duration::from_millis(5), method: "GET".into(),
        address: format!("https://a.example/{name}"), status: Some(200), sent: half(""), got: half(text),
    });
    t.flush();
    assert_eq!(t.trouble(), None);
    store.newest(None, 100).unwrap().into_iter().find(|k| k.what.address.ends_with(name)).unwrap().id
}

fn files(folder: &Path) -> usize {
    let count = |f: &Path| std::fs::read_dir(f).unwrap().count();
    let bodies = std::fs::read_dir(folder.join("bodies")).unwrap().flatten().map(|f| count(&f.path()));
    bodies.sum::<usize>() + count(&folder.join("certificates"))
}

#[test]
fn only_evidence_outlives_its_time() {
    let h = Home::new();
    let store = h.open();
    let long = "a long line\n".repeat(10_000);
    let ids: Vec<_> = [("old", "short"), ("old-long", &long), ("proof", "short"), ("proof-long", &long)].iter().map(|(n, t)| page(&store, &h.clock, n, t)).collect();
    assert_eq!(files(&h.folder()), 2);
    let sums: Vec<_> = ids[2..].iter().map(|id| store.keep(id, "goal").unwrap()).collect();
    assert!(sums[0].len() == 64 && sums[0] != sums[1]);
    // Again gives the same, and one can be for two goals.
    assert_eq!(store.keep(&ids[2], "goal").unwrap(), sums[0]);
    assert_eq!(store.keep(&ids[2], "other").unwrap(), sums[0]);

    h.clock.goes_on(KEEP - HOUR);
    let new = page(&store, &h.clock, "new", "short");
    assert_eq!(store.tidy().unwrap(), Some(Tidied::default()));
    assert_eq!(store.newest(None, 100).unwrap().len(), 5);

    h.clock.goes_on(HOUR + HOUR);
    assert_eq!(store.tidy().unwrap(), Some(Tidied { requests: 2, files: 1 }));
    let left: Vec<_> = store.newest(None, 100).unwrap().into_iter().map(|k| k.id).collect();
    assert!(left.len() == 3 && [&new, &ids[2], &ids[3]].iter().all(|id| left.contains(id)), "{left:?}");
    assert!(store.get(&ids[0]).unwrap().is_none() && store.keep(&ids[0], "goal").unwrap_err().to_string().contains("no more"));
    let proof = store.evidence(&ids[3], "goal").unwrap();
    assert_eq!(proof.what.got.body, Body::Text(long));

    // A later start deletes too, and evidence goes once no goal needs it.
    h.clock.goes_on(KEEP + KEEP);
    drop(store);
    let store = h.open();
    assert_eq!(store.newest(None, 100).unwrap().len(), 2);
    assert_eq!(store.release("goal").unwrap(), 2);
    assert_eq!(store.tidy().unwrap(), Some(Tidied { requests: 1, files: 1 }));
    assert_eq!(store.of_goal("other").unwrap(), [(ids[2].clone(), sums[0].clone())]);
    assert_eq!(store.release("other").unwrap(), 1);
    assert_eq!(store.tidy().unwrap(), Some(Tidied { requests: 1, files: 0 }));
    assert_eq!((h.ask("SELECT id FROM misan.traffic").len(), files(&h.folder())), (0, 0));
}

#[test]
fn what_is_deleted_is_in_no_file_of_the_tables() {
    let h = Home::new();
    let store = h.open();
    page(&store, &h.clock, "old", "a-marker-that-goes");
    let holds = || std::fs::read_dir(testing::files(h.db.place())).unwrap().flatten().any(|f| {
        std::fs::read(f.path()).unwrap_or_default().windows(18).any(|w| w == b"a-marker-that-goes")
    });
    assert!(holds());
    h.clock.goes_on(KEEP + HOUR);
    store.tidy().unwrap();
    until(|| !holds());
    assert!(!holds());
}

#[test]
fn evidence_that_was_changed_proves_nothing() {
    let h = Home::new();
    let store = h.open();
    let (short, long) = (page(&store, &h.clock, "short", "all is well"), page(&store, &h.clock, "long", &"x".repeat(100_000)));
    for id in [&short, &long] {
        store.keep(id, "goal").unwrap();
        store.evidence(id, "goal").unwrap();
        assert!(store.evidence(id, "another").is_err());
    }
    testing::beside(h.db.place(), &format!("UPDATE misan.traffic SET status = 404 WHERE id = '{short}'"));
    let file = std::fs::read_dir(h.bodies()).unwrap().next().unwrap().unwrap().path();
    std::fs::write(&file, "y".repeat(100_000)).unwrap();
    for id in [&short, &long] {
        let no = store.evidence(id, "goal").unwrap_err().to_string();
        assert!(no.contains("was changed since"), "{no}");
        // Nor can it become evidence for another goal as it is now.
        assert!(store.keep(id, "another").unwrap_err().to_string().contains("was changed since"));
    }
    std::fs::remove_file(&file).unwrap();
    assert!(store.evidence(&long, "goal").unwrap_err().to_string().contains("was changed since"));
    // The database itself doesn't let go of evidence.
    let gone = h.db.work(|w| w.run("DELETE FROM traffic WHERE id = $1", &[&short]));
    assert!(gone.is_err());
}

#[test]
fn of_two_programs_only_one_deletes_at_a_time() {
    let h = Home::new();
    let (one, two) = (h.open(), h.open());
    let theirs = h.db.claim("traffic", Duration::from_secs(60)).unwrap().unwrap();
    assert_eq!((one.tidy().unwrap(), two.tidy().unwrap()), (None, None));
    drop(theirs);
    assert_eq!(two.tidy().unwrap(), Some(Tidied::default()));
}

/// What the program does that gets killed: it records long and short pages without an end. Only then does this test do anything.
#[test]
fn records_until_it_is_killed() {
    let Ok(folder) = std::env::var("TRAFFIC_KILLED") else { return };
    let folder = PathBuf::from(folder);
    let store = Store::open(&Database::open(testing::place(&folder)).unwrap(), &folder).unwrap();
    // With a proxy, whose certificate is a file.
    let t = Traffic::new(&store).unwrap().beside_proxy(false);
    let dir = folder.with_file_name("project");
    std::fs::create_dir_all(&dir).unwrap();
    let run = tokio::runtime::Runtime::new().unwrap();
    let mut c = misan_harness::session::Config::new(Arc::new(Quiet), misan_harness::settings::Settings::new(&dir).unwrap(), Arc::new(Quiet));
    t.offer(&mut c);
    let _agent = run.block_on(misan_harness::session::start(c)).unwrap();
    let mut told = false;
    loop {
        for size in [10, 200_000, 70_000] {
            let half = Half { body: Some(vec![b'x'; size]), size: size as u64, whole: true, ..Half::default() };
            t.wire().went(Exchange {
                part: Part::Page, session: None, at: SystemTime::now(), took: Duration::ZERO, method: "GET".into(), address: "https://a.example/".into(),
                status: Some(200), sent: half.clone(), got: half,
            });
        }
        t.flush();
        if !std::mem::replace(&mut told, true) {
            println!("begins");
        }
    }
}

struct Quiet;

impl misan_harness::model::Model for Quiet {
    fn name(&self) -> &str {
        "quiet"
    }
    fn reply<'a>(
        &'a self, _: misan_harness::model::Request<'a>, _: &'a mut misan_harness::model::Heard<'a>,
    ) -> futures::future::BoxFuture<'a, Result<misan_harness::model::Reply, misan_harness::model::ModelError>> {
        panic!("it was asked")
    }
}

impl misan_harness::guard::Approver for Quiet {
    fn ask<'a>(&'a self, _: &'a misan_harness::guard::Question) -> futures::future::BoxFuture<'a, misan_harness::guard::Answer> {
        Box::pin(async { misan_harness::guard::Answer::No })
    }
    fn choose<'a>(&'a self, _: &'a [misan_harness::guard::Choice]) -> futures::future::BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}

#[test]
fn a_killed_program_leaves_nothing_that_can_not_be_deleted() {
    use std::io::BufRead;
    let h = Home::new();
    drop(h.open());
    let mut orphans = 0;
    for round in 0..12 {
        let mut program = std::process::Command::new(std::env::current_exe().unwrap());
        program.args(["records_until_it_is_killed", "--exact", "--nocapture"]).env("TRAFFIC_KILLED", h.folder());
        let mut program = program.stdout(std::process::Stdio::piped()).spawn().unwrap();
        let begun = std::io::BufReader::new(program.stdout.take().unwrap()).lines().map_while(Result::ok).any(|l| l.contains("begins"));
        assert!(begun);
        std::thread::sleep(Duration::from_millis(20 + 7 * round));
        program.kill().unwrap();
        program.wait().unwrap();
        let named = h.ask("SELECT sent_file FROM misan.traffic WHERE sent_file IS NOT NULL UNION ALL SELECT got_file FROM misan.traffic WHERE got_file IS NOT NULL");
        orphans += std::fs::read_dir(h.bodies()).unwrap().count() - named.len();
    }
    // Also one of a write that was cut short, in case none of the kills met that moment.
    std::fs::write(h.bodies().join("1000-abc-got.txt"), "half").unwrap();
    assert!(orphans < 100 && files(&h.folder()) > 4 * 12, "{orphans} {}", files(&h.folder()));
    // Each start took away the one that the program before had left.
    assert_eq!(std::fs::read_dir(h.folder().join("certificates")).unwrap().count(), 1);
    let store = Store::with(&h.db, &h.folder(), Limits::default(), || SystemTime::now() + KEEP + HOUR).unwrap();
    assert_eq!((h.ask("SELECT id FROM misan.traffic").len(), files(&h.folder())), (0, 0));
    assert_eq!(store.trouble(), None);
}

#[test]
fn a_file_that_is_just_being_written_and_those_of_others_stay() {
    let h = Home::new();
    let store = h.open();
    let now = h.clock.now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    for name in [format!("{now}-a-sent.txt"), "1-notes.txt".into(), "mine.txt".into(), "1000-a-got.txt".into()] {
        std::fs::write(h.bodies().join(name), "x").unwrap();
    }
    assert_eq!(store.tidy().unwrap(), Some(Tidied { requests: 0, files: 1 }));
    assert_eq!(files(&h.folder()), 3);
}

#[test]
fn time_and_sizes_can_be_set() {
    let h = Home::new();
    let clock = h.clock.clone();
    let limits = Limits { keep: HOUR, in_table: 10, most: 100 };
    let store = Store::with(&h.db, &h.folder(), limits, move || clock.now()).unwrap();
    page(&store, &h.clock, "short", "short");
    page(&store, &h.clock, "file", &"x".repeat(50));
    page(&store, &h.clock, "size", &"x".repeat(101));
    assert_eq!(files(&h.folder()), 1);
    let sizes: Vec<_> = store.newest(None, 9).unwrap().iter().filter(|k| matches!(k.what.got.body, Body::Not(_))).map(|k| k.what.got.size).collect();
    assert_eq!(sizes, [101]);
    h.clock.goes_on(HOUR + HOUR);
    assert_eq!(store.tidy().unwrap(), Some(Tidied { requests: 3, files: 1 }));
}

/// As goals see it, which know nothing of requests.
#[test]
fn a_request_is_evidence_by_the_trait_of_the_base() {
    let h = Home::new();
    let store = h.open();
    let (id, _) = (page(&store, &h.clock, "one", "short"), page(&store, &h.clock, "two", "short"));
    let e: Arc<dyn misan_harness::evidence::Evidence> = Arc::new(store.clone());
    // An agent asks a model with each step, and of that there are only figures.
    let t = Traffic::new(&store).unwrap();
    let nothing = Half::default;
    t.wire().went(Exchange {
        part: Part::Model, session: Some("s".into()), at: h.clock.now(), took: Duration::ZERO, method: "POST".into(), address: "https://model.example/".into(),
        status: Some(200), sent: nothing(), got: nothing(),
    });
    drop(t);
    assert_eq!(store.newest(Some("s"), 9).unwrap().len(), 3);
    let newest = e.newest("s", 9).unwrap();
    assert!(newest.len() == 2 && newest.iter().any(|(i, line)| *i == id && line.contains("https://a.example/one -> 200")), "{newest:?}");
    assert!(e.newest("other", 9).unwrap().is_empty());
    // The start of an id is enough.
    let sum = e.keep(&id[..12], "task 1").unwrap();
    assert_eq!(store.of_goal("task 1").unwrap(), [(id.clone(), sum.clone())]);
    let shown = e.check(&id[..12], "task 1").unwrap();
    // A page is what others wrote, and nobody knows what its session had read when it asked for it.
    assert!(shown.id == id && shown.sha256 == sum && shown.from_others && shown.folders.is_empty() && shown.session.as_deref() == Some("s") && shown.line.contains("a.example/one"), "{shown:?}");
    assert!(e.check(&id, "task 2").is_err() && e.keep("zzzz", "task 1").is_err() && e.keep(&id[..3], "task 1").is_err() && e.keep("", "task 1").is_err());
    h.clock.goes_on(KEEP + HOUR);
    store.tidy().unwrap();
    assert_eq!(e.newest("s", 9).unwrap().iter().map(|(i, _)| i).collect::<Vec<_>>(), [&id]);
    e.release("task 1").unwrap();
    store.tidy().unwrap();
    assert!(e.newest("s", 9).unwrap().is_empty() && e.check(&id, "task 1").is_err());
}

/// The user finds the requests of a goal or a session, also if they are older than the newest few.
#[test]
fn the_user_sees_the_requests_of_a_goal_or_a_session_and_older_ones() {
    let h = Home::new();
    let store = h.open();
    let old = page(&store, &h.clock, "first", "short");
    store.keep(&old, "goal 3").unwrap();
    for i in 0..45 {
        // Some at the same moment.
        h.clock.goes_on(Duration::from_millis(i % 3));
        page(&store, &h.clock, &format!("page-{i:02}"), "short");
    }
    let db = h.db.clone();
    let r = misan_plugin_traffic::Recording::for_days(&db, store.folder(), None).unwrap();
    let ids = |t: &str| t.lines().filter(|l| l.contains(" UTC ")).map(|l| l.split(' ').next().unwrap().to_string()).collect::<Vec<_>>();
    // From list to list by what each says at its end, with none missing and none twice.
    let (mut all, mut rest) = (vec![], "session s".to_string());
    for count in [20, 20, 6] {
        let shown = r.command(&rest, 0).unwrap();
        assert_eq!(ids(&shown).len(), count, "{shown}");
        all.extend(ids(&shown));
        let next = shown.lines().find_map(|l| l.strip_prefix("/traffic ")?.strip_suffix(" goes further back."));
        assert_eq!(next.is_some(), count == 20, "{shown}");
        rest = next.unwrap_or_default().into();
        assert!(rest.is_empty() || rest.starts_with("session s before "), "{rest}");
    }
    let expected: Vec<_> = store.newest(None, 100).unwrap().iter().map(|k| k.id[..8].to_string()).collect();
    assert_eq!(all, expected);
    assert_eq!(ids(&r.command("goal 3", 0).unwrap()), [&old[..8]]);
    assert_eq!(ids(&r.command("goal #3", 0).unwrap()), [&old[..8]]);
    assert!(r.command(&old[..8], 0).unwrap().contains("Got, 5 bytes"));
    for nothing in ["goal 4", "session other"] {
        assert!(r.command(nothing, 0).unwrap().contains("No such web request"));
    }
    for wrong in ["goal", "since yesterday", "session", "before zz"] {
        assert!(r.command(wrong, 0).is_err(), "{wrong}");
    }
}

/// Another program with a shorter time, or another database for the same folder, takes nothing away.
#[test]
fn each_request_keeps_its_own_time_and_each_database_its_own_files() {
    let h = Home::new();
    let store = h.open();
    page(&store, &h.clock, "long", &"x".repeat(100_000));
    h.clock.goes_on(HOUR * 48);
    let clock = h.clock.clone();
    let shorter = Store::with(&h.db, &h.folder(), Limits { keep: HOUR, ..Limits::default() }, move || clock.now()).unwrap();
    assert_eq!(shorter.tidy().unwrap(), Some(Tidied::default()));
    let other = Database::open(testing::place(&h.dir.path().join("other"))).unwrap();
    let clock = h.clock.clone();
    let theirs = Store::with(&other, &h.folder(), Limits::default(), move || clock.now()).unwrap();
    assert_eq!(theirs.tidy().unwrap(), Some(Tidied::default()));
    assert!(theirs.bodies() != store.bodies() && matches!(store.newest(None, 1).unwrap()[0].what.got.body, Body::Text(_)));
}

#[test]
fn what_can_not_be_saved_is_told() {
    let h = Home::new();
    let store = h.open();
    std::fs::remove_dir_all(h.bodies()).unwrap();
    let t = Traffic::new(&store).unwrap();
    let half = Half { body: Some(vec![b'x'; 100_000]), size: 100_000, whole: true, ..Half::default() };
    t.wire().went(Exchange {
        part: Part::Page, session: None, at: h.clock.now(), took: Duration::ZERO, method: "GET".into(), address: "https://a.example/".into(), status: Some(200),
        sent: Half::default(), got: half,
    });
    t.flush();
    assert_eq!(t.trouble().as_deref(), Some("Web requests that could not be recorded: 1."));
}
