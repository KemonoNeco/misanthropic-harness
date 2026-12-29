//! What a session gets when it is for a task. Its parts are not built yet: it refuses to start, since a session that seems to work on
//! a goal without its checks and its budget would be worse than none.

use crate::{Goals, Role, TaskId};
use misan_harness::plugin::{Plugin, Registry};
use std::io;
use std::sync::Arc;

struct Mode {
    task: TaskId,
    who: Role,
}

impl Plugin for Mode {
    fn name(&self) -> &str {
        "goals"
    }

    fn register(&self, _: &mut Registry) -> io::Result<()> {
        let why = format!("Working on task {} ({:?}) is not built yet.", self.task, self.who);
        Err(io::Error::new(io::ErrorKind::Unsupported, why))
    }
}

impl Goals {
    /// For one session that works on this task: its tools, its checks and its budget.
    pub fn mode(&self, task: TaskId, who: Role) -> Arc<dyn Plugin> {
        Arc::new(Mode { task, who })
    }
}
