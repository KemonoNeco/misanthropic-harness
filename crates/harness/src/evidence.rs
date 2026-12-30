//! What a plugin keeps and a goal can rest on, such as a recorded web request. One plugin has it and another asks for it, and neither
//! knows the other: the program brings them together.

use std::path::PathBuf;

/// One thing as it is now.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    /// The whole id, also if only its start was given.
    pub id: String,
    /// What it is, in one line.
    pub line: String,
    /// Of what is there now, so that whoever saved it can compare.
    pub sha256: String,
    /// Whether others wrote something of it.
    pub from_others: bool,
    /// The folders that it can hold something of. None, with `from_others`, says that nobody knows them.
    pub folders: Vec<PathBuf>,
    /// The session that it came from. Whoever knows what that had read can tell the folders, if there are none here.
    pub session: Option<String>,
}

/// Things of one kind that can be evidence. All of these can wait for a database or files, so don't call them in async code or within a step
/// of a database. The errors are for the agent and the user to read.
pub trait Evidence: Send + Sync {
    /// What one of them is called, such as `request`.
    fn what(&self) -> &str;

    /// The newest that came from this session, the newest first, so that its agent can name one. Each with its id and what it is, which can
    /// hold what others wrote.
    fn newest(&self, session: &str, most: usize) -> Result<Vec<(String, String)>, String>;

    /// Keeps it for `goal` from now on, whatever its time is, and gives its SHA-256. The start of its id is enough, if there is only one like
    /// that. Twice is the same as once.
    fn keep(&self, id: &str, goal: &str) -> Result<String, String>;

    /// Reads it back. It has to be kept for this goal, and the start of its id is enough here too.
    fn check(&self, id: &str, goal: &str) -> Result<Shown, String>;

    /// Lets go of all that is kept for this goal. What no other goal needs then goes when its time is over.
    fn release(&self, goal: &str) -> Result<(), String>;
}
