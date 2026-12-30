//! What is kept on this computer: one file of JSON lines for each session. A line about the same thing as an earlier one
//! takes its place, so that nothing is ever rewritten and a crash loses one line at most.
//!
//! Of what was said, only the numbers of messages in the store are kept. The calls that a second reviewer judged are kept
//! themselves, without keys. If a session is deleted from the store, its file goes too, see [`Log::tidy`].
//!
//! Earlier versions keep theirs in another folder beside it, which is read too. They don't know the sessions in PostgreSQL, take them
//! for deleted, and would remove what is kept of them.

use crate::words::{Kind, Said};
use misan_harness::env::Hidden;
use misan_harness::secrets::has_secret;
use misan_harness::settings::{display, Settings};
use misan_harness::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// A sign of how a task went, in the order in which they came.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    TestsPassed,
    TestsFailed,
    BuildPassed,
    BuildFailed,
    LoopGuard,
    StepLimit,
    Corrected,
    Repeated,
    Undone,
    /// The user went on to something else.
    WentOn,
    SaidRight,
    /// Another model had to go on with the task.
    TookOver,
}

/// How a task turned out, as far as its signals tell.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Turned {
    Good,
    Bad,
    /// No signal. This is never taken for a success.
    Unknown,
}

/// What the user's words said about an answer.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Judged {
    /// The number of the answer in the store.
    pub answer: i64,
    pub good: bool,
}

/// One task: from a message of the user until the next one that begins another.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Task {
    /// Counts the tasks of the session, from 1.
    pub n: u32,
    /// Milliseconds since 1970.
    pub at: u64,
    pub project: String,
    pub kind: Kind,
    /// The model that began the task.
    pub model: Option<String>,
    /// What the program gave as the version of the agent's own texts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The first message and the last answer, by their numbers in the store.
    pub from: Option<i64>,
    pub to: Option<i64>,
    /// Messages of the user, replies of models, calls, and files that were written.
    pub messages: u32,
    pub replies: u32,
    pub calls: u32,
    pub files: u32,
    pub input: u64,
    /// `None` if the service of one of the replies did not say.
    pub cached: Option<u64>,
    pub output: u64,
    /// How long the agent worked. The time in which it waited for the user is not in it if the program uses
    /// [`Outcomes::waits`](crate::Outcomes::waits).
    pub ms: u64,
    pub signals: Vec<Signal>,
    pub judged: Option<Judged>,
}

/// How large a task was, by what was done.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Size {
    Small,
    Medium,
    Large,
}

impl Task {
    pub fn turned(&self) -> Turned {
        let last = |good, bad| self.signals.iter().rposition(|s| *s == good || *s == bad).map(|i| (i, self.signals[i] == good));
        let tests = last(Signal::TestsPassed, Signal::TestsFailed);
        // Tests that passed later were built.
        let build = last(Signal::BuildPassed, Signal::BuildFailed).filter(|(i, _)| tests.is_none_or(|(t, good)| *i > t || !good));
        let checks = [tests, build];
        let is_bad = |s: &Signal| {
            use Signal::*;
            matches!(s, LoopGuard | StepLimit | Corrected | Repeated | Undone | TookOver)
        };
        if self.signals.iter().any(is_bad) || checks.iter().flatten().any(|(_, good)| !good) {
            Turned::Bad
        } else if checks.iter().any(Option::is_some)
            || self.signals.iter().any(|s| matches!(s, Signal::WentOn | Signal::SaidRight))
        {
            Turned::Good
        } else {
            Turned::Unknown
        }
    }

    pub fn size(&self) -> Size {
        match (self.calls, self.files) {
            (0..=5, 0..=1) => Size::Small,
            (0..=30, 0..=5) => Size::Medium,
            _ => Size::Large,
        }
    }

    /// The same signal twice in a row says no more than once.
    pub(crate) fn add(&mut self, s: Signal) {
        if self.signals.last() != Some(&s) {
            self.signals.push(s);
        }
    }
}

/// Points to a corrected answer in the store. It holds no text, so it is worth nothing once the session is deleted.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Pointer {
    pub session: String,
    /// The answer that was corrected, the user's words, and the answer that was then right. That one is only there once the
    /// user said so or went on.
    pub before: i64,
    pub words: i64,
    pub right: Option<i64>,
    /// The user said that it was right, and did not only go on.
    #[serde(default)]
    pub said_right: bool,
    /// The model that gave the corrected answer, and the version of the agent's own texts then.
    pub model: Option<String>,
    pub version: Option<String>,
}

/// Who understood a message.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    Words,
    Model,
}

/// How a message of the user was understood.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Understood {
    pub message: i64,
    pub said: Said,
    pub by: By,
}

/// What a reviewer said about a call.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "said", content = "why", rename_all = "snake_case")]
pub enum Opinion {
    Allow,
    Block(String),
    /// It leaves the call to the user, so it neither allows nor blocks.
    Ask(String),
    Unclear,
    Failed(String),
    /// It was not asked, since too many calls waited already.
    TooMany,
    /// It was asked and has not answered. If this stays, it never did.
    Asked,
}

impl Opinion {
    /// Whether it lets the call run, if it is a clear verdict.
    pub fn allows(&self) -> Option<bool> {
        match self {
            Opinion::Allow => Some(true),
            Opinion::Block(_) => Some(false),
            _ => None,
        }
    }
}

/// A verdict and the model that gave it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Verdict {
    pub model: String,
    pub opinion: Opinion,
}

/// A call that was reviewed.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Reviewed {
    pub id: String,
    pub at: u64,
    pub project: String,
    pub tool: String,
    /// The arguments as JSON, with long ones cut.
    pub input: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub says: Option<String>,
    /// The verdict that counted.
    pub first: Verdict,
    /// The one in the background, which had no effect.
    pub second: Option<Verdict>,
    /// A stronger model's look at a call that was allowed.
    pub spot: Option<Verdict>,
    /// The call is in the sample for spot checks.
    #[serde(default)]
    pub sampled: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "line", rename_all = "snake_case")]
pub(crate) enum Line {
    Task(Task),
    Correction(Pointer),
    Understood(Understood),
    /// The user looked at how a message was understood, and says how it was meant.
    Checked {
        message: i64,
        meant_as_correction: bool,
    },
    Reviewed(Reviewed),
}

/// What is known of a session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub id: String,
    pub tasks: BTreeMap<u32, Task>,
    /// By the number of the user's words.
    pub corrections: BTreeMap<i64, Pointer>,
    pub understood: BTreeMap<i64, Understood>,
    /// Which messages were corrections, by the user.
    pub checked: BTreeMap<i64, bool>,
    pub reviewed: BTreeMap<String, Reviewed>,
    /// Lines that can't be read, such as one cut short by a power failure.
    pub unreadable: usize,
}

impl Session {
    fn add(&mut self, line: Line) {
        match line {
            Line::Task(t) => drop(self.tasks.insert(t.n, t)),
            Line::Correction(p) => drop(self.corrections.insert(p.words, p)),
            Line::Understood(u) => drop(self.understood.insert(u.message, u)),
            Line::Checked { message, meant_as_correction } => drop(self.checked.insert(message, meant_as_correction)),
            Line::Reviewed(r) => drop(self.reviewed.insert(r.id.clone(), r)),
        }
    }
}

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// A number that is the same for the same bytes in every version of this program (FNV-1a with 128 bits). It notices changes,
/// and is no protection against someone who makes two texts with the same number.
pub(crate) fn hash(bytes: &[u8]) -> String {
    let one = |h: u128, b: &u8| (h ^ *b as u128).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    format!("{:032x}", bytes.iter().fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d, one))
}

/// Makes a folder that only this user can read.
pub(crate) fn private_folder(path: &Path) -> io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(path)
}

/// Writes a file so that it is there whole or not at all, also if the program is stopped meanwhile.
pub(crate) fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?.to_string_lossy();
    let part = path.with_file_name(format!(".{name}.{}.part", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options.open(&part)?;
    let done = f.write_all(bytes).and_then(|()| f.sync_all());
    drop(f);
    done.and_then(|()| std::fs::rename(&part, path)).inspect_err(|_| drop(std::fs::remove_file(&part)))
}

/// Takes keys out of what is kept: those that this program knows, and what has the form of one.
#[derive(Clone, Default)]
pub struct Clean(Hidden);

const NO_KEY: &str = "[hidden: a key]";

impl Clean {
    /// Knows the keys among the variables of this program.
    pub fn of(project: &Path) -> Clean {
        Clean::default().with_known(project)
    }

    pub(crate) fn with_known(&self, project: &Path) -> Clean {
        let clean = self.clone();
        // Settings of their own, since those of a session leave out the keys that the user passes on to commands.
        for name in Settings::new(project).map(|s| s.left_out()).unwrap_or_default() {
            if let Ok(value) = std::env::var(&name) {
                clean.0.add(&name, &value);
            }
        }
        clean
    }

    pub fn add(&self, name: &str, value: &str) {
        self.0.add(name, value);
    }

    pub fn text(&self, text: &str) -> String {
        let text = self.0.hide(text.into());
        if !has_secret(&text) {
            return text;
        }
        let one = |w: &str| {
            let word = w.trim_end();
            if has_secret(word) {
                format!("{NO_KEY}{}", &w[word.len()..])
            } else {
                w.into()
            }
        };
        let text: String = text.split_inclusive(char::is_whitespace).map(one).collect();
        // One that goes over several words, such as a private key.
        if has_secret(&text) {
            NO_KEY.into()
        } else {
            text
        }
    }

    /// The same for each text in a JSON value.
    pub fn json(&self, v: &Value) -> Value {
        match v {
            Value::String(s) => self.text(s).into(),
            Value::Number(n) => {
                let (n, clean) = (n.to_string(), self.text(&n.to_string()));
                if clean == n {
                    v.clone()
                } else {
                    clean.into()
                }
            }
            Value::Array(all) => all.iter().map(|v| self.json(v)).collect(),
            Value::Object(all) => all.iter().map(|(k, v)| (self.text(k), self.json(v))).collect::<serde_json::Map<_, _>>().into(),
            v => v.clone(),
        }
    }
}

/// The folders whose content the user cleared for models on other computers. Without any, nothing is sent away.
#[derive(Clone, Debug, Default)]
pub struct Cleared(Vec<PathBuf>);

fn fold(path: &Path) -> PathBuf {
    let text = display(path);
    if cfg!(windows) {
        text.to_lowercase().into()
    } else {
        text.into()
    }
}

impl Cleared {
    /// Each stands for everything in it. One that is not there is an error, since a rule with a typing mistake would go
    /// unnoticed.
    pub fn new<P: AsRef<Path>>(folders: impl IntoIterator<Item = P>) -> io::Result<Cleared> {
        let real = |p: P| {
            let p = p.as_ref();
            p.canonicalize().map(|p| fold(&p)).map_err(|e| io::Error::new(e.kind(), format!("The folder {}: {e}", p.display())))
        };
        Ok(Cleared(folders.into_iter().map(real).collect::<io::Result<_>>()?))
    }

    pub fn holds(&self, project: &Path) -> bool {
        // A name that leads elsewhere by now counts by where it leads.
        let real = project.canonicalize();
        let project = fold(real.as_deref().unwrap_or(project));
        self.0.iter().any(|c| project.starts_with(c))
    }
}

/// The folder with all that is kept.
#[derive(Clone, Debug)]
pub struct Log {
    folder: PathBuf,
}

const SESSIONS: &str = "conversations";
/// Where earlier versions write.
const OLD: &str = "sessions";

impl Log {
    /// Opens the folder, or makes it.
    pub fn open(folder: &Path) -> io::Result<Log> {
        private_folder(&folder.join(SESSIONS))?;
        Ok(Log { folder: folder.canonicalize()? })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The file of an earlier version, and ours, which goes on after it.
    fn files(&self, session: &str) -> io::Result<[PathBuf; 2]> {
        // An id names a file, so it must not lead out of the folder.
        if session.is_empty() || !session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{session:?} is no id of a session.")));
        }
        Ok([OLD, SESSIONS].map(|f| self.folder.join(f).join(format!("{session}.jsonl"))))
    }

    pub(crate) fn write(&self, session: &str, lines: &[Line]) -> io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).read(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let [_, ours] = self.files(session)?;
        let mut file = options.open(ours)?;
        let (mut text, mut last) = (vec![], *b"\n");
        if file.seek(SeekFrom::End(-1)).is_ok() {
            file.read_exact(&mut last)?;
        }
        // The last line may have been cut short.
        if last != *b"\n" {
            text.push(b'\n');
        }
        for l in lines {
            serde_json::to_writer(&mut text, l)?;
            text.push(b'\n');
        }
        file.write_all(&text)
    }

    /// What is known of one session. Nothing yet is no error.
    pub fn session(&self, id: &str) -> io::Result<Session> {
        let mut s = Session { id: id.into(), ..Session::default() };
        for file in self.files(id)? {
            let bytes = match std::fs::read(file) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                bytes => bytes?,
            };
            for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                match serde_json::from_slice(line) {
                    Ok(line) => s.add(line),
                    Err(_) => s.unreadable += 1,
                }
            }
        }
        Ok(s)
    }

    pub(crate) fn forget(&self, session: &str) -> io::Result<()> {
        self.files(session)?.iter().try_for_each(|f| remove(f))
    }

    fn ids(&self) -> io::Result<Vec<String>> {
        let mut all = BTreeSet::new();
        for folder in [OLD, SESSIONS] {
            let files = match std::fs::read_dir(self.folder.join(folder)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                files => files?,
            };
            for file in files {
                let path = file?.path();
                if path.extension().is_some_and(|e| e == "jsonl") {
                    all.extend(path.file_stem().and_then(|s| s.to_str()).map(String::from));
                }
            }
        }
        Ok(all.into_iter().collect())
    }

    /// Every session, oldest first. What belongs to a session that was deleted in the store goes first.
    pub fn sessions(&self, store: &Store) -> io::Result<Vec<Session>> {
        self.tidy(store)?;
        self.all()
    }

    /// The same without a store to compare with, for a program that saves no sessions.
    pub fn all(&self) -> io::Result<Vec<Session>> {
        self.ids()?.iter().map(|id| self.session(id)).collect()
    }

    /// Deletes what is kept of sessions that were deleted in the store, with their cases in the queue. Returns how many. Those that
    /// the store never had stay, since they can be in another database. As long as sessions of an earlier version still have to be
    /// taken over, nothing is deleted.
    pub fn tidy(&self, store: &Store) -> io::Result<usize> {
        if old_ones_wait(store)? {
            return Ok(0);
        }
        let mut gone = 0;
        for id in self.ids()? {
            if store.was_deleted(&id)? {
                self.forget(&id)?;
                gone += 1;
            }
        }
        crate::queue::Queue::of(self).tidy(store)?;
        Ok(gone)
    }

    /// The pointers to every answer that was corrected and then right, for a program that trains on them. Look them up with
    /// [`Store::talk`].
    pub fn corrections(&self, store: &Store) -> io::Result<Vec<Pointer>> {
        let all = here(self.sessions(store)?, store)?;
        Ok(all.into_iter().flat_map(|s| s.corrections.into_values()).filter(|p| p.right.is_some()).collect())
    }
}

/// Whether sessions of an earlier version lie beside the store and were never taken over, for example since that broke off. They
/// would look as if they had been deleted. `crates/import` takes them over and notes it under these names. It is only for programs
/// that use it, so that nothing else has to know the old format.
pub fn old_ones_wait(store: &Store) -> io::Result<bool> {
    let file = store.folder().join("sessions.db");
    if !file.is_file() {
        return Ok(false);
    }
    let name = file.canonicalize()?.to_string_lossy().into_owned();
    Ok(!store.kept_for_all()?.get("taken over").is_some_and(|all| all.contains_key(&name)))
}

/// Those whose conversation is in the store.
pub(crate) fn here(all: Vec<Session>, store: &Store) -> io::Result<Vec<Session>> {
    let one = |s: Session| match store.get(&s.id) {
        Ok(_) => Some(Ok(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => Some(Err(e)),
    };
    all.into_iter().filter_map(one).collect()
}

pub(crate) fn remove(path: &Path) -> io::Result<()> {
    std::fs::remove_file(path).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(signals: &[Signal]) -> Turned {
        Task { signals: signals.to_vec(), ..Task::default() }.turned()
    }

    #[test]
    fn a_task_without_a_signal_is_unknown_and_the_last_check_counts() {
        use Signal::*;
        assert_eq!(task(&[]), Turned::Unknown);
        assert_eq!(task(&[TestsFailed, TestsPassed]), Turned::Good);
        assert_eq!(task(&[BuildFailed, TestsPassed]), Turned::Good);
        assert_eq!(task(&[TestsPassed, BuildFailed]), Turned::Bad);
        // A build says nothing about tests that fail.
        assert_eq!(task(&[TestsFailed, BuildPassed]), Turned::Bad);
        assert_eq!(task(&[TestsPassed, Corrected, SaidRight]), Turned::Bad);
        assert_eq!(task(&[WentOn]), Turned::Good);
    }

    #[test]
    fn keys_are_taken_out_and_the_rest_stays() {
        let clean = Clean::default();
        clean.add("MY_KEY", "correct-horse-battery");
        let key = format!("ghp_{}", "a1B2".repeat(9));
        assert_eq!(clean.text(&format!("curl  -H {key}\nx")), "curl  -H [hidden: a key]\nx");
        assert_eq!(clean.text("say correct-horse-battery now"), "say [hidden: MY_KEY] now");
        let pem = "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----";
        assert_eq!(clean.text(pem), NO_KEY);
        let v = clean.json(&serde_json::json!({"command": ["a", key], "n": 5, "correct-horse-battery": null}));
        assert_eq!(v, serde_json::json!({"[hidden: MY_KEY]": null, "command": ["a", NO_KEY], "n": 5}));
    }

    #[test]
    fn a_folder_is_cleared_with_what_is_in_it_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let at = |n: &str| dir.path().join(n);
        for n in ["open/in", "open-not"] {
            std::fs::create_dir_all(at(n)).unwrap();
        }
        let cleared = Cleared::new([at("open")]).unwrap();
        assert!(cleared.holds(&at("open")) && cleared.holds(&at("open/in")) && cleared.holds(&at("open-not/../open")));
        assert!(!cleared.holds(&at("open-not")) && !cleared.holds(dir.path()) && !Cleared::default().holds(&at("open")));
        assert!(Cleared::new([at("missing")]).is_err());
    }

    #[test]
    fn a_line_that_was_cut_short_costs_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(dir.path()).unwrap();
        let one = |n| Line::Task(Task { n, ..Task::default() });
        log.write("a", &[one(1)]).unwrap();
        let [_, file] = log.files("a").unwrap();
        let mut text = std::fs::read(&file).unwrap();
        text.extend(b"{\"line\":\"ta");
        std::fs::write(&file, text).unwrap();
        log.write("a", &[one(2)]).unwrap();
        let s = log.session("a").unwrap();
        assert_eq!((s.tasks.len(), s.unreadable), (2, 1));
        assert!(log.session("../a").is_err());
    }
}
