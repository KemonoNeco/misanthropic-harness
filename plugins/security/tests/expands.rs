//! A security test is a goal: what it finds goes into the graph of that goal, the planner follows it from there, and the gate holds all
//! workers together to the list of the user.
#![cfg(unix)]

mod common;

use common::*;
use futures::future::BoxFuture;
use misan_database::testing;
use misan_harness::guard::Answer;
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::json;
use std::sync::{Arc, Mutex};

type Says = Box<dyn Fn(&str, usize) -> Reply + Send + Sync>;

/// Replies by what it was told so far and by how often it replied in this session.
struct Made(Says, Mutex<Vec<String>>);

impl Made {
    fn new(f: impl Fn(&str, usize) -> Reply + Send + Sync + 'static) -> Arc<Made> {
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
fn leads(told: &str) -> Vec<String> {
    let Some((_, after)) = told.rsplit_once("no item is about:\n") else { return vec![] };
    let of = |l: &str| l.strip_prefix("- ").map(|l| l.split(" (").next().unwrap().split_once(' ').unwrap().1.to_string());
    after.lines().map_while(of).collect()
}

/// Three sites, of which each names the next. The user listed the first three, and the fourth is somebody else's.
#[tokio::test(flavor = "multi_thread")]
async fn a_test_grows_by_what_it_finds_and_stays_on_the_list() {
    let other = Server::new(|_| html("not yours"));
    let to_other = format!("<a href='http://other.example:{}/x'>x</a>", other.port());
    let three = Server::new(move |a| if a.path == "/admin" { html("All customers") } else { html(format!("<a href='/admin'>a</a>{to_other}")) });
    let to_three = format!("<a href='http://three.example:{}/'>3</a>", three.port());
    let two = Server::new(move |_| html(&to_three));
    let to_two = format!("<a href='http://two.example:{}/'>2</a>", two.port());
    let one = Server::new(move |_| html(&to_two));
    let at = |n: &str, s: &Server| format!("http://{n}.example:{}", s.port());
    let sites = [at("one", &one), at("two", &two), at("three", &three)];
    let h = Home::new(&sites.iter().map(String::as_str).collect::<Vec<_>>());
    ["one", "two", "three", "other"].iter().for_each(|n| h.names.lead(&format!("{n}.example"), &["127.0.0.1"]));

    let project = h.dir.path().canonicalize().unwrap().join("p");
    std::fs::create_dir(&project).unwrap();
    let goals = h.goals();
    let new = NewTask {
        alone: false,
        by: "look".into(), project: project.to_str().unwrap().into(), title: "Look".into(), criteria: vec![], frozen: vec![], reads: vec![],
        goals: vec![("Look for weaknesses in my sites".into(), Proof::Judged)], budget: Budget::default(),
    };
    let id = goals.add(&new).unwrap();
    let user = Arc::new(Window::says(Answer::No));
    let test = Arc::new(h.security().begin(&Window::says(Answer::Yes), &goals, id).await.unwrap());

    let planner = Made::new(|told, n| match leads(told).first() {
        Some(l) if n == 0 => calls(&[("GoalPlan", json!({"action": "item", "text": "Look at it", "about": [l]}))]),
        _ => says("Planned."),
    });
    let worker = Made::new(|told, n| {
        let (what, name) = told.split_once("It is about:\n- ").unwrap().1.lines().next().unwrap().split_once(' ').unwrap();
        match (n, what) {
            (0, "service") => calls(&[("TargetSite", json!({"target": name})), ("TargetApi", json!({"target": name}))]),
            (0, "domain") => calls(&[("TargetDns", json!({"name": name}))]),
            (0, "endpoint") => {
                let request = json!({"url": name.split_once(' ').unwrap().1});
                let check = json!({"text": "All customers"});
                let finding = json!({"title": "Open to all", "severity": "high", "request": request.clone(), "check": check});
                let all = [("TargetRequest", request), ("FindingAdd", finding), ("Bash", json!({"command": "touch never"}))];
                calls(&all[..if name.contains("/admin") { 3 } else { 1 }])
            }
            (1, _) => calls(&[("GoalDone", json!({"text": "Looked at it."}))]),
            _ => says("ok"),
        }
    });
    let judge = Made::new(|told, _| {
        let form = told.rsplit_once("{\"code\": \"").unwrap().1;
        let id: u64 = form.split_once("{\"id\": ").unwrap().1.split(',').next().unwrap().parse().unwrap();
        says(&json!({"code": form.split('"').next().unwrap(), "goals": [{"id": id, "met": "yes", "reason": "seen"}], "whole": "met"}).to_string())
    });
    let (at_project, asks) = (project.clone(), user.clone());
    let make: Make = Arc::new(move |model| {
        let mut c = Config::new(model, Settings::new(&at_project).map_err(|e| e.to_string())?, asks.clone());
        c.skills.clear();
        Ok(allowed(&["TargetSite", "TargetApi", "TargetDns", "TargetRequest", "FindingAdd"])(c))
    });
    let hand = |name: &str, m: Arc<Made>| {
        let hand = Hand::local(name, m);
        Hand { prepare: test.prepares(hand.prepare.clone()), ..hand }
    };
    let crew = Crew { judge: Some(hand("Judge", judge)), ..Crew::new(make, hand("Planner", planner.clone()), vec![hand("Worker", worker.clone())]) };
    let r = goals.engine(goals.start_next(1).unwrap().unwrap(), crew, Arc::new(|_, _| {})).unwrap().work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    assert!(user.1.lock().unwrap().is_empty(), "somebody was asked: {:?}", user.1.lock().unwrap());

    // Nothing is left to follow, and the way to each find is there.
    let graph = goals.task(id, "user").unwrap().unwrap().view().graph().unwrap();
    assert!(graph.leads().is_empty() && graph.coverage().iter().all(|c| c.looked + c.planned == c.all), "{:?}", graph.coverage());
    let admin = graph.things.iter().find(|t| t.name == format!("GET {}/admin", sites[2])).unwrap();
    assert_eq!(admin.ties, [(Tie::PartOf, "service".into(), sites[2].clone())]);
    let finding = graph.nodes.iter().find(|n| n.text.contains("Open to all")).unwrap();
    assert!(finding.state == State::Counts && admin.by.iter().any(|(n, sum)| *n == finding.id && sum.is_some()), "{finding:?}");
    // What is somebody else's was found, waits for the user, and was never reached.
    assert_eq!(other.connections(), 0);
    let outside: Vec<_> = graph.things.iter().filter(|t| t.outside).map(|t| t.name.as_str()).collect();
    assert!(outside.contains(&"other.example"), "{outside:?}");
    assert!(r.to_string().contains("left alone") && r.to_string().contains("looked at"), "{r}");
    // Workers have the rules of the test, whatever else they try.
    let told = worker.1.lock().unwrap().iter().find(|t| t.contains("Confirmed")).unwrap().clone();
    assert!(told.contains("Bash") && !project.join("never").exists(), "{told}");

    // With the goal, all that was found is deleted.
    goals.delete(id).unwrap();
    for t in ["security_tests", "security_notes", "security_findings", "security_tries", "goal_things"] {
        assert!(testing::ask(h.db.place(), &format!("SELECT 'x' FROM {t}")).is_empty(), "{t}");
    }
}

/// What another list allowed is said anew for this one, both ways.
#[tokio::test]
async fn a_new_test_of_a_goal_goes_by_its_own_list() {
    let h = Home::new(&["http://127.0.0.1:81"]);
    let (goals, id) = (h.goals(), h.goal());
    let begin = async || h.security().begin(&Window::says(Answer::Yes), &goals, id).await.unwrap();
    let inside = || {
        let graph = goals.task(id, "user").unwrap().unwrap().view().graph().unwrap();
        graph.things.iter().filter(|t| t.what == "service" && !t.outside).map(|t| t.name.clone()).collect::<Vec<_>>()
    };
    begin().await;
    assert_eq!(inside(), ["http://127.0.0.1:81"]);
    h.targets.add("http://127.0.0.1:82".parse().unwrap()).unwrap();
    h.targets.remove(&"http://127.0.0.1:81".parse().unwrap()).unwrap();
    begin().await;
    assert_eq!(inside(), ["http://127.0.0.1:82"]);
}
