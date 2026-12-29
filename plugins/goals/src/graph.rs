//! Reads and changes the graph of one task.

use crate::types::*;
use crate::{claims, clean, lock, lock_graph, note, wrong};
use misan_database::{Database, Error, Row, Work};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Listen to this for changes ([`Database::listen`]). The word that comes is the number of the task.
pub const CHANNEL: &str = "goals";

fn seconds(time: Duration) -> i64 {
    let whole = time.as_secs().saturating_add(u64::from(time.subsec_nanos() > 0));
    i64::try_from(whole).unwrap_or(i64::MAX)
}

/// Under a changed name, nobody would notice that a model may not see what is in this folder.
fn folder(path: &Path) -> Result<String, Error> {
    let text = path.to_str().filter(|t| !t.contains('\0'));
    text.map_or_else(|| wrong(format!("The name of this folder can't be saved: {}", path.display())), |t| Ok(t.into()))
}

fn has_text(what: &str, text: &str) -> Result<(), Error> {
    if text.trim().is_empty() { wrong(format!("There is no text for {what}.")) } else { Ok(()) }
}

/// A mark is the key of an index, which takes only short ones.
fn check_mark(by: &str) -> Result<(), Error> {
    if by.is_empty() || by.len() > 200 || by.contains('\0') { wrong("A mark needs 1 to 200 bytes, and no zero.") } else { Ok(()) }
}

fn check(new: &NewTask) -> Result<(), Error> {
    check_mark(&new.by)?;
    has_text("the title", &new.title)?;
    if new.goals.is_empty() {
        return wrong("A task needs a goal.");
    }
    for (text, proof) in &new.goals {
        has_text("a goal", text)?;
        match proof {
            Proof::Check { tool, command, time } => {
                has_text("the tool of a check", tool)?;
                has_text("the command of a check", command)?;
                // It would run as another command than the user gave.
                if tool.contains('\0') || command.contains('\0') || time.is_zero() {
                    return wrong("A check needs a time, and a command without a zero.");
                }
            }
            Proof::Measure { pattern, percent } => {
                has_text("the pattern of a number", pattern)?;
                if pattern.contains('\0') || !(1..=100).contains(percent) {
                    return wrong("A share is 1 to 100 percent, of a pattern without a zero.");
                }
            }
            Proof::Look => {}
        }
    }
    let b = &new.budget;
    if b.rounds == 0 || b.tokens == 0 || b.time.is_zero() { wrong("A budget can't be 0.") } else { Ok(()) }
}

pub(crate) fn add_task(db: &Database, new: &NewTask) -> Result<TaskId, Error> {
    check(new)?;
    let (project, title) = (clean(&new.project), clean(&new.title));
    let reads: Vec<i64> = new.reads.iter().map(|t| t.0).collect();
    let texts: Vec<String> = new.goals.iter().map(|(t, _)| clean(t)).collect();
    let tokens = i64::try_from(new.budget.tokens).unwrap_or(i64::MAX);
    let (rounds, time) = (i64::from(new.budget.rounds), seconds(new.budget.time));
    db.work(|w| {
        let sql = "INSERT INTO goal_tasks(by, project, title, budget_rounds, budget_tokens, budget_seconds, reads)
                   VALUES($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (by) DO NOTHING RETURNING id";
        let added = w.rows(sql, &[&new.by, &project, &title, &rounds, &tokens, &time, &reads])?;
        let Some(id) = added.first().map(|r| TaskId(r.get(0))) else {
            // Somebody may have meant another task, which must not be lost.
            let sql = "SELECT id FROM goal_tasks t WHERE by = $1 AND project = $2 AND title = $3
                       AND $4 = ARRAY(SELECT text FROM goal_nodes WHERE task = t.id AND kind = 'goal' ORDER BY id)";
            let same = w.rows(sql, &[&new.by, &project, &title, &texts])?;
            let taken = || wrong(format!("There is another task with the mark {}.", new.by));
            return same.first().map_or_else(taken, |r| Ok(TaskId(r.get(0))));
        };
        let missing = "SELECT r FROM unnest($1::bigint[]) r WHERE r = $2 OR NOT EXISTS(SELECT 1 FROM goal_tasks WHERE id = r)";
        if let Some(r) = w.rows(missing, &[&reads, &id.0])?.first() {
            return wrong(format!("There is no earlier task {}.", r.get::<_, i64>(0)));
        }
        for (n, ((_, proof), text)) in new.goals.iter().zip(&texts).enumerate() {
            let sql = "INSERT INTO goal_nodes(task, by, kind, state, text) VALUES($1, $2, 'goal', 'open', $3) RETURNING id";
            let node: i64 = w.rows(sql, &[&id.0, &format!("goal {n}"), text])?[0].get(0);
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
            };
            let sql = "INSERT INTO goal_proofs(task, node, kind, tool, command, seconds, pattern, percent)
                       VALUES($1, $2, $3, $4, $5, $6, $7, $8)";
            w.run(sql, &[&id.0, &node, &kind, &tool, &command, &time, &pattern, &percent])?;
        }
        note(w, id, "user", "added", None, "")?;
        Ok(id)
    })
}

/// All tasks, or this one if it is there.
pub(crate) fn infos(w: &mut Work, one: Option<TaskId>) -> Result<Vec<TaskInfo>, Error> {
    let sql = "SELECT id, project, title, state, why, budget_rounds, budget_tokens, budget_seconds, reads, made, began, ended
               FROM goal_tasks WHERE $1::bigint IS NULL OR id = $1 ORDER BY id";
    let info = |r: &Row| {
        let budget = Budget {
            rounds: r.get::<_, i64>(5).try_into().unwrap_or(u32::MAX),
            tokens: r.get::<_, i64>(6).unsigned_abs(),
            time: Duration::from_secs(r.get::<_, i64>(7).unsigned_abs()),
        };
        let reads = r.get::<_, Vec<i64>>(8).into_iter().map(TaskId).collect();
        Ok(TaskInfo {
            id: TaskId(r.get(0)),
            project: r.get(1),
            title: r.get(2),
            state: TaskState::of(r.get(3))?,
            why: r.get(4),
            budget,
            reads,
            made: r.get(9),
            began: r.get(10),
            ended: r.get(11),
        })
    };
    w.rows(sql, &[&one.map(|t| t.0)])?.iter().map(info).collect()
}

/// The nodes of a task, or this one if it is there.
fn nodes(w: &mut Work, task: TaskId, one: Option<NodeId>) -> Result<Vec<Node>, Error> {
    let sql = "SELECT n.id, n.kind, n.state, n.text, n.why, n.from_others, n.folders, n.session, n.made, n.changed,
                   p.kind, p.tool, p.command, p.seconds, p.pattern, p.percent
               FROM goal_nodes n LEFT JOIN goal_proofs p ON p.task = n.task AND p.node = n.id
               WHERE n.task = $1 AND ($2::bigint IS NULL OR n.id = $2) ORDER BY n.id";
    let node = |r: &Row| {
        let proof = match r.get::<_, Option<&str>>(10) {
            None => None,
            Some("check") => {
                let time = Duration::from_secs(r.get::<_, i64>(13).unsigned_abs());
                Some(Proof::Check { tool: r.get(11), command: r.get(12), time })
            }
            Some("measure") => Some(Proof::Measure { pattern: r.get(14), percent: r.get::<_, i64>(15).try_into().unwrap_or(100) }),
            Some("look") => Some(Proof::Look),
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
            folders: r.get::<_, Vec<String>>(6).into_iter().map(PathBuf::from).collect(),
            session: r.get(7),
            made: r.get(8),
            changed: r.get(9),
            proof,
        })
    };
    w.rows(sql, &[&task.0, &one.map(|n| n.0)])?.iter().map(node).collect()
}

fn changes(rows: Vec<Row>) -> Vec<Change> {
    let one = |r: &Row| {
        let node = r.get::<_, Option<i64>>(3).map(NodeId);
        Change { id: r.get(0), who: r.get(1), what: r.get(2), node, words: r.get(4), at: r.get(5) }
    };
    rows.iter().map(one).collect()
}

/// A task to read. Whatever is asked through it, the database would refuse to change anything.
#[derive(Clone)]
pub struct View {
    db: Database,
    id: TaskId,
}

impl View {
    pub(crate) fn new(db: &Database, id: TaskId) -> View {
        View { db: db.clone(), id }
    }

    pub fn info(&self) -> Result<TaskInfo, Error> {
        let found = self.db.look(|w| infos(w, Some(self.id)))?.pop();
        found.map_or_else(|| wrong(format!("There is no task {}.", self.id)), Ok)
    }

    pub fn graph(&self) -> Result<Graph, Error> {
        self.db.look(|w| {
            let nodes = nodes(w, self.id, None)?;
            let sql = "SELECT from_id, what, to_id FROM goal_links WHERE task = $1 ORDER BY from_id, to_id, what";
            let link = |r: &Row| Ok(Link { from: NodeId(r.get(0)), what: What::of(r.get(1))?, to: NodeId(r.get(2)) });
            let links = w.rows(sql, &[&self.id.0])?.iter().map(link).collect::<Result<_, Error>>()?;
            let sql = "SELECT t.id, t.what, t.name, a.node, a.hash FROM goal_things t JOIN goal_about a ON a.task = t.task AND a.thing = t.id
                       WHERE t.task = $1 ORDER BY t.id, a.node";
            let (mut things, mut last): (Vec<Thing>, _) = (vec![], None);
            for r in w.rows(sql, &[&self.id.0])? {
                if last.replace(r.get::<_, i64>(0)) != Some(r.get(0)) {
                    things.push(Thing { what: r.get(1), name: r.get(2), by: vec![] });
                }
                if let Some(t) = things.last_mut() {
                    t.by.push((NodeId(r.get(3)), r.get(4)));
                }
            }
            Ok(Graph { nodes, links, things })
        })
    }

    pub fn node(&self, id: NodeId) -> Result<Option<Node>, Error> {
        Ok(self.db.look(|w| nodes(w, self.id, Some(id)))?.pop())
    }

    /// What changed after the change with this number.
    pub fn events(&self, after: i64) -> Result<Vec<Change>, Error> {
        let sql = "SELECT id, who, what, node, words, at FROM goal_events WHERE task = $1 AND id > $2 ORDER BY id";
        self.db.look(|w| w.rows(sql, &[&self.id.0, &after])).map(changes)
    }
}

/// A task to work on.
#[derive(Clone)]
pub struct Task {
    view: View,
    who: String,
}

impl Task {
    pub(crate) fn new(view: View, who: &str) -> Task {
        Task { view, who: clean(who) }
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

    /// One of the earlier tasks that the user let this one read.
    pub fn earlier(&self, id: TaskId) -> Result<Option<View>, Error> {
        let is_named = self.view.info()?.reads.contains(&id);
        let is_there = is_named && !self.db().look(|w| infos(w, Some(id)))?.is_empty();
        Ok(is_there.then(|| View::new(self.db(), id)))
    }

    /// Adds an item, a fact or a hint.
    pub fn add(&self, new: &NewNode) -> Result<NodeId, Error> {
        let ready = Ready::new(new)?;
        self.db().work(|w| {
            lock_graph(w, self.id())?;
            ready.save(w, self)
        })
    }

    /// Changes the state of a node. Not to proven, since a goal only closes through its proof, and not to claimed, which is up to
    /// [`Worker::take`](crate::Worker::take). A fact that is withdrawn or turned down needs a reason, and opens the goals again
    /// that it supports. A worker loses their item.
    pub fn set(&self, id: NodeId, state: State, why: &str) -> Result<(), Error> {
        let why = clean(why);
        match state {
            State::Proven => return wrong("A goal only closes through its proof."),
            State::Claimed => return wrong("Only a worker claims an item."),
            State::Withdrawn | State::TurnedDown => has_text("the reason", &why)?,
            _ => {}
        }
        self.db().work(|w| {
            lock_graph(w, self.id())?;
            let found = w.rows("SELECT state, why FROM goal_nodes WHERE task = $1 AND id = $2", &[&self.id().0, &id.0])?;
            let Some(old) = found.first() else { return no_node(self.id(), id) };
            if (old.get::<_, &str>(0), old.get::<_, &str>(1)) == (state.name(), &why) {
                return Ok(());
            }
            change(w, self, id, state, &why)?;
            claims::take_away(w, id, state)?;
            if !matches!(state, State::Withdrawn | State::TurnedDown) {
                return Ok(());
            }
            // Over all that it led to, such as an item that is a part of the goal.
            let sql = "WITH RECURSIVE led(id) AS (
                           SELECT $2::bigint UNION SELECT l.to_id FROM goal_links l JOIN led ON l.from_id = led.id
                           WHERE l.task = $1 AND l.what IN ('supports', 'part_of'))
                       SELECT n.id FROM goal_nodes n JOIN led ON n.id = led.id WHERE n.state = 'proven' ORDER BY n.id";
            for r in w.rows(sql, &[&self.id().0, &id.0])? {
                change(w, self, NodeId(r.get(0)), State::Open, &format!("What it rested on is gone ({id}): {why}"))?;
            }
            Ok(())
        })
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

    /// Says what a node is about. With a checksum, whoever wrote the node looked at this version.
    pub fn about(&self, node: NodeId, things: &[Pointer]) -> Result<(), Error> {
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
        self.db().work(|w| {
            lock_graph(w, self.id())?;
            has_node(w, self.id(), node)?;
            let mut changed = 0;
            for t in things {
                let add = "INSERT INTO goal_things(task, what, name) VALUES($1, $2, $3) ON CONFLICT DO NOTHING";
                w.run(add, &[&self.id().0, &t.what, &t.name])?;
                let sql = "INSERT INTO goal_about AS a (task, node, thing, hash)
                           SELECT task, $2, id, $5 FROM goal_things WHERE task = $1 AND what = $3 AND name = $4
                           ON CONFLICT (task, node, thing) DO UPDATE SET hash = excluded.hash
                           WHERE excluded.hash IS NOT NULL AND a.hash IS DISTINCT FROM excluded.hash";
                changed += w.run(sql, &[&self.id().0, &node.0, &t.what, &t.name, &t.sum])?;
            }
            if changed > 0 { note(w, self.id(), &self.who, "map", Some(node), "") } else { Ok(()) }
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
        self.db().work(|w| match lock_graph(w, self.id())? {
            TaskState::Paused => Ok(()),
            _ => self.become_(w, TaskState::Paused, &why),
        })
    }

    /// The user says to go on, also with one that has ended. It waits in the queue at its old place.
    pub fn go_on(&self) -> Result<(), Error> {
        self.db().work(|w| match lock(w, self.id())? {
            TaskState::Waiting | TaskState::Running => Ok(()),
            _ => self.become_(w, TaskState::Waiting, ""),
        })
    }

    /// The user ends it.
    pub fn stop(&self) -> Result<(), Error> {
        self.end(&End::Stopped)
    }

    /// Ends the task, and its graph stays as it is from then on. Items that workers have are open again, for when it goes on.
    /// It is done only with no goal left open.
    pub fn end(&self, end: &End) -> Result<(), Error> {
        self.db().work(|w| self.end_in(w, end))
    }

    pub(crate) fn end_in(&self, w: &mut Work, end: &End) -> Result<(), Error> {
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
            let sql = "SELECT id FROM goal_nodes WHERE task = $1 AND kind = 'goal' AND state = 'open' ORDER BY id LIMIT 1";
            if let Some(r) = w.rows(sql, &[&self.id().0])?.first() {
                return wrong(format!("The goal {} is still open.", r.get::<_, i64>(0)));
            }
        }
        claims::give_back_all(w, self.id())?;
        self.become_(w, state, &why)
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

pub(crate) fn change(w: &mut Work, task: &Task, id: NodeId, state: State, why: &str) -> Result<(), Error> {
    let sql = "UPDATE goal_nodes SET state = $3, why = $4, changed = clock_timestamp() WHERE task = $1 AND id = $2";
    w.run(sql, &[&task.id().0, &id.0, &state.name(), &why])?;
    note(w, task.id(), &task.who, state.name(), Some(id), why)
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
        let state = match new.kind {
            Kind::Goal => return wrong("Only the user sets a goal, with a new task."),
            Kind::Item | Kind::Hint => State::Open,
            Kind::Fact => State::Reported,
            Kind::Digest => State::Kept,
        };
        let folders = new.folders.iter().map(|f| folder(f)).collect::<Result<_, _>>()?;
        Ok(Ready { new, text: clean(&new.text), session: new.session.as_deref().map(clean), folders, state })
    }

    pub(crate) fn save(&self, w: &mut Work, task: &Task) -> Result<NodeId, Error> {
        let (new, id) = (self.new, task.id());
        let sql = "SELECT id, kind = $3 AND text = $4 FROM goal_nodes WHERE task = $1 AND by = $2";
        if let Some(r) = w.rows(sql, &[&id.0, &new.by, &new.kind.name(), &self.text])?.first() {
            // Somebody may have meant another one, which must not be lost.
            let is_same = r.get(1);
            return if is_same { Ok(NodeId(r.get(0))) } else { wrong(format!("Something else has the mark {}.", new.by)) };
        }
        let sql = "INSERT INTO goal_nodes(task, by, kind, state, text, from_others, folders, session)
                   VALUES($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id";
        let (kind, state) = (new.kind.name(), self.state.name());
        let added = w.rows(sql, &[&id.0, &new.by, &kind, &state, &self.text, &new.from_others, &self.folders, &self.session])?;
        let node = NodeId(added[0].get(0));
        for (what, to) in &new.links {
            connect(w, id, node, *what, *to)?;
        }
        note(w, id, &task.who, "added", Some(node), kind)?;
        Ok(node)
    }
}
