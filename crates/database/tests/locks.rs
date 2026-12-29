//! What a step of work, a lock and a clean-up do when something comes in between: a line that breaks at the worst moment, a
//! table that others lock, or an error.

use misan_database::testing::{self, ask, beside, Own};
use misan_database::{Database, Error, Place};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(20);
/// As it goes over the line. A step also begins with the word COMMITTED.
const COMMIT: &str = "COMMIT\0";

fn place() -> (tempfile::TempDir, Place) {
    let dir = tempfile::tempdir().unwrap();
    let place = testing::place(&dir.path().join("store"));
    (dir, place)
}

fn count(db: &Database, sql: &str) -> i64 {
    db.look(|w| w.rows(sql, &[])).unwrap()[0].get(0)
}

/// Ends the lines of all programs to this database, but not those that a test has beside them.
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

/// Locks a table beside everything else, does this once it has it, and gives the table back when `sql` is done.
fn with_locked<T>(place: &Place, table: &str, how: &str, sql: &str, then: impl FnOnce() -> T) -> T {
    let sql = format!("DO $$ BEGIN LOCK TABLE misan.{table} IN {how} MODE; {sql} END $$");
    let mode = how.replace(' ', "");
    let of = format!("relation = 'misan.{table}'::regclass");
    let has = format!("SELECT 'yes' FROM pg_locks WHERE {of} AND granted AND mode ILIKE '{mode}Lock'");
    std::thread::scope(|s| {
        s.spawn(|| beside(place, &sql));
        until(|| !ask(place, &has).is_empty());
        then()
    })
}

/// Else whoever reads from now on keeps the clean-up waiting, since a test beside this one was still writing.
fn until_older_steps_ended(place: &Place) {
    until(|| ask(place, "SELECT 'no' FROM misan.deletions WHERE at >= pg_snapshot_xmin(pg_current_snapshot())").is_empty());
}

/// In PL/pgSQL: waits until somebody waits for this table.
fn awaited(table: &str) -> String {
    format!("WHILE NOT EXISTS({}) LOOP PERFORM pg_sleep(0.02); END LOOP;", waiting(table))
}

fn waiting(table: &str) -> String {
    format!("SELECT 'yes' FROM pg_locks WHERE relation = 'misan.{table}'::regclass AND NOT granted")
}

/// Stands between a program and the server. Once the program sends what `swallow` says, the server still gets it, but its answer
/// doesn't come back, and the program's line is gone. The server isn't told, as when a network breaks.
struct Between {
    port: u16,
    swallow: Arc<Mutex<Option<&'static str>>>,
    /// Lets no new line through.
    closed: Arc<AtomicBool>,
}

impl Between {
    fn new(to: u16) -> Between {
        let door = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = door.local_addr().unwrap().port();
        let (swallow, closed) = (Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
        let (what, shut) = (swallow.clone(), closed.clone());
        std::thread::spawn(move || {
            for program in door.incoming().map_while(Result::ok) {
                if !shut.load(Ordering::SeqCst) {
                    pass_on(program, TcpStream::connect(("127.0.0.1", to)).unwrap(), what.clone());
                }
            }
        });
        Between { port, swallow, closed }
    }

    fn swallow(&self, what: &'static str) {
        *self.swallow.lock().unwrap() = Some(what);
    }
}

fn pass_on(program: TcpStream, server: TcpStream, swallow: Arc<Mutex<Option<&'static str>>>) {
    let gone = Arc::new(AtomicBool::new(false));
    let (mut from, mut to, is_gone) = (program.try_clone().unwrap(), server.try_clone().unwrap(), gone.clone());
    std::thread::spawn(move || {
        let mut piece = vec![0; 1 << 16];
        while let Some(n) = from.read(&mut piece).ok().filter(|n| *n > 0) {
            let mut what = swallow.lock().unwrap();
            if what.is_some_and(|w| piece[..n].windows(w.len()).any(|p| p == w.as_bytes())) {
                *what = None;
                is_gone.store(true, Ordering::SeqCst);
            }
            let _ = to.write_all(&piece[..n]);
        }
        if !is_gone.load(Ordering::SeqCst) {
            let _ = to.shutdown(Shutdown::Both);
        }
    });
    let (mut from, mut to) = (server, program);
    std::thread::spawn(move || {
        let mut piece = vec![0; 1 << 16];
        while let Some(n) = from.read(&mut piece).ok().filter(|n| *n > 0) {
            if gone.load(Ordering::SeqCst) || to.write_all(&piece[..n]).is_err() {
                let _ = to.shutdown(Shutdown::Both);
            }
        }
        let _ = to.shutdown(Shutdown::Both);
    });
}

/// It is ours from the start, and free for others as soon as it is given back.
fn is_held_once(one: &Database, two: &Database, name: &str, held: misan_database::Held) {
    one.work(|w| held.check(w)).unwrap();
    assert!(two.hold(name).unwrap().is_none(), "{name}");
    one.work(|w| held.check(w)).unwrap();
    drop(held);
    assert!(two.hold(name).unwrap().is_some(), "{name}");
}

#[test]
fn a_name_is_held_once_though_the_line_broke_before_that_was_saved() {
    let (_dir, place) = place();
    let (one, two) = (Database::open(place.clone()).unwrap(), Database::open(place.clone()).unwrap());
    // Has the lock, but not yet the row that says so.
    let ended = format!(
        "{} PERFORM pg_terminate_backend(pid) FROM pg_locks WHERE relation = 'misan.holders'::regclass AND NOT granted;",
        awaited("holders")
    );
    let held = with_locked(&place, "holders", "ACCESS EXCLUSIVE", &ended, || one.hold("session a")).unwrap().unwrap();
    is_held_once(&one, &two, "session a", held);
}

#[test]
fn a_name_is_held_once_though_an_answer_got_lost_while_it_was_taken() {
    let own = Own::new("unheard");
    let between = Between::new(own.port());
    let one = Database::open(Place::named(&own.address(between.port)).unwrap()).unwrap();
    let two = Database::open(own.place()).unwrap();
    // The answer to the COMMIT.
    between.swallow(COMMIT);
    let held = one.hold("session a").unwrap().unwrap();
    is_held_once(&one, &two, "session a", held);
    // The answer to whether the name is free, which it was. The old line still has it when the new one asks.
    between.swallow("session b");
    let held = one.hold("session b").unwrap().expect("nobody else has it");
    is_held_once(&one, &two, "session b", held);
    assert!(between.swallow.lock().unwrap().is_none());
}

#[test]
fn our_own_dead_line_keeps_nothing_locked() {
    let own = Own::new("dead");
    let between = Between::new(own.port());
    let one = Database::open(Place::named(&own.address(between.port)).unwrap()).unwrap();
    let two = Database::open(own.place()).unwrap();
    one.migrate("test", &["CREATE TABLE t(n BIGINT)", "INSERT INTO t VALUES(0)"]).unwrap();
    // The first try changed the row, and the server still waits for what comes next. No name is held.
    between.swallow("SELECT 'walnut'");
    let start = Instant::now();
    one.work(|w| w.run("UPDATE t SET n = n + 1", &[]).and_then(|_| w.batch("SELECT 'walnut'"))).unwrap();
    assert!(start.elapsed() < Duration::from_secs(15), "{:?}", start.elapsed());
    assert_eq!(count(&two, "SELECT n FROM t"), 1);
    // The name could not be given back.
    let held = one.hold("session a").unwrap().unwrap();
    between.swallow("DELETE FROM holders");
    drop(held);
    one.is_there().unwrap();
    until(|| two.hold("session a").unwrap().is_some());
}

#[test]
fn a_program_goes_on_after_another_one_changed_a_table_that_it_reads() {
    let (_dir, place) = place();
    let (one, two) = (Database::open(place.clone()).unwrap(), Database::open(place).unwrap());
    let steps = ["CREATE TABLE t(n BIGINT); INSERT INTO t VALUES(1)", "ALTER TABLE t ADD m BIGINT"];
    one.migrate("test", &steps[..1]).unwrap();
    let columns = || one.look(|w| w.rows("SELECT * FROM t", &[])).unwrap()[0].len();
    assert_eq!(columns(), 1);
    two.migrate("test", &steps).unwrap();
    assert_eq!(columns(), 2);
}

#[test]
fn a_step_that_may_be_saved_is_never_called_refused() {
    let own = Own::new("maybe");
    let between = Between::new(own.port());
    let db = Database::open(Place::named(&own.address(between.port)).unwrap()).unwrap();
    db.migrate("test", &["CREATE TABLE t(n BIGINT)"]).unwrap();
    let add = |second: Error| {
        let mut tries = 0;
        db.work(|w| {
            tries += 1;
            w.run("INSERT INTO t VALUES(1)", &[])?;
            if tries == 2 { Err(second.clone()) } else { Ok(()) }
        })
    };
    for (n, second) in [(1, Error::Refused as fn(_) -> _), (2, Error::Busy), (3, Error::Taken)] {
        between.swallow(COMMIT);
        let e = add(second("walnut".into())).unwrap_err();
        assert!(matches!(&e, Error::Away(why) if why.contains("tried again") && why.contains("walnut")), "{e:?}");
        assert_eq!(count(&db, "SELECT count(*) FROM t"), n);
    }
    // It breaks before that, and then the second try is refused: nothing is saved.
    between.swallow("INSERT INTO t VALUES(2)");
    let mut tries = 0;
    let e = db.work(|w| {
        tries += 1;
        if tries == 2 { Err(Error::Refused("walnut".into())) } else { w.batch("INSERT INTO t VALUES(2)") }
    });
    assert_eq!((e, tries), (Err(Error::Refused("walnut".into())), 2));
    // There is no second try, since no new line can be made.
    between.swallow(COMMIT);
    let e = db.work(|w| {
        between.closed.store(true, Ordering::SeqCst);
        w.run("INSERT INTO t VALUES(3)", &[])
    });
    assert!(matches!(&e, Err(Error::Away(why)) if why.contains("tried again")), "{e:?}");
    between.closed.store(false, Ordering::SeqCst);
    assert_eq!(count(&db, "SELECT count(*) FROM t WHERE n = 3"), 1);
}

#[test]
fn a_step_with_an_error_that_was_passed_over_is_not_called_saved() {
    let (_dir, place) = place();
    let db = Database::open(place).unwrap();
    db.migrate("test", &["CREATE TABLE t(n BIGINT PRIMARY KEY)"]).unwrap();
    let done = db.work(|w| {
        w.run("INSERT INTO t VALUES(1)", &[])?;
        let _ = w.run("INSERT INTO t VALUES(1)", &[]);
        // Only says that the step is given up.
        let _ = w.run("INSERT INTO t VALUES(2)", &[]);
        Ok::<_, Error>(())
    });
    assert!(matches!(&done, Err(Error::Refused(why)) if why.contains("23505")), "{done:?}");
    assert_eq!(count(&db, "SELECT count(*) FROM t"), 0);
    db.work(|w| w.run("INSERT INTO t VALUES(1)", &[])).unwrap();
}

#[test]
fn whoever_waits_too_long_for_a_lock_hears_that_it_is_busy() {
    let (_dir, place) = place();
    let db = Database::open(place.clone()).unwrap();
    db.migrate("test", &["CREATE TABLE t(n BIGINT)"]).unwrap();
    // The second one is what comes if a statement needs several tables and waits for each.
    for limit in ["lock_timeout", "statement_timeout"] {
        let work = || {
            db.work(|w| {
                w.batch(&format!("SET LOCAL {limit} = '200ms'"))?;
                w.run("INSERT INTO t VALUES(1)", &[])
            })
        };
        let done = with_locked(&place, "t", "ACCESS EXCLUSIVE", &format!("{} PERFORM pg_sleep(0.5);", awaited("t")), work);
        assert!(matches!(&done, Err(Error::Busy(_))), "{limit}: {done:?}");
    }
}

#[test]
fn a_lock_that_can_not_be_taken_back_yet_is_busy_too() {
    // On a server of its own, since the clean-ups of the other tests would wait for this step of half a minute.
    let own = Own::new("busy");
    let place = own.place();
    let db = Database::open(place.clone()).unwrap();
    let held = db.hold("session a").unwrap().unwrap();
    let ends = format!("{} {}", awaited("holders"), awaited("holders").replace("NOT EXISTS", "EXISTS"));
    let done = with_locked(&place, "holders", "ACCESS EXCLUSIVE", &ends, || {
        cut(&place);
        db.is_there()
    });
    assert!(matches!(&done, Err(Error::Busy(_))), "{done:?}");
    db.work(|w| held.check(w)).unwrap();
}

/// Counts in `anew` how often `t` was written anew: its index is made again then, for its one row.
const COUNTED: &str = "
    CREATE SEQUENCE anew;
    CREATE FUNCTION counted(n BIGINT) RETURNS BIGINT LANGUAGE plpgsql IMMUTABLE AS
        $$ BEGIN PERFORM nextval('misan.anew'); RETURN n; END $$;
    CREATE TABLE t(n BIGINT);
    CREATE TABLE u(n BIGINT);
    INSERT INTO t VALUES(1);
    CREATE INDEX ON t(misan.counted(n));
    ALTER SEQUENCE anew RESTART;
";

#[test]
fn many_clean_ups_write_a_table_anew_once_and_forget_no_deletion() {
    let (_dir, place) = place();
    let all: Vec<_> = (0..3).map(|_| Database::open(place.clone()).unwrap()).collect();
    all[0].migrate("test", &[COUNTED]).unwrap();
    all[0].work(|w| w.deleted_from(&["t"])).unwrap();
    until_older_steps_ended(&place);
    // The first one has to wait for a reader, so the others come while it is at work.
    let reader = format!("{} PERFORM pg_sleep(1);", awaited("t"));
    with_locked(&place, "t", "ACCESS SHARE", &reader, || {
        std::thread::scope(|s| {
            for db in &all {
                s.spawn(|| db.clean_up(SOON));
            }
            until(|| !ask(&place, &waiting("t")).is_empty());
            // The one at work has read its list already.
            all[1].work(|w| w.deleted_from(&["u"])).unwrap();
            all[1].clean_up(SOON);
        })
    });
    assert_eq!(count(&all[0], "SELECT count(*) FROM deletions"), 0);
    let anew = all[0].work(|w| w.rows("SELECT nextval('anew')", &[])).unwrap()[0].get::<_, i64>(0) - 1;
    assert_eq!(anew, 1, "times that the table was written anew");
}

#[test]
fn a_program_ends_though_its_clean_up_waits_for_that_of_another() {
    let (_dir, place) = place();
    let (one, two) = (Database::open(place.clone()).unwrap(), Database::open(place.clone()).unwrap());
    one.migrate("test", &["CREATE TABLE t(n BIGINT)", "CREATE SEQUENCE told"]).unwrap();
    one.work(|w| w.deleted_from(&["t"])).unwrap();
    until_older_steps_ended(&place);
    // Is there until the end is told, or for a minute.
    let reader = "FOR i IN 1..600 LOOP EXIT WHEN (SELECT is_called FROM misan.told); PERFORM pg_sleep(0.1); END LOOP;";
    let took = with_locked(&place, "t", "ACCESS SHARE", reader, || {
        one.clean_up(Duration::ZERO);
        until(|| !ask(&place, &waiting("t")).is_empty());
        two.clean_up(Duration::from_millis(200));
        let start = Instant::now();
        drop(two);
        let took = start.elapsed();
        beside(&place, "SELECT nextval('misan.told')");
        took
    });
    assert!(took < Duration::from_secs(30), "{took:?}");
    until(|| count(&one, "SELECT count(*) FROM deletions") == 0);
}

#[test]
fn a_table_that_can_not_be_cleaned_keeps_no_other_from_it() {
    let (_dir, place) = place();
    let db = Database::open(place.clone()).unwrap();
    let steps = ["
        CREATE TABLE a(n BIGINT);
        CREATE FUNCTION same(n BIGINT) RETURNS BIGINT LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN n; END $$;
        CREATE TABLE b(n BIGINT);
        CREATE INDEX ON b(misan.same(n));
        INSERT INTO b VALUES(1);
        CREATE TABLE \"C \"\"d\"(n BIGINT);
    ", "
        DROP TABLE a;
        CREATE OR REPLACE FUNCTION same(n BIGINT) RETURNS BIGINT LANGUAGE plpgsql IMMUTABLE AS
            $$ BEGIN RAISE EXCEPTION 'no room'; END $$;
    "];
    db.migrate("test", &steps[..1]).unwrap();
    db.work(|w| w.deleted_from(&["a", "b", "C \"d"])).unwrap();
    db.migrate("test", &steps).unwrap();
    db.clean_up(SOON);
    // What failed stays noted, and is done once it can be.
    let noted = || ask(&place, "SELECT of FROM misan.deletions ORDER BY of");
    assert_eq!(noted(), ["b"]);
    beside(&place, "CREATE OR REPLACE FUNCTION misan.same(n BIGINT) RETURNS BIGINT LANGUAGE sql IMMUTABLE AS 'SELECT n'");
    db.clean_up(SOON);
    assert!(noted().is_empty());
}

#[test]
fn an_answer_that_is_passed_over_when_the_line_breaks_is_no_success_either() {
    let (_dir, place) = place();
    let db = Database::open(place.clone()).unwrap();
    db.migrate("test", &["CREATE TABLE t(n BIGINT)"]).unwrap();
    let tries = AtomicU32::new(0);
    let done = db.work(|w| {
        if tries.fetch_add(1, Ordering::SeqCst) == 0 {
            cut(&place);
            let _ = w.run("INSERT INTO t VALUES(1)", &[]);
            return Ok(());
        }
        // Nothing was saved the first time, so this is said as it is.
        Err(Error::Refused("walnut".into()))
    });
    assert_eq!(done, Err(Error::Refused("walnut".into())));
    assert_eq!(count(&db, "SELECT count(*) FROM t"), 0);
}
