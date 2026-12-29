//! Takes over the sessions that earlier versions of the harness saved with SQLite, in `sessions.db`.
//!
//! The old file is only read, and stays for the user to delete. It still holds what is deleted in the new store later.

use misan_harness::store::{Part, Session, Store, Whole};
use rusqlite::{Connection, OpenFlags, Row};
use std::collections::BTreeMap;
use std::fs::TryLockError;
use std::io;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

/// The name of the old file in the folder of the store.
pub const FILE: &str = "sessions.db";
/// The version of its tables. There was only one.
const VERSION: i64 = 1;
/// Under this name, the new store keeps which files were taken over.
const TAKEN: &str = "taken over";

/// What was taken over.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Taken {
    pub sessions: usize,
    pub events: usize,
    pub states: usize,
}

fn failed(e: rusqlite::Error) -> io::Error {
    io::Error::other(format!("The old sessions in {FILE}: {e}"))
}

/// Takes over all sessions in the old file of this folder, once. Nothing if there is no such file, or if that was done before.
/// Each session arrives whole or not at all, so if this breaks off, the next time goes on with the rest. Do this before
/// anything else uses the new store, and `tell` the user what it says.
pub fn take_over(folder: &Path, store: &Store, tell: &dyn Fn(&str)) -> io::Result<Option<Taken>> {
    let file = folder.join(FILE);
    if !file.is_file() {
        return Ok(None);
    }
    let name = file.canonicalize()?.to_string_lossy().into_owned();
    if store.kept_for_all()?.get(TAKEN).is_some_and(|all| all.contains_key(&name)) {
        return Ok(None);
    }
    in_use(&folder.join("open"))?;
    let db = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(failed)?;
    db.busy_timeout(Duration::from_secs(5)).map_err(failed)?;
    // All of it as it is at one moment.
    db.execute_batch("BEGIN").map_err(failed)?;
    let mut taken = Taken::default();
    match db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map_err(failed)? {
        // Nothing was ever saved.
        0 => {}
        VERSION => taken = sessions(&db, store, tell)?,
        v => return Err(io::Error::other(format!("The old sessions in {name} are of another version, {v}."))),
    }
    store.keep_for_all(TAKEN, BTreeMap::from([(name.clone(), format!("{taken:?}"))]))?;
    if taken.sessions > 0 {
        tell(&format!(
            "{} sessions were taken over. The old file isn't used any more. It keeps its text until you delete it: {name}",
            taken.sessions
        ));
    }
    Ok(Some(taken))
}

/// An earlier version that still runs would go on with a session here, and that would be lost.
fn in_use(locks: &Path) -> io::Result<()> {
    let Ok(all) = std::fs::read_dir(locks) else { return Ok(()) };
    for lock in all.flatten() {
        let Ok(file) = std::fs::File::open(lock.path()) else { continue };
        if let Err(TryLockError::WouldBlock) = file.try_lock() {
            let why = "An earlier version of the program is still open. Close it, so that its sessions can be taken over.";
            return Err(io::Error::new(io::ErrorKind::WouldBlock, why));
        }
    }
    Ok(())
}

fn sessions(db: &Connection, store: &Store, tell: &dyn Fn(&str)) -> io::Result<Taken> {
    let time = |ms: i64| UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64);
    let session = |r: &Row| {
        Ok(Session {
            id: r.get(0)?,
            parent: r.get(1)?,
            agent: r.get(2)?,
            project: r.get(3)?,
            name: r.get(4)?,
            created: time(r.get(5)?),
            updated: time(r.get(6)?),
            archived: r.get(7)?,
            messages: r.get::<_, i64>(8)? as u64,
            first: r.get(9)?,
        })
    };
    let sql = "SELECT id, parent, agent, project, name, created, updated, archived, messages, first FROM sessions ORDER BY created, id";
    let all = |sql: &str| -> rusqlite::Result<Vec<Session>> { db.prepare(sql)?.query_map([], session)?.collect() };
    let all = all(sql).map_err(failed)?;
    if !all.is_empty() {
        tell(&format!("Taking over {} sessions of an earlier version", all.len()));
    }
    let highest = db.query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |r| r.get(0)).map_err(failed)?;
    store.leave_room(highest)?;
    let mut taken = Taken::default();
    for session in all {
        let whole = Whole { events: events(db, &session.id).map_err(failed)?, states: states(db, &session.id).map_err(failed)?, session };
        store.take_in(&whole)?;
        taken.sessions += 1;
        taken.events += whole.events.len();
        taken.states += whole.states.len();
    }
    for (key, text) in states(db, "").map_err(failed)? {
        // What can't be read was as good as gone before.
        let Ok(all) = serde_json::from_str(&text) else { continue };
        store.keep_for_all(&key, all)?;
        taken.states += 1;
    }
    Ok(taken)
}

fn events(db: &Connection, session: &str) -> rusqlite::Result<Vec<Part>> {
    let sql = "SELECT e.id, e.agent, e.at, e.kind, e.data, w.text FROM events e LEFT JOIN words w ON w.rowid = e.id
               WHERE e.session = ?1 ORDER BY e.id";
    let part = |r: &Row| {
        Ok(Part { id: r.get(0)?, agent: r.get(1)?, at: r.get(2)?, kind: r.get(3)?, data: r.get(4)?, words: r.get(5)? })
    };
    db.prepare_cached(sql)?.query_map([session], part)?.collect()
}

fn states(db: &Connection, session: &str) -> rusqlite::Result<BTreeMap<String, String>> {
    let sql = "SELECT key, data FROM state WHERE session = ?1 ORDER BY key";
    db.prepare_cached(sql)?.query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
}
