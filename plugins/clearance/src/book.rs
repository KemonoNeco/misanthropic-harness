//! The saved lists: which folders are cleared for which service, and from which ones something was read so far. They are one text in
//! the database. It is read anew each time and a yes is never kept, so a folder that one program closes is closed in all others at their
//! next call.
//!
//! Earlier versions kept the lists in the file `book.json`. It is taken over once and stays as it is. One of them can still go on there and
//! write memories that all versions read. So what it read since counts too, and what the user closed there is closed. What it cleared since
//! doesn't count: that only costs a question.

use misan_database::{Database, Error, Shared};
use misan_harness::decisions::{note_beside, Outcome, Outside};
use misan_harness::settings::display;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json as value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long to wait for an earlier version that changes the old file, which takes only a moment.
const PATIENCE: Duration = Duration::from_secs(2);
/// How long async work waits for the lists.
const SOON: Duration = Duration::from_secs(5);

/// All lists as they were at one moment.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(crate) struct Book {
    cleared: BTreeMap<String, BTreeSet<PathBuf>>,
    pub(crate) read: BTreeSet<PathBuf>,
    /// The old file when it was last looked at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old: Option<Box<Book>>,
    /// They have what the program itself kept, see [`Clearance::begin`].
    #[serde(default)]
    begun: bool,
}

/// The lists of one home. Several programs can use them at once.
#[derive(Clone)]
pub struct Clearance {
    db: Database,
    book: Shared,
    /// The folder of the old file.
    old: Option<PathBuf>,
    own: Vec<PathBuf>,
}

/// Windows does not tell large and small letters apart.
fn within(path: &Path, folder: &Path) -> bool {
    if cfg!(windows) {
        Path::new(&display(path).to_lowercase()).starts_with(display(folder).to_lowercase())
    } else {
        path.starts_with(folder)
    }
}

impl Book {
    /// Those of the folders that the service may not see.
    pub(crate) fn not_cleared(&self, service: &str, folders: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
        let cleared = self.cleared.get(service);
        folders.iter().filter(|f| !cleared.is_some_and(|all| all.iter().any(|c| within(f, c)))).cloned().collect()
    }

    /// The folders that no service at all may see.
    pub(crate) fn private(&self, folders: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
        folders.iter().filter(|f| !self.cleared.values().flatten().any(|c| within(f, c))).cloned().collect()
    }

    /// With what an earlier version did since this was last done.
    fn with_old(mut self, now: Book) -> Book {
        let before = self.old.take().map(|b| *b).unwrap_or_default();
        self.read.extend(now.read.iter().cloned());
        for (service, folders) in &mut self.cleared {
            let has = |b: &Book, f: &PathBuf| b.cleared.get(service).is_some_and(|all| all.contains(f));
            folders.retain(|f| !has(&before, f) || has(&now, f));
        }
        self.old = Some(Box::new(now));
        self
    }
}

fn wrong(e: Error) -> io::Error {
    e.into()
}

fn book(text: &str) -> io::Result<Book> {
    let wrong = |e| io::Error::new(io::ErrorKind::InvalidData, format!("What the database has as the list of cleared folders can't be read: {e}"));
    serde_json::from_str(text).map_err(wrong)
}

fn json(what: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(what).map_err(|e| Error::Other(e.to_string()))
}

impl Clearance {
    /// The lists with this name in the database. `old` is the folder in which earlier versions kept them. What is in the folders of `own` was
    /// written by the harness from what is already counted, such as saved outputs and memories, so reading there adds nothing.
    pub fn open(db: &Database, name: &str, old: Option<&Path>, own: &[PathBuf]) -> io::Result<Clearance> {
        let own = own.iter().map(|p| p.canonicalize().unwrap_or_else(|_| p.clone())).collect();
        let old = old.map(std::path::absolute).transpose()?;
        let first = || {
            let _alone = old.as_deref().map(hold).transpose().map_err(said)?;
            let found = old_file(old.as_deref()).map_err(said)?;
            json(&found.map_or_else(Book::default, |b| Book { old: Some(Box::new(b.clone())), ..b }))
        };
        let shared = db.shared(name, first).map_err(wrong)?;
        let c = Clearance { db: db.clone(), book: shared, old, own };
        // Keeps what an earlier version did since the last time, also if its file goes.
        c.change(|_| ())?;
        Ok(c)
    }

    /// Where earlier versions kept the lists. It may not be there.
    pub(crate) fn old_folder(&self) -> Option<&Path> {
        self.old.as_deref()
    }

    /// Where our own server keeps them.
    pub(crate) fn server(&self) -> Option<&Path> {
        self.db.folder()
    }

    /// Whether the harness wrote what is there, so that the folders that were read count instead.
    pub fn is_own(&self, path: &Path) -> bool {
        // One that was made since can lie behind a link.
        self.own.iter().any(|o| within(path, o) || o.canonicalize().is_ok_and(|o| within(path, &o)))
    }

    /// The lists just now. If the database doesn't answer, this can take minutes, so async work does it on a thread of its own.
    pub(crate) fn load(&self) -> io::Result<Book> {
        self.now(&self.book.read().map_err(wrong)?)
    }

    /// The same for async work that has no such thread. An error after a few seconds.
    pub(crate) fn load_soon(&self) -> io::Result<Book> {
        self.now(&self.book.read_within(SOON).map_err(wrong)?)
    }

    fn now(&self, text: &str) -> io::Result<Book> {
        let book = book(text)?;
        Ok(match old_file(self.old.as_deref())? {
            Some(old) if book.old.as_deref() != Some(&old) => book.with_old(old),
            _ => book,
        })
    }

    /// Changes the lists while no other program can. If the line to the database breaks off, `f` can run again, but it counts once.
    fn change<T: DeserializeOwned + Serialize>(&self, mut f: impl FnMut(&mut Book) -> T) -> io::Result<T> {
        let step = |before: &str| {
            let mut book = self.now(before).map_err(said)?;
            let done = f(&mut book);
            let after = json(&book)?;
            Ok(((after != before).then_some(after), json(&done)?))
        };
        Ok(serde_json::from_str(&self.book.change(step).map_err(wrong)?)?)
    }

    /// Lets a service see all that is in a folder, from now on. One that is gone counts if something was read there, since that can still be
    /// in a conversation or a memory. For what the user says outside of a session, so the history of decisions notes it.
    pub fn allow(&self, service: &str, folder: &Path) -> io::Result<()> {
        self.clears(service, folder)?.map_or(Ok(()), |new| self.noted(service, &[new], Outcome::Allowed))
    }

    /// The same for a yes to a call, which has its line there already. Gives the folder, if it was not cleared before.
    pub(crate) fn clears(&self, service: &str, folder: &Path) -> io::Result<Option<PathBuf>> {
        let folder = match folder.canonicalize() {
            Ok(real) => real,
            Err(e) => self.read()?.into_iter().find(|f| within(f, folder) && within(folder, f)).ok_or(e)?,
        };
        let is_new = self.change(|b| b.cleared.entry(service.into()).or_default().insert(folder.clone()))?;
        Ok(is_new.then_some(folder))
    }

    /// Clears folders that a program kept elsewhere before there were these lists. Only once for them all: after that, only what they
    /// say counts, since an earlier version can write its own list anew with a folder that was taken back here.
    pub fn begin(&self, service: Option<&str>, folders: &[PathBuf]) -> io::Result<()> {
        if self.load()?.begun {
            return Ok(());
        }
        let real: Vec<_> = folders.iter().map(|f| f.canonicalize().unwrap_or_else(|_| f.clone())).collect();
        let new = self.change(|b| match (service, std::mem::replace(&mut b.begun, true)) {
            (Some(service), false) => {
                let all = b.cleared.entry(service.into()).or_default();
                real.iter().filter(|f| all.insert((*f).clone())).cloned().collect()
            }
            _ => vec![],
        })?;
        service.map_or(Ok(()), |s| self.noted(s, &new, Outcome::Allowed))
    }

    /// For lists that are not those of this home, or old ones. No folder counts as cleared then, for any service. What the home holds can
    /// come from anywhere, so all of the home counts as read, until the user clears that.
    pub fn start_over(&self, home: &Path) -> io::Result<()> {
        let home = home.canonicalize()?;
        self.change(|b| {
            b.cleared.clear();
            b.read.insert(home.clone());
            b.begun = true;
        })
    }

    /// Lets a service see what is in these folders, and in no others that it may have seen before.
    pub fn set(&self, service: &str, folders: &[PathBuf]) -> io::Result<()> {
        let real: BTreeSet<_> = folders.iter().map(|f| f.canonicalize().unwrap_or_else(|_| f.clone())).collect();
        self.change(|b| drop(b.cleared.insert(service.into(), real.clone())))
    }

    /// The folders that were read from in some conversation and that this service may not see.
    pub fn withheld(&self, service: &str) -> io::Result<Vec<PathBuf>> {
        self.not_cleared(service, &self.read()?)
    }

    /// Takes that back, also for a folder that is gone by now. What the service saw already, it saw. Says whether it was cleared.
    pub fn take_back(&self, service: &str, folder: &Path) -> io::Result<bool> {
        let real = folder.canonicalize().unwrap_or_else(|_| folder.into());
        let had = self.change(|b| {
            let Some(all) = b.cleared.get_mut(service) else { return false };
            let before = all.len();
            all.retain(|f| !(within(f, &real) && within(&real, f)));
            all.len() < before
        })?;
        if had {
            self.noted(service, &[real], Outcome::Refused)?;
        }
        Ok(had)
    }

    /// The history of decisions says what the user cleared and took back. It counts already, whatever comes of this.
    fn noted(&self, service: &str, folders: &[PathBuf], decided: Outcome) -> io::Result<()> {
        let (what, done) = if decided == Outcome::Allowed { ("clear", "cleared") } else { ("unclear", "taken back") };
        for f in folders {
            let input = value!({"service": service, "folder": display(f)});
            note_beside(&self.db, &Outside::user(what, &input, decided))
                .map_err(|e| io::Error::other(format!("{} is {done} for {service}, but the history of decisions could not note it: {e}", display(f))))?;
        }
        Ok(())
    }

    /// All that is cleared, by service.
    pub fn cleared(&self) -> io::Result<BTreeMap<String, BTreeSet<PathBuf>>> {
        Ok(self.load()?.cleared)
    }

    /// All folders that something was read from.
    pub fn read(&self) -> io::Result<BTreeSet<PathBuf>> {
        Ok(self.load()?.read)
    }

    pub(crate) fn note(&self, folders: &[PathBuf]) -> io::Result<()> {
        // Saves a change, which others would wait for.
        let known = self.read()?;
        if folders.iter().all(|f| known.contains(f)) {
            return Ok(());
        }
        self.change(|b| b.read.extend(folders.iter().cloned()))
    }

    /// Those of the folders that the service may not see.
    pub fn not_cleared(&self, service: &str, folders: &BTreeSet<PathBuf>) -> io::Result<Vec<PathBuf>> {
        Ok(self.load()?.not_cleared(service, folders))
    }
}

fn said(e: io::Error) -> Error {
    Error::Other(e.to_string())
}

fn old_file(folder: Option<&Path>) -> io::Result<Option<Book>> {
    let Some(path) = folder.map(|f| f.join("book.json")) else { return Ok(None) };
    let wrong = |e: &dyn std::fmt::Display, kind| {
        let text = format!("the old list in {} can't be read, so nothing counts as cleared: {e}. If it is moved away, that goes on without it",
                           display(&path));
        io::Error::new(kind, text)
    };
    match std::fs::read(&path) {
        Ok(text) => serde_json::from_slice(&text).map(Some).map_err(|e| wrong(&e, io::ErrorKind::InvalidData)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(wrong(&e, e.kind())),
    }
}

/// Keeps earlier versions from the old file.
fn hold(folder: &Path) -> io::Result<Option<File>> {
    let file = match File::options().write(true).open(folder.join("lock")) {
        Ok(file) => file,
        // Then none of them ever changed it.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let since = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) if since.elapsed() > PATIENCE => {
                return Err(io::Error::other("an earlier version of this program is changing the list of cleared folders and does not finish"));
            }
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}
