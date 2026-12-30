//! Goals in the assistant: who works on them, what they get, and what a chat may do with them.
#![cfg(unix)]

use futures::future::BoxFuture;
use misan_assistant::{Assistant, Base, Choices};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, Usage};
use misan_plugin_budget::Price;
use misan_plugin_growth::Reviews;
use misan_testkit::{calls, says};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Plans one item, does it, and judges that all is there. Keeps what it was told.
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
        let tools: Vec<_> = r.tools.iter().map(|t| t.name.as_str()).collect();
        self.0.lock().unwrap().push(format!("{}\n{}\n{all}", r.system, tools.join(" ")));
        let reply = match () {
            () if all.contains("in this form and with this code:") => {
                let form = all.split("with this code:\n").nth(1).unwrap().lines().next().unwrap();
                says(&form.replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\""))
            }
            () if all.contains("You are a worker on a task") && !all.contains("touch made") => calls(&[("Bash", json!({"command": "touch made"}))]),
            () if all.contains("You are a worker on a task") && !all.contains("I made it") => calls(&[("GoalDone", json!({"text": "I made it"}))]),
            () if all.contains("You plan the work") && !all.contains("Make the file") => calls(&[("GoalPlan", json!({"action": "item", "text": "Make the file"}))]),
            () => says("fine"),
        };
        let reply = Reply { usage: Usage { input: 1_000, cached: Some(0), output: 100 }, ..reply };
        Box::pin(async { Ok(reply) })
    }
}

/// Says yes, and keeps the questions as the user reads them.
#[derive(Default)]
struct Yes(Mutex<Vec<String>>);

impl Approver for Yes {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.0.lock().unwrap().push(q.to_string());
        Box::pin(async { Answer::Yes })
    }
}

fn open(home: &Path, url: &str, model: &Arc<Friend>) -> Assistant {
    open_with(home, url, model, None)
}

fn open_with(home: &Path, url: &str, model: &Arc<Friend>, price: Option<Price>) -> Assistant {
    let base = Base::at(home, misan_database::testing::place(&home.join("sessions"))).unwrap();
    std::fs::create_dir_all(home.join("workspace")).unwrap();
    let cleared = vec![home.join("workspace").canonicalize().unwrap()];
    let choices = Choices { url: Some(url.into()), model: Some("friend".into()), cleared, price, ..Choices::default() };
    Assistant::open(&base, choices, None, model.clone(), None, Reviews { rest: Duration::ZERO, ..Reviews::default() }).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_is_worked_on_beside_the_conversations_and_a_chat_only_shows_it() {
    let (home, model, user) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()), Arc::new(Yes::default()));
    let a = open(home.path(), "http://127.0.0.1:1/v1", &model);
    std::fs::create_dir_all(home.path().join("agents/assistant")).unwrap();
    std::fs::write(home.path().join("agents/assistant/SELF.md"), "I love walnuts.\n").unwrap();
    let told = Arc::new(Mutex::new(vec![]));
    let to = told.clone();
    let desk = a.goals("/goal ", user.clone(), move |t| to.lock().unwrap().push(t.to_string())).await.unwrap();
    desk.command("set Have a file\ncheck: test -f made").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    let told = told.lock().unwrap().join("\n");
    assert!(told.contains("Goal 1, Have a file, is done.") && home.path().join("workspace/made").exists(), "{told}");
    let asked = user.0.lock().unwrap().clone();
    assert!(asked.len() == 1 && asked[0].starts_with("friend as the worker (item ") && asked[0].contains("touch made"), "{asked:?}");
    // It is no conversation with the assistant: nothing of who that is gets there, nor can it be changed from there.
    let sent = model.0.lock().unwrap().clone();
    assert!(sent.iter().all(|s| !s.contains("walnuts") && !s.contains("SelfChange") && !s.contains("Memory")), "{sent:?}");

    let chat = a.goals_shown("").await.unwrap();
    assert!(chat.command("").await.unwrap().contains("is done: Have a file"));
    assert!(chat.command("no 1 it isn't").await.is_err());
}

/// There is no limit in money yet, and nobody knows what a service asks for a request.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_elsewhere_works_on_no_goal_without_a_limit() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let desk = open(home.path(), "https://models.example/v1", &model).goals("/goal ", Arc::new(Yes::default()), |_| ()).await.unwrap();
    let why = desk.command("set Have a file").await.unwrap_err();
    assert!(why.contains("costs money") && model.0.lock().unwrap().is_empty(), "{why}");
}

/// The command that it names clears the folder in this home, and not in the usual one.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_in_a_folder_that_is_not_cleared_says_how_to_clear_it_here() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    std::fs::create_dir_all(home.path().join("workspace")).unwrap();
    let base = Base::at(home.path(), misan_database::testing::place(&home.path().join("sessions"))).unwrap();
    let choices = Choices { url: Some("https://models.example/v1".into()), model: Some("friend".into()), cleared: vec![], ..Choices::default() };
    let a = Assistant::open(&base, choices, None, model.clone(), None, Reviews { rest: Duration::ZERO, ..Reviews::default() }).unwrap();
    let desk = a.goals("/goal ", Arc::new(Yes::default()), |_| ()).await.unwrap();
    let why = desk.command("set Have a file\ncheck: test -f made").await.unwrap_err();
    assert!(why.contains("workspace\" --home \"") && why.contains(&format!("--home \"{}\"", home.path().display())), "{why}");
    assert!(model.0.lock().unwrap().is_empty());
}

/// With its price and a limit, it works, once the user saw which service gets what the goal needs. What it cost stands in the report.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_elsewhere_works_on_a_goal_within_its_limit_in_money() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let a = open_with(home.path(), "https://models.example/v1", &model, Some(Price::dollars("1,2").unwrap()));
    let desk = a.goals("/goal ", Arc::new(Yes::default()), |_| ()).await.unwrap();
    assert!(desk.command("set Have a file").await.unwrap_err().contains("money: 5"));
    let shown = desk.command("set Have a file\ncheck: test -f made\nmoney: 2").await.unwrap();
    assert!(shown.contains("at models.example") && shown.contains("at most $2.00") && model.0.lock().unwrap().is_empty(), "{shown}");
    desk.command("start").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    let report = desk.command("show 1").await.unwrap();
    let requests = model.0.lock().unwrap().len() as f64;
    // At $1 and $2 for a million tokens, each request took 1,000 and 100. Shown in cents, rounded up.
    let cost = format!("Money: goal 1: ${:.2} of $2.00", (requests * 0.0012 * 100.0).ceil() / 100.0);
    assert!(report.contains("is done.") && report.contains(&cost), "{cost}\n{report}");
}

/// With too little, it ends and says so. The user raises the limit, and it goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_goes_on_once_its_money_was_raised() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let a = open_with(home.path(), "https://models.example/v1", &model, Some(Price::dollars("1,2").unwrap()));
    let desk = a.goals("/goal ", Arc::new(Yes::default()), |_| ()).await.unwrap();
    desk.command("set Have a file\ncheck: test -f made\nmoney: 0.001").await.unwrap();
    desk.command("start").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    let report = desk.command("show 1").await.unwrap();
    assert!(report.contains("has used up its budget") && report.contains("/goal go 1 money: 10"), "{report}");
    assert!(model.0.lock().unwrap().is_empty() && desk.command("go 1").await.unwrap_err().contains("has used up its money"));
    desk.command("budget 1 money: 2").await.unwrap();
    assert_eq!(desk.command("go 1").await.unwrap(), "Goal 1 goes on.");
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    assert!(desk.command("show 1").await.unwrap().contains("is done."));
}
