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
    open_by(home, model, Choices { url: Some(url.into()), price, ..Choices::default() })
}

fn open_by(home: &Path, model: &Arc<Friend>, choices: Choices) -> Assistant {
    let base = Base::at(home, misan_database::testing::place(&home.join("sessions"))).unwrap();
    std::fs::create_dir_all(home.join("workspace")).unwrap();
    let cleared = vec![home.join("workspace").canonicalize().unwrap()];
    let choices = Choices { model: Some("friend".into()), cleared, ..choices };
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
    assert!(desk.command("go 1").await.unwrap().starts_with("Goal 1 goes on."));
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    assert!(desk.command("show 1").await.unwrap().contains("is done."));
}

/// The limit of the month is one for all: goals and the model in `cloud.json`. The user can set it with an option, without a second model.
#[tokio::test(flavor = "multi_thread")]
async fn the_limit_of_the_month_holds_for_goals_too_and_the_costs_show_them() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let at = home.path();
    let paid = |most| Choices { url: Some("https://models.example/v1".into()), price: Some(Price::dollars("1,2").unwrap()), dollars_a_month: most, ..Choices::default() };
    let costs = |choices: &Choices| {
        let base = Base::at(at, misan_database::testing::place(&at.join("sessions"))).unwrap();
        misan_assistant::cloud::costs(at, Some(&base), choices, 0)
    };
    assert!(costs(&Choices::default()).unwrap_err().contains("no model whose price is known"));
    let desk = open_by(at, &model, paid(Some(0))).goals("/goal ", Arc::new(Yes::default()), |_| ()).await.unwrap();
    desk.command("set Have a file\ncheck: test -f made\nmoney: 2").await.unwrap();
    desk.command("start").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    let report = desk.command("show 1").await.unwrap();
    assert!(model.0.lock().unwrap().is_empty() && !report.contains("is done.") && report.contains("are left of the $0.00 for 20"), "{report}");
    // More for the goal doesn't help, so that isn't what the user is told to do, however often they try.
    for go in ["go 1", "go 1 money: 10", "go 1"] {
        let no = desk.command(go).await.unwrap_err();
        assert!(no.contains("The limit of the month is used up") && no.contains("--dollars-a-month") && !no.contains("money: 10"), "{no}");
    }
    let report = desk.command("show 1").await.unwrap();
    assert!(report.contains("--dollars-a-month") && !report.contains("money: 10"), "{report}");
    drop(desk);
    // What `cloud.json` says holds for goals as well, and never does an option allow more than it.
    let cloud = |most: serde_json::Value| {
        let mut set = json!({"model": "f", "url": "https://far.example/v1", "window": 100000, "dollars": {"input": 3, "output": 15}});
        if !most.is_null() {
            set["dollars_a_month"] = most;
        }
        std::fs::write(at.join("cloud.json"), set.to_string()).unwrap();
        misan_assistant::cloud::Cloud::read(at, |_| unreachable!()).unwrap().unwrap()
    };
    let limit = |choices: &Choices| costs(choices).unwrap().lines().next().unwrap().split(" of ").nth(1).unwrap().to_string();
    for (option, file, is) in [(None, json!(null), "$50.00"), (Some(70), json!(null), "$70.00"), (None, json!(60), "$60.00"), (Some(70), json!(5), "$5.00"), (Some(4), json!(5), "$4.00")] {
        cloud(file);
        assert_eq!(limit(&paid(option)), is);
    }
    let a = open_by(at, &model, paid(Some(100))).with_cloud(cloud(json!(0)));
    let desk = a.goals("/goal ", Arc::new(Yes::default()), |_| ()).await.unwrap();
    // It shows first who gets what.
    let _ = (desk.command("go 1").await, desk.command("go 1").await);
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    assert!(model.0.lock().unwrap().is_empty(), "{}", desk.command("show 1").await.unwrap());
    drop((desk, a));
    // With room for it, the goal is reached, and what it took is in the count of the month.
    std::fs::remove_file(at.join("cloud.json")).unwrap();
    let desk = open_by(at, &model, paid(Some(100))).goals("/goal ", Arc::new(Yes::default()), |_| ()).await.unwrap();
    let said = (desk.command("go 1").await, desk.command("go 1").await);
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    assert!(desk.command("show 1").await.unwrap().contains("is done."), "{said:?}");
    let all = costs(&paid(Some(100))).unwrap();
    assert!(all.contains("of $100.00") && all.contains("friend (models.example)"), "{all}");
    // Also once the user took another model, which costs nothing.
    assert!(costs(&Choices::default()).unwrap().contains("friend (models.example)"));
}

/// Who works on goals, as `crew.json` in the home says it.
fn crew(home: &Path, text: serde_json::Value) -> misan_plugin_crew::Setup {
    let file = home.join(misan_plugin_crew::FILE);
    std::fs::write(&file, text.to_string()).unwrap();
    misan_plugin_crew::Setup::read(&file, &mut |_| Ok("sesame-open".into())).unwrap()
}

/// The user sees each worker with its number, and the manager looks at each result.
#[tokio::test(flavor = "multi_thread")]
async fn several_workers_and_a_manager_work_on_a_goal_as_the_file_says() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let setup = crew(home.path(), json!({"workers": ["own", "own"], "manager": "own", "local_at_once": 2}));
    let desk = open(home.path(), "http://127.0.0.1:1/v1", &model).with_crew(setup).goals("/goal ", Arc::new(Yes::default()), |_| ()).await.unwrap();
    desk.command("set Have a file\ncheck: test -f made").await.unwrap();
    let shown = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let shown = desk.command("show 1").await.unwrap();
            if shown.contains("Workers:") {
                return shown;
            }
        }
    });
    let shown = shown.await.unwrap();
    assert!(shown.contains("  1. friend as the worker: ") && shown.contains("  2. friend as the worker: "), "{shown}");
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    assert!(desk.command("show 1").await.unwrap().contains("is done."));
    let sent = model.0.lock().unwrap().clone();
    assert!(sent.iter().any(|s| !s.contains("You are a worker on a task") && s.contains("I made it") && s.contains("with this code:")), "nobody looked at the result");
}

/// A service in the file gets nothing of a folder that is not cleared for it, and no agent learns its key or changes the file.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_in_the_file_has_to_be_cleared_and_its_key_stays_hidden() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let strong = json!({"model": "b", "url": "https://strong.example/v1", "key_env": "STRONG_KEY", "window": 9000, "dollars": {"input": 1, "output": 2}});
    let setup = crew(home.path(), json!({"models": {"strong": strong}, "workers": ["strong"]}));
    let a = open(home.path(), "http://127.0.0.1:1/v1", &model).with_crew(setup);
    let desk = a.goals("/goal ", Arc::new(Yes::default()), |_| ()).await.unwrap();
    let why = desk.command("set Have a file\nmoney: 2").await.unwrap_err();
    assert!(why.contains("strong.example may not see") && why.contains("misan-assistant clear strong.example \""), "{why}");
    let c = a.conversation(None).unwrap();
    assert!(!c.settings.for_saving("it is sesame-open").contains("sesame"));
    let stays = |name: &str| c.settings.stays_as_it_is(&home.path().join(name));
    assert!(stays(misan_plugin_crew::FILE) && !stays("workspace/other"));
}
