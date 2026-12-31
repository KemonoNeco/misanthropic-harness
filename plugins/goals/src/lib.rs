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
//! - **A planner and workers** do the same for work that is too long for one session ([`Goals::engine`]).
//! - **What the user types** about their goals goes through one place in all programs ([`Desk`]).
//!
//! The graph is data. Nothing in it is a yes to anything, and to a model it comes as the text of others. Programs call this for the
//! user. What a tool of a model may do with it is up to that tool.
//!
//! All of it waits for the database, so async code calls it on a thread of its own.

mod assess;
mod brought;
mod calls;
mod care;
mod claims;
mod desk;
mod digest;
mod elsewhere;
mod engine;
mod forbids;
mod frozen;
mod graph;
mod manager;
mod measure;
mod meter;
mod mode;
mod overview;
mod planner;
mod pool;
mod proof;
mod queue;
mod reading;
mod ran;
mod report;
mod search;
mod suggest;
mod tables;
mod talk;
mod tools;
mod types;
mod worker;

pub use brought::Brought;
pub use care::Tells;
pub use claims::{Claim, Worker};
pub use desk::{Desk, House, Limited, More, Order, Turn, Wanted};
pub use digest::{shorten, Part, Writer, QUIET};
pub use measure::Counted;
pub use proof::{Came, Proofs, Prover, Tried};
pub use engine::Engine;
pub use graph::{Earlier, Task, View, CHANNEL};
pub use misan_database::Error;
pub use meter::{wrap_up_most, wrap_up_tokens};
pub use mode::{Looked, Mode, Proves};
pub use pool::{WorkerInfo, WorkerState};
pub use queue::Running;
pub use reading::folders_in;
pub use report::Report;
pub use search::{Find, Found, Step};
pub use suggest::{suggest_criteria, Suggested};
pub use talk::Talks;
pub use tools::Tools;
pub use types::*;

use misan_database::{Database, Work};
use misan_harness::choices;
use misan_harness::decisions::{note_beside, Outcome, Outside};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How long a deletion waits until the text is gone from the files too. The rest happens after it.
const CLEAN: Duration = Duration::from_secs(5);

/// All tasks of a database. Copies share its line.
#[derive(Clone)]
pub struct Goals {
    db: Database,
    /// The checks that the user agreed to in this program. Kept nowhere else, so that nobody can write a yes for them.
    agreed: Arc<Mutex<HashMap<TaskId, Agreed>>>,
    /// The workers that the user paused or stopped in this program.
    held: pool::HeldWorkers,
    brings: brought::Brings,
}

/// What the user agreed to for a task: each a tool with a command. It holds as long as the task has not ended since.
struct Agreed {
    checks: Vec<(String, String)>,
    /// The last end of the task until then, by the number of the change.
    end: i64,
}

impl Goals {
    /// Where it is kept, for a plugin that has tables of its own beside.
    pub fn database(&self) -> &Database {
        &self.db
    }

    /// Makes the tables if they aren't there. Tasks of a program that is gone are paused, since they go on only when the user
    /// says so.
    pub fn open(db: &Database) -> Result<Goals, Error> {
        db.migrate("goals", tables::STEPS)?;
        let goals = Goals { db: db.clone(), agreed: Arc::default(), held: Arc::default(), brings: Arc::new([]) };
        goals.pause_left_behind()?;
        Ok(goals)
    }

    /// Adds a task to the end of the queue. Only the user sets goals, so a tool of a model may only lead here after they said yes to all of it in person
    /// ([`Talks`]). With it, they say yes to its checks
    /// ([`Goals::agree`]).
    pub fn add(&self, new: &NewTask) -> Result<TaskId, Error> {
        let id = graph::add_task(&self.db, new)?;
        let proofs = new.goals.iter().map(|(_, p)| p).chain(new.criteria.iter().map(|(_, c)| &c.proof));
        self.agree(id, &proofs.cloned().collect::<Vec<_>>())?;
        Ok(id)
    }

    /// The user says yes, in person, to these checks of a task, in these exact words. Until the task ends or the program does, the harness
    /// and the agents of the task run them in its folder without asking each time. Any other text is asked about as ever, and so is the same one
    /// in another session. What a rule of the user refuses or asks about, and what always asks, still does.
    ///
    /// A program calls it once the user says to go on with a task, with the checks that it showed them. No tool of a model may lead here. The
    /// history of decisions gets it too. If that can't note it, the yes doesn't count, and each run asks and has its line.
    pub fn agree(&self, task: TaskId, checks: &[Proof]) -> Result<(), Error> {
        let one = |p: &Proof| if let Proof::Check { tool, command, .. } = p { Some((tool.clone(), command.clone())) } else { None };
        let agreed = Agreed { checks: checks.iter().filter_map(one).collect(), end: self.view(task).last_end()? };
        if !agreed.checks.is_empty() {
            let checks: Vec<_> = agreed.checks.iter().map(|(tool, command)| json!({"tool": tool, "command": command})).collect();
            let (input, goal) = (json!({ "checks": checks }), work(task));
            let yes = Outside { part_of: Some(&goal), ..Outside::user("checks of a goal", &input, Outcome::Allowed) };
            if note_beside(&self.db, &yes).is_err() {
                return Ok(());
            }
        }
        self.agreed.lock().unwrap_or_else(PoisonError::into_inner).insert(task, agreed);
        Ok(())
    }

    /// Their yes was for another place than the one where the checks of this task would run now.
    fn forgets_yes(&self, task: TaskId) {
        self.agreed.lock().unwrap_or_else(PoisonError::into_inner).remove(&task);
    }

    /// Whether the user agreed to this check, and the task didn't end since. If that can't be looked up, they are asked.
    fn has_agreed(&self, task: &View, tool: &str, command: &str) -> bool {
        let end = {
            let all = self.agreed.lock().unwrap_or_else(PoisonError::into_inner);
            let is_it = |a: &&Agreed| a.checks.iter().any(|(t, c)| t == tool && c == command);
            all.get(&task.id()).filter(is_it).map(|a| a.end)
        };
        // Only for what was agreed to at all, since each command of an agent is looked up here.
        end.is_some_and(|end| task.last_end().is_ok_and(|now| now == end))
    }

    fn view(&self, id: TaskId) -> View {
        View::with(&self.db, id, self.brings.clone())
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
        Ok(is_there.then(|| self.view(id)))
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
            choices::forget(w, &work(id))?;
            w.deleted_from(&tables::TEXTS)
        })?;
        self.db.clean_up(CLEAN);
        // Also if it was gone already, since this can have failed the last time.
        self.release(id)
    }
}

/// How the history of decisions names a task, see [`misan_harness::decisions::Wanted::part_of`].
pub fn work(task: TaskId) -> String {
    format!("goal {task}")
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
    note_by(w, task, (who, None), what, node, words)
}

/// The same with the model that decided it.
fn note_by(w: &mut Work, task: TaskId, (who, model): (&str, Option<&str>), what: &str, node: Option<NodeId>, words: &str) -> Result<(), Error> {
    let sql = "INSERT INTO goal_events(task, who, what, node, words, model) VALUES($1, $2, $3, $4, $5, $6)";
    w.run(sql, &[&task.0, &who, &what, &node.map(|n| n.0), &words, &model])?;
    w.wake(CHANNEL, &task.to_string())
}
