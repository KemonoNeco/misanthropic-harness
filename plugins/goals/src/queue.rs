//! Lets tasks run in the order in which they were added.
//!
//! Whoever runs a task has its name locked for as long as the program lives. So a task that is said to run, but isn't locked,
//! was left behind by a crash.

use crate::calls::{beside, changed, tell};
use crate::graph::Task;
use crate::meter::settle;
use crate::types::*;
use crate::{lock, wrong, Error, Goals, View};
use misan_database::Held;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Whoever starts or pauses tasks has this name locked, so that they do it one after the other.
const QUEUE: &str = "goals queue";
const PATIENCE: Duration = Duration::from_secs(30);

/// A task that this program runs. When this is dropped without an end, the task counts as left behind and waits for the user.
pub struct Running {
    task: Task,
    pub(crate) held: Held,
}

impl Running {
    pub fn task(&self) -> &Task {
        &self.task
    }

    /// Whether it still runs, and is ours. The user can have paused it, and after the line broke, another program too. Then begin
    /// nothing new and drop this, also if the user said to go on since: [`Goals::start_next`] gives it again when it is its turn.
    pub fn check(&self) -> Result<(), Error> {
        self.task.db().work(|w| {
            self.held.check(w)?;
            match lock(w, self.task.id())? {
                TaskState::Running => Ok(()),
                state => wrong(format!("Task {} doesn't run any more ({state}).", self.task.id())),
            }
        })
    }

    /// The same as [`Task::end`], but only if the task still is ours.
    pub fn end(&self, end: &End) -> Result<(), Error> {
        self.end_with(end, "")
    }

    /// With something more that the user should know, after the reason.
    pub(crate) fn end_with(&self, end: &End, more: &str) -> Result<(), Error> {
        self.task.once(|w| {
            self.held.check(w)?;
            self.task.end_in(w, end, more)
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

    /// Starts the task that waits first, if there is room for it: at most this many are worked on, in this and all other programs.
    /// A paused one keeps its room as long as a worker still is at an item, and one that somebody still has as [`Running`] keeps its
    /// place in the queue. A program that was just started asks the user before it does this. Ask again when a task was added, has
    /// ended, was paused or goes on, and from time to time, since nobody says so when the time of a worker that crashed is over.
    pub fn start_next(&self, room: usize) -> Result<Option<Running>, Error> {
        self.start_next_of(room, |_| true)
    }

    /// The same among those that `may` begin. All others are left for later, and hold up nobody.
    pub fn start_next_of(&self, room: usize, may: impl Fn(TaskId) -> bool) -> Result<Option<Running>, Error> {
        let alone = self.alone()?;
        self.pause_unlocked(&alone)?;
        let sql = "SELECT id, state = 'waiting', state = 'running' OR EXISTS(
                       SELECT 1 FROM goal_claims c WHERE c.task = t.id AND holder IS NOT NULL AND until >= clock_timestamp())
                   FROM goal_tasks t WHERE state IN ('waiting', 'running', 'paused') ORDER BY id";
        let all = self.db.look(|w| w.rows(sql, &[]))?;
        let has_room = |r: &misan_database::Row| r.get::<_, bool>(2);
        let mut left = room.saturating_sub(all.iter().filter(|r| has_room(r)).count());
        for r in all.iter().filter(|r| r.get(1)) {
            // Nobody overtakes the first that may begin.
            if left == 0 && !has_room(r) {
                return Ok(None);
            }
            let id = TaskId(r.get(0));
            if !may(id) {
                continue;
            }
            let Some(held) = self.db.hold(&name(id))? else {
                // Whoever ran it before the user said to go on still has it. It keeps its turn, but not the room of others.
                left -= usize::from(!has_room(r));
                continue;
            };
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
        Ok(None)
    }

    pub(crate) fn pause_left_behind(&self) -> Result<(), Error> {
        self.pause_unlocked(&self.alone()?)
    }

    fn pause_unlocked(&self, alone: &Held) -> Result<(), Error> {
        for r in self.db.look(|w| w.rows("SELECT id FROM goal_tasks WHERE state = 'running' ORDER BY id", &[]))? {
            let id = TaskId(r.get(0));
            let Some(held) = self.db.hold(&name(id))? else { continue };
            let task = Task::new(View::new(&self.db, id), "program");
            // A check that ran then can have changed files, and only the program would have said so.
            const WHY: &str = "The program that worked on it is gone, and what it ran last can have changed files.";
            let project = PathBuf::from(task.view().info()?.project);
            let project = project.canonicalize().unwrap_or(project);
            // The others first, since nobody comes back for them once this one is paused.
            tell(&task, beside(&task, &[&project], &[])?, WHY, changed)?;
            self.db.work(|w| {
                alone.check(w)?;
                held.check(w)?;
                match lock(w, id)? {
                    TaskState::Running => {
                        changed(w, &task, WHY)?;
                        settle(w, id, true)?;
                        task.become_(w, TaskState::Paused, "The program that ran it is gone.")
                    }
                    _ => Ok(()),
                }
            })?;
            // Its workers are gone with it, so nobody waits for their time.
            task.free_left_behind()?;
        }
        Ok(())
    }
}
