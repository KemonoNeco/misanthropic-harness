//! How programs open their saved sessions: with a database server of their own, which [`open`] starts. It also takes over the
//! sessions that earlier versions of the harness saved with SQLite, in `sessions.db`.
//!
//! The old file is only read, and stays for the user to delete, with those that SQLite puts beside it. They still hold what is
//! deleted in the new store later.

mod wanted;

use misan_database::{real, Database, Place};
use misan_harness::store::{Arrived, Part, Session, Store, Whole};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, Params, Row};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::TryLockError;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

pub use wanted::{option_name, At, Named, Wanted};
use wanted::{lies_in, note, remember_variable};

/// The name of the old file in the folder of the store.
pub const FILE: &str = "sessions.db";
/// The version of its tables. There was only one.
const VERSION: i64 = 1;
/// Under this name, the new store keeps which files were taken over.
const TAKEN: &str = "taken over";

/// This file in the folder of the sessions says where their database is, seen from the folder around it: only the name if it lies
/// beside, so that both can be moved together. For a server of the user, it has the address, and in the next line the variable with its
/// password.
const WHERE: &str = "database";

/// The saved sessions of a program, and their database for whatever else it keeps there. The server runs as long as one of the two
/// is there.
#[derive(Clone)]
pub struct Opened {
    pub store: Store,
    pub place: Place,
}

/// Opens the sessions in this folder, each program once. Starts their database server if it doesn't run, and takes over what an
/// earlier version saved. `database` is the folder of the server if the user named one. It is remembered. `tell` the user what
/// this says: the first time it takes a while. That not one old session could be read is only told too, but an earlier version
/// that is still open is an error of the kind [`io::ErrorKind::WouldBlock`].
pub fn open(sessions: &Path, database: Option<&Path>, tell: &dyn Fn(&str)) -> io::Result<Opened> {
    open_wanted(sessions, &database.into(), tell, |_| Ok(()))
}

/// The same where the user wants it, which can also be a server of their own. The program can first look whether this is the right
/// database. If it says no, the place isn't remembered, so that the next start finds the one before again.
pub fn open_wanted(
    sessions: &Path, wanted: &Wanted, tell: &dyn Fn(&str), is_right: impl FnOnce(&Opened) -> io::Result<()>,
) -> io::Result<Opened> {
    let (sessions, at) = locate(sessions, wanted)?;
    let before = lies_in(&sessions)?.filter(|b| *b != at && b.folder().is_none_or(has_data));
    let place = at.place(tell)?;
    let opened = Opened { store: Store::in_database(&sessions, place.clone()).map_err(|e| at.of(e))?, place };
    is_right(&opened)?;
    remember_variable(&sessions, &at)?;
    remember(&sessions, &at, tell)?;
    if let Some(before) = before {
        tell(&format!("The database of these sessions was in {before} so far. It stays as it is, and what is only there isn't shown."));
    }
    match take_over(&sessions, &opened.store, tell) {
        Err(e) if e.kind() == io::ErrorKind::InvalidData => tell(&e.to_string()),
        done => drop(done?),
    }
    Ok(opened)
}

/// Under this name, a home of the assistant keeps in its database that the two belong together.
pub const HOME: &str = "database-id";

/// Whether a home of the assistant has this database. Makes nothing.
pub fn has_home(place: &Place) -> io::Result<bool> {
    let db = Database::open(place.clone())?;
    let sql = "SELECT to_regclass('misan.shared') IS NOT NULL";
    let is_there = db.look(|w| w.rows(sql, &[]))?.first().is_some_and(|r| r.get(0));
    Ok(is_there && !db.look(|w| w.rows("SELECT 1 FROM shared WHERE name = $1", &[&HOME]))?.is_empty())
}

/// Whether a database was set up in this folder.
pub fn has_data(database: &Path) -> bool {
    database.join("data").is_dir()
}

/// The real folder that [`open_wanted`] uses for the sessions, which need not be there yet, and where their database is. Makes nothing.
pub fn locate(sessions: &Path, wanted: &Wanted) -> io::Result<(PathBuf, At)> {
    let sessions = real(sessions)?;
    let at = match (wanted, lies_in(&sessions)?) {
        (Wanted::Folder(named), _) => At::Folder(real(named)?),
        (Wanted::Last, None) => At::Folder(beside(&sessions)?),
        (wanted, last) => {
            let at = if let Wanted::Named(n) = wanted { At::Server(n.clone()) } else { last.ok_or(io::ErrorKind::NotFound)? };
            if at.is_gone() {
                // A new one would look as if all sessions were lost.
                let why = format!(
                    "The database of the sessions in {} was in {at}, and isn't there any more. Bring it back, or name the place where it \
                     is now with --database. Only if it is gone for good, name a place for a new and empty one, which can be the same.",
                    sessions.display()
                );
                return Err(io::Error::new(io::ErrorKind::NotFound, why));
            }
            at
        }
    };
    // The folder of the sessions is private, so the server of a program that runs as root can't get into it. The other way
    // round, the agent could not even read its long output.
    if let Some(folder) = at.folder().filter(|f| f.starts_with(&sessions) || sessions.starts_with(f)) {
        let why = format!("The database can't be in {}, since it has to lie apart from the sessions in {}.", folder.display(), sessions.display());
        return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
    }
    Ok((sessions, at))
}

/// Where the database of these sessions was last if nobody names another place, also if it isn't there any more. A server comes
/// without its password, so it can only be named.
pub fn last(sessions: &Path) -> io::Result<Option<At>> {
    lies_in(&real(sessions)?)
}

fn beside(sessions: &Path) -> io::Result<PathBuf> {
    let none = || io::Error::new(io::ErrorKind::InvalidInput, format!("Sessions can't be saved in {}.", sessions.display()));
    let mut name = sessions.file_name().ok_or_else(none)?.to_os_string();
    name.push("-database");
    Ok(sessions.with_file_name(name))
}

fn remember(sessions: &Path, at: &At, tell: &dyn Fn(&str)) -> io::Result<()> {
    let file = sessions.join(WHERE);
    let Some(text) = note(at, sessions.parent().unwrap_or(sessions)) else {
        tell(&format!("The name of the folder {at} isn't plain text, so it can't be remembered. Name it each time."));
        return Ok(());
    };
    if std::fs::read_to_string(&file).is_ok_and(|t| t == text) {
        return Ok(());
    }
    // In one step, since half of a name would lead to another folder. Others can be at it too.
    let mut half = tempfile::NamedTempFile::new_in(sessions)?;
    half.write_all(text.as_bytes())?;
    half.as_file().sync_all()?;
    half.persist(file).map(drop).map_err(|e| e.error)
}

/// What was taken over.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Taken {
    pub sessions: usize,
    pub events: usize,
    pub states: usize,
}

fn failed(e: rusqlite::Error) -> io::Error {
    match e.sqlite_error_code() {
        Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt) => none(&format!(" ({e})")),
        _ => io::Error::other(format!("The old sessions in {FILE}: {e}")),
    }
}

fn none(why: &str) -> io::Error {
    let what = format!("None of the old sessions in {FILE} could be taken over{why}.");
    io::Error::new(io::ErrorKind::InvalidData, format!("{what} The next start tries it again, until this file is moved away."))
}

/// Takes over all sessions in the old file of this folder, once. Nothing if there is no such file, or if that was done before and
/// nothing was saved there since. If an earlier version did save something there, that is taken over too. A session that went on in
/// both stores stays as it is here, and the user is told of it. If an earlier version is still open, that is an error of the kind
/// [`io::ErrorKind::WouldBlock`], but after the first time, the user only hears that the rest comes later.
/// Each session arrives whole or not at all, and one that is damaged holds up no other. Only its search text may be missing, or
/// what nobody can say any more whose it was, such as work of sub-agents. If this breaks off, for example since the database can't be
/// reached, the next time goes on with the rest. Do this before anything else uses the new store, and `tell` the user what it
/// says: also what is missing. If not one session arrived, that is an error of the kind [`io::ErrorKind::InvalidData`], to tell
/// the user too. A program can go on without them, and the next time tries it again.
pub fn take_over(folder: &Path, store: &Store, tell: &dyn Fn(&str)) -> io::Result<Option<Taken>> {
    let file = folder.join(FILE);
    if !file.is_file() {
        return Ok(None);
    }
    let name = file.canonicalize()?.to_string_lossy().into_owned();
    // From before it is read, so that what is saved meanwhile is noticed next time.
    let now = stamp(&file);
    let before = store.kept_for_all()?.get(TAKEN).and_then(|all| all.get(&name).cloned());
    if before.as_ref().is_some_and(|b| b.starts_with(&now)) {
        return Ok(None);
    }
    let again = before.is_some();
    match in_use(&folder.join("open")) {
        // What was there is here already, so nobody has to wait for the rest.
        Err(e) if again && e.kind() == io::ErrorKind::WouldBlock => {
            tell(&format!("{e} Until then, what it saved after they were taken over is only in the old file, {name}."));
            return Ok(None);
        }
        free => free?,
    }
    let db = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(failed)?;
    db.busy_timeout(Duration::from_secs(5)).map_err(failed)?;
    // All of it as it is at one moment.
    db.execute_batch("BEGIN").map_err(failed)?;
    // Else the file can have been taken over at another place, before the folder was moved or copied.
    let began = store.has_room_for(&name)?;
    let (mut taken, mut less) = (Taken::default(), Less::default());
    match db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map_err(failed)? {
        // Nothing was ever saved.
        0 => {}
        VERSION => (taken, less) = sessions(&db, (store, &name, again, began), tell)?,
        v => return Err(io::Error::other(format!("The old sessions in {name} are of another version, {v}."))),
    }
    // Also with some missing, else they would be tried again at each start.
    let Less { missing, unfound, apart, moved, here } = less;
    let note = format!("{now}{taken:?}, missing: {missing:?}, without some search text: {unfound:?}, went on in both: {apart:?}");
    store.keep(TAKEN, BTreeMap::from([(name.clone(), note)]))?;
    drop(db);
    if !apart.is_empty() {
        tell(&format!(
            "An earlier version of the program went on with these sessions after they were taken over: {}. They were changed or deleted \
             here too, or are open. So what it saved since is only in the old file, {name}.",
            apart.join(", ")
        ));
    }
    if (again || here > 0) && taken.sessions + missing.len() == 0 {
        return Ok(None);
    }
    if taken.sessions + missing.len() > 0 {
        let mut text = format!("{} sessions were taken over.", taken.sessions);
        if !missing.is_empty() {
            text += &format!(" {} are missing, and are only in the old file: {}.", missing.len(), missing.join(", "));
        }
        if !unfound.is_empty() {
            let ids = unfound.join(", ");
            text += &format!(" In {}, a search doesn't find everything, since their search text could not be read: {ids}.", unfound.len());
        }
        if moved {
            text += " Their messages have other numbers here, since another store had the same ones. What a search of the history gave \
                     names the new ones, but where an agent wrote down such a number itself, that is the old one.";
        }
        // SQLite may have left text beside the file, and does put files there when it is read.
        let files = ["", "-wal", "-shm"].map(|end| format!("{name}{end}")).into_iter().filter(|f| Path::new(f).is_file());
        let files = files.collect::<Vec<_>>().join(", ");
        tell(&format!("{text} The old store isn't used any more. It keeps its text until you delete all of its files: {files}"));
    }
    Ok(Some(taken))
}

/// Tells whether something was saved in the file since, by its size and time and those of the journal beside it.
fn stamp(file: &Path) -> String {
    let one = |f: PathBuf| {
        // An empty journal says as much as none, and reading the file makes one.
        let is = f.metadata().ok().filter(|m| m.len() > 0)?;
        Some((is.len(), is.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos()))
    };
    let journal = file.with_file_name(format!("{FILE}-wal"));
    format!("{:?} {:?} ", one(file.into()), one(journal))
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

/// What became of the sessions besides the numbers, by their ids.
#[derive(Default)]
struct Less {
    missing: Vec<String>,
    /// Those that arrived without some of their search text.
    unfound: Vec<String>,
    /// Those that went on both here and in the old store.
    apart: Vec<String>,
    /// The events of some that arrived got other numbers.
    moved: bool,
    /// How many were here already.
    here: usize,
}

/// `again` if the file was taken over before, and `began` if that broke off.
fn sessions(db: &Connection, (store, name, again, began): (&Store, &str, bool, bool), tell: &dyn Fn(&str)) -> io::Result<(Taken, Less)> {
    let numbers = Numbers::read(db);
    let id = |r: &Row| r.get::<_, String>(0);
    let (all, wrong) = rows(db, "SELECT id FROM sessions ORDER BY id", [], id);
    let mut all: BTreeSet<_> = all.into_iter().collect();
    if wrong.is_some() {
        // Those behind the damaged place, and the names of those in it.
        all.extend(rows(db, "SELECT id FROM sessions ORDER BY id DESC", [], id).0);
        all.extend(numbers.of.keys().cloned());
    }
    // Only once something arrives, which can take a while.
    let mut begins = (!again).then(|| format!("Taking over {} sessions of an earlier version", all.len()));
    let room = store.room_for(name, &numbers.of, numbers.highest)?;
    let (mut taken, mut less) = (Taken::default(), Less::default());
    for id in all {
        let done = whole(db, &id, &numbers).and_then(|(whole, unfound)| match store.take_over(&whole, &room) {
            Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(e.to_string()),
            done => Ok(done.map(|how| (whole, unfound, how))),
        });
        if !matches!(done, Ok(Ok((_, _, Arrived::Before)))) {
            begins.take().iter().for_each(|text| tell(text));
        }
        match done {
            Ok(done) => {
                // The database itself failed, which says nothing about this session.
                let (whole, unfound, how) = done?;
                match how {
                    Arrived::Apart => {
                        less.apart.push(id);
                        continue;
                    }
                    Arrived::Before if again || !began => {
                        less.here += 1;
                        continue;
                    }
                    _ => {}
                }
                less.moved |= room.moves(&whole);
                taken.sessions += 1;
                taken.events += whole.events.len();
                taken.states += whole.states.len();
                if unfound {
                    less.unfound.push(id);
                }
            }
            Err(why) => {
                tell(&format!("The session {id} could not be taken over: {why}"));
                less.missing.push(id);
            }
        }
    }
    if !again && taken.sessions + less.here == 0 && less.apart.is_empty() && (wrong.is_some() || !less.missing.is_empty()) {
        let why = wrong.map(|e| format!(" ({e})")).unwrap_or_default();
        return Err(none(&why));
    }
    // Also finds what reads as empty without an error, such as a part that is all zeros after a power cut.
    let check = db.query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0));
    if numbers.lost || check.is_ok_and(|said| said != "ok") {
        let more = if wrong.is_some() { " Others can be missing without being named here." } else { "" };
        tell(&format!(
            "{FILE} is damaged. Sessions that arrived can lack something that nobody can name any more: a summary, what was kept \
             beside the conversation, or work of sub-agents.{more}"
        ));
    }
    // Some of it can be damaged too, which must not hold up the rest at each start.
    let (for_all, wrong) = states(db, "");
    if let Some(e) = wrong {
        tell(&format!("Not all of what was kept for all sessions could be taken over: {e}"));
    }
    for (key, text) in for_all {
        let Ok(all) = serde_json::from_str(&text) else { continue };
        store.keep_for_all(&key, all)?;
        taken.states += 1;
    }
    Ok((taken, less))
}

/// All rows that can be read, and what was wrong with the first of the others. Those behind a damaged page don't come.
fn rows<T>(
    db: &Connection, sql: &str, values: impl Params, read: impl FnMut(&Row) -> rusqlite::Result<T>,
) -> (Vec<T>, Option<rusqlite::Error>) {
    let (mut all, mut wrong) = (vec![], None);
    let read_all = || -> rusqlite::Result<()> {
        for row in db.prepare_cached(sql)?.query_map(values, read)? {
            match row {
                Ok(row) => all.push(row),
                Err(e) => drop(wrong.get_or_insert(e)),
            }
        }
        Ok(())
    };
    let done = read_all();
    (all, wrong.or(done.err()))
}

/// The numbers of the events of each session. They come from the table itself, since an index that is damaged could hide some,
/// and in one go, since that reads all of it.
struct Numbers {
    of: BTreeMap<String, BTreeSet<i64>>,
    /// New events get higher ones.
    highest: i64,
    /// Whether there are more, of which nobody knows whose they are.
    lost: bool,
}

impl Numbers {
    fn read(db: &Connection) -> Numbers {
        let one = |r: &Row| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?));
        let (mut all, mut wrong) = rows(db, "SELECT session, id FROM events NOT INDEXED ORDER BY id", [], one);
        if wrong.is_some() {
            // Those behind the damaged place, and with the index those in it.
            all.extend(rows(db, "SELECT session, id FROM events NOT INDEXED ORDER BY id DESC", [], one).0);
            let more;
            (more, wrong) = rows(db, "SELECT session, id FROM events INDEXED BY by_session", [], one);
            all.extend(more);
        }
        let mut of = BTreeMap::<String, BTreeSet<i64>>::new();
        let mut highest = 0;
        for (session, id) in all {
            of.entry(session).or_default().insert(id);
            highest = highest.max(id);
        }
        let lost = wrong.is_some();
        // Saved searches name events by their numbers, also those that are lost. No store has as many as this.
        Numbers { of, highest: highest + if lost { 1 << 32 } else { 0 }, lost }
    }
}

/// A session as it was saved, and whether some of its search text could not be read. That is no reason to go without it.
fn whole(db: &Connection, id: &str, numbers: &Numbers) -> Result<(Whole, bool), String> {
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
            place: None,
        })
    };
    let sql = "SELECT id, parent, agent, project, name, created, updated, archived, messages, first FROM sessions WHERE id = ?1";
    let session = db.prepare_cached(sql).and_then(|mut q| q.query_row([id], session)).map_err(|e| e.to_string())?;
    let part = |r: &Row| {
        Ok(Part { id: r.get(0)?, agent: r.get(1)?, at: r.get(2)?, kind: r.get(3)?, data: r.get(4)?, words: None })
    };
    // Not from the table for the search as such: that needs all of its parts, and most can be damaged without a loss.
    let words = |id: i64| -> rusqlite::Result<Option<String>> {
        db.prepare_cached("SELECT c0 FROM words_content WHERE id = ?1")?.query_row([id], |r| r.get(0)).optional().map(Option::flatten)
    };
    let (mut events, mut unfound) = (vec![], false);
    for n in numbers.of.get(id).into_iter().flatten() {
        let sql = "SELECT id, agent, at, kind, data FROM events NOT INDEXED WHERE id = ?1";
        let mut event = db.prepare_cached(sql).and_then(|mut q| q.query_row([n], part)).map_err(|e| e.to_string())?;
        // SQLite doesn't notice when the end of a long text is gone.
        serde_json::from_str::<serde_json::Value>(&event.data).map_err(|e| format!("the event {n} is damaged: {e}"))?;
        match words(*n) {
            Ok(words) => event.words = words,
            Err(_) => unfound = true,
        }
        events.push(event);
    }
    let said = events.iter().filter(|e| e.agent.is_empty() && e.kind == "message").count() as u64;
    if numbers.lost && said < session.messages {
        return Err(format!("only {said} of its {} messages can be read", session.messages));
    }
    // Without these, a "no" of the user would be forgotten.
    match states(db, id) {
        (_, Some(e)) => Err(e.to_string()),
        (states, None) => Ok((Whole { session, events, states: states.into_iter().collect() }, unfound)),
    }
}

fn states(db: &Connection, session: &str) -> (Vec<(String, String)>, Option<rusqlite::Error>) {
    rows(db, "SELECT key, data FROM state WHERE session = ?1 ORDER BY key", [session], |r| Ok((r.get(0)?, r.get(1)?)))
}
