//! Takes over the sessions that earlier versions of the harness saved with SQLite, in `sessions.db`.
//!
//! The old file is only read, and stays for the user to delete, with those that SQLite puts beside it. They still hold what is
//! deleted in the new store later.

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
/// Each session arrives whole or not at all, and one that is damaged holds up no other. If this breaks off, for example since
/// the database can't be reached, the next time goes on with the rest. Do this before anything else uses the new store, and
/// `tell` the user what it says: also which sessions are missing.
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
    let (mut taken, mut missing) = (Taken::default(), vec![]);
    match db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map_err(failed)? {
        // Nothing was ever saved.
        0 => {}
        VERSION => (taken, missing) = sessions(&db, store, tell)?,
        v => return Err(io::Error::other(format!("The old sessions in {name} are of another version, {v}."))),
    }
    // Also with some missing, else they would be tried again at each start.
    store.keep_for_all(TAKEN, BTreeMap::from([(name.clone(), format!("{taken:?}, missing: {missing:?}"))]))?;
    drop(db);
    if taken.sessions + missing.len() > 0 {
        let mut text = format!("{} sessions were taken over.", taken.sessions);
        if !missing.is_empty() {
            text += &format!(" {} are missing, and are only in the old file: {}.", missing.len(), missing.join(", "));
        }
        // SQLite may have left text beside the file, and does put files there when it is read.
        let files = ["", "-wal", "-shm"].map(|end| format!("{name}{end}")).into_iter().filter(|f| Path::new(f).is_file());
        let files = files.collect::<Vec<_>>().join(", ");
        tell(&format!("{text} The old store isn't used any more. It keeps its text until you delete all of its files: {files}"));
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

/// Also gives the ids of those that could not be taken over.
fn sessions(db: &Connection, store: &Store, tell: &dyn Fn(&str)) -> io::Result<(Taken, Vec<String>)> {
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
    let ids = |sql: &str| -> rusqlite::Result<Vec<String>> { db.prepare(sql)?.query_map([], |r| r.get(0))?.collect() };
    let all = ids("SELECT id FROM sessions ORDER BY created, id").map_err(failed)?;
    if !all.is_empty() {
        tell(&format!("Taking over {} sessions of an earlier version", all.len()));
    }
    let highest = db.query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |r| r.get(0)).map_err(failed)?;
    store.leave_room(highest)?;
    let whole = |id: &str| -> rusqlite::Result<Whole> {
        let sql = "SELECT id, parent, agent, project, name, created, updated, archived, messages, first FROM sessions
                   WHERE id = ?1";
        let session = db.prepare_cached(sql)?.query_row([id], session)?;
        Ok(Whole { session, events: events(db, id)?, states: states(db, id)?.into_iter().collect::<Result<_, _>>()? })
    };
    let (mut taken, mut missing) = (Taken::default(), vec![]);
    for id in all {
        let done = whole(&id).map_err(|e| e.to_string()).and_then(|whole| match store.take_in(&whole) {
            Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(e.to_string()),
            done => Ok(done.map(|()| whole)),
        });
        match done {
            Ok(whole) => {
                // The database itself failed, which says nothing about this session.
                let whole = whole?;
                taken.sessions += 1;
                taken.events += whole.events.len();
                taken.states += whole.states.len();
            }
            Err(why) => {
                tell(&format!("The session {id} could not be taken over: {why}"));
                missing.push(id);
            }
        }
    }
    // What can't be read here was as good as gone before.
    for (key, text) in states(db, "").map_err(failed)?.into_iter().flatten() {
        let Ok(all) = serde_json::from_str(&text) else { continue };
        store.keep_for_all(&key, all)?;
        taken.states += 1;
    }
    Ok((taken, missing))
}

fn events(db: &Connection, session: &str) -> rusqlite::Result<Vec<Part>> {
    let sql = "SELECT e.id, e.agent, e.at, e.kind, e.data, w.text FROM events e LEFT JOIN words w ON w.rowid = e.id
               WHERE e.session = ?1 ORDER BY e.id";
    let part = |r: &Row| {
        Ok(Part { id: r.get(0)?, agent: r.get(1)?, at: r.get(2)?, kind: r.get(3)?, data: r.get(4)?, words: r.get(5)? })
    };
    db.prepare_cached(sql)?.query_map([session], part)?.collect()
}

/// Each by itself, since one that is damaged says nothing about the others.
fn states(db: &Connection, session: &str) -> rusqlite::Result<Vec<rusqlite::Result<(String, String)>>> {
    let sql = "SELECT key, data FROM state WHERE session = ?1 ORDER BY key";
    let mut q = db.prepare_cached(sql)?;
    let all = q.query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?.collect();
    Ok(all)
}
