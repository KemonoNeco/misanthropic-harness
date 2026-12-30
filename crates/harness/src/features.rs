//! Parts of the harness that can be switched off, for a session in [`Config::off`](crate::session::Config::off) or for an
//! agent under `off` in its `agent.toml`. All of them are on otherwise. An agent can only switch off more.
//!
//! The guard and the saving of sessions are not among them. To make another part switchable, add it here, and name its
//! tools or ask for it in [`session::start`](crate::session::start).

use serde::{Deserialize, Serialize};

/// Written in `agent.toml` as in `off = ["memory", "loop-guard"]`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Feature {
    /// What is kept from one session to the next. It also needs a folder, in
    /// [`Config::memory`](crate::session::Config::memory).
    Memory,
    /// Changing what is kept there. Without it, a session with a memory only reads it.
    MemorySaving,
    /// Searching earlier sessions. It also needs a store, in [`Config::store`](crate::session::Config::store).
    History,
    /// Steps in when an agent repeats itself.
    LoopGuard,
    /// The task list.
    Tasks,
    /// Reading web pages and searching the web.
    Web,
    /// Starting other agents. Workflows start some too, and have a switch of their own.
    Agents,
    Workflows,
    Worktrees,
}

impl Feature {
    /// The tools that belong to it.
    pub fn tools(self) -> &'static [&'static str] {
        match self {
            Feature::Memory => &["MemoryRead", "MemorySave", "MemoryDelete", "MemoryAdopt"],
            Feature::MemorySaving => &["MemorySave", "MemoryDelete", "MemoryAdopt"],
            Feature::History => &["HistorySearch", "HistoryRead"],
            Feature::LoopGuard => &[],
            Feature::Tasks => &["TaskCreate", "TaskGet", "TaskUpdate", "TaskList"],
            Feature::Web => &["WebFetch", "WebSearch"],
            Feature::Agents => &["Agent", "SendMessage", "ListAgents"],
            Feature::Workflows => &["Workflow"],
            Feature::Worktrees => &["EnterWorktree", "ExitWorktree"],
        }
    }
}
