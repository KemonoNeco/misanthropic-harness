//! The tool, and one run of a script from the rights that it is given to when they are taken back.

use crate::programs::{self, over_by, Started, SLACK};
use crate::rights::{on_file, split, Reach};
use crate::windows::{names, Container, Letter, Stop};
use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::settings::{display, native, Paths, Settings};
use misan_harness::tools::{args, blocking, Access, Output, Plan, Spec, Tool};
use misan_plugin_undo::{Kept, Store, Watched};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

const NAME: &str = "Script";
/// The time that a script gets unless the call names another one, and the most.
const SECONDS: (u64, u64) = (120, 600);
/// The most that a script can say, and the most of it that the model reads.
const MOST_SAID: u64 = 50_000_000;
const SHOWN: usize = 30_000;
/// How long a script waits for another one to end.
const WAITS: Duration = Duration::from_secs(600);
/// The variables that a script gets as they are. All others may be private.
const ENV: &[&str] = &[
    "SystemRoot", "windir", "SystemDrive", "ComSpec", "PATH", "PATHEXT", "OS", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "ProgramFiles",
    "ProgramFiles(x86)", "ProgramW6432", "ProgramData", "LANG", "TZ",
];
/// And those that lead to its own folder instead of the user's.
const HOMES: &[&str] = &["TEMP", "TMP", "USERPROFILE", "HOME", "APPDATA", "LOCALAPPDATA"];

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Language {
    PowerShell,
    Python,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    language: Language,
    script: String,
    folder: Option<String>,
    seconds: Option<u64>,
}

pub struct Script {
    spec: Spec,
    own: PathBuf,
    drafts: PathBuf,
    store: Store,
}

impl Script {
    pub fn new(own: PathBuf, drafts: PathBuf, store: Store) -> Script {
        let text = format!(
            "Runs a script inside a fence. It works in one folder, reaches nothing else and no network, and needs no question where you may \
             change files. What it changes can be put back. Prefer it to a command for work on files that needs neither the network nor \
             other folders, such as sorting, renaming, converting or counting.\n\
             - Without a folder, it works in {}, which is yours for this session.\n\
             - The folder is the root of a drive of its own while the script runs, and the current folder. Use relative paths.\n\
             - Files over 1 MB can be moved, deleted or replaced, but not written into. Files with keys are not there for it. .git, files \
             that tell agents or programs what to do, folders in PATH with programs, and files with a second name elsewhere can only be read.\n\
             - Programs that the user installed for themselves alone can't be started, apart from Python.",
            display(&drafts)
        );
        let schema = json!({
            "type": "object",
            "properties": {
                "language": {"type": "string", "enum": ["powershell", "python"]},
                "script": {"type": "string", "description": "The text of the script"},
                "folder": {"type": "string", "description": "The folder to work in, as narrow as possible. In others than your working folders, the user is asked"},
                "seconds": {"type": "integer", "description": format!("How long it may take, {} at most. {} if not given", SECONDS.1, SECONDS.0)}
            },
            "required": ["language", "script"],
            "additionalProperties": false
        });
        Script { spec: Spec::new(NAME, &text, schema), own, drafts, store }
    }
}

impl Tool for Script {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: Args = args(NAME, input)?;
        let paths = match &a.folder {
            Some(f) => Paths::of(project, [f.as_str()])?,
            None => Paths::of(project, [display(&self.drafts).as_str()])?,
        };
        if !paths.real()[0].is_dir() {
            return Err(format!("There is no folder {}.", display(&paths.real()[0])));
        }
        let seconds = a.seconds.unwrap_or(SECONDS.0);
        if !(1..=SECONDS.1).contains(&seconds) {
            return Err(format!("A script gets between 1 and {} seconds.", SECONDS.1));
        }
        Ok(Plan { timeout_ms: None, ..Access::Within(paths).into() })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let a = match args::<Args>(NAME, job.input()) {
            Ok(a) => a,
            Err(e) => return Box::pin(async { Output::error(e) }),
        };
        let run = Run {
            own: self.own.clone(),
            folder: job.paths()[0].clone(),
            is_draft: job.paths()[0].starts_with(&self.drafts),
            store: self.store.clone(),
            settings: job.shared_settings(),
            started: started(),
            args: a,
            ended: Arc::default(),
        };
        // If nobody waits for the result any more, the script is stopped, and its rights are still taken back.
        let ends = Ends(run.ended.clone());
        Box::pin(async move {
            let out = blocking(move || {
                let _job = job;
                run.go().unwrap_or_else(|e| Output::error(format!("The script did not run: {e}.")))
            })
            .await;
            drop(ends);
            out
        })
    }
}

/// Whether nobody waits any more, and how to stop what runs.
#[derive(Default)]
struct Ended {
    over: bool,
    stop: Option<Stop>,
}

struct Ends(Arc<Mutex<Ended>>);

impl Drop for Ends {
    fn drop(&mut self) {
        let mut e = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        e.over = true;
        if let Some(stop) = &e.stop {
            stop.stop();
        }
    }
}

struct Run {
    own: PathBuf,
    folder: PathBuf,
    is_draft: bool,
    store: Store,
    settings: Arc<Settings>,
    started: Started,
    args: Args,
    ended: Arc<Mutex<Ended>>,
}

/// What has to be undone after a script, saved before anything is done. If the program is cut off, the next one does it.
#[derive(Serialize, Deserialize)]
struct Open {
    container: String,
    letter: char,
    folder: PathBuf,
    /// Where else files are that got rights.
    kept: Option<PathBuf>,
    /// The step in the undo store, and the project that says which files are not for scripts.
    #[serde(default)]
    step: Option<(u64, PathBuf)>,
    /// When the script is over at the latest.
    #[serde(default)]
    until: Option<SystemTime>,
    /// The programs that it had to leave as they are. With this, the time of the file says when the program was last seen.
    #[serde(default)]
    started: Option<Started>,
}

impl Open {
    fn at(own: &Path) -> PathBuf {
        own.join("open.json")
    }

    fn save(&self, own: &Path) -> io::Result<()> {
        std::fs::write(Self::at(own), serde_json::to_vec(self)?)
    }

    /// Says that the program is still there.
    fn beat(own: &Path) {
        let _ = File::options().write(true).open(Self::at(own)).and_then(|f| f.set_modified(SystemTime::now()));
    }

    /// Takes all rights back. Only once nothing of the script runs any more. The list of what is open stays until [`Open::over`].
    fn close(&self) -> io::Result<()> {
        let container = Container::new(&self.container)?;
        let mut failed = None;
        let mut left: Vec<_> = [Some(self.folder.clone()), self.kept.clone()].into_iter().flatten().collect();
        while let Some(path) = left.pop() {
            let Ok(kind) = std::fs::symlink_metadata(&path) else { continue };
            // What a link leads to never got rights, and is not asked about.
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                left.extend(std::fs::read_dir(&path).into_iter().flatten().flatten().map(|e| e.path()));
            }
            // It may be gone by now.
            if let Some(e) = container.revoke(&path).err().filter(|_| path.exists()) {
                failed = Some(io::Error::other(format!("rights to {} could not be taken back: {e}", display(&path))));
            }
        }
        // The id counts for nothing without a container that has it, and none gets this name again.
        container.forget();
        Letter::clear(self.letter, &self.folder);
        failed.map_or(Ok(()), Err)
    }

    /// Nothing is left to do, also not to look at what the script did.
    fn over(own: &Path) -> io::Result<()> {
        std::fs::remove_file(Self::at(own))
    }
}

/// Only one script runs at a time, in all programs that use this folder. Else two could change the rights of a file at once, and an
/// undo of one would hold what the other did. The error is [`io::ErrorKind::WouldBlock`] only if another one still runs.
fn alone(own: &Path, store: &Store, most: Duration, over: impl Fn() -> bool) -> io::Result<File> {
    let file = File::options().create(true).truncate(false).write(true).open(own.join("lock"))?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
            _ if over() => return Err(io::Error::other("it was stopped")),
            _ if start.elapsed() > most => return Err(io::Error::new(io::ErrorKind::WouldBlock, "another script still runs")),
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let seen = std::fs::metadata(Open::at(own)).and_then(|m| m.modified()).ok();
    if let Ok(text) = std::fs::read(Open::at(own)) {
        match serde_json::from_slice::<Open>(&text) {
            Ok(open) => {
                let closed = open.close();
                if let Some((id, project)) = &open.step {
                    let until = open.until.map(|u| over_by(u, seen.filter(|_| open.started.is_some())));
                    let text = finish(store, *id, project, &open, until);
                    let mut file = File::options().create(true).append(true).open(own.join(TOLD))?;
                    io::Write::write_all(&mut file, text.as_bytes())?;
                }
                Open::over(own)?;
                closed?;
            }
            // Cut off while it was written, so nothing was done yet.
            Err(_) => std::fs::remove_file(Open::at(own))?,
        }
    }
    Ok(file)
}

/// What the user has to know about a script that was cut off with its program.
const TOLD: &str = "told.txt";

/// Tells it once.
pub fn told(own: &Path) -> Option<String> {
    let text = std::fs::read_to_string(own.join(TOLD)).ok()?;
    std::fs::remove_file(own.join(TOLD)).ok().map(|()| text)
}

/// Does what comes after a script whose program was cut off.
fn finish(store: &Store, id: u64, project: &Path, open: &Open, until: Option<SystemTime>) -> String {
    let watched = match store.cut_off(id) {
        Ok(Some(w)) => w,
        Ok(None) => return String::new(),
        Err(e) => return format!("A script was cut off, and what it did is not known: {e}.\n"),
    };
    // The rules of that session are gone, but not what is never for scripts.
    let Ok(settings) = Settings::new(project) else { return format!("A script was cut off in {}, which is gone.\n", display(project)) };
    // As it was then. The user can have made and activated a virtual environment since.
    let started = open.started.clone().unwrap_or_else(started);
    let done = sum_up(watched, |p| settings.stays_as_it_is(p) || started.holds(&open.folder, p), until);
    let also = if done.is_empty() { String::new() } else { format!("\n\n{}", may_be_theirs(open.started.is_some())) };
    format!("A script was cut off when the program ended.{done}{also}\n")
}

/// What nobody can tell apart from the work of the script. An older version did not note when the program was last seen.
fn may_be_theirs(is_seen: bool) -> String {
    let time = if is_seen { format!("{} seconds", SLACK.as_secs()) } else { "minutes".into() };
    format!("Changes that the user made in the first {time} after that can be among these.")
}

/// Moves away what a script must not make, and notes the rest. Gives what is to be said about that.
fn sum_up(watched: Watched, stays: impl Fn(&Path) -> bool, until: Option<SystemTime>) -> String {
    let (id, mut text) = (watched.id(), String::new());
    // First, whatever fails later.
    let (taken, left) = watched.take(stays, until);
    if !taken.is_empty() {
        let all: Vec<_> = taken.iter().map(|(p, to)| format!("{} (now {})", display(p), display(to))).collect();
        text += &format!("\n\nThese appeared while it ran and were taken away again, since only the user may allow such files: {}. Nothing deletes them there.", all.join(", "));
    }
    for (path, e) in left {
        text += &format!("\n\n{} appeared since it began. Only the user may allow such a file, and it is still there: {e}. Tell the user.", display(&path));
    }
    match watched.done_by(until) {
        Ok(Some(step)) => text += &format!("\n\nIt changed {} files. Step {id} for an undo.", step.changed().len()),
        Ok(None) => {}
        Err(e) => text += &format!("\n\nWhat it changed could not be noted, so there is no undo: {e}."),
    }
    text
}

/// Whether a script can be fenced on this computer.
pub fn try_out(folder: &Path, store: &Store) -> io::Result<()> {
    try_with(folder, store, Container::new)
}

fn try_with(folder: &Path, store: &Store, make: fn(&str) -> io::Result<Container>) -> io::Result<()> {
    let own = folder.join("own");
    std::fs::create_dir_all(&own)?;
    let _lock = match alone(&own, store, Duration::ZERO, || false) {
        Ok(lock) => lock,
        // One runs in another program, so it works here.
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
        Err(e) => return Err(e),
    };
    let place = tempfile_in(&own)?;
    let test = place.0.join("in");
    std::fs::create_dir(&test)?;
    let secret = place.0.join("out.txt");
    std::fs::write(&secret, "secret")?;
    let inside = Inside::with(&own, &test, None, None, None, make)?;
    let said = place.0.join("said.txt");
    let line = format!("cmd.exe /d /c echo a> a.txt & type \"{}\"", native(&secret).display());
    let ran = inside.start(&line, &test, &place.0, &said).and_then(|r| r.wait(Duration::from_secs(20)));
    let mut inside = inside;
    inside.end()?;
    ran?;
    let text = std::fs::read_to_string(&said).unwrap_or_default();
    if !test.join("a.txt").exists() || text.contains("secret") {
        return Err(io::Error::other("a script could not write into its folder, or read a file outside of it"));
    }
    Ok(())
}

/// A folder that is removed when this is dropped.
struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tempfile_in(own: &Path) -> io::Result<Place> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let place = own.join(format!("run-{}-{now}", std::process::id()));
    std::fs::create_dir(&place)?;
    Ok(Place(place))
}

/// A container with its folder as a drive.
struct Inside {
    own: PathBuf,
    open: Open,
    container: Container,
    letter: Option<Letter>,
}

impl Inside {
    /// The rights to the folder itself and what is made in it.
    fn new(own: &Path, folder: &Path, kept: Option<PathBuf>, step: Option<(u64, PathBuf)>, ends: Option<(SystemTime, Started)>) -> io::Result<Inside> {
        Self::with(own, folder, kept, step, ends, Container::new)
    }

    fn with(own: &Path, folder: &Path, kept: Option<PathBuf>, step: Option<(u64, PathBuf)>, ends: Option<(SystemTime, Started)>, make: fn(&str) -> io::Result<Container>) -> io::Result<Inside> {
        let letter = Letter::new(folder)?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let (until, started) = ends.unzip();
        let container = format!("misan-{}-{now}", std::process::id());
        let open = Open { container, letter: letter.letter(), folder: folder.into(), kept, step, until, started };
        open.save(own)?;
        let container = make(&open.container).inspect_err(|_| {
            // Nothing got rights yet.
            let _ = Open::over(own);
        })?;
        let inside = Inside { own: own.into(), open, container, letter: Some(letter) };
        inside.container.grant(folder, Reach::Stays)?;
        Ok(inside)
    }

    /// `home` stands in for the folders of the user. Windows wants one of them to start anything in a container.
    fn start(&self, line: &str, home: &Path, place: &Path, said: &Path) -> io::Result<crate::windows::Running> {
        let nothing = place.join("nothing");
        std::fs::write(&nothing, "")?;
        let out = File::create(said)?;
        let root = self.letter.as_ref().map(Letter::root).unwrap_or_default();
        let mut env: Vec<_> = std::env::vars_os().filter(|(n, _)| ENV.iter().any(|e| n.eq_ignore_ascii_case(e))).collect();
        env.extend(HOMES.iter().map(|n| (n.into(), native(home).into_os_string())));
        env.push(("PYTHONDONTWRITEBYTECODE".into(), "1".into()));
        self.container.start(line.as_ref(), &root, &env, &File::open(nothing)?, &out)
    }

    /// What the script did is still to be looked at. If the program ends before that, the next one does it.
    fn close(mut self) -> io::Result<()> {
        let Some(letter) = self.letter.take() else { return Ok(()) };
        drop(letter);
        self.open.close()
    }

    /// Also for one that did not begin, so that nothing is to be looked at.
    fn end(&mut self) -> io::Result<()> {
        let Some(letter) = self.letter.take() else { return Ok(()) };
        drop(letter);
        let closed = self.open.close();
        Open::over(&self.own)?;
        closed
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        // The next script tries again.
        let _ = self.end();
    }
}

impl Run {
    fn over(&self) -> bool {
        self.ended.lock().unwrap_or_else(PoisonError::into_inner).over
    }

    /// What the script must not change, but only read, if at all.
    fn stays(&self, path: &Path) -> bool {
        self.settings.stays_as_it_is(path) || self.started.holds(&self.folder, path)
    }

    fn python(&self) -> io::Result<PathBuf> {
        let mut open = self.settings.folders().all();
        open.extend([self.settings.project().to_path_buf(), self.folder.clone()]);
        let plain = |p: &Path| PathBuf::from(display(p).to_lowercase());
        let open: Vec<_> = open.iter().map(|f| plain(f)).collect();
        python(&self.own, |p| open.iter().any(|f| plain(p).starts_with(f)))
    }

    fn go(self) -> io::Result<Output> {
        let _lock = alone(&self.own, &self.store, WAITS, || self.over())?;
        let python = if self.args.language == Language::Python { Some(self.python()?) } else { None };
        // What is made in the folder for drafts is of no worth to the user.
        let watched = if self.is_draft {
            None
        } else {
            Some(self.store.watch("A script", std::slice::from_ref(&self.folder), |p| self.stays(p))?)
        };
        let (inside, held, place, given) = match self.ready(watched.as_ref()) {
            Ok(ready) => ready,
            Err(e) => {
                // It never ran, so no step is to say that it changed something.
                let _ = watched.map(Watched::done);
                let _ = Open::over(&self.own);
                return Err(e);
            }
        };
        let started = self.start(&inside, &place.0, &given, python.as_deref());
        let root = inside.letter.as_ref().map(Letter::root).unwrap_or_default();
        // Whatever happened, since its changes are there.
        let more = self.after(inside, held, watched);
        let (said, end) = started?;
        let mut text = said.replace(&*root.to_string_lossy(), &format!("{}\\", native(&self.folder).display()));
        text = text.trim_end().into();
        if text.is_empty() {
            text = "It wrote nothing.".into();
        }
        text += &more;
        Ok(match end {
            End::With(0) => Output::ok(text),
            End::With(code) => Output::error(format!("{text}\n\nIt ended with {code}.")),
            End::Stopped(why) => Output::error(format!("{text}\n\nIt was stopped, since {why}.")),
        })
    }

    /// Makes all that a script needs before it starts.
    fn ready(&self, watched: Option<&Watched>) -> io::Result<(Inside, Vec<(PathBuf, File)>, Place, PathBuf)> {
        let step = watched.map(|w| (w.id(), self.settings.project().to_path_buf()));
        // It ends with the program, and before that when its time is up. A little more, since that is not looked at all the time.
        let until = SystemTime::now() + Duration::from_secs(self.args.seconds.unwrap_or(SECONDS.0) + 60);
        let inside = Inside::new(&self.own, &self.folder, watched.map(Watched::place), step, Some((until, self.started.clone())))?;
        if self.is_draft {
            self.grant_drafts(&inside.container)?;
        }
        let held = watched.map(|w| self.grant(&inside.container, w)).transpose()?.unwrap_or_default();
        let place = tempfile_in(&self.own)?;
        let given = place.0.join("given");
        std::fs::create_dir(&given)?;
        inside.container.grant(&given, Reach::All)?;
        Ok((inside, held, place, given))
    }

    /// Takes the rights back and looks at what changed. Gives what is to be said about that.
    fn after(&self, inside: Inside, held: Vec<(PathBuf, File)>, watched: Option<Watched>) -> String {
        let mut text = String::new();
        // First, so that nothing of it changes files after they were looked at.
        if let Err(e) = inside.close() {
            text += &format!("\n\nAfter it, {e}.");
        }
        for (name, mut file) in held {
            if !name.exists() && File::create(&name).and_then(|mut to| io::copy(&mut file, &mut to)).is_err() {
                text += "\n\nThe old state of a large file could not be kept.";
            }
        }
        text += &watched.map(|w| sum_up(w, |p| self.stays(p), None)).unwrap_or_default();
        if let Err(e) = Open::over(&self.own) {
            text += &format!("\n\nThe list of what was open could not be removed: {e}. The next script looks at it again.");
        }
        text
    }

    /// Gives rights to what earlier scripts and the agent left there.
    fn grant_drafts(&self, container: &Container) -> io::Result<()> {
        let mut left = vec![self.folder.clone()];
        while let Some(folder) = left.pop() {
            for e in std::fs::read_dir(folder)? {
                let e = e?;
                let (path, kind) = (e.path(), e.file_type()?);
                if kind.is_symlink() || (kind.is_file() && names(&path)?.iter().any(|n| !n.starts_with(&self.folder))) {
                    continue;
                }
                container.grant(&path, Reach::All)?;
                if kind.is_dir() {
                    left.push(path);
                }
            }
        }
        Ok(())
    }

    /// Gives rights to each file that is there, but for those with keys.
    ///
    /// Rights belong to a file and not to one of its names, so a script that may delete it may do so under all of them. The kept
    /// states of large files are such names. They are returned with the open file, from which they can be made again.
    fn grant(&self, container: &Container, watched: &Watched) -> io::Result<Vec<(PathBuf, File)>> {
        let mut held = vec![];
        let holds = |folder: &Path| watched.skipped().iter().any(|s| s.starts_with(folder));
        for (path, kept) in watched.files() {
            let reach = match kept {
                Kept::Not => continue,
                // Moving it would move what is in there too.
                Kept::Folder if holds(path) => Reach::Stays,
                Kept::Folder => Reach::All,
                Kept::Copied | Kept::Linked => {
                    let on = on_file(names(path)?, &self.folder, self.store.folder(), |p| self.settings.stays_closed(p), |p| self.stays(p));
                    let Some((reach, kept)) = on else { continue };
                    for name in kept {
                        held.push((name, File::open(path)?));
                    }
                    reach
                }
            };
            container.grant(path, reach).map_err(|e| io::Error::other(format!("{}: {e}", display(path))))?;
        }
        // Its old state can be kept too, from a time when it was no such file.
        let is_closed = |path: &Path| names(path).map(|all| split(all, self.store.folder()).0.iter().any(|n| self.settings.stays_closed(n)));
        let mut left: Vec<_> = watched.skipped().iter().filter(|p| !self.settings.stays_closed(p)).cloned().collect();
        while let Some(path) = left.pop() {
            let kind = std::fs::symlink_metadata(&path)?;
            if kind.is_symlink() || self.settings.stays_closed(&path) || (kind.is_file() && is_closed(&path)?) {
                continue;
            }
            container.grant(&path, Reach::Read)?;
            if kind.is_dir() {
                left.extend(std::fs::read_dir(&path)?.flatten().map(|e| e.path()));
            }
        }
        Ok(held)
    }

    /// Gives what it said, and how it ended. An error means that it did not run.
    fn start(&self, inside: &Inside, place: &Path, given: &Path, python: Option<&Path>) -> io::Result<(String, End)> {
        let shown = |p: &Path| native(p).display().to_string();
        let (file, text, line) = match self.args.language {
            // Without the mark, PowerShell reads the file in an old code page.
            Language::PowerShell => (
                "script.ps1",
                format!("\u{feff}[Console]::OutputEncoding = [Text.Encoding]::UTF8\r\n{}", self.args.script),
                "powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File",
            ),
            Language::Python => ("script.py", self.args.script.clone(), ""),
        };
        let file = given.join(file);
        std::fs::write(&file, text)?;
        let line = match python {
            Some(p) => format!("\"{}\" -X utf8 \"{}\"", shown(p), shown(&file)),
            None => format!("{line} \"{}\"", shown(&file)),
        };
        let said = place.join("said.txt");
        Open::beat(&self.own);
        let running = inside.start(&line, given, place, &said)?;
        {
            let mut ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
            ended.stop = Some(running.stop());
            if ended.over {
                running.stop().stop();
            }
        }
        let end = Instant::now() + Duration::from_secs(self.args.seconds.unwrap_or(SECONDS.0));
        let mut beat = Instant::now();
        let how = loop {
            if Instant::now() >= beat {
                Open::beat(&self.own);
                beat = Instant::now() + Duration::from_secs(1);
            }
            match running.wait(Duration::from_millis(200)) {
                Ok(Some(code)) => break End::With(code),
                Err(e) => break End::Stopped(format!("Windows did not say how it goes on: {e}")),
                Ok(None) if std::fs::metadata(&said).is_ok_and(|m| m.len() > MOST_SAID) => break End::Stopped("it said too much".into()),
                Ok(None) if Instant::now() >= end => break End::Stopped("the time was up".into()),
                Ok(None) => {}
            }
        };
        drop(running);
        Ok((heard(&said).unwrap_or_else(|e| format!("What it said can't be read: {e}.")), how))
    }
}

enum End {
    With(u32),
    Stopped(String),
}

/// What the script said, or the beginning and the end of it. A script can make the file as large as it likes, so no more is read.
fn heard(file: &Path) -> io::Result<String> {
    let mut file = File::open(file)?;
    let size = file.metadata()?.len();
    let half = SHOWN as u64 / 2;
    let mut read = |from: u64, most: u64| -> io::Result<String> {
        file.seek(io::SeekFrom::Start(from))?;
        let mut part = vec![];
        file.by_ref().take(most).read_to_end(&mut part)?;
        // A character that was cut is left out.
        Ok(String::from_utf8_lossy(&part).trim_matches('\u{fffd}').into())
    };
    if size <= 2 * half {
        return read(0, 2 * half);
    }
    Ok(format!("{}\n\n[{} bytes left out]\n\n{}", read(0, half)?, size - 2 * half, read(size - half, half)?))
}

/// The folders that programs are started from now.
fn started() -> Started {
    Started::from(&std::env::var_os("PATH").unwrap_or_default())
}

/// The Python of the user, as a copy that every container may read. Theirs lies in a folder that is only for them, and stays as it is.
///
/// `is_open` says where agents may change files. The copy lasts, and what is in it runs in other folders too, so none is made from there.
fn python(own: &Path, is_open: impl Fn(&Path) -> bool) -> io::Result<PathBuf> {
    let none = || io::Error::other("Python is not installed. PowerShell is there");
    let found = programs::python(&std::env::var_os("PATH").unwrap_or_default(), "python.exe", &is_open)?;
    let home = programs::home(&found, own)?;
    if is_open(&home) || home.canonicalize().is_ok_and(|h| is_open(&h)) {
        return Err(io::Error::other("Python lies where agents may change files. PowerShell is there"));
    }
    let exe = home.join("python.exe");
    let time = exe.metadata().map_err(|_| none())?.modified()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let stamp = format!("{}\n{time}", display(&home));
    let copy = own.join("python");
    if std::fs::read_to_string(copy.join("from.txt")).is_ok_and(|s| s == stamp) {
        return Ok(copy.join("python.exe"));
    }
    if copy.exists() {
        std::fs::remove_dir_all(&copy)?;
    }
    std::fs::create_dir(&copy)?;
    // Before the files are there, so that they all get the right from the folder.
    Container::any()?.grant(&copy, Reach::ReadAll)?;
    let mut left = vec![(home, copy.clone())];
    while let Some((from, to)) = left.pop() {
        for e in std::fs::read_dir(&from)? {
            let e = e?;
            let (name, kind) = (e.file_name(), e.file_type()?);
            if kind.is_dir() && !["__pycache__", "test", "tests", "Doc"].iter().any(|n| name == *n) {
                std::fs::create_dir(to.join(&name))?;
                left.push((e.path(), to.join(name)));
            } else if kind.is_file() {
                std::fs::copy(e.path(), to.join(name))?;
            }
        }
    }
    std::fs::write(copy.join("from.txt"), stamp)?;
    Ok(copy.join("python.exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rights(folder: &Path) -> String {
        let out = std::process::Command::new("icacls").arg(native(folder)).arg("/T").output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn what_a_cut_off_program_left_is_taken_back_by_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let (own, folder) = (dir.path().join("own"), dir.path().canonicalize().unwrap().join("work"));
        std::fs::create_dir_all(folder.join("a/b")).unwrap();
        std::fs::create_dir(&own).unwrap();
        std::fs::write(folder.join("a/b/c.txt"), "c").unwrap();
        let before = rights(&folder);
        let mut inside = Inside::new(&own, &folder, None, None, None).unwrap();
        inside.container.grant(&folder.join("a/b/c.txt"), Reach::All).unwrap();
        let root = inside.letter.as_ref().unwrap().root();
        assert!(rights(&folder) != before && root.join("a/b/c.txt").exists());
        // As if the program had ended here.
        std::mem::forget(inside.letter.take());
        drop(inside);
        assert!(root.exists() && Open::at(&own).exists());
        let store = Store::open(&dir.path().join("undo")).unwrap();
        drop(alone(&own, &store, Duration::ZERO, || false).unwrap());
        assert!(!root.exists() && !Open::at(&own).exists());
        assert_eq!(rights(&folder), before);
    }

    /// Where Windows refuses the container, the reason is told, and nothing is left behind.
    #[test]
    fn a_container_that_is_refused_is_told_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("undo")).unwrap();
        let e = try_with(dir.path(), &store, |_| Err(io::Error::other("no containers here"))).unwrap_err();
        assert_eq!(e.to_string(), "no containers here");
        let left: Vec<_> = std::fs::read_dir(dir.path().join("own")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["lock"]);
        try_out(dir.path(), &store).unwrap();
    }

    /// Only a script that runs elsewhere shows that a fence works without trying it out.
    #[test]
    fn a_lock_that_can_not_be_opened_is_told_and_one_that_is_held_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let (own, store) = (dir.path().join("own"), Store::open(&dir.path().join("undo")).unwrap());
        std::fs::create_dir_all(own.join("lock")).unwrap();
        assert!(try_out(dir.path(), &store).is_err());
        std::fs::remove_dir(own.join("lock")).unwrap();
        let held = alone(&own, &store, Duration::ZERO, || false).unwrap();
        try_with(dir.path(), &store, |_| Err(io::Error::other("not asked for"))).unwrap();
        drop(held);
    }

    /// What was left can't be taken back: here, since the name of the container is none.
    #[test]
    fn rights_that_can_not_be_taken_back_are_told_at_the_next_start_and_do_not_stop_the_one_after() {
        let dir = tempfile::tempdir().unwrap();
        let (own, store) = (dir.path().join("own"), Store::open(&dir.path().join("undo")).unwrap());
        std::fs::create_dir(&own).unwrap();
        let open = Open { container: "x".repeat(300), letter: 'G', folder: dir.path().join("gone"), kept: None, step: None, until: None, started: None };
        open.save(&own).unwrap();
        assert!(try_out(dir.path(), &store).is_err());
        try_out(dir.path(), &store).unwrap();
    }

    /// The rights are taken back by then, but what the script made was not looked at yet.
    #[test]
    fn what_a_script_made_is_also_looked_at_if_the_program_ends_after_the_rights_are_back() {
        let dir = tempfile::tempdir().unwrap();
        let (own, folder) = (dir.path().join("own"), dir.path().canonicalize().unwrap().join("work"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir(&own).unwrap();
        let store = Store::open(&dir.path().join("undo")).unwrap();
        let watched = store.watch("A script", std::slice::from_ref(&folder), |_| false).unwrap();
        let inside = Inside::new(&own, &folder, Some(watched.place()), Some((watched.id(), folder.clone())), None).unwrap();
        std::fs::create_dir(folder.join(".claude")).unwrap();
        std::fs::write(folder.join(".claude/settings.json"), "{}").unwrap();
        inside.close().unwrap();
        drop(watched);
        drop(alone(&own, &store, Duration::ZERO, || false).unwrap());
        assert!(!folder.join(".claude").exists() && !Open::at(&own).exists());
        assert!(told(&own).unwrap().contains(".claude"));
    }
}
