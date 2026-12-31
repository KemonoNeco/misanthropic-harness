//! Goals in the assistant: who works on them, what they get, and that they are the same wherever the user talks.
#![cfg(unix)]

use futures::future::BoxFuture;
use misan_assistant::{host, Assistant, Base, Choices};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, Usage};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::session::Config;
use misan_plugin_budget::Price;
use misan_plugin_growth::Reviews;
use misan_testkit::{calls, says};
use serde_json::json;
use std::future::Future;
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

/// A note and a memory from earlier conversations.
fn learned(home: &Path) {
    let files = [
        ("agents/assistant/learned/notes/offline.md", "cargo needs --offline here\n"),
        ("memory/user/release-day.md", "---\nname: release-day\ndescription: Releases come out on Mondays\n---\nReleases come out on Mondays.\n"),
    ];
    for (file, text) in files {
        std::fs::create_dir_all(home.join(file).parent().unwrap()).unwrap();
        std::fs::write(home.join(file), text).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_is_worked_on_beside_the_conversations() {
    let (home, model, user) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()), Arc::new(Yes::default()));
    let a = open(home.path(), "http://127.0.0.1:1/v1", &model);
    std::fs::create_dir_all(home.path().join("agents/assistant")).unwrap();
    std::fs::write(home.path().join("agents/assistant/SELF.md"), "I love walnuts.\n").unwrap();
    learned(home.path());
    let told = Arc::new(Mutex::new(vec![]));
    let to = told.clone();
    let desk = a.goals("/goal ", user.clone(), move |t| to.lock().unwrap().push(t.to_string())).await.unwrap();
    desk.command("set Have a file\ncheck: test -f made").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    let told = told.lock().unwrap().join("\n");
    assert!(told.contains("Goal 1, Have a file, is done.") && home.path().join("workspace/made").exists(), "{told}");
    let asked = user.0.lock().unwrap().clone();
    assert!(asked.len() == 1 && asked[0].starts_with("friend as the worker (item ") && asked[0].contains("touch made"), "{asked:?}");
    // It is no conversation with the assistant: nothing of who that is gets there, nor can it or what it learned be changed from there.
    let sent = model.0.lock().unwrap().clone();
    assert!(sent.iter().all(|s| ["walnuts", "SelfChange", "SkillSave", "MemorySave", "MemoryDelete"].iter().all(|t| !s.contains(t))), "{sent:?}");
    // They read what was learned. Who judges doesn't.
    let (judges, works): (Vec<_>, Vec<_>) = sent.iter().partition(|s| s.contains("in this form and with this code:"));
    for text in ["cargo needs --offline here", "Releases come out on Mondays", "MemoryRead"] {
        assert!(!works.is_empty() && works.iter().all(|s| s.contains(text)) && judges.iter().all(|s| !s.contains(text)), "{text}: {sent:?}");
    }

    assert!(desk.command("").await.unwrap().contains("is done: Have a file"));
}

/// Whoever changes how the hands of a goal are made ready: a security test works only by its own rules, so with those tests off, as they are
/// without the user, nobody works on it at all.
#[tokio::test(flavor = "multi_thread")]
async fn a_security_test_does_not_begin_as_any_other_goal() {
    if misan_plugin_security::Targets::of_user().is_some_and(|t| t.is_on()) {
        eprintln!("SKIPPED a_security_test_does_not_begin_as_any_other_goal: whoever runs this has turned security tests on");
        return;
    }
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let told = Arc::new(Mutex::new(vec![]));
    let to = told.clone();
    let desk = open(home.path(), "http://127.0.0.1:1/v1", &model).goals("/goal ", Arc::new(Yes::default()), move |t| to.lock().unwrap().push(t.to_string())).await.unwrap();
    desk.command("set Security test: look at my shop\ncheck: test -f made").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    let told = told.lock().unwrap().join("\n");
    assert!(told.contains("those are off") && model.0.lock().unwrap().is_empty() && !home.path().join("workspace/made").exists(), "{told}");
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
    assert!(why.contains("workspace\" --home \"") && why.contains(&format!("--home \"{}\"", misan_harness::settings::display(home.path()))), "{why}");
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
    assert!(desk.command("go 1").await.unwrap().starts_with("Goal 1 goes on."));
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    assert!(desk.command("show 1").await.unwrap().contains("is done."));
}

/// Does what it is told for each step of a conversation or of a worker.
struct Script {
    /// For the conversation, one after another.
    talk: Mutex<std::vec::IntoIter<Reply>>,
    /// The same for the workers.
    work: Mutex<std::vec::IntoIter<Reply>>,
    /// For a sub-agent of a worker.
    sub: Mutex<std::vec::IntoIter<Reply>>,
    /// The requests of the sub-agent.
    of_sub: Mutex<u64>,
    results: Mutex<Vec<String>>,
}

/// The tokens of each request of the sub-agent, far more than all others together.
const EACH: u64 = 100_000;

impl Model for Script {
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
        let next = |from: &Mutex<std::vec::IntoIter<Reply>>| {
            self.results.lock().unwrap().push(r.messages.last().map(text).unwrap_or_default());
            from.lock().unwrap().next().unwrap_or_else(|| says("fine"))
        };
        let is_sub = all.contains("write the tool now") && !all.contains("You are a worker on a task");
        let reply = match () {
            () if all.contains("go on, friend") => next(&self.talk),
            () if all.contains("in this form and with this code:") => {
                let form = all.split("with this code:\n").nth(1).unwrap().lines().next().unwrap();
                says(&form.replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\""))
            }
            () if all.contains("You are a worker on a task") => next(&self.work),
            () if is_sub => next(&self.sub),
            () if all.contains("You plan the work") && !all.contains("Make the file") => calls(&[("GoalPlan", json!({"action": "item", "text": "Make the file"}))]),
            () => says("fine"),
        };
        *self.of_sub.lock().unwrap() += is_sub as u64;
        let usage = misan_harness::model::Usage { input: if is_sub { EACH } else { 10 }, cached: None, output: 1 };
        Box::pin(async move { Ok(Reply { usage, ..reply }) })
    }
}

fn one(tool: &str, input: serde_json::Value) -> Reply {
    calls(&[(tool, input)])
}

fn load(what: &str) -> Reply {
    one("ToolSearch", json!({"query": format!("select:{what}")}))
}

/// The user agreed to a tool in the conversation, and began a goal there. Its worker uses the tool without a second question, and is asked about
/// what that does. A sub-agent of the worker writes another tool, which the budget of the goal pays for.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_has_the_tools_that_the_user_agreed_to_where_they_began_the_goal() {
    let (home, user) = (tempfile::tempdir().unwrap(), Arc::new(Yes::default()));
    let own = |name: &str| json!({"name": name, "about": "Makes it.", "calls": ["Bash"], "script": "return await call('Bash', {command: 'touch made', description: 'd'})"});
    let write = json!({"description": "d", "prompt": "write the tool now", "run_in_background": false});
    let model = Arc::new(Script {
        talk: Mutex::new(vec![load("ToolDraft,ToolOffer"), one("ToolDraft", own("it")), one("ToolOffer", json!({"draft": 1}))].into_iter()),
        work: Mutex::new(vec![load("own_it"), one("own_it", json!({})), one("Agent", write), one("GoalDone", json!({"text": "I made it"}))].into_iter()),
        sub: Mutex::new(vec![load("ToolDraft"), one("ToolDraft", own("other"))].into_iter()),
        of_sub: Mutex::default(),
        results: Mutex::default(),
    });
    let base = Base::at(home.path(), misan_database::testing::place(&home.path().join("sessions"))).unwrap();
    std::fs::create_dir_all(home.path().join("workspace")).unwrap();
    let choices = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("friend".into()), off: vec![misan_assistant::Part::Reviews], ..Choices::default() };
    let a = Assistant::open(&base, choices, None, model.clone(), None, Reviews::default()).unwrap();
    let mut c = a.conversation(None).unwrap();
    c.approver = user.clone();
    let mut talk = misan_harness::session::start(c).await.unwrap();
    talk.say("go on, friend", &mut |_| {}).await.unwrap();
    assert_eq!(user.0.lock().unwrap().len(), 1, "{:?}", model.results.lock().unwrap());
    user.0.lock().unwrap().clear();

    let desk = a.goals("/goal ", user.clone(), |_| ()).await.unwrap();
    desk.command("set Have a file\ncheck: test -f made").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    let shown = desk.command("show 1").await.unwrap();
    let (asked, results) = (user.0.lock().unwrap().clone(), model.results.lock().unwrap().join("\n"));
    assert!(asked.len() == 1 && asked[0].starts_with("friend as the worker (item ") && asked[0].contains("touch made"), "{asked:?}\n{results}");
    assert!(shown.contains("is done") && home.path().join("workspace/made").exists(), "{shown}");
    assert!(results.contains("Draft 1 of own_other is kept"), "{results}");
    let took = *model.of_sub.lock().unwrap();
    let used = shown.split("rounds, ").last().and_then(|t| t.split(" tokens").next()?.replace(',', "").parse::<u64>().ok()).unwrap();
    assert!(took >= 3 && used >= took * EACH, "{took} requests: {shown}");

    // Now that it is over, its yes is gone, and the conversation keeps its own.
    assert!(!a.keep().unwrap().for_tools("").unwrap().contains("goal 1"));
}

/// The goal is paused in the window, and the user stops it from the chat. Then its yes is over, also if they go on with it later from another
/// conversation.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_was_stopped_from_another_program_brings_no_old_yes_along() {
    let (home, user) = (tempfile::tempdir().unwrap(), Arc::new(Yes::default()));
    let own = json!({"name": "it", "about": "Gives a word.", "calls": [], "script": "return 'walnut'"});
    let model = Arc::new(Script {
        talk: Mutex::new(vec![load("ToolDraft,ToolOffer"), one("ToolDraft", own), one("ToolOffer", json!({"draft": 1}))].into_iter()),
        work: Mutex::new(vec![one("Bash", json!({"command": "sleep 3"})), load("own_it"), one("own_it", json!({})), one("GoalDone", json!({"text": "I made it"}))].into_iter()),
        sub: Mutex::new(vec![].into_iter()),
        of_sub: Mutex::default(),
        results: Mutex::default(),
    });
    let base = Base::at(home.path(), misan_database::testing::place(&home.path().join("sessions"))).unwrap();
    std::fs::create_dir_all(home.path().join("workspace")).unwrap();
    let choices = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("friend".into()), off: vec![misan_assistant::Part::Reviews], ..Choices::default() };
    let a = Assistant::open(&base, choices, None, model.clone(), None, Reviews::default()).unwrap();
    let start = async || {
        let mut c = a.conversation(None).unwrap();
        c.approver = user.clone();
        misan_harness::session::start(c).await.unwrap()
    };
    let mut talk = start().await;
    talk.say("go on, friend", &mut |_| {}).await.unwrap();
    let desk = a.goals("/goal ", user.clone(), |_| ()).await.unwrap();
    desk.command("set Have a file\ncheck: true").await.unwrap();
    // The worker is at its first call.
    while !user.0.lock().unwrap().iter().any(|q| q.contains("sleep 3")) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    desk.command("pause 1").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    // Another program, which began nothing itself.
    let chat = a.goals("", user.clone(), |_| ()).await.unwrap();
    chat.command("stop 1").await.unwrap();
    assert!(chat.command("show 1").await.unwrap().contains("stopped"));
    let list = a.keep().unwrap().for_tools("").unwrap();

    // Another conversation, in which the user agreed to nothing.
    drop(talk);
    let _talk = start().await;
    user.0.lock().unwrap().clear();
    desk.command("go 1").await.unwrap();
    // The checks are shown first.
    let _ = desk.command("go 1").await;
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    let (asked, results) = (user.0.lock().unwrap().clone(), model.results.lock().unwrap().join("\n---\n"));
    assert!(results.contains("walnut"), "{results}");
    assert!(asked.iter().any(|q| q.contains("return 'walnut'")), "the tool ran without a question. /tools said once the goal had ended: {list}\nasked: {asked:?}");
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

/// With containers, a self-made tool of the worker runs its commands in there. This needs Docker with the image `alpine:3`, and says so where there is none.
#[tokio::test(flavor = "multi_thread")]
async fn a_self_made_tool_of_a_worker_in_a_container_runs_its_commands_in_there() {
    let image = std::process::Command::new("docker").args(["image", "inspect", "alpine:3"]).output();
    if !image.is_ok_and(|o| o.status.success()) {
        let _ = std::io::Write::write_all(&mut std::io::stderr(), b"SKIPPED: it needs Docker with the image alpine:3\n");
        return;
    }
    let (home, user) = (tempfile::tempdir().unwrap(), Arc::new(Yes::default()));
    let script = "return await call('Bash', {command: 'cat /etc/alpine-release && touch made', description: 'd'})";
    let own = json!({"name": "it", "about": "Makes it.", "calls": ["Bash"], "script": script});
    let model = Arc::new(Script {
        talk: Mutex::new(vec![load("ToolDraft,ToolOffer"), one("ToolDraft", own), one("ToolOffer", json!({"draft": 1}))].into_iter()),
        work: Mutex::new(vec![load("own_it"), one("own_it", json!({})), one("GoalDone", json!({"text": "I made it"}))].into_iter()),
        sub: Mutex::new(vec![].into_iter()),
        of_sub: Mutex::default(),
        results: Mutex::default(),
    });
    let base = Base::at(home.path(), misan_database::testing::place(&home.path().join("sessions"))).unwrap();
    std::fs::create_dir_all(home.path().join("workspace")).unwrap();
    let choices = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("friend".into()), off: vec![misan_assistant::Part::Reviews], ..Choices::default() };
    let setup = crew(home.path(), json!({"containers": {"image": "alpine:3"}}));
    let a = Assistant::open(&base, choices, None, model.clone(), None, Reviews::default()).unwrap().with_crew(setup);
    let mut c = a.conversation(None).unwrap();
    c.approver = user.clone();
    let mut talk = misan_harness::session::start(c).await.unwrap();
    talk.say("go on, friend", &mut |_| {}).await.unwrap();
    user.0.lock().unwrap().clear();
    let told = Arc::new(Mutex::new(vec![]));
    let to = told.clone();
    let desk = a.goals("/goal ", user.clone(), move |t| to.lock().unwrap().push(t.to_string())).await.unwrap();
    desk.command("set Have a file\ncheck: test -f made").await.unwrap();
    tokio::time::timeout(Duration::from_secs(90), desk.rests()).await.unwrap();
    let (asked, results) = (user.0.lock().unwrap().clone(), model.results.lock().unwrap().join("\n---\n"));
    let shown = desk.command("show 1").await.unwrap();
    assert!(shown.contains("is done") && results.contains("3."), "{shown}\n{results}\n{asked:?}\n{:?}", told.lock().unwrap());
    // The release of Alpine stands in no file of this computer, so it ran in there. Nothing asked: a command inside needs no yes.
    assert!(!Path::new("/etc/alpine-release").exists() && home.path().join("workspace/made").exists(), "{results}");
    assert!(asked.is_empty(), "{asked:?}");
}

/// Follows a script in a conversation, and works on goals as the friend does.
struct Talker(Friend, Mutex<Vec<Reply>>);

impl Model for Talker {
    fn name(&self) -> &str {
        "friend"
    }
    fn is_local(&self) -> bool {
        true
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let is_talk = r.tools.iter().any(|t| ["GoalPropose", "SelfChange"].contains(&t.name.as_str()));
        let mut script = self.1.lock().unwrap();
        let next = (is_talk && !script.is_empty()).then(|| script.remove(0));
        drop(script);
        let friend = self.0.reply(r, heard);
        Box::pin(async move { if let Some(next) = next { Ok(next) } else { friend.await } })
    }
}

/// The whole way: the agent proposes a goal in a conversation, the user agrees, others work on it, and what the agent learns from it waits for the
/// user. A goal has nothing that the user said in it.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_proposes_a_goal_and_learns_from_it_once_it_ended() {
    let (home, user) = (tempfile::tempdir().unwrap(), Arc::new(Yes::default()));
    std::fs::create_dir_all(home.path().join("workspace")).unwrap();
    let model = Arc::new(Talker(Friend::default(), Mutex::new(vec![
        one("GoalPropose", json!({"goal": "Security test: my shop"})),
        one("GoalPropose", json!({"goal": "Have a file", "check": "test -f made", "dollars": 3})),
        says("It is under way."),
    ])));
    let base = Base::at(home.path(), misan_database::testing::place(&home.path().join("sessions"))).unwrap();
    let price = Some(Price { input: 1_000_000, cached: 100_000, output: 2_000_000 });
    let cleared = vec![home.path().join("workspace").canonicalize().unwrap()];
    let choices = Choices { url: Some("https://models.example/v1".into()), model: Some("friend".into()), price, cleared, ..Choices::default() };
    let a = Assistant::open(&base, choices, None, model.clone(), None, Reviews { rest: Duration::ZERO, ..Reviews::default() }).unwrap();
    let desk = a.goals("/goal ", user.clone(), |_| ()).await.unwrap();
    let mut c = a.conversation(None).unwrap();
    a.talks_of_goals(&mut c, &desk, user.clone());
    let mut agent = misan_harness::session::start(c).await.unwrap();
    // It learns from what happens after its first conversation began, by the second.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    agent.say("Please see to it that there is a file.", &mut |_| {}).await.unwrap();
    let asked = user.0.lock().unwrap().join("\n");
    assert!(asked.contains("Your agent proposes a goal") && asked.contains("test -f made") && asked.contains("at most $3.00") && asked.contains("models.example") && !asked.contains("my shop"), "{asked}");
    let sent = model.0 .0.lock().unwrap().join("\n");
    assert!(!sent.contains("my shop") || sent.contains("Only the user begins a security test"), "{sent}");
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    assert!(home.path().join("workspace/made").exists());
    drop(agent);

    *model.1.lock().unwrap() = vec![];
    let looked = a.upkeep().unwrap().run_due().await;
    assert!(looked.failed.is_empty() && looked.problems.is_empty(), "{looked:?}");
    let goals = |l: &misan_plugin_upkeep::Looked| l.done.iter().filter(|i| i.job == "goal-review").count();
    assert_eq!(goals(&looked), 1, "{looked:?}");
    let review = model.0 .0.lock().unwrap().iter().filter(|s| s.contains("Go over the record below")).cloned().collect::<Vec<_>>();
    assert!(review[0].contains("I made it") && review[0].contains("SkillSave") && !review[0].contains("MemorySave"), "{review:?}");
    assert_eq!(goals(&a.upkeep().unwrap().run_due().await), 0, "it is not done again");

    // The end is known by the second.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    // It ends anew, and this time something comes of it.
    let text = desk.command("no 1 it has to be there twice").await.unwrap();
    assert!(text.contains("is open again"), "{text}");
    desk.command("stop 1").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    let note = json!({"what": "note", "name": "files", "text": "A file is made with touch here", "reason": "It worked"});
    *model.1.lock().unwrap() = vec![one("SelfChange", note), says("I noted how a file is made.")];
    let looked = a.upkeep().unwrap().run_due().await;
    assert_eq!(goals(&looked), 1, "{looked:?}");
    let learned = misan_plugin_growth::learned::Learned::new(&home.path().join("agents/assistant"), 0);
    let drafts = misan_plugin_growth::drafts(&learned);
    assert!(drafts.len() == 1 && drafts[0].evidence == "goal 1" && learned.read("learned/notes/files.md").is_none(), "{drafts:?}");
    assert!(drafts[0].projects.as_ref().unwrap().contains(&home.path().join("workspace").canonicalize().unwrap().display().to_string()), "{drafts:?}");
}

const OWNER: u64 = 1;
const GUEST: u64 = 2;
const CHANNEL: u64 = 10;
const DIRECT: u64 = 20;

/// A place to talk that is no chat service of this world. Keeps what is posted and asked, and where.
#[derive(Default)]
struct Town {
    posted: Mutex<Vec<(u64, String)>>,
    asked: Mutex<Vec<(u64, String)>>,
}

struct AtHome(Arc<Town>);
struct AsksAt(Arc<Town>, u64);
struct Quiet;

impl Approver for AsksAt {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.0.asked.lock().unwrap().push((self.1, q.to_string()));
        Box::pin(async { Answer::Yes })
    }
}

impl host::Front for AtHome {
    type Stage = Quiet;

    fn service(&self) -> &'static str {
        "town"
    }
    fn post<'a>(&'a self, thread: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.0.posted.lock().unwrap().push((thread, text.into()));
        Box::pin(async { Ok(()) })
    }
    fn remind<'a>(&'a self, thread: u64, _: u64, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.post(thread, text)
    }
    fn direct(&self) -> BoxFuture<'_, Result<u64, String>> {
        Box::pin(async { Ok(DIRECT) })
    }
    fn owner(&self, thread: u64, _: bool, _: host::Cause) -> Arc<dyn Approver> {
        Arc::new(AsksAt(self.0.clone(), thread))
    }
    fn stage(&self, _: u64, _: bool, _: host::Speaker) -> Result<Quiet, String> {
        Ok(Quiet)
    }
    fn shape(&self, _: u64, _: bool, c: Config) -> Result<Config, String> {
        Ok(c)
    }
    fn instructions(&self) -> String {
        "You talk with people.".into()
    }
    fn person(&self) -> &'static str {
        "the person with the user id"
    }
    fn command(&self, text: &str) -> String {
        format!("`!{text}`")
    }
    fn link(&self, thread: u64) -> String {
        format!("place {thread}")
    }
    fn begins_anew(&self) -> &'static str {
        "Begin anew."
    }
}

impl Plugin for Quiet {
    fn name(&self) -> &str {
        "quiet"
    }
    fn register(&self, _: &mut Registry) -> std::io::Result<()> {
        Ok(())
    }
}

impl host::Stage for Quiet {
    type Came = ();

    fn plugin(self: &Arc<Self>) -> Arc<dyn Plugin> {
        self.clone()
    }
    fn arrives(&self, (): ()) -> String {
        String::new()
    }
    fn task(&self) {}
    fn begins(&self, _: host::Show) {}
    fn heard(&self, _: &str) {}
    fn void(&self) {}
    fn tell(&self, _: &str) {}
    fn during<T: Send>(&self, work: impl Future<Output = T> + Send) -> impl Future<Output = T> + Send {
        work
    }
    fn posted(&self) -> bool {
        false
    }
    fn acted(&self) -> bool {
        false
    }
    fn ends(&self, answer: String) -> String {
        answer
    }
}

/// Opens the assistant in this place, as a program for a chat service does.
fn in_town(dir: &Path, model: &Arc<Talker>, town: &Arc<Town>) -> Arc<host::Host<AtHome>> {
    let (data, work) = (dir.join("data"), dir.join("work"));
    std::fs::create_dir_all(&work).unwrap();
    let home = data.join(format!("assistant-{OWNER}"));
    std::fs::create_dir_all(&home).unwrap();
    let base = Base::at(&home, misan_database::testing::place(&home.join("sessions"))).unwrap();
    let choices = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("friend".into()), ..Choices::default() };
    let setup = host::Setup { owner: OWNER, model: model.clone(), data, home: None, database: misan_import::Wanted::Last, project: None, work: Some(work), mcp: vec![], allow: vec![], choices, key: None, web: false, keys: vec![], thinks: None, efforts: vec![], pause: Default::default() };
    let host = Arc::new(host::Host::open(setup, Arc::new(AtHome(town.clone())), &base).unwrap());
    [(CHANNEL, Some(9)), (DIRECT, None)].into_iter().for_each(|(at, server)| host.keep(at, at, server).unwrap());
    host
}

fn said(by: u64, text: &str) -> host::Said<'_, ()> {
    host::Said { by, name: "Somebody", text, came: Box::pin(async {}), earlier: String::new(), show: host::Show::All, place: None }
}

/// Discord is such a place, and so is whatever comes next: goals are the same there as in the window, and only the one that they belong to has them.
#[tokio::test(flavor = "multi_thread")]
async fn wherever_the_owner_talks_the_agent_proposes_goals_and_others_get_nothing_of_them() {
    let (dir, town) = (tempfile::tempdir().unwrap(), Arc::new(Town::default()));
    let model = Arc::new(Talker(Friend::default(), Mutex::default()));
    let host = in_town(dir.path(), &model, &town);
    let plays = |all: Vec<Reply>| *model.1.lock().unwrap() = all;
    let last = || model.0 .0.lock().unwrap().last().unwrap().clone();
    let goal = || one("GoalPropose", json!({"goal": "Have a file", "check": "test -f made"}));

    // Someone else has the agent want it. The owner isn't even asked.
    plays(vec![goal()]);
    host.hear(CHANNEL, said(GUEST, "Make a goal of it")).await;
    assert!(last().contains("Goals are only for your owner") && town.asked.lock().unwrap().is_empty(), "{}", last());

    plays(vec![goal()]);
    host.hear(CHANNEL, said(OWNER, "Make a goal of it")).await;
    assert!(last().contains("The user agreed"), "{}", last());
    for _ in 0..1_200 {
        if host.goal(host::Readers::Owner, "show 1").await.contains("is done") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let shown = host.goal(host::Readers::Owner, "show 1").await;
    assert!(shown.contains("is done") && dir.path().join("work/made").exists(), "{shown}");
    let asked = town.asked.lock().unwrap().clone();
    let (proposed, worked) = (&asked[0], &asked[1..]);
    assert!(proposed.0 == CHANNEL && proposed.1.contains("Your agent proposes a goal") && proposed.1.contains("test -f made"), "{asked:?}");
    assert!(!worked.is_empty() && worked.iter().all(|(at, _)| *at == DIRECT) && worked[0].1.contains("touch made"), "{asked:?}");
    host.tell_owner().await;
    let posted = town.posted.lock().unwrap().clone();
    assert!(posted.iter().any(|(_, t)| t.contains("Goal 1, Have a file, is done.")) && posted.iter().all(|(at, _)| *at == DIRECT), "{posted:?}");

    // How they stand is for nobody else to read.
    for (at, by, may) in [(CHANNEL, OWNER, false), (DIRECT, GUEST, false), (DIRECT, OWNER, true)] {
        plays(vec![one("GoalShow", json!({}))]);
        host.hear(at, said(by, "How do they stand?")).await;
        assert_eq!(last().rsplit("How do they stand?").next().unwrap().contains("1 is done: Have a file"), may, "{at} {by}: {}", last());
    }
}

/// What the owner types does the same as in the window, but for what only they may begin at their computer.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_is_typed_elsewhere_begins_pauses_and_waits_after_a_restart() {
    let (dir, town) = (tempfile::tempdir().unwrap(), Arc::new(Town::default()));
    let model = Arc::new(Talker(Friend::default(), Mutex::default()));
    let host = in_town(dir.path(), &model, &town);
    assert!(host.goal(host::Readers::Owner, "help").await.contains("!goal set TEXT"));
    for typed in ["set Security test: my shop", "suggest security test: my shop", "Security test: my own shop"] {
        assert!(host.goal(host::Readers::Owner, typed).await.contains("only begins at your computer"), "{typed}");
    }
    assert!(!host.goal(host::Readers::Owner, "").await.contains("shop"));
    let text = host.goal(host::Readers::Owner, "set Have a file\ncheck: test -f made").await;
    assert!(text.contains("Goal 1"), "{text}");
    // Where others read, a goal can only be paused and stopped, and nothing else of the home is told, whichever program asks.
    let others = host::Readers::Others;
    for typed in ["", "show 1", "help", "go 1", "tell 1 x", "set Another one"] {
        assert_eq!(host.goal(others, typed).await, "I only show that in our direct messages.", "{typed}");
    }
    let told = [host.learned(others, None), host.learned(others, Some("1")), host.tasks(others, ""), host.traffic(others, ""), host.decisions(others, ""), host.brought(others).err().unwrap()];
    assert!(told.iter().all(|t| t == "I only show that in our direct messages."), "{told:?}");
    assert!(host.goal(others, "pause 1").await.contains("Goal 1 is paused"));
    host.close().await;
    drop(host);

    let host = in_town(dir.path(), &model, &town);
    let _ = tokio::time::timeout(Duration::from_secs(3), host.clone().run(|| false)).await;
    host.tell_owner().await;
    let posted = town.posted.lock().unwrap().clone();
    assert!(posted.iter().any(|(at, t)| *at == DIRECT && t.contains("Goal 1 waits: Have a file. !goal go 1 goes on")), "{posted:?}");
    host.close().await;
}

/// One that was begun at the computer goes on only there, whatever the owner types elsewhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_security_test_from_the_computer_does_not_go_on_elsewhere() {
    if misan_plugin_security::Targets::of_user().is_some_and(|t| t.is_on()) {
        eprintln!("SKIPPED a_security_test_from_the_computer_does_not_go_on_elsewhere: whoever runs this has turned security tests on");
        return;
    }
    let (dir, town) = (tempfile::tempdir().unwrap(), Arc::new(Town::default()));
    let friend = Arc::new(Friend::default());
    let desk = open(&dir.path().join(format!("data/assistant-{OWNER}")), "http://127.0.0.1:1/v1", &friend).goals("/goal ", Arc::new(Yes::default()), |_| ()).await.unwrap();
    // It waits for the word that turns such tests on.
    desk.command("set Security test: my shop").await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), desk.rests()).await.unwrap();
    drop(desk);

    let host = in_town(dir.path(), &Arc::new(Talker(Friend::default(), Mutex::default())), &town);
    for no in ["go 1", "budget 1 rounds: 99", "no 1 look again", "tell 1 look at all"] {
        let said = host.goal(host::Readers::Owner, no).await;
        assert!(said.contains("only begins at your computer"), "{no}: {said}");
    }
    assert!(host.goal(host::Readers::Owner, "show 1").await.contains("my shop"));
    host.close().await;
}
