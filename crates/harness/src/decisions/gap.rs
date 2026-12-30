//! What the history lacks. If the store refuses who decided about a call, the call runs all the same, and a file beside the store says
//! that something is missing. It goes once all is saved after all, and stays if the program ends before.

use super::{Decider, Decision, Made, Outcome, Wanted};
use crate::layers::utc;
use crate::store::{json, millis, new_id, time, Store};
use crate::tools::output::{private_file, private_folder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const FOLDER: &str = "gaps";

/// Decisions that could not be saved.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Gap {
    pub session: String,
    /// The sub-agent whose calls they were about, or empty.
    pub agent: String,
    /// The first and the last of them, in milliseconds since 1970.
    pub from: i64,
    pub to: i64,
    pub missing: usize,
}

impl Gap {
    /// How the export has it, as a line without a number.
    pub(super) fn row(&self) -> Decision {
        Decision {
            id: 0, session: self.session.clone(), agent: self.agent.clone(), at: time(self.from), call: String::new(), tool: String::new(),
            input: Value::Null, decided: Outcome::NotSaved, decider: Decider::Nobody, who: "gap in the history".into(), why: Some(self.to_string()),
            asked: None, took_ms: self.to.saturating_sub(self.from), part_of: None, says: None, asked_by: None, times: 1,
        }
    }

    fn fits(&self, wanted: &Wanted) -> bool {
        wanted.session.as_ref().is_none_or(|s| *s == self.session)
            && wanted.from.is_none_or(|t| self.to >= millis(t))
            && wanted.to.is_none_or(|t| self.from < millis(t))
    }
}

impl std::fmt::Display for Gap {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let of = if self.agent.is_empty() { String::new() } else { format!(", agent {}", self.agent.escape_debug()) };
        let (from, to) = (utc(time(self.from)), utc(time(self.to)));
        let of = if self.session.is_empty() { "outside of a session".into() } else { format!("of the session {}{of}", self.session) };
        write!(f, "This history has a gap: {} decisions {of} from {from} to {to} could not be saved.", self.missing)
    }
}

/// The mark of one run of an agent, so that another run takes none away that is not its own.
#[derive(Debug, Default)]
pub(crate) struct Mark(Option<PathBuf>);

impl Mark {
    /// These are missing now, which are all that this run could not save.
    pub fn set(&mut self, store: &Path, session: &str, agent: &str, lines: &[&str]) -> io::Result<()> {
        let at: Vec<i64> = lines.iter().map(|l| serde_json::from_str::<Made>(l).map_or_else(|_| millis(SystemTime::now()), |m| m.at)).collect();
        let (Some(from), Some(to)) = (at.iter().min(), at.iter().max()) else { return Ok(()) };
        let gap = Gap { session: session.into(), agent: agent.into(), from: *from, to: *to, missing: at.len() };
        let path = self.0.clone().unwrap_or_else(|| store.join(FOLDER).join(format!("{}.json", new_id())));
        write(&path, &gap)?;
        self.0 = Some(path);
        Ok(())
    }

    /// All is saved. If the file can't be deleted, the next time tries it again.
    pub fn clear(&mut self) {
        if self.0.as_ref().is_some_and(|p| std::fs::remove_file(p).is_ok() || !p.exists()) {
            self.0 = None;
        }
    }
}

fn write(path: &Path, gap: &Gap) -> io::Result<()> {
    let folder = path.parent().expect("it lies in one");
    private_folder(folder)?;
    // Under another name first, so that nobody finds half of it.
    let new = folder.join(format!("{}.new", new_id()));
    let written = private_file(&new).and_then(|mut file| {
        file.write_all(json(gap).as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&new, path)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written
}

/// One more is missing that belongs to no session. All of them share a file, since a program could cause them without end. Nobody tries them
/// again, so it stays.
pub(super) fn outside(store: &Path) -> io::Result<()> {
    let (path, now) = (store.join(FOLDER).join("outside.json"), millis(SystemTime::now()));
    let old = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Gap>(&t).ok());
    let old = old.unwrap_or(Gap { session: String::new(), agent: String::new(), from: now, to: now, missing: 0 });
    write(&path, &Gap { to: now, missing: old.missing + 1, ..old })
}

fn all(store: &Path) -> io::Result<Vec<(PathBuf, Gap)>> {
    let files = match std::fs::read_dir(store.join(FOLDER)) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        files => files?,
    };
    let mut found = vec![];
    for file in files {
        let path = file?.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let text = match std::fs::read_to_string(&path) {
            // It was saved after all just now.
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            text => text?,
        };
        let gap = serde_json::from_str(&text).map_err(|e| io::Error::other(format!("{} says that the history has a gap, but not which: {e}", path.display())))?;
        found.push((path, gap));
    }
    found.sort_by_key(|(_, g): &(_, Gap)| g.from);
    Ok(found)
}

/// They go with their session.
pub(crate) fn forget(store: &Path, session: &str) -> io::Result<()> {
    for (path, _) in all(store)?.into_iter().filter(|(_, g)| g.session == session) {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

impl Store {
    /// Where the history lacks something, the oldest first, for these sessions and times. What else is wanted doesn't count, since nobody
    /// knows what is missing.
    pub fn gaps(&self, wanted: &Wanted) -> io::Result<Vec<Gap>> {
        Ok(all(self.folder())?.into_iter().map(|(_, g)| g).filter(|g| g.fits(wanted)).collect())
    }
}
