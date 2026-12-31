//! Gives each work item to one worker, for a time that they renew. All times are those of the database.

use crate::graph::{change, Ready, Said};
use crate::meter::locked;
use crate::types::*;
use crate::{clean, lock, lock_graph, mark, note, Task};
use misan_database::{Error, Work};
use misan_harness::choices::After;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// After this many workers who began an item and were not heard of again, it is blocked. It could be what crashes them.
const TRIES: i64 = 3;

/// The change that a session began at an item. Its words are the session. It is news for nobody.
pub(crate) const BEGUN: &str = "begun";

/// One who works on items, one at a time.
pub struct Worker {
    task: Task,
    /// Of this one worker, so that it knows its own claim when it asks again.
    mark: String,
}

/// An item that a worker has. It is not given back by itself: whoever crashes counts as one who tried, once their time is over.
#[derive(Debug)]
pub struct Claim {
    task: Task,
    item: NodeId,
    id: String,
    session: Option<String>,
    /// What is known so far of how it goes, for the log of choices.
    went: Mutex<After>,
}

impl std::fmt::Debug for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Task {} by {}", self.id(), self.who())
    }
}

impl Task {
    /// A new worker of this name. Another one of the same name shares nothing with it.
    pub fn worker(&self, name: &str) -> Result<Worker, Error> {
        Ok(Worker { task: Task::new(self.view().clone(), name), mark: mark()? })
    }

    /// Opens the items again whose workers let their time run out. [`Worker::take`] does it too, so this is for when nobody asks
    /// for work.
    pub fn free_run_out(&self) -> Result<(), Error> {
        self.db().work(|w| if lock(w, self.id())?.has_ended() { Ok(()) } else { free_run_out(w, self) })
    }

    /// The same at once for all items, by a program that just took over the task. Whoever had them is gone with the program before it, so
    /// nobody has to wait for their time. Each counts as one who tried.
    pub(crate) fn free_left_behind(&self) -> Result<(), Error> {
        self.once(|w| if lock(w, self.id())?.has_ended() { Ok(()) } else { free(w, self, true) })
    }
}

/// Opens the items again whose workers let their time run out.
fn free_run_out(w: &mut Work, task: &Task) -> Result<(), Error> {
    free(w, task, false)
}

fn free(w: &mut Work, task: &Task, all: bool) -> Result<(), Error> {
    let sql = "UPDATE goal_claims SET holder = NULL, until = NULL, tries = tries + 1
               WHERE task = $1 AND holder IS NOT NULL AND ($2 OR until < clock_timestamp()) RETURNING item, tries";
    for r in w.rows(sql, &[&task.id().0, &all])? {
        let (item, tries) = (NodeId(r.get(0)), r.get::<_, i64>(1));
        note(w, task.id(), task.who(), "ran out", Some(item), "")?;
        let (state, why) = match tries {
            TRIES.. => (State::Blocked, Said::plain(&format!("{tries} workers began this, and none of them was heard of again."))),
            _ => (State::Open, Said::plain("")),
        };
        change(w, task, item, state, &why)?;
    }
    Ok(())
}

/// Somebody else gave the item another state. Opened again on purpose, it has all its tries again.
pub(crate) fn take_away(w: &mut Work, item: NodeId, state: State) -> Result<(), Error> {
    let sql = "UPDATE goal_claims SET holder = NULL, until = NULL, ended = NULL, tries = CASE WHEN $2 THEN 0 ELSE tries END
               WHERE item = $1";
    w.run(sql, &[&item.0, &(state == State::Open)]).map(|_| ())
}

/// The task ends, so what is under way is open again for when it goes on.
pub(crate) fn give_back_all(w: &mut Work, task: TaskId) -> Result<(), Error> {
    w.run("UPDATE goal_claims SET holder = NULL, until = NULL WHERE task = $1 AND holder IS NOT NULL", &[&task.0])?;
    let sql = "UPDATE goal_nodes SET state = 'open', changed = clock_timestamp() WHERE task = $1 AND state = 'claimed'";
    w.run(sql, &[&task.0]).map(|_| ())
}

/// What is known about an item before anybody is chosen for it. Only numbers and names, since its text stays where it is.
pub(crate) fn known(task: &Task, item: NodeId) -> Result<serde_json::Value, Error> {
    let downs = task.view().times_down(item)?;
    let sql = "SELECT octet_length(n.text)::bigint, coalesce(c.tries, 0), c.session IS NOT NULL,
                   (SELECT who FROM goal_events e WHERE e.task = n.task AND e.node = n.id ORDER BY e.id LIMIT 1)
               FROM goal_nodes n LEFT JOIN goal_claims c ON c.item = n.id WHERE n.task = $1 AND n.id = $2";
    let rows = task.db().look(|w| w.rows(sql, &[&task.id().0, &item.0]))?;
    let Some(r) = rows.first() else { return Ok(serde_json::json!({})) };
    let (bytes, lost, goes_on, by) = (r.get::<_, i64>(0), r.get::<_, i64>(1), r.get::<_, bool>(2), r.get::<_, Option<String>>(3));
    // `goes_on` is whether somebody had it before, whose session the next one goes on in.
    Ok(serde_json::json!({"bytes": bytes, "written_by": by, "turned_down": downs, "lost": lost, "goes_on": goes_on}))
}

impl Worker {
    /// Takes the open item that was added first, for this time, if there is one and the task runs. One that comes after something that isn't done
    /// yet has to wait ([`Graph::waits_for`]). A worker that has one
    /// already gets that one again, so asking twice takes no second one.
    ///
    /// Name in `not` what this worker may not do or has to wait with, such as an item from a folder that isn't cleared for them, or
    /// one that they gave back since their service was away. It is left for others.
    pub fn take(&self, time: Duration, not: &[NodeId]) -> Result<Option<Claim>, Error> {
        self.takes(time, not, None)
    }

    /// The same for just this item, if it is still open.
    pub(crate) fn take_this(&self, time: Duration, item: NodeId) -> Result<Option<Claim>, Error> {
        self.takes(time, &[], Some(item))
    }

    fn takes(&self, time: Duration, not: &[NodeId], only: Option<NodeId>) -> Result<Option<Claim>, Error> {
        let (new, task, only) = (mark()?, &self.task, only.map(|n| n.0));
        let not: Vec<i64> = not.iter().map(|n| n.0).collect();
        self.task.db().work(|w| {
            if lock(w, task.id())? != TaskState::Running {
                return Ok(None);
            }
            let claim = |item, id, session| Ok(Some(Claim { task: task.clone(), item: NodeId(item), id, session, went: Mutex::default() }));
            let sql = "UPDATE goal_claims SET until = clock_timestamp() + $3 * INTERVAL '1 second'
                       WHERE task = $1 AND holder = $2 RETURNING item, id, session";
            if let Some(r) = w.rows(sql, &[&task.id().0, &self.mark, &time.as_secs_f64()])?.first() {
                return claim(r.get(0), r.get(1), r.get(2));
            }
            free_run_out(w, task)?;
            let sql = "SELECT id FROM goal_nodes i WHERE task = $1 AND kind = 'item' AND state = 'open' AND id <> ALL($2) AND ($3::bigint IS NULL OR id = $3)
                       AND NOT EXISTS(SELECT 1 FROM goal_links l JOIN goal_nodes n ON n.task = l.task AND n.id = l.to_id
                           WHERE l.task = $1 AND l.from_id = i.id AND l.what = 'after'
                           AND (n.kind, n.state) NOT IN (('item', 'done'), ('fact', 'reported'), ('fact', 'counts')))
                       ORDER BY id LIMIT 1";
            let Some(item) = w.rows(sql, &[&task.id().0, &not, &only])?.first().map(|r| r.get::<_, i64>(0)) else { return Ok(None) };
            let sql = "INSERT INTO goal_claims(item, task, id, holder, until)
                       VALUES($1, $2, $3, $4, clock_timestamp() + $5 * INTERVAL '1 second')
                       ON CONFLICT (item) DO UPDATE
                       SET id = excluded.id, holder = excluded.holder, until = excluded.until, ended = NULL
                       RETURNING session";
            let session = w.rows(sql, &[&item, &task.id().0, &new, &self.mark, &time.as_secs_f64()])?[0].get(0);
            // No word of it to others, since nothing changed for the planner.
            let sql = "UPDATE goal_nodes SET state = 'claimed', changed = clock_timestamp() WHERE task = $1 AND id = $2";
            w.run(sql, &[&task.id().0, &item])?;
            claim(item, new.clone(), session)
        })
    }
}

impl Claim {
    pub fn item(&self) -> NodeId {
        self.item
    }

    /// The saved session of whoever had the item before. Go on in it, so that nothing that was done is done again.
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// Nobody else ever has the same. The choice of who does the item is noted by it.
    pub(crate) fn mark(&self) -> &str {
        &self.id
    }

    pub(crate) fn went(&self) -> MutexGuard<'_, After> {
        locked(&self.went)
    }

    fn lost(&self) -> Error {
        Error::Taken(format!("work item {}", self.item))
    }

    /// Keeps it from now on for this time. False if it is no longer ours, and then the worker has to stop before its next call.
    pub fn renew(&self, time: Duration) -> Result<bool, Error> {
        let sql = "UPDATE goal_claims SET until = clock_timestamp() + $3 * INTERVAL '1 second'
                   WHERE item = $1 AND id = $2 AND holder IS NOT NULL";
        self.task.db().work(|w| {
            // An ended task has no claims, and its rows can't be written.
            lock(w, self.task.id())?;
            Ok(w.run(sql, &[&self.item.0, &self.id, &time.as_secs_f64()])? > 0)
        })
    }

    /// The item is still ours. Everything that a worker writes begins with this, so one that was only slow writes nothing over
    /// whoever took over.
    fn is_ours(&self, w: &mut Work) -> Result<(), Error> {
        lock_graph(w, self.task.id())?;
        let sql = "SELECT 1 FROM goal_claims WHERE item = $1 AND id = $2 AND holder IS NOT NULL";
        if w.rows(sql, &[&self.item.0, &self.id])?.is_empty() { Err(self.lost()) } else { Ok(()) }
    }

    /// Says in which saved session the item is worked on. Do that before the first request, so that another worker can go on in
    /// it after a crash.
    pub fn begin(&self, session: &str) -> Result<(), Error> {
        let session = clean(session);
        self.task.db().work(|w| {
            self.is_ours(w)?;
            w.run("UPDATE goal_claims SET session = $2 WHERE item = $1", &[&self.item.0, &session])?;
            // The next try takes its place there, and who does that wants to know what this one did.
            note(w, self.task.id(), self.task.who(), BEGUN, Some(self.item), &session)
        })
    }

    /// Adds what the worker found. It stays, whatever becomes of them.
    pub fn add(&self, new: &NewNode) -> Result<NodeId, Error> {
        let ready = Ready::new(new)?;
        self.task.db().work(|w| {
            self.is_ours(w)?;
            ready.save(w, &self.task)
        })
    }

    /// The worker is done with the item, in one way or another. The reason mostly is a text of the worker, so say with it what they
    /// had read.
    pub fn end(&self, how: Left, why: impl Into<Words>) -> Result<(), Error> {
        let why = Said::new(why.into())?;
        let state = match how {
            Left::Done => State::Done,
            Left::Reported => State::Reported,
            Left::Blocked => State::Blocked,
            Left::OutOfSteps => State::OutOfSteps,
            Left::Stopped => State::Stopped,
            Left::Open => State::Open,
        };
        self.task.once(|w| {
            // Said twice, such as after the line was away, it is done once.
            let sql = "SELECT 1 FROM goal_claims WHERE item = $1 AND id = $2 AND ended = $3";
            if !w.rows(sql, &[&self.item.0, &self.id, &state.name()])?.is_empty() {
                return Ok(());
            }
            self.is_ours(w)?;
            let sql = "UPDATE goal_claims SET holder = NULL, until = NULL, tries = 0, ended = $2 WHERE item = $1";
            w.run(sql, &[&self.item.0, &state.name()])?;
            change(w, &self.task, self.item, state, &why)
        })
    }
}

/// Whoever has a claim writes by it, also what isn't about their item, and all others while the task goes on.
pub(crate) fn may_write(w: &mut Work, task: TaskId, claim: Option<&Claim>) -> Result<(), Error> {
    match claim {
        Some(claim) => claim.is_ours(w),
        None => lock_graph(w, task).map(drop),
    }
}
