//! What a plugin keeps and a goal can rest on, such as a recorded web request. One plugin has it and another asks for it, and neither
//! knows the other: the program brings them together.

/// One thing that was kept.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    /// The whole id, also if only its start was given.
    pub id: String,
    /// What it is, in one line. It can hold what others wrote.
    pub line: String,
}

/// Things of one kind that can be evidence. All of these can wait for a database or files, so don't call them in async code. The errors are
/// for the agent and the user to read.
pub trait Evidence: Send + Sync {
    /// What one of them is called, such as `request`.
    fn what(&self) -> &str;

    /// The newest that came from this session, the newest first.
    fn newest(&self, session: &str, most: usize) -> Result<Vec<Piece>, String>;

    /// Keeps it for `goal` from now on, whatever its time is, and gives its SHA-256. The start of its id is enough, if there is only one like
    /// that. Twice is the same as once.
    fn keep(&self, id: &str, goal: &str) -> Result<(Piece, String), String>;

    /// Reads it back. It has to be kept for this goal, and to be the same as then.
    fn check(&self, id: &str, goal: &str) -> Result<Piece, String>;

    /// Lets go of all that is kept for this goal. What no other goal needs then goes when its time is over.
    fn release(&self, goal: &str) -> Result<(), String>;
}
