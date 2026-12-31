//! Where recorded requests are kept: in the database, with long bodies as files beside it. It deletes what is too old, unless that is
//! evidence for a goal.
//!
//! - A file is written before the row that names it, and deleted after it. So a program that ends in between leaves at most a file that
//!   no row names, and the next look finds that by its name.
//! - Nothing is written that was not [cleaned](crate::clean) before. The hashes are of the cleaned text too, since one of the raw text
//!   would let somebody try short passwords.

use crate::clean::{Body, Clean, Side};
use crate::proxy::Outcome;
use misan_harness::wire::MOST;
use misan_database::{random, Database, Error, Row, Work};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What the user can set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// How long a request is kept that is no evidence. Default: 7 days.
    pub keep: Duration,
    /// A body with more bytes becomes a file. Default: 64 KB.
    pub in_table: usize,
    /// Of a body with more bytes, only the size is kept. More than 10 MB are never kept. Default: 10 MB.
    pub most: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { keep: Duration::from_secs(7 * 24 * 60 * 60), in_table: 64 << 10, most: MOST }
    }
}

const HOUR: Duration = Duration::from_secs(60 * 60);
/// How long the claim to delete holds without a word. It is renewed after each piece of the work.
const CLAIM: Duration = Duration::from_secs(10 * 60);
/// How many rows go at once, so that others don't wait for long.
const AT_ONCE: i64 = 500;
const TABLE: &str = "traffic";

const STEPS: &[&str] = &["
    CREATE TABLE traffic(
        id TEXT PRIMARY KEY, at BIGINT NOT NULL, until BIGINT NOT NULL, session TEXT,
        by TEXT NOT NULL CHECK (by IN ('model', 'page', 'search', 'service', 'mcp', 'command')),
        method TEXT NOT NULL, address TEXT NOT NULL, status INTEGER, took_ms BIGINT NOT NULL,
        outcome TEXT NOT NULL CHECK (outcome IN ('read', 'unreadable', 'refused', 'answered', 'failed')), why TEXT,
        sent_headers TEXT NOT NULL, sent_size BIGINT NOT NULL, sent_body TEXT, sent_file TEXT, sent_none TEXT,
        got_headers TEXT NOT NULL, got_size BIGINT NOT NULL, got_body TEXT, got_file TEXT, got_none TEXT);
    CREATE INDEX traffic_at ON traffic(at);
    CREATE INDEX traffic_until ON traffic(until);
    -- Files lie in a folder of this name, so that those of another database in the same place are left alone.
    CREATE TABLE traffic_files(folder TEXT PRIMARY KEY);
    INSERT INTO traffic_files VALUES(replace(gen_random_uuid()::text, '-', ''));
    CREATE INDEX traffic_session ON traffic(session, at);
    -- Without a cascade, so that the database itself refuses to delete evidence.
    CREATE TABLE traffic_evidence(
        id TEXT NOT NULL REFERENCES traffic(id), goal TEXT NOT NULL, sha256 TEXT NOT NULL, at BIGINT NOT NULL, PRIMARY KEY (id, goal));
    CREATE INDEX traffic_evidence_goal ON traffic_evidence(goal);
"];

const COLUMNS: &str = "id, at, session, by, method, address, status, took_ms, outcome, why, sent_headers, sent_size, sent_body, sent_file, \
                       sent_none, got_headers, got_size, got_body, got_file, got_none";

/// Who made a request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum By {
    Model,
    /// WebFetch.
    Page,
    Search,
    /// A web service that the user set up.
    Service,
    /// A call to an MCP server.
    Mcp,
    Command,
}

const NAMES: [(By, &str); 6] = [(By::Model, "model"), (By::Page, "page"), (By::Search, "search"), (By::Service, "service"), (By::Mcp, "mcp"), (By::Command, "command")];

impl fmt::Display for By {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(NAMES.iter().find(|(b, _)| b == self).map_or("", |(_, n)| n))
    }
}

/// A recorded request, without secrets.
#[derive(Clone, Debug)]
pub struct Kept {
    pub id: String,
    pub at: SystemTime,
    pub session: Option<String>,
    pub by: By,
    pub status: Option<u16>,
    pub took: Duration,
    pub what: Clean,
}

/// Which requests somebody wants to see. All that is said has to hold.
#[derive(Clone, Debug, Default)]
pub struct Which {
    /// The start of the id of their session.
    pub session: Option<String>,
    /// What they are evidence for.
    pub goal: Option<String>,
    /// The start of the id of one. Only those before it.
    pub before: Option<String>,
}

type Clock = dyn Fn() -> SystemTime + Send + Sync;

/// The recorded requests of a home. Copies share it. While one is there, it deletes what is too old each hour, so open it also in a
/// program that records nothing just now.
///
/// All of its functions wait for the database. Don't call them in async code.
#[derive(Clone)]
pub struct Store(Arc<Inner>);

struct Inner {
    shelf: Shelf,
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Clone)]
struct Shelf {
    db: Database,
    folder: PathBuf,
    /// Of this database.
    bodies: PathBuf,
    limits: Limits,
    clock: Arc<Clock>,
    /// Files that are too old and could not be deleted, and looks that failed in a row.
    stuck: Arc<AtomicU64>,
    failed: Arc<AtomicU64>,
    /// Whether the last look saw requests from the future.
    ahead: Arc<AtomicBool>,
}

/// What was deleted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tidied {
    pub requests: u64,
    pub files: u64,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn ms(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn text(e: impl fmt::Display) -> Error {
    Error::Other(e.to_string())
}

pub(crate) fn make(folder: &Path) -> io::Result<()> {
    let mut new = std::fs::DirBuilder::new();
    new.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
    new.create(folder)
}

/// A new file that only this user can open.
pub(crate) fn new_file(path: &Path) -> io::Result<File> {
    let mut new = std::fs::OpenOptions::new();
    new.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
    new.open(path)
}

fn delete(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The time that the name of a file of ours starts with. Nothing for others, which are left alone.
fn written(name: &str) -> Option<i64> {
    let (at, rest) = name.split_once('-')?;
    (rest.ends_with("-sent.txt") || rest.ends_with("-got.txt")).then(|| at.parse().ok())?
}

impl Store {
    /// The folder is for this alone and must not lie in a project.
    pub fn open(db: &Database, folder: &Path) -> io::Result<Store> {
        Store::with(db, folder, Limits::default(), SystemTime::now)
    }

    /// With other limits, and a clock of its own for tests.
    pub fn with(db: &Database, folder: &Path, limits: Limits, clock: impl Fn() -> SystemTime + Send + Sync + 'static) -> io::Result<Store> {
        db.migrate(TABLE, STEPS)?;
        let folder = std::path::absolute(folder)?;
        make(&folder.join("certificates"))?;
        let folder = folder.canonicalize()?;
        let own: String = db.look(|w| w.rows("SELECT folder FROM traffic_files", &[]))?.first().map(|r| r.get(0)).ok_or(io::ErrorKind::NotFound)?;
        let bodies = folder.join("bodies").join(own);
        make(&bodies)?;
        let shelf = Shelf { db: db.clone(), folder, bodies, limits, clock: Arc::new(clock), stuck: Arc::default(), failed: Arc::default(), ahead: Arc::default() };
        // What fails now is tried again, and told by `trouble`.
        let _ = shelf.tidy();
        let (stop, stopped) = channel::<()>();
        let theirs = shelf.clone();
        let work = move || {
            while stopped.recv_timeout(HOUR) == Err(RecvTimeoutError::Timeout) {
                let _ = theirs.tidy();
            }
        };
        let thread = std::thread::Builder::new().name("traffic".into()).spawn(work)?;
        Ok(Store(Arc::new(Inner { shelf, stop: Some(stop), thread: Some(thread) })))
    }

    pub fn folder(&self) -> &Path {
        &self.0.shelf.folder
    }

    /// Where long bodies lie.
    pub fn bodies(&self) -> &Path {
        &self.0.shelf.bodies
    }

    /// Where our own database server lies.
    pub fn server(&self) -> Option<&Path> {
        self.0.shelf.db.folder()
    }

    pub fn limits(&self) -> Limits {
        self.0.shelf.limits
    }

    /// Saves a request under a new id.
    pub(crate) fn add(&self, kept: &Kept) -> Result<(), Error> {
        self.0.shelf.add(kept)
    }

    /// Deletes what is too old now. Nothing if another program is just at it.
    pub fn tidy(&self) -> Result<Option<Tidied>, Error> {
        self.0.shelf.tidy()
    }

    /// What is still there though its time is over, for the user.
    pub fn trouble(&self) -> Option<String> {
        let s = &self.0.shelf;
        let (stuck, failed) = (s.stuck.load(Ordering::Relaxed), s.failed.load(Ordering::Relaxed));
        let mut all = vec![];
        if failed > 0 {
            all.push(format!("Old recorded requests could not be deleted, {failed} times in a row. It is tried again each hour."));
        }
        if stuck > 0 {
            all.push(format!("Files of recorded requests whose time is over could not be deleted: {stuck}. They are in {}.", s.folder.display()));
        }
        (!all.is_empty()).then(|| all.join(" "))
    }

    /// The newest requests, of one session or of all.
    pub fn newest(&self, session: Option<&str>, most: u32) -> Result<Vec<Kept>, Error> {
        self.newest_of("$1::text IS NULL OR session = $1", session, most)
    }

    /// The newest of those that are meant.
    pub fn list(&self, which: &Which, most: u32) -> Result<Vec<Kept>, Error> {
        let before = which.before.as_deref().map(|b| self.find(b)).transpose()?.map(|k| (ms(k.at), k.id));
        let (at, id) = before.unzip();
        let sql = format!(
            "SELECT {COLUMNS} FROM traffic WHERE ($1::text IS NULL OR starts_with(session, $1))
             AND ($2::text IS NULL OR id IN (SELECT id FROM traffic_evidence WHERE goal = $2))
             AND ($3::bigint IS NULL OR at < $3 OR (at = $3 AND id > $4)) ORDER BY at DESC, id LIMIT $5"
        );
        let rows = self.0.shelf.db.look(|w| w.rows(&sql, &[&which.session, &which.goal, &at, &id, &i64::from(most)]))?;
        rows.iter().map(|r| self.0.shelf.read(r, false)).collect()
    }

    /// Those of a session that can show something. Of a request to a model there are only figures, and an agent makes one with each step.
    pub(crate) fn newest_shown(&self, session: &str, most: u32) -> Result<Vec<Kept>, Error> {
        self.newest_of("session = $1 AND by <> 'model'", Some(session), most)
    }

    fn newest_of(&self, which: &str, session: Option<&str>, most: u32) -> Result<Vec<Kept>, Error> {
        let sql = format!("SELECT {COLUMNS} FROM traffic WHERE {which} ORDER BY at DESC, id LIMIT $2");
        let rows = self.0.shelf.db.look(|w| w.rows(&sql, &[&session, &i64::from(most)]))?;
        rows.iter().map(|r| self.0.shelf.read(r, false)).collect()
    }

    /// One request, or nothing if there is none of this id any more.
    pub fn get(&self, id: &str) -> Result<Option<Kept>, Error> {
        let row = self.0.shelf.db.look(|w| w.rows(&format!("SELECT {COLUMNS} FROM traffic WHERE id = $1"), &[&id]))?.pop();
        row.map(|r| self.0.shelf.read(&r, false)).transpose()
    }

    /// The one whose id begins like this.
    pub fn find(&self, start: &str) -> Result<Kept, Error> {
        if start.is_empty() || !start.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(text(format!("{start:?} is no id of a request.")));
        }
        let sql = format!("SELECT {COLUMNS} FROM traffic WHERE starts_with(id, lower($1)) LIMIT 2");
        match &self.0.shelf.db.look(|w| w.rows(&sql, &[&start]))?[..] {
            [one] => self.0.shelf.read(one, false),
            [] => Err(text(format!("There is no recorded request {start}, or no more."))),
            _ => Err(text(format!("Several requests begin with {start}. Give more of the id."))),
        }
    }

    /// Keeps a request as evidence for a goal, until that is [let go](Self::release). Gives the SHA-256 of all that is known of it.
    /// Doing it twice changes nothing.
    pub fn keep(&self, id: &str, goal: &str) -> Result<String, Error> {
        let (shelf, at) = (&self.0.shelf, ms((self.0.shelf.clock)()));
        shelf.db.work(|w: &mut Work| {
            // Whoever deletes it just now is done first, or waits for this.
            let row = w.rows(&format!("SELECT {COLUMNS} FROM traffic WHERE id = $1 FOR UPDATE"), &[&id])?.pop();
            let row = row.ok_or_else(|| text(format!("There is no recorded request {id}, or no more.")))?;
            let sum = sum(&shelf.read(&row, true)?);
            let others = w.rows("SELECT 1 FROM traffic_evidence WHERE id = $1 AND sha256 <> $2", &[&id, &sum])?;
            if !others.is_empty() {
                return Err(changed(id));
            }
            w.run("INSERT INTO traffic_evidence VALUES($1, $2, $3, $4) ON CONFLICT DO NOTHING", &[&id, &goal, &sum, &at])?;
            Ok(sum)
        })
    }

    /// Reads evidence back. It fails if anything of it was changed since.
    pub fn evidence(&self, id: &str, goal: &str) -> Result<Kept, Error> {
        let sql = "SELECT sha256 FROM traffic_evidence WHERE id = $1 AND goal = $2";
        let sql_kept = format!("SELECT {COLUMNS} FROM traffic WHERE id = $1");
        let (sums, rows) = self.0.shelf.db.look(|w| Ok::<_, Error>((w.rows(sql, &[&id, &goal])?, w.rows(&sql_kept, &[&id])?)))?;
        let (Some(kept_sum), Some(row)) = (sums.first(), rows.first()) else {
            return Err(text(format!("The request {id} is no evidence for this goal.")));
        };
        let kept = self.0.shelf.read(row, true).map_err(|e| text(format!("{} {e}", changed(id))))?;
        if sum(&kept) == kept_sum.get::<_, String>(0) { Ok(kept) } else { Err(changed(id)) }
    }

    /// The ids of the requests that are evidence for a goal, with their SHA-256.
    pub fn of_goal(&self, goal: &str) -> Result<Vec<(String, String)>, Error> {
        let rows = self.0.shelf.db.look(|w| w.rows("SELECT id, sha256 FROM traffic_evidence WHERE goal = $1 ORDER BY at, id", &[&goal]))?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// Lets go of all evidence for a goal, such as when that is deleted. The requests then go when their time is over, unless another
    /// goal needs them. Gives how many it were.
    pub fn release(&self, goal: &str) -> Result<u64, Error> {
        self.0.shelf.db.work(|w| w.run("DELETE FROM traffic_evidence WHERE goal = $1", &[&goal]))
    }
}

fn changed(id: &str) -> Error {
    text(format!("The recorded request {id} was changed since it became evidence, so it proves nothing any more."))
}

/// The hash of all that is known of a request. How it is put together never changes, or older evidence would count as changed.
pub(crate) fn sum(k: &Kept) -> String {
    let (outcome, why) = outcome(&k.what.outcome);
    let side = |s: &Side| match &s.body {
        Body::Text(t) => json!([s.headers, s.size, t, null]),
        Body::Not(why) => json!([s.headers, s.size, null, why]),
    };
    let all = json!([
        k.id, ms(k.at), k.session, k.by.to_string(), k.what.method, k.what.address, k.status, k.took.as_millis() as u64, outcome, why,
        side(&k.what.sent), side(&k.what.got)
    ]);
    Sha256::digest(all.to_string()).iter().map(|b| format!("{b:02x}")).collect()
}

fn outcome(o: &Outcome) -> (&'static str, Option<&str>) {
    match o {
        Outcome::Read => ("read", None),
        Outcome::Answered => ("answered", None),
        Outcome::Unreadable(why) => ("unreadable", Some(why)),
        Outcome::Refused(why) => ("refused", Some(why)),
        Outcome::Failed(why) => ("failed", Some(why)),
    }
}

impl Shelf {
    fn add(&self, k: &Kept) -> Result<(), Error> {
        let now = ms((self.clock)());
        let mut files = vec![];
        let done = self.add_with(k, now, &mut files);
        // If the line broke, it can be saved all the same. Then the next look at the files decides.
        if done.as_ref().is_err_and(|e| !matches!(e, Error::Away(_))) {
            files.iter().for_each(|f| drop(delete(f)));
        }
        done
    }

    fn add_with(&self, k: &Kept, now: i64, files: &mut Vec<PathBuf>) -> Result<(), Error> {
        // The database takes no such sign, and it is in no text.
        let plain = |t: &str| t.replace('\0', "\u{fffd}");
        let mut side = |s: &Side, name: &str| -> Result<_, Error> {
            let headers = plain(&json!(s.headers).to_string());
            let (body, file, none) = match &s.body {
                Body::Text(t) if t.len() > self.limits.in_table => {
                    let file = format!("{now}-{}-{name}.txt", k.id);
                    files.push(self.bodies.join(&file));
                    let mut f = new_file(&self.bodies.join(&file)).map_err(text)?;
                    // Written through, so that no row names a file that a power cut took.
                    f.write_all(t.as_bytes()).and_then(|()| f.sync_all()).map_err(text)?;
                    (None, Some(file), None)
                }
                Body::Text(t) => (Some(plain(t)), None, None),
                Body::Not(why) => (None, None, Some(why.to_string())),
            };
            Ok((headers, i64::try_from(s.size).unwrap_or(i64::MAX), body, file, none))
        };
        let (sent, got) = (side(&k.what.sent, "sent")?, side(&k.what.got, "got")?);
        let (outcome, why) = outcome(&k.what.outcome);
        let (method, address, why) = (plain(&k.what.method), plain(&k.what.address), why.map(plain));
        let took = i64::try_from(k.took.as_millis()).unwrap_or(i64::MAX);
        let sql = format!(
            "INSERT INTO traffic({COLUMNS}, until) VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21) \
             ON CONFLICT DO NOTHING"
        );
        self.db.work(|w| {
            let (by, status) = (k.by.to_string(), k.status.map(i32::from));
            // With the request itself, since another program can have another time set.
            let until = ms(k.at).saturating_add(i64::try_from(self.limits.keep.as_millis()).unwrap_or(i64::MAX));
            w.run(&sql, &[
                &k.id, &ms(k.at), &k.session, &by, &method, &address, &status, &took, &outcome, &why, &sent.0, &sent.1, &sent.2, &sent.3, &sent.4,
                &got.0, &got.1, &got.2, &got.3, &got.4, &until,
            ])
        })?;
        Ok(())
    }

    /// With `whole`, a body that is missing is an error. Else it only says so in its place.
    fn read(&self, r: &Row, whole: bool) -> Result<Kept, Error> {
        let side = |from: usize| -> Result<Side, Error> {
            let headers = serde_json::from_str(r.get(from)).map_err(text)?;
            let (body, file): (Option<String>, Option<String>) = (r.get(from + 2), r.get(from + 3));
            let body = match (body, file) {
                (Some(t), _) => Body::Text(t),
                (None, Some(file)) => {
                    let t = std::fs::read_to_string(self.bodies.join(&file));
                    match t {
                        Ok(t) => Body::Text(t),
                        Err(_) if !whole => Body::Not("The file with it can't be read any more."),
                        Err(e) => return Err(text(format!("The file {file} with a part of it can't be read: {e}."))),
                    }
                }
                (None, None) => Body::Not(crate::clean::reason(r.get::<_, Option<&str>>(from + 4).unwrap_or_default())),
            };
            Ok(Side { headers, body, size: r.get::<_, i64>(from + 1) as u64 })
        };
        let why = || r.get::<_, Option<String>>(9).unwrap_or_default();
        let outcome = match r.get(8) {
            "read" => Outcome::Read,
            "answered" => Outcome::Answered,
            "unreadable" => Outcome::Unreadable(why()),
            "refused" => Outcome::Refused(why()),
            _ => Outcome::Failed(why()),
        };
        let by = NAMES.iter().find(|(_, n)| *n == r.get::<_, &str>(3)).map_or(By::Command, |(b, _)| *b);
        let after = |ms: i64| Duration::from_millis(ms.max(0) as u64);
        let what = Clean { method: r.get(4), address: r.get(5), outcome, sent: side(10)?, got: side(15)? };
        let status = r.get::<_, Option<i32>>(6).and_then(|s| s.try_into().ok());
        Ok(Kept { id: r.get(0), at: UNIX_EPOCH + after(r.get(1)), session: r.get(2), by, status, took: after(r.get(7)), what })
    }

    fn tidy(&self) -> Result<Option<Tidied>, Error> {
        let Some(claim) = self.db.claim("traffic", CLAIM)? else { return Ok(None) };
        let done = self.tidy_with(|| claim.renew(CLAIM));
        match &done {
            Ok(_) => self.failed.store(0, Ordering::Relaxed),
            Err(_) => drop(self.failed.fetch_add(1, Ordering::Relaxed)),
        }
        done.map(Some)
    }

    /// `goes_on` says after each piece whether this program still has the claim.
    fn tidy_with(&self, goes_on: impl Fn() -> Result<bool, Error>) -> Result<Tidied, Error> {
        let (now, keep) = (ms((self.clock)()), i64::try_from(self.limits.keep.as_millis()).unwrap_or(i64::MAX));
        let mut done = Tidied::default();
        // Also what a clock that was wrong put into the future, which else would stay for years. But perhaps the clock is wrong now, so
        // only if it still says so at the next look.
        let soonest = now.saturating_add(keep);
        let is_ahead = !self.db.look(|w| w.rows("SELECT 1 FROM traffic WHERE at > $1 LIMIT 1", &[&soonest]))?.is_empty();
        let newest = if self.ahead.swap(is_ahead, Ordering::Relaxed) { soonest } else { i64::MAX };
        let old = "SELECT id FROM traffic t WHERE (until < $1 OR at > $2) AND NOT EXISTS (SELECT 1 FROM traffic_evidence e WHERE e.id = t.id)
                   ORDER BY until LIMIT $3 FOR UPDATE SKIP LOCKED";
        // Looks again, since one of them can have become evidence before it was locked here.
        let gone = "DELETE FROM traffic t WHERE id = ANY($1) AND NOT EXISTS (SELECT 1 FROM traffic_evidence e WHERE e.id = t.id)";
        loop {
            let (found, deleted) = self.db.work(|w| {
                let ids: Vec<String> = w.rows(old, &[&now, &newest, &AT_ONCE])?.iter().map(|r| r.get(0)).collect();
                if ids.is_empty() {
                    return Ok::<_, Error>((0, 0));
                }
                let deleted = w.run(gone, &[&ids])?;
                w.deleted_from(&[TABLE])?;
                Ok((ids.len(), deleted))
            })?;
            done.requests += deleted;
            if found == 0 {
                break;
            }
            if !goes_on()? {
                return Ok(done);
            }
        }
        if done.requests > 0 {
            self.db.clean_up(Duration::ZERO);
        }
        done.files = self.tidy_files(now)?;
        Ok(done)
    }

    /// Deletes the files that no row names. One that is just being written has no row yet.
    fn tidy_files(&self, now: i64) -> Result<u64, Error> {
        let (mut done, mut stuck) = (0, 0);
        let is_old = |at: i64| now.abs_diff(at) > HOUR.as_millis() as u64;
        let certificates = self.folder.join("certificates");
        let names = |folder: &Path| -> Result<Vec<String>, Error> {
            let all = std::fs::read_dir(folder).map_err(text)?;
            Ok(all.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect())
        };
        let mut gone = |path: &Path| match delete(path) {
            Ok(()) => done += 1,
            Err(_) => stuck += 1,
        };
        let old: Vec<_> = names(&self.bodies)?.into_iter().filter(|n| written(n).is_some_and(is_old)).collect();
        for some in old.chunks(1000) {
            let sql = "SELECT sent_file FROM traffic WHERE sent_file = ANY($1) UNION ALL SELECT got_file FROM traffic WHERE got_file = ANY($1)";
            let named: Vec<String> = self.db.look(|w| w.rows(sql, &[&some]))?.iter().map(|r| r.get(0)).collect();
            some.iter().filter(|n| !named.contains(n)).for_each(|n| gone(&self.bodies.join(n)));
        }
        // Those of programs that are gone. The others hold a lock on theirs.
        for name in names(&certificates)?.iter().filter(|n| n.ends_with(".pem")) {
            let path = certificates.join(name);
            // The lock is held until it is gone, so that nobody takes it in between.
            if let Some(_ours) = File::open(&path).ok().filter(|f| f.try_lock().is_ok()) {
                gone(&path);
            }
        }
        self.stuck.store(stuck, Ordering::Relaxed);
        Ok(done)
    }
}

/// A file for programs with the authorities that they should trust. It is deleted with this, or once the program is gone.
pub(crate) struct Trusted {
    pub path: PathBuf,
    /// Its lock says that the program still runs. Others can read it all the same.
    file: Option<File>,
}

impl Trusted {
    pub fn new(store: &Store, authorities: &str) -> io::Result<Trusted> {
        let path = store.folder().join("certificates").join(format!("{}.pem", random()));
        // Goes again if one of these steps fails.
        let mut new = Trusted { file: Some(new_file(&path)?), path };
        if let Some(file) = &mut new.file {
            // Before anything is in it. In between, another program can take it for left over.
            file.lock()?;
            file.write_all(authorities.as_bytes())?;
            // Others are to read it now. On Windows, whoever has a shared lock can't write, and the first one has to end before it.
            file.unlock()?;
            file.lock_shared()?;
        }
        if !new.path.exists() {
            return Err(io::Error::other("The file with the certificates was deleted while it was written. Try again."));
        }
        Ok(new)
    }
}

impl Drop for Trusted {
    fn drop(&mut self) {
        // On Windows, an open file stays.
        self.file.take();
        let _ = delete(&self.path);
    }
}

/// The id for a new request.
pub(crate) fn new_id() -> String {
    format!("{}{}", random(), random())
}
