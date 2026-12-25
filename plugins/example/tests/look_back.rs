//! Going over a session that is over.

use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use misan_plugin_example::look_back::look_back;
use misan_testkit::{calls, says};
use serde_json::json;
use std::sync::{Arc, Mutex};

/// Writes into the diary if it is asked to, and says hello else.
#[derive(Default)]
struct Friend(Mutex<Vec<(Vec<String>, String)>>);

impl Model for Friend {
    fn name(&self) -> &str {
        "friend"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.0.lock().unwrap().push((r.tools.iter().map(|t| t.name.clone()).collect(), format!("{:?}", r.messages)));
        let is_asked = matches!(r.messages, [.., Message::Note(t)] if t.contains("into your diary"));
        let reply = if is_asked { calls(&[("WriteDiary", json!({"text": "We spoke of boats."}))]) } else { says("Ahoy!") };
        Box::pin(async { Ok(reply) })
    }
}

struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}

#[tokio::test]
async fn it_writes_about_a_session_without_a_trace_in_the_list() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("p")).unwrap();
    std::fs::create_dir_all(dir.path().join("agents/ada")).unwrap();
    let (model, store) = (Arc::new(Friend::default()), Store::open(&dir.path().join("sessions")).unwrap());
    let config = || {
        let mut c = Config::new(model.clone(), Settings::new(&dir.path().join("p")).unwrap(), Arc::new(Nobody));
        (c.agents, c.agent) = (Some(dir.path().join("agents")), Some("ada".into()));
        (c.store, c.shapes_self) = (Some(store.clone()), true);
        c
    };
    let mut agent = session::start(config()).await.unwrap();
    agent.say("I bought a boat", &mut |_| {}).await.unwrap();
    drop(agent);
    let id = store.list(&Which::default()).unwrap()[0].id.clone();
    model.0.lock().unwrap().clear();
    assert!(look_back(&store, &id, config()).await.unwrap());
    let (tools, messages) = model.0.lock().unwrap()[0].clone();
    assert!(tools == ["WriteDiary"] && messages.contains("User: I bought a boat\\nYou: Ahoy!"), "{tools:?} {messages}");
    assert!(std::fs::read_to_string(dir.path().join("agents/ada/diary.md")).unwrap().contains("We spoke of boats."));
    assert_eq!(store.list(&Which::default()).unwrap().len(), 1);
}
