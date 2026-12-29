//! Old stores are made here by hand, with the tables of the version that used SQLite.

use misan_database::testing;
use misan_harness::store::{Store, Which};
use misan_import::{take_over, Taken, FILE};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Without the indexes. They only made it quicker.
const TABLES: &str = "
    PRAGMA journal_mode = WAL;
    CREATE TABLE sessions(
        id TEXT PRIMARY KEY, parent TEXT, agent TEXT, project TEXT NOT NULL, name TEXT, created INTEGER NOT NULL,
        updated INTEGER NOT NULL, archived INTEGER NOT NULL DEFAULT 0, messages INTEGER NOT NULL DEFAULT 0, first TEXT
    ) WITHOUT ROWID;
    CREATE TABLE events(
        id INTEGER PRIMARY KEY, session TEXT NOT NULL, agent TEXT NOT NULL, at INTEGER NOT NULL, kind TEXT NOT NULL,
        data TEXT NOT NULL
    );
    CREATE TABLE state(session TEXT, key TEXT, data TEXT NOT NULL, PRIMARY KEY(session, key)) WITHOUT ROWID;
    CREATE VIRTUAL TABLE words USING fts5(text);
    PRAGMA user_version = 1;
";

/// The folder of an earlier version, with some sessions. The line to its database is still open, so that a part of it is only
/// in the journal, as after a crash.
fn old(folder: &Path) -> Connection {
    std::fs::create_dir_all(folder.join("open")).unwrap();
    let db = Connection::open(folder.join(FILE)).unwrap();
    db.execute_batch(TABLES).unwrap();
    for i in 0..30_i64 {
        let id = format!("s{i:02}");
        let parent = (i % 5 == 1).then(|| format!("s{:02}", i - 1));
        let (agent, name) = ((i % 3 == 0).then_some("ada"), (i % 4 == 0).then(|| format!("Größe {i}")));
        let first = if i == 7 { "zero \0 in it".to_string() } else { format!("the walnut {i}") };
        let sql = "INSERT INTO sessions VALUES(?1, ?2, ?3, '/p', ?4, ?5, ?6, ?7, 9, ?8)";
        db.execute(sql, (&id, parent, agent, name, 1_000 + i, 2_000 + i, i % 7 == 0, first)).unwrap();
        for n in 0..10 {
            let text = if n == 3 { "the walnut store.rs ".repeat(2_000) } else { format!("walnut {i} is no {n}, \u{1F330} said \"ada\"") };
            let by = if n % 4 == 3 { "bob" } else { "" };
            let kind = if n == 9 { "fresh" } else { "message" };
            let sql = "INSERT INTO events(session, agent, at, kind, data) VALUES(?1, ?2, ?3, ?4, json_object('User', ?5))";
            db.execute(sql, (&id, by, 3_000 + n, kind, &text)).unwrap();
            if n != 9 {
                db.execute("INSERT INTO words(rowid, text) VALUES(?1, ?2)", (db.last_insert_rowid(), &text)).unwrap();
            }
        }
        for key in ["agent", "words"] {
            db.execute("INSERT INTO state VALUES(?1, ?2, ?3)", (&id, key, format!("{{\"n\": {i}}}"))).unwrap();
        }
    }
    db.execute("INSERT INTO state VALUES('', 'mcp', '{\"a\": \"old\", \"b\": \"old\"}')", []).unwrap();
    db
}

/// The text of each session, as one sum: what was said by whom and when, and what was kept.
fn sums(rows: Vec<(String, String)>) -> BTreeMap<String, String> {
    let mut all = BTreeMap::<String, Sha256>::new();
    for (session, text) in rows {
        all.entry(session).or_default().update(text.as_bytes());
    }
    all.into_iter().map(|(s, sum)| (s, format!("{:x?}", sum.finalize().as_slice()))).collect()
}

const EVENTS: &str = "SELECT session, id || '|' || agent || '|' || at || '|' || kind || '|' || data FROM events ORDER BY id";
const STATES: &str = "SELECT session, key || '|' || data FROM state WHERE session <> '' ORDER BY session, key";

fn of_old(db: &Connection, sql: &str) -> BTreeMap<String, String> {
    let mut q = db.prepare(sql).unwrap();
    let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    sums(rows)
}

fn of_new(folder: &Path, sql: &str) -> BTreeMap<String, String> {
    let sql = format!("SELECT session || '#' || rest FROM ({}) a", sql.replacen(" FROM", " AS rest FROM", 1));
    let split = |t: String| t.split_once('#').map(|(a, b)| (a.to_string(), b.to_string())).unwrap();
    sums(testing::ask(&testing::place(folder), &sql).into_iter().map(split).collect())
}

fn bytes(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let files = [FILE.to_string(), format!("{FILE}-wal")].map(|f| folder.join(f));
    files.into_iter().map(|f| (f.clone(), std::fs::read(f).unwrap())).collect()
}

fn store(folder: &Path) -> Store {
    Store::in_database(folder, testing::place(folder)).unwrap()
}

#[test]
fn an_old_store_is_taken_over() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("s");
    let db = old(&folder);
    let before = bytes(&folder);
    assert!(before[1].1.len() > 100_000, "a part of it is only in the journal");
    let new = store(&folder);
    new.keep_for_all("mcp", BTreeMap::from([("a".into(), "new".into())])).unwrap();
    let told = Mutex::new(vec![]);
    let tell = |t: &str| told.lock().unwrap().push(t.to_string());
    let taken = take_over(&folder, &new, &tell).unwrap();
    assert_eq!(taken, Some(Taken { sessions: 30, events: 300, states: 61 }));
    assert!(told.lock().unwrap()[1].contains(FILE), "{told:?}");

    // The same numbers, and the same text of each session.
    for sql in [EVENTS, STATES] {
        let (was, is) = (of_old(&db, sql), of_new(&folder, sql));
        assert_eq!((was.len(), &was), (30, &is));
    }
    let archived = new.list(&Which { archived: true, ..Which::default() }).unwrap();
    assert_eq!((new.list(&Which::default()).unwrap().len(), archived.len()), (25, 5));
    let s = new.get("s16").unwrap();
    assert_eq!((s.parent.as_deref(), s.name.as_deref(), s.first.as_deref()), (Some("s15"), Some("Größe 16"), Some("the walnut 16")));
    assert_eq!(new.get("s07").unwrap().first.as_deref(), Some("zero \u{fffd} in it"));
    assert_eq!(new.search("walnut store.rs", 100).unwrap().len(), 30);
    let mcp = &new.kept_for_all().unwrap()["mcp"];
    assert_eq!((mcp["a"].as_str(), mcp["b"].as_str()), ("new", "old"), "what is newer stays");
    assert_eq!(bytes(&folder), before, "the old file is as it was");

    // Once: what the user deletes does not come back.
    new.delete("s16").unwrap();
    assert_eq!(take_over(&folder, &new, &tell).unwrap(), None);
    assert!(new.get("s16").is_err() && of_new(&folder, EVENTS).len() == 29);
    // The numbers of new events don't meet those of the old ones.
    let branch = new.branch("s03").unwrap();
    assert!(new.whole(&branch).unwrap().events[0].id > 300);
}

fn heard(told: &Mutex<Vec<String>>) -> String {
    std::mem::take(&mut *told.lock().unwrap()).join("\n")
}

/// What was damaged is missing, and said so. All else arrives, and what the user deletes meanwhile does not come back.
#[test]
fn what_can_not_be_read_or_saved_holds_up_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("s");
    let db = old(&folder);
    // 910 KB without a space, with 130,000 different words.
    let numbers = (0..130_000).map(|n| (1_000_000 + n).to_string()).collect::<Vec<_>>().join(",");
    db.execute("UPDATE words SET text = ?1 WHERE rowid = 41", [&numbers]).unwrap();
    // A name of any length, which a model gave.
    let name: String = (0..400).map(|n| format!("{:x?}", Sha256::digest([n as u8, 7]).as_slice())).collect();
    db.execute("UPDATE events SET agent = ?1 WHERE id = 54", [&name]).unwrap();
    // Text that is none, in an event, in a session itself, and in what is kept for all.
    let no_text = "CAST(x'7b22ff22' AS TEXT)";
    db.execute_batch(&format!(
        "UPDATE events SET data = {no_text} WHERE id = 105;
         UPDATE sessions SET first = {no_text} WHERE id = 's12';
         INSERT INTO state VALUES('', 'broken', {no_text})"
    )).unwrap();
    let (own, told) = (testing::Own::new("holds-up-nothing"), Mutex::new(vec![]));
    let new = Store::in_database(&folder, own.place()).unwrap();
    let tell = |t: &str| told.lock().unwrap().push(t.to_string());
    let taken = take_over(&folder, &new, &tell).unwrap().unwrap();
    assert_eq!((taken.sessions, taken.events), (28, 280));
    let text = heard(&told);
    for wanted in ["s10 ", "s12 ", "invalid utf-8", "28 sessions", "2 are missing"] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    assert!(new.get("s10").is_err() && new.get("s12").is_err());
    assert_eq!(new.search("1129999", 10).unwrap()[0].session, "s04");
    assert_eq!(new.kept_for_all().unwrap()["mcp"]["b"], "old");
    // It isn't tried again at each start.
    assert_eq!(take_over(&folder, &new, &tell).unwrap(), None);
    let noted = format!("{:?}", new.kept_for_all().unwrap()["taken over"]);
    assert!(noted.contains("s10") && noted.contains("s12"), "{noted}");
}

#[test]
fn a_database_that_goes_away_ends_it_and_the_next_start_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("s");
    let db = old(&folder);
    db.execute_batch("UPDATE events SET data = CAST(x'7b22ff22' AS TEXT) WHERE id = 105").unwrap();
    let mut own = testing::Own::new("goes-away");
    let new = Store::in_database(&folder, misan_database::Place::named(&own.address(own.port())).unwrap()).unwrap();
    let told = Mutex::new(vec![]);
    let kill = |t: &str| {
        told.lock().unwrap().push(t.to_string());
        if t.contains("s10") {
            own.kill();
        }
    };
    let e = take_over(&folder, &new, &kill).unwrap_err();
    assert!(e.kind() == io::ErrorKind::NotConnected && !heard(&told).contains("s11"), "{e}");
    own.stop();
    own.start();
    let new = Store::in_database(&folder, own.place()).unwrap();
    let count = |archived| new.list(&Which { archived, ..Which::default() }).unwrap().len();
    assert_eq!(count(true) + count(false), 10);
    new.delete("s03").unwrap();
    take_over(&folder, &new, &|t| told.lock().unwrap().push(t.to_string())).unwrap().unwrap();
    assert!(new.get("s03").is_err(), "what the user deleted does not come back");
    assert!(new.get("s29").is_ok() && new.get("s11").is_ok());
    assert!(heard(&told).contains("s10 "));
}

#[test]
fn all_files_that_still_hold_the_old_text_are_named() {
    let dir = tempfile::tempdir().unwrap();
    let (folder, crashed) = (dir.path().join("s"), dir.path().join("crashed"));
    let db = old(&folder);
    std::fs::create_dir(&crashed).unwrap();
    for (file, bytes) in bytes(&folder) {
        std::fs::write(crashed.join(file.file_name().unwrap()), bytes).unwrap();
    }
    drop(db);
    let (new, told) = (store(&crashed), Mutex::new(vec![]));
    take_over(&crashed, &new, &|t| told.lock().unwrap().push(t.to_string())).unwrap().unwrap();
    let text = heard(&told);
    let files = std::fs::read_dir(&crashed).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_file()).collect::<Vec<_>>();
    assert!(files.len() >= 2 && files.contains(&crashed.join(format!("{FILE}-wal"))), "{files:?}");
    // With what follows, since each is the beginning of the next.
    let named = |f: &PathBuf| [",", "\n"].iter().any(|end| (text.clone() + "\n").contains(&format!("{}{end}", f.display())));
    assert!(files.iter().all(named), "{text}");
}

/// As long as the harness can still make one.
#[test]
fn the_tables_here_are_those_of_the_old_version() {
    let dir = tempfile::tempdir().unwrap();
    let (by_hand, by_harness) = (dir.path().join("a"), dir.path().join("b"));
    drop((old(&by_hand), Store::open(&by_harness).unwrap()));
    let tables = |folder: &Path| -> Vec<String> {
        let db = Connection::open(folder.join(FILE)).unwrap();
        let mut q = db.prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'words_%' ORDER BY name").unwrap();
        let all: Vec<String> = q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        all.iter().map(|sql| sql.split_whitespace().collect::<Vec<_>>().join(" ")).collect()
    };
    assert_eq!((tables(&by_hand).len(), tables(&by_hand)), (4, tables(&by_harness)));
}

#[test]
fn what_broke_off_goes_on_and_two_at_once_take_over_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("s");
    drop(old(&folder));
    // One session arrived before.
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::copy(folder.join(FILE), other.join(FILE)).unwrap();
    let first = store(&other);
    take_over(&other, &first, &|_| {}).unwrap();
    let new = store(&folder);
    new.take_in(&first.whole("s05").unwrap()).unwrap();
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| take_over(&folder, &store(&folder), &|_| {}).unwrap());
        }
    });
    assert_eq!(of_new(&folder, EVENTS), of_new(&other, EVENTS));
    assert_eq!(of_new(&folder, STATES), of_new(&other, STATES));
}

#[test]
fn nothing_is_taken_from_a_program_that_still_runs_nor_where_there_is_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("s");
    let new = store(&folder);
    assert_eq!(take_over(&folder, &new, &|_| {}).unwrap(), None);
    drop(old(&folder));
    let lock = std::fs::File::create(folder.join("open/s01")).unwrap();
    lock.lock().unwrap();
    let e = take_over(&folder, &new, &|_| {}).unwrap_err();
    assert!(e.kind() == io::ErrorKind::WouldBlock && new.list(&Which::default()).unwrap().is_empty(), "{e}");
    drop(lock);
    assert_eq!(take_over(&folder, &new, &|_| {}).unwrap().unwrap().sessions, 30);
}
