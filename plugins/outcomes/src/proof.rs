//! Finds out whether a new version of a text, such as a skill, does better than the old one, and takes it back if not.
//!
//! 1. [`Proof::fix`] notes the tasks, the grading rules and the old version, before the change is tried.
//! 2. The change is made, and [`Proof::start`] keeps the new version.
//! 3. [`Proof::next`] gives one run after another, each in a fresh folder, until every task was done equally often with both
//!    versions. The tested agent works there, with the settings from [`Proof::close`]. [`Proof::grade`] saves the points.
//! 4. [`Proof::finish`] keeps the new version only if it did better on the tasks that were set aside. Else it is undone, and
//!    the files are compared to the old ones, byte for byte. What was written into them meanwhile is kept beside the proof.
//!
//! Everything is in files, so a proof can stop at any point and go on later.
//!
//! The tested agent must not see the rules for grading. The guard refuses it the files, by whatever tool, and with nobody
//! there to ask, no command runs but those that the proof names. A named command that runs code of the agent, such as its
//! tests, can still read whatever the user can. So name as few as possible.

use crate::log::{hash, now, private_folder, write_whole};
use futures::future::BoxFuture;
use misan_harness::decisions::Decider;
use misan_harness::guard::{decided_by, Answer, Approver, Question, Why};
use misan_harness::settings::{as_rule, display, Settings};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The most points for a run.
pub const POINTS: u32 = 10;
/// Fewer tasks than this would say nothing.
pub const TASKS: usize = 3;

/// What is to be proven.
pub struct Try<'a> {
    /// What changes, and what should go better with it. In a few words, for the notes.
    pub what: &'a str,
    pub expects: &'a str,
    /// The files that will change. One that is not there yet will be new.
    pub files: &'a [PathBuf],
    /// A folder with one folder for each task: `task.md`, and in `start` the files that the agent finds.
    pub tasks: &'a Path,
    /// The tasks that decide. They must not be looked at while the change is made.
    pub aside: &'a [String],
    /// The folder with the rules for grading.
    pub rules: &'a Path,
    /// How often each version does each task.
    pub times: u32,
    /// The model and its settings. Results only compare if these stay the same.
    pub with: &'a str,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Fixed {
    at: u64,
    what: String,
    expects: String,
    with: String,
    files: Vec<PathBuf>,
    /// Who might read, write and run each of the files. Nothing on Windows, for one that was not there, and in older proofs.
    #[serde(default)]
    rights: Vec<Option<u32>>,
    /// Where each of the files led if it was a link, and where it really was. Nothing in older proofs.
    #[serde(default)]
    leads: Vec<(Option<PathBuf>, PathBuf)>,
    /// Where the folder of each file really was.
    #[serde(default)]
    folders: Vec<PathBuf>,
    tasks: PathBuf,
    rules: PathBuf,
    /// Each task with the hash of its files.
    hashes: BTreeMap<String, String>,
    rules_hash: String,
    aside: Vec<String>,
    times: u32,
    /// Mixes the order and the names of the runs, so that neither says which version it is.
    salt: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Version {
    Old,
    New,
}

/// One run of one task.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub id: String,
    /// What the agent is asked.
    pub task: String,
    /// The project folder for the agent, with only what the task starts with.
    pub work: PathBuf,
    /// The files with the text that this run is with, by their numbers. One that this version does not have is missing.
    pub text: Vec<Option<PathBuf>>,
}

/// How a proof ended.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Outcome {
    pub at: u64,
    pub what: String,
    pub expects: String,
    pub with: String,
    pub kept: bool,
    pub why: String,
    /// The average points on the tasks set aside, and on the others, with the old and the new version.
    pub aside: (f64, f64),
    pub rest: (f64, f64),
    pub runs: usize,
}

#[derive(Deserialize, Serialize)]
struct Points {
    run: String,
    points: u32,
}

/// A file that a proof is about, with the version before the change and the one with it. Nothing where there was no file.
#[derive(Clone, Debug, PartialEq)]
pub struct Versions {
    pub file: PathBuf,
    pub old: Option<Vec<u8>>,
    pub new: Option<Vec<u8>>,
}

/// One proof, in a folder of its own.
#[derive(Clone, Debug)]
pub struct Proof {
    folder: PathBuf,
    fixed: Fixed,
}

struct Plan {
    id: String,
    task: String,
    version: Version,
}

const FIXED: &str = "proof.json";
const OUTCOME: &str = "outcome.json";
/// Beside the folders of the proofs: one line for each that ended.
pub const TRIED: &str = "tried.jsonl";

fn wrong<T>(text: impl Into<String>) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::InvalidInput, text.into()))
}

/// Every file below a folder, by its path from there.
fn files_in(folder: &Path) -> io::Result<BTreeMap<String, Vec<u8>>> {
    let (mut found, mut left) = (BTreeMap::new(), vec![folder.to_path_buf()]);
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let (path, kind) = (entry.path(), entry.file_type()?);
            if kind.is_symlink() {
                // It could lead to the rules, or change without anyone noticing.
                return wrong(format!("{} is a link, and tasks and rules must be plain files.", display(&path)));
            }
            if kind.is_dir() {
                left.push(path);
            } else {
                let name = display(path.strip_prefix(folder).unwrap_or(&path));
                found.insert(name, std::fs::read(&path)?);
            }
        }
    }
    Ok(found)
}

fn hash_of(folder: &Path) -> io::Result<String> {
    let all = files_in(folder).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", display(folder))))?;
    let mut text = vec![];
    for (name, bytes) in all {
        text.extend(format!("{}:{name}:{}:", name.len(), bytes.len()).bytes());
        text.extend(bytes);
    }
    Ok(hash(&text))
}

/// The bytes of a file, or nothing if there is none.
fn bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        b => b.map(Some),
    }
}

#[cfg(unix)]
fn rights(path: &Path) -> Option<u32> {
    std::fs::metadata(path).ok().map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o7777)
}

#[cfg(unix)]
fn give(path: &Path, rights: u32) -> io::Result<()> {
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(rights))
}

/// There, they stay with a file that is written into.
#[cfg(not(unix))]
fn rights(_: &Path) -> Option<u32> {
    None
}

#[cfg(not(unix))]
fn give(_: &Path, _: u32) -> io::Result<()> {
    Ok(())
}

fn make_link(to: &Path, from: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(to, from);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(to, from);
}

fn fold(path: &Path) -> PathBuf {
    if cfg!(windows) {
        display(path).to_lowercase().into()
    } else {
        path.into()
    }
}

fn overlap(a: &Path, b: &Path) -> bool {
    let (a, b) = (fold(a), fold(b));
    a.starts_with(&b) || b.starts_with(&a)
}

/// Keeps every tool from a path, or from what is in it.
fn deny(mut settings: Settings, real: &Path, end: &str) -> Result<Settings, String> {
    let mut all = vec![as_rule(real)];
    // The same by the name of this computer in the network, or by another drive letter.
    if let Some(below) = all[0].split_once(":/").map(|(_, below)| below.to_string()).filter(|b| !b.is_empty()) {
        all.push(format!("//**/{below}"));
    }
    for path in all {
        // Read also stands for Grep, Glob, LSP and Skill, and for files that a command names. Edit also for Write and NotebookEdit.
        settings = settings.deny(&format!("Read({path}{end})"))?.deny(&format!("Edit({path}{end})"))?;
    }
    Ok(settings)
}

/// Where a file really is, also if it is not there yet.
fn real(file: &Path) -> PathBuf {
    let in_folder = || Some(file.parent()?.canonicalize().ok()?.join(file.file_name()?));
    file.canonicalize().ok().or_else(in_folder).unwrap_or_else(|| file.into())
}

/// The path with links followed, also if there is nothing yet at the end of it or in its folders.
fn followed(path: &Path) -> PathBuf {
    let whole = path.ancestors().find_map(|a| Some((a, a.canonicalize().ok()?)));
    whole.and_then(|(a, real)| Some(real.join(path.strip_prefix(a).ok()?))).unwrap_or_else(|| path.into())
}

fn folder_of(file: &Path) -> PathBuf {
    file.parent().map(followed).unwrap_or_default()
}

/// Where what is written into a file ends up. A link can lead to another one, and the last one to nothing.
fn end(file: &Path) -> PathBuf {
    let mut at = followed(file);
    for _ in 0..40 {
        let Ok(to) = std::fs::read_link(&at) else { break };
        at = followed(&folder_of(&at).join(to));
    }
    at
}

/// Keeps every tool from these folders, and lets the user be asked about each command. With [`Commands`] as the way to the
/// user, no command runs but those that it names.
pub fn close(mut settings: Settings, folders: &[&Path]) -> Result<Settings, String> {
    for folder in folders {
        let real = folder.canonicalize().map_err(|e| format!("{}: {e}", display(folder)))?;
        settings = deny(settings, &real, "/**")?;
    }
    // A command can put a name together in ways that no rule sees.
    settings.ask("Bash")?.ask("PowerShell")
}

/// Nobody is there, and only these commands may run, each exactly as it stands here.
#[derive(Clone, Debug, Default)]
pub struct Commands(pub Vec<String>);

impl Approver for Commands {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        let named = q.input["command"].as_str().is_some_and(|c| self.0.iter().any(|n| n == c.trim()));
        // Not for one with an effect that the user would have to agree to.
        let plain = q.why == Why::AskRule && q.effects.is_empty() && matches!(q.tool.as_str(), "Bash" | "PowerShell");
        let answer = if named && plain { Answer::Yes } else { Answer::Nobody };
        Box::pin(async move {
            decided_by(Decider::Rule, "commands of the proof");
            answer
        })
    }
}

impl Proof {
    /// Notes everything that must not change, before the change is tried. `folder` is a new or empty one for this proof.
    pub fn fix(folder: &Path, t: &Try) -> io::Result<Proof> {
        if folder.join(FIXED).exists() {
            return wrong(format!("There is a proof in {} already.", display(folder)));
        }
        // A run deletes what the one before it left, by the name of its folder.
        if std::fs::read_dir(folder).is_ok_and(|mut all| all.next().is_some()) {
            return wrong(format!("{} is not empty. A proof needs a folder of its own, so take a new one.", display(folder)));
        }
        private_folder(folder)?;
        let folder = folder.canonicalize()?;
        let (tasks, rules) = (t.tasks.canonicalize()?, t.rules.canonicalize()?);
        for (a, b, text) in [
            (&rules, &tasks, "The rules for grading must lie apart from the tasks, since an agent gets those."),
            (
                &rules,
                &folder,
                "The rules for grading must lie outside the folder of the proof, since the tested agent works in there.",
            ),
            (&tasks, &folder, "The tasks must lie outside the folder of the proof."),
        ] {
            if overlap(a, b) {
                return wrong(text);
            }
        }
        let mut hashes = BTreeMap::new();
        for entry in std::fs::read_dir(&tasks)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_symlink() {
                return wrong(format!("The task {name} is a link, and tasks must be plain folders."));
            }
            if !entry.path().join("task.md").is_file() {
                return wrong(format!("The task {name} has no task.md."));
            }
            hashes.insert(name, hash_of(&entry.path())?);
        }
        if let Some(a) = t.aside.iter().find(|a| !hashes.contains_key(*a)) {
            return wrong(format!("There is no task {a} to set aside."));
        }
        if hashes.len() < TASKS || t.aside.is_empty() || t.aside.len() >= hashes.len() || t.times == 0 || t.files.is_empty() {
            return wrong(format!("A proof needs a file that changes, at least {TASKS} tasks, one or more of them set aside and one not, and one run of each."));
        }
        let absolute = t.files.iter().map(std::path::absolute).collect::<io::Result<Vec<_>>>()?;
        let fixed = Fixed {
            at: now(),
            what: t.what.into(),
            expects: t.expects.into(),
            with: t.with.into(),
            rights: absolute.iter().map(|f| rights(f)).collect(),
            leads: absolute.iter().map(|f| (std::fs::read_link(f).ok(), end(f))).collect(),
            folders: absolute.iter().map(|f| folder_of(f)).collect(),
            files: absolute,
            rules_hash: hash_of(&rules)?,
            tasks,
            rules,
            hashes,
            aside: t.aside.to_vec(),
            times: t.times,
            salt: format!("{:016x}", RandomState::new().hash_one(now())),
        };
        let p = Proof { folder, fixed };
        // What a try that failed leaves would stand in the way of the next one.
        p.copy("old").inspect_err(|_| drop(std::fs::remove_dir_all(p.folder.join("old"))))?;
        // Last, since with this file the proof is there.
        write_whole(&p.folder.join(FIXED), &serde_json::to_vec_pretty(&p.fixed)?)?;
        Ok(p)
    }

    pub fn open(folder: &Path) -> io::Result<Proof> {
        let folder = folder.canonicalize()?;
        let fixed = serde_json::from_slice(&std::fs::read(folder.join(FIXED))?)?;
        Ok(Proof { folder, fixed })
    }

    /// Keeps the files as they are now under this name.
    fn copy(&self, version: &str) -> io::Result<()> {
        let to = self.folder.join(version);
        private_folder(&to)?;
        for (i, f) in self.fixed.files.iter().enumerate() {
            if let Some(b) = bytes(f)? {
                write_whole(&to.join(i.to_string()), &b)?;
            }
        }
        write_whole(&to.join("all"), b"")
    }

    fn kept(&self, version: &str) -> io::Result<Vec<Option<Vec<u8>>>> {
        let from = self.folder.join(version);
        if !from.join("all").exists() {
            return wrong("Call `start` once the change is made.");
        }
        (0..self.fixed.files.len()).map(|i| bytes(&from.join(i.to_string()))).collect()
    }

    fn current(&self) -> io::Result<Vec<Option<Vec<u8>>>> {
        self.fixed.files.iter().map(|f| bytes(f)).collect()
    }

    /// The folders outside of the proof that the tested agent gets something from: that of the tasks, and those of the files, both as
    /// they were named and where they really are if a link leads there.
    pub fn sources(&self) -> Vec<PathBuf> {
        let files = self.fixed.files.iter().flat_map(|f| [f.clone(), real(f)]).filter_map(|f| f.parent().map(PathBuf::from));
        files.chain([self.fixed.tasks.clone()]).collect()
    }

    /// Its files, for a program that keeps a journal of them or notes what passed. Fails before [`Proof::start`].
    pub fn versions(&self) -> io::Result<Vec<Versions>> {
        let both = self.kept("old")?.into_iter().zip(self.kept("new")?);
        Ok(self.fixed.files.iter().zip(both).map(|(f, (old, new))| Versions { file: f.clone(), old, new }).collect())
    }

    /// How it ended, if it did.
    pub fn outcome(&self) -> io::Result<Option<Outcome>> {
        Ok(bytes(&self.folder.join(OUTCOME))?.map(|b| serde_json::from_slice(&b)).transpose()?)
    }

    /// Why nothing counts any more: what was fixed has changed.
    fn void(&self) -> io::Result<Option<String>> {
        for (name, was) in &self.fixed.hashes {
            if hash_of(&self.fixed.tasks.join(name)).ok().as_ref() != Some(was) {
                return Ok(Some(format!("the task {name} changed after it was fixed")));
            }
        }
        if hash_of(&self.fixed.rules).ok().as_ref() != Some(&self.fixed.rules_hash) {
            return Ok(Some("the rules for grading changed after they were fixed".into()));
        }
        let changed = self.current()? != self.kept("new")?;
        Ok(changed.then(|| "the new version changed after the runs began".into()))
    }

    /// Call this once the change is made. It keeps the new version for the runs.
    pub fn start(&self) -> io::Result<()> {
        if self.folder.join("new").join("all").exists() {
            return wrong("This proof has started already.");
        }
        if self.current()? == self.kept("old")? {
            return wrong("Nothing has changed since the proof was fixed.");
        }
        self.copy("new")
    }

    /// Every run, in an order that mixes tasks and versions within each round.
    fn runs(&self) -> Vec<Plan> {
        let mut all = vec![];
        for round in 0..self.fixed.times {
            let mut some = vec![];
            for task in self.fixed.hashes.keys() {
                for version in [Version::Old, Version::New] {
                    let id = hash(format!("{}\0{round}\0{task}\0{version:?}", self.fixed.salt).as_bytes())[..16].to_string();
                    some.push(Plan { id, task: task.clone(), version });
                }
            }
            some.sort_by(|a, b| a.id.cmp(&b.id));
            all.extend(some);
        }
        all
    }

    fn points(&self, id: &str) -> Option<u32> {
        let p: Points =
            serde_json::from_slice(&std::fs::read(self.folder.join("points").join(format!("{id}.json"))).ok()?).ok()?;
        Some(p.points)
    }

    /// The next run without points, in a folder that is made anew. Nothing if all are done.
    pub fn next(&self) -> io::Result<Option<Run>> {
        self.kept("new")?;
        let Some(plan) = self.runs().into_iter().find(|p| self.points(&p.id).is_none()) else { return Ok(None) };
        let all = self.folder.join("runs");
        // What an earlier run left would help this one.
        match std::fs::remove_dir_all(&all) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let (work, text, task) =
            (all.join(&plan.id).join("work"), all.join(&plan.id).join("text"), self.fixed.tasks.join(&plan.task));
        private_folder(&work)?;
        private_folder(&text)?;
        if task.join("start").is_dir() {
            for (name, b) in files_in(&task.join("start"))? {
                let to = work.join(&name);
                std::fs::create_dir_all(to.parent().unwrap_or(&work))?;
                std::fs::write(&to, b)?;
                // Such as a script that the task calls.
                if let Some(runs) = rights(&task.join("start").join(&name)).map(|r| r & 0o111).filter(|r| *r != 0) {
                    give(&to, rights(&to).unwrap_or(0o600) | runs)?;
                }
            }
        }
        let version = if plan.version == Version::Old { "old" } else { "new" };
        let mut texts = vec![];
        for (i, b) in self.kept(version)?.into_iter().enumerate() {
            let name = self.fixed.files[i].file_name().unwrap_or_default();
            // Two can have the same name in different folders.
            let to = text.join(i.to_string()).join(name);
            texts.push(match b {
                Some(b) => {
                    private_folder(to.parent().unwrap_or(&text))?;
                    std::fs::write(&to, b)?;
                    Some(to)
                }
                None => None,
            });
        }
        Ok(Some(Run { id: plan.id, task: std::fs::read_to_string(task.join("task.md"))?, work, text: texts }))
    }

    /// Settings for the tested agent: those given, without any way to the rules for grading, the tasks and what the proof
    /// knows. The changed files are closed too, since they hold the new version in every run. The agent gets them as
    /// [`Run::text`]. What the program itself reads for the agent, such as a prompt, no setting can close.
    pub fn close(&self, settings: Settings) -> Result<Settings, String> {
        let own: Vec<_> = ["old", "new", "points"].iter().map(|n| self.folder.join(n)).collect();
        own.iter().try_for_each(|f| private_folder(f)).map_err(|e| e.to_string())?;
        let mut all = vec![self.fixed.rules.as_path(), &self.fixed.tasks];
        all.extend(own.iter().map(PathBuf::as_path));
        let files = self.fixed.files.iter().map(|f| real(f)).chain([self.folder.join(FIXED)]);
        files.into_iter().try_fold(close(settings, &all)?, |s, f| deny(s, &f, ""))
    }

    /// Where the rules for grading are, for whoever grades.
    pub fn rules(&self, run: &str) -> Option<PathBuf> {
        let task = self.runs().into_iter().find(|p| p.id == run)?.task;
        let of_task = self.fixed.rules.join(format!("{task}.md"));
        Some(if of_task.is_file() { of_task } else { self.fixed.rules.clone() })
    }

    /// Saves the points of a run, from 0 to [`POINTS`]. They stay as they are from then on.
    pub fn grade(&self, run: &str, points: u32) -> io::Result<()> {
        if points > POINTS {
            return wrong(format!("There are at most {POINTS} points."));
        }
        if !self.runs().iter().any(|p| p.id == run) {
            return wrong(format!("There is no run {run}."));
        }
        if self.points(run).is_some() {
            return wrong(format!("The run {run} has its points already."));
        }
        private_folder(&self.folder.join("points"))?;
        write_whole(
            &self.folder.join("points").join(format!("{run}.json")),
            &serde_json::to_vec(&Points { run: run.into(), points })?,
        )
    }

    /// The average points with the old and the new version.
    fn average(&self, of: &dyn Fn(&str) -> bool) -> (f64, f64) {
        let one = |v: Version| {
            let all: Vec<_> =
                self.runs().iter().filter(|p| p.version == v && of(&p.task)).filter_map(|p| self.points(&p.id)).collect();
            all.iter().sum::<u32>() as f64 / all.len().max(1) as f64
        };
        (one(Version::Old), one(Version::New))
    }

    /// Keeps a copy of what someone wrote into the files after `start`, before an undo goes over it.
    fn keep_later(&self) -> io::Result<Vec<PathBuf>> {
        let (now, old, new) = (self.current()?, self.kept("old")?, self.kept("new")?);
        let mut there = vec![];
        let name = loop {
            let name = format!("later-{}", there.len() + 1);
            if !self.folder.join(&name).join("all").exists() {
                break name;
            }
            there.push(name);
        };
        let is_known = now.iter().zip(old.iter().zip(&new)).all(|(now, (old, new))| now == old || now == new);
        let has_it = there.last().map(|n| self.kept(n)).transpose()?.is_some_and(|last| last == now);
        if !is_known && !has_it {
            self.copy(&name)?;
            there.push(name);
        }
        Ok(there.iter().map(|n| self.folder.join(n)).collect())
    }

    /// Decides. If the new version is not kept, `undo` has to put the old one back. Then the files are compared to the old
    /// ones, and any difference is an error. What was tried is noted either way. If the files hold a third version by then,
    /// a copy of it stays in the folder of the proof, and the outcome says where.
    pub fn finish(&self, undo: impl FnOnce() -> io::Result<()>) -> io::Result<Outcome> {
        if self.folder.join(OUTCOME).exists() {
            return wrong("This proof has ended already.");
        }
        let void = self.void()?;
        let runs = self.runs();
        let open = runs.iter().filter(|p| self.points(&p.id).is_none()).count();
        if open > 0 && void.is_none() {
            return wrong(format!("{open} runs have no points yet."));
        }
        let is_aside = |t: &str| self.fixed.aside.iter().any(|a| a == t);
        let (aside, rest) = (self.average(&is_aside), self.average(&|t| !is_aside(t)));
        let mut why = match &void {
            Some(why) => why.clone(),
            None if aside.1 <= aside.0 => "it did not do better on the tasks set aside".into(),
            None if rest.1 < rest.0 => "it did worse on the other tasks".into(),
            None => "it did better on the tasks set aside".to_string(),
        };
        let kept = void.is_none() && aside.1 > aside.0 && rest.1 >= rest.0;
        if !kept {
            let later: Vec<_> = self.keep_later()?.iter().map(|f| display(f)).collect();
            if !later.is_empty() {
                why += &format!(". What the files held besides the old and the new version is kept in {}", later.join(" and "));
            }
            undo()?;
            self.is_undone()?;
        }
        let f = &self.fixed;
        let o = Outcome {
            at: now(),
            what: f.what.clone(),
            expects: f.expects.clone(),
            with: f.with.clone(),
            kept,
            why,
            aside,
            rest,
            runs: runs.len() - open,
        };
        write_whole(&self.folder.join(OUTCOME), &serde_json::to_vec_pretty(&o)?)?;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut tried = options.open(self.folder.with_file_name(TRIED))?;
        tried.write_all((serde_json::to_string(&o)? + "\n").as_bytes())?;
        Ok(o)
    }

    /// An error that names each file which is not what it was before the change, to the byte.
    pub fn is_undone(&self) -> io::Result<()> {
        let (now, old) = (self.current()?, self.kept("old")?);
        let differ: Vec<_> =
            self.fixed.files.iter().zip(now.iter().zip(&old)).filter(|(_, (a, b))| a != b).map(|(f, _)| display(f)).collect();
        if differ.is_empty() {
            return Ok(());
        }
        let text = format!(
            "The change was not undone in: {}. The old version is in {}.",
            differ.join(", "),
            display(&self.folder.join("old"))
        );
        Err(io::Error::other(text))
    }

    /// Puts the old version back, for a program that has no undo of its own.
    pub fn put_back(&self) -> io::Result<()> {
        for (i, (f, old)) in self.fixed.files.iter().zip(self.kept("old")?).enumerate() {
            let lead = self.fixed.leads.get(i);
            let elsewhere = || Err(io::Error::other(format!("{} leads somewhere else now, so nothing was changed there.", display(f))));
            // What lies there is not what the proof is about.
            if self.fixed.folders.get(i).is_some_and(|was| folder_of(f) != *was) {
                return elsewhere();
            }
            if let Some((link, _)) = lead.filter(|(link, _)| std::fs::read_link(f).ok() != *link) {
                // The change made a link of it, or another one. What that leads to is none of the proof's.
                crate::log::remove(f)?;
                if let Some(to) = link {
                    make_link(to, f)?;
                }
            }
            if lead.is_some_and(|(_, was)| end(f) != *was) {
                return elsewhere();
            }
            let Some(b) = old else {
                // Of a link that led to nothing, only what is there now goes.
                crate::log::remove(lead.map_or(f, |(_, was)| was))?;
                continue;
            };
            // Into the file itself, so that a link leads to it and it belongs to whom it did. If this is cut off, the old version is still
            // in the folder of the proof, which has not ended then.
            let is_there = bytes(f).is_ok_and(|now| now.as_ref() == Some(&b));
            let is_written = is_there || lead.is_some() && f.exists() && std::fs::write(f, &b).is_ok();
            if !is_written {
                write_whole(&real(f), &b)?;
            }
            if let Some(r) = self.fixed.rights.get(i).copied().flatten().filter(|r| rights(f) != Some(*r)) {
                give(f, r)?;
            }
        }
        Ok(())
    }
}
