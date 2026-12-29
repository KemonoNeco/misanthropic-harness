//! PostgreSQL for the harness. It runs a private server that needs no installation, or uses one that the user names.
//!
//! What it takes care of, so that no crate that keeps something has to:
//! - **The line.** One that broke off is made again at the next use, and a server of our own that is gone is started again.
//! - **Tables** change in numbered steps, by one program at a time ([`Database::migrate`]).
//! - **Locks** last as long as the program ([`Database::hold`]), and **claims** as long as they are renewed
//!   ([`Database::claim`]), so the work of a crashed program becomes free again.
//! - **Shared texts** are changed by several programs, one at a time and each change once ([`Database::shared`]).
//! - **Wake-ups** tell other programs that something changed ([`Work::wake`], [`Database::listen`]).
//! - **Deleted text** is taken out of the files too ([`Work::deleted_from`]).
//!
//! It knows nothing of the rest of the harness. All tables lie in a schema of their own.

mod files;
mod link;
mod server;
mod shared;
mod started;
#[cfg(feature = "testing")]
pub mod testing;

pub use server::Server;
pub use shared::Shared;
pub use tokio_postgres::types::ToSql;
pub use tokio_postgres::Row;

use link::{text, wait, Fault};
use std::collections::HashMap;
use std::fmt::Display;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio_postgres::config::Host;
use tokio_postgres::error::SqlState;
use tokio_postgres::{CancelToken, Client, Config, IsolationLevel, Notification, Statement, Transaction};

const SCHEMA: &str = "misan";
/// The server gives up on a statement after this time, and we a little later, since a line can be dead without a word.
const ANSWER: Duration = Duration::from_secs(60);
const MOST: Duration = Duration::from_secs(75);
/// How long to wait for a server that starts or stops just now, and for a lock of our own old line to be freed.
const RETURN: Duration = Duration::from_secs(10);
/// How long whoever is done with a lock waits until it is given back. After that, it is given back beside them.
const GIVES_BACK: Duration = Duration::from_secs(2);
/// How long the end of the program waits for a clean-up.
const ENDS: Duration = Duration::from_secs(5);
/// How long a clean-up waits for others to end what they do.
const PATIENCE: Duration = Duration::from_secs(3600);
/// Any numbers that nothing else locks.
const CHANGES: i64 = 0x6d69_7361_6e01;
const CLEANS: i64 = 0x6d69_7361_6e02;

const OWN: &[&str] = &["
    CREATE TABLE holders(name TEXT PRIMARY KEY, holder TEXT NOT NULL);
    CREATE TABLE claims(name TEXT PRIMARY KEY, holder TEXT NOT NULL, until TIMESTAMPTZ NOT NULL);
    CREATE TABLE deletions(of TEXT PRIMARY KEY, at XID8 NOT NULL);
"];

/// Why something didn't work.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// There is no line to the database. What was under way is undone, or was saved and couldn't say so any more.
    Away(String),
    /// Another program took over what this one held.
    Taken(String),
    /// Somebody else has what this needs, such as a table that is just being written anew. Nothing was done, and later it can work.
    Busy(String),
    /// The database said no.
    Refused(String),
    Other(String),
}

impl Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Away(why) => write!(f, "The database can't be reached: {why}"),
            Error::Taken(what) => write!(f, "Another program took over {what}."),
            Error::Busy(why) => write!(f, "The database is busy: {why}"),
            Error::Refused(why) => write!(f, "The database: {why}"),
            Error::Other(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for std::io::Error {
    fn from(e: Error) -> Self {
        let kind = match e {
            Error::Away(_) => std::io::ErrorKind::NotConnected,
            Error::Busy(_) => std::io::ErrorKind::ResourceBusy,
            _ => std::io::ErrorKind::Other,
        };
        std::io::Error::new(kind, e)
    }
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits for this lock at most until then.
pub fn lock_until<T>(m: &Mutex<T>, until: Instant) -> Option<MutexGuard<'_, T>> {
    loop {
        match m.try_lock() {
            Ok(is) => return Some(is),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() >= until => return None,
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(2)),
        }
    }
}

/// How long an answer may take, for whoever can only wait until then, or for as long as it needs.
fn left(until: Option<Instant>) -> Duration {
    until.map_or(MOST, |u| u.saturating_duration_since(Instant::now()).min(MOST))
}

/// For names that nobody else has.
pub fn random() -> String {
    getrandom::u64().map(|n| format!("{n:016x}")).unwrap_or_else(|_| format!("{:?}", Instant::now()))
}

/// Where a database is. Copies share the server, which runs as long as one of them is there.
#[derive(Clone)]
pub struct Place {
    server: Option<Arc<Server>>,
    /// Of a server that the user named.
    named: Option<Config>,
    database: String,
}

impl Place {
    /// The database of our own server.
    pub fn own(server: Arc<Server>) -> Place {
        Place { server: Some(server), named: None, database: "postgres".into() }
    }

    /// One on a server that the user runs, such as `postgresql://me:password@localhost:5432/misan`. For now only on this
    /// computer, since the line isn't encrypted.
    pub fn named(address: &str) -> Result<Place, Error> {
        // The error of the library can hold a part of the address, and so of the password.
        let config: Config = address.parse().map_err(|_| Error::Other("The address of the database can't be read.".into()))?;
        let here = |h: &Host| match h {
            Host::Tcp(name) => name == "localhost" || name.parse().is_ok_and(|a: std::net::IpAddr| a.is_loopback()),
            #[allow(unreachable_patterns)]
            _ => true,
        };
        if !config.get_hosts().iter().all(here) || !config.get_hostaddrs().iter().all(|a| a.is_loopback()) {
            return Err(Error::Other("The database has to be on this computer, since the line to it isn't encrypted.".into()));
        }
        let database = config.get_dbname().or(config.get_user()).unwrap_or("postgres").into();
        Ok(Place { server: None, named: Some(config), database })
    }

    /// The folder of our own server. Whoever can read it has all that is saved there.
    pub fn folder(&self) -> Option<&Path> {
        self.server.as_ref().map(|s| s.folder())
    }

    fn config(&self, name: &str, limits: &str) -> Config {
        let mut c = match (&self.server, &self.named) {
            (Some(s), _) => s.config(&self.database),
            (_, Some(c)) => c.clone(),
            _ => Config::new(),
        };
        c.dbname(&self.database).application_name(name).options(format!("-c search_path={SCHEMA} {limits}"));
        c.keepalives_idle(Duration::from_secs(30));
        c
    }

    fn connect(&self, name: &str, limits: &str, wakes: Option<std::sync::mpsc::Sender<Notification>>) -> Result<Client, Error> {
        let (start, mut revived) = (Instant::now(), false);
        loop {
            let config = self.config(name, limits);
            let line = match &self.server {
                Some(s) => s.connect(&config, wakes.clone()),
                None => link::connect(&config, false, wakes.clone()),
            };
            match line {
                Ok(c) => return Ok(c),
                Err(Fault::Busy(_)) if start.elapsed() < RETURN => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => match &self.server {
                    Some(s) if !revived => {
                        s.revive().map_err(|e| Error::Away(e.to_string()))?;
                        revived = true;
                    }
                    _ => return Err(Error::Away(e.why())),
                },
            }
        }
    }
}

struct Link {
    client: Client,
    /// Statements that the server has read already.
    known: HashMap<String, Statement>,
}

struct Hold {
    /// Written beside the name, so that nobody else can have held it in the meantime without a trace.
    id: String,
    taken: AtomicBool,
    lost: AtomicBool,
}

struct Inner {
    place: Place,
    /// By this, the server knows our line from those of other programs.
    name: String,
    link: Mutex<Option<Link>>,
    /// Whether there was a line before.
    had: AtomicBool,
    held: Mutex<HashMap<String, Arc<Hold>>>,
    cleaning: Mutex<Vec<Cleaning>>,
    /// A new line that is made for those who can't wait for it, and what came of that.
    mending: Mutex<Option<Mending>>,
}

type Mending = Arc<OnceLock<Result<(), Error>>>;

/// A database in use. Copies share one line.
#[derive(Clone)]
pub struct Database(Arc<Inner>);

/// One step of work: all of it is saved, or nothing. An error in it ends the step, also if the work passes over it.
pub struct Work<'a> {
    t: Transaction<'a>,
    known: &'a mut HashMap<String, Statement>,
    /// The first error, since those after it only say that the step has ended. If the line broke, that.
    wrong: Option<Error>,
    until: Option<Instant>,
}

type Values<'a> = &'a [&'a (dyn ToSql + Sync)];

impl Work<'_> {
    fn answer<T>(&mut self, done: Option<Result<T, tokio_postgres::Error>>) -> Result<T, Error> {
        answered(done).inspect_err(|e| {
            if self.wrong.is_none() || matches!(e, Error::Away(_)) {
                self.wrong = Some(e.clone());
            }
        })
    }

    fn statement(&mut self, sql: &str) -> Result<Statement, Error> {
        if let Some(s) = self.known.get(sql) {
            return Ok(s.clone());
        }
        let read = wait(self.t.prepare(sql), left(self.until));
        let s = self.answer(read)?;
        self.known.insert(sql.into(), s.clone());
        Ok(s)
    }

    /// Changes something, and says how many rows.
    pub fn run(&mut self, sql: &str, values: Values) -> Result<u64, Error> {
        let s = self.statement(sql)?;
        let done = wait(self.t.execute(&s, values), left(self.until));
        self.answer(done)
    }

    pub fn rows(&mut self, sql: &str, values: Values) -> Result<Vec<Row>, Error> {
        let s = self.statement(sql)?;
        let done = wait(self.t.query(&s, values), left(self.until));
        self.answer(done)
    }

    /// Several statements without values.
    pub fn batch(&mut self, sql: &str) -> Result<(), Error> {
        let done = wait(self.t.batch_execute(sql), left(self.until));
        self.answer(done)
    }

    /// Once this work is saved, wakes whoever listens to this name.
    pub fn wake(&mut self, channel: &str, words: &str) -> Result<(), Error> {
        self.run("SELECT pg_notify($1, $2)", &[&channel, &words]).map(|_| ())
    }

    /// Say this with a deletion. Then [`Database::clean_up`] takes the text out of the files of these tables, also after a
    /// crash: PostgreSQL only marks what is deleted.
    pub fn deleted_from(&mut self, tables: &[impl AsRef<str>]) -> Result<(), Error> {
        for table in tables {
            let sql = "INSERT INTO deletions VALUES($1, pg_current_xact_id()) ON CONFLICT (of) DO UPDATE SET at = excluded.at";
            self.run(sql, &[&table.as_ref()])?;
        }
        Ok(())
    }
}

/// Whether this error is of the line, and not of what was asked for. A server that is told to stop says so first (57P01 to
/// 57P03).
fn broke(e: &tokio_postgres::Error) -> bool {
    if let Some(d) = e.as_db_error() {
        // Another program changed the tables, and the statement was read before that. On a new line it is read again.
        if d.routine() == Some("RevalidateCachedQuery") {
            return true;
        }
        return d.code().code().starts_with("57P") || d.code().code().starts_with("08");
    }
    let mut why = std::iter::successors(Some(e as &dyn std::error::Error), |e| e.source());
    e.is_closed() || why.any(|e| e.is::<std::io::Error>())
}

/// What it said when it didn't do something. A statement that waits for several tables, one after the other, can also run out of
/// the time for all of it.
fn no(e: &tokio_postgres::Error) -> Error {
    let late = [&SqlState::LOCK_NOT_AVAILABLE, &SqlState::QUERY_CANCELED];
    if e.code().is_some_and(|c| late.contains(&c)) { Error::Busy(text(e)) } else { Error::Refused(text(e)) }
}

fn answered<T>(done: Option<Result<T, tokio_postgres::Error>>) -> Result<T, Error> {
    match done {
        Some(Ok(v)) => Ok(v),
        Some(Err(e)) if broke(&e) => Err(Error::Away(text(&e))),
        Some(Err(e)) => Err(no(&e)),
        None => Err(Error::Away("it doesn't answer".into())),
    }
}

/// The line broke in the middle of a step.
struct Broke {
    why: String,
    /// The step was to be saved just then, so perhaps it is.
    unheard: bool,
}

impl Database {
    pub fn open(place: Place) -> Result<Database, Error> {
        let db = Database::on(place);
        db.migrate("database", OWN)?;
        // What a program that ended too early didn't get to.
        if db.look(|w| w.rows("SELECT 1 FROM deletions LIMIT 1", &[]))?.pop().is_some() {
            db.clean_up(Duration::ZERO);
        }
        Ok(db)
    }

    /// Where it is.
    pub fn place(&self) -> &Place {
        &self.0.place
    }

    /// Where our own server lies. Whoever can read this folder has all that is saved. Nothing for a server that the user named.
    pub fn folder(&self) -> Option<&Path> {
        self.0.place.folder()
    }

    fn on(place: Place) -> Database {
        let name = format!("misan {}", random());
        let (link, had, held) = (Mutex::new(None), false.into(), Mutex::default());
        Database(Arc::new(Inner { place, name, link, had, held, cleaning: Mutex::default(), mending: Mutex::default() }))
    }

    /// Makes the tables of this part of the harness, or brings them to the last of these steps. A step that was once in use
    /// never changes. One program at a time does this.
    pub fn migrate(&self, part: &str, steps: &[&str]) -> Result<(), Error> {
        self.work(|w| {
            w.run("SELECT pg_advisory_xact_lock($1)", &[&CHANGES])?;
            w.batch(&format!(
                "CREATE SCHEMA IF NOT EXISTS {SCHEMA};
                 CREATE TABLE IF NOT EXISTS {SCHEMA}.versions(part TEXT PRIMARY KEY, version BIGINT NOT NULL)"
            ))?;
            let found = w.rows("SELECT version FROM versions WHERE part = $1", &[&part])?;
            let version = found.first().map_or(0, |r| r.get::<_, i64>(0));
            if version > steps.len() as i64 {
                let why = format!("The database was changed by a later version of this program ({part} {version}).");
                return Err(Error::Other(why));
            }
            for step in &steps[version as usize..] {
                w.batch(step)?;
            }
            let sql = "INSERT INTO versions VALUES($1, $2) ON CONFLICT (part) DO UPDATE SET version = excluded.version";
            w.run(sql, &[&part, &(steps.len() as i64)]).map(|_| ())
        })
    }

    /// Does this in one step. If the line breaks off, it is done again from the start, once. That can also happen after it was
    /// saved, so doing it twice must give the same as doing it once. Only with [`Error::Away`] it can be saved all the same.
    pub fn work<T, E: From<Error> + Display>(&self, work: impl FnMut(&mut Work) -> Result<T, E>) -> Result<T, E> {
        self.both(false, work)
    }

    /// Only reads, and sees everything as it was at one moment.
    pub fn look<T, E: From<Error> + Display>(&self, look: impl FnMut(&mut Work) -> Result<T, E>) -> Result<T, E> {
        self.both(true, look)
    }

    /// The same for whoever can't wait, such as async work: only on the line that is there, once, and at most until then. With
    /// [`Error::Away`], [`Database::work`] can still do it, somewhere where it may take its time.
    pub fn work_until<T, E: From<Error> + Display>(
        &self, until: Instant, mut work: impl FnMut(&mut Work) -> Result<T, E>,
    ) -> Result<T, E> {
        let away = |why: String| E::from(Error::Away(why));
        let mut line = lock_until(&self.0.link, until).ok_or_else(|| away("it doesn't answer".into()))?;
        let done = self.once(&mut line, false, Some(until), &mut work);
        done.unwrap_or_else(|broke| {
            *line = None;
            Err(away(broke.why))
        })
    }

    /// Like [`Database::look`], but gives up with [`Error::Away`] after this time. If the line broke off, a new one is made
    /// meanwhile, and that goes on for whoever comes next.
    pub fn look_within<T, E: From<Error> + Display>(
        &self, most: Duration, mut look: impl FnMut(&mut Work) -> Result<T, E>,
    ) -> Result<T, E> {
        let until = Instant::now() + most;
        let mut once = || {
            let line = lock_until(&self.0.link, until);
            let mut line = line.ok_or_else(|| Broke { why: "it doesn't answer".into(), unheard: false })?;
            self.once(&mut line, true, Some(until), &mut look).inspect_err(|_| *line = None)
        };
        let away = |broke: Broke| Err(Error::Away(broke.why).into());
        match once() {
            Ok(done) => done,
            Err(broke) if Instant::now() >= until => away(broke),
            Err(_) => {
                self.mend(until)?;
                once().unwrap_or_else(away)
            }
        }
    }

    /// Makes a new line in a thread of its own, since that can take as long as the start of a server. Many who wait share one.
    fn mend(&self, until: Instant) -> Result<(), Error> {
        let mending = {
            let mut last = locked(&self.0.mending);
            match last.as_ref().filter(|m| m.get().is_none()) {
                Some(under_way) => under_way.clone(),
                None => {
                    let new = Mending::default();
                    let (db, tell) = (self.clone(), new.clone());
                    let run = move || {
                        let done = db.is_there();
                        // First, so that whoever ends the program then has the last one, and with it stops the server.
                        drop(db);
                        let _ = tell.set(done);
                    };
                    let thread = std::thread::Builder::new().name("mend".into()).spawn(run);
                    thread.map_err(|e| Error::Away(e.to_string()))?;
                    last.insert(new).clone()
                }
            }
        };
        loop {
            match mending.get() {
                Some(done) => return done.clone(),
                None if Instant::now() >= until => return Err(Error::Away("no new line could be made in time".into())),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    fn both<T, E: From<Error> + Display>(
        &self, only_look: bool, mut work: impl FnMut(&mut Work) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut line = locked(&self.0.link);
        let mut once = || self.once(&mut line, only_look, None, &mut work).inspect_err(|_| *line = None);
        let first = match once() {
            Ok(done) => return done,
            Err(broke) => broke,
        };
        let why = match once() {
            Ok(Err(e)) if first.unheard => e.to_string(),
            Ok(done) => return done,
            Err(second) if first.unheard => second.why,
            Err(second) => return Err(Error::Away(second.why).into()),
        };
        Err(Error::Away(format!("{}. Whether this step was saved is not known. It was tried again: {why}", first.why)).into())
    }

    fn once<T, E: From<Error>>(
        &self, line: &mut Option<Link>, only_look: bool, until: Option<Instant>, work: &mut impl FnMut(&mut Work) -> Result<T, E>,
    ) -> Result<Result<T, E>, Broke> {
        // Another line can take long to make, and a server to start.
        if until.is_some() && line.as_ref().is_none_or(|l| l.client.is_closed()) {
            return Err(Broke { why: "the line broke off".into(), unheard: false });
        }
        let link = match self.0.connected(line) {
            Ok(link) => link,
            Err(e) => return Ok(Err(e.into())),
        };
        let level = if only_look { IsolationLevel::RepeatableRead } else { IsolationLevel::ReadCommitted };
        let begun = link.client.build_transaction().isolation_level(level).read_only(only_look).start();
        let t = match answered(wait(begun, left(until))) {
            Ok(t) => t,
            Err(Error::Away(why)) => return Err(Broke { why, unheard: false }),
            Err(e) => return Ok(Err(e.into())),
        };
        let mut w = Work { t, known: &mut link.known, wrong: None, until };
        let v = match (work(&mut w), w.wrong) {
            (_, Some(Error::Away(why))) => return Err(Broke { why, unheard: false }),
            (Err(e), _) => return Ok(Err(e)),
            // PostgreSQL would undo it all at the COMMIT, and not call that an error.
            (Ok(_), Some(e)) => return Ok(Err(e.into())),
            (Ok(v), None) => v,
        };
        match answered(wait(w.t.commit(), left(until))) {
            Err(Error::Away(why)) => Err(Broke { why, unheard: !only_look }),
            done => Ok(done.map(|()| v).map_err(E::from)),
        }
    }

    /// Whether the database can be reached, now or after trying once more.
    pub fn is_there(&self) -> Result<(), Error> {
        self.look(|w| w.batch("SELECT 1"))
    }

    /// Locks this name for as long as the program runs and the result is there. Nothing if anyone has it already, also in
    /// this program. If the line breaks off, it is locked again before anything else is done.
    pub fn hold(&self, name: &str) -> Result<Option<Held>, Error> {
        let hold = Arc::new(Hold { id: random(), taken: false.into(), lost: false.into() });
        {
            let mut held = locked(&self.0.held);
            if held.contains_key(name) {
                return Ok(None);
            }
            held.insert(name.into(), hold.clone());
        }
        let held = Held { db: self.clone(), name: name.into(), hold: hold.clone() };
        let taken = self.work(|w| {
            // When this runs again on a new line, `hold_again` may have locked it already. A second lock would have to be given
            // back twice. It counts as taken before the answer comes, since that can get lost while the old line has the lock,
            // and `hold_again` only ends the old line for what is taken.
            if hold.lost.swap(false, Ordering::SeqCst) || !hold.taken.swap(true, Ordering::SeqCst) {
                let is_free = w.rows("SELECT pg_try_advisory_lock(hashtextextended($1, 0))", &[&name])?[0].get(0);
                hold.taken.store(is_free, Ordering::SeqCst);
                if !is_free {
                    return Ok(false);
                }
            }
            let sql = "INSERT INTO holders VALUES($1, $2) ON CONFLICT (name) DO UPDATE SET holder = excluded.holder";
            w.run(sql, &[&name, &hold.id]).map(|_| true)
        })?;
        Ok(taken.then_some(held))
    }

    /// Takes this for some time, if nobody has it. Whoever does the work renews it, and once they stop, it is free.
    pub fn claim(&self, name: &str, time: Duration) -> Result<Option<Claim>, Error> {
        let id = random();
        let sql = "INSERT INTO claims VALUES($1, $2, clock_timestamp() + $3 * INTERVAL '1 second')
                   ON CONFLICT (name) DO UPDATE SET holder = excluded.holder, until = excluded.until
                   WHERE claims.until < clock_timestamp() OR claims.holder = excluded.holder";
        let taken = self.work(|w| w.run(sql, &[&name, &id, &time.as_secs_f64()]))? > 0;
        Ok(taken.then(|| Claim { db: self.clone(), name: name.into(), id }))
    }

    /// Hears what [`Work::wake`] says to this name from now on.
    pub fn listen(&self, channel: &str) -> Result<Listener, Error> {
        let mut l = Listener { db: self.clone(), channel: channel.into(), line: None };
        l.connect()?;
        Ok(l)
    }

    /// Takes the text of rows that were deleted or changed out of the files, and waits for that at most as long as this. The
    /// rest happens meanwhile, or when the database is opened again. While it runs, others wait for these tables, and the
    /// clean-ups of other programs for this one.
    pub fn clean_up(&self, most: Duration) {
        let (tell, done) = std::sync::mpsc::channel();
        let (place, stop) = (self.0.place.clone(), Arc::new(Stop::default()));
        let theirs = stop.clone();
        let run = move || {
            // What fails stays noted.
            let _ = clean(place, &theirs);
            let _ = tell.send(());
        };
        let Ok(thread) = std::thread::Builder::new().name("clean up".into()).spawn(run) else { return };
        let ended = done.recv_timeout(most).is_ok();
        let mut all = locked(&self.0.cleaning);
        all.retain(|c| !c.thread.is_finished());
        if !ended {
            all.push(Cleaning { thread, done, stop });
        }
    }
}

/// A clean-up that goes on beside other work.
struct Cleaning {
    thread: JoinHandle<()>,
    done: Receiver<()>,
    stop: Arc<Stop>,
}

#[derive(Default)]
struct Stop {
    now: AtomicBool,
    /// Breaks off what the clean-up waits for.
    token: Mutex<Option<CancelToken>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Ended with the program, it could not stop the server. What it doesn't get to is done next time.
        for c in std::mem::take(&mut *locked(&self.cleaning)) {
            let mut most = ENDS;
            while c.done.recv_timeout(most) == Err(RecvTimeoutError::Timeout) {
                c.stop.now.store(true, Ordering::SeqCst);
                if let Some(token) = locked(&c.stop.token).clone() {
                    link::cancel(token, self.place.server.as_ref().and_then(|s| s.port()));
                }
                most = Duration::from_millis(200);
            }
            let _ = c.thread.join();
        }
    }
}

fn clean(place: Place, stop: &Stop) -> Result<(), Error> {
    let db = Database::on(place);
    // On a line of its own, since this is no step of work.
    let client = db.0.place.connect("misan clean up", "-c lock_timeout=30s", None)?;
    *locked(&stop.token) = Some(client.cancel_token());
    let run = |sql: &str| answered(wait(client.batch_execute(sql), Duration::from_secs(3600)));
    let stopped = || stop.now.load(Ordering::SeqCst);
    let start = Instant::now();
    // Waits a moment for others. If it was too long already, what is left stays noted.
    let may_wait = || {
        let may = !stopped() && start.elapsed() < PATIENCE;
        if may {
            std::thread::sleep(Duration::from_millis(if start.elapsed() < ENDS { 20 } else { 500 }));
        }
        may
    };
    // One at a time, else each would write the same tables anew. Whoever is at it may have read the list before the last
    // deletion was noted, so this waits for them, and only then reads it.
    while !answered(wait(client.query_one("SELECT pg_try_advisory_lock($1)", &[&CLEANS]), MOST))?.get::<_, bool>(0) {
        if !may_wait() {
            return Ok(());
        }
    }
    // A table that is gone took its files with it. A step that gives one another name has to note it again.
    let gone = format!("DELETE FROM deletions WHERE to_regclass(format('{SCHEMA}.%I', of)) IS NULL");
    db.work(|w| w.run(&gone, &[]))?;
    let noted = db.look(|w| w.rows("SELECT of, at::text FROM deletions", &[]))?;
    if noted.is_empty() {
        return Ok(());
    }
    let one = |table: String, at: String| {
        // The rows are kept for whoever still reads as of before the deletion. That is also how anyone reads who begins now, as
        // long as a step that began before it runs, be it in another database of this server.
        let sql = "SELECT pg_snapshot_xmin(pg_current_snapshot()) <= at OR EXISTS(
                       SELECT 1 FROM pg_stat_activity WHERE (datname = current_database() OR datname IS NULL)
                       AND pid <> pg_backend_pid() AND age(backend_xmin) >= age(at::xid))
                   FROM deletions WHERE of = $1 AND at = $2::text::xid8";
        loop {
            match db.look(|w| w.rows(sql, &[&table, &at]))?.first() {
                // Another program deleted more since, and does it.
                None => return Ok(()),
                Some(r) if !r.get::<_, bool>(0) => break,
                _ if !may_wait() => return Ok(()),
                _ => {}
            }
        }
        if stopped() {
            return Ok(());
        }
        // Writes the table and its indexes anew. The old files are emptied.
        run(&format!("VACUUM (FULL) {SCHEMA}.\"{}\"", table.replace('"', "\"\"")))?;
        db.work(|w| w.run("DELETE FROM deletions WHERE of = $1 AND at = $2::text::xid8", &[&table, &at])).map(|_| ())
    };
    // One that fails, perhaps each time, keeps no other from it.
    let mut first = Ok(());
    for row in noted {
        if !stopped() {
            first = first.and(one(row.get(0), row.get(1)));
        }
    }
    // On our own server, the log can be emptied too. Elsewhere this usually isn't allowed.
    if db.0.place.server.is_some() && !stopped() {
        first = first.and(run("SELECT pg_switch_wal()")).and(run("CHECKPOINT"));
    }
    first
}

impl Inner {
    fn connected<'a>(&self, line: &'a mut Option<Link>) -> Result<&'a mut Link, Error> {
        if line.as_ref().is_none_or(|l| l.client.is_closed()) {
            *line = None;
            // With a plan for each use, a statement only opens the parts of a table that it needs.
            let limits = format!(
                "-c statement_timeout={0}s -c lock_timeout=30s -c idle_in_transaction_session_timeout={0}s \
                 -c plan_cache_mode=force_custom_plan",
                ANSWER.as_secs()
            );
            let client = self.place.connect(&self.name, &limits, None)?;
            self.hold_again(&client)?;
            *line = Some(Link { client, known: HashMap::new() });
        }
        line.as_mut().ok_or_else(|| Error::Away("no line".into()))
    }

    /// Takes back on a new line what was locked on the old one, before anything else is done.
    fn hold_again(&self, client: &Client) -> Result<(), Error> {
        if !self.had.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let held: Vec<_> = locked(&self.held).iter().map(|(n, h)| (n.clone(), h.clone())).collect();
        let held: Vec<_> = held.into_iter().filter(|(_, h)| h.taken.load(Ordering::SeqCst) && !h.lost.load(Ordering::SeqCst)).collect();
        let ask = |sql: &str, values: Values| match answered(wait(client.query(sql, values), MOST)) {
            // Without the locks there is no line either.
            Err(Error::Refused(why)) => Err(Error::Away(why)),
            done => done,
        };
        // The server may not have noticed yet that our old line is gone. It could still have a row or a name locked.
        let sql = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name = $1 AND pid <> pg_backend_pid()";
        ask(sql, &[&self.name])?;
        let start = Instant::now();
        for (name, hold) in held {
            let is_ours = loop {
                if ask("SELECT pg_try_advisory_lock(hashtextextended($1, 0))", &[&name])?[0].get::<_, bool>(0) {
                    break true;
                }
                if start.elapsed() >= RETURN {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            // Free again now, but was it another's in between?
            if !is_ours || ask("SELECT 1 FROM holders WHERE name = $1 AND holder = $2", &[&name, &hold.id])?.is_empty() {
                hold.lost.store(true, Ordering::SeqCst);
                if is_ours {
                    ask("SELECT pg_advisory_unlock(hashtextextended($1, 0))", &[&name])?;
                }
            }
        }
        Ok(())
    }
}

/// A name that this program has locked.
pub struct Held {
    db: Database,
    name: String,
    hold: Arc<Hold>,
}

impl Held {
    /// Whether it still is ours. Ask within the work that depends on it: that is on the same line as the lock.
    pub fn check(&self, _: &Work) -> Result<(), Error> {
        if self.hold.lost.load(Ordering::SeqCst) { Err(Error::Taken(self.name.clone())) } else { Ok(()) }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if give_back(&self.db, &self.name, &self.hold, Some(Instant::now() + GIVES_BACK)) {
            return;
        }
        // The line is in use, or the server doesn't answer. Whoever is done with this may be async work, which can't wait for it.
        let (db, name, hold) = (self.db.clone(), self.name.clone(), self.hold.clone());
        let beside = move || _ = give_back(&db, &name, &hold, None);
        if std::thread::Builder::new().name("give back".into()).spawn(beside).is_err() {
            locked(&self.db.0.held).remove(&self.name);
        }
    }
}

/// Unlocks a name. False if the line was in use until then, and nothing was done.
fn give_back(db: &Database, name: &str, hold: &Hold, until: Option<Instant>) -> bool {
    // In this order, so that a new line in between doesn't lock it again.
    let line = until.map_or_else(|| Some(locked(&db.0.link)), |u| lock_until(&db.0.link, u));
    let Some(mut line) = line else { return false };
    locked(&db.0.held).remove(name);
    let is_ours = hold.taken.load(Ordering::SeqCst) && !hold.lost.load(Ordering::SeqCst);
    let Some(l) = line.as_mut().filter(|l| is_ours && !l.client.is_closed()) else { return true };
    let values: Values = &[&name, &hold.id];
    let noted = wait(l.client.execute("DELETE FROM holders WHERE name = $1 AND holder = $2", values), left(until));
    let done = noted.is_some()
        && wait(l.client.query("SELECT pg_advisory_unlock(hashtextextended($1, 0))", &[&name]), left(until)).is_some();
    if !done {
        // The lock ends with the line, and the next one ends what is left of this.
        *line = None;
    }
    true
}

/// Something taken for a limited time.
pub struct Claim {
    db: Database,
    name: String,
    id: String,
}

impl Claim {
    /// Keeps it from now on for this time. False if it ran out and someone else took it.
    pub fn renew(&self, time: Duration) -> Result<bool, Error> {
        let sql = "UPDATE claims SET until = clock_timestamp() + $3 * INTERVAL '1 second' WHERE name = $1 AND holder = $2";
        Ok(self.db.work(|w| w.run(sql, &[&self.name, &self.id, &time.as_secs_f64()]))? > 0)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // If this fails, it runs out.
        let sql = "DELETE FROM claims WHERE name = $1 AND holder = $2";
        let _ = self.db.work(|w| w.run(sql, &[&self.name, &self.id]));
    }
}

/// What a listener heard.
#[derive(Clone, Debug, PartialEq)]
pub enum Woken {
    By(String),
    /// The line was gone for a while. What was said then is lost, so look at what may have changed.
    Missed,
    /// Nothing in this time.
    Quiet,
}

/// Hears wake-ups, on a line of its own.
pub struct Listener {
    db: Database,
    channel: String,
    line: Option<(Client, Receiver<Notification>)>,
}

impl Listener {
    fn connect(&mut self) -> Result<(), Error> {
        let (tell, hear) = std::sync::mpsc::channel();
        let client = self.db.0.place.connect("misan listens", "", Some(tell))?;
        let sql = format!("LISTEN \"{}\"", self.channel.replace('"', "\"\""));
        match wait(client.batch_execute(&sql), MOST) {
            Some(Ok(())) => self.line = Some((client, hear)),
            Some(Err(e)) => return Err(Error::Away(text(&e))),
            None => return Err(Error::Away("it doesn't answer".into())),
        }
        Ok(())
    }

    /// Waits for the next wake-up, at most this long.
    pub fn wait(&mut self, most: Duration) -> Result<Woken, Error> {
        if let Some((_, hear)) = &self.line {
            match hear.recv_timeout(most) {
                Ok(n) => return Ok(Woken::By(n.payload().into())),
                Err(RecvTimeoutError::Timeout) => return Ok(Woken::Quiet),
                Err(RecvTimeoutError::Disconnected) => self.line = None,
            }
        }
        self.connect()?;
        Ok(Woken::Missed)
    }
}
