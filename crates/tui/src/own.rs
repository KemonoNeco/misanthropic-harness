//! The commands that several programs offer, for what agents bring along and for what was decided: what they have in common.

use crate::Command;

/// For the tools that agents wrote.
pub const TOOLS: Command =
    Command::new("tools", "[show, keep, ask or remove, and a name]", "the tools that the agent wrote, and which run without a question");
/// For the MCP servers that agents proposed.
pub const SERVERS: Command =
    Command::new("mcp", "[show, keep or remove, and a name]", "the MCP servers that the agent proposed, and which start each time");
/// For the history of who decided about calls, if sessions are saved. [`Store::decisions_command`] does the work of it.
///
/// [`Store::decisions_command`]: misan_harness::store::Store::decisions_command
pub const DECISIONS: Command =
    Command::new("decisions", "[filters, a number, or export FILE]", "who decided about each call: you, a rule, a model or a time limit");
