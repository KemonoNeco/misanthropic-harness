//! Questions of the guard, as buttons in the thread. Only a click by the owner counts, by their user id.

use crate::media::Emoji;
use crate::text::{exact, length, MOST};
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Question};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;

/// How long the owner has to answer. The thread waits meanwhile.
const WAIT: Duration = Duration::from_secs(10 * 60);

/// Questions for one message. Each pings the owner, and someone could else have them called again and again.
const QUESTIONS: usize = 3;

/// What the bot needs of Discord, so that tests can do without.
pub trait Channel: Send + Sync {
    fn post<'a>(&'a self, thread: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Posts a question that mentions the owner, with a button for yes and one for no that carry this id.
    fn ask<'a>(&'a self, thread: u64, owner: u64, text: &'a str, id: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Puts a reaction on a message.
    fn react<'a>(&'a self, channel: u64, message: u64, emoji: &'a Emoji) -> BoxFuture<'a, Result<(), String>>;
    fn sticker(&self, thread: u64, id: u64) -> BoxFuture<'_, Result<(), String>>;
    fn file<'a>(&'a self, thread: u64, name: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), String>>;
}

#[derive(Debug, PartialEq)]
pub enum Clicked {
    NotOwner,
    /// Nobody waits for the answer any more.
    Over,
    Answered,
}

/// The open questions of all threads.
pub struct Desk {
    owner: u64,
    channel: Arc<dyn Channel>,
    open: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// How many questions there were in each thread for the message that it is at.
    asked: Mutex<HashMap<u64, usize>>,
    /// Buttons of an earlier run stay in the channel. Their ids must not fit a new question.
    run: u128,
    next: AtomicU64,
}

/// Takes a question off the desk when nobody waits for it any more, such as when the turn was stopped.
struct Open<'a>(&'a Desk, String);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.open().remove(&self.1);
    }
}

impl Desk {
    pub fn new(owner: u64, channel: Arc<dyn Channel>) -> Desk {
        let run = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        Desk { owner, channel, open: Mutex::default(), asked: Mutex::default(), run, next: AtomicU64::new(0) }
    }

    fn open(&self) -> MutexGuard<'_, HashMap<String, oneshot::Sender<bool>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Someone clicked on a button of this question. `who` has to come from Discord itself.
    pub fn click(&self, who: u64, id: &str, yes: bool) -> Clicked {
        if who != self.owner {
            return Clicked::NotOwner;
        }
        match self.open().remove(id).map(|to| to.send(yes)) {
            Some(Ok(())) => Clicked::Answered,
            _ => Clicked::Over,
        }
    }

    /// A thread turns to a new message.
    pub fn turn(&self, thread: u64) {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).remove(&thread);
    }

    /// Counts a question, if there is room for one more.
    fn may_ask(&self, thread: u64) -> bool {
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        let n = asked.entry(thread).or_default();
        *n += 1;
        *n <= QUESTIONS
    }

    pub fn channel(&self) -> &Arc<dyn Channel> {
        &self.channel
    }

    async fn ask(&self, thread: u64, q: &Question) -> Answer {
        if !self.may_ask(thread) {
            return Answer::Nobody;
        }
        let Some(text) = shown(q) else {
            let why = format!("A {} call needs the owner's yes, but it is too long to show here, so it did not run.", q.tool);
            let _ = self.channel.post(thread, &why).await;
            return Answer::Nobody;
        };
        let id = format!("{:x}-{}", self.run, self.next.fetch_add(1, Ordering::Relaxed));
        let (to, answer) = oneshot::channel();
        self.open().insert(id.clone(), to);
        let _open = Open(self, id.clone());
        if let Err(e) = self.channel.ask(thread, self.owner, &text, &id).await {
            eprintln!("A question could not be posted: {e}");
            return Answer::Nobody;
        }
        match tokio::time::timeout(WAIT, answer).await {
            Ok(Ok(true)) => Answer::Yes,
            Ok(Ok(false)) => Answer::No,
            _ => Answer::Nobody,
        }
    }
}

/// The whole call, or nothing if it does not fit: nobody should agree to what they can't see.
fn shown(q: &Question) -> Option<String> {
    let mut text = format!("May I run **{}** with exactly this?\n```json\n{}\n```", q.tool, exact(&q.input.to_string()));
    if let Some(says) = &q.says {
        text += &format!("\n```\n{}\n```", exact(says));
    }
    if q.heard_others {
        text += "\nPeople other than you, or web pages, had a say in this conversation. The call can be what they wanted.";
    }
    (length(&text) <= MOST).then_some(text)
}

/// The way from the session of one thread to the owner.
pub struct Owner {
    pub desk: Arc<Desk>,
    pub thread: u64,
}

impl Approver for Owner {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(self.desk.ask(self.thread, q))
    }
}
