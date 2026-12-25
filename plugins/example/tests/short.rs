//! A plugin has the conversation summed up, though there is room.

use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, Stop};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_example::short::Short;
use misan_testkit::{calls, says};
use serde_json::json;
use std::sync::{Arc, Mutex};

/// Reads four files and then answers. It gives this summary if it is asked for one.
struct Reads {
    summary: &'static str,
    /// How many messages each request had, and whether it asked for a summary.
    asked: Mutex<Vec<(usize, bool)>>,
}

impl Model for Reads {
    fn name(&self) -> &str {
        "reads"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let sums_up = matches!(r.messages.last(), Some(Message::User(t)) if t.starts_with("Sum up this conversation"));
        let mut asked = self.asked.lock().unwrap();
        asked.push((r.messages.len(), sums_up));
        let steps = asked.iter().filter(|(_, sums_up)| !sums_up).count();
        let reply = match (sums_up, steps) {
            (true, _) if self.summary.is_empty() => Reply { stop: Stop::Refused("no".into()), ..Reply::default() },
            (true, _) => says(self.summary),
            (false, 1..=4) => calls(&[("Read", json!({"file_path": format!("{steps}.txt")}))]),
            _ => says("done"),
        };
        Box::pin(async move { Ok(reply) })
    }
}

struct Never;

impl Approver for Never {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::No })
    }
}

/// Runs one turn, and gives what the model was asked and whether the conversation is a summary now.
async fn run(summary: &'static str) -> (Vec<(usize, bool)>, bool) {
    let dir = tempfile::tempdir().unwrap();
    for n in 1..=4 {
        std::fs::write(dir.path().join(format!("{n}.txt")), "a").unwrap();
    }
    let model = Arc::new(Reads { summary, asked: Mutex::default() });
    let mut config = Config::new(model.clone(), Settings::new(dir.path()).unwrap(), Arc::new(Never));
    config.skills.clear();
    config.plugins.push(Arc::new(Short(3)));
    let mut agent = session::start(config).await.unwrap();
    agent.say("Read them.", &mut |_| {}).await.unwrap();
    let asked = model.asked.lock().unwrap().clone();
    (asked, agent.is_summed_up())
}

#[tokio::test]
async fn the_conversation_is_summed_up_after_so_many_replies_and_the_work_goes_on_from_there() {
    let (asked, summed_up) = run("Three of them were read.").await;
    let sums_up: Vec<_> = asked.iter().map(|a| a.1).collect();
    assert_eq!(sums_up, [false, false, false, true, false, false]);
    // The next request has the summary alone.
    assert!(summed_up && asked[4].0 == 1, "{asked:?}");
}

#[tokio::test]
async fn if_no_model_gives_a_summary_the_whole_conversation_goes_on() {
    let (asked, summed_up) = run("").await;
    assert_eq!(asked.iter().filter(|a| a.1).count(), 1, "{asked:?}");
    // The task, and a reply and its results for each of four steps.
    assert!(!summed_up && asked.last().unwrap().0 == 9, "{asked:?}");
}
