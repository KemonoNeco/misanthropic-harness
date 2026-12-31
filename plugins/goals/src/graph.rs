//! Reads and changes the graph of one task.

use crate::brought::{Brings, Brought};
use crate::calls::changed;
use crate::frozen::Sums;
use crate::proof::LONGEST;
use crate::types::*;
use crate::meter::settle;
use crate::proof::{self, Found};
use crate::{claims, clean, measure, lock, lock_graph, mark, note, note_by, wrong};
use misan_database::{Database, Error, Row, Work};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Listen to this for changes ([`Database::listen`]). The word that comes is the number of the task.
pub const CHANNEL: &str = "goals";

pub(crate) fn seconds(time: Duration) -> i64 {
    let whole = time.as_secs().saturating_add(u64::from(time.subsec_nanos() > 0));
    i64::try_from(whole).unwrap_or(i64::MAX)
}

/// The most criteria of a task. Each is read by the agent that works and by the one that judges.
const CRITERIA: usize = 200;

/// Under a changed name, nobody would notice that a model may not see what is in this folder.
fn folder(path: &Path) -> Result<String, Error> {
    let text = path.to_str().filter(|t| !t.contains('\0'));
    text.map_or_else(|| wrong(format!("The name of this folder can't be saved: {}", path.display())), |t| Ok(t.into()))
}

fn has_text(what: &str, text: &str) -> Result<(), Error> {
    if text.trim().is_empty() { wrong(format!("There is no text for {what}.")) } else { Ok(()) }
}

pub(crate) fn folders(all: &[PathBuf]) -> Result<Vec<String>, Error> {
    all.iter().map(|f| folder(f)).collect()
}

/// The folder that has all others in it.
pub(crate) const ANYWHERE: &str = if cfg!(windows) { "C:\\" } else { "/" };

/// A text by others of which nobody says where it is from can be from anywhere. So it is only for a model that may see all. Without this it would
/// look as if it came from where the node does that it is noted with.
fn known<'a>(text: &str, from_others: bool, folders: &'a [PathBuf]) -> &'a [PathBuf] {
    static ALL: std::sync::LazyLock<[PathBuf; 1]> = std::sync::LazyLock::new(|| [PathBuf::from(ANYWHERE)]);
    if from_others && folders.is_empty() && !text.trim().is_empty() { &*ALL } else { folders }
}

/// Words that were looked over, so that they can be saved within a step.
pub(crate) struct Said {
    pub text: String,
    pub from_others: bool,
    pub folders: Vec<String>,
}

impl Said {
    pub(crate) fn new(words: Words) -> Result<Said, Error> {
        let known = known(&words.text, words.from_others, &words.folders);
        Ok(Said { text: clean(&words.text), from_others: words.from_others, folders: folders(known)? })
    }

    /// Words of this program.
    pub(crate) fn plain(text: &str) -> Said {
        Said { text: text.into(), from_others: false, folders: vec![] }
    }
}

/// A mark is the key of an index, which takes only short ones.
fn check_mark(by: &str) -> Result<(), Error> {
    if by.is_empty() || by.len() > 200 || by.contains('\0') { wrong("A mark needs 1 to 200 bytes, and no zero.") } else { Ok(()) }
}

/// Whether this can prove anything at all.
pub(crate) fn check_proof(proof: &Proof) -> Result<(), Error> {
    match proof {
        Proof::Check { tool, command, time } => {
            has_text("the tool of a check", tool)?;
            has_text("the command of a check", command)?;
            // It would run as another command than the user gave.
            if tool.contains('\0') || command.contains('\0') || time.is_zero() {
                return wrong("A check needs a time, and a command without a zero.");
            }
            if !matches!(tool.as_str(), "Bash" | "PowerShell") {
                return wrong("A check is a command for Bash or PowerShell.");
            }
            // It would be refused each time that the goal seems to be reached.
            if *time > LONGEST {
                return wrong(format!("A check can take {} seconds at most.", LONGEST.as_secs()));
            }
        }
        Proof::Measure { pattern, percent } => {
            has_text("the pattern of a number", pattern)?;
            if pattern.contains('\0') || !(1..=100).contains(percent) {
                return wrong("A share is 1 to 100 percent, of a pattern without a zero.");
            }
        }
        Proof::Look | Proof::Judged => {}
    }
    Ok(())
}

fn check(new: &NewTask) -> Result<(), Error> {
    check_mark(&new.by)?;
    has_text("the title", &new.title)?;
    if new.goals.is_empty() {
        return wrong("A task needs a goal.");
    }
    for (text, proof) in &new.goals {
        has_text("a goal", text)?;
        check_proof(proof)?;
    }
    for (goal, c) in &new.criteria {
        has_text("a criterion", &c.text)?;
        check_proof(&c.proof)?;
        if *goal >= new.goals.len() {
            return wrong(format!("There is no goal {goal} for the criterion {:?}.", c.text));
        }
    }
    if new.criteria.len() > CRITERIA {
        return wrong(format!("A task can have {CRITERIA} criteria at most."));
    }
    if new.frozen.iter().any(|p| p.as_os_str().is_empty()) {
        return wrong("What is frozen needs a name.");
    }
    check_budget(&new.budget)
}

fn check_budget(b: &Budget) -> Result<(), Error> {
    if b.rounds == 0 || b.tokens == 0 || b.time.is_zero() { wrong("A budget can't be 0.") } else { Ok(()) }
}

/// The proof as it is kept.
fn in_seconds(proof: &Proof) -> Proof {
    match proof.clone() {
        Proof::Check { tool, command, time } => {
            let time = Duration::from_secs(seconds(time).unsigned_abs());
            Proof::Check { tool, command, time }
        }
        other => other,
    }
}

pub(crate) fn add_task(db: &Database, new: &NewTask) -> Result<TaskId, Error> {
    check(new)?;
    let (project, title) = (clean(&new.project), clean(&new.title));
    let reads: Vec<i64> = new.reads.iter().map(|t| t.0).collect();
    // The goals, and then their criteria, each with the goal that it is for.
    let aims: Vec<(String, &Proof, Option<usize>)> = {
        let goals = new.goals.iter().map(|(t, p)| (clean(t), p, None));
        goals.chain(new.criteria.iter().map(|(of, c)| (clean(&c.text), &c.proof, Some(*of)))).collect()
    };
    let frozen = folders(&new.frozen)?;
    let tokens = i64::try_from(new.budget.tokens).unwrap_or(i64::MAX);
    let (rounds, time) = (i64::from(new.budget.rounds), seconds(new.budget.time));
    // Looked at before the step, since it can take a while. If the task is there already, what was looked at then stays.
    let root = Path::new(&new.project);
    let is_known = !db.look(|w| w.rows("SELECT 1 FROM goal_tasks WHERE by = $1", &[&new.by]))?.is_empty();
    let sums = if is_known { Sums::default() } else { Sums::of(root, &new.frozen)?.watching(root, &new.frozen) };
    let about = |proof: &Proof| match proof {
        Proof::Measure { pattern, .. } if !is_known => measure::files(root, pattern),
        _ => Ok(vec![]),
    };
    let about = aims.iter().map(|(_, proof, _)| about(proof)).collect::<Result<Vec<_>, _>>()?;
    db.work(|w| {
        let sql = "INSERT INTO goal_tasks(by, project, title, budget_rounds, budget_tokens, budget_seconds, reads, frozen, alone, outside, network)
                   VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) ON CONFLICT (by) DO NOTHING RETURNING id";
        let added = w.rows(sql, &[&new.by, &project, &title, &rounds, &tokens, &time, &reads, &frozen, &new.alone, &new.outside, &new.network])?;
        let Some(id) = added.first().map(|r| TaskId(r.get(0))) else {
            // Somebody may have meant another task, which must not be lost.
            let sql = "SELECT id FROM goal_tasks WHERE by = $1 AND project = $2 AND title = $3 AND budget_rounds = $4
                       AND budget_tokens = $5 AND budget_seconds = $6 AND reads = $7 AND frozen = $8 AND alone = $9
                       AND outside = $10 AND network = $11";
            let same = w.rows(sql, &[&new.by, &project, &title, &rounds, &tokens, &time, &reads, &frozen, &new.alone, &new.outside, &new.network])?;
            if let Some(id) = same.first().map(|r| TaskId(r.get(0))) {
                let all = nodes(w, id, None)?.into_iter().filter(|n| n.kind.is_aim()).collect::<Vec<_>>();
                let sql = "SELECT from_id, to_id FROM goal_links l JOIN goal_nodes n ON n.task = l.task AND n.id = l.from_id
                           WHERE l.task = $1 AND l.what = 'part_of' AND n.kind = 'criterion'";
                let of: HashMap<i64, i64> = w.rows(sql, &[&id.0])?.iter().map(|r| (r.get(0), r.get(1))).collect();
                let place = |n: &Node| of.get(&n.id.0).and_then(|goal| all.iter().position(|a| a.id.0 == *goal));
                let kept = all.iter().map(|n| (n.text.clone(), n.proof.clone(), place(n)));
                if kept.eq(aims.iter().map(|(text, proof, of)| (text.clone(), Some(in_seconds(proof)), *of))) {
                    return Ok(id);
                }
            }
            return wrong(format!("There is another task with the mark {}.", new.by));
        };
        let missing = "SELECT r FROM unnest($1::bigint[]) r WHERE r = $2 OR NOT EXISTS(SELECT 1 FROM goal_tasks WHERE id = r)";
        if let Some(r) = w.rows(missing, &[&reads, &id.0])?.first() {
            return wrong(format!("There is no earlier task {}.", r.get::<_, i64>(0)));
        }
        let mut ids = vec![];
        for (n, (text, proof, of)) in aims.iter().enumerate() {
            let kind = if of.is_none() { Kind::Goal } else { Kind::Criterion };
            let sql = "INSERT INTO goal_nodes(task, by, kind, state, text) VALUES($1, $2, $3, 'open', $4) RETURNING id";
            let node: i64 = w.rows(sql, &[&id.0, &format!("{kind} {n}"), &kind.name(), text])?[0].get(0);
            ids.push(node);
            if let Some(of) = of {
                connect(w, id, NodeId(node), What::PartOf, NodeId(ids[*of]))?;
            }
            let (mut tool, mut command, mut time, mut pattern, mut percent) = (None, None, None, None, None);
            let kind = match proof {
                Proof::Check { tool: t, command: c, time: most } => {
                    (tool, command, time) = (Some(t.as_str()), Some(c.as_str()), Some(seconds(*most)));
                    "check"
                }
                Proof::Measure { pattern: p, percent: want } => {
                    (pattern, percent) = (Some(p.as_str()), Some(i64::from(*want)));
                    "measure"
                }
                Proof::Look => "look",
                Proof::Judged => "judged",
            };
            let sql = "INSERT INTO goal_proofs(task, node, kind, tool, command, seconds, pattern, percent)
                       VALUES($1, $2, $3, $4, $5, $6, $7, $8)";
            w.run(sql, &[&id.0, &node, &kind, &tool, &command, &time, &pattern, &percent])?;
            // The files that a number is about, so that none can be hidden later.
            let (names, sums): (Vec<&str>, Vec<Option<&str>>) = about[n].iter().map(|(n, s)| (n.as_str(), s.as_deref())).unzip();
            let sql = "INSERT INTO goal_things(task, what, name) SELECT $1, 'file', * FROM unnest($2::text[]) ON CONFLICT DO NOTHING";
            w.run(sql, &[&id.0, &names])?;
            let sql = "INSERT INTO goal_about(task, node, thing, hash) SELECT t.task, $4, t.id, f.hash
                       FROM unnest($2::text[], $3::text[]) f(name, hash) JOIN goal_things t ON t.name = f.name
                       WHERE t.task = $1 AND t.what = 'file'";
            w.run(sql, &[&id.0, &names, &sums, &node])?;
        }
        sums.insert(w, id)?;
        note(w, id, "user", "added", None, &sums.say())?;
        Ok(id)
    })
}

pub(crate) fn paths(r: &Row, at: usize) -> Vec<PathBuf> {
    r.get::<_, Vec<String>>(at).into_iter().map(PathBuf::from).collect()
}

/// All tasks, or this one if it is there.
pub(crate) fn infos(w: &mut Work, one: Option<TaskId>) -> Result<Vec<TaskInfo>, Error> {
    let sql = "SELECT id, project, title, state, why, budget_rounds, budget_tokens, budget_seconds, reads, made, began, ended,
                   rounds, tokens, seconds, wrapped, frozen, todo, todo_from_others, todo_folders, alone, outside, network
               FROM goal_tasks WHERE $1::bigint IS NULL OR id = $1 ORDER BY id";
    let info = |r: &Row| {
        let budget = |at: usize| Budget {
            rounds: r.get::<_, i64>(at).try_into().unwrap_or(u32::MAX),
            tokens: r.get::<_, i64>(at + 1).unsigned_abs(),
            time: Duration::from_secs(r.get::<_, i64>(at + 2).unsigned_abs()),
        };
        let reads = r.get::<_, Vec<i64>>(8).into_iter().map(TaskId).collect();
        Ok(TaskInfo {
            id: TaskId(r.get(0)),
            project: r.get(1),
            title: r.get(2),
            state: TaskState::of(r.get(3))?,
            why: r.get(4),
            frozen: paths(r, 16),
            budget: budget(5),
            used: budget(12),
            alone: r.get(20),
            outside: r.get(21),
            network: r.get(22),
            wrapped: r.get(15),
            todo: Words { text: r.get(17), from_others: r.get(18), folders: paths(r, 19) },
            reads,
            made: r.get(9),
            began: r.get(10),
            ended: r.get(11),
        })
    };
    w.rows(sql, &[&one.map(|t| t.0)])?.iter().map(info).collect()
}

/// The nodes of a task, or this one if it is there.
pub(crate) fn nodes(w: &mut Work, task: TaskId, one: Option<NodeId>) -> Result<Vec<Node>, Error> {
    nodes_of(w, task, one.map(|n| vec![n.0]))
}

/// The same, or those of these that are there.
pub(crate) fn nodes_of(w: &mut Work, task: TaskId, some: Option<Vec<i64>>) -> Result<Vec<Node>, Error> {
    let sql = "SELECT n.id, n.kind, n.state, n.text, n.why, n.from_others, n.folders, n.session, n.made, n.changed,
                   p.kind, p.tool, p.command, p.seconds, p.pattern, p.percent
               FROM goal_nodes n LEFT JOIN goal_proofs p ON p.task = n.task AND p.node = n.id
               WHERE n.task = $1 AND ($2::bigint[] IS NULL OR n.id = ANY($2)) ORDER BY n.id";
    let node = |r: &Row| {
        let proof = match r.get::<_, Option<&str>>(10) {
            None => None,
            Some("check") => {
                let time = Duration::from_secs(r.get::<_, i64>(13).unsigned_abs());
                Some(Proof::Check { tool: r.get(11), command: r.get(12), time })
            }
            Some("measure") => Some(Proof::Measure { pattern: r.get(14), percent: r.get::<_, i64>(15).try_into().unwrap_or(100) }),
            Some("look") => Some(Proof::Look),
            Some("judged") => Some(Proof::Judged),
            // Taken for another proof, it could close the goal wrongly.
            Some(other) => return wrong(format!("The database has a proof of an unknown kind: {other}")),
        };
        Ok(Node {
            id: NodeId(r.get(0)),
            kind: Kind::of(r.get(1))?,
            state: State::of(r.get(2))?,
            text: r.get(3),
            why: r.get(4),
            from_others: r.get(5),
            folders: paths(r, 6),
            session: r.get(7),
            made: r.get(8),
            changed: r.get(9),
            proof,
        })
    };
    w.rows(sql, &[&task.0, &some])?.iter().map(node).collect()
}

fn changes(rows: Vec<Row>) -> Vec<Change> {
    let one = |r: &Row| {
        let node = r.get::<_, Option<i64>>(3).map(NodeId);
        Change { id: r.get(0), who: r.get(1), what: r.get(2), node, words: r.get(4), at: r.get(5) }
    };
    rows.iter().map(one).collect()
}

/// Whether a node `n` makes a lead of a thing `t` by what it says `a`bout it. A file is mostly there since a call or a number was about it. One that
/// a fact names without a call was found, and one that an item is about is to be looked at.
pub(crate) const IS_LEAD: &str = "(t.what <> 'file' OR a.call IS NULL AND a.hash IS NULL AND n.kind IN ('fact', 'item'))";

/// A task to read. Whatever is asked through it, the database would refuse to change anything.
#[derive(Clone)]
pub struct View {
    db: Database,
    id: TaskId,
    pub(crate) brings: Brings,
}

impl View {
    pub(crate) fn new(db: &Database, id: TaskId) -> View {
        View::with(db, id, Arc::new([]))
    }

    pub(crate) fn with(db: &Database, id: TaskId, brings: Brings) -> View {
        View { db: db.clone(), id, brings }
    }

    pub fn info(&self) -> Result<TaskInfo, Error> {
        let found = self.db.look(|w| infos(w, Some(self.id)))?.pop();
        found.map_or_else(|| wrong(format!("There is no task {}.", self.id)), Ok)
    }

    /// All of it, as the user may see it: with each look by another goal of the project.
    pub fn graph(&self) -> Result<Graph, Error> {
        self.graph_for(&mut |_| true)
    }

    /// The same for somebody who may see a text from these folders or not. A look by another goal that rests on others is not there for them, so
    /// that what they can't hear of stays a lead.
    pub fn graph_for(&self, sees: &mut dyn FnMut(&[PathBuf]) -> bool) -> Result<Graph, Error> {
        let mut graph = self.own_graph()?;
        self.looked_elsewhere(&mut graph.things, sees)?;
        Ok(graph)
    }

    /// Without what other goals looked at, for whoever asks neither for leads nor for how far the map was gone through. For that, files are read.
    pub(crate) fn own_graph(&self) -> Result<Graph, Error> {
        self.db.look(|w| {
            let nodes = nodes(w, self.id, None)?;
            let sql = "SELECT from_id, what, to_id FROM goal_links WHERE task = $1 ORDER BY from_id, to_id, what";
            let link = |r: &Row| Ok(Link { from: NodeId(r.get(0)), what: What::of(r.get(1))?, to: NodeId(r.get(2)) });
            let links = w.rows(sql, &[&self.id.0])?.iter().map(link).collect::<Result<_, Error>>()?;
            let sql = "SELECT t.thing, t.what, o.what, o.name FROM goal_ties t JOIN goal_things o ON o.task = t.task AND o.id = t.other
                       WHERE t.task = $1 ORDER BY t.thing, t.what, o.id";
            let mut ties: HashMap<i64, Vec<(Tie, String, String)>> = HashMap::new();
            for r in w.rows(sql, &[&self.id.0])? {
                ties.entry(r.get(0)).or_default().push((Tie::of(r.get(1))?, r.get(2), r.get(3)));
            }
            let sql = &format!(
                "SELECT t.id, t.what, t.name, a.node, a.hash, t.outside, {IS_LEAD}
                 FROM goal_things t JOIN goal_about a ON a.task = t.task AND a.thing = t.id JOIN goal_nodes n ON n.task = a.task AND n.id = a.node
                 WHERE t.task = $1 ORDER BY t.id, a.node"
            );
            let (mut things, mut last): (Vec<Thing>, _) = (vec![], None);
            for r in w.rows(sql, &[&self.id.0])? {
                if last.replace(r.get::<_, i64>(0)) != Some(r.get(0)) {
                    let ties = ties.remove(&r.get(0)).unwrap_or_default();
                    things.push(Thing { what: r.get(1), name: r.get(2), by: vec![], ties, outside: r.get(5), is_lead: false, found_by: vec![], before: vec![] });
                }
                if let Some(t) = things.last_mut() {
                    if r.get(6) {
                        t.is_lead = true;
                        t.found_by.push(NodeId(r.get(3)));
                    }
                    t.by.push((NodeId(r.get(3)), r.get(4)));
                }
            }
            let sql = "SELECT node, what, id, sha256, line FROM goal_brought WHERE task = $1 ORDER BY node, what, id";
            let one = |r: &Row| (NodeId(r.get(0)), Brought { what: r.get(1), id: r.get(2), sha256: r.get(3), line: r.get(4) });
            let brought = w.rows(sql, &[&self.id.0])?.iter().map(one).collect();
            Ok(Graph { nodes, links, things, brought })
        })
    }

    pub(crate) fn db(&self) -> &Database {
        &self.db
    }

    /// The number of the change with which the task ended last, or 0.
    pub(crate) fn last_end(&self) -> Result<i64, Error> {
        let ends: Vec<_> = TaskState::ALL.iter().filter(|s| s.has_ended()).map(|s| s.name()).collect();
        let sql = "SELECT coalesce(max(id), 0) FROM goal_events WHERE task = $1 AND node IS NULL AND what = ANY($2)";
        Ok(self.db.look(|w| w.rows(sql, &[&self.id.0, &ends]))?.first().map_or(0, |r| r.get(0)))
    }

    pub fn id(&self) -> TaskId {
        self.id
    }

    /// The saved tool calls that a node rests on, by their numbers.
    pub fn evidence(&self, id: NodeId) -> Result<Vec<i64>, Error> {
        let sql = "SELECT call FROM goal_evidence WHERE task = $1 AND node = $2 ORDER BY call";
        Ok(self.db.look(|w| w.rows(sql, &[&self.id.0, &id.0]))?.iter().map(|r| r.get(0)).collect())
    }

    pub fn node(&self, id: NodeId) -> Result<Option<Node>, Error> {
        Ok(self.db.look(|w| nodes(w, self.id, Some(id)))?.pop())
    }

    /// What changed after the change with this number.
    pub fn events(&self, after: i64) -> Result<Vec<Change>, Error> {
        let sql = "SELECT id, who, what, node, words, at FROM goal_events WHERE task = $1 AND id > $2 ORDER BY id";
        self.db.look(|w| w.rows(sql, &[&self.id.0, &after])).map(changes)
    }

    /// The work items that are still to be done, so that it is too early for a proof.
    pub(crate) fn open_items(&self) -> Result<Vec<NodeId>, Error> {
        let sql = "SELECT id FROM goal_nodes WHERE task = $1 AND kind = 'item' AND state IN ('open', 'claimed', 'reported') ORDER BY id";
        Ok(self.db.look(|w| w.rows(sql, &[&self.id.0]))?.iter().map(|r| NodeId(r.get(0))).collect())
    }

    /// The hints that the user gave and that still hold, with those after this one, the oldest first.
    pub(crate) fn words_of_user(&self, after: i64) -> Result<Vec<(i64, String)>, Error> {
        let sql = "SELECT n.id, n.text FROM goal_nodes n JOIN goal_events e ON e.task = n.task AND e.node = n.id AND e.what = 'added'
                   WHERE n.task = $1 AND n.kind = 'hint' AND n.state = 'open' AND e.who = 'user' AND n.id > $2 ORDER BY n.id";
        Ok(self.db.look(|w| w.rows(sql, &[&self.id.0, &after]))?.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// What was changed below the limits of the user, as [`Task::look_over`] found it, a line for each.
    pub(crate) fn broken_limits(&self) -> Result<Vec<String>, Error> {
        let sql = "SELECT words FROM goal_events WHERE task = $1 AND what = 'changed' ORDER BY id";
        let all = self.db.look(|w| w.rows(sql, &[&self.id.0]))?;
        let mut told = Vec::<String>::new();
        for line in all.iter().flat_map(|r| r.get::<_, &str>(0).lines()) {
            if !told.iter().any(|t| t == line) {
                told.push(line.into());
            }
        }
        Ok(told)
    }

    /// Whether it shares its map with no other goal, as [`Task::keeps_apart`] has it.
    pub fn is_apart(&self) -> Result<bool, Error> {
        let rows = self.db.look(|w| w.rows("SELECT apart FROM goal_tasks WHERE id = $1", &[&self.id.0]))?;
        Ok(rows.first().is_some_and(|r| r.get(0)))
    }

    /// Where a text about the whole task can come from: why it is in its state, what was said last and what the looks at the goals brought. Nobody
    /// keeps that for each, so this is all that anyone who worked on it had to do with, also through the earlier tasks that it can read. Whoever
    /// shows such a text to a model or a service elsewhere asks this first.
    pub fn origin(&self) -> Result<Words, Error> {
        let sql = "WITH RECURSIVE all_of(id) AS (
                       SELECT $1::bigint UNION SELECT unnest(t.reads) FROM goal_tasks t JOIN all_of a ON a.id = t.id),
                   texts(others, places) AS (
                       SELECT from_others, folders FROM goal_calls WHERE task IN (SELECT id FROM all_of)
                       UNION ALL SELECT from_others, folders FROM goal_nodes WHERE task IN (SELECT id FROM all_of)
                       UNION ALL SELECT from_others, folders FROM goal_results WHERE task IN (SELECT id FROM all_of)
                       UNION ALL SELECT todo_from_others, todo_folders FROM goal_tasks WHERE id IN (SELECT id FROM all_of)
                       UNION ALL SELECT FALSE, ARRAY[project] FROM goal_tasks WHERE id IN (SELECT id FROM all_of))
                   SELECT bool_or(others), ARRAY(SELECT DISTINCT f FROM texts, unnest(places) f ORDER BY f) FROM texts";
        let rows = self.db.look(|w| w.rows(sql, &[&self.id.0]))?;
        Ok(Words { text: String::new(), from_others: rows[0].get(0), folders: paths(&rows[0], 1) })
    }

    /// The last session of its one agent, what that said last, and the tests that it changed, if there are any.
    pub(crate) fn last_words(&self) -> Result<HashMap<String, String>, Error> {
        let sql = "SELECT DISTINCT ON (what) what, words FROM goal_events WHERE task = $1 AND what IN ('session', 'said', 'tests')
                   ORDER BY what, id DESC";
        Ok(self.db.look(|w| w.rows(sql, &[&self.id.0]))?.iter().map(|r| (r.get(0), r.get(1))).collect())
    }
}

/// Why goals are open again once a task goes on after its end or a pause, in which nobody noted what changed.
const ENDED: &str = "The task had ended, and files may have changed since.";
const PAUSED: &str = "The task was paused, and files may have changed since.";

/// The name that says what it is for in a later task.
pub type Earlier = View;

/// A task to work on.
#[derive(Clone)]
pub struct Task {
    view: View,
    who: String,
    /// The model that decides what is changed through this, if one does.
    model: Option<String>,
}

impl Task {
    pub(crate) fn new(view: View, who: &str) -> Task {
        Task { view, who: clean(who), model: None }
    }

    /// Notes with each change of a node that this model decided it.
    pub(crate) fn decided_by(self, model: Option<String>) -> Task {
        Task { model, ..self }
    }

    pub(crate) fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub fn id(&self) -> TaskId {
        self.view.id
    }

    pub fn view(&self) -> &View {
        &self.view
    }

    pub(crate) fn db(&self) -> &Database {
        &self.view.db
    }

    pub(crate) fn who(&self) -> &str {
        &self.who
    }

    /// Does a step that only counts for the moment, such as a new state. If the answer to it gets lost, the database does it
    /// again, and others may have gone on from it by then. So it is known by a mark, and done only if it wasn't saved.
    pub(crate) fn once(&self, mut step: impl FnMut(&mut Work) -> Result<(), Error>) -> Result<(), Error> {
        let mark = mark()?;
        self.db().work(|w| {
            lock(w, self.id())?;
            let sql = "INSERT INTO goal_steps(id, task) VALUES($1, $2) ON CONFLICT DO NOTHING";
            if w.run(sql, &[&mark, &self.id().0])? > 0 { step(w) } else { Ok(()) }
        })
    }

    /// One of the earlier tasks that the user let this one read.
    pub fn earlier(&self, id: TaskId) -> Result<Option<Earlier>, Error> {
        let is_named = self.view.info()?.reads.contains(&id);
        let is_there = is_named && !self.db().look(|w| infos(w, Some(id)))?.is_empty();
        Ok(is_there.then(|| View::with(self.db(), id, self.view.brings.clone())))
    }

    /// Adds an item, a fact or a hint.
    pub fn add(&self, new: &NewNode) -> Result<NodeId, Error> {
        let ready = Ready::new(new)?;
        self.db().work(|w| {
            lock_graph(w, self.id())?;
            ready.save(w, self)
        })
    }

    /// Puts an item or a hint in the place of an open one of the same kind, which is dropped or withdrawn. The new one keeps what the old
    /// one was a part of, and what came after the old one comes after the new one. A worker who has the old item loses it.
    pub fn replace(&self, old: NodeId, new: &NewNode, why: impl Into<Words>) -> Result<NodeId, Error> {
        let (ready, why) = (Ready::new(new)?, Said::new(why.into())?);
        let gone = match new.kind {
            Kind::Item => State::Dropped,
            Kind::Hint => State::Withdrawn,
            _ => return wrong("Only an item or a hint can take the place of another one."),
        };
        // The old one is dropped, so the new one would wait for ever.
        if new.links.contains(&(What::After, old)) {
            return wrong(format!("What takes the place of {old} can't come after it, since {old} is given up then. Leave it out."));
        }
        self.db().work(|w| {
            lock_graph(w, self.id())?;
            // Saved already, if the answer to it got lost. What others did with the old one since stays.
            if !w.rows("SELECT 1 FROM goal_nodes WHERE task = $1 AND by = $2", &[&self.id().0, &new.by])?.is_empty() {
                return ready.save(w, self);
            }
            let found = w.rows("SELECT kind, state FROM goal_nodes WHERE task = $1 AND id = $2", &[&self.id().0, &old.0])?;
            let Some(was) = found.first() else { return no_node(self.id(), old) };
            let is_over = matches!(State::of(was.get(1))?, State::Done | State::Dropped | State::Used | State::Withdrawn);
            if was.get::<_, &str>(0) != new.kind.name() || is_over {
                return wrong(format!("{old} is no {} that can still change.", new.kind));
            }
            let id = ready.save(w, self)?;
            let sql = "INSERT INTO goal_links(task, from_id, to_id, what)
                       SELECT task, $3, to_id, what FROM goal_links WHERE task = $1 AND from_id = $2 AND what IN ('part_of', 'about')
                       ON CONFLICT DO NOTHING";
            w.run(sql, &[&self.id().0, &old.0, &id.0])?;
            connect(w, self.id(), id, What::Replaces, old)?;
            // Else these would wait for something that nobody will do.
            let sql = "DELETE FROM goal_links WHERE task = $1 AND to_id = $2 AND what = 'after' AND from_id <> $3 RETURNING from_id";
            for r in w.rows(sql, &[&self.id().0, &old.0, &id.0])? {
                connect(w, self.id(), NodeId(r.get(0)), What::After, id)?;
            }
            claims::take_away(w, old, gone)?;
            change(w, self, old, gone, &why)?;
            Ok(id)
        })
    }

    /// The last calls of this session that a fact can rest on, with their tool and what it was given. The newest comes first.
    pub(crate) fn last_calls(&self, session: &str, most: i64) -> Result<Vec<(i64, String, String)>, Error> {
        let sql = "SELECT c.id, c.tool, left(c.input, 100) FROM goal_calls c JOIN goal_tasks t ON t.id = c.task
                   WHERE c.task = $1 AND c.session = $2 AND c.ran AND NOT c.error AND c.at >= t.began ORDER BY c.id DESC LIMIT $3";
        let found = self.db().look(|w| w.rows(sql, &[&self.id().0, &clean(session), &most]))?;
        Ok(found.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect())
    }

    /// Changes the state of a node. Not of a goal, which is up to its proof and the user ([`Task::drop_goal`]), and not to
    /// claimed, which is up to [`Worker::take`](crate::Worker::take). A fact that is withdrawn or turned down needs a reason,
    /// and opens the goals again that it supports. A worker loses their item. An item that is opened has all its tries again.
    ///
    /// After [`Error::Away`] it may be saved all the same. Then look before you say it again, since others may have gone on
    /// from it.
    pub fn set(&self, id: NodeId, state: State, why: impl Into<Words>) -> Result<(), Error> {
        let (why, mark) = (Said::new(why.into())?, mark()?);
        match state {
            State::Claimed => return wrong("Only a worker claims an item."),
            State::Withdrawn | State::TurnedDown => has_text("the reason", &why.text)?,
            _ => {}
        }
        self.once(|w| {
            lock_graph(w, self.id())?;
            self.sets(w, id, state, &why, &mark)
        })
    }

    /// The same in a step of the caller, who has locked the graph. `mark` is a new one for each.
    pub(crate) fn sets(&self, w: &mut Work, id: NodeId, state: State, why: &Said, mark: &str) -> Result<(), Error> {
        let sql = "SELECT kind, state = $3 AND why = $4 AND (from_others OR NOT $5) AND folders @> $6, state
                   FROM goal_nodes WHERE task = $1 AND id = $2";
        let found = w.rows(sql, &[&self.id().0, &id.0, &state.name(), &why.text, &why.from_others, &why.folders])?;
        let Some(old) = found.first() else { return no_node(self.id(), id) };
        if Kind::of(old.get(0))?.is_aim() {
            return wrong("A goal or a criterion only closes through its proof, and only the user drops it.");
        }
        claims::take_away(w, id, state)?;
        if old.get(1) {
            return Ok(());
        }
        change(w, self, id, state, why)?;
        // A goal that was proven after the fact was gone doesn't rest on it.
        let is_gone = |s| matches!(s, State::Withdrawn | State::TurnedDown);
        if !is_gone(state) || is_gone(State::of(old.get(2))?) {
            return Ok(());
        }
        // Over all that it led to, such as an item that is a part of the goal.
        let sql = "WITH RECURSIVE led(id) AS (
                       SELECT $2::bigint UNION SELECT l.to_id FROM goal_links l JOIN led ON l.from_id = led.id
                       WHERE l.task = $1 AND l.what IN ('supports', 'part_of'))
                   SELECT n.id FROM goal_nodes n JOIN led ON n.id = led.id WHERE n.state = 'proven' ORDER BY n.id";
        for r in w.rows(sql, &[&self.id().0, &id.0])? {
            let text = format!("What it rested on is gone ({id}): {}", why.text);
            let gone = Said { text, from_others: why.from_others, folders: why.folders.clone() };
            let node = NodeId(r.get(0));
            // What was found before must not close it again.
            proof::result(w, self, node, &Found { by: Looks::Fact, ..Found::new(&format!("{mark} {node}"), false, "") })?;
            change(w, self, node, State::Open, &gone)?;
        }
        Ok(())
    }

    /// The user doesn't want this goal or criterion any more. Programs call it for them, and no tool of a model may lead here.
    pub fn drop_goal(&self, id: NodeId, why: &str) -> Result<(), Error> {
        let why = Said::plain(&clean(why));
        self.db().work(|w| {
            lock_graph(w, self.id())?;
            let sql = "SELECT state FROM goal_nodes WHERE task = $1 AND id = $2 AND kind IN ('goal', 'criterion')";
            match w.rows(sql, &[&self.id().0, &id.0])?.first() {
                None => return wrong(format!("There is no goal with the number {id} in task {}.", self.id())),
                Some(r) if r.get::<_, &str>(0) == State::Dropped.name() => return Ok(()),
                _ => change(w, self, id, State::Dropped, &why)?,
            }
            // Its criteria are of no use without it.
            let sql = "SELECT n.id FROM goal_nodes n JOIN goal_links l ON l.task = n.task AND l.from_id = n.id AND l.what = 'part_of'
                       WHERE n.task = $1 AND l.to_id = $2 AND n.kind = 'criterion' AND n.state <> 'dropped' ORDER BY n.id";
            for r in w.rows(sql, &[&self.id().0, &id.0])? {
                change(w, self, NodeId(r.get(0)), State::Dropped, &why)?;
            }
            Ok(())
        })
    }

    /// Keeps what the planner wants to do next, in place of what was there. Nobody is woken, since the planner knows it.
    pub fn set_todo(&self, todo: &Words) -> Result<(), Error> {
        let todo = Said::new(todo.clone())?;
        self.once(|w| {
            lock_graph(w, self.id())?;
            let sql = "UPDATE goal_tasks SET todo = $2, todo_from_others = $3, todo_folders = $4 WHERE id = $1";
            w.run(sql, &[&self.id().0, &todo.text, &todo.from_others, &todo.folders]).map(|_| ())
        })
    }

    /// Shares its map with no other goal of the project from now on, neither way. For work where only its own looks count, and where something else
    /// than its agents says what may be followed.
    pub fn keeps_apart(&self) -> Result<(), Error> {
        self.db().work(|w| w.run("UPDATE goal_tasks SET apart = TRUE WHERE id = $1 AND NOT apart", &[&self.id().0]).map(|_| ()))
    }

    /// Links two nodes. One that is there already is no error, but a circle is.
    pub fn link(&self, from: NodeId, what: What, to: NodeId) -> Result<(), Error> {
        self.db().work(|w| {
            lock_graph(w, self.id())?;
            if connect(w, self.id(), from, what, to)? {
                note(w, self.id(), &self.who, "linked", Some(from), "")?;
            }
            Ok(())
        })
    }

    /// Says what a node is about. With a checksum, whoever wrote the node looked at this version, and not at an
    /// earlier one any more. Whoever writes a node of their
    /// own names its things there ([`NewNode::things`]), since the names of these count as coming from where the node does.
    pub fn about(&self, node: NodeId, things: &[Pointer]) -> Result<(), Error> {
        check_things(things)?;
        self.once(|w| {
            lock_graph(w, self.id())?;
            has_node(w, self.id(), node)?;
            if map(w, self.id(), node, things, true)? { note(w, self.id(), &self.who, "map", Some(node), "") } else { Ok(()) }
        })
    }

    /// Puts what was found into the map, with what it belongs to and what led there. `node` says where it is from, as in [`Task::about`]. It is
    /// no item and no hint: what these are about counts as followed, so nobody would see the lead ([`Graph::leads`]). Gives the places in `finds` of those that were not known before. Said again, it adds what is missing, and whether something lies outside is
    /// as it was said last.
    pub fn finds(&self, node: NodeId, finds: &[Lead]) -> Result<Vec<usize>, Error> {
        let things: Vec<Pointer> = finds.iter().map(|f| f.thing.clone()).collect();
        check_things(&things)?;
        self.db().work(|w| {
            lock_graph(w, self.id())?;
            has_node(w, self.id(), node)?;
            let sql = "SELECT 1 FROM goal_nodes WHERE task = $1 AND id = $2 AND kind IN ('item', 'hint')";
            if !w.rows(sql, &[&self.id().0, &node.0])?.is_empty() {
                return wrong(format!("{node} is an item or a hint, so what it finds would count as followed. Name the fact that says where it is from."));
            }
            let (new, is_new) = found(w, self.id(), node, finds, true)?;
            if is_new {
                note(w, self.id(), &self.who, "map", Some(node), "")?;
            }
            Ok(new)
        })
    }

    /// What changed since [`Task::seen`]. Read it after each wake-up, and after the line was away.
    pub fn news(&self) -> Result<Vec<Change>, Error> {
        let sql = "SELECT id, who, what, node, words, at FROM goal_events
                   WHERE task = $1 AND id > coalesce((SELECT event FROM goal_seen WHERE task = $1), 0) ORDER BY id";
        self.db().look(|w| w.rows(sql, &[&self.id().0])).map(changes)
    }

    /// Everything up to the change with this number is dealt with. That is kept for after a restart.
    pub fn seen(&self, change: i64) -> Result<(), Error> {
        let sql = "INSERT INTO goal_seen VALUES($1, $2)
                   ON CONFLICT (task) DO UPDATE SET event = greatest(goal_seen.event, excluded.event)";
        self.db().work(|w| w.run(sql, &[&self.id().0, &change])).map(|_| ())
    }

    /// The user wants a break. What workers are at can still end, and nothing new begins.
    pub fn pause(&self, why: &str) -> Result<(), Error> {
        let why = clean(why);
        self.once(|w| match lock_graph(w, self.id())? {
            TaskState::Paused => Ok(()),
            _ => self.become_(w, TaskState::Paused, &why),
        })
    }

    /// The user says to go on, also with one that has ended. It waits in the queue at its old place.
    pub fn go_on(&self) -> Result<(), Error> {
        self.once(|w| match lock(w, self.id())? {
            TaskState::Waiting | TaskState::Running => Ok(()),
            old => {
                self.become_(w, TaskState::Waiting, "")?;
                changed(w, self, if old.has_ended() { ENDED } else { PAUSED })
            }
        })
    }

    /// The user allows more or less. It holds at once, also while the task is worked on. Programs call it for them, and no tool
    /// of a model may lead here. Of a task that has ended, [`Task::go_on_with`] does it.
    pub fn set_budget(&self, budget: &Budget) -> Result<(), Error> {
        check_budget(budget)?;
        self.once(|w| {
            lock_graph(w, self.id())?;
            self.allow(w, budget, None)
        })
    }

    /// The same as [`Task::go_on`], with this budget. It is for all of the work, with what was used before.
    pub fn go_on_with(&self, budget: &Budget) -> Result<(), Error> {
        check_budget(budget)?;
        self.once(|w| {
            let state = lock(w, self.id())?;
            // In one step, or it could be started with the old budget in between.
            let waits = (!matches!(state, TaskState::Waiting | TaskState::Running)).then_some(TaskState::Waiting);
            self.allow(w, budget, waits)?;
            if waits.is_some() {
                note(w, self.id(), &self.who, TaskState::Waiting.name(), None, "")?;
            }
            match state {
                TaskState::Waiting | TaskState::Running => Ok(()),
                TaskState::Paused => changed(w, self, PAUSED),
                _ => changed(w, self, ENDED),
            }
        })
    }

    fn allow(&self, w: &mut Work, b: &Budget, state: Option<TaskState>) -> Result<(), Error> {
        let (rounds, tokens, time) = (i64::from(b.rounds), i64::try_from(b.tokens).unwrap_or(i64::MAX), seconds(b.time));
        // With room for more work, there is a new end of it to be summed up.
        let sql = "UPDATE goal_tasks SET budget_rounds = $2, budget_tokens = $3, budget_seconds = $4,
                       wrapped = wrapped AND (rounds >= $2 OR tokens >= $3 OR seconds >= $4),
                       state = coalesce($5, state), why = CASE WHEN $5 IS NULL THEN why ELSE '' END,
                       ended = CASE WHEN $5 IS NULL THEN ended END WHERE id = $1";
        w.run(sql, &[&self.id().0, &rounds, &tokens, &time, &state.map(TaskState::name)])?;
        // As it is kept, so that it can be told from one that nobody said.
        let b = Budget { time: Duration::from_secs(time.unsigned_abs()), ..*b };
        note(w, self.id(), &self.who, "budget", None, &b.to_string())
    }

    /// The user ends it.
    pub fn stop(&self) -> Result<(), Error> {
        self.end(&End::Stopped)
    }

    /// Ends the task, and its graph stays as it is from then on. Items that workers have are open again, for when it goes on.
    /// It is done only with a goal proven and none left open.
    pub fn end(&self, end: &End) -> Result<(), Error> {
        self.once(|w| self.end_in(w, end, ""))
    }

    pub(crate) fn end_in(&self, w: &mut Work, end: &End, more: &str) -> Result<(), Error> {
        let (state, why) = match end {
            End::Done => (TaskState::Done, String::new()),
            End::Blocked(why) => (TaskState::Blocked, clean(why)),
            End::NeedsUser(why) => (TaskState::NeedsUser, clean(why)),
            End::OutOfBudget => (TaskState::OutOfBudget, String::new()),
            End::Stopped => (TaskState::Stopped, String::new()),
        };
        // Said twice, it is done once.
        if lock(w, self.id())? == state {
            return Ok(());
        }
        lock_graph(w, self.id())?;
        if state == TaskState::Done {
            let sql = "SELECT id, state FROM goal_nodes WHERE task = $1 AND kind = 'goal' AND state <> 'dropped'
                       ORDER BY state, id LIMIT 1";
            match w.rows(sql, &[&self.id().0])?.first() {
                None => return wrong("All goals were dropped, so nothing was reached. The task can be stopped."),
                Some(r) if r.get::<_, &str>(1) != State::Proven.name() => {
                    return wrong(format!("The goal {} is still open.", r.get::<_, i64>(0)));
                }
                _ => {}
            }
        }
        claims::give_back_all(w, self.id())?;
        // Of what is under way, nobody can say any more what it took.
        settle(w, self.id(), true)?;
        let line = if why.is_empty() || more.is_empty() { "" } else { "\n" };
        self.become_(w, state, &format!("{why}{line}{more}"))
    }

    /// Puts the task in this state. While it has ended, nothing can be noted in it.
    pub(crate) fn become_(&self, w: &mut Work, state: TaskState, why: &str) -> Result<(), Error> {
        let sql = "UPDATE goal_tasks SET state = $2, why = $3, ended = CASE WHEN $4 THEN clock_timestamp() END,
                   began = CASE WHEN $2 = 'running' THEN coalesce(began, clock_timestamp()) ELSE began END WHERE id = $1";
        let values: [&(dyn misan_database::ToSql + Sync); 4] = [&self.id().0, &state.name(), &why, &state.has_ended()];
        if state.has_ended() {
            note(w, self.id(), &self.who, state.name(), None, why)?;
            return w.run(sql, &values).map(|_| ());
        }
        w.run(sql, &values)?;
        note(w, self.id(), &self.who, state.name(), None, why)
    }
}

fn no_node<T>(task: TaskId, id: NodeId) -> Result<T, Error> {
    wrong(format!("There is nothing with the number {id} in task {task}."))
}

fn has_node(w: &mut Work, task: TaskId, id: NodeId) -> Result<(), Error> {
    let found = w.rows("SELECT 1 FROM goal_nodes WHERE task = $1 AND id = $2", &[&task.0, &id.0])?;
    if found.is_empty() { no_node(task, id) } else { Ok(()) }
}

pub(crate) fn change(w: &mut Work, task: &Task, id: NodeId, state: State, why: &Said) -> Result<(), Error> {
    // Its events keep earlier reasons, so where these came from is never forgotten.
    let sql = "UPDATE goal_nodes SET state = $3, why = $4, changed = clock_timestamp(), from_others = from_others OR $5,
                   folders = folders || ARRAY(SELECT new FROM unnest($6::text[]) new WHERE new <> ALL(folders))
               WHERE task = $1 AND id = $2";
    w.run(sql, &[&task.id().0, &id.0, &state.name(), &why.text, &why.from_others, &why.folders])?;
    note_by(w, task.id(), (&task.who, task.model()), state.name(), Some(id), &why.text)
}

fn check_things(things: &[Pointer]) -> Result<(), Error> {
    for t in things {
        let is_line = |s: &str, most: usize| !s.is_empty() && s.len() <= most && !s.chars().any(char::is_control);
        if !is_line(&t.what, 30) || !is_line(&t.name, 2000) {
            return wrong("A name in the map needs 1 to 2,000 bytes in one line, and its kind up to 30.");
        }
        let is_sum = |s: &String| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !t.sum.as_ref().is_none_or(is_sum) {
            return wrong("The map only takes SHA-256 checksums, in small hexadecimal letters.");
        }
    }
    Ok(())
}

/// False if the map said all of it already. A version that is there is only replaced if `is_newer`.
fn map(w: &mut Work, task: TaskId, node: NodeId, things: &[Pointer], is_newer: bool) -> Result<bool, Error> {
    let mut is_new = false;
    for t in things {
        let add = "INSERT INTO goal_things(task, what, name) VALUES($1, $2, $3) ON CONFLICT DO NOTHING";
        w.run(add, &[&task.0, &t.what, &t.name])?;
        let sql = "INSERT INTO goal_about AS a (task, node, thing, hash)
                   SELECT task, $2, id, $5 FROM goal_things WHERE task = $1 AND what = $3 AND name = $4
                   ON CONFLICT (task, node, thing) DO UPDATE SET hash = excluded.hash
                   WHERE excluded.hash IS NOT NULL AND (a.hash IS NULL OR $6 AND a.hash <> excluded.hash)";
        is_new |= w.run(sql, &[&task.0, &node.0, &t.what, &t.name, &t.sum, &is_newer])? > 0;
    }
    Ok(is_new)
}

/// Puts leads into the map, each with its ties. Gives the places of those that were not known before, and whether the map changed at all. Only if
/// `decides`, one that is there already gets what is said here about lying outside.
fn found(w: &mut Work, task: TaskId, node: NodeId, finds: &[Lead], decides: bool) -> Result<(Vec<usize>, bool), Error> {
    let id = |w: &mut Work, what: &str, name: &str| -> Result<Option<i64>, Error> {
        let sql = "SELECT id FROM goal_things WHERE task = $1 AND what = $2 AND name = $3";
        Ok(w.rows(sql, &[&task.0, &what, &name])?.first().map(|r| r.get(0)))
    };
    let (mut new, mut is_new, mut all) = (vec![], false, vec![]);
    for (n, f) in finds.iter().enumerate() {
        let was_there = id(w, &f.thing.what, &f.thing.name)?.is_some();
        if !was_there {
            new.push(n);
        }
        is_new |= map(w, task, node, std::slice::from_ref(&f.thing), true)?;
        let Some(thing) = id(w, &f.thing.what, &f.thing.name)? else { return wrong("What was put into the map is not there.") };
        if decides || !was_there {
            let sql = "UPDATE goal_things SET outside = $2 WHERE id = $1 AND outside <> $2";
            is_new |= w.run(sql, &[&thing, &f.outside])? > 0;
        }
        all.push(thing);
    }
    // Only now, since one can be tied to another that comes after it.
    for (f, thing) in finds.iter().zip(all) {
        for (tie, what, name) in &f.ties {
            let Some(other) = id(w, what, name)? else { return wrong(format!("The map has no {what} {name}.")) };
            let sql = "INSERT INTO goal_ties(task, thing, what, other) VALUES($1, $2, $3, $4) ON CONFLICT DO NOTHING";
            is_new |= w.run(sql, &[&task.0, &thing, &tie.name(), &other])? > 0;
        }
    }
    Ok((new, is_new))
}

/// False if they were linked already.
fn connect(w: &mut Work, task: TaskId, from: NodeId, what: What, to: NodeId) -> Result<bool, Error> {
    has_node(w, task, from)?;
    has_node(w, task, to)?;
    let sql = "WITH RECURSIVE led(id) AS (
                   SELECT $2::bigint UNION SELECT l.to_id FROM goal_links l JOIN led ON l.from_id = led.id
                   WHERE l.task = $1 AND l.what = $4)
               SELECT 1 FROM led WHERE id = $3";
    if !w.rows(sql, &[&task.0, &to.0, &from.0, &what.name()])?.is_empty() {
        return wrong(format!("With {from} {what} {to}, the links would run in a circle."));
    }
    let sql = "INSERT INTO goal_links(task, from_id, to_id, what) VALUES($1, $2, $3, $4) ON CONFLICT DO NOTHING";
    Ok(w.run(sql, &[&task.0, &from.0, &to.0, &what.name()])? > 0)
}

/// Says which saved calls a node rests on, and takes over what the harness saw of the files that they looked at. An answer of the model is
/// no evidence, so it only counts what ran in this task, without an error, since the task began. False if all were there already.
fn rests_on(w: &mut Work, task: TaskId, node: NodeId, calls: &[i64]) -> Result<bool, Error> {
    if calls.is_empty() {
        return Ok(false);
    }
    let sql = "SELECT n, c.id IS NULL, c.error, c.ran FROM unnest($2::bigint[]) n JOIN goal_tasks t ON t.id = $1
               LEFT JOIN goal_calls c ON c.task = $1 AND c.id = n
               WHERE c.id IS NULL OR c.error OR NOT c.ran OR t.began IS NULL OR c.at < t.began ORDER BY n LIMIT 1";
    if let Some(r) = w.rows(sql, &[&task.0, &calls])?.first() {
        let why = match (r.get(1), r.get::<_, Option<bool>>(2), r.get::<_, Option<bool>>(3)) {
            (true, ..) => "is not in this task",
            (_, _, Some(false)) => "did not run",
            (_, Some(true), _) => "failed",
            _ => "is from before the task began",
        };
        return wrong(format!("Call {} {why}, so nothing can rest on it.", r.get::<_, i64>(0)));
    }
    let sql = "INSERT INTO goal_evidence(task, node, call) SELECT DISTINCT $1::bigint, $2::bigint, n FROM unnest($3::bigint[]) n
               ON CONFLICT DO NOTHING";
    let is_new = w.run(sql, &[&task.0, &node.0, &calls])? > 0;
    // Another worker may have made one of them, after reading what this one had not.
    let sql = "UPDATE goal_nodes n SET from_others = n.from_others OR (SELECT bool_or(from_others) FROM goal_calls c
                   WHERE c.task = $1 AND c.id = ANY($3)), folders = n.folders || ARRAY(SELECT DISTINCT f FROM goal_calls c, unnest(c.folders) f
                   WHERE c.task = $1 AND c.id = ANY($3) AND f <> ALL(n.folders))
               WHERE n.task = $1 AND n.id = $2";
    w.run(sql, &[&task.0, &node.0, &calls])?;
    // What the map can't hold as a name is still in the call itself.
    let seen = "FROM goal_calls WHERE task = $1 AND id = ANY($2) AND octet_length(path) BETWEEN 1 AND 2000 AND path !~ '[[:cntrl:]]'";
    let sql = format!("INSERT INTO goal_things(task, what, name) SELECT DISTINCT task, 'file', path {seen} ON CONFLICT DO NOTHING");
    w.run(&sql, &[&task.0, &calls])?;
    let sql = format!(
        "INSERT INTO goal_about(task, node, thing, hash, call)
         SELECT DISTINCT ON (t.id) t.task, $3::bigint, t.id, c.hash, c.id FROM (SELECT id, path, hash {seen}) c
         JOIN goal_things t ON t.task = $1 AND t.what = 'file' AND t.name = c.path ORDER BY t.id, c.id DESC ON CONFLICT DO NOTHING"
    );
    w.run(&sql, &[&task.0, &calls, &node.0])?;
    // Pages and services have no path, so they are told by the call. Whoever brought a fact from one has looked at it.
    let sql = r"SELECT tool, input, output FROM goal_calls WHERE task = $1 AND id = ANY($2) AND (tool = 'WebFetch' OR tool LIKE 'mcp\_\_%') ORDER BY id";
    let opened: Vec<Pointer> = w.rows(sql, &[&task.0, &calls])?.iter().flat_map(|r| opened(r.get(0), r.get(1), r.get(2))).collect();
    map(w, task, node, &opened, false)?;
    Ok(is_new)
}

/// The page or the service that a call opened, with the checksum of what it gave. Nothing that the map can't hold as a name.
fn opened(tool: &str, input: &str, output: &str) -> Vec<Pointer> {
    // A long one was cut in the middle when it was saved, and then nobody can tell.
    let input: serde_json::Value = serde_json::from_str(input).unwrap_or_default();
    let service = tool.strip_prefix("mcp__").and_then(|t| t.split_once("__")).map(|(server, _)| ("service", server.to_string()));
    // Another place in the same page is no other page.
    let page = input["url"].as_str().map(|u| ("page", u.split('#').next().unwrap_or(u).trim().to_string()));
    let all = service.into_iter().chain(page).map(|(what, name)| Pointer { what: what.into(), name, sum: Some(crate::forbids::sum_of(output)) });
    all.filter(|p| check_things(std::slice::from_ref(p)).is_ok()).collect()
}

/// A new node that was looked over, so that it can be saved within a step.
pub(crate) struct Ready<'a> {
    new: &'a NewNode,
    text: String,
    session: Option<String>,
    folders: Vec<String>,
    state: State,
}

impl Ready<'_> {
    pub(crate) fn new(new: &NewNode) -> Result<Ready<'_>, Error> {
        check_mark(&new.by)?;
        has_text("this", &new.text)?;
        check_things(&new.things)?;
        check_things(&new.finds.iter().map(|f| f.thing.clone()).collect::<Vec<_>>())?;
        if !new.finds.is_empty() && new.kind != Kind::Fact {
            return wrong("Only a fact can bring leads, since what an item or a hint is about counts as followed.");
        }
        let state = match new.kind {
            Kind::Goal | Kind::Criterion => return wrong("Only the user sets a goal and its criteria, with a new task."),
            Kind::Item | Kind::Hint => State::Open,
            Kind::Fact => State::Reported,
            Kind::Digest => State::Kept,
        };
        let (folders, session) = (folders(known(&new.text, new.from_others, &new.folders))?, new.session.as_deref().map(clean));
        Ok(Ready { new, text: clean(&new.text), session, folders, state })
    }

    pub(crate) fn save(&self, w: &mut Work, task: &Task) -> Result<NodeId, Error> {
        let (new, id) = (self.new, task.id());
        // The reason for a later state may have come from more folders.
        let sql = "SELECT id, kind = $3 AND text = $4 AND (from_others OR NOT $5) AND folders @> $6 FROM goal_nodes
                   WHERE task = $1 AND by = $2";
        let found = w.rows(sql, &[&id.0, &new.by, &new.kind.name(), &self.text, &new.from_others, &self.folders])?;
        if let Some(r) = found.first() {
            // Somebody may have meant another one, which must not be lost.
            if !r.get::<_, bool>(1) {
                return wrong(format!("Something else has the mark {}.", new.by));
            }
            let node = NodeId(r.get(0));
            if self.connect(w, id, node)? {
                note(w, id, &task.who, "linked", Some(node), "")?;
            }
            return Ok(node);
        }
        let sql = "INSERT INTO goal_nodes(task, by, kind, state, text, from_others, folders, session)
                   VALUES($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id";
        let (kind, state) = (new.kind.name(), self.state.name());
        let added = w.rows(sql, &[&id.0, &new.by, &kind, &state, &self.text, &new.from_others, &self.folders, &self.session])?;
        let node = NodeId(added[0].get(0));
        self.connect(w, id, node)?;
        note(w, id, &task.who, "added", Some(node), kind)?;
        Ok(node)
    }

    /// False if all of its links and things were there already.
    fn connect(&self, w: &mut Work, task: TaskId, node: NodeId) -> Result<bool, Error> {
        // Said again, this can be older than what `about` said since.
        let mut is_new = map(w, task, node, &self.new.things, false)?;
        for (what, to) in &self.new.links {
            is_new |= connect(w, task, node, *what, *to)?;
        }
        is_new |= found(w, task, node, &self.new.finds, false)?.1;
        is_new |= rests_on(w, task, node, &self.new.calls)?;
        for b in &self.new.brought {
            let sql = "INSERT INTO goal_brought(task, node, what, id, sha256, line) VALUES($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING";
            is_new |= w.run(sql, &[&task.0, &node.0, &clean(&b.what), &clean(&b.id), &b.sha256, &clean(&b.line)])? > 0;
        }
        Ok(is_new)
    }
}
