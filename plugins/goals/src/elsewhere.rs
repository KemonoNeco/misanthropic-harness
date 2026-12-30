//! The map that all goals of one project share. Each goal keeps what it found and looked at itself, and reads here what the others did. So nothing is
//! written twice, a goal that is deleted takes its part along, and none can change what another found.
//!
//! A look counts for all of them as long as its fact holds. That of a file only counts while the file is as it was then. What one goal set aside is
//! still open for the others, since that was about the one goal. A task that is [apart](crate::Task::keeps_apart) neither reads nor gives anything.

use crate::forbids::sum;
use crate::graph::paths;
use crate::types::*;
use crate::View;
use misan_database::{Error, Row, Work};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The states of a node that says nothing any more, see [`Graph::coverage`].
const GONE: [State; 3] = [State::Withdrawn, State::TurnedDown, State::Dropped];

/// What a goal of the project did with a thing.
#[derive(Clone, Debug)]
pub(crate) struct Past {
    pub task: TaskId,
    pub node: NodeId,
    pub kind: String,
    pub text: String,
    pub folders: Vec<PathBuf>,
    /// Of what was looked at.
    sum: Option<String>,
    is_done: bool,
    has_ended: bool,
    pub outside: bool,
}

impl Past {
    fn plans(&self) -> bool {
        self.kind == Kind::Item.name() && self.sum.is_none() && (self.is_done || !self.has_ended)
    }
}

/// Something that other goals found, and this one has not in its map as something to look at.
#[derive(Clone, Debug)]
pub(crate) struct Elsewhere {
    pub what: String,
    pub name: String,
    pub outside: bool,
    /// Somebody looked at it as it is now.
    pub is_looked: bool,
    /// Work on it is planned, or was done without a look.
    pub is_planned: bool,
    pub by: Vec<Past>,
}

impl Elsewhere {
    pub fn is_open(&self) -> bool {
        !self.outside && !self.is_looked && !self.is_planned
    }

    /// The goals that set it aside.
    pub fn aside(&self) -> Vec<TaskId> {
        self.by.iter().filter(|p| p.kind == Kind::Hint.name()).map(|p| p.task).collect()
    }
}

type Key = (String, String);

/// What the goals of the project did with these things, the oldest first. Only the other ones, unless it is `with_own`.
fn past(w: &mut Work, task: TaskId, keys: &[Key], with_own: bool) -> Result<HashMap<Key, Vec<Past>>, Error> {
    let mut all: HashMap<Key, Vec<Past>> = HashMap::new();
    if keys.is_empty() {
        return Ok(all);
    }
    let (whats, names): (Vec<&str>, Vec<&str>) = keys.iter().map(|(w, n)| (w.as_str(), n.as_str())).unzip();
    let (gone, ended) = (GONE.map(State::name), TaskState::ALL.into_iter().filter(|s| s.has_ended()).map(|s| s.name()).collect::<Vec<_>>());
    let sql = "SELECT t.what, t.name, k.id, n.id, n.kind, n.text, n.folders, a.hash, n.state = 'done', k.state = ANY($6), t.outside
               FROM goal_tasks k CROSS JOIN unnest($2::text[], $3::text[]) f(what, name)
               JOIN goal_things t ON t.task = k.id AND t.what = f.what AND t.name = f.name
               JOIN goal_about a ON a.task = t.task AND a.thing = t.id JOIN goal_nodes n ON n.task = a.task AND n.id = a.node
               WHERE k.project = (SELECT project FROM goal_tasks WHERE id = $1 AND NOT apart) AND NOT k.apart AND (k.id <> $1 OR $4)
                 AND n.state <> ALL($5) ORDER BY k.id, n.id";
    for r in w.rows(sql, &[&task.0, &whats, &names, &with_own, &gone.as_slice(), &ended])? {
        all.entry((r.get(0), r.get(1))).or_default().push(Past {
            task: TaskId(r.get(2)),
            node: NodeId(r.get(3)),
            kind: r.get(4),
            text: r.get(5),
            folders: paths(&r, 6),
            sum: r.get(7),
            is_done: r.get(8),
            has_ended: r.get(9),
            outside: r.get(10),
        });
    }
    Ok(all)
}

/// Those of these that looked at it as it is now. A file is read for that, so this is nothing for a step of the database.
fn looks(project: &Path, (what, name): (&str, &str), by: &[Past]) -> Vec<Past> {
    let mut all: Vec<Past> = by.iter().filter(|p| p.sum.is_some()).cloned().collect();
    if what == "file" && !all.is_empty() {
        let now = sum(&project.join(name)).ok();
        all.retain(|p| p.sum == now);
    }
    all
}

impl View {
    /// Says of what this task has in its map as a lead which other goals looked at it.
    pub(crate) fn looked_elsewhere(&self, things: &mut [Thing]) -> Result<(), Error> {
        let keys: Vec<Key> = things.iter().filter(|t| t.is_lead).map(|t| (t.what.clone(), t.name.clone())).collect();
        if keys.is_empty() {
            return Ok(());
        }
        let (all, project) = self.db().look(|w| Ok((past(w, self.id(), &keys, false)?, project(w, self.id())?)))?;
        for t in things.iter_mut().filter(|t| t.is_lead) {
            let Some(by) = all.get(&(t.what.clone(), t.name.clone())) else { continue };
            t.before = looks(&project, (&t.what, &t.name), by).iter().map(|p| (p.task, p.node)).collect();
        }
        Ok(())
    }

    /// What other goals of the project noted when they looked at these, as far as it still holds.
    pub(crate) fn noted_elsewhere(&self, things: &[&Thing]) -> Result<Vec<(String, Past)>, Error> {
        let keys: Vec<Key> = things.iter().map(|t| (t.what.clone(), t.name.clone())).collect();
        let (all, project) = self.db().look(|w| Ok((past(w, self.id(), &keys, false)?, project(w, self.id())?)))?;
        let of = |k: &Key| looks(&project, (&k.0, &k.1), all.get(k).map_or(&[], Vec::as_slice)).into_iter().map(|p| (k.1.clone(), p)).collect::<Vec<_>>();
        Ok(keys.iter().flat_map(of).collect())
    }

    /// What other goals of the project found and this one has not among its own leads, in the order of the kinds and names.
    pub(crate) fn elsewhere(&self, own: &Graph) -> Result<Vec<Elsewhere>, Error> {
        let (all, project) = self.db().look(|w| {
            // As in [`View::graph`]: a file is a lead once somebody named it, and not since a call was about it.
            let sql = "SELECT DISTINCT t.what, t.name FROM goal_tasks k JOIN goal_things t ON t.task = k.id
                       JOIN goal_about a ON a.task = t.task AND a.thing = t.id JOIN goal_nodes n ON n.task = a.task AND n.id = a.node
                       WHERE k.project = (SELECT project FROM goal_tasks WHERE id = $1 AND NOT apart) AND NOT k.apart AND k.id <> $1
                         AND n.state <> ALL($2) AND (t.what <> 'file' OR a.call IS NULL AND a.hash IS NULL AND n.kind IN ('fact', 'item'))";
            let ours: HashSet<Key> = own.things.iter().filter(|t| t.is_lead).map(|t| (t.what.clone(), t.name.clone())).collect();
            let key = |r: &Row| (r.get(0), r.get(1));
            let keys: Vec<Key> = w.rows(sql, &[&self.id().0, &GONE.map(State::name).as_slice()])?.iter().map(key).filter(|k| !ours.contains(k)).collect();
            Ok((past(w, self.id(), &keys, true)?, project(w, self.id())?))
        })?;
        let one = |((what, name), by): (Key, Vec<Past>)| Elsewhere {
            // Who said it last had the newest word of the user.
            outside: by.last().is_some_and(|p| p.outside),
            is_looked: !looks(&project, (&what, &name), &by).is_empty(),
            is_planned: by.iter().any(Past::plans),
            what,
            name,
            by,
        };
        Ok(all.into_iter().collect::<BTreeMap<_, _>>().into_iter().map(one).collect())
    }
}

fn project(w: &mut Work, task: TaskId) -> Result<PathBuf, Error> {
    let found = w.rows("SELECT project FROM goal_tasks WHERE id = $1", &[&task.0])?;
    Ok(found.first().map(|r| PathBuf::from(r.get::<_, String>(0))).unwrap_or_default())
}
