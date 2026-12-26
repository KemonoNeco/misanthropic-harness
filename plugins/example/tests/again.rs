use misan_harness::guard::Answer;
use misan_plugin_example::again::Again;
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn an_allowed_command_runs_again_without_a_question_until_the_session_ends() {
    let last: Arc<Mutex<Again>> = Arc::default();
    let now = last.clone();
    let make = move || {
        let again = Again::default();
        *now.lock().unwrap() = again.clone();
        Arc::new(again) as _
    };
    let kit = Kit::with(make, move |mut c| {
        c.approver = last.lock().unwrap().asks(c.approver);
        c
    });
    let run = |c: &str| calls(&[("Bash", json!({"command": c}))]);
    // The deletion asks each time, and another command is another question.
    let all = [run("echo a"), run("echo a"), run("echo b"), run("rm -r x"), run("rm -r x")];
    let asked = kit.run(all, [Answer::Yes, Answer::No, Answer::Yes, Answer::No]).await.asked;
    let asked: Vec<_> = asked.iter().map(|q| q.input["command"].as_str().unwrap()).collect();
    assert_eq!(asked, ["echo a", "echo b", "rm -r x", "rm -r x"]);
    assert_eq!(kit.run([run("echo a")], []).await.asked.len(), 1);
}
