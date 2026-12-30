//! Goals of the user, and the graph of the work for them: goals, work items, facts and hints, with the things that they are about.
//!
//! - **The database enforces the rules** (`tables.rs`): which states a node can have, that nothing links to another task, and
//!   that the graph of a task that has ended stays as it is.
//! - **Tasks** wait in a queue ([`Goals::start_next`]). A later one can read the graph of an earlier one ([`Task::earlier`]).
//! - **Work items** are claimed by one worker each, for a time that they renew ([`Worker::take`]). The item of one that crashed
//!   becomes free again.
//! - **Every change** is noted and wakes those who listen to [`CHANNEL`]. Whoever was away reads what they missed
//!   ([`Task::news`]).
//! - **Goal mode** lets one agent work on a task until it ends, with its tools, limits, checks and budget ([`Goals::mode`]).
//!
//! The graph is data. Nothing in it is a yes to anything, and to a model it comes as the text of others. Programs call this for the
//! user. What a tool of a model may do with it is up to that tool.
//!
//! All of it waits for the database, so async code calls it on a thread of its own.

mod calls;
mod claims;
mod digest;
mod engine;
mod forbids;
mod frozen;
mod graph;
mod measure;
mod meter;
mod mode;
mod overview;
mod planner;
mod proof;
mod queue;
mod report;
mod search;
mod tables;
mod tools;
mod types;
mod worker;

pub use claims::{Claim, Worker};
pub use digest::{shorten, Part, Writer, QUIET};
pub use measure::Counted;
pub use proof::{Came, Proofs, Prover, Tried};
pub use graph::{Earlier, Task, View, CHANNEL};
pub use misan_database::Error;
pub use meter::{wrap_up_most, wrap_up_tokens};
pub use mode::{Looked, Mode, Proves};
pub use queue::Running;
pub use report::Report;
pub use search::{Find, Found, Step};
pub use tools::Tools;
pub use types::*;

use misan_database::{Database, Work};
use std::time::Duration;

/// How long a deletion waits until the text is gone from the files too. The rest happens after it.
const CLEAN: Duration = Duration::from_secs(5);

/// All tasks of a database. Copies share its line.
#[derive(Clone)]
pub struct Goals {
    db: Database,
}

impl Goals {
    /// Makes the tables if they aren't there. Tasks of a program that is gone are paused, since they go on only when the user
    /// says so.
    pub fn open(db: &Database) -> Result<Goals, Error> {
        db.migrate("goals", tables::STEPS)?;
        let goals = Goals { db: db.clone() };
        goals.pause_left_behind()?;
        Ok(goals)
    }

    /// Adds a task to the end of the queue. Only the user sets goals, so no tool of a model may lead here.
    pub fn add(&self, new: &NewTask) -> Result<TaskId, Error> {
        graph::add_task(&self.db, new)
    }

    /// All tasks, the oldest first.
    pub fn tasks(&self) -> Result<Vec<TaskInfo>, Error> {
        self.db.look(|w| graph::infos(w, None))
    }

    /// One to work on, if it is there. What changes through it is noted under this name, such as `planner`.
    pub fn task(&self, id: TaskId, who: &str) -> Result<Option<Task>, Error> {
        Ok(self.earlier(id)?.map(|view| Task::new(view, who)))
    }

    /// One to read only.
    pub fn earlier(&self, id: TaskId) -> Result<Option<Earlier>, Error> {
        let is_there = !self.db.look(|w| graph::infos(w, Some(id)))?.is_empty();
        Ok(is_there.then(|| View::new(&self.db, id)))
    }

    /// Deletes a task with all that belongs to it, also from the files of the database. One that isn't there is no error.
    pub fn delete(&self, id: TaskId) -> Result<(), Error> {
        self.db.work(|w| {
            match w.rows("SELECT state FROM goal_tasks WHERE id = $1 FOR UPDATE", &[&id.0])?.first() {
                Some(r) if r.get::<_, &str>(0) == TaskState::Running.name() => {
                    return Err(Error::Other(format!("Task {id} runs. Stop it before you delete it.")));
                }
                None => return Ok(()),
                _ => {}
            }
            w.run("DELETE FROM goal_tasks WHERE id = $1", &[&id.0])?;
            w.deleted_from(&tables::TEXTS)
        })?;
        self.db.clean_up(CLEAN);
        Ok(())
    }
}

fn wrong<T>(why: impl Into<String>) -> Result<T, Error> {
    Err(Error::Other(why.into()))
}

/// A mark that nobody else has.
fn mark() -> Result<String, Error> {
    let n = getrandom::u64().and_then(|a| Ok((a, getrandom::u64()?)));
    n.map(|(a, b)| format!("{a:016x}{b:016x}")).or_else(|e| wrong(format!("No random numbers: {e}")))
}

/// PostgreSQL can't keep a zero in a text.
fn clean(text: &str) -> String {
    text.replace('\0', "\u{fffd}")
}

/// The state of a task, which then stays as it is until this step of work ends. Every step that changes something begins with
/// this. So only one at a time changes a task, none waits for another in a circle, and the numbers of changes grow in the order
/// in which they are saved: whoever has read up to one number has missed none before it.
fn lock(w: &mut Work, task: TaskId) -> Result<TaskState, Error> {
    let found = w.rows("SELECT state FROM goal_tasks WHERE id = $1 FOR NO KEY UPDATE", &[&task.0])?;
    found.first().map_or_else(|| wrong(format!("There is no task {task}.")), |r| TaskState::of(r.get(0)))
}

/// The same for what changes the graph.
fn lock_graph(w: &mut Work, task: TaskId) -> Result<TaskState, Error> {
    let state = lock(w, task)?;
    if state.has_ended() { wrong(format!("Task {task} has ended ({state}), so nothing in it can change.")) } else { Ok(state) }
}

/// Notes a change, and wakes others once it is saved.
fn note(w: &mut Work, task: TaskId, who: &str, what: &str, node: Option<NodeId>, words: &str) -> Result<(), Error> {
    let sql = "INSERT INTO goal_events(task, who, what, node, words) VALUES($1, $2, $3, $4, $5)";
    w.run(sql, &[&task.0, &who, &what, &node.map(|n| n.0), &words])?;
    w.wake(CHANNEL, &task.to_string())
}
