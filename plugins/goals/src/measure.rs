//! Counts how many files of a pattern were read, for a goal such as "All files of src are checked".
//!
//! "Read" means that an agent got the whole file, and that it is still the same. It doesn't mean that the agent understood it.

use crate::calls::name_of;
use crate::forbids::{differences, sum, sum_until};
use crate::frozen::in_one_line;
use crate::{wrong, Error, NodeId, Proof, View};
use misan_harness::settings::{display, Settings};
use misan_harness::tools::files::{self, Shown};
use misan_harness::tools::{search, Paths};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The most files that a goal can be about.
const FILES: usize = 20_000;
/// So many missing files are named.
const NAMED: usize = 10;

/// How far a goal with a number is.
#[derive(Clone, Debug, PartialEq)]
pub struct Counted {
    /// Files that were read whole, and are as they were then.
    pub checked: usize,
    pub of: usize,
    /// The same two numbers for those that were there when the user set the goal. The share has to be reached among them too, or an agent
    /// could add files that are quickly read.
    pub first: (usize, usize),
    /// The others, by their names from the project folder. One that was there when the user set the goal and is gone now is among
    /// them, unless someone had read it before.
    pub missing: Vec<String>,
    /// What is new or has other words in it since the goal was set, a line for each file. For the user, since a file can have been read only
    /// once there was little left in it.
    pub differs: Vec<String>,
    /// How many files and folders are not in the count, since they hold credentials or the user's rules close them.
    pub closed: usize,
    /// Files that nobody changed since the goal was set, and that are neither text nor pictures, so no agent could read them. They are not
    /// in the count either.
    pub no_text: Vec<String>,
    /// Those of the missing ones that Read can't show whole, since they are too large, have a line that is too long, or are no text.
    pub too_long: Vec<String>,
    /// Whether some could not be looked at, so that the number says nothing.
    pub is_partial: bool,
    pub pattern: String,
    /// The share that the user wants.
    pub percent: u8,
}

impl Counted {
    pub fn is_enough(&self) -> bool {
        !self.is_partial && self.of > 0 && self.is_share((self.checked, self.of)) && self.is_share(self.first)
    }

    fn is_share(&self, (checked, of): (usize, usize)) -> bool {
        checked * 100 >= of * usize::from(self.percent)
    }

    /// In words, with some of the files that are missing.
    pub fn say(&self) -> String {
        let Counted { checked, of, pattern, .. } = self;
        let mut text = match of {
            0 => format!("No file fits `{pattern}`."),
            _ => format!("{checked} of {of} files that fit `{pattern}` were read whole and are the same since."),
        };
        if self.percent < 100 {
            text += &format!(" The user wants {}%.", self.percent);
        }
        let (read, there) = self.first;
        if self.is_share((*checked, *of)) && !self.is_share(self.first) {
            text += &format!(" But only {read} of the {there} files that were there when the goal was set, and the share counts for them too.");
        }
        let some = |all: &[String]| {
            let more = all.len().saturating_sub(NAMED);
            let more = if more > 0 { format!(", and {more} more") } else { String::new() };
            format!("{}{more}", all[..all.len().min(NAMED)].join(", "))
        };
        if !self.missing.is_empty() {
            text += &format!(" Missing: {}.", some(&self.missing));
        }
        if !self.differs.is_empty() {
            text += &format!(" Different since the goal was set: {}.", some(&self.differs));
        }
        if self.closed > 0 {
            let n = self.closed;
            text += &format!(" Not counted: {n} files or folders that hold credentials or that the user's rules close.");
        }
        if !self.no_text.is_empty() {
            text += &format!(" Not counted, since they are no text that can be read: {}.", some(&self.no_text));
        }
        if !self.too_long.is_empty() {
            text += &format!(" No agent can read these whole, since they are too large, have a line that is too long, or are no text: {}. Only the user can leave them out.", some(&self.too_long));
        }
        if self.is_partial {
            text += " Some files or folders could not be looked at, so this number doesn't count.";
        }
        text
    }
}

/// The files that a pattern stands for when the user sets the goal, by their names, with their checksums. An agent could hide some from the search
/// later. Those whose names the map can't hold are only found by the search.
pub(crate) fn files(project: &Path, pattern: &str) -> Result<Vec<(String, Option<String>)>, Error> {
    // Whether the project is there is up to whoever starts the task.
    let Ok(settings) = Settings::new(project) else { return Ok(vec![]) };
    let found = search::list(&settings, pattern).map_err(Error::Other)?;
    if found.cut || found.files.len() > FILES {
        return wrong(format!("Too many files fit {pattern}. The most is {FILES}."));
    }
    let is_name = |n: &String| n.len() <= 2000 && !n.chars().any(char::is_control);
    let names = found.files.iter().map(|p| (name_of(settings.project(), p), p)).filter(|(n, _)| is_name(n));
    Ok(names.map(|(n, p)| (n, sum(p).ok())).collect())
}

/// The files of the project that a search finds, by their names. None if it can't be looked at.
pub(crate) fn known(project: &Path, settings: &Settings) -> BTreeSet<String> {
    let Ok(moved) = in_project(project, settings) else { return BTreeSet::new() };
    let found = search::list(moved.as_ref().unwrap_or(settings), "**/*");
    found.map(|f| f.files.iter().map(|p| name_of(project, p)).collect()).unwrap_or_default()
}

/// Larger files are only compared by their size and times.
const COMPARED: u64 = 1024 * 1024;

/// All files of the project that a search finds, and those that were known before, by their names, with what tells whether they changed.
#[derive(Default)]
pub(crate) struct Before {
    files: BTreeMap<String, String>,
    cut: bool,
}

impl Before {
    /// A search doesn't find what git ignores, and an agent can write such a rule. So files that are `known` are looked at in any case.
    pub fn look(project: &Path, settings: &Settings, known: &BTreeSet<String>) -> Result<Before, Error> {
        let moved = in_project(project, settings)?;
        let settings = moved.as_ref().unwrap_or(settings);
        let found = search::list(settings, "**/*").map_err(Error::Other)?;
        let state = |p: &Path| {
            let Ok(m) = p.metadata() else { return "gone".into() };
            // Reading a pipe would wait for whoever writes to it.
            let small = (m.is_file() && m.len() <= COMPARED).then(|| sum(p).ok()).flatten();
            // Whoever changes a file can set the time of the change back, but not the one of the file system.
            #[cfg(unix)]
            let real = { use std::os::unix::fs::MetadataExt; (m.ctime(), m.ctime_nsec()) };
            #[cfg(not(unix))]
            let real = ();
            small.unwrap_or_else(|| format!("{} {:?} {real:?}", m.len(), m.modified().ok()))
        };
        let mut files: BTreeMap<String, String> = found.files.iter().map(|p| (name_of(project, p), state(p))).collect();
        let at = Paths::project(project);
        for name in known {
            let path = project.join(name);
            let is_file = || path.symlink_metadata().is_ok_and(|m| m.is_file());
            if !files.contains_key(name) && is_file() && settings.may_search("Glob", &at, Path::new(name)) {
                files.insert(name.clone(), state(&path));
            }
        }
        Ok(Before { files, cut: found.cut })
    }

    /// What is different since, a line for each file. Of a search that took too long, only what both found is compared.
    pub fn differs(mut self, mut now: Before) -> Vec<String> {
        if self.cut || now.cut {
            self.files.retain(|name, _| now.files.contains_key(name));
            now.files.retain(|name, _| self.files.contains_key(name));
        }
        // The folder is only of use for lists that say that they are cut off.
        differences(".", Path::new(""), Some(&self.files), &now.files).iter().map(|l| in_one_line(l)).collect()
    }
}

/// The rules of the session for this folder, if it is in another one.
fn in_project(project: &Path, settings: &Settings) -> Result<Option<Settings>, Error> {
    (settings.project() != project).then(|| settings.moved(project)).transpose().map_err(Error::Other)
}

impl View {
    /// Counts for a goal that is proven by a number, with the rules of the session about what may be searched. It reads the files.
    pub fn counted(&self, goal: NodeId, settings: &Settings) -> Result<Counted, Error> {
        self.count(goal, settings, None)
    }

    /// The same two numbers for whoever can't wait longer than this. It only looks into files that somebody read, since no other can be
    /// checked, so `differs` doesn't name all, and what is no text still counts. If the time isn't enough, it is partial.
    pub fn counted_within(&self, goal: NodeId, settings: &Settings, most: Duration) -> Result<Counted, Error> {
        self.count(goal, settings, Some(Instant::now() + most))
    }

    fn count(&self, goal: NodeId, settings: &Settings, until: Option<Instant>) -> Result<Counted, Error> {
        let node = self.node(goal)?;
        let Some(Proof::Measure { pattern, percent }) = node.and_then(|n| n.proof) else {
            return wrong(format!("There is no goal {goal} in this task that is proven by a number."));
        };
        let project = PathBuf::from(self.info()?.project);
        let project = project.canonicalize().map_err(|e| Error::Other(format!("Can't look at {}: {e}", display(&project))))?;
        let moved = in_project(&project, settings)?;
        let settings = moved.as_ref().unwrap_or(settings);
        let found = search::list(settings, &pattern).map_err(Error::Other)?;
        let mut all: BTreeMap<String, PathBuf> = found.files.into_iter().map(|p| (name_of(&project, &p), p)).collect();
        let sql = "SELECT t.name, a.hash FROM goal_about a JOIN goal_things t ON t.task = a.task AND t.id = a.thing
                   WHERE a.task = $1 AND a.node = $2 AND t.what = 'file' ORDER BY t.name";
        let reads = "SELECT c.path, c.hash FROM goal_calls c JOIN goal_proofs p ON p.task = c.task AND p.node = $2
                     WHERE c.task = $1 AND c.tool IN ('Read', 'ContainerRead') AND c.ran AND NOT c.error AND c.hash IS NOT NULL AND c.at >= p.set_at";
        let ids: [&(dyn misan_database::ToSql + Sync); 2] = [&self.id().0, &goal.0];
        let (first, reads) = self.db().look(|w| Ok::<_, Error>((w.rows(sql, &ids)?, w.rows(reads, &ids)?)))?;
        let first: BTreeMap<String, Option<String>> = first.iter().map(|r| (r.get(0), r.get(1))).collect();
        let (at, mut hidden, mut gone) = (Paths::project(&project), 0, vec![]);
        for name in first.keys().filter(|n| !all.contains_key(*n)).cloned().collect::<Vec<_>>() {
            let path = project.join(&name);
            if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                gone.push(name);
                continue;
            }
            if settings.may_search("Glob", &at, Path::new(&name)) {
                all.insert(name, path);
            } else {
                hidden += 1;
            }
        }
        let read: HashSet<(String, String)> = reads.iter().map(|r| (r.get(0), r.get(1))).collect();
        let any: BTreeSet<&String> = read.iter().map(|(p, _)| p).collect();
        let is_read = |name: &String, sum: &str| read.contains(&(name.clone(), sum.into()));
        // The files as they are now, so that each is read only once here.
        let mut is_late = false;
        let mut look = |name: &String, path: &Path| {
            if until.is_some() && !any.contains(name) {
                return None;
            }
            sum_until(path, until).inspect_err(|e| is_late |= e.kind() == std::io::ErrorKind::TimedOut).ok()
        };
        let now: BTreeMap<&String, Option<String>> = all.iter().map(|(n, p)| (n, look(n, p))).collect();
        let is_checked = |name: &String| now[name].as_deref().is_some_and(|s| is_read(name, s));
        let mut differs = vec![];
        for (name, sum) in &now {
            match first.get(*name) {
                Some(Some(old)) if sum.as_ref() != Some(old) => differs.push(format!("{name} was changed")),
                None if !first.is_empty() => differs.push(format!("{name} is new")),
                _ => {}
            }
        }
        // One that is new or was changed still counts: an agent could make a file unreadable instead of reading it.
        let (mut no_text, mut too_long) = (vec![], vec![]);
        for (name, path) in all.iter().filter(|(n, _)| until.is_none() && !is_checked(n)) {
            let is_same = matches!((first.get(name), &now[name]), (Some(Some(old)), Some(sum)) if old == sum);
            match files::shown(path) {
                Some(Shown::Nothing) if is_same => no_text.push(name.clone()),
                Some(Shown::Part | Shown::Nothing) => too_long.push(name.clone()),
                _ => {}
            }
        }
        // Else an agent could take away what it didn't read, or read it only once it was empty.
        gone.retain(|n| !first[n].as_deref().map_or_else(|| any.contains(n), |s| is_read(n, s)));
        let counts = |n: &&String| no_text.binary_search(n).is_err();
        let missing = all.keys().filter(counts).filter(|n| !is_checked(n)).cloned();
        let missing: Vec<String> = missing.chain(gone.iter().map(|n| format!("{n} (gone)"))).collect();
        let of_first = |n: &&String| first.contains_key(*n);
        let there = (all.keys().filter(of_first).filter(|n| is_checked(n)).count(), all.keys().filter(of_first).filter(counts).count() + gone.len());
        // The search may have met the same ones.
        let (of, closed, is_partial) = (all.len() - no_text.len() + gone.len(), found.closed.max(hidden), found.cut || found.failed > 0 || is_late);
        Ok(Counted { checked: of - missing.len(), of, first: there, missing, differs, closed, no_text, too_long, is_partial, pattern, percent })
    }
}
