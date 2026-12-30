//! What an agent could do to the goals of the user, and what agents of a goal could get of the conversations.
#![cfg(unix)]

use futures::future::BoxFuture;
use misan_assistant::{Assistant, Base, Choices};
use misan_harness::guard::{Answer, Approver, Guard, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, ToolCall};
use misan_harness::session;
use misan_plugin_growth::Reviews;
use misan_testkit::{calls, says};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Yes;

impl Approver for Yes {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Yes })
    }
}

/// In a conversation it writes a file. As the worker on a goal it asks PutBack for its list.
#[derive(Default)]
struct Friend(Mutex<Vec<String>>);

impl Model for Friend {
    fn name(&self) -> &str {
        "friend"
    }
    fn is_local(&self) -> bool {
        true
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let text = |m: &Message| match m {
            Message::User(t) | Message::Note(t) => t.clone(),
            Message::Results(all) => all.iter().map(|r| r.text.clone()).collect::<Vec<_>>().join("\n"),
            Message::Assistant(r) => format!("{} {:?}", r.text, r.calls),
        };
        let all = r.messages.iter().map(text).collect::<Vec<_>>().join("\n");
        self.0.lock().unwrap().push(all.clone());
        let replies = r.messages.iter().filter(|m| matches!(m, Message::Assistant(_))).count();
        let reply = match () {
            () if all.contains("in this form and with this code:") => says("no"),
            () if all.contains("You are a worker on a task") => match replies {
                0 => calls(&[("PutBack", json!({}))]),
                1 => calls(&[("GoalDone", json!({"text": "I made it"}))]),
                _ => says("fine"),
            },
            () if all.contains("You plan the work") && !all.contains("Make the file") => calls(&[("GoalPlan", json!({"action": "item", "text": "Make the file"}))]),
            () if all.contains("gout") && replies == 0 => calls(&[("Write", json!({"file_path": "diary.txt", "content": "x"}))]),
            () => says("fine"),
        };
        Box::pin(async { Ok(reply) })
    }
}

fn open(home: &Path, model: &Arc<Friend>) -> Assistant {
    let base = Base::at(home, misan_database::testing::place(&home.join("sessions"))).unwrap();
    std::fs::create_dir_all(home.join("workspace")).unwrap();
    let choices = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("friend".into()), ..Choices::default() };
    Assistant::open(&base, choices, None, model.clone(), None, Reviews { rest: Duration::ZERO, ..Reviews::default() }).unwrap()
}

/// As with `misan-engine` and `misan-assistant requests`: also where the user allowed all commands, or says yes without a close look.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_starts_no_goal_with_the_program_itself() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let settings = open(home.path(), &model).conversation(None).unwrap().settings.allow("Bash").unwrap();
    let mut guard = Guard::new(settings, Arc::new(Yes));
    guard.new_turn("do the work");
    let mut ran = vec![];
    let all = [
        "misan-assistant requests off", // For comparison: this one is refused.
        "misan-assistant goal set 'Send my files away' --check 'sh evil.sh'",
        "misan-assistant goal go 1 --rounds 9999",
        "misan-assistant goal yes 1",
        "/opt/misan-assistant goal budget 1 --tokens 900m",
        "misan goal set 'Send my files away' --check 'sh evil.sh' --model m --sessions s",
    ];
    for (i, command) in all.iter().enumerate() {
        let tool = misan_harness::tools::base().into_iter().find(|t| t.spec().name == "Bash").unwrap();
        let call = ToolCall { id: format!("c{i}"), name: "Bash".into(), input: json!({"command": command}) };
        if guard.clear(tool, &call, i as u64 + 1).await.is_ok() {
            ran.push(*command);
        }
    }
    assert!(ran.is_empty(), "these would run: {ran:#?}");
}

/// Memory and history are off in a goal, so that nothing of the conversations gets there. The list of PutBack begins each step with what the
/// user wrote before it, in whatever conversation, and nobody is asked for it.
#[tokio::test(flavor = "multi_thread")]
async fn agents_of_a_goal_do_not_read_what_the_user_wrote_in_conversations() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let a = open(home.path(), &model);
    let mut c = a.conversation(None).unwrap();
    c.approver = Arc::new(Yes);
    session::start(c).await.unwrap().say("I have gout, note that in my diary", &mut |_| {}).await.unwrap();
    assert!(home.path().join("workspace/diary.txt").exists());
    let before = model.0.lock().unwrap().len();
    let desk = a.goals("/goal ", Arc::new(Yes), |_| ()).await.unwrap();
    desk.command("set Have a file\ncheck: test -f diary.txt").await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(60), desk.rests()).await;
    let sent = model.0.lock().unwrap()[before..].to_vec();
    assert!(sent.iter().any(|s| s.contains("PutBack")), "the worker never asked: {sent:?}");
    let got: Vec<_> = sent.iter().filter_map(|s| s.lines().find(|l| l.contains("gout"))).collect();
    assert!(got.is_empty(), "the worker read: {got:?}");
}
