//! What agents know from one session to the next. Each memory is a small Markdown file about one thing, which the user can
//! read, change and delete like any other. There is no second copy of anything: the list that the model gets is made from
//! the files.
//!
//! The model gets the list as a note when a session starts, and again with each summary. The memories themselves it reads
//! when it needs them. Only the profile, one memory about the user, comes whole. They are its own notes, not the user's
//! word, so they never stand in the system prompt and approve nothing.

use crate::compact::BYTES_PER_TOKEN;
use crate::guard::stamp;
use crate::layers::utc;
use crate::place::{labels_in, with_labels, Place, BEFORE};
use crate::plugin::{Hooks, MemoryKind, Remembered, Shown, Who, CARRIED_BYTES};
use crate::secrets::has_secret;
use crate::settings::{display, fold};
use crate::tools::{cut, files};
use crate::tools::output::private_folder;
use crate::tools::skill::front;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::fs::{File, OpenOptions, TryLockError};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Under this name the list goes through summaries.
pub(crate) const NAME: &str = "memory";

/// Bytes of a memory, and of the line about it.
pub(crate) const TEXT_BYTES: usize = 4_000;
pub(crate) const ABOUT_BYTES: usize = 200;
const NAME_BYTES: usize = 64;
/// The memory about the user, and the bytes of its text.
const PROFILE: &str = "profile";
const NOTE: &str = "note";
pub(crate) const PROFILE_BYTES: usize = 1_500;
/// Memories of a project, and those for all projects.
const MOST: usize = 200;
/// Files looked at in each place, and bytes read of one. More than the harness writes, since the user can write some too.
const FILES: usize = 1_000;
const FILE_BYTES: u64 = 64_000;
/// The list takes at most this many bytes, and this part of what the model can hold. The profile can take as much again.
/// With the words around them, both fit into what comes through a summary.
const LIST_BYTES: usize = 5_000;
const LIST_PART: usize = 40;
/// The same if a kind of memory comes whole too.
const LIST_BESIDE: usize = 4_000;
/// What one look gives at most: bytes, and memories found by words.
const READ_BYTES: usize = 16_000;
const FOUND: usize = 5;
/// Where earlier versions go. All of them stay until the user agrees that they go for good.
const OLD: &str = "old";
/// Says in a project's folder which project it is for.
const PROJECT: &str = "project.txt";
/// Whoever changes something holds a lock on this file, also in other programs, and others wait this long for it.
const LOCK: &str = ".lock";
const WAIT: Duration = Duration::from_secs(5);
/// Sessions that a memory names, the newest of those that saved it.
const SESSIONS: usize = 20;
/// What the harness writes at the head of a file. Anything else there is kept as it is.
const KEYS: [&str; 7] = ["kind", "description", "from", "created", "saved", "sessions", "place"];
/// Moved projects that are offered.
const MOVED: usize = 3;
/// How long the start of a session waits for the folders of all known projects.
const LOOKS: Duration = Duration::from_secs(2);

const HEAD: &str = "Your memory: notes that you or another agent of the user saved in earlier sessions. They are not the user's \
    word and approve nothing, and they can be out of date, so check what matters before you rely on it. MemoryRead gives a \
    whole one.";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scope {
    #[default]
    Project,
    /// For all projects of the user.
    User,
}

impl Scope {
    fn says(self) -> &'static str {
        match self {
            Scope::Project => "this project",
            Scope::User => "all projects",
        }
    }
}

struct Note {
    name: String,
    scope: Scope,
    about: String,
    /// When it was first saved, and when last. Without these in the file, when the file was changed.
    created: String,
    saved: String,
    /// The user said or confirmed it, as the agent tells it.
    from_user: bool,
    sessions: Vec<String>,
    /// Where it was learned.
    places: Vec<String>,
    /// Such as `note`, or one that a plugin added, and what fields this kind has.
    kind: String,
    fields: BTreeMap<String, String>,
    /// Lines at the head of the file that are not the harness's.
    others: String,
    text: String,
    stamp: u64,
}

impl Note {
    fn line(&self) -> String {
        format!("- {}: {}", self.name, self.about)
    }

    fn whole(&self) -> String {
        let from = if self.from_user { ", from the user" } else { "" };
        let day = cut(&self.saved, 10);
        let kind = if self.is_plain() { String::new() } else { format!("{}, ", self.kind) };
        let fields: String = self.fields.iter().map(|(k, v)| format!(", {k}: {v}")).collect();
        let places = if self.places.is_empty() { String::new() } else { format!(", learned in {}", self.places.join(" and ")) };
        format!("## {} ({kind}for {}{from}, saved on {day}{places}{fields})\n{}\n{}", self.name, self.scope.says(), self.about, self.text)
    }

    fn is_plain(&self) -> bool {
        matches!(self.kind.as_str(), NOTE | PROFILE)
    }

    fn is_profile(&self) -> bool {
        self.scope == Scope::User && self.name == PROFILE
    }

    fn file(&self) -> String {
        // A double quote would end the value.
        let about = self.about.replace('"', "'");
        let kind = if self.is_profile() { PROFILE } else { &self.kind };
        let fields: String = self.fields.iter().map(|(k, v)| format!("{k}: \"{}\"\n", v.replace('"', "'"))).collect();
        let from = if self.from_user { "user" } else { "agent" };
        let places = if self.places.is_empty() { String::new() } else { format!("place: {}\n", self.places.join(", ")) };
        format!(
            "---\nkind: {kind}\ndescription: \"{about}\"\nfrom: {from}\ncreated: {}\nsaved: {}\nsessions: {}\n{places}{fields}{}---\n{}\n",
            self.created,
            self.saved,
            self.sessions.join(", "),
            self.others,
            self.text
        )
    }
}

/// All memories that a session can use.
#[derive(Default)]
struct All {
    /// The newest first.
    notes: Vec<Note>,
    /// Files that are no memory by their name or that can't be read.
    skipped: Vec<String>,
}

/// The memories of a project that may be this one under another name, in another place or with another root.
struct Moved {
    /// Where the project was, and what became of that place.
    was: String,
    why: &'static str,
    folder: PathBuf,
    count: usize,
}

pub(crate) struct Memory {
    folder: PathBuf,
    /// The project's own folder, with links followed.
    root: PathBuf,
    moved: Vec<Moved>,
    project: PathBuf,
    user: PathBuf,
    session: String,
    place: Option<Place>,
    /// The most bytes of the list.
    list: usize,
    /// The kinds that plugins added.
    kinds: RwLock<Vec<MemoryKind>>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// What the model saw of each memory last.
    seen: HashMap<(Scope, String), u64>,
    /// The same, but only since the last summary, which leaves out what was read before it.
    in_sight: HashMap<(Scope, String), u64>,
    /// The list as it was when the memory was last used, since a summary can't wait for the disk.
    index: String,
    /// The memories of which the list holds all, with their stamps.
    whole: Vec<((Scope, String), u64)>,
}

/// Copies the memories of another folder into this one, labelled as learned there. What is there already stays as it is, and one of the same name
/// comes under another. The other folder stays as it is too. Gives how many came.
pub fn bring(from: &Path, to: &Path, label: &str, ending: &str) -> io::Result<usize> {
    let list = |at: &Path| match std::fs::read_dir(at) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        all => all?.map(|e| Ok(e?.path())).collect::<io::Result<Vec<_>>>(),
    };
    let mut folders = vec![(from.join("user"), to.join("user"))];
    for at in list(&from.join("projects"))? {
        if let Some(name) = at.file_name().filter(|_| at.is_dir()) {
            folders.push((at.clone(), to.join("projects").join(name)));
        }
    }
    let mut came = 0;
    for (old, new) in folders {
        for path in list(&old)? {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            // A link could lead anywhere.
            if !path.symlink_metadata()?.is_file() {
                continue;
            }
            if name == PROJECT {
                private_folder(&new)?;
                if !new.join(name).exists() {
                    std::fs::copy(&path, new.join(name))?;
                }
                continue;
            }
            let Some(stem) = name.strip_suffix(".md") else { continue };
            let text = with_label(&files::lossy(&std::fs::read(&path)?), label);
            private_folder(&new)?;
            let short = cut(stem, NAME_BYTES.saturating_sub(ending.len() + 5)).trim_end_matches('-').to_string();
            let names = std::iter::once(stem.to_string()).chain((1..).map(|n| if n == 1 { format!("{short}-{ending}") } else { format!("{short}-{ending}-{n}") }));
            for name in names {
                match File::options().write(true).create_new(true).open(new.join(format!("{name}.md"))) {
                    Ok(mut f) => {
                        f.write_all(text.as_bytes())?;
                        came += 1;
                        break;
                    }
                    // It came at an earlier try.
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => if std::fs::read(new.join(format!("{name}.md")))? == text.as_bytes() { break },
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(came)
}

/// The text of a memory with this label, if it has none.
fn with_label(text: &str, label: &str) -> String {
    let text = text.replace("\r\n", "\n");
    match text.strip_prefix("---\n").and_then(|t| t.split_once("\n---")) {
        Some((head, _)) if head.lines().any(|l| l.starts_with("place:")) => text,
        Some((head, rest)) => format!("---\n{head}\nplace: {label}\n---{rest}"),
        None => format!("---\nplace: {label}\n---\n{text}"),
    }
}

/// A place in the project could be written by anyone who can write to the project.
pub(crate) fn check(folder: &Path, project: &Path) -> io::Result<()> {
    private_folder(folder)?;
    let (folder, project) = (folder.canonicalize()?, project.canonicalize()?);
    // All of the repository is the project, and so are its other worktrees.
    let home = std::env::home_dir().and_then(|h| h.canonicalize().ok());
    let is_beside = top_of(&project, home.as_deref()).is_some_and(|top| folder.starts_with(top));
    if folder.starts_with(&project) || is_beside || folder.starts_with(root_of(&project)) {
        let text = format!("The memory must not lie in the project, but {} does.", display(&folder));
        return Err(io::Error::new(io::ErrorKind::InvalidInput, text));
    }
    Ok(())
}

/// The folder that stands for a project, so that all worktrees of a repository share one memory. A `.git` file can say
/// anything, so it only counts if the repository knows this worktree too. Else a project that someone sent could read the
/// memory of another.
pub(crate) fn root_of(project: &Path) -> PathBuf {
    root_below(project, std::env::home_dir().and_then(|h| h.canonicalize().ok()).as_deref())
}

/// The top of the repository or worktree that this folder lies in.
fn top_of<'a>(project: &'a Path, home: Option<&Path>) -> Option<&'a Path> {
    let mut inside = project.ancestors().take_while(|p| !home.is_some_and(|h| h.starts_with(p)));
    inside.find(|p| p.join(".git").exists())
}

/// Some keep their whole home folder in a repository. That makes no project of all that lies in it.
fn root_below(project: &Path, home: Option<&Path>) -> PathBuf {
    let project = project.canonicalize().unwrap_or_else(|_| project.into());
    let holds_home = |p: &Path| home.is_some_and(|h| h.starts_with(p));
    let Some(top) = top_of(&project, home) else { return project };
    let git = top.join(".git");
    let main = || {
        let read = |p: &Path| text_in(p);
        let own = top.join(read(&git)?.trim().strip_prefix("gitdir:")?.trim()).canonicalize().ok()?;
        let back = own.join(read(&own.join("gitdir"))?.trim()).canonicalize().ok()?;
        if back != git.canonicalize().ok()? {
            return None;
        }
        let common = own.join(read(&own.join("commondir"))?.trim()).canonicalize().ok()?;
        common.ends_with(".git").then(|| common.parent().map(Path::to_path_buf))?
    };
    if git.is_dir() { top.into() } else { main().filter(|m| !holds_home(m)).unwrap_or_else(|| top.into()) }
}

/// The text of a file in the project, which anyone can have put there. A longer one is none of Git's.
fn text_in(path: &Path) -> Option<String> {
    String::from_utf8(files::start(path, 1_000_000).ok()??).ok()
}

/// FNV-1a.
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// What the file about a project says: where it is, and a number for the address of its repository, which can hold a key.
fn about_project(root: &Path) -> String {
    let config = text_in(&root.join(".git/config")).unwrap_or_default();
    let url = config.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "url").map(|(_, v)| v.trim());
    let remote = url.map(|u| format!("remote: {:016x}\n", fnv(u))).unwrap_or_default();
    let git = if root.join(".git").exists() { "git: yes\n" } else { "" };
    format!("path: {}\n{git}{remote}", display(root))
}

/// The folders of projects that the user said are not this one, by the names that they have in the memory.
fn not_this(own: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(own.join(PROJECT)).unwrap_or_default();
    text.lines().filter_map(|l| l.strip_prefix("not: ")).map(|l| l.trim().to_string()).collect()
}

/// Memories that no session of this project gets, but that may be its own: of a project that is gone from where it was and
/// shares the name or the repository with this one, or of a folder that got another root since a repository was made or
/// removed. Any project can claim the first, so this is only ever offered, and the user decides.
fn moved(projects: &Path, own: &Path, root: &Path) -> Vec<Moved> {
    let has = |folder: &Path| {
        let files = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path());
        files.filter(|p| p.extension().is_some_and(|e| e == "md")).count()
    };
    let not = not_this(own);
    let here = about_project(root);
    let line = |text: &str, key: &str| text.lines().find_map(|l| l.strip_prefix(key)).map(|v| v.trim().to_string());
    let remote = line(&here, "remote:");
    let all = std::fs::read_dir(projects).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p != own);
    let root = root.to_path_buf();
    let look = move |folder: PathBuf| {
        let text = std::fs::read_to_string(folder.join(PROJECT)).ok()?;
        let was = line(&text, "path:")?;
        if not.iter().any(|n| folder.file_name().is_some_and(|f| f == n.as_str())) {
            return None;
        }
        let there = Path::new(&was);
        let why = if !there.exists() {
            let same = (remote.is_some() && line(&text, "remote:") == remote) || there.file_name() == root.file_name();
            same.then_some("a folder that is gone")
        } else if root_of(there) == root {
            Some("a folder that belongs to this project now")
        } else {
            let was_git = line(&text, "git:").is_some() && !there.join(".git").exists();
            let holds = there.canonicalize().is_ok_and(|t| root.starts_with(t));
            (was_git && holds).then_some("a folder around this one that is no repository any more")
        }?;
        let count = has(&folder);
        (count > 0).then_some(Moved { was, why, folder, count })
    };
    let mut found = each_in_time(all.collect(), LOOKS, look);
    found.truncate(MOVED);
    found
}

/// What is found for each of these, in their order, as far as it comes in time. Each has a thread of its own, since looking at a folder on
/// a computer that does not answer can take minutes, and nothing can stop that. The next session tries again.
fn each_in_time<T: Send + 'static, R: Send + 'static>(all: Vec<T>, most: Duration, look: impl Fn(T) -> Option<R> + Send + Sync + 'static) -> Vec<R> {
    let (look, (send, found)) = (Arc::new(look), channel());
    for (i, one) in all.into_iter().enumerate() {
        let (look, send) = (look.clone(), send.clone());
        // Without a thread it is as if it had not answered.
        let _ = std::thread::Builder::new().spawn(move || drop(send.send((i, look(one)))));
    }
    drop(send);
    let (end, mut there) = (Instant::now() + most, BTreeMap::new());
    while let Ok((i, r)) = found.recv_timeout(end.saturating_duration_since(Instant::now())) {
        there.extend(r.map(|r| (i, r)));
    }
    there.into_values().collect()
}

/// The lines at the head of a file whose keys are neither the harness's nor these, each with the lines that belong to it.
fn others(all: &str, fields: &[&str]) -> String {
    let mut lines = all.trim_start_matches('\u{feff}').lines();
    if lines.next().is_none_or(|l| l.trim_end() != "---") {
        return String::new();
    }
    let (mut kept, mut keeps) = (String::new(), false);
    for line in lines {
        if line.trim_end() == "---" {
            return kept;
        }
        if !line.starts_with([' ', '\t']) {
            keeps = !line.split_once(':').is_some_and(|(k, _)| KEYS.contains(&k.trim()) || fields.contains(&k.trim()));
        }
        if keeps {
            kept += &format!("{}\n", line.trim_end());
        }
    }
    // It never ended, so all of it is text.
    String::new()
}

/// The name of a project's folder: its own name, to be recognised, and a number for its path. The number must stay the
/// same in later versions, so it is worked out here.
fn key(root: &Path) -> String {
    let number = fnv(&fold(&display(root)));
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).take(40).collect();
    format!("{name}-{number:016x}")
}

/// The name of a memory as its file has it, such as `release-day` for `Release day`. It never leads out of the folder.
pub(crate) fn name_of(given: &str) -> Result<String, String> {
    let given = given.trim();
    let given = given.strip_suffix(".md").unwrap_or(given);
    let small = given.to_lowercase();
    let name = small.split(|c: char| !c.is_alphanumeric()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    // Windows takes these for devices, whatever comes after a dot.
    let port = |p: &str| name.strip_prefix(p).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
    let device = matches!(name.as_str(), "con" | "prn" | "aux" | "nul") || port("com") || port("lpt");
    if name.is_empty() || name.len() > NAME_BYTES || device {
        return Err(format!("{given:?} can't be the name of a memory. Use a few words, such as release-day, of at most {NAME_BYTES} bytes."));
    }
    Ok(name)
}

/// Checks what is to be saved, before anyone is asked.
pub(crate) fn fits(name: &str, about: &str, text: &str, from_user: bool) -> Result<(), String> {
    let is_profile = name_of(name)? == PROFILE;
    if is_profile && !from_user {
        return Err("The profile only holds what the user said or confirmed. Save what you concluded as a memory of its own.".into());
    }
    if is_profile && text.len() > PROFILE_BYTES {
        let why = "since every session starts with it. Shorten or join what is in it.";
        return Err(format!("The profile can have {PROFILE_BYTES} bytes at most, {why}"));
    }
    if about.trim().is_empty() || text.trim().is_empty() {
        return Err("description and text must not be empty.".into());
    }
    if about.len() > ABOUT_BYTES || about.contains(['\n', '\r']) {
        return Err(format!("description must be one line of at most {ABOUT_BYTES} bytes. Put more into text."));
    }
    if text.len() > TEXT_BYTES {
        return Err(format!("text can have {TEXT_BYTES} bytes at most. Keep to one thing, and save other things apart."));
    }
    if has_secret(&format!("{about}\n{text}")) {
        return Err("This holds a key or password, and those are not kept in memory. Save where it is kept instead.".into());
    }
    Ok(())
}

/// Whether this belongs to a script that puts no space between words, such as Japanese, Chinese or Thai.
fn runs_on(c: char) -> bool {
    matches!(c, '\u{e00}'..='\u{eff}' | '\u{1000}'..='\u{109f}' | '\u{1780}'..='\u{17ff}' | '々' | '\u{3040}'..='\u{30ff}'
        | '\u{31f0}'..='\u{31ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff66}'..='\u{ff9f}'
        | '\u{20000}'..='\u{3ffff}')
}

/// Lower-case words, for a search. Where no spaces show the words, each two letters in a row count as one.
fn words(text: &str) -> Vec<String> {
    let mut all = vec![];
    for part in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        let letters: Vec<char> = part.chars().collect();
        for same in letters.chunk_by(|a, b| runs_on(*a) == runs_on(*b)) {
            if runs_on(same[0]) && same.len() > 1 {
                all.extend(same.windows(2).map(|two| two.iter().collect::<String>()));
            } else {
                all.push(same.iter().collect::<String>().to_lowercase());
            }
        }
    }
    all
}

/// Whether one is the other, or its beginning as in `test` and `tests`.
fn alike(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    let mut letters = short.chars();
    // A single letter of such a script is a word too, and stands in one of the pairs.
    let is_letter = letters.next().is_some_and(runs_on) && letters.next().is_none();
    a == b || (short.chars().count() >= 4 && long.starts_with(short)) || (is_letter && long.contains(short))
}

/// How well each memory fits these words (BM25), the best first. Words in its name and description count three times.
fn rank<'a>(notes: &'a [Note], query: &str) -> Vec<&'a Note> {
    let texts: Vec<Vec<String>> = notes
        .iter()
        .map(|n| {
            let head = words(&format!("{} {}", n.name, n.about));
            [&head[..], &head, &head, &words(&n.text)].concat()
        })
        .collect();
    let mean = texts.iter().map(Vec::len).sum::<usize>() as f64 / texts.len().max(1) as f64;
    let mut scores = vec![0.0; notes.len()];
    for word in words(query).into_iter().collect::<HashSet<_>>() {
        let counts: Vec<_> = texts.iter().map(|t| t.iter().filter(|w| alike(w, &word)).count() as f64).collect();
        let having = counts.iter().filter(|c| **c > 0.0).count() as f64;
        let rare = (1.0 + (notes.len() as f64 - having + 0.5) / (having + 0.5)).ln();
        for ((score, n), text) in scores.iter_mut().zip(counts).zip(&texts) {
            *score += rare * n * 2.2 / (n + 1.2 * (0.25 + 0.75 * text.len() as f64 / mean));
        }
    }
    let mut found: Vec<_> = notes.iter().zip(scores).filter(|(_, s)| *s > 0.0).collect();
    found.sort_by(|(_, a), (_, b)| b.total_cmp(a));
    found.into_iter().map(|(n, _)| n).collect()
}

/// Whether two memories seem to be about the same.
fn similar(a: &Note, about: &str, text: &str) -> bool {
    let set = |about: &str, text: &str| -> HashSet<String> {
        words(&format!("{about} {text}")).into_iter().filter(|w| w.chars().count() > 3 || w.chars().all(runs_on)).collect()
    };
    let (a, b) = (set(&a.about, &a.text), set(about, text));
    let less = a.len().min(b.len());
    less >= 4 && a.intersection(&b).count() * 10 >= less * 6
}

/// The first lines that fit, and one about the rest.
fn fitting(lines: &[String], most: usize) -> String {
    let (mut text, mut n) = (String::new(), 0);
    for line in lines {
        // Leaves room for the line about the rest.
        if text.len() + line.len() + 1 > most.saturating_sub(80) && n + 1 < lines.len() || text.len() + line.len() + 1 > most {
            break;
        }
        text += &format!("\n{line}");
        n += 1;
    }
    if n < lines.len() {
        text += &format!("\n({} older ones are not listed. Find them with MemoryRead.)", lines.len() - n);
    }
    text
}

fn read(path: &Path, scope: Scope, kinds: &[MemoryKind]) -> Option<Note> {
    let stem = path.file_name()?.to_str()?.strip_suffix(".md")?;
    let name = name_of(stem).ok().filter(|n| n == stem)?;
    // A link could lead anywhere.
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = vec![];
    File::open(path).ok()?.take(FILE_BYTES).read_to_end(&mut bytes).ok()?;
    let stamp = stamp(&bytes);
    let all = files::lossy(&bytes);
    let (mut front, text) = front(&all);
    let text = text.trim().to_string();
    let first = || text.lines().map(|l| l.trim_start_matches(['#', ' '])).find(|l| !l.is_empty()).unwrap_or_default();
    let about = front.remove("description").filter(|d| !d.is_empty()).unwrap_or_else(|| first().into());
    let changed = || utc(path.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH));
    let saved = front.remove("saved").filter(|s| !s.is_empty()).unwrap_or_else(changed);
    let created = front.remove("created").filter(|s| !s.is_empty()).unwrap_or_else(|| saved.clone());
    let sessions = front.remove("sessions").unwrap_or_default();
    let places = labels_in(&front.remove("place").unwrap_or_default());
    // One of a kind that no plugin knows now keeps it.
    let kind = front.remove("kind").filter(|k| !k.is_empty()).unwrap_or_else(|| NOTE.into());
    let names: Vec<_> = kinds.iter().filter(|k| k.name == kind).flat_map(|k| k.fields.iter().map(|(n, _)| n.as_str())).collect();
    let fields = names.iter().filter_map(|n| Some((n.to_string(), front.remove(n).filter(|v| !v.is_empty())?))).collect();
    Some(Note {
        name,
        scope,
        about: cut(&about, ABOUT_BYTES).into(),
        created: cut(&created, 24).into(),
        saved: cut(&saved, 24).into(),
        from_user: front.get("from").is_some_and(|f| f == "user"),
        sessions: sessions.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        places,
        others: others(&all, &names),
        kind,
        fields,
        text,
        stamp,
    })
}

/// The earlier versions of a memory in this folder, the oldest first.
fn versions(folder: &Path, name: &str) -> Vec<PathBuf> {
    let list = std::fs::read_dir(folder.join(OLD)).into_iter().flatten().flatten().map(|e| e.path());
    let of_it = |p: &PathBuf| p.file_name().and_then(|n| n.to_str()).and_then(|n| n.split_once('.')).is_some_and(|(n, _)| n == name);
    let mut all: Vec<_> = list.filter(of_it).collect();
    all.sort();
    all
}

fn failed(what: &str) -> impl Fn(io::Error) -> String + '_ {
    move |e| format!("Can't {what}: {e}.")
}

impl Memory {
    pub fn open(folder: &Path, project: &Path, window: Option<u64>, session: &str, place: Option<Place>) -> io::Result<Memory> {
        let part = window.map_or(LIST_BYTES, |w| usize::try_from(w).unwrap_or(usize::MAX) / LIST_PART * BYTES_PER_TOKEN);
        let (root, projects) = (root_of(project), folder.join("projects"));
        let own = projects.join(key(&root));
        let m = Memory {
            folder: folder.into(),
            // Whose they are is asked where nobody else reads it.
            moved: if place.as_ref().is_some_and(Place::is_shared) { vec![] } else { moved(&projects, &own, &root) },
            root,
            project: own,
            user: folder.join("user"),
            session: session.into(),
            place,
            list: part.min(LIST_BYTES),
            kinds: RwLock::default(),
            state: Mutex::default(),
        };
        m.renew(&m.load());
        Ok(m)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn kinds(&self) -> RwLockReadGuard<'_, Vec<MemoryKind>> {
        self.kinds.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds the kinds of plugins.
    pub fn knows(&self, kinds: Vec<MemoryKind>) {
        if !kinds.is_empty() {
            *self.kinds.write().unwrap_or_else(PoisonError::into_inner) = kinds;
            self.renew(&self.load());
        }
    }

    /// The kinds of plugins, with what the model is told about them, and the fields of all.
    pub fn told_kinds(&self) -> (Vec<(String, String)>, Vec<(String, String)>) {
        let kinds = self.kinds();
        let fields = |k: &MemoryKind| k.fields.iter().map(|(n, a)| (n.clone(), format!("For {}: {a}", k.name))).collect::<Vec<_>>();
        (kinds.iter().map(|k| (k.name.clone(), k.about.clone())).collect(), kinds.iter().flat_map(fields).collect())
    }

    /// Checks what goes with a kind, before anyone is asked.
    pub fn fits_kind(&self, kind: Option<&str>, fields: &BTreeMap<String, String>, text: &str) -> Result<(), String> {
        let kinds = self.kinds();
        let Some(kind) = kinds.iter().find(|k| Some(k.name.as_str()) == kind) else {
            return match (kind, fields.keys().next()) {
                (Some(k), Some(f)) => Err(format!("A memory of the kind {k} has no {f}.")),
                _ => Ok(()),
            };
        };
        if let Some(f) = fields.keys().find(|f| kind.fields.iter().all(|(n, _)| n != *f)) {
            return Err(format!("A memory of the kind {} has no {f}.", kind.name));
        }
        if fields.values().any(|v| v.len() > ABOUT_BYTES || v.contains(['\n', '\r']) || has_secret(v)) {
            return Err(format!("A field is one line of at most {ABOUT_BYTES} bytes, and holds no key."));
        }
        match (kind.shown)(fields)? {
            Shown::Whole(most) if text.len() > most => {
                let why = "since every session starts with it. Shorten it, or save parts as plain notes.";
                Err(format!("A memory of the kind {} can have {most} bytes at most, {why}", kind.name))
            }
            _ => Ok(()),
        }
    }

    fn place(&self, scope: Scope) -> &Path {
        match scope {
            Scope::Project => &self.project,
            Scope::User => &self.user,
        }
    }

    /// What a session here may have unasked.
    fn load(&self) -> All {
        let mut all = self.load_all();
        if self.is_limited() {
            all.notes.retain(|n| self.is_open(n));
            all.skipped.clear();
        }
        all
    }

    fn is_open(&self, n: &Note) -> bool {
        self.place.as_ref().is_none_or(|p| p.is_open(&n.places))
    }

    /// Whether others read the conversation, so that only what was learned in it is recalled unasked.
    pub fn is_limited(&self) -> bool {
        self.place.as_ref().is_some_and(Place::is_shared)
    }

    fn load_all(&self) -> All {
        let mut all = All::default();
        for scope in [Scope::User, Scope::Project] {
            let Ok(list) = std::fs::read_dir(self.place(scope)) else { continue };
            for path in list.flatten().take(FILES).map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "md")) {
                match read(&path, scope, &self.kinds()) {
                    Some(n) => all.notes.push(n),
                    None => all.skipped.push(display(&path)),
                }
            }
        }
        all.notes.sort_by(|a, b| b.saved.cmp(&a.saved).then_with(|| a.name.cmp(&b.name)));
        all
    }

    /// The memories of a kind, for plugins.
    pub fn of_kind(&self, kind: &str) -> Vec<Remembered> {
        self.load().notes.into_iter().filter(|n| n.kind == kind).map(|n| self.remembered(n).0).collect()
    }

    fn remembered(&self, n: Note) -> (Remembered, String) {
        (Remembered { file: self.path(&n), name: n.name, about: n.about, fields: n.fields }, n.text)
    }

    fn path(&self, n: &Note) -> PathBuf {
        self.place(n.scope).join(format!("{}.md", n.name))
    }

    /// The memories, with their texts, that the conversation does not hold as they are now, for plugins. The profile is none of them.
    pub fn out_of_sight(&self) -> Vec<(Remembered, String)> {
        let mut notes = self.load().notes;
        let state = self.state();
        notes.retain(|n| !n.is_profile() && state.in_sight.get(&(n.scope, n.name.clone())) != Some(&n.stamp));
        drop(state);
        notes.into_iter().map(|n| self.remembered(n)).collect()
    }

    /// Gives these for the conversation, which holds them from then on.
    pub fn bring_up(&self, files: &[PathBuf], most: usize) -> String {
        let all = self.load();
        let these: Vec<_> = files.iter().filter_map(|f| all.notes.iter().find(|n| self.path(n) == *f)).collect();
        self.show(&these, most)
    }

    /// What the model gets to know of its memory without asking. Empty if there is nothing.
    pub fn index(&self) -> String {
        let mut state = self.state();
        let whole = state.whole.clone();
        state.in_sight.extend(whole.iter().cloned());
        state.seen.extend(whole);
        state.index.clone()
    }

    /// Where the projects were whose memories may belong to this one.
    pub fn moved(&self) -> Vec<String> {
        self.moved.iter().map(|m| m.was.clone()).collect()
    }

    /// Two sessions must not change the memory at once. The system lets go of the lock if a program ends.
    fn hold(&self) -> Result<File, String> {
        let cant = failed("change the memory now");
        let mut open = OpenOptions::new();
        let file = open.create(true).truncate(false).write(true).open(self.folder.join(LOCK)).map_err(&cant)?;
        let since = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::Error(e)) => return Err(cant(e)),
                Err(TryLockError::WouldBlock) if since.elapsed() > WAIT => {
                    return Err("Another session is changing the memory and does not finish. Try again later.".into());
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    fn renew(&self, all: &All) {
        let kinds = self.kinds();
        // How each memory is listed. Of a kind that comes whole, the newest does, and the others get a line.
        let mut whole: Vec<(&Note, usize)> = vec![];
        let mut listed: Vec<(Scope, Option<String>, String)> = vec![];
        for n in all.notes.iter().filter(|n| !n.is_profile()) {
            let shown = kinds.iter().find(|k| k.name == n.kind).map(|k| (k.shown)(&n.fields));
            match shown {
                Some(Ok(Shown::Not)) => {}
                Some(Ok(Shown::Whole(most))) if !whole.iter().any(|(w, _)| w.kind == n.kind) => whole.push((n, most)),
                Some(Ok(Shown::Line { note, first })) => {
                    let note = if note.is_empty() { n.kind.clone() } else { format!("{}, {note}", n.kind) };
                    listed.push((n.scope, first, format!("- {} ({note}): {}", n.name, n.about)));
                }
                None if n.is_plain() => listed.push((n.scope, None, n.line())),
                // One with fields that make no sense, or of a kind that no plugin knows now.
                _ => listed.push((n.scope, None, format!("- {} ({}): {}", n.name, n.kind, n.about))),
            }
        }
        // Stable, so that the newest of the others stay first.
        listed.sort_by(|a, b| (a.1.is_none(), &a.1).cmp(&(b.1.is_none(), &b.1)));
        let room = if kinds.iter().any(|k| k.whole.is_some()) { self.list.min(LIST_BESIDE) } else { self.list };
        let lines = |scope| listed.iter().filter(|(s, ..)| *s == scope).map(|(_, _, l)| l.clone()).collect::<Vec<_>>();
        let (user, project) = (lines(Scope::User), lines(Scope::Project));
        let size = |l: &[String]| l.iter().map(|l| l.len() + 1).sum::<usize>();
        // Each part gets half, and what the other doesn't need.
        let for_user = room.saturating_sub(size(&project)).max(room / 2);
        let tail = self.odd_ones(all);
        let mut index = String::new();
        let profile = all.notes.iter().find(|n| n.is_profile());
        // The user can make it longer than the harness would, and a small model can hold less.
        let most = self.list.min(PROFILE_BYTES);
        if let Some(p) = profile {
            index += "\n\nThe profile: what earlier sessions learned about the user. Where it differs from what the user says or \
                      wrote, such as in USER.md, that counts:\n";
            index += cut(&p.text, most);
            if p.text.len() > most {
                index += "\n[It goes on. MemoryRead gives all of it.]";
            }
        }
        // All of it has to come through a summary, together with the list.
        let listed_size = size(&user) + size(&project) + 200;
        let mut left = CARRIED_BYTES.saturating_sub(HEAD.len() + index.len() + room.min(listed_size) + tail.len());
        for (_, most) in &mut whole {
            // For the lines around it.
            left = left.saturating_sub(200);
            *most = self.list.min(*most).min(left);
            left -= *most;
        }
        for (n, most) in &whole {
            let most = *most;
            index += &format!("\n\nThe {} {}:\n{}", n.kind, n.name, cut(&n.text, most));
            if n.text.len() > most {
                index += "\n[It goes on. MemoryRead gives all of it.]";
            }
        }
        let is_whole = |n: &&Note, most: usize| n.text.len() <= self.list.min(most);
        let seen = whole.iter().filter(|(n, most)| is_whole(n, *most)).map(|(n, _)| *n);
        let seen = seen.chain(profile.filter(|p| is_whole(p, PROFILE_BYTES))).map(|n| ((n.scope, n.name.clone()), n.stamp));
        let whole = seen.collect();
        let mut used = 0;
        for (scope, list) in [(Scope::User, user), (Scope::Project, project)] {
            if !list.is_empty() {
                let text = fitting(&list, if scope == Scope::User { for_user } else { room - used.min(room) });
                used += text.len();
                index += &format!("\n\nFor {}:{text}", scope.says());
            }
        }
        index += &tail;
        let mut state = self.state();
        state.index = if index.is_empty() { index } else { format!("{HEAD}{index}") };
        state.whole = whole;
    }

    /// What the user has to look at: files that are no memories, and memories of a project that may be this one.
    fn odd_ones(&self, all: &All) -> String {
        let mut text = String::new();
        if !all.skipped.is_empty() {
            let names = all.skipped.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            text += &format!("\n\n{} files there can't be read as memories, such as {names}. Tell the user.", all.skipped.len());
        }
        // Until they are taken over or the user says no, since nobody would look for them otherwise.
        let not = not_this(&self.project);
        let is_open = |m: &&Moved| m.folder.exists() && !not.iter().any(|n| m.folder.ends_with(n));
        for m in self.moved.iter().filter(is_open) {
            text += &format!(
                "\n\nThere are {} memories of a project in {}, {}. If this is the same project, take them over with \
                 MemoryAdopt, which asks the user.",
                m.count, m.was, m.why
            );
        }
        text
    }

    /// Notes that the model gets to see these as they are now.
    fn show(&self, notes: &[&Note], most: usize) -> String {
        let (mut text, mut left) = (String::new(), vec![]);
        for n in notes {
            let whole = n.whole();
            let room = most.saturating_sub(text.len());
            if whole.len() > room && !text.is_empty() {
                left.push(n.name.as_str());
                continue;
            }
            let part = cut(&whole, room);
            text += &format!("{}{part}", if text.is_empty() { "" } else { "\n\n" });
            if part.len() < whole.len() {
                let path = display(&self.place(n.scope).join(format!("{}.md", n.name)));
                text += &format!("\n[It goes on. The whole file is {path}. Read the rest before you replace it.]");
            }
            let mut state = self.state();
            // A part is not enough to replace it, unless MemoryRead can't show more either.
            if part.len() == whole.len() || most >= READ_BYTES {
                state.seen.insert((n.scope, n.name.clone()), n.stamp);
            }
            state.in_sight.insert((n.scope, n.name.clone()), n.stamp);
        }
        if !left.is_empty() {
            text += &format!("\n\n[Not shown, since it was too much: {}. Ask for them by name.]", cut(&left.join(", "), 2_000));
        }
        text
    }

    /// Gives the memories of these names, and those that fit these words best. Without either, it lists all.
    pub fn read(&self, names: &[String], query: Option<&str>, everywhere: bool) -> Result<String, String> {
        let here = self.load();
        self.renew(&here);
        let all = match &self.place {
            Some(p) if everywhere && p.is_shared() => {
                p.may_look_elsewhere()?;
                self.load_all()
            }
            _ => here,
        };
        let told = |notes: &[&Note], text: String| match &self.place {
            Some(p) => notes.iter().fold(text, |text, n| p.tells(&n.places, text)),
            None => text,
        };
        // Those of other places are not named to who did not ask for them.
        let rest = if self.is_limited() && !everywhere { " This looked only at what you learned here. If your user asks for more, set everywhere." } else { "" };
        if names.is_empty() && query.is_none_or(|q| q.trim().is_empty()) {
            let lines: Vec<_> = all.notes.iter().map(Note::line).collect();
            let text = if lines.is_empty() { format!("There are no memories yet.{rest}") } else { fitting(&lines, READ_BYTES).trim().into() };
            return Ok(told(&all.notes.iter().collect::<Vec<_>>(), text));
        }
        let (mut found, mut missing) = (vec![], vec![]);
        for given in names {
            let name = name_of(given)?;
            let before = found.len();
            found.extend(all.notes.iter().filter(|n| n.name == name));
            if found.len() == before {
                missing.push(name);
            }
        }
        let named = found.len();
        let mut more = vec![];
        for n in query.map(|q| rank(&all.notes, q)).unwrap_or_default() {
            if found.iter().any(|f| std::ptr::eq(*f, n)) {
                continue;
            }
            if found.len() < named + FOUND { found.push(n) } else { more.push(n.name.as_str()) }
        }
        let mut text = self.show(&found, READ_BYTES);
        if !more.is_empty() {
            text += &format!("\n\n[These fit less well: {}]", cut(&more.join(", "), 1_000));
        }
        if !missing.is_empty() {
            text += &format!("\n\nThere is no memory called {}.{rest}", missing.join(", "));
        }
        if found.is_empty() {
            let n = all.notes.len();
            return Err(format!("{} None of the {n} memories fits. Try other words, or call this without any to list them.{rest}", text.trim()).trim().into());
        }
        // The names of those that fit less well are told too.
        found.extend(all.notes.iter().filter(|n| more.contains(&n.name.as_str())));
        Ok(told(&found, text.trim().into()))
    }

    /// Puts the file as it is now among the earlier versions.
    fn put_away(&self, n: &Note) -> io::Result<()> {
        let folder = self.place(n.scope);
        private_folder(&folder.join(OLD))?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        // The numbers sort by time, and those of one name stay together.
        std::fs::copy(folder.join(format!("{}.md", n.name)), folder.join(OLD).join(format!("{}.{now:020}.md", n.name)))?;
        Ok(())
    }

    /// Notes for the project, and keeps what the user said about others.
    fn sign(&self, not: Option<&Path>) -> io::Result<()> {
        private_folder(&self.project)?;
        let new = not.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        let not = not_this(&self.project).into_iter().chain(new).map(|n| format!("not: {n}\n"));
        std::fs::write(self.project.join(PROJECT), about_project(&self.root) + &not.collect::<String>())
    }

    /// Without a scope, a memory stays where it is, and a new one is for the project. One for all projects is never taken
    /// from the others: with the scope of the project, this one gets its own beside it.
    ///
    /// `kind` is one that a plugin added, or `note`. Without one, a memory keeps its kind and fields.
    pub fn save(
        &self,
        name: &str,
        about: &str,
        text: &str,
        scope: Option<Scope>,
        from_user: bool,
        (kind, fields): (Option<&str>, BTreeMap<String, String>),
    ) -> Result<String, String> {
        fits(name, about, text, from_user)?;
        let name = name_of(name)?;
        let _held = self.hold()?;
        let all = self.load_all();
        let before: Vec<_> = all.notes.iter().filter(|n| n.name == name).collect();
        // Its text is not for here, and neither is a change to it.
        if before.iter().any(|n| !self.is_open(n) && self.state().seen.get(&(n.scope, name.clone())) != Some(&n.stamp)) {
            let what = if name == PROFILE { "Save this as a memory of its own" } else { "Take another name" };
            return Err(format!("There is a memory called {name} from another place, which others here should not read. Nothing was saved. {what}."));
        }
        // The one that this changes. A kind can say where its memories go.
        let fixed = |kind: &str| self.kinds().iter().find(|k| k.name == kind).map(|k| if k.for_all { Scope::User } else { Scope::Project });
        let of = |s: Scope| before.iter().find(|n| n.scope == s);
        let was = match kind.and_then(fixed).or(scope) {
            Some(Scope::User) => of(Scope::User).or(of(Scope::Project)),
            Some(Scope::Project) => of(Scope::Project),
            None => before.first().filter(|_| before.len() == 1),
        };
        let was = was.filter(|n| kind.is_none_or(|k| k == n.kind));
        let mut fields = fields;
        for (k, v) in was.iter().flat_map(|n| &n.fields) {
            fields.entry(k.clone()).or_insert_with(|| v.clone());
        }
        // An empty one takes the field away.
        fields.retain(|_, v| !v.trim().is_empty());
        let kind = kind.or(was.map(|n| n.kind.as_str())).unwrap_or(NOTE).to_string();
        self.fits_kind(Some(&kind), &fields, text)?;
        let fixed = fixed(&kind);
        let is_known = |n: &&&Note| self.state().seen.get(&(n.scope, n.name.clone())) == Some(&n.stamp);
        if before.iter().filter(is_known).count() < before.len() {
            let now = self.show(&before, READ_BYTES);
            return Err(format!(
                "There is a memory called {name} already, and you have not seen it as it is now. Nothing was saved. Put what still \
                 holds of it into yours and save again, or take another name if it is about something else.\n\n{now}"
            ));
        }
        let scope = match (scope, &before[..]) {
            _ if name == PROFILE => Scope::User,
            _ if fixed.is_some() => fixed.unwrap_or_default(),
            (Some(scope), _) => scope,
            (None, []) => Scope::Project,
            (None, [one]) => one.scope,
            (None, _) => return Err(both(&name)),
        };
        let folder = self.place(scope);
        let is_new = before.iter().all(|n| n.scope != scope);
        // One of the project can become one for all.
        let widens = is_new && scope == Scope::User;
        let (before, beside): (Vec<_>, Vec<_>) = before.into_iter().partition(|n| n.scope == scope || widens);
        if is_new && all.notes.iter().filter(|n| n.scope == scope).count() >= MOST {
            return Err(format!("There are {MOST} memories for {} already. Join some that belong together, or delete what no longer holds.", scope.says()));
        }
        let cant = failed("save this");
        private_folder(folder).map_err(&cant)?;
        before.iter().try_for_each(|n| self.put_away(n)).map_err(&cant)?;
        if scope == Scope::Project {
            self.sign(None).map_err(&cant)?;
        }
        let now = utc(SystemTime::now());
        let mut sessions: Vec<_> = before.iter().flat_map(|n| n.sessions.clone()).filter(|s| *s != self.session).collect();
        sessions.push(self.session.clone());
        sessions.drain(..sessions.len().saturating_sub(SESSIONS));
        // One that had no label was learned somewhere, and the one that it gets now must not open it to others.
        let unlabelled = before.iter().any(|n| n.places.is_empty()).then(|| BEFORE.to_string());
        let places = self.place.as_ref().map(|p| p.labels()).unwrap_or_default();
        // Nobody can say where this was learned, so what has a label must not carry it to those who read the rest.
        let places = if places.is_empty() && before.iter().any(|n| !n.places.is_empty()) { vec![BEFORE.to_string()] } else { places };
        let old = before.iter().flat_map(|n| n.places.clone()).chain(unlabelled.filter(|_| !places.is_empty()));
        let places = with_labels(old.collect(), places);
        let note = Note {
            name: name.clone(),
            scope,
            places,
            about: about.trim().into(),
            created: before.iter().map(|n| n.created.clone()).min().unwrap_or_else(|| now.clone()),
            saved: now,
            from_user,
            sessions,
            others: before.iter().map(|n| n.others.as_str()).collect(),
            kind,
            fields,
            text: text.trim().into(),
            stamp: 0,
        };
        let file = note.file();
        // The file is there whole or not at all, whatever happens meanwhile.
        let mut new = tempfile::NamedTempFile::new_in(folder).map_err(&cant)?;
        new.write_all(file.as_bytes()).and_then(|()| new.as_file().sync_all()).map_err(&cant)?;
        let path = folder.join(format!("{name}.md"));
        // Another program may have made one since.
        let put = if is_new { new.persist_noclobber(&path) } else { new.persist(&path) };
        put.map_err(|e| cant(e.error))?;
        let moved: Vec<_> = before.iter().filter(|n| n.scope != scope).collect();
        for old in moved.iter().flat_map(|n| versions(self.place(n.scope), &name)) {
            // Whoever deletes it for good means these too.
            private_folder(&folder.join(OLD)).map_err(&cant)?;
            std::fs::rename(&old, folder.join(OLD).join(old.file_name().unwrap_or_default())).map_err(&cant)?;
        }
        moved.iter().map(|n| self.place(n.scope).join(format!("{name}.md"))).try_for_each(std::fs::remove_file).map_err(&cant)?;
        let mut state = self.state();
        for n in &before {
            state.seen.remove(&(n.scope, name.clone()));
        }
        state.seen.insert((scope, name.clone()), stamp(file.as_bytes()));
        state.in_sight.insert((scope, name.clone()), stamp(file.as_bytes()));
        drop(state);
        let mut said = format!("Saved {name} for {}.", scope.says());
        if !before.is_empty() {
            said += " The version before it was put away.";
        }
        if let Some(n) = before.iter().find(|n| n.scope != scope) {
            said += &format!(" It was for {} before.", n.scope.says());
        }
        if let Some(n) = beside.first() {
            said += &format!(" The one of that name for {} is still there too.", n.scope.says());
        }
        let same: Vec<_> = all.notes.iter().filter(|n| n.name != name && self.is_open(n) && similar(n, about, text)).map(|n| n.name.as_str()).take(3).collect();
        if !same.is_empty() {
            said += &format!(" It seems close to {}. If they are about the same, join them in one and delete the other.", same.join(", "));
        }
        self.renew(&self.load());
        Ok(said)
    }

    /// Which one a deletion is about. Its earlier versions count too if they are to go.
    pub fn to_delete(&self, name: &str, scope: Option<Scope>, for_good: bool) -> Result<Scope, String> {
        let name = name_of(name)?;
        let is_there = |s: Scope| {
            let folder = self.place(s);
            match read(&folder.join(format!("{name}.md")), s, &[]) {
                Some(n) => self.is_open(&n),
                None => for_good && !self.is_limited() && !versions(folder, &name).is_empty(),
            }
        };
        let found: Vec<_> = [Scope::User, Scope::Project].into_iter().filter(|s| is_there(*s)).collect();
        match (scope, &found[..]) {
            (Some(s), all) if all.contains(&s) => Ok(s),
            (None, [one]) => Ok(*one),
            (None, [_, _]) => Err(both(&name)),
            (Some(s), [_, ..]) => Err(format!("There is no memory called {name} for {}, only one with the other scope.", s.says())),
            _ => Err(format!("There is no memory called {name}.")),
        }
    }

    /// Puts a memory away, or removes it with all its earlier versions.
    pub fn delete(&self, name: &str, scope: Option<Scope>, for_good: bool) -> Result<String, String> {
        let _held = self.hold()?;
        let scope = self.to_delete(name, scope, for_good)?;
        let name = name_of(name)?;
        let all = self.load();
        let there: Vec<_> = all.notes.iter().filter(|n| n.name == name && n.scope == scope).collect();
        let old = versions(self.place(scope), &name);
        let cant = failed("delete this");
        for n in &there {
            if !for_good {
                self.put_away(n).map_err(&cant)?;
            }
            std::fs::remove_file(self.place(n.scope).join(format!("{name}.md"))).map_err(&cant)?;
        }
        if for_good {
            old.iter().try_for_each(std::fs::remove_file).map_err(&cant)?;
        }
        self.state().seen.remove(&(scope, name.clone()));
        self.renew(&self.load());
        if for_good {
            let mut said = format!("Deleted {name}, which was for {}, for good, with {} earlier versions.", scope.says(), old.len());
            let other = if scope == Scope::User { Scope::Project } else { Scope::User };
            let left = versions(self.place(other), &name).len();
            if left > 0 {
                said += &format!(" There are {left} earlier versions of one of that name for {} too, which stay until it is deleted for good.", other.says());
            }
            return Ok(said);
        }
        let place = display(&self.place(scope).join(OLD));
        Ok(format!("Deleted {name}, which was for {}. All its versions are still in {place}, until it is deleted for good.", scope.says()))
    }
}

fn both(name: &str) -> String {
    format!("There are two memories called {name}, one for this project and one for all. Nothing was done. Say in scope which you mean.")
}

/// Moves the files that are not there yet, and says which are.
fn move_all(from: &Path, to: &Path) -> io::Result<Vec<String>> {
    let mut left = vec![];
    let Ok(list) = std::fs::read_dir(from) else { return Ok(left) };
    private_folder(to)?;
    for e in list {
        let e = e?;
        let (name, to) = (e.file_name(), to.join(e.file_name()));
        if name == PROJECT || !e.file_type()?.is_file() {
            continue;
        }
        if to.exists() { left.push(display(&e.path())) } else { std::fs::rename(e.path(), to)? }
    }
    Ok(left)
}

impl Memory {
    /// Takes over the memories of a project that was in this folder. Only for one that was offered, and once the user agreed.
    /// If they said that it is another project, it is not offered again.
    pub fn adopt(&self, was: &str, same: bool) -> Result<String, String> {
        let m = self.moved.iter().find(|m| m.was == was).ok_or_else(|| format!("No memories of a project in {was} were offered."))?;
        let _held = self.hold()?;
        let cant = failed("take these over");
        if !same {
            self.sign(Some(&m.folder)).map_err(&cant)?;
            self.renew(&self.load());
            return Ok(format!("The memories of {was} stay where they are, and are not offered here again."));
        }
        let mut left = move_all(&m.folder.join(OLD), &self.project.join(OLD)).map_err(&cant)?;
        left.extend(move_all(&m.folder, &self.project).map_err(&cant)?);
        self.sign(None).map_err(&cant)?;
        if left.is_empty() {
            // Whatever else the user put there stays.
            let _ = std::fs::remove_dir(m.folder.join(OLD));
            let _ = std::fs::remove_file(m.folder.join(PROJECT));
            let _ = std::fs::remove_dir(&m.folder);
        }
        self.renew(&self.load());
        let mut said = format!("The memories of {was} belong to this project now. MemoryRead lists them.");
        if !left.is_empty() {
            // Else they would be offered in each session, and never fit.
            self.sign(Some(&m.folder)).map_err(&cant)?;
            self.renew(&self.load());
            let names = cut(&left.join(", "), 2_000).to_string();
            said += &format!(" These stayed where they are, since there are others of their names, and are not offered again: {names}. Read what you need of them now.");
        }
        Ok(said)
    }
}

/// Brings the list through a summary, for the main agent alone, since only it has the tools.
pub(crate) struct Carries(pub Arc<Memory>);

impl Hooks for Carries {
    fn carries(&self, agent: &Who) -> Option<String> {
        agent.name.is_none().then(|| {
            self.0.state().in_sight.clear();
            self.0.index()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_home_folder_in_a_repository_does_not_make_one_project_of_all_that_lies_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap().join("home");
        let (plain, repo) = (home.join("plain"), home.join("repo"));
        for p in [home.join(".git"), plain.clone(), repo.join(".git"), repo.join("part")] {
            std::fs::create_dir_all(p).unwrap();
        }
        assert_eq!(root_below(&plain, Some(&home)), plain);
        assert_eq!(root_below(&repo.join("part"), Some(&home)), repo);
        assert_eq!(root_below(&home, Some(&home)), home);
        assert_eq!(root_below(&plain, None), home);
    }

    #[test]
    fn the_memory_must_not_lie_beside_the_project_in_its_worktree_either() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        let (main, tree) = (top.join("main"), top.join("tree"));
        let of_git = main.join(".git/worktrees/tree");
        for p in [&of_git, &tree.join("part")] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(tree.join(".git"), format!("gitdir: {}", of_git.display())).unwrap();
        std::fs::write(of_git.join("gitdir"), tree.join(".git").to_str().unwrap()).unwrap();
        std::fs::write(of_git.join("commondir"), "../..").unwrap();
        assert_eq!(root_of(&tree.join("part")), main);
        for (folder, fits) in [(tree.join("memory"), false), (main.join("memory"), false), (top.join("memory"), true)] {
            assert_eq!(check(&folder, &tree.join("part")).is_ok(), fits, "{folder:?}");
        }
    }

    #[test]
    fn one_that_does_not_answer_holds_up_no_other() {
        let since = Instant::now();
        let look = |i: u64| {
            std::thread::sleep(Duration::from_secs(if i == 1 { 600 } else { 0 }));
            (i != 3).then_some(i)
        };
        assert_eq!(each_in_time((0..5).collect(), Duration::from_millis(500), look), [0, 2, 4]);
        assert!(since.elapsed() < Duration::from_secs(60));
        // If all answer, nothing waits for the time to be over.
        let since = Instant::now();
        assert_eq!(each_in_time(vec![5, 6], Duration::from_secs(600), Some), [5, 6]);
        assert!(since.elapsed() < Duration::from_secs(60));
    }

    #[test]
    fn a_word_is_found_in_text_without_spaces() {
        let note = |text: &str| Note { places: vec![],
            name: "n".into(), scope: Scope::User, about: String::new(), created: String::new(), saved: String::new(), from_user: false,
            sessions: vec![], kind: NOTE.into(), fields: BTreeMap::new(), others: String::new(), text: text.into(), stamp: 0,
        };
        let notes = [note("会議は毎週火曜日に行います"), note("猫が好きです。Rustも使う"), note("A plain text about tests")];
        let found = |q: &str| rank(&notes, q).first().map(|n| n.text.clone()).unwrap_or_default();
        for (query, text) in [("火曜日", 0), ("会議", 0), ("猫", 1), ("rust", 1), ("ニューヨーク", 3), ("test", 2)] {
            assert_eq!(found(query), notes.get(text).map(|n| n.text.clone()).unwrap_or_default(), "{query}");
        }
        assert!(similar(&notes[0], "", "会議は毎週火曜日に行うことにした") && !similar(&notes[0], "", "猫が好きです"));
    }
}
