//! What other plugins recorded and facts can rest on, such as a web request ([`Evidence`]). It comes on top of the saved calls of a fact and
//! never stands for them. The plugin that has it keeps it for as long as the task is there, and each time that somebody reads the fact it is
//! looked at anew: what is different since, or can't be read, shows nothing.

use crate::frozen::in_one_line;
use crate::{Error, Goals, TaskId, View};
use misan_harness::evidence::{Evidence, Shown};
use misan_harness::tools::cut;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) type Brings = Arc<[Arc<dyn Evidence>]>;

/// How many are named to a model that gave a wrong one.
const NEWEST: usize = 10;
/// How many a fact can bring, and the bytes of what is told of each.
const MOST: usize = 20;
const LINE: usize = 300;

/// Something that a fact rests on beside its calls, as it was when the fact was recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct Brought {
    /// What it is called, such as `request`.
    pub what: String,
    pub id: String,
    pub sha256: String,
    /// What it is, in one line. It can hold the words of others, and the fact counts as theirs then.
    pub line: String,
}

/// What a fact brings, and where that is from.
#[derive(Default)]
pub(crate) struct Taken {
    pub all: Vec<Brought>,
    pub from_others: bool,
    pub folders: Vec<PathBuf>,
}

/// Where something is from if nobody knows it.
fn anywhere() -> Vec<PathBuf> {
    vec![PathBuf::from("/")]
}

/// The name of a task for those who keep something for it.
fn name(task: TaskId) -> String {
    format!("goal {task}")
}

impl Goals {
    /// The things of other plugins that facts can bring. Without any, the tools don't speak of it.
    pub fn brings(mut self, all: Vec<Arc<dyn Evidence>>) -> Goals {
        self.brings = all.into();
        self
    }

    /// Nobody needs what was kept for this task any more.
    pub(crate) fn release(&self, task: TaskId) -> Result<(), Error> {
        let failed: Vec<_> = self.brings.iter().filter_map(|e| Some(format!("{}: {}", e.what(), e.release(&name(task)).err()?))).collect();
        if failed.is_empty() { Ok(()) } else { crate::wrong(format!("The goal is deleted, but what was kept for it is not. Delete it again. {}", failed.join("; "))) }
    }
}

impl View {
    /// Has these kept for the task, and says what they are now. An error is why one can't be brought, and with `true` it names others that
    /// can, which may be in the words of others.
    pub(crate) fn take(&self, names: &[String], session: &str) -> Result<Taken, (String, bool)> {
        if names.len() > MOST {
            return Err((format!("Nothing was saved, since a fact can bring {MOST} things at most, and these are {}.", names.len()), false));
        }
        let mut out = Taken::default();
        for name in names {
            let (from, s) = self.take_one(name).map_err(|why| self.with_newest(&why, session))?;
            out.from_others |= s.from_others;
            let folders = match &s.session {
                _ if !(s.from_others && s.folders.is_empty()) => s.folders,
                Some(session) => self.seen_by(session),
                None => anywhere(),
            };
            out.folders.extend(folders);
            let new = Brought { what: from.what().into(), id: s.id, sha256: s.sha256, line: cut(&in_one_line(&s.line), LINE).into() };
            if !out.all.iter().any(|b| (&b.what, &b.id) == (&new.what, &new.id)) {
                out.all.push(new);
            }
        }
        Ok(out)
    }

    /// All folders that a session of this task had to do with, also through what others found. Of any other session nobody here knows them.
    fn seen_by(&self, session: &str) -> Vec<PathBuf> {
        let sql = "SELECT project FROM goal_tasks WHERE id = $1 AND (EXISTS(SELECT 1 FROM goal_calls WHERE task = $1 AND session = $2)
                                                                    OR EXISTS(SELECT 1 FROM goal_heard WHERE task = $1 AND session = $2))";
        let found = self.db().look(|w| w.rows(sql, &[&self.id().0, &session])).and_then(|rows| Ok((rows, self.read_in(session)?)));
        let Ok((rows, mut all)) = found else { return anywhere() };
        let Some(row) = rows.first() else { return anywhere() };
        all.push(row.get::<_, &str>(0).into());
        all
    }

    fn take_one(&self, given: &str) -> Result<(&Arc<dyn Evidence>, Shown), String> {
        let given = given.trim();
        let (what, id) = given.rsplit_once(' ').map_or(("", given), |(what, id)| (what.trim(), id));
        if ["fact", "item", "hint", "call"].contains(&what) && !self.brings.iter().any(|e| e.what() == what) {
            return Err(format!("{given:?} is known to all here and isn't brought. Leave it out of brought, and name it in the text."));
        }
        let from = match self.brings.iter().find(|e| e.what() == what) {
            Some(e) => e,
            None if what.is_empty() && self.brings.len() == 1 => &self.brings[0],
            None if self.brings.is_empty() => return Err(format!("There is nothing here that has {given:?}.")),
            None => return Err(format!("There is nothing here that has {given:?}. Give what it is and its id, such as \"{} 1a2b\".", self.brings[0].what())),
        };
        let sum = from.keep(id, &name(self.id())).map_err(|e| format!("{given:?} can't be brought: {e}"))?;
        // From now on the whole id is used, since another one can begin like this later.
        let shown = from.check(id, &name(self.id())).map_err(|e| format!("{given:?} can't be brought: {e}"))?;
        if shown.sha256 != sum {
            return Err(format!("{given:?} changes just now, so it shows nothing."));
        }
        Ok((from, shown))
    }

    fn with_newest(&self, why: &str, session: &str) -> (String, bool) {
        let mut lines = vec![];
        for e in self.brings.iter() {
            // Without the list, the reason still says what is wrong.
            for (id, line) in e.newest(session, NEWEST).unwrap_or_default() {
                lines.push(format!("{} {id}: {}", e.what(), cut(&in_one_line(&line), LINE)));
            }
        }
        lines.truncate(NEWEST);
        if lines.is_empty() {
            return (format!("Nothing was saved. {why}"), false);
        }
        (format!("Nothing was saved. {why} The newest of yours are:\n{}", lines.join("\n")), true)
    }

    /// How it stands now, in one line.
    pub(crate) fn stands(&self, b: &Brought) -> String {
        let of = format!("{} {}, {}", b.what, b.id, b.line);
        let Some(from) = self.brings.iter().find(|e| e.what() == b.what) else {
            return format!("{of} [nobody here can look at it, so it shows nothing now]");
        };
        match from.check(&b.id, &name(self.id())) {
            Ok(s) if s.sha256 == b.sha256 => of,
            Ok(_) => format!("{of} [it is different since the fact was recorded, so it shows nothing]"),
            Err(e) => format!("{of} [it can't be read, so it shows nothing now: {}]", cut(&in_one_line(&e), LINE)),
        }
    }
}
