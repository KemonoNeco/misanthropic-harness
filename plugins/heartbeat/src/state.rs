//! The files: one for each task, and one for what holds for all of them.

use misan_harness::layers::day;
use misan_harness::settings::display;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
    /// Rounds could read web pages at some time, so the log and the next step can hold what a page said.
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
}

impl State {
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

pub(crate) struct Files(PathBuf);

/// Whether this can be the name of a task, and so of its file.
pub(crate) fn is_name(name: &str) -> bool {
    let fits = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    (1..=60).contains(&name.len()) && name.chars().all(fits) && !name.starts_with('-') && !["con", "prn", "aux", "nul"].contains(&name)
}

impl Files {
    pub fn open(folder: &Path) -> io::Result<Files> {
        std::fs::create_dir_all(folder.join("tasks"))?;
        let files = Files(folder.canonicalize()?);
        files.change(|s| if s.began == 0 { s.began = seconds(SystemTime::now()) }).map_err(io::Error::other)?;
        Ok(files)
    }

    pub fn folder(&self) -> &Path {
        &self.0
    }

    fn file(&self, name: &str) -> Result<PathBuf, String> {
        if is_name(name) { Ok(self.0.join("tasks").join(format!("{name}.json"))) } else { Err("A name has only a to z, 0 to 9 and hyphens, and up to 60 of them.".into()) }
    }

    /// Other programs with the same folder wait until this is dropped.
    fn lock(&self) -> Result<File, String> {
        let open = OpenOptions::new().create(true).truncate(false).write(true).open(self.0.join("lock"));
        open.and_then(|f| f.lock().map(|()| f)).map_err(|e| format!("The long tasks are in use: {e}."))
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
            let mut new = tempfile::NamedTempFile::new_in(&self.0)?;
            new.write_all(&serde_json::to_vec_pretty(what)?)?;
            new.as_file().sync_all()?;
            new.persist(path).map(drop).map_err(|e| e.error)
        };
        put().map_err(|e| format!("{} can't be written: {e}.", display(path)))
    }

    pub fn state(&self) -> Result<State, String> {
        let _lock = self.lock()?;
        self.read_state()
    }

    /// Only a damaged disk or a hand breaks this file. The program has to start all the same, so it begins anew. Call this with the lock.
    fn read_state(&self) -> Result<State, String> {
        let path = self.0.join("state.json");
        let cant = |e: io::Error| format!("{} can't be read: {e}.", display(&path));
        let text = match std::fs::read(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(State::default()),
            Err(e) => return Err(cant(e)),
        };
        match serde_json::from_slice(&text) {
            Ok(state) => Ok(state),
            Err(_) => {
                std::fs::rename(&path, self.0.join("state.broken.json")).map_err(cant)?;
                Ok(State { began: seconds(SystemTime::now()), ..State::default() })
            }
        }
    }

    pub fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> Result<T, String> {
        let (_lock, path) = (self.lock()?, self.0.join("state.json"));
        let mut state = self.read_state()?;
        let done = change(&mut state);
        self.write(&path, &state)?;
        Ok(done)
    }

    pub fn tasks(&self) -> Result<Vec<Task>, String> {
        let _lock = self.lock()?;
        let all = std::fs::read_dir(self.0.join("tasks")).map_err(|e| format!("The long tasks can't be read: {e}."))?;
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
