//! Tasks that are past their day. The agent asks the user about each of them once, at the start of a conversation.

use crate::kinds::is_day;
use crate::learned::Learned;
use futures::future::BoxFuture;
use misan_harness::layers::day;
use misan_harness::plugin::{Hooks, Memories, Remembered, Then, Told};
use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

/// Which tasks the user was asked about is kept under this name: the file of each, with its day.
const ASKED: &str = "asked";
/// Tasks for one conversation. The others come up in the next ones.
const MOST: usize = 5;

pub struct Overdue {
    learned: Learned,
    memories: Memories,
    clock: fn() -> SystemTime,
    utc_offset: i32,
    /// The day on which this conversation last looked.
    looked: Mutex<Option<String>>,
}

impl Overdue {
    pub fn new(learned: Learned, memories: Memories, clock: fn() -> SystemTime, utc_offset: i32) -> Overdue {
        Overdue { learned, memories, clock, utc_offset, looked: Mutex::default() }
    }
}

/// A task with another day is worth another question once that is over, too.
fn key(t: &Remembered) -> String {
    format!("{} {}", t.file.display(), t.fields.get("due").map_or("", String::as_str))
}

/// What the agent hears of tasks that are past their day and that nobody asked about yet. They count as asked from then on.
fn ask(learned: &Learned, memories: &Memories, today: &str) -> Option<String> {
    let is_over = |t: &Remembered| {
        let is_open = t.fields.get("status").is_none_or(|s| s != "done");
        is_open && t.fields.get("due").is_some_and(|d| is_day(d) && d.as_str() < today)
    };
    let mut all: Vec<_> = memories.of_kind("task").into_iter().filter(is_over).collect();
    if all.is_empty() {
        return None;
    }
    all.sort_by(|a, b| a.fields.get("due").cmp(&b.fields.get("due")));
    // Another program may ask at the same time, so this is one step.
    let new = learned.keep(ASKED, |asked: &mut BTreeSet<String>| {
        let new: Vec<_> = all.into_iter().filter(|t| !asked.contains(&key(t))).take(MOST).collect();
        asked.extend(new.iter().map(key));
        new
    });
    let new = new.ok().filter(|n| !n.is_empty())?;
    let line = |t: &Remembered| format!("\n- {} (due {}): {}", t.name, t.fields.get("due").map_or("", String::as_str), t.about);
    Some(format!(
        "These tasks from your memory are past their day, and it is {today}. Ask the user once, in a sentence, whether they are done or by when \
         they should be. If they came with something to do, that goes first. Save what they say with MemorySave, and don't ask again if they \
         don't answer.{}",
        new.iter().map(line).collect::<String>()
    ))
}

impl Hooks for Overdue {
    fn user_message<'a>(&'a self, _: &'a Told<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async move {
            let today = day((self.clock)(), self.utc_offset);
            // Also in a conversation that goes on for days.
            if self.looked.lock().unwrap_or_else(PoisonError::into_inner).replace(today.clone()).as_ref() == Some(&today) {
                return Then::GoOn;
            }
            let (learned, memories) = (self.learned.clone(), self.memories.clone());
            let asked = tokio::task::spawn_blocking(move || ask(&learned, &memories, &today)).await;
            asked.ok().flatten().map_or(Then::GoOn, Then::Note)
        })
    }
}
