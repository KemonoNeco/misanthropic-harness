//! The saved lists: which folders are cleared for which service, and from which ones something was read so far.

use misan_harness::settings::display;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Default, Serialize, Deserialize)]
struct Book {
    cleared: BTreeMap<String, BTreeSet<PathBuf>>,
    read: BTreeSet<PathBuf>,
}

/// The lists of one home. Several programs can use them at once.
#[derive(Clone)]
pub struct Clearance {
    folder: PathBuf,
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

impl Clearance {
    /// `folder` is for the lists. What is in the folders of `own` was written by the harness from what is already counted, such as saved
    /// outputs and memories, so reading there adds nothing.
    pub fn open(folder: &Path, own: &[PathBuf]) -> io::Result<Clearance> {
        std::fs::create_dir_all(folder)?;
        let own = own.iter().map(|p| p.canonicalize().unwrap_or_else(|_| p.clone())).collect();
        let c = Clearance { folder: folder.canonicalize()?, own };
        c.load()?;
        Ok(c)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Whether the harness wrote what is there, so that the folders that were read count instead.
    pub fn is_own(&self, path: &Path) -> bool {
        self.own.iter().any(|o| within(path, o))
    }

    fn load(&self) -> io::Result<Book> {
        match std::fs::read(self.folder.join("book.json")) {
            Ok(text) => Ok(serde_json::from_slice(&text)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Book::default()),
            Err(e) => Err(e),
        }
    }

    fn change<T>(&self, f: impl FnOnce(&mut Book) -> T) -> io::Result<T> {
        let lock = File::options().create(true).truncate(false).write(true).open(self.folder.join("lock"))?;
        lock.lock()?;
        let mut book = self.load()?;
        let done = f(&mut book);
        let new = self.folder.join("new.json");
        std::fs::write(&new, serde_json::to_vec_pretty(&book)?)?;
        std::fs::rename(new, self.folder.join("book.json"))?;
        Ok(done)
    }

    /// Lets a service see all that is in a folder, from now on. One that is gone counts if something was read there, since that can still be
    /// in a conversation or a memory.
    pub fn allow(&self, service: &str, folder: &Path) -> io::Result<()> {
        let folder = match folder.canonicalize() {
            Ok(real) => real,
            Err(e) => self.read()?.into_iter().find(|f| within(f, folder) && within(folder, f)).ok_or(e)?,
        };
        self.change(|b| b.cleared.entry(service.into()).or_default().insert(folder)).map(|_| ())
    }

    /// Lets a service see what is in these folders, and in no others that it may have seen before.
    pub fn set(&self, service: &str, folders: &[PathBuf]) -> io::Result<()> {
        let real = folders.iter().map(|f| f.canonicalize().unwrap_or_else(|_| f.clone())).collect();
        self.change(|b| b.cleared.insert(service.into(), real)).map(|_| ())
    }

    /// The folders that were read from in some conversation and that this service may not see.
    pub fn withheld(&self, service: &str) -> io::Result<Vec<PathBuf>> {
        self.not_cleared(service, &self.read()?)
    }

    /// Takes that back, also for a folder that is gone by now. What the service saw already, it saw. Says whether it was cleared.
    pub fn take_back(&self, service: &str, folder: &Path) -> io::Result<bool> {
        let real = folder.canonicalize().unwrap_or_else(|_| folder.into());
        self.change(|b| {
            let Some(all) = b.cleared.get_mut(service) else { return false };
            let before = all.len();
            all.retain(|f| !(within(f, &real) && within(&real, f)));
            all.len() < before
        })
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
        let known = self.read()?;
        if folders.iter().all(|f| known.contains(f)) {
            return Ok(());
        }
        self.change(|b| b.read.extend(folders.iter().cloned()))
    }

    /// Those of the folders that the service may not see.
    pub fn not_cleared(&self, service: &str, folders: &BTreeSet<PathBuf>) -> io::Result<Vec<PathBuf>> {
        let book = self.load()?;
        let cleared = book.cleared.get(service);
        Ok(folders.iter().filter(|f| !cleared.is_some_and(|all| all.iter().any(|c| within(f, c)))).cloned().collect())
    }

    /// The folders that no service at all may see.
    pub(crate) fn private(&self, folders: &BTreeSet<PathBuf>) -> io::Result<Vec<PathBuf>> {
        let book = self.load()?;
        Ok(folders.iter().filter(|f| !book.cleared.values().flatten().any(|c| within(f, c))).cloned().collect())
    }
}
