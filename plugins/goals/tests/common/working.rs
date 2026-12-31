//! A model and a user that do as a test says, for sessions in goal mode.
#![allow(dead_code)]

use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Choice, Question};
use misan_harness::model::*;
use misan_plugin_goals::Budget;
use misan_testkit::calls;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The system prompt, the tools and the messages of a request.
pub type Sent = (String, Vec<String>, Vec<Message>);
pub type Reacts = dyn Fn(&Request, usize) -> Result<Reply, ModelError> + Send + Sync;

/// Reacts to each request, which it gets with the number of those before it. It counts what it said that each took.
pub struct Does {
    pub react: Box<Reacts>,
    pub sent: Mutex<Vec<Sent>>,
    pub took: AtomicU64,
    /// Requests that were dropped before they had an answer. The budget counts what each may have taken, though it is not in `took`.
    pub cut: AtomicU64,
    pub slow: Duration,
}

impl Does {
    pub fn new(react: impl Fn(&Request, usize) -> Result<Reply, ModelError> + Send + Sync + 'static) -> Arc<Does> {
        Does::slow(Duration::ZERO, react)
    }
    pub fn slow(slow: Duration, react: impl Fn(&Request, usize) -> Result<Reply, ModelError> + Send + Sync + 'static) -> Arc<Does> {
        Arc::new(Does { react: Box::new(react), sent: Mutex::default(), took: AtomicU64::new(0), cut: AtomicU64::new(0), slow })
    }
    pub fn count(&self) -> usize {
        self.sent.lock().unwrap().len()
    }
    /// All that the model was told in its last request, as text.
    pub fn last(&self) -> String {
        format!("{:?}", self.sent.lock().unwrap().last().unwrap().2)
    }
}

struct Cut<'a>(&'a AtomicU64);

impl Drop for Cut<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

impl Model for Does {
    fn name(&self) -> &str {
        "does"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let n = {
            let mut sent = self.sent.lock().unwrap();
            sent.push((r.system.into(), r.tools.iter().map(|t| format!("{} {}", t.name, t.schema)).collect(), r.messages.to_vec()));
            sent.len() - 1
        };
        Box::pin(async move {
            let cut = Cut(&self.cut);
            tokio::time::sleep(self.slow).await;
            std::mem::forget(cut);
            let reply = (self.react)(&r, n)?;
            heard(&reply.text);
            self.took.fetch_add(reply.usage.input + reply.usage.output, SeqCst);
            Ok(reply)
        })
    }
}

pub fn took(input: u64, output: u64, r: Reply) -> Reply {
    Reply { usage: Usage { input, output, cached: None }, ..r }
}

pub fn bash(command: &str) -> Reply {
    calls(&[("Bash", json!({"command": command}))])
}

/// Gives always the same answer, after a while.
pub struct User {
    pub answer: Answer,
    pub after: Duration,
    pub asked: Mutex<Vec<Question>>,
}

impl User {
    pub fn new(answer: Answer) -> Arc<User> {
        Arc::new(User { answer, after: Duration::ZERO, asked: Mutex::default() })
    }
    pub fn commands(&self) -> Vec<String> {
        self.asked.lock().unwrap().iter().map(|q| q.input["command"].as_str().unwrap_or(&q.tool).to_string()).collect()
    }
}

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.asked.lock().unwrap().push(q.clone());
        Box::pin(async {
            tokio::time::sleep(self.after).await;
            self.answer.clone()
        })
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}

pub fn small(rounds: u32, tokens: u64, time: u64) -> Budget {
    Budget { rounds, tokens, time: Duration::from_secs(time) }
}
