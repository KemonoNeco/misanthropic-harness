//! Saves sessions as they happen, so that they can go on after the program ended, in whatever way.
//!
//! All sessions of a store are in one SQLite database. Each step is written before the next begins, and one that breaks
//! off in the middle leaves nothing behind. Saved sessions hold what was said and read, so only the user's account can
//! read the files, and they never lie in the project folder.

use crate::env::Hidden;
use crate::guard::Shared;
use crate::layers::is_name;
use crate::model::{Message, ToolCall, ToolResult};
use crate::history::{self, History};
use crate::origin::{of_notice, of_result};
use crate::record::hide_in;
use crate::secrets::{self, has_secret};
use crate::talk::Talk;
use crate::tools::output::{private_file, private_folder};
use crate::tools::cut;
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions, TryLockError};
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The version of the tables. A store of a later one is not opened.
const VERSION: i64 = 1;
/// What the list shows of a session's first message.
const FIRST: usize = 200;
/// How long to wait while another process writes.
const BUSY: Duration = Duration::from_secs(5);

const TABLES: &str = "
    CREATE TABLE sessions(
        id TEXT PRIMARY KEY, parent TEXT, agent TEXT, project TEXT NOT NULL, name TEXT, created INTEGER NOT NULL,
        updated INTEGER NOT NULL, archived INTEGER NOT NULL DEFAULT 0, messages INTEGER NOT NULL DEFAULT 0, first TEXT
    ) WITHOUT ROWID;
    CREATE INDEX by_time ON sessions(archived, updated);
    CREATE TABLE events(
        id INTEGER PRIMARY KEY, session TEXT NOT NULL, agent TEXT NOT NULL, at INTEGER NOT NULL, kind TEXT NOT NULL,
        data TEXT NOT NULL
    );
    CREATE INDEX by_session ON events(session, agent, id);
    CREATE INDEX by_start ON events(session, agent, id) WHERE kind = 'fresh';
    CREATE TABLE state(session TEXT, key TEXT, data TEXT NOT NULL, PRIMARY KEY(session, key)) WITHOUT ROWID;
    CREATE VIRTUAL TABLE words USING fts5(text);
    INSERT INTO words(words, rank) VALUES('secure-delete', 1);
    PRAGMA user_version = 1;
";

/// A saved session, as the list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub id: String,
    /// The session that it was branched from.
    pub parent: Option<String>,
    /// The agent that it belongs to, if it has a name of its own.
    pub agent: Option<String>,
    pub project: String,
    pub name: Option<String>,
    pub created: SystemTime,
    /// When something was last saved.
    pub updated: SystemTime,
    pub archived: bool,
    /// Messages of its main agent, with those that were summed up since.
    pub messages: u64,
    /// The beginning of the user's first message.
    pub first: Option<String>,
}

/// Which sessions to list. All of them count if a field is not set.
#[derive(Clone, Debug, Default)]
pub struct Which {
    pub agent: Option<String>,
    pub project: Option<PathBuf>,
    pub archived: bool,
    /// Most sessions to list. 0 means all.
    pub most: usize,
    /// How many to pass over, for the next page.
    pub skip: usize,
}

/// A place in a session where the words of a search were found.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub session: String,
    pub at: SystemTime,
    /// The text around the words.
    pub text: String,
}

struct Inner {
    folder: PathBuf,
    db: Mutex<Connection>,
}

/// The saved sessions of a folder. Copies share it, and other processes can use the same folder at the same time.
#[derive(Clone)]
pub struct Store(Arc<Inner>);

fn failed(e: rusqlite::Error) -> io::Error {
    io::Error::other(format!("The saved sessions: {e}"))
}

fn millis(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub(crate) fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)
}

fn session(r: &Row) -> rusqlite::Result<Session> {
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
}

fn missing(id: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("There is no saved session {id}."))
}

impl Store {
    /// Opens the store in this folder, or makes one.
    pub fn open(folder: &Path) -> io::Result<Store> {
        private_folder(folder)?;
        let folder = folder.canonicalize()?;
        private_folder(&folder.join("open"))?;
        let path = folder.join("sessions.db");
        // SQLite would make it readable for others. The files that it puts beside it are like this one.
        if let Err(e) = private_file(&path) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
        let mut db = Connection::open(&path).map_err(failed)?;
        db.busy_timeout(BUSY).map_err(failed)?;
        // Written through to the disk at each step, and what is deleted is overwritten. The switch to WAL does not wait for
        // others as `busy_timeout` says, so it is tried again.
        let start = Instant::now();
        let pragmas = "PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA secure_delete = ON;";
        while let Err(e) = db.execute_batch(pragmas) {
            if e.sqlite_error_code() != Some(ErrorCode::DatabaseBusy) || start.elapsed() >= BUSY {
                return Err(failed(e));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let t = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(failed)?;
        match t.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map_err(failed)? {
            0 => t.execute_batch(TABLES).map_err(failed)?,
            VERSION => {}
            v => return Err(io::Error::other(format!("The saved sessions in {} are of a later version, {v}.", folder.display()))),
        }
        t.commit().map_err(failed)?;
        Ok(Store(Arc::new(Inner { folder, db: Mutex::new(db) })))
    }

    pub fn folder(&self) -> &Path {
        &self.0.folder
    }

    pub(crate) fn db(&self) -> MutexGuard<'_, Connection> {
        self.0.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write<T>(&self, work: impl FnOnce(&Transaction) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        let mut db = self.db();
        let t = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let done = work(&t)?;
        t.commit()?;
        Ok(done)
    }

    /// The sessions, those that were used last first.
    pub fn list(&self, which: &Which) -> io::Result<Vec<Session>> {
        let project = which.project.as_ref().map(|p| project_name(p));
        let most = if which.most == 0 { -1 } else { which.most as i64 };
        let db = self.db();
        let sql = "SELECT * FROM sessions WHERE archived = ?1 AND (?2 IS NULL OR agent = ?2) AND (?3 IS NULL OR project = ?3)
                   ORDER BY updated DESC, id DESC LIMIT ?4 OFFSET ?5";
        let mut q = db.prepare_cached(sql).map_err(failed)?;
        let all = q.query_map(params![which.archived, which.agent, project, most, which.skip as i64], session);
        all.and_then(|all| all.collect()).map_err(failed)
    }

    pub fn get(&self, id: &str) -> io::Result<Session> {
        let found = self.db().query_row("SELECT * FROM sessions WHERE id = ?1", [id], session).optional();
        found.map_err(failed)?.ok_or_else(|| missing(id))
    }

    /// Finds messages of users and agents, and output of tools, that hold all these words, the best first.
    pub fn search(&self, words: &str, most: usize) -> io::Result<Vec<Found>> {
        // Each word in quotes, so that none is taken for a command of the search.
        let words: Vec<_> = words.split_whitespace().map(|w| format!("\"{}\"", w.replace('"', "\"\""))).collect();
        if words.is_empty() {
            return Ok(vec![]);
        }
        let db = self.db();
        let sql = "SELECT e.session, e.at, snippet(words, 0, '', '', ' … ', 30) FROM words JOIN events e ON e.id = words.rowid
                   WHERE words MATCH ?1 ORDER BY words.rank LIMIT ?2";
        let mut q = db.prepare_cached(sql).map_err(failed)?;
        let one = |r: &Row| Ok(Found { session: r.get(0)?, at: time(r.get(1)?), text: r.get(2)? });
        let all = q.query_map(params![words.join(" "), most as i64], one);
        all.and_then(|all| all.collect()).map_err(failed)
    }

    fn change(&self, id: &str, column: &str, to: impl rusqlite::ToSql) -> io::Result<()> {
        let sql = format!("UPDATE sessions SET {column} = ?2 WHERE id = ?1");
        match self.write(|t| t.execute(&sql, params![id, to])).map_err(failed)? {
            0 => Err(missing(id)),
            _ => Ok(()),
        }
    }

    pub fn rename(&self, id: &str, name: Option<&str>) -> io::Result<()> {
        self.change(id, "name", name)
    }

    /// Takes a session off the usual list, or puts it back there.
    pub fn archive(&self, id: &str, archived: bool) -> io::Result<()> {
        self.change(id, "archived", archived)
    }

    /// Makes a copy that goes its own way, and returns its id. Long output that was kept in files stays with the original.
    pub fn branch(&self, id: &str) -> io::Result<String> {
        let (old, new) = (self.get(id)?, new_id());
        let now = millis(SystemTime::now());
        self.write(|t| {
            let sql = "INSERT INTO sessions SELECT ?2, id, agent, project, name, ?3, ?3, 0, messages, first FROM sessions WHERE id = ?1";
            t.execute(sql, params![old.id, new, now])?;
            t.execute("INSERT INTO state SELECT ?2, key, data FROM state WHERE session = ?1", [&old.id, &new])?;
            let mut q = t.prepare("SELECT id FROM events WHERE session = ?1 ORDER BY id")?;
            let ids: Vec<i64> = q.query_map([&old.id], |r| r.get(0))?.collect::<Result<_, _>>()?;
            let sql = "INSERT INTO events(session, agent, at, kind, data) SELECT ?2, agent, at, kind, data FROM events WHERE id = ?1";
            let mut copy = t.prepare(sql)?;
            let mut index = t.prepare("INSERT INTO words(rowid, text) SELECT ?2, text FROM words WHERE rowid = ?1")?;
            for id in ids {
                copy.execute(params![id, new])?;
                index.execute([id, t.last_insert_rowid()])?;
            }
            Ok(())
        })
        .map_err(failed)?;
        Ok(new)
    }

    /// Deletes a session for good, with its sub-agents and its files. Branches of it stay. Nothing that an agent can call
    /// does this, and a program should only do it when its user says so.
    pub fn delete(&self, id: &str) -> io::Result<()> {
        self.get(id)?;
        let _alone = self.lock(id)?;
        self.write(|t| {
            t.execute("DELETE FROM words WHERE rowid IN (SELECT id FROM events WHERE session = ?1)", [id])?;
            t.execute("DELETE FROM events WHERE session = ?1", [id])?;
            t.execute("DELETE FROM state WHERE session = ?1", [id])?;
            t.execute("DELETE FROM sessions WHERE id = ?1", [id])
        })
        .map_err(failed)?;
        self.empty_journal();
        for gone in [std::fs::remove_dir_all(self.outputs(id)), std::fs::remove_file(self.lock_file(id))] {
            gone.or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })?;
        }
        Ok(())
    }

    /// Else text that was deleted would stay in the journal. If another process reads just now, the next one to close does it.
    fn empty_journal(&self) {
        let _ = self.db().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    }

    /// What was kept under this key for all sessions, by name.
    pub(crate) fn kept(&self, key: &str) -> io::Result<BTreeMap<String, String>> {
        let sql = "SELECT data FROM state WHERE session = '' AND key = ?1";
        let text = self.db().query_row(sql, [key], |r| r.get::<_, String>(0)).optional().map_err(failed)?;
        // What can't be read any more is as good as gone.
        Ok(text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default())
    }

    /// Adds to it, or replaces what has the same name.
    pub(crate) fn keep(&self, key: &str, new: BTreeMap<String, String>) -> io::Result<()> {
        self.write(|t| {
            let sql = "SELECT data FROM state WHERE session = '' AND key = ?1";
            let text = t.query_row(sql, [key], |r| r.get::<_, String>(0)).optional()?;
            let mut all: BTreeMap<_, _> = text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            all.extend(new);
            let sql = "INSERT INTO state VALUES('', ?1, ?2) ON CONFLICT DO UPDATE SET data = excluded.data";
            t.execute(sql, params![key, json(&all)])
        })
        .map(|_| ())
        .map_err(failed)
    }

    fn outputs(&self, id: &str) -> PathBuf {
        self.0.folder.join(crate::tools::output::NAME).join(id)
    }

    fn lock_file(&self, id: &str) -> PathBuf {
        self.0.folder.join("open").join(id)
    }

    /// Only one process at a time can go on with a session. The system frees the lock when the process ends.
    fn lock(&self, id: &str) -> io::Result<File> {
        let path = self.lock_file(id);
        let _ = private_file(&path);
        let file = OpenOptions::new().write(true).open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(TryLockError::Error(e)) => Err(e),
            Err(TryLockError::WouldBlock) => {
                Err(io::Error::new(io::ErrorKind::WouldBlock, format!("The session {id} is open somewhere else.")))
            }
        }
    }

    pub(crate) fn begin(&self, project: &Path, agent: Option<&str>, hidden: Hidden) -> io::Result<Saver> {
        let id = new_id();
        let new = New { path: self.lock_file(&id), agent: agent.map(String::from), project: project_name(project) };
        let open = Open { _lock: self.lock(&id)?, new: Mutex::new(Some(new)) };
        Ok(self.saver(id, open, hidden))
    }

    fn saver(&self, id: String, open: Open, hidden: Hidden) -> Saver {
        let lock = Arc::new(open);
        let open = Arc::downgrade(&lock);
        Saver { store: self.clone(), session: id, agent: String::new(), hidden, saved: Arc::default(), open, _held: Some(lock) }
    }

    /// What was said and done in a session, also before it was summed up. It may be open meanwhile. Why the user declined a call
    /// and what they answered to a question are in it as their words only if the session had plugins.
    pub fn talk(&self, id: &str) -> io::Result<Talk> {
        self.get(id)?;
        let db = self.db();
        let sql = "SELECT id, at, kind, data FROM events WHERE session = ?1 AND agent = '' AND kind IN ('message', 'said') ORDER BY id";
        let mut q = db.prepare_cached(sql).map_err(failed)?;
        let one = |r: &Row| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?));
        let mut talk = Talk::default();
        for line in q.query_map([id], one).map_err(failed)? {
            let (id, at, kind, data) = line.map_err(failed)?;
            let m = if kind == "said" { serde_json::from_str(&data).map(Message::User) } else { serde_json::from_str(&data) };
            if let Ok(m) = m {
                talk.hear(id, time(at), &m);
            }
        }
        let subs = by_sub_agents(&db, id).map_err(failed)?;
        talk.others |= results(&subs).any(|(call, r)| of_result(call.map(|c| c.name.as_str()), &r.text).is_some());
        Ok(talk)
    }

    /// Opens a session to go on with it.
    pub(crate) fn resume(&self, id: &str, hidden: Hidden) -> io::Result<(Saver, Old)> {
        // An id names a file, so it must not lead out of the folder.
        if !is_name(id) {
            return Err(missing(id));
        }
        // Locked first, else it could be deleted between the look and the lock.
        let lock = self.lock(id)?;
        let session = self.get(id).inspect_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                let _ = std::fs::remove_file(self.lock_file(id));
            }
        })?;
        let saver = self.saver(id.into(), Open { _lock: lock, new: Mutex::new(None) }, hidden);
        let old = self.read(session)?;
        *saver.saved() = old.states.clone();
        Ok((saver, old))
    }

    /// Reads a session, which may be open meanwhile.
    pub(crate) fn read(&self, session: Session) -> io::Result<Old> {
        let id = session.id.clone();
        let mut old = Old { session: Some(session), ..Old::default() };
        let db = self.db();
        let read = || -> rusqlite::Result<_> {
            let mut q = db.prepare("SELECT key, data FROM state WHERE session = ?1")?;
            let states = q.query_map([&id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
            let sql = "SELECT kind, data FROM events WHERE session = ?1 AND agent = '' AND id >= coalesce(
                       (SELECT max(id) FROM events WHERE session = ?1 AND agent = '' AND kind = 'fresh'), 0) ORDER BY id";
            let mut q = db.prepare(sql)?;
            let lines: Vec<(String, String)> = q.query_map([&id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
            let sql = "SELECT data FROM events WHERE session = ?1 AND agent = '' AND kind = 'message' AND id <
                       (SELECT max(id) FROM events WHERE session = ?1 AND agent = '' AND kind = 'fresh') ORDER BY id";
            let mut q = db.prepare(sql)?;
            let before: Vec<String> = q.query_map([&id], |r| r.get(0))?.collect::<Result<_, _>>()?;
            Ok((states, lines, before, by_sub_agents(&db, &id)?))
        };
        let (states, lines, before, subs) = read().map_err(failed)?;
        (old.states, old.by_subs) = (states, subs);
        old.summed_up = before.iter().filter_map(|m| serde_json::from_str(m).ok()).collect();
        for (kind, data) in lines {
            old.add(&kind, &data).map_err(|e| io::Error::other(format!("The saved session {id} can't be read: {e}")))?;
        }
        Ok(old)
    }
}

/// What was said among sub-agents. They saw text that the main agent only has in their reports.
fn by_sub_agents(db: &Connection, session: &str) -> rusqlite::Result<Vec<Message>> {
    let sql = "SELECT data FROM events WHERE session = ?1 AND agent <> '' AND kind = 'message' ORDER BY agent, id";
    let mut q = db.prepare_cached(sql)?;
    let all = q.query_map([session], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    Ok(all.iter().filter_map(|m| serde_json::from_str(m).ok()).collect())
}

/// All results in these messages, each with its call.
fn results<'a>(messages: impl IntoIterator<Item = &'a Message>) -> impl Iterator<Item = (Option<&'a ToolCall>, &'a ToolResult)> {
    let mut calls: &[ToolCall] = &[];
    messages.into_iter().flat_map(move |m| {
        let all: &[ToolResult] = match m {
            Message::Assistant(r) => {
                calls = &r.calls;
                &[]
            }
            Message::Results(all) => all,
            _ => &[],
        };
        let calls = calls;
        all.iter().map(move |r| (calls.iter().find(|c| c.id == r.id), r))
    })
}

/// The project folder as the list has it.
pub(crate) fn project_name(p: &Path) -> String {
    let real = p.canonicalize();
    crate::settings::display(real.as_deref().unwrap_or(p))
}

/// Sorts by time, and no two are the same.
pub(crate) fn new_id() -> String {
    let now = SystemTime::now();
    format!("{:011x}-{:016x}", millis(now), RandomState::new().hash_one((now, std::process::id())))
}

/// One thing that happened, ready to be saved.
#[derive(Clone)]
pub(crate) struct Line {
    kind: &'static str,
    data: String,
    /// What a search finds.
    words: Option<String>,
    by_user: bool,
}

pub(crate) fn json(v: &impl serde::Serialize) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

impl Line {
    pub fn message(m: &Message) -> Line {
        let words = match m {
            Message::User(t) => Some(t.clone()),
            Message::Assistant(r) => Some(r.text.clone()).filter(|t| !t.is_empty()),
            Message::Results(all) => crate::history::indexed(all),
            Message::Note(_) => None,
        };
        Line { kind: "message", data: json(m), words, by_user: matches!(m, Message::User(_)) }
    }

    /// The user said this without a message.
    pub fn said(text: &str) -> Line {
        Line { kind: "said", data: json(&text), words: None, by_user: false }
    }

    /// The message at this place was taken out.
    pub fn left_out(at: usize) -> Line {
        Line { kind: "out", data: at.to_string(), words: None, by_user: false }
    }

    /// A call of the last reply is about to run.
    pub fn started(i: usize) -> Line {
        Line { kind: "started", data: i.to_string(), words: None, by_user: false }
    }

    pub fn done(i: usize, r: &ToolResult) -> Line {
        Line { kind: "done", data: json(&(i, r)), words: None, by_user: false }
    }

    /// These messages take the place of all before.
    pub fn fresh(all: &[Message]) -> Line {
        Line { kind: "fresh", data: json(&all), words: None, by_user: false }
    }
}

/// Takes the text of a message of the user out of what is saved or still to be. It keeps its place, empty, so that later
/// lines still count right. What is in the store already is emptied by [`Saver::write`], at a line that this adds.
pub(crate) fn forget(unsaved: &mut Vec<Line>, message: &Message) {
    let data = json(message);
    let Some(at) = unsaved.iter().rposition(|l| l.kind == "message" && l.data == data) else {
        unsaved.push(Line { kind: "forget", data, words: None, by_user: false });
        return;
    };
    unsaved[at] = Line { words: None, ..Line::message(&Message::User(String::new())) };
    // `emptied` compares without keys, also those that nobody knows.
    let clean = without_keys(&data, &Hidden::default());
    for l in unsaved[at + 1..].iter_mut().filter(|l| l.kind == "fresh") {
        if let Some(without) = emptied(&l.data, &clean, &Hidden::default()) {
            l.data = without;
        }
    }
}

/// A summed up conversation with the last message that is this one left empty, if it holds it.
fn emptied(all: &str, message: &str, hidden: &Hidden) -> Option<String> {
    let mut all: Vec<Message> = serde_json::from_str(all).ok()?;
    let at = all.iter().rposition(|m| without_keys(&json(m), hidden) == message)?;
    all[at] = Message::User(String::new());
    Some(json(&all))
}

/// What was saved of a session's main agent.
#[derive(Default)]
pub(crate) struct Old {
    pub session: Option<Session>,
    pub messages: Vec<Message>,
    /// The messages that a summary replaced.
    pub summed_up: Vec<Message>,
    /// The calls of the last reply that began, with their results if they ended.
    pub begun: Vec<(usize, Option<ToolResult>)>,
    pub states: HashMap<String, String>,
    /// The messages of its sub-agents.
    pub by_subs: Vec<Message>,
}

impl Old {
    /// Whether the model has this text before it.
    pub fn has_heard(&self, text: &str) -> bool {
        self.messages.iter().any(|m| matches!(m, Message::User(t) | Message::Note(t) if t.contains(text)))
    }

    /// Tells the new run which text of the conversation came from connectors and the web, also by a search of the history and
    /// before a summary.
    pub fn heard_others(&self, to: &Shared, history: Option<&History>) {
        let hear = |call: Option<&ToolCall>, r: &ToolResult| {
            if let Some(by) = of_result(call.map(|c| c.name.as_str()), &r.text) {
                to.heard(by, &r.text);
            }
            if r.text.starts_with(history::HEAD) {
                history.iter().flat_map(|h| h.told_before(&r.text)).for_each(|(by, theirs)| to.heard(by, &theirs));
            }
        };
        let own = || self.summed_up.iter().chain(&self.messages);
        // Theirs first, since the oldest are forgotten if there is too much.
        results(self.by_subs.iter().chain(own())).for_each(|(call, r)| hear(call, r));
        for (by, text) in self.by_subs.iter().chain(own()).filter_map(|m| if let Message::Note(t) = m { of_notice(t) } else { None }) {
            to.heard(by, text);
        }
        let last = own().rev().find_map(|m| if let Message::Assistant(r) = m { Some(&r.calls[..]) } else { None });
        let calls = last.unwrap_or_default();
        for (i, r) in &self.begun {
            r.iter().for_each(|r| hear(calls.get(*i), r));
        }
    }

    fn add(&mut self, kind: &str, data: &str) -> serde_json::Result<()> {
        match kind {
            "message" => {
                self.messages.push(serde_json::from_str(data)?);
                self.begun.clear();
            }
            "out" => {
                let at: usize = serde_json::from_str(data)?;
                if at < self.messages.len() {
                    self.messages.remove(at);
                }
            }
            "started" => self.begun.push((serde_json::from_str(data)?, None)),
            "done" => {
                let (i, r): (usize, ToolResult) = serde_json::from_str(data)?;
                self.begun.retain(|(n, _)| *n != i);
                self.begun.push((i, Some(r)));
            }
            "fresh" => {
                self.messages = serde_json::from_str(data)?;
                self.begun.clear();
            }
            // Of a later version, which only adds what can be left out.
            _ => {}
        }
        Ok(())
    }

    /// A part of what the session knew. Nothing if it was never saved.
    pub fn state<T: DeserializeOwned>(&self, key: &str) -> io::Result<Option<T>> {
        let read = |t: &String| serde_json::from_str(t);
        let damaged = |e| io::Error::other(format!("The part {key:?} of the saved session can't be read: {e}"));
        self.states.get(key).map(read).transpose().map_err(damaged)
    }
}

/// Parts of what a session knows, each under its key.
pub(crate) type States = Vec<(String, String)>;

/// The states as they were last saved.
pub(crate) type Saved = HashMap<String, String>;

/// Writes for one agent of a session. The session stays locked as long as that of its main agent is there.
#[derive(Clone)]
pub(crate) struct Saver {
    store: Store,
    session: String,
    /// Empty for the main agent.
    agent: String,
    hidden: Hidden,
    saved: Arc<Mutex<Saved>>,
    open: Weak<Open>,
    /// Keeps the session open. Only the main agent's does, since a sub-agent's task can outlive it for a moment.
    _held: Option<Arc<Open>>,
}

/// A session in use.
struct Open {
    _lock: File,
    /// It has no message yet, so it is not in the store.
    new: Mutex<Option<New>>,
}

struct New {
    path: PathBuf,
    agent: Option<String>,
    project: String,
}

impl Drop for Open {
    fn drop(&mut self) {
        if let Some(n) = self.new.get_mut().unwrap_or_else(PoisonError::into_inner) {
            let _ = std::fs::remove_file(&n.path);
        }
    }
}

/// The text without the values of known keys, and without what has the form of one.
fn hide(text: String, hidden: &Hidden) -> String {
    secrets::without_keys(hidden.hide(text))
}

/// The JSON with keys hidden in its texts, numbers and names, so that it stays JSON. The model still saw those that are not
/// known, so only a session that goes on lacks them. A service rejects its own form of a reply once it was changed, so that
/// goes too. Without a key, it stays byte for byte as it is.
fn without_keys(json: &str, hidden: &Hidden) -> String {
    fn drop_native(v: &mut Value) {
        match v {
            Value::Array(all) => all.iter_mut().for_each(drop_native),
            Value::Object(o) => {
                if o.contains_key("native") && o.contains_key("calls") {
                    o.insert("native".into(), Value::Null);
                }
                o.values_mut().for_each(drop_native);
            }
            _ => {}
        }
    }
    let clean = hidden.hide(json.into());
    if clean == json && !has_secret(json) {
        return clean;
    }
    // Not in the text as it is: a key can end inside an escape, and a number can't hold the name of one.
    let Ok(mut v) = serde_json::from_str::<Value>(json) else { return clean };
    let was = v.clone();
    hide_in(&mut v, &|t| hide(t, hidden));
    if v == was {
        return json.into();
    }
    drop_native(&mut v);
    v.to_string()
}

impl Saver {
    fn saved(&self) -> MutexGuard<'_, Saved> {
        self.saved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Where the session keeps long output.
    pub fn outputs(&self) -> crate::tools::output::Folder {
        crate::tools::output::Folder::lasting(&self.store.0.folder, &self.session)
    }

    /// The same for a sub-agent. Its conversation is kept, but no one goes on with it.
    pub fn sub_agent(&self, name: &str) -> Saver {
        Saver { agent: name.into(), _held: None, ..self.clone() }
    }

    pub fn is_main(&self) -> bool {
        self.agent.is_empty()
    }

    /// Empties the newest saved event of this message, also where a summary holds it, and takes it out of the search.
    fn forget(&self, t: &Transaction, message: &str) -> rusqlite::Result<()> {
        // Both sides, since a key may have become known since it was saved.
        let message = without_keys(message, &self.hidden);
        let row = |r: &Row| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?));
        let sql = "SELECT id, data FROM events WHERE session = ?1 AND agent = ?2 AND kind = 'message' ORDER BY id DESC";
        let mut q = t.prepare(sql)?;
        let is_it = |e: &rusqlite::Result<(i64, String)>| {
            e.as_ref().map_or(true, |(_, data)| without_keys(data, &self.hidden) == message)
        };
        let Some((at, _)) = q.query_map(params![self.session, self.agent], row)?.find(is_it).transpose()? else { return Ok(()) };
        let change = "UPDATE events SET data = ?2 WHERE id = ?1";
        t.execute(change, params![at, json(&Message::User(String::new()))])?;
        t.execute("DELETE FROM words WHERE rowid = ?1", [at])?;
        let sql = "SELECT id, data FROM events WHERE session = ?1 AND agent = ?2 AND kind = 'fresh' AND id > ?3";
        let later: Vec<_> = t.prepare(sql)?.query_map(params![self.session, self.agent, at], row)?.collect::<Result<_, _>>()?;
        for (id, data) in later {
            if let Some(without) = emptied(&data, &message, &self.hidden) {
                t.execute(change, params![id, without])?;
            }
        }
        // The list showed this one if no other message of the user is left.
        let sql = "UPDATE sessions SET first = NULL WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM events e JOIN words w
                   ON w.rowid = e.id WHERE e.session = ?1 AND e.agent = '' AND e.kind = 'message' AND e.data LIKE '{\"User\":%')";
        t.execute(sql, [&self.session])?;
        Ok(())
    }

    /// Saves all of this in one step, or nothing. States that did not change are not written again. Once the main agent is
    /// gone, a sub-agent saves nothing, and that is no failure.
    ///
    /// Many write at the same time: each agent, and each plugin that keeps something. So the states are only collected
    /// once it is this one's turn, else an older one could be written over a newer one. Locks are taken in this order:
    /// `saved`; then, to collect, the locks of what is collected, one at a time; then `open.new`; then the database.
    /// So nothing may be locked by whoever calls this.
    pub fn write(&self, lines: &[Line], states: impl FnOnce(&Saved) -> States) -> Result<(), String> {
        let Some(open) = self.open.upgrade() else { return Ok(()) };
        let mut saved = self.saved();
        let states = states(&saved);
        let states: Vec<_> = states.into_iter().map(|(k, t)| (k, without_keys(&t, &self.hidden))).collect();
        let states: Vec<_> = states.into_iter().filter(|(k, t)| saved.get(k) != Some(t)).collect();
        if lines.is_empty() && states.is_empty() {
            return Ok(());
        }
        let now = millis(SystemTime::now());
        let mut new = open.new.lock().unwrap_or_else(PoisonError::into_inner);
        // A session begins with its first message.
        if new.is_some() && lines.is_empty() {
            return Ok(());
        }
        let write = |t: &Transaction| {
            if let Some(n) = &*new {
                let sql = "INSERT INTO sessions(id, agent, project, created, updated) VALUES(?1, ?2, ?3, ?4, ?4)";
                t.execute(sql, params![self.session, n.agent, n.project, now])?;
            }
            let mut add = t.prepare_cached("INSERT INTO events(session, agent, at, kind, data) VALUES(?1, ?2, ?3, ?4, ?5)")?;
            let mut index = t.prepare_cached("INSERT INTO words(rowid, text) VALUES(?1, ?2)")?;
            let mut first = None;
            for l in lines {
                if l.kind == "forget" {
                    self.forget(t, &l.data)?;
                    continue;
                }
                add.execute(params![self.session, self.agent, now, l.kind, without_keys(&l.data, &self.hidden)])?;
                if let Some(w) = &l.words {
                    let w = hide(w.clone(), &self.hidden);
                    index.execute(params![t.last_insert_rowid(), w])?;
                    first = first.or_else(|| l.by_user.then(|| cut(w.trim(), FIRST).to_string()));
                }
            }
            for (k, text) in &states {
                let sql = "INSERT INTO state VALUES(?1, ?2, ?3) ON CONFLICT DO UPDATE SET data = excluded.data";
                t.prepare_cached(sql)?.execute(params![self.session, k, text])?;
            }
            let main = self.is_main();
            let count = lines.iter().filter(|l| main && l.kind == "message").count() as i64;
            let sql = "UPDATE sessions SET updated = ?2, messages = messages + ?3, first = coalesce(first, ?4) WHERE id = ?1";
            match t.prepare_cached(sql)?.execute(params![self.session, now, count, first.filter(|_| main)])? {
                // Deleted by another program meanwhile, against the lock. An error undoes all of this.
                0 => Err(rusqlite::Error::QueryReturnedNoRows),
                _ => Ok(()),
            }
        };
        match self.store.write(write) {
            Err(rusqlite::Error::QueryReturnedNoRows) => Err("The session is no longer in the store.".into()),
            Ok(()) => {
                *new = None;
                saved.extend(states);
                if lines.iter().any(|l| l.kind == "forget") {
                    self.store.empty_journal();
                }
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_store_opens_while_another_holds_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("s");
        std::fs::create_dir(&folder).unwrap();
        // Not in WAL mode yet, and held as by another that opens it at this moment.
        let other = Connection::open(folder.join("sessions.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE; CREATE TABLE t(x)").unwrap();
        let done = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            other.execute_batch("ROLLBACK").unwrap();
        });
        Store::open(&folder).unwrap();
        done.join().unwrap();
    }

    /// Made up, and put together here so that no search for keys finds one in this file.
    fn made_up() -> String {
        format!("ghp_{}", "a1B2".repeat(9))
    }

    #[test]
    fn a_message_with_a_key_that_nobody_knows_is_taken_back_from_a_summary_too() {
        let message = Message::User(format!("walnut {}", made_up()));
        let mut unsaved = vec![Line::message(&message), Line { kind: "fresh", data: json(&[&message]), words: None, by_user: false }];
        forget(&mut unsaved, &message);
        assert!(unsaved.iter().all(|l| !l.data.contains("walnut")), "{:?}", unsaved.iter().map(|l| &l.data).collect::<Vec<_>>());
    }

    #[test]
    fn only_the_data_of_a_real_picture_is_saved_unseen() {
        let hidden = Hidden::default();
        hidden.add("K", "zebra-stripes-77");
        for data in ["zebra-stripes-77".to_string(), made_up()] {
            for media in ["x", "image/png"] {
                let clean = without_keys(&serde_json::json!({"media": media, "data": data}).to_string(), &hidden);
                assert!(clean.contains("[hidden"), "{media}: {clean}");
            }
        }
    }

    fn count(store: &Store, sql: &str) -> i64 {
        store.db().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn nothing_is_kept_of_a_step_of_a_session_that_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("s")).unwrap();
        let saver = store.begin(dir.path(), None, Hidden::default()).unwrap();
        let line = |t: &str| Line::message(&Message::User(t.into()));
        saver.write(&[line("one")], |_| vec![]).unwrap();
        // As another program would that does not heed the lock.
        store.db().execute_batch("DELETE FROM words; DELETE FROM events; DELETE FROM sessions").unwrap();
        assert!(saver.write(&[line("two")], |_| vec![("k".into(), "1".into())]).is_err());
        for table in ["events", "words", "state"] {
            assert_eq!(count(&store, &format!("SELECT count(*) FROM {table}")), 0, "{table}");
        }
    }

    #[test]
    fn a_session_is_looked_up_only_once_no_one_else_can_delete_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("s")).unwrap();
        let saver = store.begin(dir.path(), None, Hidden::default()).unwrap();
        saver.write(&[Line::message(&Message::User("one".into()))], |_| vec![]).unwrap();
        let id = saver.session().to_string();
        // Held, so whatever is not in the store just now is not looked at.
        store.db().execute_batch("DELETE FROM sessions").unwrap();
        let e = store.resume(&id, Hidden::default()).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::WouldBlock, "{e}");
        drop(saver);
        // No file stays for an id that there is no session of, and none is made outside of its folder.
        for unknown in [id.as_str(), "nope", "../sessions.db"] {
            let e = store.resume(unknown, Hidden::default()).err().unwrap();
            assert_eq!(e.kind(), io::ErrorKind::NotFound, "{e}");
        }
        assert_eq!(std::fs::read_dir(store.folder().join("open")).unwrap().count(), 0);
        assert!(store.folder().join("sessions.db").is_file());
    }

    #[test]
    fn a_sub_agent_does_not_hold_the_session_open_nor_write_once_it_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("s")).unwrap();
        let saver = store.begin(dir.path(), None, Hidden::default()).unwrap();
        let line = |t: &str| Line::message(&Message::User(t.into()));
        saver.write(&[line("one")], |_| vec![]).unwrap();
        let (sub, id) = (saver.sub_agent("bob"), saver.session().to_string());
        sub.write(&[line("two")], |_| vec![]).unwrap();
        drop(saver);
        store.delete(&id).unwrap();
        // Neither saved nor reported, since there is nothing to save it in.
        assert_eq!(sub.write(&[line("three")], |_| vec![("k".into(), "1".into())]), Ok(()));
        for table in ["events", "state"] {
            assert_eq!(count(&store, &format!("SELECT count(*) FROM {table}")), 0, "{table}");
        }
    }

    #[test]
    fn the_list_stays_quick_with_ten_thousand_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("s")).unwrap();
        let text = "x".repeat(500);
        let fill = |t: &Transaction| {
            for i in 0..10_000 {
                let sql = "INSERT INTO sessions VALUES(?1, NULL, NULL, '/p', NULL, ?2, ?2, 0, 3, 'first')";
                t.prepare_cached(sql)?.execute(params![format!("s{i:05}"), i])?;
                for _ in 0..3 {
                    let sql = "INSERT INTO events(session, agent, at, kind, data) VALUES(?1, '', 0, 'message', ?2)";
                    t.prepare_cached(sql)?.execute(params![format!("s{i:05}"), json(&Message::User(text.clone()))])?;
                }
            }
            Ok(())
        };
        store.write(fill).unwrap();
        let start = std::time::Instant::now();
        let page = store.list(&Which { most: 50, skip: 100, ..Which::default() }).unwrap();
        assert_eq!((page.len(), page[0].id.as_str()), (50, "s09899"));
        assert_eq!(store.list(&Which::default()).unwrap().len(), 10_000);
        let (_, old) = store.resume("s05000", Hidden::default()).unwrap();
        assert_eq!(old.messages.len(), 3);
        assert!(start.elapsed() < Duration::from_millis(500), "{:?}", start.elapsed());
    }
}
