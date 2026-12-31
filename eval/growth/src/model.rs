//! The models that are measured, and those that only play a part.

use futures::future::BoxFuture;
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request, Stop, ToolCall};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

/// Gives a model for a seed. The two halves of a comparison get the same seed.
pub type Make = Arc<dyn Fn(u64) -> Arc<dyn Model> + Send + Sync>;

#[derive(Clone)]
pub struct Models {
    pub agent: Make,
    /// Judges answers. It only gets what it has to compare, in an order that says nothing.
    pub judge: Option<Make>,
}

/// Passes requests on to a model and remembers whether the server refused the last one. An agent whose server does not know the
/// model gives no answer, and that must not count as its result.
pub struct Watched {
    model: Arc<dyn Model>,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    answered: bool,
    refused: Option<String>,
}

impl Watched {
    pub fn new(model: Arc<dyn Model>) -> Watched {
        Watched { model, seen: Mutex::default() }
    }

    /// Why the server took the last request as wrong, if it did. A conversation that has become too long is not meant here: that is
    /// up to the agent.
    pub fn refused(&self) -> Option<String> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).refused.clone()
    }

    fn note(&self, reply: &Result<Reply, ModelError>) {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.answered |= reply.is_ok();
        seen.refused = match reply {
            // If not even the first request fits, the server is set up with too little room.
            Err(e) if e.kind == ErrorKind::Rejected && !(seen.answered && says_too_long(&e.message)) => Some(e.to_string()),
            // The model did not even get to see these.
            Err(e) if matches!(e.kind, ErrorKind::Auth | ErrorKind::Credit | ErrorKind::NotAllowed) => Some(e.to_string()),
            _ => None,
        };
    }
}

impl Model for Watched {
    fn name(&self) -> &str {
        self.model.name()
    }
    fn behind(&self) -> String {
        self.model.behind()
    }
    fn window(&self) -> Option<u64> {
        self.model.window()
    }
    fn is_local(&self) -> bool {
        self.model.is_local()
    }
    fn address(&self) -> Option<String> {
        self.model.address()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            let reply = self.model.reply(r, heard).await;
            self.note(&reply);
            reply
        })
    }
}

/// The harness has one kind of error for all requests that a server does not take, so only the words tell this one.
fn says_too_long(message: &str) -> bool {
    let m = message.to_lowercase();
    let room = m.contains("context") && ["length", "size", "window", "exceed", "limit"].iter().any(|w| m.contains(w));
    room || m.contains("prompt is too long") || m.contains("too many tokens")
}

/// A model that a function plays, for tests and for conversations that are written down beforehand.
pub struct Played<F>(pub F);

impl<F: Fn(&Request) -> Reply + Send + Sync> Model for Played<F> {
    fn name(&self) -> &str {
        "played"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let reply = (self.0)(&r);
        heard(&reply.text);
        Box::pin(async move { Ok(reply) })
    }
}

pub fn says(text: &str) -> Reply {
    Reply { text: text.into(), ..Reply::default() }
}

pub fn calls(list: &[(&str, Value)]) -> Reply {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = || format!("call-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let calls = list.iter().map(|(name, input)| ToolCall { id: id(), name: name.to_string(), input: input.clone() });
    Reply { calls: calls.collect(), stop: Stop::Tools, ..Reply::default() }
}

/// Gives these replies one after the other.
pub fn script(replies: impl IntoIterator<Item = Reply>) -> Arc<dyn Model> {
    let replies: Mutex<VecDeque<Reply>> = Mutex::new(replies.into_iter().collect());
    let next = move |_: &Request| replies.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
    Arc::new(Played(move |r: &Request| next(r).unwrap_or_else(|| says("Done."))))
}

/// What the user said last.
pub fn last_words<'a>(r: &'a Request) -> &'a str {
    r.messages.iter().rev().find_map(|m| if let Message::User(t) = m { Some(t.as_str()) } else { None }).unwrap_or_default()
}
