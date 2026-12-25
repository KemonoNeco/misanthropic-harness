//! Where the old states are: a folder for each step, with a list of what was there before and the files themselves.

use crate::state::{keep, put, remove, State};
use misan_harness::settings::display;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

const DAYS: u64 = 7;
/// The most that all kept files may hold. The oldest steps go first.
const ROOM: u64 = 500_000_000;
/// The most files of a folder that are looked at before a script.
const MOST_FILES: usize = 20_000;
/// The most that is copied for one step.
const MOST_COPIED: u64 = 200_000_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    before: State,
    /// Its name in the folder of the step, and whether it is a copy.
    kept: Option<(String, bool)>,
    /// How the step left it. `None` while the step goes on, or if the program ended in the middle.
    after: Option<State>,
}

/// What happened between two messages of the user, or in one script.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub id: u64,
    pub what: String,
    files: BTreeMap<PathBuf, Entry>,
}

impl Step {
    /// The files that are not as they were before it.
    pub fn changed(&self) -> Vec<&Path> {
        self.files.iter().filter(|(_, e)| !e.after.as_ref().is_some_and(|a| a.same(&e.before))).map(|(p, _)| p.as_path()).collect()
    }

    fn bytes(&self) -> u64 {
        let size = |e: &Entry| if let (State::File { size, .. }, Some(_)) = (&e.before, &e.kept) { *size } else { 0 };
        self.files.values().map(size).sum()
    }
}

/// What an undo did.
#[derive(Debug, Default, PartialEq)]
pub struct Back {
    pub done: Vec<PathBuf>,
    /// These were changed since, or can't be put back, and are as they were.
    pub left: Vec<(PathBuf, String)>,
}

/// The folder with all steps.
#[derive(Clone)]
pub struct Store {
    folder: PathBuf,
    /// The step that goes on now in each session.
    now: Arc<Mutex<BTreeMap<String, Step>>>,
}

static LAST: AtomicU64 = AtomicU64::new(0);

/// The time in milliseconds, and never the same twice.
fn number() -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    LAST.fetch_max(now - 1, Ordering::SeqCst);
    LAST.fetch_add(1, Ordering::SeqCst) + 1
}

impl Store {
    /// Drops what is too old or too much.
    pub fn open(folder: &Path) -> io::Result<Store> {
        std::fs::create_dir_all(folder)?;
        let store = Store { folder: folder.canonicalize()?, now: Arc::default() };
        store.tidy()?;
        Ok(store)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    fn tidy(&self) -> io::Result<()> {
        let oldest = number().saturating_sub(Duration::from_secs(DAYS * 24 * 60 * 60).as_millis() as u64);
        let mut room = ROOM;
        for step in self.steps()? {
            let left = room.checked_sub(step.bytes());
            if step.id < oldest || left.is_none() {
                std::fs::remove_dir_all(self.place(step.id))?;
            }
            room = left.unwrap_or(0);
        }
        Ok(())
    }

    /// All steps that changed something, the newest first.
    pub fn steps(&self) -> io::Result<Vec<Step>> {
        let mut all = vec![];
        for e in std::fs::read_dir(&self.folder)? {
            // One without a list was cut off before anything was changed.
            let Ok(text) = std::fs::read(e?.path().join("step.json")) else { continue };
            all.extend(serde_json::from_slice::<Step>(&text).ok().filter(|s| !s.changed().is_empty()));
        }
        all.sort_by_key(|s| std::cmp::Reverse(s.id));
        Ok(all)
    }

    fn place(&self, id: u64) -> PathBuf {
        self.folder.join(id.to_string())
    }

    fn save(&self, step: &Step) -> io::Result<()> {
        let place = self.place(step.id);
        std::fs::create_dir_all(&place)?;
        let new = place.join("new.json");
        std::fs::write(&new, serde_json::to_vec(step)?)?;
        std::fs::rename(new, place.join("step.json"))
    }

    /// Notes the state of a file in a step, if it is not in there yet.
    fn note(&self, step: &mut Step, path: &Path, only_copies: bool) -> io::Result<()> {
        if let Some(e) = step.files.get_mut(path) {
            e.after = None;
            return Ok(());
        }
        let before = State::of(path)?;
        let mut kept = None;
        if let State::File { size, .. } = before {
            let name = step.files.len().to_string();
            let place = self.place(step.id);
            std::fs::create_dir_all(&place)?;
            kept = Some((name.clone(), keep(path, &place.join(name), size, only_copies)?));
        }
        step.files.insert(path.into(), Entry { before, kept, after: None });
        Ok(())
    }

    /// Runs with the step that goes on in this session. A new one begins if there is none.
    fn with<T>(&self, session: &str, what: &str, f: impl FnOnce(&mut Step) -> io::Result<T>) -> io::Result<T> {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let step = now.entry(session.into()).or_insert_with(|| Step { id: number(), what: what.into(), files: BTreeMap::new() });
        let done = f(step)?;
        self.save(step)?;
        Ok(done)
    }

    /// The next change in this session belongs to a new step, with this name.
    pub fn next(&self, session: &str, what: &str) {
        let step = Step { id: number(), what: what.into(), files: BTreeMap::new() };
        self.now.lock().unwrap_or_else(PoisonError::into_inner).insert(session.into(), step);
    }

    /// Notes these files before a tool changes them. Tools write into files, so all are copied.
    pub fn before(&self, session: &str, files: &[PathBuf]) -> io::Result<()> {
        self.with(session, "", |step| {
            for path in files {
                // Folders that the tool makes along the way.
                let missing: Vec<_> = path.ancestors().skip(1).take_while(|p| !p.exists()).collect();
                missing.into_iter().rev().chain([path.as_path()]).try_for_each(|p| self.note(step, p, true))?;
            }
            Ok(())
        })
    }

    /// Notes how the files are after the tool.
    pub fn after(&self, session: &str) -> io::Result<()> {
        let is_open = self.now.lock().unwrap_or_else(PoisonError::into_inner).get(session).is_some_and(|s| !s.files.is_empty());
        if !is_open {
            return Ok(());
        }
        self.with(session, "", |step| {
            for (path, e) in step.files.iter_mut().filter(|(_, e)| e.after.is_none()) {
                e.after = Some(State::of(path)?);
            }
            Ok(())
        })
    }

    /// Notes the whole state of these folders before a script. `skips` names what is left out: the script must not be able to
    /// change it. Neither may it write into the files of [`Watched::files`] that are not copied, only move, delete or replace them.
    pub fn watch(&self, what: &str, folders: &[PathBuf], skips: impl Fn(&Path) -> bool) -> io::Result<Watched> {
        let mut step = Step { id: number(), what: what.into(), files: BTreeMap::new() };
        let mut skipped = BTreeSet::new();
        let mut look = || -> io::Result<()> {
            let (mut copied, mut left) = (0, folders.to_vec());
            while let Some(dir) = left.pop() {
                for e in std::fs::read_dir(&dir)? {
                    let path = e?.path();
                    if skips(&path) {
                        skipped.insert(path);
                        continue;
                    }
                    if step.files.len() >= MOST_FILES {
                        return Err(io::Error::other(format!("There are more than {MOST_FILES} files. Name a smaller folder.")));
                    }
                    self.note(&mut step, &path, false)?;
                    let entry = &step.files[&path];
                    if entry.before == State::Dir {
                        left.push(path);
                    } else if let (State::File { size, .. }, Some((_, true))) = (&entry.before, &entry.kept) {
                        copied += size;
                        if copied > MOST_COPIED {
                            return Err(io::Error::other(format!("More than {} MB would have to be copied first. Name a smaller folder.", MOST_COPIED / 1_000_000)));
                        }
                    }
                }
            }
            Ok(())
        };
        let done = look();
        if let Err(e) = done.and_then(|()| self.save(&step)) {
            let _ = std::fs::remove_dir_all(self.place(step.id));
            return Err(e);
        }
        Ok(Watched { store: self.clone(), step, folders: folders.to_vec(), skipped })
    }

    /// Puts all files of a step back, or only this one. Files that were changed since stay, unless `force` is set. What is there
    /// now is noted as a step of its own first, so that this can be undone too.
    pub fn back(&self, id: u64, only: Option<&Path>, force: bool) -> io::Result<Back> {
        let text = std::fs::read(self.place(id).join("step.json")).map_err(|_| io::Error::other(format!("There is no step {id}.")))?;
        let step: Step = serde_json::from_slice(&text)?;
        let mut back = Back::default();
        let mut files = vec![];
        for (path, e) in step.files.iter().filter(|(p, _)| only.is_none_or(|o| o == p.as_path())) {
            let now = State::of(path)?;
            if now.same(&e.before) {
                continue;
            }
            let moved = |p: &Path| p.canonicalize().is_ok_and(|real| display(&real) != display(p));
            let why = if e.after.is_none() && !force {
                "The program ended before it was noted how the step left it."
            } else if matches!(e.before, State::Other) || matches!(now, State::Other) {
                "It is a link, or was one."
            } else if path.ancestors().skip(1).find(|p| p.exists()).is_some_and(moved) {
                "Its folder leads somewhere else now."
            } else if !force && !e.after.as_ref().is_some_and(|a| a.same(&now)) {
                "It was changed since."
            } else {
                files.push((path, e, now));
                continue;
            };
            back.left.push((path.clone(), why.into()));
        }
        if files.is_empty() {
            return Ok(back);
        }
        let mut undone = Step { id: number(), what: format!("Undo: {}", step.what), files: BTreeMap::new() };
        for (path, ..) in &files {
            self.note(&mut undone, path, false)?;
        }
        self.save(&undone)?;
        let place = self.place(id);
        let mut failed = BTreeMap::new();
        let mut each = |path: &Path, done: io::Result<()>| {
            if let Err(e) = done {
                failed.insert(path.to_path_buf(), e.to_string());
            }
        };
        // The paths are in order, so what is in a folder comes after it.
        for (path, ..) in files.iter().filter(|(_, e, now)| matches!(now, State::File { .. }) && !matches!(e.before, State::File { .. })) {
            each(path, remove(path));
        }
        for (path, ..) in files.iter().rev().filter(|(_, e, now)| *now == State::Dir && e.before != State::Dir) {
            // Fails if something is in there that is not from this step.
            each(path, std::fs::remove_dir(path));
        }
        for (path, ..) in files.iter().filter(|(_, e, _)| e.before == State::Dir) {
            each(path, std::fs::create_dir_all(path));
        }
        for (path, e, _) in &files {
            if let Some((name, copied)) = &e.kept {
                let folder = path.parent().map_or(Ok(()), std::fs::create_dir_all);
                each(path, folder.and_then(|()| put(&place.join(name), *copied, &e.before, path)));
            }
        }
        for (path, e) in &mut undone.files {
            e.after = State::of(path).ok();
        }
        self.save(&undone)?;
        for (path, ..) in files {
            match failed.remove(path) {
                Some(why) => back.left.push((path.clone(), why)),
                None => back.done.push(path.clone()),
            }
        }
        Ok(back)
    }
}

/// Folders whose state was noted before a script.
pub struct Watched {
    store: Store,
    step: Step,
    folders: Vec<PathBuf>,
    skipped: BTreeSet<PathBuf>,
}

/// What was noted about a file or folder before a script.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kept {
    Folder,
    Copied,
    /// Only a second name was kept, so what is written into the file is in there too.
    Linked,
    /// A link, which stays as it is.
    Not,
}

impl Watched {
    /// All that is in the folders, apart from what was left out. A folder comes before what is in it.
    pub fn files(&self) -> impl Iterator<Item = (&Path, Kept)> {
        self.step.files.iter().map(|(p, e)| {
            let kept = match (&e.before, &e.kept) {
                (State::Dir, _) => Kept::Folder,
                (_, Some((_, true))) => Kept::Copied,
                (_, Some((_, false))) => Kept::Linked,
                _ => Kept::Not,
            };
            (p.as_path(), kept)
        })
    }

    pub fn skipped(&self) -> &BTreeSet<PathBuf> {
        &self.skipped
    }

    /// Where the kept files are.
    pub fn place(&self) -> PathBuf {
        self.store.place(self.step.id)
    }

    /// Notes what the script did, and lets go of all files that are as they were. Gives the step if there was a change. What
    /// was left out before still is, and nothing else.
    pub fn done(mut self) -> io::Result<Option<Step>> {
        let place = self.store.place(self.step.id);
        let mut left = self.folders.clone();
        while let Some(dir) = left.pop() {
            let Ok(all) = std::fs::read_dir(&dir) else { continue };
            for e in all {
                let e = e?;
                let path = e.path();
                if self.skipped.contains(&path) {
                    continue;
                }
                if e.file_type()?.is_dir() {
                    left.push(path.clone());
                }
                self.step.files.entry(path).or_insert(Entry { before: State::None, kept: None, after: None });
            }
        }
        for (path, e) in &mut self.step.files {
            e.after = Some(State::of(path)?);
        }
        let mut dropped = vec![];
        self.step.files.retain(|_, e| {
            let changed = !e.after.as_ref().is_some_and(|a| a.same(&e.before));
            if !changed {
                dropped.extend(e.kept.take());
            }
            changed
        });
        if self.step.files.is_empty() {
            std::fs::remove_dir_all(&place)?;
            return Ok(None);
        }
        // The list first: a kept file that nothing names is no harm.
        self.store.save(&self.step)?;
        dropped.iter().for_each(|(name, _)| drop(remove(&place.join(name))));
        Ok(Some(self.step))
    }
}
