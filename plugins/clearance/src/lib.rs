//! Which service may see what is in which folder. At first, none may see any. A model on this computer reads whatever it is allowed to.
//!
//! [`Session::model`] goes around every model of a session. It is the one way out to a service, whatever the request is for: the talk
//! itself, a summary, a web page, the reviewer, a judge or another agent. A request does not go out if the session had to do with a folder
//! that is not cleared for that service.
//!
//! What is learned in one conversation reaches others, through memories, notes, skills and the history. So it is also noted from which
//! folders all of them read, and a session that gets what was learned needs all of these cleared.
//!
//! The lists are in the database, for all programs of a home. If they can't be asked, nothing goes out.
//!
//! A command does not say what it reads. The folders that stand in it count, and the one that it runs in.

mod book;

pub use book::Clearance;

use book::Book;
use futures::future::BoxFuture;
use misan_harness::agent::Summaries;
use misan_harness::effects;
use misan_harness::model::{ErrorKind, Heard, Model, ModelError, Part, Reply, Request};
use misan_harness::plugin::{Asked, Hooks, Look, Plugin, Registry, State};
use misan_harness::review::Review;
use misan_harness::session::Config;
use misan_harness::settings::{display, is_elsewhere, Settings};
use misan_harness::tools::Access;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::{LazyCell, OnceCell};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// One session: the plugin for it, and what goes around its models. Copies share what it read.
#[derive(Clone)]
pub struct Session {
    clearance: Clearance,
    learned: bool,
    /// See [`Session::may_send`].
    may_send: bool,
    now: Arc<Mutex<Now>>,
}

#[derive(Default)]
struct Now {
    /// The folders that it had to do with.
    read: BTreeSet<PathBuf>,
    /// The folders of calls that were asked for, whether they ran or not. Who judges a call sees it before it runs, and later too.
    called: BTreeSet<PathBuf>,
    /// The service of the model that talks to the user. None on this computer.
    service: Option<String>,
    /// Questions that were put to the user, each with the folders that it names.
    asked: Vec<(String, Vec<PathBuf>)>,
    state: Option<State>,
    /// Whether it never got what was learned in others.
    apart: bool,
    id: String,
}

/// What is saved with a session.
#[derive(Serialize, Deserialize)]
struct Saved {
    read: BTreeSet<PathBuf>,
    apart: bool,
    /// Whoever judges later hears of calls that the user declined in an earlier run.
    #[serde(default)]
    called: BTreeSet<PathBuf>,
}

impl Clearance {
    /// For one session. `learned` says whether it gets what was learned in others, or a tool to look into those.
    pub fn session(&self, learned: bool) -> Session {
        Session { clearance: self.clone(), learned, may_send: false, now: Arc::default() }
    }

    /// The folders that have to be cleared before a session in this project can use the service.
    pub fn missing(&self, service: &str, project: &Path, learned: bool) -> io::Result<Vec<PathBuf>> {
        let mut all = if learned { self.read()? } else { BTreeSet::new() };
        all.insert(project.canonicalize()?);
        self.not_cleared(service, &all)
    }
}

impl Now {
    fn save(&self) {
        if let Some(state) = &self.state {
            state.set(json!(Saved { read: self.read.clone(), apart: self.apart, called: self.called.clone() }));
        }
    }
}

impl Session {
    /// Puts this around all models of a session, and adds the plugin. `service` names the service of a model, or nothing if it runs on
    /// this computer. Do this last. A reviewer in [`Config::reviewer`] can't be reached from here: give it a model that went through
    /// [`Session::reviewer`].
    pub fn guards(&self, mut c: Config, service: impl Fn(&dyn Model) -> Option<String>) -> Config {
        let around = |m: Arc<dyn Model>| {
            let service = service(m.as_ref());
            self.model(m, service.as_deref())
        };
        let main = service(c.model.as_ref());
        c.model = self.main_model(c.model, main.as_deref());
        c.page_reader = c.page_reader.map(around);
        c.judge = c.judge.map(around);
        c.summaries = c.summaries.map(|s| Summaries { model: around(s.model), ..s });
        c.review = c.review.map(|r| if let Review::By(m) = r {
            let service = service(m.as_ref());
            Review::By(self.reviewer(m, service.as_deref()))
        } else {
            r
        });
        c.models = c.models.into_iter().map(|(name, m)| (name, around(m))).collect();
        c.plugins.push(Arc::new(self.clone()));
        c
    }

    /// For a session in which the user agreed beforehand that what it reads can leave this computer, such as to web pages. It does not ask for
    /// that then. Which folders the service of a model may see stays as it is.
    pub fn may_send(mut self) -> Session {
        self.may_send = true;
        self
    }

    /// The model that talks to the user, with its service, or without one if it runs on this computer.
    pub fn main_model(&self, model: Arc<dyn Model>, service: Option<&str>) -> Arc<dyn Model> {
        Arc::new(Through { model, service: service.map(String::from), is: Is::Main, session: self.clone() })
    }

    /// Any other model of the session.
    pub fn model(&self, model: Arc<dyn Model>, service: Option<&str>) -> Arc<dyn Model> {
        Arc::new(Through { model, service: service.map(String::from), is: Is::Other, session: self.clone() })
    }

    /// One that judges calls. It sees a call before that runs, so the folders of each call count for it, also of one that does not run.
    pub fn reviewer(&self, model: Arc<dyn Model>, service: Option<&str>) -> Arc<dyn Model> {
        Arc::new(Through { model, service: service.map(String::from), is: Is::Reviewer, session: self.clone() })
    }

    /// Whether a request could go to this service now. For what chooses between models. Without an answer of the database within a few
    /// seconds, it could not.
    pub fn may_see(&self, service: &str) -> bool {
        self.clearance.load_soon().is_ok_and(|book| self.against(service, &book).is_empty())
    }

    /// Counts these folders as read here, since the session is given a text that comes from them, such as what another agent did there.
    /// Call it before the text gets to the session. From then on, no request goes to a service that one of them isn't cleared for. A file
    /// counts by its folder. If this fails, don't hand over the text. It waits for the database.
    pub fn counts(&self, folders: &[PathBuf]) -> io::Result<()> {
        let mut all = BTreeSet::new();
        for f in folders {
            all.insert(folder_of(&real(f)?));
        }
        // What the harness keeps is from all conversations.
        if all.iter().any(|f| self.clearance.is_own(f)) {
            all.extend(self.clearance.read()?);
            all.retain(|f| !self.clearance.is_own(f));
        }
        // Here at once, also if saving fails and somebody hands over the text all the same.
        self.now().read.extend(all.iter().cloned());
        self.note(&all.into_iter().collect::<Vec<_>>())
    }

    /// Whether the session may be given a text from these folders, for the service of its model or for one on this computer. If so, they count as
    /// read here ([`Session::counts`]). The error is for the model, and names no folder. It waits for the database.
    pub fn hands(&self, service: Option<&str>, folders: &[PathBuf]) -> Result<(), String> {
        for f in folders {
            let missing = service.map_or(Ok(vec![]), |s| self.clearance.missing(s, f, false)).map_err(|e| e.to_string())?;
            if !missing.is_empty() {
                return Err("the user has not cleared its folder for this service".into());
            }
        }
        self.counts(folders).map_err(|e| e.to_string())
    }

    fn now(&self) -> std::sync::MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What keeps a request from going to this service.
    fn against(&self, service: &str, book: &Book) -> Vec<PathBuf> {
        if self.learned {
            self.learn(book);
        }
        book.not_cleared(service, &self.now().read)
    }

    /// Counts all that any session read as read by this one. It stays in the conversation, also if that goes on without memories.
    fn learn(&self, book: &Book) {
        let mut now = self.now();
        if !book.read.is_subset(&now.read) {
            now.read.extend(book.read.iter().cloned());
            now.save();
        }
    }

    /// Notes that the session had to do with these folders. Saved first, so that no cut can lose it.
    fn note(&self, folders: &[PathBuf]) -> io::Result<()> {
        self.clearance.note(folders)?;
        let mut now = self.now();
        now.read.extend(folders.iter().cloned());
        now.save();
        Ok(())
    }

    /// The folders that this call has to do with, apart from those that the session already had. `book` gives the lists, or nothing if they
    /// can't be read.
    fn folders<'b>(&self, look: &Look, settings: &Settings, book: impl Fn() -> Option<&'b Book>) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = match look.access {
            Access::Read(p) | Access::Change(p) | Access::Within(p) => p.real().iter().map(|p| folder_of(p)).collect(),
            Access::Shell(c) => named(c, look.project, settings),
            // The script that a workflow is read from.
            Access::Outside if look.tool == "Workflow" => {
                let file = look.input["scriptPath"].as_str().map(|p| look.project.join(p)).filter(|p| !is_elsewhere(p));
                file.and_then(|p| p.canonicalize().ok()).map(|p| folder_of(&p)).into_iter().collect()
            }
            _ => vec![],
        };
        let (known, id) = {
            let now = self.now();
            (now.read.clone(), now.id.clone())
        };
        // What the harness keeps is from all conversations, apart from the outputs and drafts of this one.
        let others: Vec<_> = found.iter().filter(|f| !self.learned && self.clearance.is_own(f) && !f.iter().any(|n| n == id.as_str())).cloned().collect();
        // A worktree holds what the project holds.
        found.retain(|f| {
            // A link in it to another computer is none of what it holds.
            let is_here = f.starts_with(look.project) || settings.in_project(f);
            let is_away = LazyCell::new(|| is_elsewhere(f));
            let holds = |k: &Path| !*is_away || is_elsewhere(k);
            !(is_here && holds(look.project)) && !known.iter().any(|k| f.starts_with(k) && holds(k)) && !self.clearance.is_own(f)
        });
        if !others.is_empty() {
            let all = book().map_or(others, |b| b.read.iter().cloned().collect());
            found.extend(all.into_iter().filter(|f| !known.iter().any(|k| f.starts_with(k))));
        }
        found.sort();
        found.dedup();
        found
    }

    /// Why the user has to be asked about this call.
    fn asks(&self, look: &Look, settings: &Settings) -> Option<Asked> {
        // Asked for once at most, and only if it is needed. No thread waits for this, so not for long either.
        let lists = LazyCell::new(|| self.clearance.load_soon().ok());
        let book = || (*lists).as_ref();
        let folders = self.folders(look, settings, book);
        let service = {
            let mut now = self.now();
            let before = now.called.len();
            now.called.extend(folders.iter().cloned());
            if now.called.len() > before {
                now.save();
            }
            now.service.clone()
        };
        let (mut why, mut lasts) = (vec![], false);
        let list = |all: &[PathBuf]| all.iter().map(|p| display(p)).collect::<Vec<_>>().join("\n");
        if let Some(service) = service {
            // Without the list, nothing is cleared.
            let new = if folders.is_empty() { vec![] } else {
                book().map_or_else(|| folders.clone(), |b| b.not_cleared(&service, &folders.iter().cloned().collect()))
            };
            if !new.is_empty() {
                lasts = true;
                why.push(format!("May {service} see what is in here, now and later?\n{}", list(&new)));
                let mut now = self.now();
                let call = call_text(look);
                now.asked.retain(|(c, _)| *c != call);
                now.asked.push((call, new));
            }
        }
        if look.leaves && !self.may_send {
            match book() {
                Some(b) if self.learned => self.learn(b),
                None if self.learned => why.push("This can send something to another computer, and it can't be told what the conversation knows.".into()),
                _ => {}
            }
            let mut all = self.now().read.clone();
            all.extend(folders);
            let private = book().map_or_else(|| all.iter().cloned().collect(), |b| b.private(&all));
            if !private.is_empty() {
                why.push(format!("This can send something to another computer, and the conversation knows what is in:\n{}", list(&private)));
            }
        }
        (!why.is_empty()).then(|| Asked { why: why.join("\n\n"), lasts })
    }
}

/// Runs work with the database on a thread for that, since async work can't wait for it.
async fn aside<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(io::Error::other)?
}

fn call_text(look: &Look) -> String {
    format!("{:?} {} {}", look.agent.name, look.tool, look.input)
}

/// Where this leads, also if it is gone by now. Else a link or `..` in it could make it look like something in a cleared folder.
fn real(path: &Path) -> io::Result<PathBuf> {
    let whole = std::path::absolute(path)?;
    for there in whole.ancestors() {
        let real = match there.canonicalize() {
            Ok(real) => real,
            // A link that leads nowhere is there all the same.
            Err(e) if e.kind() == io::ErrorKind::NotFound && there.symlink_metadata().is_err() => continue,
            Err(e) => return Err(e),
        };
        let rest = whole.strip_prefix(there).map_err(io::Error::other)?;
        if rest.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
            return Ok(if rest.as_os_str().is_empty() { real } else { real.join(rest) });
        }
        break;
    }
    Err(io::Error::new(io::ErrorKind::InvalidInput, format!("It can't be told where {} leads.", display(path))))
}

fn folder_of(path: &Path) -> PathBuf {
    if path.is_dir() { path.into() } else { path.parent().unwrap_or(path).into() }
}

/// Programs whose options look like the drives of Git Bash, such as `/c`.
const WITH_SLASHES: &[&str] = &[
    "cmd", "dir", "findstr", "xcopy", "robocopy", "icacls", "attrib", "sort", "where", "reg", "sc", "net", "tasklist", "taskkill", "schtasks",
    "shutdown", "ipconfig",
];

/// What in a word of a command could be a path. An option can have one right behind it, such as `-Path:C:/a` or `-d@/a`.
fn paths_in(word: &str) -> Vec<String> {
    let plain = word.replace('\\', "/");
    let plain = plain.strip_prefix("file://").unwrap_or(&plain).trim_start_matches('@');
    let is_drive = |t: &str| t.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && t.get(1..3) == Some(":/");
    // The long form of a path on Windows.
    let plain = plain.strip_prefix("//?/").filter(|t| is_drive(t)).unwrap_or(plain);
    if plain.get(1..).is_some_and(is_drive) && plain.starts_with('/') {
        return vec![plain[1..].into()];
    }
    if !plain.starts_with('-') {
        return vec![plain.into()];
    }
    let drive = (1..plain.len()).find(|i| plain.get(*i..).is_some_and(is_drive));
    let after = |c| plain.find(c).map(|i| i + 1);
    let starts: BTreeSet<_> = [after(':'), after('@'), plain.find('/'), plain.find(".."), plain.find('~'), drive].into_iter().flatten().collect();
    starts.into_iter().map(|i| plain[i..].to_string()).filter(|t| !t.is_empty()).collect()
}

/// What names the home folder in a path. `effects::files` writes `~` for these.
fn is_of_home(plain: &str) -> bool {
    let name = plain.trim_start_matches(['$', '{', '%']).split(['/', '}', '%']).next().unwrap_or_default().to_ascii_lowercase();
    matches!(name.strip_prefix("env:").unwrap_or(&name), "home" | "userprofile")
}

/// The share that a path leads to on Windows, where two slashes at the start mean another computer.
fn share(plain: &str, windows: bool) -> Option<PathBuf> {
    let rest = plain.strip_prefix("//").filter(|_| windows)?;
    Some(format!("//{}", rest.split('/').take(2).collect::<Vec<_>>().join("/")).into())
}

/// What a word of a command could stand for.
struct Guess {
    /// The word, for comparing it with others. A space counts as `_`, which the guard also reads for one that is escaped.
    word: String,
    folder: PathBuf,
    /// The path is there. Else this is a folder on the way to it.
    is_there: bool,
}

/// The folders that a command names. Only a guess, since a program can read what does not stand there.
///
/// A closer look finds what this does and more, and leaves out what only seems to be named. But it may believe a value that doesn't hold there.
/// So it takes a question away **only in a plain command**, see `misan_harness::named::plain`. In all others, the rough guess counts too.
fn named(command: &str, project: &Path, settings: &Settings) -> Vec<PathBuf> {
    let Some(plain) = misan_harness::named::plain(command) else {
        let mut found = looked_at(command, project, settings, None);
        found.extend(guessed(command, project, true));
        return found;
    };
    let Some(input) = plain.input.clone() else { return looked_at(command, project, settings, Some(&plain)) };
    // What a program gets as its input is looked at by itself, so that no value in it counts for the command.
    let (rest, input) = (format!("{}{}", &command[..input.start], &command[input.end..]), &command[input]);
    let mut found = looked_at(&rest, project, settings, Some(&plain));
    let whole = format!("cat <<'_THE_END_'\n{input}\n_THE_END_\n");
    found.extend(looked_at(&whole, project, settings, None));
    if !plain.is_only_saved {
        found.extend(guessed(&misan_harness::named::without_remarks_in(input), project, misan_harness::named::names_all(&whole)));
    }
    found
}

/// What could be named in a command by its words alone. `slashes` says whether a slash that stands alone means the whole disk.
fn guessed(command: &str, project: &Path, slashes: bool) -> Vec<PathBuf> {
    let home = std::env::home_dir().unwrap_or_default();
    let words = || command.split(|c: char| c.is_whitespace() || "\"'`;|&<>(){},=".contains(c)).filter(|w| !w.is_empty());
    let is_slash = |w: &str| WITH_SLASHES.iter().any(|p| w.to_ascii_lowercase().trim_end_matches(".exe") == *p);
    let has_slashes = words().any(is_slash);
    let mut found = vec![];
    for plain in words().flat_map(paths_in) {
        if !slashes && plain.trim_matches('/').is_empty() {
            continue;
        }
        let b = plain.as_bytes();
        // Not even looked at, since that alone can send the user's sign-in there.
        if let Some(folder) = share(&plain, cfg!(windows)) {
            found.push(folder);
            continue;
        }
        // Git Bash writes a drive as /c/.
        let drive = b.len() > 1 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/');
        if drive && b.len() == 2 && has_slashes {
            continue;
        }
        let path = if cfg!(windows) && drive {
            PathBuf::from(format!("{}:/{}", b[1] as char, plain.get(3..).unwrap_or("")))
        } else if cfg!(windows) && b.len() > 1 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            // Without a slash, it goes on from where that drive is, which is mostly its root.
            PathBuf::from(format!("{}:/{}", b[0] as char, plain[2..].trim_start_matches('/')))
        } else if let Some(rest) = plain.strip_prefix('~') {
            home.join(rest.trim_start_matches('/'))
        } else if plain.contains('/') && (plain.starts_with('$') || plain.starts_with('%')) {
            // Most variables with paths lead there.
            home.clone()
        } else if plain.contains("..") || plain.starts_with('/') {
            project.join(&plain)
        } else {
            continue;
        };
        if is_elsewhere(&path) {
            found.push(path);
            continue;
        }
        // What is not there yet can't be read, but the folder that it will be in can.
        let Some((there, real)) = path.ancestors().find_map(|p| Some((p, p.canonicalize().ok()?))) else { continue };
        let folder = folder_of(&real);
        // Much looks like a path and is none, such as an option. Then only the root of the drive is there, which was not meant.
        let is_meant = there == path || plain.contains(['*', '?', '[']);
        if folder.parent().is_some() || is_meant {
            found.push(folder);
        }
    }
    found
}

/// The folders that a command names by what is on the disk and by the values that its variables seem to have. `told` if it is a plain one.
fn looked_at(command: &str, project: &Path, settings: &Settings, told: Option<&misan_harness::named::Plain>) -> Vec<PathBuf> {
    let home = std::env::home_dir().unwrap_or_default();
    let unknown = LazyCell::new(|| misan_harness::named::unknown(command, project));
    // This looks at what is really there, so it also finds names that go on after a space or a quote.
    let mut there = misan_harness::named::folders(command, project);
    let (raw, command) = (command, &misan_harness::named::joined(command));
    let words = || command.split(|c: char| c.is_whitespace() || "\"'`;|&<>(){},=".contains(c)).filter(|w| !w.is_empty());
    let is_slash = |w: &str| WITH_SLASHES.iter().any(|p| w.to_ascii_lowercase().trim_end_matches(".exe") == *p);
    let has_slashes = words().any(is_slash);
    // The words as the guard reads them hold names with spaces whole. The others are cut wherever a name could begin.
    let read_as = effects::files(raw);
    // They also hold what only looks like a path, such as the end of `$(dirname "$0")/..`. So one counts if something is there. The look at
    // the disk above knows where the others lead, and those without a space are among the words below.
    let is_there = |w: &str| {
        let path = project.join(w);
        w.contains('/') && w.contains(char::is_whitespace) && (is_elsewhere(&path) || path.exists())
    };
    let counts = |w: &&String| w.starts_with('~') || share(&w.replace('\\', "/"), cfg!(windows)).is_some() || is_there(w);
    let whole: Vec<_> = read_as.iter().filter(counts).collect();
    let has_home = whole.iter().any(|w| w.starts_with('~'));
    let mut seen = BTreeSet::new();
    let plain: Vec<_> = whole.iter().map(|w| w.as_str()).chain(words()).flat_map(paths_in).filter(|w| seen.insert(w.clone())).collect();
    // A name with `..` can start from wherever the command goes.
    let ways = effects::goes_to(raw);
    let went = settings.starts_from(&ways, false).0;
    // Those that only say where it goes are among `went` already. From there on, they would name a folder further up.
    let only_goes = |plain: &str| {
        let is = |w: &&String| paths_in(w).iter().any(|p| p == plain);
        read_as.iter().filter(is).count() <= ways.iter().map(|way| way.iter().filter(is).count()).max().unwrap_or(0)
    };
    let went = went.get(1..).unwrap_or_default();
    let as_word = |plain: &str| plain.trim_end_matches('/').replace(char::is_whitespace, "_");
    let mut found = vec![];
    // What `echo` only prints still counts, but for the home folder by itself, as in `echo $HOME`: that says where it is and not what is in it.
    let read = LazyCell::new(|| misan_harness::named::without_words(raw));
    let is_home = |w: &str| w.trim_end_matches('/') == "~" || is_of_home(w) && !w.contains('/');
    let is_read_home = LazyCell::new(|| effects::files(&read).iter().flat_map(|w| paths_in(w)).any(|w| is_home(&w)));
    let is_all = LazyCell::new(|| told.is_some_and(|t| t.names_all) || misan_harness::named::names_all(command));
    for plain in plain {
        if is_home(&plain) && !*is_read_home {
            continue;
        }
        if misan_harness::named::is_device(&plain) || !plain.is_empty() && plain.trim_matches('/').is_empty() && !*is_all {
            continue;
        }
        // The look below knows from where a plain command goes up, and also counts the folder above if nothing is there.
        if told.is_some() && plain.starts_with("..") {
            continue;
        }
        let b = plain.as_bytes();
        // Git Bash writes a drive as /c/.
        let drive = b.len() > 1 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/');
        if drive && b.len() == 2 && has_slashes {
            continue;
        }
        // Not even looked at, since that alone can send the user's sign-in there.
        if let Some(folder) = share(&plain, cfg!(windows)) {
            found.push(Guess { word: as_word(&plain), folder, is_there: true });
            continue;
        }
        let mut paths = vec![];
        if cfg!(windows) && drive {
            paths.push(PathBuf::from(format!("{}:/{}", b[1] as char, plain.get(3..).unwrap_or(""))));
        } else if cfg!(windows) && b.len() > 1 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            // Without a slash, it goes on from where that drive is, which is mostly its root.
            paths.push(PathBuf::from(format!("{}:/{}", b[0] as char, plain[2..].trim_start_matches('/'))));
        } else if let Some(rest) = plain.strip_prefix('~') {
            paths.push(home.join(rest.trim_start_matches('/')));
        } else if plain.contains('/') && (plain.starts_with('$') || plain.starts_with('%')) {
            // Most variables with paths lead there. The home itself is among the words with `~`.
            if has_home && is_of_home(&plain) {
                continue;
            }
            // The look below knows most of them by their value. Others mostly lead there.
            let name: String = plain[1..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            let is_env = plain[1..].starts_with("env:");
            if plain.starts_with('$') && !name.is_empty() && !is_env && !name.starts_with(|c: char| c.is_ascii_digit()) && !unknown.contains(&name) {
                continue;
            }
            paths.push(home.clone());
        } else if plain.contains('/') && plain.split('/').any(|p| p == "..") || plain.starts_with('/') {
            // Two dots alone can also be a range. The look below tells that apart.
            paths.push(project.join(&plain));
            if !plain.starts_with('/') && !only_goes(&plain) {
                paths.extend(went.iter().map(|w| w.join(&plain)).filter(|p| !is_elsewhere(p) && p.exists()));
            }
        } else {
            continue;
        }
        for path in paths {
            if is_elsewhere(&path) {
                found.push(Guess { word: as_word(&plain), folder: path, is_there: true });
                continue;
            }
            // What is not there yet can't be read, but the folder that it will be in can.
            let Some((up, real)) = path.ancestors().find_map(|p| Some((p, p.canonicalize().ok()?))) else { continue };
            let (folder, is_there) = (folder_of(&real), up == path);
            let rest = path.strip_prefix(up).unwrap_or(Path::new(""));
            // A pattern right in this folder.
            let is_pattern = rest.iter().next().is_some_and(|n| n.to_string_lossy().contains(['*', '?', '[']));
            // It was only cut at a space or a pattern, and the look above knows where it leads.
            let start = display(&real.join(rest)).trim_end_matches('/').to_string();
            let leads_on = |f: &PathBuf| *f != folder && if is_pattern { f.starts_with(&folder) } else { display(f).starts_with(&start) };
            if !is_there && there.iter().any(leads_on) {
                continue;
            }
            // Much looks like a path and is none, such as an option. Then only the root of the drive is there, which was not meant.
            if folder.parent().is_some() || is_there || is_pattern {
                found.push(Guess { word: as_word(&plain), folder, is_there });
            }
        }
    }
    // The start of a name with a space, such as `/a/my` of `/a/my files/b`, is no name if the whole leads further.
    let is_start = |g: &Guess| {
        let leads_on = |w: &Guess| w.folder != g.folder && w.word.starts_with(&g.word) && w.folder.starts_with(&g.folder);
        !g.is_there && found.iter().any(leads_on)
    };
    let mut folders: Vec<_> = found.iter().filter(|g| !is_start(g)).map(|g| g.folder.clone()).collect();
    folders.extend(went.iter().filter(|w| !is_elsewhere(w)).filter_map(|w| w.canonicalize().ok()).filter(|w| w.is_dir()));
    // Also as the disk has the names, which finds those that go on after a bracket or a comma.
    // What is on another computer and named already isn't asked about twice.
    let is_new = |f: &PathBuf| !is_elsewhere(f) || !folders.iter().any(|o| o.starts_with(f));
    if let Some(home) = home.canonicalize().ok().filter(|h| there.contains(h) && !misan_harness::named::folders(&read, project).contains(h)) {
        there.remove(&home);
    }
    let more: Vec<_> = there.into_iter().filter(is_new).collect();
    folders.extend(more);
    folders
}

impl Plugin for Session {
    fn name(&self) -> &str {
        "clearance"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        if let Some(server) = self.clearance.server() {
            let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.into());
            if real(server).starts_with(real(to.settings().project())) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "The database with the cleared folders must not lie in the project."));
            }
            // Its password is enough to clear a folder.
            to.lock_away(server);
        }
        self.clearance.old_folder().into_iter().for_each(|f| to.guard(f));
        let state = to.state();
        // What can't be read may have known everything.
        let saved = state.get().map(|v: Value| serde_json::from_value(v).unwrap_or(Saved { read: BTreeSet::new(), apart: false, called: BTreeSet::new() }));
        let apart = saved.as_ref().is_none_or(|s| s.apart);
        let (read, called) = saved.map(|s| (s.read, s.called)).unwrap_or_default();
        let mut before: Vec<PathBuf> = read.into_iter().collect();
        before.push(to.settings().project().canonicalize()?);
        {
            let mut now = self.now();
            now.called.extend(called);
            (now.state, now.apart, now.id) = (Some(state), apart && !self.learned, to.session().into());
        }
        // What it once knew is still in its messages.
        if self.learned || !apart {
            self.learn(&self.clearance.load()?);
        }
        self.note(&before)?;
        let (session, settings) = (self.clone(), to.settings().clone());
        to.asks_more(move |look| session.asks(look, &settings));
        to.hooks(Notes { session: self.clone(), settings: to.settings().clone() });
        Ok(())
    }
}

struct Notes {
    session: Session,
    settings: Arc<Settings>,
}

impl Hooks for Notes {
    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        let session = self.session.clone();
        let lists = OnceCell::new();
        let folders = session.folders(call, &self.settings, || lists.get_or_init(|| session.clearance.load_soon()).as_ref().ok());
        if let Some(Err(e)) = lists.into_inner() {
            return Box::pin(async move { Err(format!("The list of folders that were read can't be read: {e}.")) });
        }
        let (service, asked) = {
            let mut now = session.now();
            let text = call_text(call);
            let at = now.asked.iter().position(|(c, _)| *c == text);
            (now.service.clone(), at.map(|i| now.asked.remove(i).1).unwrap_or_default())
        };
        let done = move || -> io::Result<()> {
            let mut folders = folders;
            if let Some(service) = service {
                // The call runs, so the user said yes to these.
                asked.iter().try_for_each(|f| session.clearance.clears(&service, f).map(drop))?;
                // Only now can a link to another computer be opened. It is cleared by where it leads, so it also counts by that.
                for f in folders.iter_mut().filter(|f| is_elsewhere(f)) {
                    let Ok(there) = real(f).map(|r| folder_of(&r)) else { continue };
                    let mut now = session.now();
                    now.called.remove(f);
                    now.called.insert(there.clone());
                    *f = there;
                }
                let folders = folders.iter().cloned().collect::<BTreeSet<_>>();
                let new = if folders.is_empty() { vec![] } else { session.clearance.not_cleared(&service, &folders)? };
                if let Some(f) = new.first() {
                    return Err(io::Error::other(format!("{service} may not see what is in {}", display(f))));
                }
            }
            if folders.is_empty() { Ok(()) } else { session.note(&folders) }
        };
        Box::pin(async { aside(done).await.map_err(|e| format!("{e}.")) })
    }

    /// Else something would be read that nobody noted.
    fn required(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Is {
    Main,
    Reviewer,
    Other,
}

struct Through {
    model: Arc<dyn Model>,
    service: Option<String>,
    is: Is,
    session: Session,
}

impl Model for Through {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn behind(&self) -> String {
        self.model.behind()
    }

    fn window(&self) -> Option<u64> {
        self.model.window()
    }
    fn is_local(&self) -> bool {
        self.model.is_local()
    }
    fn address(&self) -> Option<String> {
        self.model.address()
    }
    fn taking(&self, part: Part) -> Option<Arc<dyn Model>> {
        let is = match part {
            Part::Talks => Is::Main,
            Part::Reviews => Is::Reviewer,
        };
        Some(Arc::new(Through { model: self.model.clone(), service: self.service.clone(), is, session: self.session.clone() }))
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        if self.is == Is::Main {
            self.session.now().service = self.service.clone();
        }
        let Some(service) = &self.service else { return self.model.reply(r, heard) };
        let (session, to, is) = (self.session.clone(), service.clone(), self.is);
        let against = move || {
            let book = session.clearance.load()?;
            let all = session.against(&to, &book);
            let called = |all: Vec<_>| if all.is_empty() { book.not_cleared(&to, &session.now().called) } else { all };
            Ok(if is == Is::Reviewer { called(all) } else { all })
        };
        Box::pin(async move {
            let why = match aside(against).await {
                Ok(all) if all.is_empty() => return self.model.reply(r, heard).await,
                Ok(all) => {
                    let all: Vec<_> = all.iter().map(|p| display(p)).collect();
                    format!("this conversation has to do with what is in {}, and you have not cleared that for {service}", all.join(" and "))
                }
                Err(e) => format!("the list of cleared folders can't be read: {e}"),
            };
            // Not as rejected, since that could be taken for the service's word that the conversation is too long.
            Err(ModelError::new(ErrorKind::NotAllowed, format!("Nothing was sent, since {why}.")))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_with_two_slashes_is_a_share_on_windows_alone() {
        for (word, is) in [("//server/share/a b.txt", Some("//server/share")), ("//server", Some("//server")), ("/c/a", None), ("a//b", None)] {
            assert_eq!(share(word, true), is.map(PathBuf::from), "{word}");
            assert_eq!(share(word, false), None);
        }
        assert_eq!(paths_in(r"\\server\share\a"), ["//server/share/a"]);
        assert_eq!(paths_in(r"\\?\C:\a"), ["C:/a"]);
    }

    /// Such a link leads to another computer on Windows. It counts by its own name, and nothing looks behind it.
    #[cfg(unix)]
    #[test]
    fn a_link_to_another_computer_is_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().canonicalize().unwrap();
        std::fs::create_dir(at.join("project")).unwrap();
        std::os::unix::fs::symlink(r"\\?\UNC\server\share", at.join("away")).unwrap();
        let settings = Settings::new(&at.join("project")).unwrap();
        let file = at.join("away/a.txt");
        assert_eq!(named(&format!("cat {}", file.display()), &at.join("project"), &settings), [file]);
    }
}

#[cfg(all(test, unix))]
mod plain {
    use super::*;

    /// These once read a private folder without a question, since a value or a word was believed that doesn't hold there.
    const NOT_PLAIN: &[&str] = &[
        "HOME=$PWD/.home npm --version; cat $HOME/@/a", "env HOME=/app true; cat $HOME/@/a", "(HOME=src; true); cat $HOME/@/a", "bash -c 'HOME=src; true'; cat $HOME/@/a",
        "make HOME=src; cat $HOME/@/a", "docker run -e HOME=/app x; cat $HOME/@/a", "awk -v HOME=src 1; cat $HOME/@/a", "HOME= true; cat $HOME/@/a", "false && HOME=src; cat $HOME/@/a",
        "# HOME=src\ncat $HOME/@/a", "f() { local HOME=src; }\nf; cat $HOME/@/a", "[ $HOME = /app ] && exit; cat $HOME/@/a", "[[ $HOME = /app ]] && exit; cat $HOME/@/a",
        "if [ $HOME = /app ]; then exit; fi; cat $HOME/@/a", "echo \"HOME=/app\" && cat $HOME/@/a", "D=src; . src/env.sh; cat $D/a", "D=src; source src/env.sh; cat $D/a",
        "D=src; eval \"$(cat src/env.sh)\"; cat $D/a", "D=src; export $(cat src/env.sh); cat $D/a", "D=src; set -a; . x; cat $D/a", "true && D=.. || D=src; cat $D/../@/a",
        "D=src; npm --version D=..; cat $D/../@/a", "cd src && cat $OLDPWD/link/a", "f() {\n  grep -r X ..\n}\nf", "{\n  cd ..\n}\ncat @/a", "grep -r X {.,..}", "cd ..>/dev/null; cat @/a",
        "tar -cC.. @", "echo start # the 5\" one\ncat ../@/a", "echo Files' '; cat ../@/a", "tar -C/ -cf - ./tmp", "env -C/ cat ./tmp/a", "Get-ChildItem \\ -Recurse", "gci -Path:/", "gci ..,src",
        "& { gci .. }", "$d = Get-Content where.txt; gc \"$d/a.txt\"", "for D in x; do cat $D/a; done", "IFS=/; cat $HOME/@/a", "sh <<'E'\nHOME=src; cat $HOME/@/a\nE",
        "du -d 1 / 2 # it's", "cat $HOME/@/a; x=`y`",
    ];

    fn project() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().canonicalize().unwrap();
        for folder in ["project/src", "private", "shop"] {
            std::fs::create_dir_all(at.join(folder)).unwrap();
            std::fs::write(at.join(folder).join("a"), "").unwrap();
        }
        (dir, at.join("project"))
    }

    /// The closer look may only take a question away where nothing can mean something else.
    #[test]
    fn a_command_that_is_not_plain_names_all_that_the_rough_guess_does() {
        let (_dir, project) = project();
        for command in NOT_PLAIN.iter().map(|c| c.replace('@', "private")) {
            let (named, guess) = (named(&command, &project, &Settings::new(&project).unwrap()), guessed(&command, &project, true));
            assert!(misan_harness::named::plain(&command).is_none(), "{command}");
            assert!(!guess.is_empty() && guess.iter().all(|f| named.contains(f)), "{command}: {named:?} {guess:?}");
        }
    }

    /// Here not even the rough guess saw it.
    #[test]
    fn what_a_shell_means_by_other_words_counts_too() {
        let (_dir, project) = project();
        let (above, home) = (project.parent().unwrap().to_path_buf(), std::env::home_dir().unwrap().canonicalize().unwrap());
        for command in ["bash -c 'cd; cat private/a'", "if true; then cd; cat a; fi", "cd --; cat a", "cd -P; cat a", "command cd; cat a", "cd >/dev/null; cat a", "cat ${NOT_SET_x}/a"] {
            assert!(named(command, &project, &Settings::new(&project).unwrap()).contains(&home), "{command}");
        }
        for command in ["cat ${PWD%/*}/private/a", "cat `dirname $PWD`/private/a", "cat $(realpath .)/../private/a", "cat $(pwd -P)/../private/a", "cat \"$(dirname \"$0\")\"/../private/a"] {
            assert!(named(command, &project, &Settings::new(&project).unwrap()).contains(&above.join("private")), "{command}");
        }
        assert!(named("cat ${PWD/project/private}/a", &project, &Settings::new(&project).unwrap()).contains(&above));
        for command in ["du -d 1 / 2", "ls -w 80 /\n"] {
            assert!(named(command, &project, &Settings::new(&project).unwrap()).contains(&PathBuf::from("/")), "{command}");
        }
        std::os::unix::fs::symlink(above.join("private"), project.join("src/link")).unwrap();
        assert!(named("cat src/$NOT_SET_x/a", &project, &Settings::new(&project).unwrap()).contains(&above.join("private")));
        // Nothing of this is far away.
        for command in ["cd src && ls ../src", "cat > a.c <<'E' && make\n/* a */\nx = 1 / 2;\nE"] {
            assert!(named(command, &project, &Settings::new(&project).unwrap()).iter().all(|f| f.starts_with(&project)), "{command}: {:?}", named(command, &project, &Settings::new(&project).unwrap()));
        }
    }
}
