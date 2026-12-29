//! Lets tasks run in the order in which they were added.
//!
//! Whoever runs a task has its name locked for as long as the program lives. So a task that is said to run, but isn't locked,
//! was left behind by a crash.

use crate::graph::Task;
use crate::types::*;
use crate::{lock, Error, Goals, View};
use misan_database::Held;
use std::time::{Duration, Instant};

/// Whoever starts or pauses tasks has this name locked, so that they do it one after the other.
const QUEUE: &str = "goals queue";
const PATIENCE: Duration = Duration::from_secs(30);

/// A task that this program runs. When this is dropped without an end, the task counts as left behind and waits for the user.
pub struct Running {
    task: Task,
    held: Held,
}

impl Running {
    pub fn task(&self) -> &Task {
        &self.task
    }

    /// Whether it still is ours to run. After the line broke, another program may have paused it.
    pub fn check(&self) -> Result<(), Error> {
        self.task.db().work(|w| self.held.check(w))
    }

    /// The same as [`Task::end`], but only if the task still is ours.
    pub fn end(&self, end: &End) -> Result<(), Error> {
        self.task.db().work(|w| {
            self.held.check(w)?;
            self.task.end_in(w, end)
        })
    }
}

fn name(id: TaskId) -> String {
    format!("goal {id}")
}

impl Goals {
    fn alone(&self) -> Result<Held, Error> {
        let start = Instant::now();
        loop {
            match self.db.hold(QUEUE)? {
                Some(held) => return Ok(held),
                None if start.elapsed() > PATIENCE => return Err(Error::Busy("another program starts a task".into())),
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// Starts the task that waits first, if fewer than this many run, in this and all other programs. A program that was just
    /// started asks the user before it does this. Ask again when a task has ended or was added.
    pub fn start_next(&self, room: usize) -> Result<Option<Running>, Error> {
        let alone = self.alone()?;
        self.pause_unlocked(&alone)?;
        let room = i64::try_from(room).unwrap_or(i64::MAX);
        loop {
            let sql = "SELECT id FROM goal_tasks WHERE state = 'waiting'
                       AND (SELECT count(*) FROM goal_tasks WHERE state = 'running') < $1 ORDER BY id LIMIT 1";
            let Some(id) = self.db.look(|w| w.rows(sql, &[&room]))?.first().map(|r| TaskId(r.get(0))) else { return Ok(None) };
            // Whoever ran it before the user said to go on may still be ending. It keeps its turn.
            let Some(held) = self.db.hold(&name(id))? else { return Ok(None) };
            let task = Task::new(View::new(&self.db, id), "program");
            let started = self.db.work(|w| {
                alone.check(w)?;
                held.check(w)?;
                match lock(w, id)? {
                    // Nobody else can have started it, so that was this step, before the line broke.
                    TaskState::Running => Ok(true),
                    TaskState::Waiting => task.become_(w, TaskState::Running, "").map(|()| true),
                    // The user was faster.
                    _ => Ok(false),
                }
            })?;
            if started {
                return Ok(Some(Running { task, held }));
            }
        }
    }

    pub(crate) fn pause_left_behind(&self) -> Result<(), Error> {
        self.pause_unlocked(&self.alone()?)
    }

    fn pause_unlocked(&self, alone: &Held) -> Result<(), Error> {
        for r in self.db.look(|w| w.rows("SELECT id FROM goal_tasks WHERE state = 'running' ORDER BY id", &[]))? {
            let id = TaskId(r.get(0));
            let Some(held) = self.db.hold(&name(id))? else { continue };
            let task = Task::new(View::new(&self.db, id), "program");
            self.db.work(|w| {
                alone.check(w)?;
                held.check(w)?;
                match lock(w, id)? {
                    TaskState::Running => task.become_(w, TaskState::Paused, "The program that ran it is gone."),
                    _ => Ok(()),
                }
            })?;
        }
        Ok(())
    }
}
