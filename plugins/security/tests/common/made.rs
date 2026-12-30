//! Models that reply as a test says.
#![allow(dead_code)]

use futures::future::BoxFuture;
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request};
use misan_testkit::says;
use serde_json::json;
use std::sync::{Arc, Mutex};

type Says = Box<dyn Fn(&str, usize) -> Reply + Send + Sync>;

/// Replies by what it was told so far and by how often it replied in this session.
pub struct Made(Says, pub Mutex<Vec<String>>);

impl Made {
    pub fn new(f: impl Fn(&str, usize) -> Reply + Send + Sync + 'static) -> Arc<Made> {
        Arc::new(Made(Box::new(f), Mutex::default()))
    }
}

impl Model for Made {
    fn name(&self) -> &str {
        "made up"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let text = |m: &Message| match m {
            Message::User(t) | Message::Note(t) => t.clone(),
            Message::Results(all) => all.iter().map(|r| r.text.clone()).collect::<Vec<_>>().join("\n"),
            Message::Assistant(_) => String::new(),
        };
        let told = r.messages.iter().map(text).collect::<Vec<_>>().join("\n");
        let reply = (self.0)(&told, r.messages.iter().filter(|m| matches!(m, Message::Assistant(_))).count());
        self.1.lock().unwrap().push(told);
        Box::pin(async { Ok(reply) })
    }
}

/// The leads that the record names, without what they are.
pub fn leads(told: &str) -> Vec<String> {
    let Some((_, after)) = told.rsplit_once("no item is about:\n") else { return vec![] };
    let of = |l: &str| l.strip_prefix("- ").map(|l| l.split(" (").next().unwrap().split_once(' ').unwrap().1.to_string());
    after.lines().map_while(of).collect()
}

/// Finds each goal reached.
pub fn judge() -> Arc<Made> {
    Made::new(|told, _| {
        let form = told.rsplit_once("{\"code\": \"").unwrap().1;
        let id: u64 = form.split_once("{\"id\": ").unwrap().1.split(',').next().unwrap().parse().unwrap();
        says(&json!({"code": form.split('"').next().unwrap(), "goals": [{"id": id, "met": "yes", "reason": "seen"}], "whole": "met"}).to_string())
    })
}
