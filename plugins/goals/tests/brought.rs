//! Facts can rest on what other plugins recorded, beside their calls, and only for as long as that is as it was.

mod common;
#[path = "common/sessions.rs"]
mod sessions;
#[path = "common/working.rs"]
mod working;
use common::*;
use misan_database::testing::beside;
use misan_database::Place;
use misan_harness::evidence::{Evidence, Shown};
use misan_harness::model::Model;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::guard::Answer;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::json;
use sessions::*;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use working::{Does, User};

/// Stands in for a plugin that records requests. The sum of each is that of nothing real.
#[derive(Default)]
struct Requests {
    all: Mutex<Vec<Shown>>,
    kept: Mutex<Vec<(String, String)>>,
    asked: Mutex<Vec<String>>,
}

impl Requests {
    fn new() -> Arc<Requests> {
        let new = Requests::default();
        for (id, line) in [("1a2b3c", "GET https://a.example/ 200"), ("1a2f00", "GET https://b.example/ 404"), ("77aa00", "POST https://c.example/ 500")] {
            new.all.lock().unwrap().push(Shown { id: id.into(), line: line.into(), sha256: format!("sum of {id}"), from_others: false, folders: vec![], session: None });
        }
        Arc::new(new)
    }
    fn change(&self, id: &str, how: impl FnOnce(&mut Shown)) {
        how(self.all.lock().unwrap().iter_mut().find(|s| s.id == id).unwrap());
    }
}

impl Evidence for Requests {
    fn what(&self) -> &str {
        "request"
    }
    fn newest(&self, session: &str, most: usize) -> Result<Vec<(String, String)>, String> {
        self.asked.lock().unwrap().push(session.into());
        Ok(self.all.lock().unwrap().iter().rev().take(most).map(|s| (s.id.clone(), s.line.clone())).collect())
    }
    fn keep(&self, id: &str, goal: &str) -> Result<String, String> {
        let all = self.all.lock().unwrap();
        let found: Vec<_> = all.iter().filter(|s| s.id.starts_with(id)).collect();
        let [one] = found.as_slice() else { return Err(format!("{} requests begin like this.", found.len())) };
        self.kept.lock().unwrap().push((goal.into(), one.id.clone()));
        Ok(one.sha256.clone())
    }
    fn check(&self, id: &str, goal: &str) -> Result<Shown, String> {
        let kept = self.kept.lock().unwrap();
        let is_kept = |s: &&Shown| s.id.starts_with(id) && kept.contains(&(goal.into(), s.id.clone()));
        self.all.lock().unwrap().iter().find(is_kept).cloned().ok_or("It is not kept for this goal.".into())
    }
    fn release(&self, goal: &str) -> Result<(), String> {
        self.kept.lock().unwrap().retain(|(g, _)| g != goal);
        Ok(())
    }
}

struct Work {
    _dir: tempfile::TempDir,
    place: Place,
    goals: Goals,
    id: TaskId,
    all: Sessions,
    requests: Arc<Requests>,
    _running: Running,
}

impl Work {
    fn new() -> Work {
        let ((dir, place), all, requests) = (place(), Sessions::new(), Requests::new());
        let goals = open(&place).brings(vec![requests.clone()]);
        let id = goals.add(&NewTask { project: all.project().to_str().unwrap().into(), ..new("The task") }).unwrap();
        let running = goals.start_next(1).unwrap().unwrap();
        Work { _dir: dir, place, goals, id, all, requests, _running: running }
    }
    fn tools(&self, model: Arc<dyn Model>) -> Tools {
        self.goals.tools(self.id, Role::Alone, model).unwrap()
    }
    fn saved(&self) -> i64 {
        beside(&self.place, &format!("INSERT INTO goal_calls(task, by, session, tool, input, output, ran) VALUES({}, 'c', 's', 'WebFetch', 'x', 'x', TRUE)", self.id));
        count(&self.place, "SELECT max(id) FROM goal_calls")
    }
    async fn note(&self, call: &[i64], brought: &[&str]) -> (String, bool) {
        self.all.call(&self.tools(local()), "GoalNote", json!({"text": "The page is there", "calls": call, "brought": brought})).await
    }
    fn graph(&self) -> Graph {
        self.goals.earlier(self.id).unwrap().unwrap().graph().unwrap()
    }
    fn fact(&self) -> Node {
        self.graph().nodes.into_iter().rev().find(|n| n.kind == Kind::Fact).unwrap()
    }
    fn facts(&self) -> usize {
        self.graph().nodes.iter().filter(|n| n.kind == Kind::Fact).count()
    }
    async fn look(&self, id: NodeId) -> String {
        self.all.call(&self.tools(local()), "GoalLook", json!({"id": id.0})).await.0
    }
    fn report(&self) -> String {
        self.goals.earlier(self.id).unwrap().unwrap().report().unwrap().to_string()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fact_brings_a_recorded_request_and_it_is_looked_at_anew_each_time() {
    let w = Work::new();
    let call = w.saved();
    let (said, error) = w.note(&[call], &["request 1a2b", "request 1a2b3c"]).await;
    assert!(!error, "{said}");
    // The whole id is saved, and it is kept for this goal.
    let is = Brought { what: "request".into(), id: "1a2b3c".into(), sha256: "sum of 1a2b3c".into(), line: "GET https://a.example/ 200".into() };
    assert_eq!(w.graph().brought, [(w.fact().id, is)]);
    assert!(w.requests.kept.lock().unwrap().iter().all(|k| *k == (format!("goal {}", w.id), "1a2b3c".into())));
    assert!(w.all.call(&w.tools(local()), "GoalLook", json!({})).await.0.contains("[with request 1a2b3c]"));
    let line = "request 1a2b3c, GET https://a.example/ 200";
    let (one, report) = (w.look(w.fact().id).await, w.report());
    assert!(one.contains(line) && report.contains(line) && !format!("{one}{report}").contains("shows nothing"), "{one}\n{report}");

    // What is different since shows nothing, and neither does what is gone.
    w.requests.change("1a2b3c", |s| s.sha256 = "another".into());
    let (one, report) = (w.look(w.fact().id).await, w.report());
    assert!(one.contains("it is different since the fact was recorded, so it shows nothing") && report.contains("it is different since"), "{one}\n{report}");
    w.requests.all.lock().unwrap().clear();
    assert!(w.look(w.fact().id).await.contains("it can't be read, so it shows nothing now: It is not kept"));
    // As in a program that has no such plugin.
    let other = open(&w.place).earlier(w.id).unwrap().unwrap().report().unwrap().to_string();
    assert!(other.contains("nobody here can look at it"), "{other}");
}

#[tokio::test(flavor = "multi_thread")]
async fn it_takes_no_place_of_a_call_and_a_wrong_one_gets_the_list_of_those_there_are() {
    let w = Work::new();
    // The harness has to have seen something, whatever another plugin recorded.
    let (said, error) = w.note(&[], &["request 1a2b"]).await;
    assert!(error && said.contains("a fact needs the numbers of the calls") && w.requests.kept.lock().unwrap().is_empty(), "{said}");
    let call = w.saved();
    let (said, error) = w.note(&[call], &["fact #13"]).await;
    assert!(error && said.contains("Leave it out of brought"), "{said}");
    for wrong in ["request 1a2", "request 99", "page 1a2b", "77", ""] {
        let (said, error) = w.note(&[call], &[wrong]).await;
        // With one kind of thing, its id alone is enough.
        assert_eq!(error, wrong != "77", "{wrong}: {said}");
        assert!(!error || said.contains("The newest of yours are:\nrequest 77aa00: POST https://c.example/ 500\nrequest 1a2f00"), "{said}");
    }
    assert_eq!(w.facts(), 1);
    assert!(w.requests.asked.lock().unwrap().iter().all(|s| !s.is_empty()));
    let many = vec!["request 77"; 21];
    assert!(w.note(&[call], &many).await.0.contains("can bring 20 things at most"));
    // Handing something in with one takes a call as well, else it would be lost.
    let (said, error) = w.all.call(&w.tools(local()), "GoalDone", json!({"text": "Done", "brought": ["request 77"]})).await;
    assert!(error && said.contains("needs the numbers of the calls"), "{said}");
}

/// The list of the newest can hold what a page said, so the session has heard others then. So has a fact with such a request.
#[tokio::test(flavor = "multi_thread")]
async fn what_others_wrote_in_a_request_stays_theirs_and_its_folders_stay_closed() {
    let w = Work::new();
    let call = w.saved();
    let run = w.all.run(&w.tools(local()), &[
        ("GoalNote", json!({"text": "Before", "calls": [call]})),
        ("GoalNote", json!({"text": "x", "calls": [call], "brought": ["request 99"]})),
        ("GoalNote", json!({"text": "After", "calls": [call]})),
    ]).await;
    assert!(run.results[1].error);
    let of: Vec<_> = w.graph().nodes.iter().filter(|n| n.kind == Kind::Fact).map(|n| (n.text.clone(), n.from_others)).collect();
    assert_eq!(of, [("Before".into(), false), ("After".into(), true)]);

    w.requests.change("1a2b3c", |s| (s.from_others, s.folders) = (true, vec!["/private".into()]));
    assert!(!w.note(&[call], &["request 1a2b"]).await.1);
    assert!(w.fact().from_others && w.fact().folders.contains(&PathBuf::from("/private")));
    let shown = w.all.call(&w.tools(cloud()), "GoalLook", json!({"id": w.fact().id.0})).await.0;
    assert!(!shown.contains("a.example"), "{shown}");
    // Nobody knows where this one is from.
    w.requests.change("77aa00", |s| s.from_others = true);
    assert!(!w.note(&[call], &["request 77"]).await.1);
    assert!(w.fact().folders.contains(&PathBuf::from("/")), "{:?}", w.fact().folders);
}

/// A page can repeat what was sent to it, and so what its session had read before.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_of_a_session_of_the_task_is_from_the_folders_which_that_had_seen() {
    let w = Work::new();
    let call = w.saved();
    let project = w.all.project().to_path_buf();
    let of = |session: &str, folders: &str| beside(&w.place, &format!(
        "INSERT INTO goal_calls(task, by, session, tool, input, output, ran, folders) VALUES({}, '{session}', '{session}', 'Bash', 'x', 'x', TRUE, '{{{folders}}}')", w.id));
    of("worker", "/read");
    of("quiet", "");
    beside(&w.place, &format!("INSERT INTO goal_heard(task, session, folder) VALUES({}, 'worker', '/told'), ({}, 'hears', '/told')", w.id, w.id));
    // One of another task says nothing here.
    let other = w.goals.add(&new("Another")).unwrap();
    beside(&w.place, &format!("INSERT INTO goal_heard(task, session, folder) VALUES({other}, 'elsewhere', '/other')"));
    for (session, more, is_known) in [
        (Some("worker"), &["/read", "/told"][..], true), (Some("hears"), &["/told"], true), (Some("quiet"), &[], true),
        (Some("elsewhere"), &["/"], false), (Some("nobody"), &["/"], false), (None, &["/"], false),
    ] {
        w.requests.change("77aa00", |s| (s.from_others, s.session) = (true, session.map(String::from)));
        assert!(!w.note(&[call], &["request 77"]).await.1);
        let fact = w.fact();
        assert!(fact.from_others && more.iter().all(|f| fact.folders.contains(&f.into())), "{session:?}: {:?}", fact.folders);
        assert_eq!(!fact.folders.contains(&PathBuf::from("/")), is_known, "{session:?}: {:?}", fact.folders);
        assert!(!is_known || fact.folders.iter().any(|f| f.ends_with(project.file_name().unwrap())), "{session:?}: {:?}", fact.folders);
        assert!(!fact.folders.contains(&PathBuf::from("/other")));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_goal_keeps_nothing() {
    let w = Work::new();
    let call = w.saved();
    assert!(!w.note(&[call], &["request 1a2b"]).await.1);
    let (goals, id) = (w.goals.clone(), w.id);
    goals.task(id, "user").unwrap().unwrap().stop().unwrap();
    assert!(try_sql(&w.place, "DELETE FROM goal_brought").is_err() && try_sql(&w.place, "UPDATE goal_brought SET sha256 = 'x'").is_err());
    goals.delete(id).unwrap();
    assert!(w.requests.kept.lock().unwrap().is_empty());
    assert_eq!(count(&w.place, "SELECT count(*) FROM goal_brought"), 0);
}

/// 3.14. The other agent hears what the request is, and that one which changed since shows nothing.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_judges_hears_that_a_request_is_different_by_now() {
    let ((dir, place), requests) = (place(), Requests::new());
    let project = dir.path().join("p");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("a.txt"), "a").unwrap();
    let goals = open(&place).brings(vec![requests.clone()]);
    let task = NewTask { project: project.to_str().unwrap().into(), goals: vec![("Look at the page".into(), Proof::Judged)], ..new("The task") };
    goals.add(&task).unwrap();
    let at = place.clone();
    let changes = requests.clone();
    let model = Does::new(move |_, n| Ok(match n {
        0 => calls(&[("Read", json!({"file_path": "a.txt"}))]),
        1 => {
            let call = count(&at, "SELECT max(id) FROM goal_calls");
            calls(&[("GoalNote", json!({"text": "The page is there", "calls": [call], "brought": ["request 1a2b"]}))])
        }
        2 => says("Done."),
        _ => {
            changes.change("1a2b3c", |s| s.sha256 = "another".into());
            says("Done, really.")
        }
    }));
    let judge = Judges::says(|a| a.answer(if a.text.contains("so it shows nothing") { &[] } else { &[(1, "Look once more")] }, false));
    let mode = goals.mode(goals.start_next(1).unwrap().unwrap()).unwrap().waits(vec![Duration::from_millis(10); 2]);
    let mut c = Config::new(model, Settings::new(&project).unwrap(), User::new(Answer::Yes));
    c.skills.clear();
    c.judge = Some(judge.clone());
    let mut agent = session::start(mode.prepares(c)).await.unwrap();
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    let asked = judge.asked.lock().unwrap();
    assert_eq!((r.task.state, asked.len()), (TaskState::Done, 2), "{r}");
    let line = "request 1a2b3c, GET https://a.example/ 200";
    assert!(asked[0].text.contains(line) && !asked[0].text.contains("shows nothing"), "{}", asked[0].text);
    assert!(asked[1].text.contains(&format!("{line} [it is different since the fact was recorded, so it shows nothing]")), "{}", asked[1].text);
}

/// R4. Who has no such plugin gets the same tools as before.
#[tokio::test(flavor = "multi_thread")]
async fn only_with_such_a_plugin_the_tools_speak_of_it() {
    for (brings, n) in [(vec![Requests::new() as Arc<dyn Evidence>], 2), (vec![], 0)] {
        let (dir, place) = place();
        let project = dir.path().join("p");
        std::fs::create_dir(&project).unwrap();
        let goals = open(&place).brings(brings);
        goals.add(&NewTask { project: project.to_str().unwrap().into(), goals: vec![("x".into(), Proof::Judged)], ..new("The task") }).unwrap();
        let found = Arc::new(Mutex::new(vec![]));
        let to = found.clone();
        let model = Does::new(move |r, _| {
            let all = r.tools.iter().filter(|t| t.schema.to_string().contains("\"brought\"") && t.schema.to_string().contains("request 1a2b"));
            *to.lock().unwrap() = all.map(|t| t.name.clone()).collect::<Vec<_>>();
            Ok(says("Done."))
        });
        let mode = goals.mode(goals.start_next(1).unwrap().unwrap()).unwrap();
        let mut c = Config::new(model, Settings::new(&project).unwrap(), User::new(Answer::Yes));
        c.skills.clear();
        c.judge = Some(Judges::agrees());
        let mut agent = session::start(mode.prepares(c)).await.unwrap();
        mode.work(&mut agent, &mut |_| {}).await.unwrap();
        assert_eq!(found.lock().unwrap().len(), n, "{:?}", found.lock().unwrap());
    }
}
