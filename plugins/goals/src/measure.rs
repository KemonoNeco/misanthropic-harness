//! Counts how many files of a pattern were read, for a goal such as "All files of src are checked".
//!
//! "Read" means that an agent got the whole file, and that it is still the same. It doesn't mean that the agent understood it.

use crate::calls::name_of;
use crate::forbids::{differences, sum};
use crate::frozen::in_one_line;
use crate::{wrong, Error, NodeId, Proof, View};
use misan_harness::settings::{display, Settings};
use misan_harness::tools::{search, Paths};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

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
    /// The others, by their names from the project folder. One that was there when the user set the goal and is gone now is among
    /// them, unless someone had read it before.
    pub missing: Vec<String>,
    /// How many files and folders are not in the count, since they hold credentials or the user's rules close them.
    pub closed: usize,
    /// Whether some could not be looked at, so that the number says nothing.
    pub is_partial: bool,
    pub pattern: String,
    /// The share that the user wants.
    pub percent: u8,
}

impl Counted {
    pub fn is_enough(&self) -> bool {
        !self.is_partial && self.of > 0 && self.checked * 100 >= self.of * usize::from(self.percent)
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
        if !self.missing.is_empty() {
            let more = self.missing.len().saturating_sub(NAMED);
            let more = if more > 0 { format!(", and {more} more") } else { String::new() };
            text += &format!(" Missing: {}{more}.", self.missing[..self.missing.len().min(NAMED)].join(", "));
        }
        if self.closed > 0 {
            let n = self.closed;
            text += &format!(" Not counted: {n} files or folders that hold credentials or that the user's rules close.");
        }
        if self.is_partial {
            text += " Some files or folders could not be looked at, so this number doesn't count.";
        }
        text
    }
}

/// The files that a pattern stands for when the user sets the goal, by their names. An agent could hide some from the search
/// later. Those whose names the map can't hold are only found by the search.
pub(crate) fn files(project: &Path, pattern: &str) -> Result<Vec<String>, Error> {
    // Whether the project is there is up to whoever starts the task.
    let Ok(settings) = Settings::new(project) else { return Ok(vec![]) };
    let found = search::list(&settings, pattern).map_err(Error::Other)?;
    if found.cut || found.files.len() > FILES {
        return wrong(format!("Too many files fit {pattern}. The most is {FILES}."));
    }
    let names = found.files.iter().map(|p| name_of(settings.project(), p));
    Ok(names.filter(|n| n.len() <= 2000 && !n.chars().any(char::is_control)).collect())
}

/// Larger files are only compared by their size and time.
const COMPARED: u64 = 1024 * 1024;

/// All files of the project that a search finds, by their names, with what tells whether they changed.
#[derive(Default)]
pub(crate) struct Before {
    files: BTreeMap<String, String>,
    cut: bool,
}

impl Before {
    pub fn look(project: &Path, settings: &Settings) -> Result<Before, Error> {
        let moved = in_project(project, settings)?;
        let found = search::list(moved.as_ref().unwrap_or(settings), "**/*").map_err(Error::Other)?;
        let state = |p: &Path| {
            let Ok(m) = p.metadata() else { return "gone".into() };
            // Reading a pipe would wait for whoever writes to it.
            let small = (m.is_file() && m.len() <= COMPARED).then(|| sum(p).ok()).flatten();
            small.unwrap_or_else(|| format!("{} {:?}", m.len(), m.modified().ok()))
        };
        let files = found.files.iter().map(|p| (name_of(project, p), state(p))).collect();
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
        let sql = "SELECT t.name FROM goal_about a JOIN goal_things t ON t.task = a.task AND t.id = a.thing
                   WHERE a.task = $1 AND a.node = $2 AND t.what = 'file'";
        let reads = "SELECT c.path, c.hash FROM goal_calls c JOIN goal_proofs p ON p.task = c.task AND p.node = $2
                     WHERE c.task = $1 AND c.tool = 'Read' AND c.ran AND NOT c.error AND c.hash IS NOT NULL AND c.at >= p.set_at";
        let ids: [&(dyn misan_database::ToSql + Sync); 2] = [&self.id().0, &goal.0];
        let (first, reads) = self.db().look(|w| Ok::<_, Error>((w.rows(sql, &ids)?, w.rows(reads, &ids)?)))?;
        let (at, mut hidden, mut gone) = (Paths::project(&project), 0, vec![]);
        for name in first.iter().map(|r| r.get::<_, String>(0)).filter(|n| !all.contains_key(n)).collect::<Vec<_>>() {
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
        let is_checked = |name: &String, path: &Path| any.contains(name) && sum(path).is_ok_and(|now| read.contains(&(name.clone(), now)));
        // Else an agent could take away what it didn't read.
        gone.retain(|n| !any.contains(n));
        let missing = all.iter().filter(|(n, p)| !is_checked(n, p)).map(|(n, _)| n.clone());
        let missing: Vec<String> = missing.chain(gone.iter().map(|n| format!("{n} (gone)"))).collect();
        // The search may have met the same ones.
        let (of, closed, is_partial) = (all.len() + gone.len(), found.closed.max(hidden), found.cut || found.failed > 0);
        Ok(Counted { checked: of - missing.len(), of, missing, closed, is_partial, pattern, percent })
    }
}
