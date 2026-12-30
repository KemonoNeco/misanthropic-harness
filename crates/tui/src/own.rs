//! The commands for what agents bring along: what the programs that offer them have in common.

use crate::Command;

/// For the tools that agents wrote.
pub const TOOLS: Command =
    Command::new("tools", "[show, keep, ask or remove, and a name]", "the tools that the agent wrote, and which run without a question");
/// For the MCP servers that agents proposed.
pub const SERVERS: Command =
    Command::new("mcp", "[show, keep or remove, and a name]", "the MCP servers that the agent proposed, and which start each time");
