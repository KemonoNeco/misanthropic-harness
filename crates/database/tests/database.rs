//! The connection, table changes, locks, claims, wake-ups and deletions, each on a real server.

use misan_database::testing::{self, beside, Own};
use misan_database::{Database, Error, Place, Woken};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(5);

fn place() -> (tempfile::TempDir, Place) {
    let dir = tempfile::tempdir().unwrap();
    let place = testing::place(&dir.path().join("store"));
    (dir, place)
}

fn count(db: &Database, sql: &str) -> i64 {
    db.look(|w| w.rows(sql, &[])).unwrap()[0].get(0)
}

/// Ends all lines to this database but the one that does it.
fn cut(place: &Place) {
    beside(place, "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()");
}

#[test]
fn a_step_of_work_is_saved_whole_or_not_at_all_and_a_line_that_broke_is_made_again() {
    let (_dir, place) = place();
    let db = Database::open(place.clone()).unwrap();
    db.migrate("test", &["CREATE TABLE t(n BIGINT PRIMARY KEY)"]).unwrap();
    db.work(|w| w.run("INSERT INTO t VALUES(1)", &[])).unwrap();
    let e = db.work(|w| w.run("INSERT INTO t VALUES(2)", &[]).and_then(|_| w.run("INSERT INTO t VALUES(1)", &[]))).unwrap_err();
    assert!(matches!(&e, Error::Refused(why) if why.contains("23505")), "{e:?}");
    assert_eq!(count(&db, "SELECT sum(n)::bigint FROM t"), 1);
    cut(&place);
    assert_eq!(count(&db, "SELECT count(*) FROM t"), 1);
    // In the middle of a step: it is done again from the start.
    let tries = AtomicU32::new(0);
    db.work(|w| {
        w.run("INSERT INTO t VALUES(3)", &[])?;
        if tries.fetch_add(1, Ordering::SeqCst) == 0 {
            cut(&place);
        }
        w.run("INSERT INTO t VALUES(4)", &[])
    })
    .unwrap();
    assert_eq!((tries.into_inner(), count(&db, "SELECT sum(n)::bigint FROM t")), (2, 8));
}

#[test]
fn tables_change_in_numbered_steps_by_one_program_at_a_time() {
    let (_dir, place) = place();
    let steps = ["CREATE TABLE t(n BIGINT)", "INSERT INTO t VALUES(1)", "INSERT INTO t VALUES(2)"];
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| Database::open(place.clone()).unwrap().migrate("test", &steps[..2]).unwrap());
        }
    });
    let db = Database::open(place).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM t"), 1);
    // A step that fails leaves nothing of those before it either.
    assert!(db.migrate("test", &[steps[0], steps[1], steps[2], "nonsense"]).is_err());
    assert_eq!(count(&db, "SELECT count(*) FROM t"), 1);
    db.migrate("test", &steps).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM t"), 2);
    let e = db.migrate("test", &steps[..2]).unwrap_err().to_string();
    assert!(e.contains("later version"), "{e}");
}

#[test]
fn only_one_holds_a_name_also_after_the_line_broke() {
    let (_dir, place) = place();
    let (one, two) = (Database::open(place.clone()).unwrap(), Database::open(place.clone()).unwrap());
    let held = one.hold("session a").unwrap().unwrap();
    // Neither by the same program nor by another one.
    assert!(one.hold("session a").unwrap().is_none() && two.hold("session a").unwrap().is_none());
    assert!(two.hold("session b").unwrap().is_some());
    cut(&place);
    // At the next use it is locked again, before anything else.
    one.work(|w| held.check(w)).unwrap();
    assert!(two.hold("session a").unwrap().is_none());
    // The other program takes it while the line is gone, and gives it back. That doesn't go unnoticed.
    cut(&place);
    let theirs = two.hold("session a").unwrap().unwrap();
    drop(theirs);
    let e = one.work(|w| held.check(w)).unwrap_err();
    assert_eq!(e, Error::Taken("session a".into()));
    drop(held);
    assert!(two.hold("session a").unwrap().is_some());
    assert!(one.hold("session a").unwrap().is_some());
}

#[test]
fn a_claim_is_for_one_and_free_again_once_it_is_not_renewed() {
    let (_dir, place) = place();
    let (one, two) = (Database::open(place.clone()).unwrap(), Database::open(place).unwrap());
    let short = Duration::from_millis(400);
    let claim = one.claim("task", short).unwrap().unwrap();
    assert!(two.claim("task", short).unwrap().is_none());
    for _ in 0..4 {
        std::thread::sleep(short / 2);
        assert!(claim.renew(short).unwrap());
    }
    assert!(two.claim("task", short).unwrap().is_none());
    std::thread::sleep(short * 2);
    let theirs = two.claim("task", SOON).unwrap().unwrap();
    assert!(!claim.renew(short).unwrap());
    // Giving back what is no longer ours takes nothing from them.
    drop(claim);
    assert!(one.claim("task", short).unwrap().is_none());
    drop(theirs);
    assert!(one.claim("task", short).unwrap().is_some());
}

#[test]
fn of_many_at_once_one_gets_a_claim() {
    let (_dir, place) = place();
    Database::open(place.clone()).unwrap();
    let all: Vec<_> = std::thread::scope(|s| {
        let all: Vec<_> = (0..12)
            .map(|_| s.spawn(|| Database::open(place.clone()).unwrap().claim("task", SOON).unwrap()))
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(all.iter().flatten().count(), 1);
}

#[test]
fn a_change_wakes_those_who_listen_once_it_is_saved() {
    let (_dir, place) = place();
    let (one, two) = (Database::open(place.clone()).unwrap(), Database::open(place.clone()).unwrap());
    let mut ear = one.listen("goals").unwrap();
    assert_eq!(ear.wait(Duration::from_millis(50)).unwrap(), Woken::Quiet);
    let undone: Result<(), Error> = two.work(|w| w.wake("goals", "never").and(Err(Error::Other("undo".into()))));
    assert!(undone.is_err());
    two.work(|w| w.wake("other", "x").and_then(|()| w.wake("goals", "g1"))).unwrap();
    assert_eq!(ear.wait(SOON).unwrap(), Woken::By("g1".into()));
    // What is said while the line is gone can't be heard, so the listener is told to look.
    cut(&place);
    two.work(|w| w.wake("goals", "g2")).unwrap();
    assert_eq!(ear.wait(SOON).unwrap(), Woken::Missed);
    two.work(|w| w.wake("goals", "g3")).unwrap();
    assert_eq!(ear.wait(SOON).unwrap(), Woken::By("g3".into()));
}

/// How many files below this folder hold the text.
fn files_with(folder: &Path, text: &str) -> usize {
    let mut found = 0;
    for path in std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()) {
        if path.is_dir() {
            found += files_with(&path, text);
        } else {
            let all = std::fs::read(&path).unwrap_or_default();
            found += usize::from(all.windows(text.len()).any(|w| w == text.as_bytes()));
        }
    }
    found
}

#[test]
fn deleted_text_is_gone_from_the_files() {
    let own = Own::new("deleted");
    let db = Database::open(own.place()).unwrap();
    db.migrate("test", &["CREATE TABLE t(n BIGINT, x TEXT); ALTER TABLE t ALTER x SET STATISTICS 0"]).unwrap();
    // Not compressed, so that it can be found.
    db.work(|w| w.batch("ALTER TABLE t ALTER x SET STORAGE EXTERNAL")).unwrap();
    for (n, long) in [(1_i64, 1), (2, 500), (3, 1)] {
        let text = if n == 3 { "stays-in-place".to_string() } else { "marker-walnut-7731 ".repeat(long) };
        db.work(|w| w.run("INSERT INTO t VALUES($1, $2)", &[&n, &text])).unwrap();
    }
    beside(&own.place(), "CHECKPOINT");
    let data = own.folder.join("data");
    assert!(files_with(&data.join("base"), "marker-walnut-7731") > 0);
    db.work(|w| w.run("DELETE FROM t WHERE n < 3", &[]).and_then(|_| w.deleted_from(&["t"]))).unwrap();
    // Another program still reads as of before. The clean-up waits for it.
    let other = Database::open(own.place()).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| {
            other.look(|w| {
                w.batch("SELECT 1 FROM t")?;
                std::thread::sleep(Duration::from_millis(300));
                Ok::<_, Error>(())
            })
        });
        std::thread::sleep(Duration::from_millis(100));
        db.clean_up(SOON * 4);
    });
    assert_eq!(files_with(&data, "marker-walnut-7731"), 0);
    assert!(files_with(&data.join("base"), "stays-in-place") > 0);
    assert_eq!(count(&db, "SELECT count(*) FROM deletions"), 0);
}

#[test]
fn a_clean_up_that_was_not_done_is_done_when_it_is_opened_again() {
    let (_dir, place) = place();
    let db = Database::open(place.clone()).unwrap();
    db.migrate("test", &["CREATE TABLE t(n BIGINT)"]).unwrap();
    db.work(|w| w.deleted_from(&["t"])).unwrap();
    drop(db);
    let (db, start) = (Database::open(place).unwrap(), Instant::now());
    while count(&db, "SELECT count(*) FROM deletions") > 0 {
        // It waits for whoever still reads, also in the databases of other tests.
        assert!(start.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_server_starts_with_the_first_and_ends_with_the_last() {
    let mut own = Own::new("lasts");
    let pid = own.pid().unwrap();
    let another = own.another();
    own.stop();
    // Still used.
    assert_eq!(own.pid(), Some(pid));
    let db = Database::open(Place::own(another)).unwrap();
    db.migrate("test", &["CREATE TABLE t(n BIGINT); INSERT INTO t VALUES(7)"]).unwrap();
    drop(db);
    assert_eq!(own.pid(), None);
    // One that has ended can stay in the list, without its command.
    #[cfg(target_os = "linux")]
    assert!(std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default().is_empty());
    own.start();
    let db = Database::open(own.place()).unwrap();
    assert_eq!(count(&db, "SELECT n FROM t"), 7);
}

#[test]
fn a_server_that_was_killed_is_started_again_and_has_all_that_was_saved() {
    let own = Own::new("killed");
    let db = Database::open(own.place()).unwrap();
    db.migrate("test", &["CREATE TABLE t(n BIGINT)"]).unwrap();
    let held = db.hold("mine").unwrap().unwrap();
    for n in 0..4_i64 {
        db.work(|w| w.run("INSERT INTO t VALUES($1)", &[&n])).unwrap();
        own.kill();
        assert_eq!(count(&db, "SELECT count(*) FROM t"), n + 1);
        db.work(|w| held.check(w)).unwrap();
    }
}

#[test]
fn nobody_gets_in_without_the_password_and_no_process_shows_it() {
    let own = Own::new("password");
    let password = std::fs::read_to_string(own.folder.join("password")).unwrap();
    assert_eq!(password.len(), 48);
    let port: u16 = std::fs::read_to_string(own.folder.join("data/postmaster.pid")).unwrap().lines().nth(3).unwrap().parse().unwrap();
    let named = |password: &str| Place::named(&format!("postgresql://misan:{password}@127.0.0.1:{port}/postgres")).unwrap();
    assert!(Database::open(named(&password)).is_ok());
    for wrong in ["", "wrong"] {
        assert!(matches!(Database::open(named(wrong)), Err(Error::Away(_))), "{wrong:?}");
    }
    assert!(std::env::vars().all(|(_, v)| !v.contains(&password)));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for private in ["password", "."] {
            let mode = std::fs::metadata(own.folder.join(private)).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{private}");
        }
    }
    #[cfg(target_os = "linux")]
    for process in std::fs::read_dir("/proc").unwrap().flatten().map(|e| e.path()) {
        for file in ["cmdline", "environ"] {
            let text = std::fs::read(process.join(file)).unwrap_or_default();
            assert!(!text.windows(48).any(|w| w == password.as_bytes()), "{}", process.join(file).display());
        }
    }
    assert_eq!(files_with(&own.folder.join("data"), &password), 0);
}

#[test]
fn only_a_server_on_this_computer_can_be_named() {
    for good in ["postgresql://me@localhost/x", "postgresql://me:pw@127.0.0.1:5433/x", "postgresql://me@[::1]/x"] {
        assert!(Place::named(good).is_ok(), "{good}");
    }
    for bad in ["postgresql://me@example.com/x", "postgresql://me@localhost,10.0.0.7/x", "postgresql://me@localhost/x?hostaddr=10.0.0.7"] {
        let e = Place::named(bad).err().unwrap().to_string();
        assert!(e.contains("on this computer"), "{bad}: {e}");
    }
    let e = Place::named("postgresql://me:walnut@local host:x/").err().unwrap().to_string();
    assert!(!e.contains("walnut"), "{e}");
}

/// After a crash, the number of the server's process can belong to another program.
#[test]
#[cfg(unix)]
fn a_server_starts_again_though_its_old_number_belongs_to_another_program() {
    let own = Own::new("number");
    let db = Database::open(own.place()).unwrap();
    own.kill();
    let mut other = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let file = own.folder.join("data/postmaster.pid");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{}\n{}", other.id(), text.split_once('\n').unwrap().1)).unwrap();
    // The process at the other end of our line can outlast the server for a moment, and answer once more.
    let start = Instant::now();
    while own.pid() == Some(other.id()) {
        db.is_there().unwrap();
        assert!(start.elapsed() < SOON);
    }
    other.kill().unwrap();
    other.wait().unwrap();
}

/// PostgreSQL keeps deleted rows as long as a step that began before runs, also one in another database of the server.
#[test]
fn deleted_text_goes_though_another_program_was_saving_when_it_was_deleted() {
    for in_this_one in [true, false] {
        let ((_dir, here), (_dir2, there)) = (place(), place());
        let (db, other) = (Database::open(here.clone()).unwrap(), Database::open(if in_this_one { here.clone() } else { there }).unwrap());
        for db in [&db, &other] {
            db.migrate("test", &["CREATE TABLE t(x TEXT); ALTER TABLE t ALTER x SET STATISTICS 0", "CREATE TABLE u(n BIGINT)"]).unwrap();
        }
        db.work(|w| w.run("INSERT INTO t VALUES('marker-walnut-7731')", &[])).unwrap();
        assert!(files_with(&testing::files(&here), "marker-walnut-7731") > 0);
        std::thread::scope(|s| {
            s.spawn(|| {
                other.work(|w| {
                    w.run("INSERT INTO u VALUES(1)", &[])?;
                    std::thread::sleep(Duration::from_millis(500));
                    Ok::<_, Error>(())
                })
            });
            std::thread::sleep(Duration::from_millis(150));
            db.work(|w| w.run("DELETE FROM t", &[]).and_then(|_| w.deleted_from(&["t"]))).unwrap();
            db.clean_up(SOON * 4);
        });
        assert_eq!(count(&db, "SELECT count(*) FROM deletions"), 0);
        assert_eq!(files_with(&testing::files(&here), "marker-walnut-7731"), 0, "in this database: {in_this_one}");
    }
}
