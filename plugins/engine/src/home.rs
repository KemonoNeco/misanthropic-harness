//! The folder with the settings of the server, what was applied, and the results.
//!
//! `server.json` belongs to the user, who may edit it at any time. `applied.json` says what was set in it by `apply`, so that
//! everything else in it is known to be theirs. Only one command at a time changes these files, see [`Home::lock`].

use crate::bench::{hex, Exact, Identity};
use crate::plan::Now;
use crate::servers::{Options, Program};
use crate::tune::Measured;
use misan_harness::settings::{display, is_library};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const SETTINGS: &str = "server.json";
/// The programs and libraries that the server starts besides itself, for the guard. Neither the settings nor a file of the server says
/// that for each server.
pub const STARTED: &str = "started.json";
const APPLIED: &str = "applied.json";
const UNDO: &str = "undo";
pub const RESULTS: &str = "results";
const HASHES: &str = "hashes.json";
const LOCK: &str = "lock";

/// Where it is unless the user says otherwise.
pub fn usual() -> Option<PathBuf> {
    std::env::home_dir().filter(|h| h.is_absolute()).map(|h| h.join(".misan").join("engine"))
}

/// What stands in `server.json`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Own {
    /// Which kind of server it is.
    pub server: String,
    pub program: PathBuf,
    pub model: PathBuf,
    pub port: u16,
    #[serde(default, deserialize_with = "options")]
    pub options: Options,
}

/// People write numbers and `true` too.
fn options<'de, D: Deserializer<'de>>(from: D) -> Result<Options, D::Error> {
    let all = BTreeMap::<String, Value>::deserialize(from)?;
    let mut options = Options::new();
    for (name, value) in all {
        let value = match value {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            Value::Bool(true) => String::new(),
            _ => return Err(serde::de::Error::custom(format!("the option {name} needs a text, a number or true. To turn it off, take it out"))),
        };
        let name = name.trim_start_matches('-').to_string();
        if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == '=') {
            return Err(serde::de::Error::custom(format!("{name:?} is not the name of an option")));
        }
        if options.insert(name.clone(), value).is_some() {
            return Err(serde::de::Error::custom(format!("the option {name} is there twice")));
        }
    }
    Ok(options)
}

/// One change that was applied.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Step {
    pub at: jiff::Timestamp,
    /// The hashes of `server.json` before and after it, and the copy of what it was before.
    before: String,
    after: String,
    copy: String,
    /// What `apply` had set after this step, by a plan and by tuning.
    pub planned: Options,
    pub tuned: Options,
    /// How fast it was then, to tell later whether that still holds.
    pub identity: Identity,
    pub measured: Measured,
    /// The same settings with a newer server, model or driver, if a recheck found them as fast.
    #[serde(default)]
    pub rechecked: Option<Identity>,
    /// What was set by this step or an earlier one, and changed or taken out by the user before this step.
    #[serde(default)]
    edited: BTreeSet<String>,
    /// It is being applied or undone right now. If that broke off, nothing says that the user ever had these settings. Without this mark,
    /// as in a file from before there was one, the step was completed.
    #[serde(default)]
    pending: bool,
}

impl Step {
    /// What `apply` had set at any time, and the user changed or took out by now.
    fn edited_until(&self, has: &Options) -> BTreeSet<String> {
        let other = self.planned.iter().chain(&self.tuned).filter(|(n, v)| has.get(*n) != Some(v)).map(|(n, _)| n);
        self.edited.iter().chain(other).cloned().collect()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Applied {
    steps: Vec<Step>,
}

/// What a change is to be.
pub struct Change {
    pub planned: Options,
    pub tuned: Options,
    pub identity: Identity,
    pub measured: Measured,
}

pub struct Home {
    pub folder: PathBuf,
}

/// `server.json` as it is now.
#[derive(Clone, Debug)]
pub struct Settings {
    pub own: Own,
    bytes: Vec<u8>,
}

/// See [`Home::lock`].
pub struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // To close the file is not enough: a program that is being started right now has it too for a moment.
        let _ = self.0.unlock();
    }
}

fn sha(bytes: &[u8]) -> String {
    hex(Sha256::digest(bytes))
}

/// Writes a file whole or not at all.
fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(test)]
    tests::may_break(path)?;
    let cant = |e: std::io::Error| format!("{} can't be written: {e}.", display(path));
    // A link stays one, and what it leads to is written.
    let real = if path.is_symlink() { path.canonicalize().map_err(cant)? } else { path.to_path_buf() };
    let mut part = real.clone().into_os_string();
    part.push(".part");
    let part = PathBuf::from(part);
    let done = (|| {
        // From one that broke off.
        let _ = std::fs::remove_file(&part);
        let mut new = File::options();
        new.write(true).create_new(true);
        // There can be a key in it, also in a copy.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
        let mut file = new.open(&part)?;
        if let Ok(old) = real.metadata() {
            file.set_permissions(old.permissions())?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&part, &real)
    })();
    done.map_err(|e| {
        let _ = std::fs::remove_file(&part);
        cant(e)
    })
}

/// Can break in the tests, as a write can.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    tests::may_break(to).map_err(std::io::Error::other)?;
    std::fs::rename(from, to)
}

fn json(value: &impl Serialize) -> Result<Vec<u8>, String> {
    serde_json::to_vec_pretty(value).map(|mut v| {
        v.push(b'\n');
        v
    }).map_err(|e| e.to_string())
}

fn parsed<'a, T: Deserialize<'a>>(path: &Path, bytes: &'a [u8]) -> Result<T, String> {
    // Some editors on Windows write this mark first.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    serde_json::from_slice(bytes).map_err(|e| format!("{} is not valid: {e}.", display(path)))
}

impl Home {
    pub fn new(folder: impl Into<PathBuf>) -> Home {
        Home { folder: folder.into() }
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        let path = self.file(SETTINGS);
        std::fs::read(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("There is no {} yet. Make it with: misan-engine setup --program PATH --model FILE", display(&path)),
            _ => format!("{} can't be read: {e}.", display(&path)),
        })
    }

    pub fn settings(&self) -> Result<Settings, String> {
        let bytes = self.bytes()?;
        let own: Own = parsed(&self.file(SETTINGS), &bytes)?;
        for path in [&own.program, &own.model] {
            // One that is not whole would mean another file in each folder, such as one that a project brought along.
            if !path.is_absolute() {
                return Err(format!("{} in server.json has to be a whole path.", display(path)));
            }
        }
        Ok(Settings { own, bytes })
    }

    /// Notes what the server starts besides itself, if that changed.
    pub fn note_started(&self, files: &[PathBuf]) -> Result<(), String> {
        let path = self.file(STARTED);
        let (new, old) = (json(&serde_json::json!({ "files": files }))?, std::fs::read(&path).ok());
        if old.as_ref() == Some(&new) || (old.is_none() && files.is_empty()) { Ok(()) } else { write(&path, &new) }
    }

    /// Keeps other commands from changing anything here until it is dropped. The system also lets go of it if this program
    /// crashes, so the file itself says nothing.
    pub fn lock(&self) -> Result<Lock, String> {
        let path = self.file(LOCK);
        let file = File::options().create(true).truncate(false).write(true).open(&path).map_err(|e| format!("{} can't be opened: {e}.", display(&path)))?;
        match file.try_lock() {
            Err(TryLockError::WouldBlock) => {
                Err(format!("Another misan-engine command, such as a tune, works in {} right now. Wait until it has ended, or end it.", display(&self.folder)))
            }
            // Some network drives have no locks. There it is up to the user to start one command after another.
            Ok(()) | Err(TryLockError::Error(_)) => Ok(Lock(file)),
        }
    }

    /// Makes a new `server.json`. Never replaces one. What was applied to an earlier one says nothing about this one, so that is
    /// set aside. The result says where, if there was anything.
    pub fn setup(&self, own: &Own) -> Result<Option<PathBuf>, String> {
        std::fs::create_dir_all(&self.folder).map_err(|e| format!("{} can't be made: {e}.", display(&self.folder)))?;
        let _lock = self.lock()?;
        let path = self.file(SETTINGS);
        if path.exists() {
            return Err(format!("{} is there already. Edit it, or take it away first.", display(&path)));
        }
        let new = json(own)?;
        let old = self.file(APPLIED);
        let aside = self.file(&format!("applied-{}.json", jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S-%3f")));
        let aside = match rename(&old, &aside) {
            Ok(()) => Some(aside),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("{} belongs to an earlier server.json and can't be set aside: {e}.", display(&old))),
        };
        write(&path, &new).map_err(|e| match &aside {
            // Nothing took the place of the earlier server.json, so its notes still count if it comes back.
            Some(aside) if rename(aside, &old).is_err() => {
                let aside = display(aside);
                format!("{e} What was applied to the earlier server.json is noted in {aside} now. To undo that, name it applied.json again.")
            }
            _ => e,
        })?;
        Ok(aside)
    }

    /// The steps that count, with `server.json` as it is.
    fn applied(&self, bytes: &[u8]) -> Result<Applied, String> {
        let path = self.file(APPLIED);
        let mut all: Applied = match std::fs::read(&path) {
            Ok(b) => parsed(&path, &b)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Applied::default()),
            Err(e) => return Err(format!("{} can't be read: {e}.", display(&path))),
        };
        // A step that broke off only counts if the settings are as after it. Once the user edited them, nobody can tell any more, and
        // then all that is set counts as theirs. One that was completed always counts: if the settings are as before it, the user
        // took out what it set.
        let now = sha(bytes);
        all.steps.pop_if(|s| s.pending && s.after != now);
        if let Some(last) = all.steps.last_mut() {
            last.pending = false;
        }
        Ok(all)
    }

    fn note(&self, all: &Applied) -> Result<(), String> {
        write(&self.file(APPLIED), &json(all)?)
    }

    /// Writes `server.json`. First it is noted that the last step is `pending`, so that nothing wrong is left behind wherever this
    /// breaks off.
    fn replace(&self, bytes: &[u8], pending: &Applied, was: &Applied) -> Result<(), String> {
        self.note(pending)?;
        write(&self.file(SETTINGS), bytes).inspect_err(|_| {
            // Nothing happened, so also a later edit does not make anything doubtful.
            let _ = self.note(was);
        })
    }

    /// The last step that was applied, if any.
    pub fn last(&self, settings: &Settings) -> Result<Option<Step>, String> {
        Ok(self.applied(&settings.bytes)?.steps.pop())
    }

    /// Tells what the user set from what `apply` did. What has another value now than it was given is theirs.
    pub fn now(&self, settings: &Settings, program: &Program) -> Result<Now, String> {
        let Some(last) = self.last(settings)? else { return Ok(Now { yours: settings.own.options.clone(), ..Now::default() }) };
        let has = &settings.own.options;
        let still = |all: &Options| -> Options { all.iter().filter(|(n, v)| has.get(*n) == Some(v)).map(|(n, v)| (n.clone(), v.clone())).collect() };
        let (planned, tuned) = (still(&last.planned), still(&last.tuned));
        let yours: Options = has.iter().filter(|(n, _)| !planned.contains_key(*n) && !tuned.contains_key(*n)).map(|(n, v)| (n.clone(), v.clone())).collect();
        let gone = |n: &&String| program.set(n, has).is_none() && !has.contains_key(*n);
        let taken_out = last.edited_until(has).iter().filter(gone).cloned().collect();
        Ok(Now { yours, tuned, taken_out })
    }

    /// Sets these options. `settings` is what the change was worked out from, so it is refused if the file is another one now.
    /// Only for someone who holds the [`lock`](Home::lock).
    pub(crate) fn apply(&self, settings: &Settings, options: &Options, change: Change) -> Result<(), String> {
        if self.bytes()? != settings.bytes {
            return Err("server.json was edited meanwhile, so this was not applied.".into());
        }
        let mut applied = self.applied(&settings.bytes)?;
        let path = self.file(SETTINGS);
        // All else stays as the user wrote it, also the order.
        let mut whole: serde_json::Map<String, Value> = parsed(&path, &settings.bytes)?;
        whole.insert("options".into(), serde_json::to_value(options).map_err(|e| e.to_string())?);
        let new = json(&whole)?;
        if new == settings.bytes {
            return Err("These settings are there already.".into());
        }
        let undo = self.file(UNDO);
        std::fs::create_dir_all(&undo).map_err(|e| format!("{} can't be made: {e}.", display(&undo)))?;
        let before = sha(&settings.bytes);
        // Never the name of one that is there, since the notes that a setup set aside can still need that one.
        let mut names = (applied.steps.len() + 1..).map(|n| format!("{n:03}-{}.json", &before[..12]));
        let copy = names.find(|name| !undo.join(name).exists()).unwrap_or_default();
        write(&undo.join(&copy), &settings.bytes)?;
        let mut edited = applied.steps.last().map(|l| l.edited_until(&settings.own.options)).unwrap_or_default();
        edited.retain(|n| !change.planned.contains_key(n) && !change.tuned.contains_key(n));
        let was = applied.clone();
        applied.steps.push(Step {
            at: jiff::Timestamp::now(),
            before,
            after: sha(&new),
            copy,
            planned: change.planned,
            tuned: change.tuned,
            identity: change.identity,
            measured: change.measured,
            rechecked: None,
            edited,
            pending: true,
        });
        self.replace(&new, &applied, &was)?;
        if let Some(last) = applied.steps.last_mut() {
            last.pending = false;
        }
        self.note(&applied).map_err(|e| {
            format!("The new settings are in server.json, but {e} If you edit server.json before the next apply or undo, all of them count as set by you.")
        })
    }

    /// Puts back the file from before the last step, to the byte.
    pub fn undo(&self) -> Result<String, String> {
        // Without settings, there may not even be a folder.
        self.bytes()?;
        let _lock = self.lock()?;
        let bytes = self.bytes()?;
        let mut applied = self.applied(&bytes)?;
        let Some(last) = applied.steps.last().cloned() else { return Err("Nothing was applied, so there is nothing to undo.".into()) };
        let (now, time) = (sha(&bytes), last.at.strftime("%Y-%m-%d %H:%M UTC"));
        if now == last.before {
            // The step before it is not what the user asked to undo.
            return Err(format!("server.json already is as it was before the last apply ({time}), so it was left as it is."));
        }
        if now != last.after {
            return Err("You edited server.json since then, so it was left as it is.".into());
        }
        let copy = self.file(UNDO).join(&last.copy);
        let old = std::fs::read(&copy).map_err(|e| format!("The copy {} can't be read: {e}. Nothing was changed.", display(&copy)))?;
        if sha(&old) != last.before {
            return Err(format!("The copy {} is not what it was. Nothing was changed.", display(&copy)));
        }
        let was = applied.clone();
        applied.steps.last_mut().into_iter().for_each(|l| l.pending = true);
        self.replace(&old, &applied, &was)?;
        applied.steps.pop();
        // If this fails, the step stays marked, and does not count either.
        if self.note(&applied).is_ok() {
            let _ = std::fs::remove_file(copy);
        }
        Ok(format!("server.json is as it was before {time}."))
    }

    /// Notes that the last settings are still as fast with this server, model and driver. Only for someone who holds the lock.
    pub(crate) fn rechecked(&self, settings: &Settings, identity: Identity) -> Result<(), String> {
        if self.bytes()? != settings.bytes {
            return Err("server.json was edited meanwhile, so this says nothing about the settings that are there now.".into());
        }
        let mut applied = self.applied(&settings.bytes)?;
        if let Some(last) = applied.steps.last_mut() {
            last.rechecked = Some(identity);
        }
        self.note(&applied)
    }

    /// Keeps a result, and gives the path to it.
    pub fn keep(&self, kind: &str, result: &impl Serialize) -> Result<PathBuf, String> {
        let folder = self.file(RESULTS);
        std::fs::create_dir_all(&folder).map_err(|e| format!("{} can't be made: {e}.", display(&folder)))?;
        let path = folder.join(format!("{kind}-{}.json", jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S-%3f")));
        write(&path, &json(result)?)?;
        Ok(path)
    }

    /// The newest result of this kind for which `fits` says yes.
    pub fn newest<T: for<'a> Deserialize<'a>>(&self, kind: &str, fits: impl Fn(&T) -> bool) -> Result<Option<T>, String> {
        let files = std::fs::read_dir(self.file(RESULTS)).into_iter().flatten().flatten().map(|e| e.path());
        let of_kind = |p: &PathBuf| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&format!("{kind}-")) && n.ends_with(".json"));
        let mut files: Vec<_> = files.filter(of_kind).collect();
        files.sort();
        for path in files.iter().rev() {
            let result = read(path)?;
            if fits(&result) {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    /// The hash of a model, whose parts are counted as one. A file that has the same size and time as before is not read again.
    pub fn model(&self, parts: &[PathBuf]) -> Result<Exact, String> {
        let mut known: BTreeMap<String, String> = std::fs::read(self.file(HASHES)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let (mut bytes, mut hashes, mut keys) = (0, vec![], vec![]);
        for part in parts {
            let bad = |e: std::io::Error| format!("{} can't be read: {e}.", display(part));
            let about = part.metadata().map_err(bad)?;
            let changed = about.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            bytes += about.len();
            let key = format!("{}|{}|{changed}", display(part), about.len());
            let hash = match known.get(&key) {
                Some(h) => h.clone(),
                None => hashed(part).map_err(bad)?,
            };
            hashes.push(hash.clone());
            keys.push((key, hash));
        }
        if keys.iter().any(|(k, _)| !known.contains_key(k)) {
            known.extend(keys);
            // It only saves time, so a failure does no harm.
            let _ = json(&known).and_then(|b| write(&self.file(HASHES), &b));
        }
        let sha256 = if hashes.len() == 1 { hashes.remove(0) } else { sha(hashes.concat().as_bytes()) };
        let name = parts.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Ok(Exact { name, sha256, bytes })
    }
}

/// A result from a file.
pub fn read<T: for<'a> Deserialize<'a>>(path: &Path) -> Result<T, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{} can't be read: {e}.", display(path)))?;
    parsed(path, &bytes)
}

fn hashed(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let (mut h, mut part) = (Sha256::new(), vec![0; 1024 * 1024]);
    loop {
        match file.read(&mut part)? {
            0 => return Ok(hex(h.finalize())),
            n => h.update(&part[..n]),
        }
    }
}

/// The hash of a program with the libraries beside it, which can hold most of a server.
pub fn program(path: &Path) -> Result<Exact, String> {
    let bad = |e: std::io::Error| format!("{} can't be read: {e}.", display(path));
    // Libraries lie beside the real file, not beside a link to it.
    let real = path.canonicalize().map_err(bad)?;
    let mut beside: Vec<_> = real.parent().and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && is_library(p)).collect();
    beside.sort();
    let mut all = String::new();
    let mut bytes = 0;
    for file in std::iter::once(&real).chain(&beside) {
        bytes += file.metadata().map_err(bad)?.len();
        all += &format!("{} {}\n", file.file_name().unwrap_or_default().to_string_lossy(), hashed(file).map_err(bad)?);
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Exact { name, sha256: sha(all.as_bytes()), bytes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::ops::Range;

    thread_local! {
        /// How many files were written, and which of them can't be. All from one on are as if the power went off.
        static BREAKS: RefCell<(usize, Range<usize>)> = const { RefCell::new((0, 0..0)) };
    }

    pub fn may_break(path: &Path) -> Result<(), String> {
        let breaks = BREAKS.with_borrow_mut(|(n, which)| {
            *n += 1;
            which.contains(&(*n - 1))
        });
        if breaks { Err(format!("{} can't be written: a test breaks it.", display(path))) } else { Ok(()) }
    }

    fn breaking<T>(which: Range<usize>, run: impl FnOnce() -> T) -> T {
        BREAKS.set((0, which));
        let result = run();
        BREAKS.set((0, 0..0));
        result
    }

    /// Each file that can't be written, alone and with all after it, for a command that writes so many.
    fn all_breaks(writes: usize) -> impl Iterator<Item = Range<usize>> {
        (0..=writes).flat_map(|n| [n..n + 1, n..usize::MAX])
    }

    fn options(all: &[(&str, &str)]) -> Options {
        all.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    struct World {
        _dir: tempfile::TempDir,
        home: Home,
    }

    impl World {
        fn new(own: &[(&str, &str)]) -> World {
            let dir = tempfile::tempdir().unwrap();
            let home = Home::new(dir.path().join("home"));
            let file = |name: &str| dir.path().join(name);
            home.setup(&Own { server: "s".into(), program: file("p"), model: file("m"), port: 1, options: options(own) }).unwrap();
            World { _dir: dir, home }
        }
        fn apply(&self, planned: &[(&str, &str)], tuned: &[(&str, &str)]) -> Result<(), String> {
            let settings = self.home.settings()?;
            let mut all = self.now().yours;
            all.extend(options(planned).into_iter().chain(options(tuned)));
            let change = Change { planned: options(planned), tuned: options(tuned), identity: Identity::default(), measured: Measured::default() };
            self.home.apply(&settings, &all, change)
        }
        /// As the user would, by hand.
        fn edit(&self, change: impl FnOnce(&mut Options)) {
            let mut own = self.home.settings().unwrap().own;
            change(&mut own.options);
            std::fs::write(self.home.file(SETTINGS), serde_json::to_string(&own).unwrap()).unwrap();
        }
        fn has(&self) -> Options {
            self.home.settings().unwrap().own.options
        }
        fn now(&self) -> Now {
            let program = Program { build: "1".into(), options: vec![vec!["a".into(), "also-a".into()], vec!["b".into()]], ..Program::default() };
            self.home.now(&self.home.settings().unwrap(), &program).unwrap()
        }
    }

    /// There can be a key in the settings, and some keep them elsewhere with a link to them.
    #[cfg(unix)]
    #[test]
    fn a_link_stays_one_and_nobody_else_can_read_a_copy() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let w = World::new(&[("api-key", "secret")]);
        let (file, real) = (w.home.file(SETTINGS), w._dir.path().join("dotfiles.json"));
        std::fs::rename(&file, &real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&real, &file).unwrap();
        w.apply(&[("a", "1")], &[]).unwrap();
        assert!(file.is_symlink() && std::fs::read_to_string(&real).unwrap().contains("\"a\""));
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&real), 0o640);
        for made in std::fs::read_dir(file.parent().unwrap()).unwrap().map(|e| e.unwrap().path()) {
            assert!(made.is_dir() || made == file || made == w.home.file(LOCK) || mode(&made) == 0o600, "{}", made.display());
        }
        w.home.undo().unwrap();
        assert!(file.is_symlink() && !std::fs::read_to_string(&real).unwrap().contains("\"a\""));
    }

    /// Q22 and Q24: wherever an apply breaks off, a step that did not happen says nothing about what the user does later.
    #[test]
    fn an_apply_that_broke_off_never_counts() {
        const WRITES: usize = 4;
        for which in all_breaks(WRITES) {
            let w = World::new(&[("mine", "1")]);
            w.apply(&[("a", "1")], &[]).unwrap();
            let before = w.has();
            let done = breaking(which.clone(), || w.apply(&[("a", "1")], &[("b", "1")]));
            assert_eq!(done.is_ok(), which.start == WRITES, "{which:?} {done:?}");
            let arrived = w.has() != before;
            // Only the last file is written after the settings, and then the user hears that they are there.
            assert_eq!(arrived, which.start >= WRITES - 1, "{which:?}");
            assert_eq!(done.is_err_and(|e| e.contains("The new settings are in server.json")), which.start == WRITES - 1);
            let tuned = |yes: bool| if yes { options(&[("b", "1")]) } else { Options::new() };
            assert_eq!(w.now(), Now { yours: options(&[("mine", "1")]), tuned: tuned(arrived), taken_out: vec![] }, "{which:?}");

            w.edit(|o| drop(o.insert("more".into(), "2".into())));
            let now = w.now();
            assert!(now.taken_out.is_empty(), "{which:?} {now:?}");
            assert_eq!(now.tuned, tuned(which.start == WRITES), "{which:?}");
            assert!(now.yours.contains_key("mine") && now.yours.contains_key("more") && !now.yours.contains_key("a"), "{which:?} {now:?}");
            // The next one works, and is undone to the byte.
            let own = w.home.bytes().unwrap();
            w.apply(&[("a", "3")], &[]).unwrap();
            w.home.undo().unwrap();
            assert!(w.home.bytes().unwrap() == own && w.now() == now, "{which:?}");
        }
    }

    /// The same for an undo.
    #[test]
    fn a_step_whose_undo_broke_off_never_counts() {
        const WRITES: usize = 3;
        for (which, again) in all_breaks(WRITES).flat_map(|which| [(which.clone(), false), (which, true)]) {
            let w = World::new(&[("mine", "1")]);
            w.apply(&[("a", "1")], &[]).unwrap();
            let before = w.home.bytes().unwrap();
            w.apply(&[("a", "1")], &[("b", "1")]).unwrap();
            let done = breaking(which.clone(), || w.home.undo());
            let arrived = w.home.bytes().unwrap() == before;
            assert_eq!((arrived, done.is_ok()), (which.start >= WRITES - 1, which.start >= WRITES - 1), "{which:?} {done:?}");
            assert_eq!(w.now().tuned.contains_key("b"), !arrived, "{which:?}");
            // As long as nobody edits the file, it can be tried again.
            if again {
                w.home.undo().unwrap();
                assert_eq!(w.home.bytes().unwrap() == before, !arrived, "{which:?}");
                continue;
            }
            w.edit(|o| drop(o.insert("more".into(), "2".into())));
            let now = w.now();
            assert!(now.taken_out.is_empty(), "{which:?} {now:?}");
            assert_eq!(now.yours.contains_key("b") || now.tuned.contains_key("b"), !arrived, "{which:?} {now:?}");
            // Only where the power went off after the mark, it can't be known whose it is.
            assert_eq!(now.yours.contains_key("b"), which == (1..usize::MAX), "{which:?} {now:?}");
            assert!(now.yours.contains_key("mine") && now.yours.contains_key("more") && !now.yours.contains_key("a"), "{which:?} {now:?}");
            assert!(w.home.undo().unwrap_err().contains("You edited server.json"));
        }
    }

    /// Q24.
    #[test]
    fn what_you_took_out_stays_out_until_you_set_it_again() {
        let w = World::new(&[]);
        w.apply(&[("a", "1"), ("b", "1")], &[]).unwrap();
        w.edit(|o| drop(o.remove("a")));
        assert_eq!(w.now().taken_out, ["a"]);
        // Over later steps, and when they are undone.
        w.apply(&[("b", "2")], &[]).unwrap();
        w.apply(&[("b", "2")], &[("c", "1")]).unwrap();
        assert_eq!(w.now(), Now { yours: options(&[]), tuned: options(&[("c", "1")]), taken_out: vec!["a".into()] });
        // Tuning took this one away again, which is not what the user did.
        w.apply(&[], &[("c", "1")]).unwrap();
        assert_eq!(w.now().taken_out, ["a"]);
        for _ in 0..2 {
            w.home.undo().unwrap();
            assert_eq!(w.now().taken_out, ["a"]);
        }
        // Under whichever name it is set again, it is the user's, also after a further step.
        for name in ["a", "also-a"] {
            w.edit(|o| drop(o.insert(name.into(), "1".into())));
            w.apply(&[("b", name)], &[]).unwrap();
            assert_eq!(w.now(), Now { yours: options(&[(name, "1")]), ..Now::default() });
            w.edit(|o| drop(o.remove(name)));
            assert_eq!(w.now().taken_out, ["a"]);
        }
        // One that was only changed counts as well once it is gone.
        w.edit(|o| drop(o.insert("b".into(), "9".into())));
        w.apply(&[], &[("c", "2")]).unwrap();
        w.edit(|o| drop(o.remove("b")));
        assert_eq!(w.now().taken_out, ["a", "b"]);
        // What is set after a yes is not out any more.
        w.apply(&[], &[("a", "5")]).unwrap();
        assert_eq!(w.now(), Now { yours: options(&[]), tuned: options(&[("a", "5")]), taken_out: vec!["b".into()] });
        // Also not once a later step drops it, since that is not what the user did.
        w.apply(&[("c", "3")], &[]).unwrap();
        assert!(!w.has().contains_key("a") && w.now().taken_out == ["b"], "{:?}", w.now());
    }

    /// Q22 and Q24: it counts too if the file has the same bytes again as before the step, whatever comes after that.
    #[test]
    fn what_you_took_out_right_after_an_apply_stays_out() {
        const WRITES: usize = 4;
        // Files from before there was a mark for a step that is pending have none.
        for (which, marked) in all_breaks(WRITES).flat_map(|which| [(which.clone(), true), (which, false)]) {
            let w = World::new(&[("mine", "1")]);
            let applied = w.home.file(APPLIED);
            let settings = |bytes: &[u8]| std::fs::write(w.home.file(SETTINGS), bytes).unwrap();
            w.apply(&[("a", "1")], &[]).unwrap();
            let before = w.home.bytes().unwrap();
            w.apply(&[("a", "2")], &[("b", "1")]).unwrap();
            let after = w.home.bytes().unwrap();
            if !marked {
                let mut all: Value = serde_json::from_slice(&std::fs::read(&applied).unwrap()).unwrap();
                all["steps"].as_array_mut().unwrap().iter_mut().for_each(|s| drop(s.as_object_mut().unwrap().remove("pending").unwrap()));
                std::fs::write(&applied, all.to_string()).unwrap();
            }
            settings(&before);
            // The user also put the old value back.
            let edited = Now { yours: options(&[("a", "1"), ("mine", "1")]), tuned: Options::new(), taken_out: vec!["b".into()] };
            let undo_says_so = || {
                let (now, notes) = (w.home.bytes().unwrap(), std::fs::read(&applied).unwrap());
                let why = w.home.undo().unwrap_err();
                assert!(why.starts_with("server.json already is as it was before the last apply"), "{which:?} {why}");
                assert!(w.home.bytes().unwrap() == now && std::fs::read(&applied).unwrap() == notes && w.now() == edited, "{which:?}");
            };
            assert_eq!(w.now(), edited, "{which:?}");
            undo_says_so();
            // Whether or not the next one breaks off, and once it is undone.
            let done = breaking(which.clone(), || w.apply(&[], &[("c", "1")]));
            assert_eq!(done.is_ok(), which.start == WRITES, "{which:?} {done:?}");
            assert_eq!((w.has().contains_key("c"), w.now().taken_out), (which.start >= WRITES - 1, edited.taken_out.clone()), "{which:?}");
            if w.has().contains_key("c") {
                w.home.undo().unwrap();
            }
            assert!(w.home.bytes().unwrap() == before, "{which:?}");
            undo_says_so();
            // With all of it back in place, both steps can be undone.
            settings(&after);
            assert_eq!((w.now().tuned, w.now().taken_out), (options(&[("b", "1")]), vec![]), "{which:?}");
            w.home.undo().unwrap();
            assert!(w.home.bytes().unwrap() == before && w.now().yours == options(&[("mine", "1")]), "{which:?}");
            w.home.undo().unwrap();
            assert!(w.has() == options(&[("mine", "1")]) && w.now().taken_out.is_empty(), "{which:?}");
        }
    }

    /// Q22: without a new `server.json`, the old notes still belong to the old one.
    #[test]
    fn a_setup_that_fails_keeps_what_was_applied() {
        // It sets the notes aside, writes the settings, and only puts the notes back if that failed.
        for which in all_breaks(1) {
            let w = World::new(&[]);
            let own = w.home.settings().unwrap().own;
            w.apply(&[("a", "1")], &[]).unwrap();
            let (settings, notes) = (w.home.bytes().unwrap(), std::fs::read(w.home.file(APPLIED)).unwrap());
            std::fs::remove_file(w.home.file(SETTINGS)).unwrap();
            let why = breaking(which.clone(), || w.home.setup(&own)).unwrap_err();
            assert!(!w.home.file(SETTINGS).exists(), "{which:?}");
            if which == (1..usize::MAX) {
                let aside = std::fs::read_dir(&w.home.folder).unwrap().map(|e| e.unwrap().path()).find(|p| display(p).contains("applied-")).unwrap();
                assert!(why.contains(&display(&aside)) && std::fs::read(&aside).unwrap() == notes, "{why}");
                std::fs::rename(aside, w.home.file(APPLIED)).unwrap();
            }
            assert!(std::fs::read(w.home.file(APPLIED)).unwrap() == notes, "{which:?} {why}");
            std::fs::write(w.home.file(SETTINGS), settings).unwrap();
            assert!(w.now().yours.is_empty(), "{which:?}");
            w.home.undo().unwrap();
            assert!(w.has().is_empty(), "{which:?}");
        }
        // A path that can't stand in the file is found before anything is moved.
        #[cfg(unix)]
        {
            let w = World::new(&[]);
            let program = PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"/\xff"));
            let own = Own { program, ..w.home.settings().unwrap().own };
            w.apply(&[("a", "1")], &[]).unwrap();
            std::fs::remove_file(w.home.file(SETTINGS)).unwrap();
            assert!(w.home.setup(&own).is_err() && w.home.file(APPLIED).exists());
        }
    }

    /// Q22: the notes that a setup set aside point to copies that are still there, also if the new settings are the same.
    #[test]
    fn an_undo_leaves_the_copies_of_an_earlier_setup() {
        let w = World::new(&[]);
        let copies = || -> BTreeMap<PathBuf, Vec<u8>> {
            std::fs::read_dir(w.home.file(UNDO)).unwrap().map(|e| e.unwrap().path()).map(|p| (p.clone(), std::fs::read(p).unwrap())).collect()
        };
        let own = w.home.settings().unwrap().own;
        w.apply(&[("a", "1")], &[]).unwrap();
        let (settings, old) = (w.home.bytes().unwrap(), copies());
        assert_eq!(old.len(), 1);
        std::fs::remove_file(w.home.file(SETTINGS)).unwrap();
        let aside = w.home.setup(&own).unwrap().unwrap();
        w.apply(&[("a", "1")], &[]).unwrap();
        assert_eq!(copies().len(), 2);
        w.home.undo().unwrap();
        assert!(copies() == old);
        // So whoever wants the old files back can also undo what they say.
        std::fs::rename(aside, w.home.file(APPLIED)).unwrap();
        std::fs::write(w.home.file(SETTINGS), settings).unwrap();
        w.home.undo().unwrap();
        assert!(w.has().is_empty() && copies().is_empty());
    }

    #[test]
    fn the_lock_is_free_again_at_once() {
        let w = World::new(&[]);
        let lock = w.home.lock().unwrap();
        assert!(w.home.lock().is_err());
        // As a program that is being started right then would have it.
        let _child = lock.0.try_clone().unwrap();
        drop(lock);
        w.home.lock().unwrap();
    }

    /// Q23: what was measured says nothing about a file that is another one by now.
    #[test]
    fn a_recheck_is_only_noted_for_the_settings_that_it_measured() {
        let w = World::new(&[]);
        w.apply(&[("a", "1")], &[]).unwrap();
        let settings = w.home.settings().unwrap();
        let checked = |build: &str| Identity { build: build.into(), ..Identity::default() };
        w.home.rechecked(&settings, checked("2")).unwrap();
        assert_eq!(w.home.last(&settings).unwrap().unwrap().rechecked, Some(checked("2")));
        // Another step came meanwhile, or the user edited the file.
        w.apply(&[("a", "2")], &[]).unwrap();
        for _ in 0..2 {
            let applied = std::fs::read(w.home.file(APPLIED)).unwrap();
            assert!(w.home.rechecked(&settings, checked("3")).unwrap_err().contains("edited meanwhile"));
            assert_eq!(std::fs::read(w.home.file(APPLIED)).unwrap(), applied);
            w.edit(|o| drop(o.insert("b".into(), "1".into())));
        }
    }
}
