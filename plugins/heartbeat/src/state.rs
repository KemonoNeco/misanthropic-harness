//! A file for each task, since the user agreed to it, and one text in the database for what holds for all of them.

use crate::OWN;
use misan_database::{random, Database, Error, Shared};
use misan_harness::layers::day;
use misan_harness::settings::display;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The name of the state in the database.
const NAME: &str = "heartbeat";
/// Where earlier versions kept it, and where one goes that can't be read.
const OLD: &str = "state.json";
const BROKEN: &str = "state.broken.json";
/// What came of rounds while the database was away.
const LATE: &str = "unsaved.json";
/// Steps that a log keeps.
const LOG: usize = 200;
/// What it did without a task, so that it does not come up with the same again.
const OWN_LOG: usize = 40;
/// Reports that wait. Someone who is away for weeks does not want all of them.
const REPORTS: usize = 20;

pub(crate) fn seconds(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub(crate) fn date(at: i64, utc_offset: i32) -> String {
    day(UNIX_EPOCH + Duration::from_secs(at.max(0) as u64), utc_offset)
}

pub(crate) fn cut(text: &str, most: usize) -> String {
    if text.len() <= most { text.into() } else { format!("{}…", &text[..text.floor_char_boundary(most)]) }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Open,
    /// It needs something from the user.
    Waiting,
    Done,
    Stopped,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Entry {
    /// Seconds since 1970 in UTC.
    pub at: i64,
    pub text: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Task {
    pub name: String,
    /// The user agreed to these four.
    pub goal: String,
    pub done_when: String,
    /// Where a round may change files. Without one, it only reads.
    pub folder: Option<PathBuf>,
    /// Whether a round may read web pages. It has no memory then.
    pub web: bool,
    pub every_hours: u32,
    /// A day such as 2026-12-24.
    pub due: Option<String>,
    pub status: Status,
    pub next: String,
    pub log: Vec<Entry>,
    pub next_at: i64,
    /// Rounds in a row that failed.
    pub failures: u32,
    /// A round began and did not end.
    pub running: bool,
    /// The log and the next step can hold text by others: rounds could read web pages at some time, or a conversation where others were
    /// heard changed them.
    pub had_web: bool,
}

impl Task {
    pub fn is_open(&self) -> bool {
        matches!(self.status, Status::Open | Status::Waiting)
    }

    pub(crate) fn note(&mut self, at: i64, text: &str) {
        self.log.push(Entry { at, text: text.trim().into() });
        self.log.drain(..self.log.len().saturating_sub(LOG));
    }

    /// Whether the log and the next step can hold text by others.
    pub fn by_others(&self) -> bool {
        self.web || self.had_web
    }

    /// `next` says whether the next step stands there too.
    pub(crate) fn line(&self, next: bool) -> String {
        let status = match self.status {
            Status::Open => "open",
            Status::Waiting => "waits for the user",
            Status::Done => "done",
            Status::Stopped => "stopped",
        };
        let due = self.due.iter().map(|d| format!(", due {d}")).collect::<String>();
        let next = if next { format!(" Next: {}", cut(&self.next, 200)) } else { String::new() };
        format!("- {} ({status}{due}): {}{next}", self.name, cut(&self.goal, 200))
    }

    /// What the user agreed to, and where it stands, with the last steps of the log.
    pub(crate) fn whole(&self, steps: usize, utc_offset: i32) -> String {
        let folder = self.folder.as_ref().map_or("none, so you only read".into(), |f| display(f));
        let due = self.due.iter().map(|d| format!("\nDue: {d}")).collect::<String>();
        let log = self.log[self.log.len().saturating_sub(steps)..].iter();
        let log: Vec<_> = log.map(|e| format!("- {}: {}", date(e.at, utc_offset), e.text)).collect();
        format!(
            "Goal: {}\nDone when: {}{due}\nFolder to change files in: {folder}\nWeb pages: {}\nNext step: {}\nLog, the newest last:\n{}",
            self.goal,
            self.done_when,
            if self.web { "yes" } else { "no" },
            self.next,
            if log.is_empty() { "nothing yet".into() } else { log.join("\n") }
        )
    }
}

/// Something that the user should hear.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Report {
    pub id: u64,
    pub at: i64,
    /// The name of the task, or [`OWN`](crate::OWN).
    pub about: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct State {
    /// When this was used first.
    pub began: i64,
    /// When the last round ended.
    pub last: i64,
    /// When the last one without a task ended.
    pub last_own: i64,
    /// What it did without a task.
    pub own: Vec<Entry>,
    pub own_running: bool,
    /// The day of the last things that it told without a task, and how many there were.
    pub told: (String, u32),
    pub reports: Vec<Report>,
    pub next_report: u64,
    /// The last round that ended, by a name that no other has.
    pub round: String,
}

/// How a round ended, as far as it goes into the state.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Over {
    pub round: String,
    pub at: i64,
    /// The day on the user's calendar.
    pub today: String,
    /// The name of the task, or [`OWN`].
    pub key: String,
    pub did: String,
    pub tell: Option<String>,
    /// How often in a day it may tell about what it did without a task.
    pub tells: u32,
}

impl Over {
    pub fn new(key: &str, at: i64, utc_offset: i32) -> Over {
        Over { round: random(), at, today: date(at, utc_offset), key: key.into(), ..Over::default() }
    }
}

impl State {
    pub fn first() -> State {
        State { began: seconds(SystemTime::now()), ..State::default() }
    }

    /// How often it may still tell something today without a task.
    pub fn left(&self, tells: u32, today: &str) -> u32 {
        tells.saturating_sub(if self.told.0 == today { self.told.1 } else { 0 })
    }

    /// Notes how a round ended, once.
    pub fn end(&mut self, over: &Over) {
        if self.round == over.round {
            return;
        }
        (self.round, self.last) = (over.round.clone(), over.at);
        if over.key != OWN {
            return over.tell.iter().for_each(|t| self.report(over.at, &over.key, t));
        }
        (self.last_own, self.own_running) = (over.at, false);
        match &over.tell {
            Some(t) if self.left(over.tells, &over.today) > 0 => {
                let before = if self.told.0 == over.today { self.told.1 } else { 0 };
                self.told = (over.today.clone(), before + 1);
                self.did(over.at, &format!("{} (The user was told.)", over.did));
                self.report(over.at, OWN, t);
            }
            _ => self.did(over.at, &over.did),
        }
    }

    pub fn did(&mut self, at: i64, text: &str) {
        self.own.push(Entry { at, text: text.trim().into() });
        self.own.drain(..self.own.len().saturating_sub(OWN_LOG));
    }

    pub fn report(&mut self, at: i64, about: &str, text: &str) {
        self.next_report += 1;
        self.reports.push(Report { id: self.next_report, at, about: about.into(), text: text.trim().into() });
        self.reports.drain(..self.reports.len().saturating_sub(REPORTS));
    }
}

pub(crate) struct Files {
    pub db: Database,
    folder: PathBuf,
    state: Shared,
}

/// Whether this can be the name of a task, and so of its file.
pub(crate) fn is_name(name: &str) -> bool {
    let fits = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    (1..=60).contains(&name.len()) && name.chars().all(fits) && !name.starts_with('-') && !["con", "prn", "aux", "nul"].contains(&name)
}

impl Files {
    /// The state of an earlier version is taken over once. Its file stays as it is.
    pub fn open(db: &Database, folder: &Path) -> io::Result<Files> {
        std::fs::create_dir_all(folder.join("tasks"))?;
        let folder = folder.canonicalize()?;
        // Kept until all is saved, so that an earlier version changes nothing meanwhile.
        let mut _alone = None;
        let state = db.shared(NAME, || {
            _alone = None;
            _alone = Some(lock(&folder).map_err(Error::Other)?);
            take_over(&folder)
        })?;
        Ok(Files { db: db.clone(), folder, state })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    fn file(&self, name: &str) -> Result<PathBuf, String> {
        if is_name(name) { Ok(self.folder.join("tasks").join(format!("{name}.json"))) } else { Err("A name has only a to z, 0 to 9 and hyphens, and up to 60 of them.".into()) }
    }

    fn lock(&self) -> Result<File, String> {
        lock(&self.folder)
    }

    fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
        let cant = |e: &dyn std::fmt::Display| format!("{} can't be read: {e}.", display(path));
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|e| cant(&e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(cant(&e)),
        }
    }

    /// The file is there whole or as it was, whatever happens meanwhile.
    fn write<T: Serialize>(&self, path: &Path, what: &T) -> Result<(), String> {
        let put = || -> io::Result<()> {
            let mut new = tempfile::NamedTempFile::new_in(&self.folder)?;
            new.write_all(&serde_json::to_vec_pretty(what)?)?;
            new.as_file().sync_all()?;
            new.persist(path).map(drop).map_err(|e| e.error)
        };
        put().map_err(|e| format!("{} can't be written: {e}.", display(path)))
    }

    pub fn state(&self) -> Result<State, String> {
        self.catch_up()?;
        match serde_json::from_str(&self.state.read().map_err(cant)?) {
            Ok(state) => Ok(state),
            // Begins anew.
            Err(_) => self.change(|s| s.clone()),
        }
    }

    /// No other program can change it in between. If the line to the database breaks off, `change` can run again, but it counts once.
    pub fn change<T>(&self, mut change: impl FnMut(&mut State) -> T) -> Result<T, String> {
        let mut done = None;
        let step = |before: &str| {
            let mut state = match serde_json::from_str(before) {
                Ok(state) => state,
                // Only a hand or another version breaks it. The program has to go on all the same.
                Err(_) => {
                    put_away(&self.folder, before.as_bytes())?;
                    State::first()
                }
            };
            done = Some(change(&mut state));
            let after = json(&state)?;
            // What was done is not given as the answer, since the database keeps those for a day.
            Ok(((after != before).then_some(after), String::new()))
        };
        self.state.change(step).map_err(cant)?;
        done.ok_or_else(|| "Nothing was changed.".into())
    }

    /// Saves how a round ended. If the database is away, it lies in a file until that is back, since the round can't be done over.
    pub fn end(&self, over: Over) -> Result<(), String> {
        let Err(why) = self.change(|s| s.end(&over)) else { return Ok(()) };
        let _lock = self.lock()?;
        let mut all = self.late();
        all.push(over);
        self.write(&self.folder.join(LATE), &all).map_err(|e| format!("{why} {e}"))
    }

    /// The rounds that ended while the database was away. Call this with the lock.
    fn late(&self) -> Vec<Over> {
        let path = self.folder.join(LATE);
        Files::read(&path).map(Option::unwrap_or_default).unwrap_or_else(|e| {
            // Only a damaged disk or a hand does that. It keeps no later round from its end.
            eprintln!("{e} It is unsaved.broken.json now.");
            let _ = std::fs::rename(&path, self.folder.join("unsaved.broken.json"));
            vec![]
        })
    }

    /// Notes the rounds that ended while the database was away.
    fn catch_up(&self) -> Result<(), String> {
        let path = self.folder.join(LATE);
        if !path.exists() {
            return Ok(());
        }
        let _lock = self.lock()?;
        let all = self.late();
        self.change(|s| all.iter().for_each(|o| s.end(o)))?;
        std::fs::remove_file(&path).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
            .map_err(|e| format!("{} can't be deleted: {e}.", display(&path)))
    }

    /// What the user was not told yet, for whoever tells it now. It counts as told from then on.
    pub fn take_reports(&self) -> Vec<Report> {
        let mut taken = vec![];
        if self.state().is_ok_and(|s| !s.reports.is_empty()) {
            // If it is not known whether this was saved, it is told, rather twice than never.
            let _ = self.change(|s| taken = std::mem::take(&mut s.reports));
        }
        taken
    }

    pub fn tasks(&self) -> Result<Vec<Task>, String> {
        let _lock = self.lock()?;
        let all = std::fs::read_dir(self.folder.join("tasks")).map_err(|e| format!("The long tasks can't be read: {e}."))?;
        let mut files: Vec<_> = all.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
        files.sort();
        // One that is broken leaves the others as they are.
        Ok(files.iter().filter_map(|f| Files::read::<Task>(f).unwrap_or_else(|e| { eprintln!("{e}"); None })).collect())
    }

    pub fn task(&self, name: &str) -> Result<Task, String> {
        let _lock = self.lock()?;
        Files::read(&self.file(name)?)?.ok_or(format!("There is no long task {name}."))
    }

    pub fn put(&self, task: &Task) -> Result<(), String> {
        let _lock = self.lock()?;
        self.write(&self.file(&task.name)?, task)
    }

    pub fn change_task<T>(&self, name: &str, change: impl FnOnce(&mut Task) -> Result<T, String>) -> Result<T, String> {
        let (_lock, path) = (self.lock()?, self.file(name)?);
        let mut task = Files::read(&path)?.ok_or(format!("There is no long task {name}."))?;
        let done = change(&mut task)?;
        self.write(&path, &task)?;
        Ok(done)
    }
}

/// Other programs with the same folder wait until this is dropped, also those of an earlier version.
fn lock(folder: &Path) -> Result<File, String> {
    let open = OpenOptions::new().create(true).truncate(false).write(true).open(folder.join("lock"));
    open.and_then(|f| f.lock().map(|()| f)).map_err(|e| format!("The long tasks are in use: {e}."))
}

/// The first state: that of the old file, if there is one.
fn take_over(folder: &Path) -> Result<String, Error> {
    let path = folder.join(OLD);
    let state = match std::fs::read(&path) {
        Ok(text) => match serde_json::from_slice(&text) {
            Ok(state) => state,
            Err(_) => {
                put_away(folder, &text)?;
                State::first()
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => State::first(),
        Err(e) => return Err(Error::Other(format!("{} can't be read: {e}.", display(&path)))),
    };
    json(&state)
}

fn put_away(folder: &Path, text: &[u8]) -> Result<(), Error> {
    let path = folder.join(BROKEN);
    std::fs::write(&path, text).map_err(|e| Error::Other(format!("{} can't be written: {e}.", display(&path))))
}

fn json(state: &State) -> Result<String, Error> {
    serde_json::to_string(state).map_err(|e| Error::Other(e.to_string()))
}

pub(crate) fn cant(e: Error) -> String {
    format!("Can't use the state of the long tasks. {e}")
}
