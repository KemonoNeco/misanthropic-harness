use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Choice, Question, Secret, SecretAsk};
use misan_plugin_example::again::Again;
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::sync::{Arc, Mutex};

/// Takes the last of several answers, or skips the question.
struct Picks(Arc<dyn Approver>, bool);

impl Approver for Picks {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.0.ask(q)
    }
    fn choose<'a>(&'a self, all: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        assert!(all[0].may_skip);
        let last = || vec![all[0].options.last().unwrap().label.clone()];
        let answer = self.1.then(last);
        Box::pin(async { answer })
    }
}

fn kit(wants: bool) -> Kit {
    let last: Arc<Mutex<Again>> = Arc::default();
    let now = last.clone();
    let make = move || {
        let again = Again::default();
        *now.lock().unwrap() = again.clone();
        Arc::new(again) as _
    };
    Kit::with(make, move |mut c| {
        c.approver = last.lock().unwrap().asks(Arc::new(Picks(c.approver, wants)));
        c
    })
}

#[tokio::test]
async fn an_allowed_command_runs_again_without_a_question_until_the_session_ends() {
    let (kit, skips) = (kit(true), kit(false));
    let run = |c: &str| calls(&[("Bash", json!({"command": c}))]);
    // The deletion asks each time, and another command is another question.
    let all = [run("echo a"), run("echo a"), run("echo b"), run("rm -r x"), run("rm -r x")];
    let asked = kit.run(all, [Answer::Yes, Answer::No, Answer::Yes, Answer::No]).await.asked;
    let asked: Vec<_> = asked.iter().map(|q| q.input["command"].as_str().unwrap()).collect();
    assert_eq!(asked, ["echo a", "echo b", "rm -r x", "rm -r x"]);
    assert_eq!(kit.run([run("echo a")], []).await.asked.len(), 1);
    // Whoever skips the question is asked each time, and the command still runs.
    let done = skips.run([run("echo a"), run("echo a")], [Answer::Yes, Answer::Yes]).await;
    assert!(done.asked.len() == 2 && done.results.iter().all(|r| !r.error), "{:?}", done.results);
}

/// Types a password when asked for one.
struct Types;

impl Approver for Types {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::No })
    }
    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async { Some(Secret::new(format!("for {}", ask.program))) })
    }
}

/// Else a terminal would say that nobody wanted to type it.
#[tokio::test]
async fn a_question_for_a_password_gets_to_the_user() {
    let user = Again::default().asks(Arc::new(Types));
    let ask = SecretAsk { what: "a test".into(), program: "sudo ls".into(), sent: vec![], agent_wrote: vec![], may_show: false, heard_others: false };
    assert_eq!(user.secret(&ask).await.map(|s| s.reveal().to_string()).as_deref(), Some("for sudo ls"));
}
