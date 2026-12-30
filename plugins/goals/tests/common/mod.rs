//! What the tests of this crate share.
#![allow(dead_code)]

use misan_database::testing::{self, beside};
use futures::future::BoxFuture;
use misan_database::{Database, Place};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, Stop};
use std::sync::{Arc, Mutex};
use misan_plugin_goals::*;
use std::time::Duration;

pub const LONG: Duration = Duration::from_secs(60);

pub fn place() -> (tempfile::TempDir, Place) {
    let dir = tempfile::tempdir().unwrap();
    let place = testing::place(&dir.path().join("store"));
    (dir, place)
}

/// As another program would open it, with a line of its own.
pub fn open(place: &Place) -> Goals {
    Goals::open(&Database::open(place.clone()).unwrap()).unwrap()
}

pub fn new(title: &str) -> NewTask {
    NewTask {
        by: title.into(),
        project: "/p".into(),
        title: title.into(),
        goals: vec![("All tests pass".into(), Proof::Check { tool: "Bash".into(), command: "cargo test".into(), time: LONG })],
        budget: Budget { rounds: 30, tokens: 2_000_000, time: Duration::from_secs(7200) },
        criteria: vec![],
        frozen: vec![],
        reads: vec![],
        alone: false,
        outside: false,
        network: false,
    }
}

pub fn node(by: &str, kind: Kind, text: &str) -> NewNode {
    NewNode::new(by, kind, text)
}

/// Ends all lines to this database but the one that does it.
pub fn cut(place: &Place) {
    beside(place, "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()");
}

/// Ends the lines that hold a name. Only those to this database: all tests that run at once share the server, and `pg_locks` shows all of it.
pub fn cut_holders(place: &Place) {
    let ours = "locktype = 'advisory' AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    beside(place, &format!("SELECT pg_terminate_backend(pid) FROM pg_locks WHERE {ours} AND pid <> pg_backend_pid()"));
}

/// One number, asked for beside everything else.
pub fn count(place: &Place, sql: &str) -> i64 {
    testing::ask(place, &format!("SELECT ({sql})::text"))[0].parse().unwrap()
}

/// What the database says to a statement of somebody who heeds nothing.
pub fn try_sql(place: &Place, sql: &str) -> Result<u64, Error> {
    Database::open(place.clone()).unwrap().work(|w| w.run(sql, &[]))
}

/// What the agent that judges was asked, and the form that its answer has to have.
#[derive(Clone, Debug)]
pub struct Asked {
    /// All that it was told and saw so far.
    pub text: String,
    pub code: String,
    pub ids: Vec<i64>,
    pub asks_need: bool,
    /// Its replies in this judgement so far.
    pub replies: usize,
}

impl Asked {
    pub fn of(r: &Request) -> Asked {
        let text = |m: &Message| match m {
            Message::User(t) | Message::Note(t) => t.clone(),
            Message::Results(all) => all.iter().map(|r| r.text.clone()).collect::<Vec<_>>().join("\n"),
            Message::Assistant(_) => String::new(),
        };
        let all: Vec<_> = r.messages.iter().map(text).collect();
        let form = all.iter().rev().find_map(|t| t.rsplit_once("{\"code\": \"")).expect("it was not asked for a judgement").1.to_string();
        let ids = form.split("{\"id\": ").skip(1).map(|t| t.split(',').next().unwrap().parse().unwrap()).collect();
        let replies = r.messages.iter().filter(|m| matches!(m, Message::Assistant(_))).count();
        Asked { code: form.split('"').next().unwrap().into(), ids, asks_need: form.contains("only_user"), text: all.join("\n"), replies }
    }

    /// An answer in the right form, with a no for each of these. `needs` says whether only the user can help.
    pub fn answer(&self, missing: &[(i64, &str)], needs: bool) -> String {
        let why = |id: &i64| missing.iter().find(|(i, _)| i == id).map(|(_, why)| *why);
        let one = |id: &i64| serde_json::json!({"id": id, "met": if why(id).is_some() { "no" } else { "yes" }, "reason": why(id).unwrap_or("It is there.")});
        let mut all = serde_json::json!({"code": self.code, "goals": self.ids.iter().map(one).collect::<Vec<_>>()});
        if !self.ids.is_empty() {
            all["whole"] = if self.ids.iter().any(|id| why(id).is_some()) { "not met" } else { "met" }.into();
        }
        if self.asks_need {
            (all["only_user"], all["why"]) = (if needs { "yes" } else { "no" }.into(), "It can do more by itself.".into());
        }
        all.to_string()
    }
}

type Says = dyn Fn(&Asked) -> Result<Reply, ModelError> + Send + Sync;

/// Stands in for the model that judges.
pub struct Judges {
    says: Box<Says>,
    pub asked: Mutex<Vec<Asked>>,
    /// The system prompt and the names of the tools, as they were each time.
    pub had: Mutex<Vec<(String, Vec<String>)>>,
}

impl Judges {
    pub fn replies(says: impl Fn(&Asked) -> Result<Reply, ModelError> + Send + Sync + 'static) -> Arc<Judges> {
        Arc::new(Judges { says: Box::new(says), asked: Mutex::default(), had: Mutex::default() })
    }
    pub fn says(says: impl Fn(&Asked) -> String + Send + Sync + 'static) -> Arc<Judges> {
        Judges::replies(move |a| Ok(Reply { text: says(a), stop: Stop::Done, ..Reply::default() }))
    }
    /// Finds that all is there, and believes each need for the user.
    pub fn agrees() -> Arc<Judges> {
        Judges::says(|a| a.answer(&[], true))
    }
    pub fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

impl Model for Judges {
    fn name(&self) -> &str {
        "judges"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let asked = Asked::of(&r);
        self.asked.lock().unwrap().push(asked.clone());
        self.had.lock().unwrap().push((r.system.into(), r.tools.iter().map(|t| t.name.clone()).collect()));
        Box::pin(async move {
            // So that others get to run, as with a real one.
            tokio::task::yield_now().await;
            let reply = (self.says)(&asked)?;
            heard(&reply.text);
            Ok(reply)
        })
    }
}
