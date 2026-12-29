//! Discord as a way to talk with the assistant. The agent itself, with what it learns, its reminders and its long tasks, is
//! [`misan_assistant::host`]. This program only brings it messages, and shows what it answers, asks and does.
//!
//! - Anyone in the channels can talk with it, but only the owner is trusted, and they are known by their Discord user id alone.
//! - Questions of the guard go to the thread, and only the owner's click counts.
//! - What the agent gets from here are tools to post: reactions, stickers, polls and files, and those that look after servers.

pub mod ask;
pub mod bot;
pub mod commands;
pub mod front;
pub mod limits;
pub mod live;
pub mod media;
pub mod poll;
pub mod reach;
pub mod switch;
pub mod text;
