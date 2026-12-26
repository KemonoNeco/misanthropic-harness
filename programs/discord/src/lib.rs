//! A Discord bot on the harness. Anyone in its channels can talk to the agent, but only the owner is trusted, and they are
//! known by their Discord user id alone.
//!
//! - What the owner writes reaches the agent with `Agent::say`, as the user's word.
//! - What anyone else writes reaches it as a notice with text by others, like a web page. It approves nothing.
//! - Questions of the guard go to the thread, and only the owner's click counts.
//! - The agent has no tool that runs commands or changes files, whoever asks. It can react, and send stickers and the files that the
//!   owner chose.

pub mod ask;
pub mod bot;
pub mod commands;
pub mod limits;
pub mod live;
pub mod media;
pub mod poll;
pub mod remind;
pub mod rooms;
pub mod switch;
pub mod text;
