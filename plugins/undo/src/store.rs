//! Where the old states are: a folder for each step, with a list of what was there before and the files themselves.

use crate::state::{keep, other_spelling, put, remove, take, State, SMALL};
use misan_harness::settings::display;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

/// Where a step has what was taken away.
const TAKEN: &str = "taken";
/// Its list has this name once it is to be removed.
const DROPPED: &str = "dropped.json";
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
    /// The session that it belongs to, if that is known.
    #[serde(default)]
    pub session: Option<String>,
    #[serde(with = "crate::state::by_path")]
    files: BTreeMap<PathBuf, Entry>,
    /// While a script runs: its folders, and what was left out in them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    watched: Option<Folders>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Folders {
    #[serde(with = "crate::state::paths")]
    all: Vec<PathBuf>,
    #[serde(with = "crate::state::paths")]
    skipped: Vec<PathBuf>,
}

impl Step {
    fn new(what: &str, session: Option<String>) -> Step {
        Step { id: number(), what: what.into(), session, files: BTreeMap::new(), watched: None }
    }

    /// The files that are not as they were before it.
    pub fn changed(&self) -> Vec<&Path> {
        self.files.iter().filter(|(_, e)| !e.after.as_ref().is_some_and(|a| a.same(&e.before))).map(|(p, _)| p.as_path()).collect()
    }

    /// The room that the kept files take. A second name takes none as long as the file is somewhere.
    fn bytes(&self) -> u64 {
        let is_there = |old: &State| self.files.values().any(|e| matches!(e.after, Some(State::File { .. })) && e.after.as_ref().is_some_and(|a| a.same(old)));
        // How the step left it can be unknown. While it goes on or was cut off, the file is taken to be there, wherever the script moved it.
        let is_gone = |path: &Path, e: &Entry| {
            let may_be_there = self.watched.is_some() || State::of(path).is_ok_and(|now| now.same(&e.before));
            !is_there(&e.before) && (e.after.is_some() || !may_be_there)
        };
        let size = |(path, e): (&PathBuf, &Entry)| match (&e.before, &e.kept) {
            (State::File { size, .. }, Some((_, copied))) if *copied || is_gone(path, e) => *size,
            _ => 0,
        };
        self.files.iter().map(size).sum()
    }
}

/// What an undo did.
#[derive(Debug, Default, PartialEq)]
pub struct Back {
    pub done: Vec<PathBuf>,
    /// These were changed since, or can't be put back, and are as they were.
    pub left: Vec<(PathBuf, String)>,
}

/// What was noted before a call, for [`Store::after`].
#[derive(Debug, Default)]
pub struct Noted {
    step: u64,
    files: Vec<PathBuf>,
}

/// The folder with all steps.
#[derive(Clone)]
pub struct Store {
    folder: PathBuf,
    /// The step that goes on now in each session.
    now: Arc<Mutex<BTreeMap<String, Step>>>,
    /// For the steps that begin by themselves, such as that of a script.
    session: Option<String>,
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
        let store = Store { folder: folder.canonicalize()?, now: Arc::default(), session: None };
        store.tidy()?;
        Ok(store)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The same store, in which the steps that begin by themselves belong to this session.
    pub fn of(&self, session: &str) -> Store {
        Store { session: Some(session.into()), ..self.clone() }
    }

    /// Removes a step, but not what was taken away in it: that is someone's only copy.
    fn drop_step(&self, place: &Path) -> io::Result<()> {
        // First it stops being a step, which could be put back in part. The mark goes last, so that the next start goes on with the rest.
        match std::fs::rename(place.join("step.json"), place.join(DROPPED)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        for e in std::fs::read_dir(place)?.flatten().filter(|e| e.file_name() != TAKEN && e.file_name() != DROPPED) {
            remove(&e.path())?;
        }
        remove(&place.join(DROPPED))?;
        if place.join(TAKEN).exists() { Ok(()) } else { std::fs::remove_dir(place) }
    }

    /// What can't be removed now, such as a file that another program has open, is tried again the next time. Nothing waits for that.
    fn tidy(&self) -> io::Result<()> {
        let oldest = number().saturating_sub(Duration::from_secs(DAYS * 24 * 60 * 60).as_millis() as u64);
        let mut room = ROOM;
        for (i, step) in self.steps()?.iter().enumerate() {
            let left = room.checked_sub(step.bytes());
            // The newest one stays, however large it is.
            if step.id < oldest || (left.is_none() && i > 0) {
                let _ = self.drop_step(&self.place(step.id));
            } else {
                room = left.unwrap_or(0);
            }
        }
        // Also those that are not listed, such as one that only holds what was taken away.
        for e in std::fs::read_dir(&self.folder)? {
            let e = e?;
            if e.file_name().to_string_lossy().parse().is_ok_and(|id: u64| id < oldest || e.path().join(DROPPED).exists()) {
                let _ = self.drop_step(&e.path());
            }
        }
        Ok(())
    }

    /// All steps that changed something, the newest first.
    pub fn steps(&self) -> io::Result<Vec<Step>> {
        let mut all = vec![];
        for e in std::fs::read_dir(&self.folder)? {
            // One without a list was cut off before anything was changed.
            let Ok(id) = e?.file_name().to_string_lossy().parse() else { continue };
            all.extend(self.load(id).ok().filter(|s| !s.changed().is_empty()));
        }
        all.sort_by_key(|s| std::cmp::Reverse(s.id));
        Ok(all)
    }

    fn place(&self, id: u64) -> PathBuf {
        self.folder.join(id.to_string())
    }

    fn load(&self, id: u64) -> io::Result<Step> {
        Ok(serde_json::from_slice(&std::fs::read(self.place(id).join("step.json"))?)?)
    }

    fn save(&self, step: &Step) -> io::Result<()> {
        let place = self.place(step.id);
        std::fs::create_dir_all(&place)?;
        let new = place.join("new.json");
        std::fs::write(&new, serde_json::to_vec(step)?)?;
        std::fs::rename(new, place.join("step.json"))
    }

    /// Notes the state of a file in a step, if it is not in there yet. Fails before it copies more than `most`.
    fn note(&self, step: &mut Step, path: &Path, only_copies: bool, most: u64) -> io::Result<()> {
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
            let copied = keep(path, &place.join(&name), size, only_copies, most)?;
            kept = Some((name, copied.ok_or_else(|| io::Error::other(format!("More than {} MB would have to be copied first. Name a smaller folder.", MOST_COPIED / 1_000_000)))?));
        }
        step.files.insert(path.into(), Entry { before, kept, after: None });
        Ok(())
    }

    /// Runs with the step that goes on in this session. A new one begins if there is none.
    fn with<T>(&self, session: &str, what: &str, f: impl FnOnce(&mut Step) -> io::Result<T>) -> io::Result<T> {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let step = now.entry(session.into()).or_insert_with(|| Step::new(what, Some(session.into())));
        let done = f(step)?;
        self.save(step)?;
        Ok(done)
    }

    /// The next change in this session belongs to a new step, with this name.
    pub fn next(&self, session: &str, what: &str) {
        let step = Step::new(what, Some(session.into()));
        self.now.lock().unwrap_or_else(PoisonError::into_inner).insert(session.into(), step);
    }

    /// Notes these files before a tool changes them. Tools write into files, so all are copied.
    pub fn before(&self, session: &str, files: &[PathBuf]) -> io::Result<Noted> {
        files.iter().try_for_each(|f| self.let_go(f))?;
        self.with(session, "", |step| {
            let mut noted = Noted { step: step.id, files: vec![] };
            for path in files {
                // Folders that the tool makes along the way.
                let missing: Vec<_> = path.ancestors().skip(1).take_while(|p| !p.exists()).collect();
                missing.into_iter().rev().chain([path.as_path()]).try_for_each(|p| {
                    noted.files.push(p.into());
                    self.note(step, p, true, u64::MAX)
                })?;
            }
            Ok(noted)
        })
    }

    /// Notes how these files are after the tool. Others can still be about to change by a call of another agent.
    pub fn after(&self, session: &str, noted: &Noted) -> io::Result<()> {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let mut old;
        let step = match now.get_mut(session).filter(|s| s.id == noted.step) {
            Some(s) => s,
            // The user wrote in the meantime.
            None => {
                old = self.load(noted.step)?;
                &mut old
            }
        };
        for path in &noted.files {
            if let Some(e) = step.files.get_mut(path) {
                e.after = State::of(path).ok();
            }
        }
        self.save(step)
    }

    /// Makes a copy of what was only kept as a second name of this file, since something is about to be written into it.
    fn let_go(&self, path: &Path) -> io::Result<()> {
        let now = State::of(path)?;
        if !matches!(now, State::File { size, .. } if size > SMALL) {
            return Ok(());
        }
        let _now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        for mut step in self.steps()? {
            let place = self.place(step.id);
            let mut changed = false;
            for e in step.files.values_mut().filter(|e| e.before == now) {
                let Some((name, copied @ false)) = &mut e.kept else { continue };
                let new = place.join(format!("{name}.new"));
                std::fs::copy(place.join(&*name), &new)?;
                std::fs::rename(&new, place.join(&*name))?;
                (*copied, changed) = (true, true);
            }
            if changed {
                self.save(&step)?;
            }
        }
        Ok(())
    }

    /// Notes the whole state of these folders before a script. `skips` names what is left out: the script must not be able to
    /// change it. Neither may it write into the files of [`Watched::files`] that are not copied, only move, delete or replace them.
    pub fn watch(&self, what: &str, folders: &[PathBuf], skips: impl Fn(&Path) -> bool) -> io::Result<Watched> {
        let mut step = Step::new(what, self.session.clone());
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
                    self.note(&mut step, &path, false, MOST_COPIED - copied)?;
                    let entry = &step.files[&path];
                    if entry.before == State::Dir {
                        left.push(path);
                    } else if let (State::File { size, .. }, Some((_, true))) = (&entry.before, &entry.kept) {
                        copied += size;
                    }
                }
            }
            Ok(())
        };
        let done = look();
        step.watched = Some(Folders { all: folders.to_vec(), skipped: skipped.iter().cloned().collect() });
        if let Err(e) = done.and_then(|()| self.save(&step)) {
            let _ = std::fs::remove_dir_all(self.place(step.id));
            return Err(e);
        }
        Ok(Watched { store: self.clone(), step, folders: folders.to_vec(), skipped })
    }

    /// What was noted before a script whose program was cut off, if that never came to an end.
    pub fn cut_off(&self, id: u64) -> io::Result<Option<Watched>> {
        let step = self.load(id)?;
        let Some(Folders { all, skipped }) = step.watched.clone() else { return Ok(None) };
        Ok(Some(Watched { store: self.clone(), step, folders: all, skipped: skipped.into_iter().collect() }))
    }

    /// Puts all files of a step back, or only this one. Files that were changed since stay, unless `force` is set. What is there
    /// now is noted as a step of its own first, so that this can be undone too.
    pub fn back(&self, id: u64, only: Option<&Path>, force: bool) -> io::Result<Back> {
        let step = self.load(id).map_err(|_| io::Error::other(format!("There is no step {id}.")))?;
        let place = self.place(id);
        let mut back = Back::default();
        let mut files = vec![];
        for (path, e) in step.files.iter().filter(|(p, _)| only.is_none_or(|o| o == p.as_path())) {
            let now = State::of(path)?;
            if now.same(&e.before) {
                continue;
            }
            // Only another spelling is no other place.
            let plain = |p: &Path| if cfg!(windows) { display(p).to_lowercase() } else { display(p) };
            let moved = |p: &Path| p.canonicalize().is_ok_and(|real| plain(&real) != plain(p));
            let is_spoilt = |(name, copied): &(String, bool)| !copied && !State::of(&place.join(name)).is_ok_and(|k| k.same(&e.before));
            let why = if e.after.is_none() && !force {
                "It is not known how the step left it."
            } else if e.kept.as_ref().is_some_and(is_spoilt) {
                "It was too large to copy, and something was written into it since, so its old content is gone."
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
        let mut undone = Step::new(&format!("Undo: {}", step.what), step.session.clone());
        // One that can't be kept, such as one that a program has open for itself alone, stays as it is.
        files.retain(|(path, ..)| match self.note(&mut undone, path, false, u64::MAX) {
            Ok(()) => true,
            Err(e) => {
                back.left.push((path.to_path_buf(), e.to_string()));
                false
            }
        });
        // What is there under another spelling would be replaced. It may be, if it came from this step and goes away now, since that was
        // noted. Else it is someone's work.
        let goes: BTreeSet<_> = files.iter().filter(|(_, e, _)| e.before == State::None).map(|(p, ..)| p.to_path_buf()).collect();
        files.retain(|(path, e, _)| match other_spelling(path).filter(|o| e.before != State::None && !goes.contains(o)) {
            None => true,
            Some(other) => {
                back.left.push((path.to_path_buf(), format!("{} is there now, whose name only differs in upper and lower case.", display(&other))));
                false
            }
        });
        if files.is_empty() {
            let _ = std::fs::remove_dir_all(self.place(undone.id));
            return Ok(back);
        }
        self.save(&undone)?;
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
            // The folder still has the other name if something in it stayed.
            if let Some(other) = other_spelling(path) {
                each(path, Err(io::Error::other(format!("It is still there as {}.", display(&other)))));
            }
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

    /// The step that this becomes.
    pub fn id(&self) -> u64 {
        self.step.id
    }

    /// Moves away what is new and what `is_bad` names, with all that is in it. Someone else can have made it, so it is kept in the
    /// folder of the step. Gives where each was and is, and what is still there with the reason.
    ///
    /// `until` is when the script was over at the latest, if nobody looked right after it. What was made later is not from it.
    pub fn take(&self, is_bad: impl Fn(&Path) -> bool, until: Option<SystemTime>) -> (Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, io::Error)>) {
        let (mut taken, mut left) = (vec![], vec![]);
        // A folder comes before what is in it.
        for path in self.found().into_iter().collect::<BTreeSet<_>>() {
            let is_gone = taken.iter().any(|(p, _): &(PathBuf, _)| path.starts_with(p));
            if is_gone || self.step.files.get(&path).is_some_and(|e| e.before != State::None) || !is_bad(&path) {
                continue;
            }
            // The script could not move what was left out, so someone else did.
            if let Some(was) = self.skipped.iter().find(|s| s.file_name() == path.file_name() && !s.exists()) {
                left.push((path, io::Error::other(format!("it seems to be what was {}, so someone else moved it", display(was)))));
                continue;
            }
            let made = std::fs::symlink_metadata(&path).and_then(|m| m.created()).ok();
            if until.zip(made).is_some_and(|(until, made)| made > until) {
                left.push((path, io::Error::other("it was made after the script was over")));
                continue;
            }
            // There can be some from a time before, if the program was cut off in the middle of this.
            let place = (0..).map(|i| self.place().join(TAKEN).join(i.to_string())).find(|p| !p.exists()).unwrap_or_default();
            // It keeps its name, by which others can tell what it is.
            let to = place.join(path.file_name().unwrap_or_default());
            match std::fs::create_dir_all(&place).and_then(|()| take(&path, &to)) {
                Ok(()) => taken.push((path, to)),
                Err(e) => left.push((path, e)),
            }
        }
        (taken, left)
    }

    /// All that is in the folders now, apart from what was left out before. What can't be looked at is not known, which holds up
    /// nothing else.
    fn found(&self) -> Vec<PathBuf> {
        let (mut found, mut left) = (vec![], self.folders.clone());
        while let Some(dir) = left.pop() {
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten().filter(|e| !self.skipped.contains(&e.path())) {
                if e.file_type().is_ok_and(|k| k.is_dir()) {
                    left.push(e.path());
                }
                found.push(e.path());
            }
        }
        found
    }

    /// Where a file is not as the script can have left it, how it did is not known.
    fn forget_others(&mut self, until: SystemTime) {
        let since = SystemTime::UNIX_EPOCH + Duration::from_millis(self.step.id);
        // What is not in its place any more. Its time counts too, since many files have the same content, such as none.
        let is_gone = |e: &&Entry| matches!(e.before, State::File { .. }) && e.after.as_ref() != Some(&e.before);
        let gone: Vec<_> = self.step.files.values().filter(is_gone).map(|e| e.before.clone()).collect();
        let is_from_it = |path: &Path, now: &State| {
            let Ok(m) = std::fs::symlink_metadata(path) else { return false };
            let times: Vec<_> = [m.created(), m.modified()].into_iter().flatten().collect();
            // Neither time changes if a file is moved. One from before the script is from it only if it was in the folder, elsewhere: it reaches no other.
            times.iter().all(|t| *t <= until) && (times.iter().any(|t| *t >= since) || gone.contains(now))
        };
        for (path, e) in &mut self.step.files {
            let is_other = |now: &State| matches!(now, State::File { .. }) && !now.same(&e.before) && !is_from_it(path, now);
            if e.after.as_ref().is_some_and(is_other) {
                e.after = None;
            }
        }
    }

    /// Notes what the script did, and lets go of all files that are as they were. Gives the step if there was a change. What
    /// was left out before still is, and nothing else.
    pub fn done(self) -> io::Result<Option<Step>> {
        self.done_by(None)
    }

    /// The same if nobody looked right after the script, which was over by `until`. Work that others began after that is left out. Where it
    /// can't be told who wrote into a file, the step says that it is not known, so an undo leaves it as it is unless the user insists.
    pub fn done_by(mut self, until: Option<SystemTime>) -> io::Result<Option<Step>> {
        let place = self.store.place(self.step.id);
        let mut later: Vec<PathBuf> = vec![];
        // A folder comes before what is in it.
        for path in self.found().into_iter().collect::<BTreeSet<_>>() {
            if self.step.files.contains_key(&path) || later.last().is_some_and(|l| path.starts_with(l)) {
                continue;
            }
            let made = std::fs::symlink_metadata(&path).and_then(|m| m.created()).ok();
            if until.zip(made).is_some_and(|(until, made)| made > until) {
                later.push(path);
                continue;
            }
            self.step.files.insert(path, Entry { before: State::None, kept: None, after: None });
        }
        self.step.watched = None;
        for (path, e) in &mut self.step.files {
            e.after = State::of(path).ok();
        }
        if let Some(until) = until {
            self.forget_others(until);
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
            if place.join(TAKEN).exists() {
                self.store.save(&self.step)?;
            } else {
                std::fs::remove_dir_all(&place)?;
            }
            return Ok(None);
        }
        // The list first: a kept file that nothing names is no harm.
        self.store.save(&self.step)?;
        dropped.iter().for_each(|(name, _)| drop(remove(&place.join(name))));
        Ok(Some(self.step))
    }
}
