//! Texts that several programs change together, and what goes with them: each change counts once, whatever breaks in between.

mod common;

use common::{Between, COMMIT};
use misan_database::testing::{self, ask, beside, Own};
use misan_database::{Database, Error, Place, Server, Shared, Two, Work};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

type Texts = Mutex<Vec<String>>;

const SOON: Duration = Duration::from_secs(20);

fn place() -> (tempfile::TempDir, Place) {
    let dir = tempfile::tempdir().unwrap();
    let place = testing::place(&dir.path().join("store"));
    (dir, place)
}

fn cut(place: &Place) {
    let ours = "datname = current_database() AND application_name LIKE 'misan %'";
    beside(place, &format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE {ours}"));
}

fn until(what: impl Fn() -> bool) {
    let start = Instant::now();
    while !what() {
        assert!(start.elapsed() < SOON, "this took too long");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn zero() -> Result<String, Error> {
    Ok("0".into())
}

/// Counts one more, and says the new number.
fn add(text: &str) -> Result<(Option<String>, String), Error> {
    let n = text.parse::<u32>().map_err(|e| Error::Other(e.to_string()))? + 1;
    Ok((Some(n.to_string()), format!("now {n}")))
}

#[test]
fn only_the_first_text_of_the_first_program_counts() {
    let (_dir, place) = place();
    let (made, all) = (AtomicU32::new(0), Texts::default());
    let together = Barrier::new(8);
    std::thread::scope(|s| {
        for n in 0..8 {
            let (place, made, all, together) = (&place, &made, &all, &together);
            s.spawn(move || {
                let db = Database::open(place.clone()).unwrap();
                let first = || {
                    made.fetch_add(1, Ordering::SeqCst);
                    // Long enough for all others to come meanwhile.
                    std::thread::sleep(Duration::from_millis(200));
                    Ok(format!("of {n}"))
                };
                together.wait();
                let text = db.shared("count", first).unwrap().read().unwrap();
                all.lock().unwrap().push(text);
            });
        }
    });
    let all = all.into_inner().unwrap();
    assert_eq!((made.into_inner(), all.len()), (1, 8));
    assert!(all.iter().all(|t| *t == all[0]), "{all:?}");
}

#[test]
fn a_first_text_that_can_not_be_given_leaves_nothing_and_is_asked_for_again() {
    let (_dir, place) = place();
    let db = Database::open(place).unwrap();
    let e = db.shared("count", || Err(Error::Other("walnut".into()))).err().unwrap();
    assert_eq!(e, Error::Other("walnut".into()));
    assert_eq!(db.shared("count", zero).unwrap().read().unwrap(), "0");
    // The names are apart.
    assert_eq!(db.shared("other", || Ok("x".into())).unwrap().read().unwrap(), "x");
    assert_eq!(db.shared("count", || Ok("5".into())).unwrap().read().unwrap(), "0");
}

#[test]
fn of_many_changes_at_once_each_counts() {
    let (_dir, place) = place();
    let mut said: Vec<String> = std::thread::scope(|s| {
        let all: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    let shared = Database::open(place.clone()).unwrap().shared("count", zero).unwrap();
                    (0..25).map(|_| shared.change(add).unwrap()).collect::<Vec<_>>()
                })
            })
            .collect();
        all.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(Database::open(place).unwrap().shared("count", zero).unwrap().read().unwrap(), "100");
    said.sort();
    said.dedup();
    assert_eq!(said.len(), 100, "two got the same answer");
}

#[test]
fn a_change_that_is_refused_or_changes_nothing_leaves_the_text() {
    let (_dir, place) = place();
    let shared = Database::open(place).unwrap().shared("count", zero).unwrap();
    assert_eq!(shared.change(|t| Ok((None, format!("is {t}")))).unwrap(), "is 0");
    assert_eq!(shared.change(|_| Err(Error::Other("no".into()))), Err(Error::Other("no".into())));
    // PostgreSQL has no room for this letter. That is said, and nothing is cut off.
    assert!(matches!(shared.change(|_| Ok((Some("a\0b".into()), String::new()))), Err(Error::Refused(_))));
    assert_eq!(shared.read().unwrap(), "0");
    // As JSON writes it, it stays as it is, and so does the order.
    let text = "{\"b\": \"\\u0000 ü \u{1F980}\",\n \"a\": 1.0}";
    shared.change(|_| Ok((Some(text.into()), String::new()))).unwrap();
    assert_eq!(shared.read().unwrap(), text);
}

/// A program with a line that a test can break, and one beside it.
fn broken(name: &str) -> (Own, Between, Database, Database) {
    let own = Own::new(name);
    let between = Between::new(own.port());
    let one = Database::open(Place::named(&own.address(between.port)).unwrap()).unwrap();
    let two = Database::open(own.place()).unwrap();
    (own, between, one, two)
}

#[test]
fn a_change_that_was_saved_while_its_answer_got_lost_counts_once() {
    let (_own, between, one, two) = broken("shared-lost");
    let (mine, theirs) = (one.shared("count", zero).unwrap(), two.shared("count", zero).unwrap());
    for n in 1..4 {
        between.swallow(COMMIT);
        assert_eq!(mine.change(add).unwrap(), format!("now {}", 2 * n - 1));
        assert!(between.swallow.lock().unwrap().is_none());
        assert_eq!(theirs.change(add).unwrap(), format!("now {}", 2 * n));
    }
    // The same while a name is held.
    let held = one.hold("work").unwrap().unwrap();
    between.swallow(COMMIT);
    assert_eq!(mine.change_while(&held, add).unwrap(), "now 7");
    // It broke before it was saved.
    between.swallow("UPDATE shared");
    assert_eq!(mine.change(add).unwrap(), "now 8");
    assert_eq!(theirs.read().unwrap(), "8");
}

/// The answer is remembered by itself, since the text says nothing any more once another program has changed it.
#[test]
fn a_change_whose_answer_got_lost_counts_once_though_another_program_changed_the_text_since() {
    let (own, between, one, two) = broken("shared-between");
    let (mine, theirs) = (one.shared("count", zero).unwrap(), two.shared("count", zero).unwrap());
    // No new line gets through until the other program is done.
    let paused = between.paused.clone();
    between.swallow(COMMIT);
    std::thread::scope(|s| {
        let place = own.place();
        s.spawn(move || {
            until(|| ask(&place, "SELECT data FROM misan.shared WHERE name = 'count'") == ["1"]);
            assert_eq!(theirs.change(add).unwrap(), "now 2");
            paused.store(false, Ordering::SeqCst);
        });
        let mut tries = 0;
        let said = mine.change(|t| {
            tries += 1;
            between.paused.store(true, Ordering::SeqCst);
            add(t)
        });
        assert_eq!((said.as_deref(), tries), (Ok("now 1"), 1));
    });
    assert_eq!(mine.read().unwrap(), "2");
}

#[test]
fn a_change_goes_on_after_the_server_was_killed() {
    let own = Own::new("shared-killed");
    let shared = Database::open(own.place()).unwrap().shared("count", zero).unwrap();
    for n in 1..4 {
        own.kill();
        assert_eq!(shared.change(add).unwrap(), format!("now {n}"));
    }
}

/// Whoever hears that it isn't known whether a change was saved can't count it, but every other one counts once.
#[test]
fn of_two_programs_no_change_is_lost_or_counts_twice_while_the_server_is_killed() {
    let own = Own::new("shared-two");
    let counts: Vec<(u32, u32)> = std::thread::scope(|s| {
        let all: Vec<_> = (0..2)
            .map(|_| {
                let shared = Database::open(Place::own(own.another())).unwrap().shared("count", zero).unwrap();
                s.spawn(move || {
                    let (mut sure, mut unsure) = (0, 0);
                    for _ in 0..150 {
                        match shared.change(add) {
                            Ok(_) => sure += 1,
                            Err(Error::Away(_)) => unsure += 1,
                            Err(e) => panic!("{e:?}"),
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    (sure, unsure)
                })
            })
            .collect();
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(300));
            if let Some(pid) = own.pid() {
                // It can have ended meanwhile.
                let _ = std::panic::catch_unwind(|| testing::kill(pid));
            }
        }
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let is: u32 = Database::open(own.place()).unwrap().shared("count", zero).unwrap().read().unwrap().parse().unwrap();
    let (sure, unsure) = counts.iter().fold((0, 0), |(a, b), (c, d)| (a + c, b + d));
    assert!(sure >= 250 && (sure..=sure + unsure).contains(&is), "{is}, but {sure} are sure and {unsure} are not");
}

#[test]
fn old_answers_go_and_new_ones_stay() {
    let (_dir, place) = place();
    let shared = Database::open(place.clone()).unwrap().shared("count", zero).unwrap();
    beside(&place, "INSERT INTO misan.answers VALUES('old', '', now() - INTERVAL '25 hours'), ('new', '', now() - INTERVAL '23 hours')");
    shared.change(add).unwrap();
    assert_eq!(ask(&place, "SELECT id FROM misan.answers WHERE id IN ('old', 'new')"), ["new"]);
    assert_eq!(ask(&place, "SELECT count(*)::text FROM misan.answers"), ["2"]);
}

#[test]
fn a_change_for_a_name_that_was_lost_is_refused() {
    let (_dir, place) = place();
    let (one, two) = (Database::open(place.clone()).unwrap(), Database::open(place.clone()).unwrap());
    let shared = one.shared("count", zero).unwrap();
    let held = one.hold("work").unwrap().unwrap();
    assert_eq!(shared.change_while(&held, add).unwrap(), "now 1");
    // Nobody took it, so it goes on.
    cut(&place);
    assert_eq!(shared.change_while(&held, add).unwrap(), "now 2");
    cut(&place);
    drop(two.hold("work").unwrap().unwrap());
    assert_eq!(shared.change_while(&held, add), Err(Error::Taken("work".into())));
    assert_eq!(shared.read().unwrap(), "2");
    // Another line can't tell whether the name is still held.
    let theirs = two.hold("else").unwrap().unwrap();
    let e = shared.change_while(&theirs, add).unwrap_err().to_string();
    assert!(e.contains("another line"), "{e}");
    assert_eq!(shared.read().unwrap(), "2");
}

const FOLDER: &str = "MISAN_TEST_HOLDS_IN";

/// Tests nothing. Others start it as a program that holds a name until it is killed.
#[test]
fn holds_a_name_for_another_test() {
    let Some(folder) = std::env::var_os(FOLDER).map(PathBuf::from) else { return };
    let db = Database::open(testing::place(&folder)).unwrap();
    let _held = db.hold("waits 1").unwrap().unwrap();
    println!("\nholds it");
    std::thread::sleep(Duration::from_secs(300));
}

fn holder(folder: &Path) -> Child {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "holds_a_name_for_another_test", "--nocapture"]).env(FOLDER, folder).stdout(Stdio::piped());
    let mut child = c.spawn().unwrap();
    let mut said = BufReader::new(child.stdout.as_mut().unwrap()).lines().map_while(Result::ok);
    assert!(said.any(|l| l == "holds it"), "it holds nothing");
    child
}

#[test]
fn what_others_hold_is_known_by_the_beginning_of_the_name_and_a_killed_program_holds_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("store");
    let (one, two) = (Database::open(testing::place(&folder)).unwrap(), Database::open(testing::place(&folder)).unwrap());
    let ours = one.hold("waits 7").unwrap().unwrap();
    // One's own doesn't count for oneself.
    assert!(!one.held_elsewhere("waits ").unwrap() && two.held_elsewhere("waits ").unwrap());
    assert!(!two.held_elsewhere("work").unwrap() && !two.held_elsewhere("wait_ ").unwrap() && !two.held_elsewhere("%").unwrap());
    // Also not on a new line.
    cut(one.place());
    assert!(!one.held_elsewhere("waits ").unwrap() && two.held_elsewhere("waits ").unwrap());
    drop(ours);
    assert!(!two.held_elsewhere("waits ").unwrap());
    let mut other = holder(&folder);
    assert!(one.held_elsewhere("waits ").unwrap());
    other.kill().unwrap();
    other.wait().unwrap();
    // It leaves its note, but the lock is gone with it.
    until(|| !one.held_elsewhere("waits ").unwrap());
    assert_eq!(ask(one.place(), "SELECT name FROM misan.holders"), ["waits 1"]);
}

#[test]
fn a_text_goes_once_nobody_holds_its_name() {
    let (_dir, place) = place();
    let (one, two) = (Database::open(place.clone()).unwrap(), Database::open(place).unwrap());
    let held = one.hold("trial 1").unwrap().unwrap();
    let texts: Vec<Shared> = ["trial 1", "trial 2", "count"].iter().map(|n| one.shared(n, zero).unwrap()).collect();
    for db in [&one, &two] {
        db.forget_unheld("trial ").unwrap();
        assert!(texts[0].read().is_ok() && texts[2].read().is_ok());
    }
    for gone in [texts[1].read(), texts[1].change(add)] {
        let e = gone.unwrap_err().to_string();
        assert!(e.contains("trial 2"), "{e}");
    }
    drop(held);
    two.forget_unheld("trial ").unwrap();
    assert!(texts[0].read().is_err());
    assert_eq!(texts[2].read().unwrap(), "0");
}

/// What it says, and that it doesn't take longer than this and a little.
fn in_time<T>(most: Duration, what: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    let start = Instant::now();
    let done = what();
    assert!(start.elapsed() < most + Duration::from_secs(2), "{:?}", start.elapsed());
    done
}

#[test]
fn a_look_that_may_not_take_long_ends_in_time() {
    let (_dir, place) = place();
    let db = Database::open(place.clone()).unwrap();
    let shared = db.shared("count", zero).unwrap();
    let short = Duration::from_millis(500);
    assert_eq!(shared.read_within(short).unwrap(), "0");
    // The answer takes too long. It is still waited for, but beside whoever asked.
    let e = in_time(short, || db.look_within(short, |w| w.batch("SELECT pg_sleep(5)"))).unwrap_err();
    assert!(matches!(e, Error::Away(_)), "{e:?}");
    assert_eq!(shared.read_within(SOON).unwrap(), "0");
    // The line is in use.
    std::thread::scope(|s| {
        let (tell, hear) = std::sync::mpsc::channel();
        let db = &db;
        s.spawn(move || {
            db.work(|_| {
                tell.send(()).unwrap();
                std::thread::sleep(short * 5);
                Ok::<_, Error>(())
            })
        });
        hear.recv().unwrap();
        assert!(matches!(in_time(short, || shared.read_within(short)), Err(Error::Away(_))));
    });
    // It only looks.
    let e = db.look_within(SOON, |w| w.batch("DELETE FROM shared")).unwrap_err();
    assert!(matches!(e, Error::Refused(_)), "{e:?}");
    // A line that broke is made again meanwhile.
    cut(&place);
    assert_eq!(shared.read_within(SOON).unwrap(), "0");
}

/// All that is held on the line would go with it, and another program could take it.
#[test]
fn a_slow_look_that_nobody_waits_for_any_more_costs_no_lock() {
    let (_dir, place) = place();
    let (one, two) = (Database::open(place.clone()).unwrap(), Database::open(place.clone()).unwrap());
    let shared = one.shared("count", zero).unwrap();
    let held = one.hold("session").unwrap().unwrap();
    let line = |db: &Database| -> i32 { db.look(|w| w.rows("SELECT pg_backend_pid()", &[])).unwrap()[0].get(0) };
    let before = line(&one);
    let (start, short) = (Instant::now(), Duration::from_millis(200));
    in_time(short, || one.look_within(short, |w| w.batch("SELECT pg_sleep(4)"))).unwrap_err();
    // Also not to those who ask while it goes on.
    while start.elapsed() < Duration::from_secs(5) {
        let _ = shared.read_within(Duration::from_millis(50));
        assert!(two.hold("session").unwrap().is_none(), "another program got it after {:?}", start.elapsed());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(shared.change_while(&held, add).unwrap(), "now 1");
    assert_eq!(line(&one), before, "the line was given up");
}

/// Else each question to a server that hangs would leave a thread.
#[test]
fn while_one_look_is_slow_no_other_that_may_not_take_long_begins() {
    let (_dir, place) = place();
    let (one, two) = (Database::open(place.clone()).unwrap(), Database::open(place).unwrap());
    let (mine, theirs) = (one.shared("count", zero).unwrap(), two.shared("count", zero).unwrap());
    let (short, begun) = (Duration::from_millis(100), Arc::new(AtomicU32::new(0)));
    one.look_within(short, |w| w.batch("SELECT count(*) FROM shared; SELECT pg_sleep(3)")).unwrap_err();
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                for _ in 0..3 {
                    let begun = begun.clone();
                    let count = move |_: &mut Work| {
                        begun.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    };
                    in_time(short, || one.look_within(short, count)).unwrap_err();
                }
            });
        }
    });
    // Whoever waits long enough gets an answer of its own, not that of the look before, which can be old.
    theirs.change(add).unwrap();
    assert_eq!(mine.read_within(SOON).unwrap(), "1");
    assert_eq!(begun.load(Ordering::SeqCst), 0);
}

#[test]
fn a_look_that_stops_unexpectedly_holds_up_no_other() {
    let (_dir, place) = place();
    let db = Database::open(place).unwrap();
    let shared = db.shared("count", zero).unwrap();
    let held = db.hold("session").unwrap().unwrap();
    let e = db.look_within(SOON, |_| -> Result<(), Error> { panic!("on purpose") }).unwrap_err().to_string();
    assert!(e.contains("unexpectedly"), "{e}");
    assert_eq!(shared.read_within(SOON).unwrap(), "0");
    assert_eq!(shared.change_while(&held, add).unwrap(), "now 1");
}

/// Else the server would go on after the program, or a test that starts it anew would meet it.
#[test]
fn a_look_keeps_nothing_once_its_answer_is_there() {
    let own = Own::new("within-ends");
    let folder = own.folder.join("data/postmaster.pid");
    let db = Database::open(own.place()).unwrap();
    let shared = db.shared("count", zero).unwrap();
    let mut own = own;
    own.stop();
    assert_eq!(shared.read_within(SOON).unwrap(), "0");
    drop((shared, db));
    assert!(!folder.exists(), "the server still runs");
}

#[test]
fn a_look_that_may_not_take_long_ends_in_time_also_without_a_server() {
    let own = Own::new("within");
    let between = Between::new(own.port());
    let db = Database::open(Place::named(&own.address(between.port)).unwrap()).unwrap();
    let shared = db.shared("count", zero).unwrap();
    let short = Duration::from_millis(700);
    // New lines are ended at once, or taken while nobody answers on them.
    for door in [&between.closed, &between.paused] {
        door.store(true, Ordering::SeqCst);
        cut(&own.place());
        for _ in 0..3 {
            let e = in_time(short, || shared.read_within(short)).unwrap_err();
            assert!(matches!(e, Error::Away(_)), "{e:?}");
        }
        door.store(false, Ordering::SeqCst);
        until(|| shared.read_within(short).is_ok());
    }
    // One that was killed is started again.
    let db = Database::open(own.place()).unwrap();
    let shared = db.shared("count", zero).unwrap();
    own.kill();
    assert_eq!(shared.read_within(SOON).unwrap(), "0");
}

/// Why it doesn't work is said, not only that it took too long.
#[test]
fn a_look_that_may_not_take_long_says_why_the_server_does_not_start() {
    let own = Own::new("within-why");
    let shared = Database::open(own.place()).unwrap().shared("count", zero).unwrap();
    let file = own.folder.join("data/postgresql.conf");
    let good = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{good}\nwalnut = 1\n")).unwrap();
    own.kill();
    let mut said = shared.read_within(SOON * 3);
    // The process at the other end of our line can outlast the server for a moment, and answer once more.
    let start = Instant::now();
    while said.is_ok() && start.elapsed() < SOON {
        said = shared.read_within(SOON * 3);
    }
    let e = said.unwrap_err();
    assert!(matches!(&e, Error::Away(why) if why.contains("walnut")), "{e:?}");
    std::fs::write(&file, good).unwrap();
    assert_eq!(shared.read_within(SOON).unwrap(), "0");
}

#[test]
fn the_folder_of_our_own_server_is_known_and_that_of_a_named_one_is_not() {
    let own = Own::new("folder");
    // On Windows, a whole path has two forms.
    let known = Database::open(own.place()).unwrap().folder().map(|f| f.canonicalize().unwrap());
    assert_eq!(known, Some(own.folder.canonicalize().unwrap()));
    let named = Place::named(&own.address(own.port())).unwrap();
    assert_eq!(Database::open(named).unwrap().folder(), None);
}

#[test]
fn a_server_can_use_program_files_of_another_folder() {
    let own = Own::empty("programs-elsewhere");
    let told = Texts::default();
    let tell = |t: &str| told.lock().unwrap().push(t.into());
    let server = Server::start_with_programs(&own.folder, &testing::folder(), &tell).unwrap();
    let place = Place::own(server.into());
    // As lasting as that of a user.
    assert_eq!(ask(&place, "SELECT current_setting('fsync')"), ["on"]);
    assert_eq!(*told.lock().unwrap(), ["Setting up the database"]);
    let names = std::fs::read_dir(&own.folder).unwrap().flatten().map(|e| e.file_name().into_string().unwrap());
    assert!(!names.into_iter().any(|n| n.starts_with("postgresql")));
}

/// Two would unpack into the same folder.
#[test]
fn only_one_program_at_a_time_gets_the_program_files_of_a_folder() {
    let (own, files) = (Own::empty("files-wait"), Own::empty("files-of-many"));
    std::fs::create_dir_all(&files.folder).unwrap();
    let lock = std::fs::File::create(files.folder.join("starting")).unwrap();
    lock.lock().unwrap();
    let start = || Server::start_with_programs(&own.folder, &files.folder, &|_| {}).err().unwrap().to_string();
    // No archive of PostgreSQL, so that it ends at that and fetches nothing.
    for system in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "x86_64-apple-darwin", "aarch64-apple-darwin",
        "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"] {
        std::fs::write(files.folder.join(format!("postgresql-18.7.0-{system}.tar.gz")), "something else").unwrap();
    }
    std::thread::scope(|s| {
        let other = s.spawn(start);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!other.is_finished(), "it didn't wait");
        lock.unlock().unwrap();
        let e = other.join().unwrap();
        assert!(e.contains("not what it should be"), "{e}");
    });
}

/// The folder of the server can be that with the program files too.
#[test]
fn one_folder_can_be_named_for_both() {
    let own = Own::empty("both");
    testing::bring_programs(&own.folder).unwrap();
    let server = Server::start_with_programs(&own.folder, &own.folder, &|_| {}).unwrap();
    Database::open(Place::own(server.into())).unwrap();
}

#[test]
fn a_folder_with_the_program_files_needs_no_network() {
    let own = Own::empty("brought");
    testing::bring_programs(&own.folder).unwrap();
    let told = Texts::default();
    let server = Server::start(&own.folder, &|t| told.lock().unwrap().push(t.into())).unwrap();
    Database::open(Place::own(server.into())).unwrap();
    assert_eq!(*told.lock().unwrap(), ["Setting up the database"]);
}

/// Counts both one more, but the second one only up to 40.
fn add_two(one: &str, two: Option<&str>) -> Result<Two, Error> {
    let Some(two) = two else { return Ok((None, None, "there is one".into())) };
    let (one, (two, _)) = (add(one)?, add(two)?);
    Ok((one.0, two.filter(|n| n != "41"), one.1))
}

#[test]
fn two_texts_change_together_or_not_at_all() {
    let (own, between, one, two) = broken("shared-both");
    let (mine, theirs) = (one.shared("count", zero).unwrap(), two.shared("count", zero).unwrap());
    // One that isn't there isn't made.
    assert_eq!(mine.change_two("its", add_two).unwrap(), "there is one");
    assert!(mine.change_two("its", |_, _| Ok((Some("5".into()), Some("5".into()), String::new()))).is_err());
    assert_eq!((mine.read().unwrap().as_str(), one.shared("its", zero).unwrap().read().unwrap().as_str()), ("0", "0"));
    let its = two.shared("its", zero).unwrap();
    // A letter that PostgreSQL has no room for, in either of the two.
    for (a, b) in [("a\0", "1"), ("1", "a\0")] {
        assert!(mine.change_two("its", |_, _| Ok((Some(a.into()), Some(b.into()), String::new()))).is_err());
        assert_eq!((mine.read().unwrap().as_str(), its.read().unwrap().as_str()), ("0", "0"));
    }
    // It broke before and after it was saved.
    for (n, what) in [COMMIT, "UPDATE shared"].into_iter().enumerate() {
        between.swallow(what);
        assert_eq!(mine.change_two("its", add_two).unwrap(), format!("now {}", n + 1));
        assert!(between.swallow.lock().unwrap().is_none());
    }
    // Only the other one changes, and its answer gets lost.
    between.swallow(COMMIT);
    let only = |_: &str, two: Option<&str>| add(two.unwrap()).map(|(two, said)| (None, two, said));
    assert_eq!(mine.change_two("its", only).unwrap(), "now 3");
    assert_eq!((theirs.read().unwrap().as_str(), its.read().unwrap().as_str()), ("2", "3"));
    // Several at once.
    std::thread::scope(|s| {
        for _ in 0..4 {
            let shared = Database::open(own.place()).unwrap().shared("count", zero).unwrap();
            s.spawn(move || (0..10).for_each(|_| assert!(shared.change_two("its", add_two).is_ok())));
        }
    });
    assert_eq!((theirs.read().unwrap().as_str(), its.read().unwrap().as_str()), ("42", "40"));
}

#[test]
fn whoever_changes_the_second_of_two_texts_alone_waits_for_the_others() {
    let (_dir, place) = place();
    let db = Database::open(place.clone()).unwrap();
    db.shared("count", zero).unwrap();
    let its = db.shared("its", zero).unwrap();
    std::thread::scope(|s| {
        for n in 0..4 {
            let db = Database::open(place.clone()).unwrap();
            s.spawn(move || {
                let (count, its) = (db.shared("count", zero).unwrap(), db.shared("its", zero).unwrap());
                for _ in 0..40 {
                    let both = |_: &str, its: Option<&str>| add(its.unwrap()).map(|(new, said)| (None, new, said));
                    if n % 2 == 0 { count.change_two("its", both).unwrap() } else { its.change(add).unwrap() };
                }
            });
        }
    });
    assert_eq!(its.read().unwrap(), "160");
    // It can't be both of the two.
    assert!(its.change_two("its", add_two).is_err());
}
