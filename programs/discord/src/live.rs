//! Shows what the agent does while it works: a message that changes, and goes away once the answer is there.

use crate::ask::Channel;
use crate::media::POSTING;
use crate::text::{exact, length, line};
use misan_harness::plugin::{Hooks, Look};
use futures::future::BoxFuture;
use serde_json::Value;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// An answer that is there sooner needs no such message.
const FIRST: Duration = Duration::from_millis(2_500);
/// Discord slows down a bot that changes a message more often.
const EACH: Duration = Duration::from_millis(1_500);
const STEPS: usize = 5;
const SHOWN: usize = 1_500;

/// What people get to see of the work.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Show {
    #[default]
    All,
    /// Only work with tools. An answer in a channel just comes, like that of a person.
    Steps,
    Nothing,
}

#[derive(Default)]
struct Now {
    show: Show,
    /// What plugins tell the user, such as what the agent learned.
    told: Vec<String>,
    steps: Vec<String>,
    text: String,
}

#[derive(Clone, Default)]
pub struct Progress(Arc<Mutex<Now>>);

impl Progress {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn begin(&self, show: Show) {
        *self.now() = Now { show, ..Now::default() };
    }

    pub fn tell(&self, text: &str) {
        self.now().told.push(text.into());
    }

    pub fn told(&self) -> Vec<String> {
        std::mem::take(&mut self.now().told)
    }

    fn is_shown(&self) -> bool {
        let now = self.now();
        now.show == Show::All || now.show == Show::Steps && !now.steps.is_empty()
    }

    pub fn heard(&self, text: &str) {
        self.now().text += text;
    }

    /// The reply so far does not count, since it is asked for again.
    pub fn void(&self) {
        self.now().text.clear();
    }

    fn step(&self, tool: &str, input: &Value) {
        if POSTING.contains(&tool) {
            return;
        }
        let what = ["file_path", "pattern", "url", "query", "path", "text"].iter().find_map(|k| input[*k].as_str()).unwrap_or_default();
        // Through JSON, so that it can't change how the message looks.
        let what = if what.is_empty() { String::new() } else { format!(" `{}`", exact(&line(what, 60))) };
        let mut now = self.now();
        now.text.clear();
        now.steps.push(format!("-# {tool}{what}"));
    }

    fn shown(&self) -> String {
        let now = self.now();
        let from = now.steps.len().saturating_sub(STEPS);
        let mut text = now.steps[from..].join("\n");
        let reply = now.text.trim();
        if !reply.is_empty() {
            // The end is what is new.
            let skip = reply.chars().count().saturating_sub(SHOWN / 2);
            let end: String = reply.chars().skip(skip).collect();
            text += &format!("\n{}{end} …", if skip > 0 { "… " } else { "" });
        }
        let text = text.trim();
        if text.is_empty() { "-# Thinking …".into() } else { text.into() }
    }

    /// Does the work, and shows meanwhile how it goes.
    pub async fn during<T>(&self, thread: u64, channel: &Arc<dyn Channel>, work: impl Future<Output = T>) -> T {
        let show = async {
            tokio::time::sleep(FIRST).await;
            while !self.is_shown() {
                tokio::time::sleep(EACH).await;
            }
            let mut last = self.shown();
            let Ok(id) = channel.draft(thread, &last).await else { return };
            let gone = Gone(channel.clone(), thread, id);
            loop {
                tokio::time::sleep(EACH).await;
                let new = self.shown();
                if new != last && length(&new) <= 2_000 {
                    let _ = channel.edit(thread, gone.2, &new).await;
                    last = new;
                }
            }
        };
        tokio::select! {
            done = work => done,
            () = async { show.await; std::future::pending().await } => unreachable!("it waits for ever"),
        }
    }
}

/// Takes the message away again, also when the work was dropped.
struct Gone(Arc<dyn Channel>, u64, u64);

impl Drop for Gone {
    fn drop(&mut self) {
        let (channel, thread, id) = (self.0.clone(), self.1, self.2);
        if let Ok(run) = tokio::runtime::Handle::try_current() {
            run.spawn(async move { channel.delete(thread, id).await });
        }
    }
}

impl Hooks for Progress {
    fn before_run<'a>(&'a self, c: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        self.step(c.tool, c.input);
        Box::pin(async { Ok(()) })
    }
}
