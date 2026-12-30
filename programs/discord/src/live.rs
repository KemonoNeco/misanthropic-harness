//! Shows what the agent does while it works: a message that changes, and goes away once the answer is there.

use crate::ask::Channel;
use crate::media::POSTING;
use crate::text::{exact, length, line};
use misan_harness::plugin::{Hooks, Look, Then, Told};
use misan_plugin_gpu_pause::Pause;
use futures::future::BoxFuture;
use misan_assistant::host::{Show, QUIET};
use serde_json::Value;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// An answer that is there sooner needs no such message.
const FIRST: Duration = Duration::from_millis(2_500);
/// Discord slows down a bot that changes a message more often.
const EACH: Duration = Duration::from_millis(1_500);
/// After this time, people get to see that something goes on, whatever is shown else.
const LONG: Duration = Duration::from_secs(10);
const STEPS: usize = 5;
const SHOWN: usize = 1_500;

#[derive(Default)]
struct Now {
    show: Show,
    /// What plugins tell the user, such as what the agent learned.
    told: Vec<String>,
    steps: Vec<String>,
    text: String,
    /// Said next to a call, and not posted yet.
    said: Vec<String>,
    /// What Discord did not take of that. It is tried once more at the end of the work.
    failed: Vec<String>,
    /// How many of those did not get through then either, for the answer to say so.
    lost: usize,
    /// Whether any of that was posted, or given up.
    posted: bool,
    /// Whether it takes long without a word.
    long: bool,
}

#[derive(Clone, Default)]
pub struct Progress {
    now: Arc<Mutex<Now>>,
    /// Held while texts are on their way, so that they come in order.
    posting: Arc<tokio::sync::Mutex<()>>,
    pause: Pause,
}

impl Progress {
    pub fn new(pause: Pause) -> Progress {
        Progress { pause, ..Progress::default() }
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn begin(&self, show: Show) {
        let mut now = self.now();
        // What was told or said while nothing was posted is still to come.
        let old = std::mem::take(&mut *now);
        *now = Now { show, told: old.told, said: old.said, failed: old.failed, lost: old.lost, ..Now::default() };
    }

    pub fn tell(&self, text: &str) {
        self.now().told.push(text.into());
    }

    pub fn told(&self) -> Vec<String> {
        std::mem::take(&mut self.now().told)
    }

    /// How many texts Discord did not take.
    pub fn lost(&self) -> usize {
        std::mem::take(&mut self.now().lost)
    }

    fn is_shown(&self) -> bool {
        let now = self.now();
        now.show == Show::All || now.show == Show::Steps && (now.long || !now.steps.is_empty())
    }

    /// Whether something was posted already, so that nothing more has to follow.
    pub fn posted(&self) -> bool {
        self.now().posted
    }

    /// Posts what was said next to calls, after what is on its way already. Each text on its own, so that one that Discord does not take holds up
    /// no other. `last` says that the work is done.
    async fn post(&self, thread: u64, channel: &Arc<dyn Channel>, last: bool) {
        let (progress, channel) = (self.clone(), channel.clone());
        // A task of its own, since the work can end while Discord still takes a text.
        let post = tokio::spawn(async move {
            let _one = progress.posting.lock().await;
            let (failed, said) = {
                let mut now = progress.now();
                (if last { std::mem::take(&mut now.failed) } else { vec![] }, std::mem::take(&mut now.said))
            };
            // Those that failed before have one try left.
            let all = failed.into_iter().map(|t| (t, 1)).chain(said.into_iter().map(|t| (t, if last { 2 } else { 1 })));
            for (text, tries) in all {
                let mut is_posted = false;
                for _ in 0..tries {
                    match channel.post(thread, &text).await {
                        Ok(()) => {
                            is_posted = true;
                            break;
                        }
                        Err(e) => eprintln!("Could not post in {thread}: {e}"),
                    }
                }
                let mut now = progress.now();
                now.posted |= is_posted || last;
                if !is_posted && last {
                    eprintln!("Given up in {thread}: {text}");
                    now.lost += 1;
                } else if !is_posted {
                    now.failed.push(text);
                }
            }
        });
        let _ = post.await;
    }

    #[cfg(test)]
    pub(crate) fn say_next(&self, text: &str) {
        self.now().said.push(text.into());
    }

    pub fn heard(&self, text: &str) {
        self.now().text += text;
    }

    /// The reply so far does not count, since it is asked for again.
    pub fn void(&self) {
        self.now().text.clear();
    }

    /// The text is the main agent's, which can still be at it while another one makes a call.
    fn step(&self, tool: &str, input: &Value, is_main: bool) {
        if is_main {
            let mut now = self.now();
            let said = std::mem::take(&mut now.text).replace(QUIET, "");
            if !said.trim().is_empty() && now.show != Show::Nothing {
                now.said.push(said.trim().into());
            }
        }
        if POSTING.contains(&tool) {
            return;
        }
        let what = ["file_path", "pattern", "url", "query", "path", "text"].iter().find_map(|k| input[*k].as_str()).unwrap_or_default();
        // Through JSON, so that it can't change how the message looks.
        let what = if what.is_empty() { String::new() } else { format!(" `{}`", exact(&line(what, 60))) };
        let mut now = self.now();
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
        // Not what needs it, since others read this.
        if self.pause.is_on() {
            format!("{text}\n-# My computer's graphics card is busy right now. I go on when it's free …").trim().into()
        } else if text.is_empty() && now.long {
            "-# One moment: the model is loading, or reads what was said before …".into()
        } else if text.is_empty() {
            "-# Thinking …".into()
        } else { text.into() }
    }

    /// Does the work, and shows meanwhile how it goes.
    pub async fn during<T>(&self, thread: u64, channel: &Arc<dyn Channel>, work: impl Future<Output = T>) -> T {
        let show = async {
            tokio::time::sleep(FIRST).await;
            while !self.is_shown() {
                tokio::time::sleep(EACH).await;
            }
            let mut last = self.shown();
            // A task of its own: if the work ends before the message has its id, it is taken away as soon as it has.
            let (to, first) = (channel.clone(), last.clone());
            let draft = tokio::spawn(async move { to.draft(thread, &first).await.ok().map(|id| Gone(to, thread, id)) });
            let Ok(Some(gone)) = draft.await else { return };
            loop {
                tokio::time::sleep(EACH).await;
                let new = self.shown();
                if new != last && length(&new) <= 2_000 {
                    let _ = channel.edit(thread, gone.2, &new).await;
                    last = new;
                }
            }
        };
        let long = async {
            tokio::time::sleep(LONG).await;
            {
                let mut now = self.now();
                now.long = now.text.is_empty();
            }
            // The pause can begin later, too.
            loop {
                tokio::time::sleep(EACH).await;
                if self.pause.is_on() {
                    self.now().long = true;
                }
            }
        };
        let post = async {
            loop {
                tokio::time::sleep(EACH).await;
                let is_new = !self.now().said.is_empty();
                if is_new {
                    self.post(thread, channel, false).await;
                }
            }
        };
        let done = tokio::select! {
            done = work => done,
            _ = async { tokio::join!(show, long, post) } => unreachable!("it waits for ever"),
        };
        self.post(thread, channel, true).await;
        done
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
    /// What it had finished before a new message is in the answer, so it is not said next to a call as well.
    fn user_message<'a>(&'a self, _: &'a Told<'a>) -> BoxFuture<'a, Then> {
        self.void();
        Box::pin(async { Then::GoOn })
    }

    fn before_run<'a>(&'a self, c: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        self.step(c.tool, c.input, c.agent.name.is_none());
        Box::pin(async { Ok(()) })
    }
}
