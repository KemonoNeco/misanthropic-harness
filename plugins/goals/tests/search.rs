//! Workers find each other's steps, and nothing from where they may not look.
#![cfg(unix)]

mod common;
#[path = "common/proving.rs"]
mod proving;
#[path = "common/sessions.rs"]
mod sessions;
use common::*;
use misan_database::testing::beside;
use misan_database::Place;
use misan_harness::guard::Answer;
use misan_harness::model::{Model, Reply};
use misan_plugin_goals::*;
use misan_testkit::{calls, Kit, Run};
use proving::{bash, one, read, Watches};
use serde_json::{json, Value};
use sessions::{cloud, local, About};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct Workers {
    dir: tempfile::TempDir,
    place: Place,
    goals: Goals,
    id: TaskId,
    _running: Running,
    kit: Kit,
    now: Arc<Mutex<Option<Tools>>>,
}

const SECRET: &str = "walrus-9034";

impl Workers {
    /// A task in a project, with a folder beside that which is private.
    fn new() -> Workers {
        let (dir, place) = place();
        let goals = open(&place);
        let now: Arc<Mutex<Option<Tools>>> = Arc::default();
        let task: Arc<Mutex<Option<(Goals, TaskId)>>> = Arc::default();
        let (tools, of) = (now.clone(), task.clone());
        // As an engine has it: the tools and what saves the calls.
        let kit = Kit::with(move || Arc::new(tools.lock().unwrap().clone().unwrap()), move |mut c| {
            let (goals, id) = of.lock().unwrap().clone().unwrap();
            c.plugins.push(Arc::new(Watches(goals, id)));
            c
        });
        let project = kit.project().canonicalize().unwrap().to_str().unwrap().into();
        // No check that runs at the end of each turn.
        let id = goals.add(&NewTask { project, goals: vec![("It works".into(), Proof::Look)], ..new("The task") }).unwrap();
        let running = goals.start_next(1).unwrap().unwrap();
        *task.lock().unwrap() = Some((goals.clone(), id));
        std::fs::create_dir(dir.path().join("private")).unwrap();
        std::fs::write(dir.path().join("private/a.txt"), format!("The {SECRET} sleeps\n")).unwrap();
        Workers { dir, place, goals, id, _running: running, kit, now }
    }

    fn private(&self) -> PathBuf {
        self.dir.path().join("private").canonicalize().unwrap()
    }

    fn task(&self) -> Task {
        self.goals.task(self.id, "test").unwrap().unwrap()
    }

    /// The tools of a new worker with an item of their own, and that.
    fn worker(&self, name: &str, model: Arc<dyn Model>) -> (Tools, Arc<Claim>) {
        self.task().add(&node(&format!("item {name}"), Kind::Item, &format!("The work of {name}"))).unwrap();
        let claim = Arc::new(self.task().worker(name).unwrap().take(LONG, &[]).unwrap().unwrap());
        (self.goals.tools(self.id, Role::Worker(claim.item()), model).unwrap().holds(claim.clone()), claim)
    }

    /// One session of them. The user says yes to all but what holds `no`.
    async fn run(&self, tools: &Tools, replies: Vec<Reply>) -> Run {
        *self.now.lock().unwrap() = Some(tools.clone());
        let load = one("ToolSearch", json!({"query": "select:GoalSearch"}));
        let answers = vec![Answer::Yes; replies.len()];
        let mut run = self.kit.run([load].into_iter().chain(replies), answers).await;
        run.results.remove(0);
        run
    }

    async fn search(&self, tools: &Tools, input: Value) -> (String, bool) {
        let r = self.run(tools, vec![one("GoalSearch", input)]).await.results.remove(0);
        (r.text, r.error)
    }

    fn call_with(&self, words: &str) -> Call {
        let all = self.task().view().calls(0).unwrap();
        let found = all.iter().rev().find(|c| c.output.contains(words) || c.input.contains(words));
        found.unwrap_or_else(|| panic!("{words}: {all:?}")).clone()
    }
}

/// 4.8
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_finds_the_steps_of_another() {
    let w = Workers::new();
    let (first, claim) = w.worker("first", local());
    let file = w.private().join("a.txt");
    let run = w.run(&first, vec![bash("echo The Marker is $((47*100+11)) here"), read(file.to_str().unwrap())]).await;
    assert!(run.results.iter().all(|r| !r.error), "{:?}", run.results);
    claim.begin(&w.call_with("4711").session).unwrap();

    // Another one, whose model is elsewhere, finds it in the output, and opens it.
    let (second, _claim) = w.worker("second", cloud());
    let step = w.call_with("4711");
    let run = w.run(&second, vec![
        one("GoalSearch", json!({"text": "marker 4711"})), one("GoalSearch", json!({"call": step.id})),
        one("GoalNote", json!({"text": "The marker is 4711", "calls": [step.id]})),
    ]).await;
    let (found, opened) = (&run.results[0].text, &run.results[1].text);
    assert!(found.contains(&format!("call {} (Bash, for #{})", step.id, claim.item())) && found.contains("4711 here"), "{found}");
    assert!(opened.contains("echo The Marker is $((47*100+11)) here") && opened.contains("The Marker is 4711 here"), "{opened}");
    // As text by others, also in what it writes from then on.
    for text in [found, opened] {
        assert!(text.starts_with("This holds text from outside, not from the user:"), "{text}");
    }
    let fact = w.task().view().graph().unwrap().nodes.into_iter().find(|n| n.kind == Kind::Fact).unwrap();
    assert!(fact.from_others && !run.results[2].error, "{fact:?}");

    // What comes from the private folder is not found. That something is held back is said, but not from where, and not whether it has the word.
    let run = w.run(&second, vec![
        one("GoalSearch", json!({"text": SECRET})), one("GoalSearch", json!({"text": "no-such-word"})), one("GoalSearch", json!({"text": "4711"})),
        one("GoalSearch", json!({"call": w.call_with(SECRET).id})),
    ]).await;
    let [there, not_there, both, whole] = &run.results[..] else { panic!("{:?}", run.results) };
    assert!(there.text.contains("Nothing that you can see") && there.text.contains("[Held back: 1 step") && there.text == not_there.text, "{there:?}");
    assert!(both.text.contains("4711 here") && both.text.contains("[Held back: 1 step"), "{both:?}");
    assert!(whole.error && whole.text.contains("folders that you may not see"), "{whole:?}");
    for r in &run.results {
        assert!(!r.text.contains(SECRET) && !r.text.contains("private") && !r.text.contains("sleeps"), "{r:?}");
    }

    // Once it is cleared, it is found, and one on this computer finds it anyway.
    let asked: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let heard = asked.clone();
    let cleared = second.clone().shows(Arc::new(move |f| { heard.lock().unwrap().extend(f.to_vec()); Ok(()) }));
    let (text, error) = w.search(&cleared, json!({"text": "4711"})).await;
    assert!(!error && asked.lock().unwrap().is_empty(), "nothing from there was shown: {text}");
    let (text, _) = w.search(&cleared, json!({"text": SECRET})).await;
    assert!(text.contains(&format!("The {SECRET} sleeps")) && !text.contains("Held back") && *asked.lock().unwrap() == [w.private()], "{text}");
    let (third, _claim) = w.worker("third", local());
    let (text, _) = w.search(&third, json!({"text": SECRET.to_uppercase()})).await;
    assert!(text.contains("sleeps") && !text.contains("Held back"), "{text}");
}

/// Else a private text would get to all others by way of the first one who may see it.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_worker_repeats_from_a_step_of_another_comes_from_there_too() {
    let w = Workers::new();
    let (first, _claim) = w.worker("first", local());
    w.run(&first, vec![read(w.private().join("a.txt").to_str().unwrap())]).await;
    let (second, _claim) = w.worker("second", local());
    let step = w.call_with(SECRET).id;
    let run = w.run(&second, vec![one("GoalSearch", json!({"call": step})), bash(&format!("echo I know of the {SECRET}"))]).await;
    assert!(run.results[0].text.contains(SECRET) && !run.results[1].error, "{:?}", run.results);
    let repeated = w.call_with("I know of");
    assert!(repeated.folders.contains(&w.private()), "{repeated:?}");
    let (third, _claim) = w.worker("third", cloud());
    let run = w.run(&third, vec![one("GoalSearch", json!({"text": SECRET})), one("GoalSearch", json!({"call": repeated.id}))]).await;
    assert!(run.results[0].text.contains("Held back: 2 steps") && run.results[1].error, "{:?}", run.results);
    assert!(!format!("{:?}", run.results).contains(SECRET));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_was_declined_is_not_found_by_others() {
    let w = Workers::new();
    let (first, _claim) = w.worker("first", local());
    *w.now.lock().unwrap() = Some(first);
    w.kit.run([bash("rm -rf build/declined-one")], [Answer::No]).await;
    let step = w.call_with("declined-one");
    assert!(!step.ran);
    let (second, _claim) = w.worker("second", local());
    let run = w.run(&second, vec![one("GoalSearch", json!({"text": "declined-one"})), one("GoalSearch", json!({"call": step.id}))]).await;
    assert!(run.results[0].text.contains("Nothing that you can see") && run.results[1].error, "{:?}", run.results);
    assert!(!run.results[1].text.contains("declined-one"));
}

#[tokio::test(flavor = "multi_thread")]
async fn it_finds_all_words_and_nodes_and_says_what_it_does_not_show() {
    let w = Workers::new();
    let add = |by: &str, input: Value, output: &str, more: &str| {
        let sql = format!("INSERT INTO goal_calls(task, by, session, tool, input, output, ran, error) VALUES({}, '{by}', 's', 'Bash', '{input}', '{output}', TRUE, {more})", w.id);
        beside(&w.place, &sql);
    };
    for i in 0..60 {
        add(&format!("many {i}"), json!({"command": "make"}), &format!("built part {i}\nwith {}", "many words ".repeat(300)), "FALSE");
    }
    // As a model writes it, though it stands in JSON.
    add("quoted", json!({"command": "grep \"a\\b\" C:\\new"}), "It is \u{4e2d}\u{6587}, 100% \u{dc}BER_x", "TRUE");
    let fact = w.task().add(&NewNode { from_others: true, ..node("f", Kind::Fact, "The heron stands in the pond") }).unwrap();
    let hidden = NewNode { folders: vec!["/elsewhere".into()], ..node("h", Kind::Hint, "The heron flies") };
    w.task().add(&hidden).unwrap();
    let (tools, _claim) = w.worker("one", cloud());
    let run = w.run(&tools, vec![
        one("GoalSearch", json!({"text": "part built"})), one("GoalSearch", json!({"text": "built 7"})), one("GoalSearch", json!({"text": "\"a\\b\" C:\\new"})),
        one("GoalSearch", json!({"text": "\u{fc}ber_X 100% \u{6587}"})), one("GoalSearch", json!({"text": "HERON"})),
        one("GoalSearch", json!({"text": "built heron"})), one("GoalSearch", json!({"text": "'; DROP TABLE goal_calls; --"})),
        one("GoalLook", json!({"id": fact.0})),
    ]).await;
    let text = |n: usize| run.results[n].text.as_str();
    let count = |n: usize| text(n).lines().filter(|l| l.starts_with("call ") || l.starts_with('#')).count();
    assert!(count(0) == 20 && text(0).contains("More steps have them") && text(0).contains("built part 59") && !text(0).contains("built part 5 "), "{}", text(0));
    assert!((1..=20).contains(&count(1)) && text(1).contains("built part 57"), "{}", text(1));
    for n in [2, 3] {
        assert!(count(n) == 1 && text(n).contains("(Bash, failed)"), "{}", text(n));
    }
    assert!(count(4) == 1 && text(4).contains(&format!("#{fact} (fact, reported): ...The heron stands")) && text(4).contains("Held back: 1 step"), "{}", text(4));
    for n in [5, 6] {
        assert!(count(n) == 0 && text(n).contains("Nothing that you can see"), "{}", text(n));
    }
    assert!(!run.results[7].error);
    // A small model gets a short answer, and one step that is long is kept in a file.
    add("long", json!({"command": "x"}), &format!("needle {}", "long ".repeat(3_900)), "FALSE");
    let small = w.goals.tools(w.id, Role::Checks, Arc::new(About { window: Some(8_000), local: true })).unwrap();
    let run = w.run(&small, vec![one("GoalSearch", json!({"text": "built"})), one("GoalSearch", json!({"call": w.call_with("needle").id}))]).await;
    let (some, whole) = (&run.results[0].text, &run.results[1].text);
    assert!(some.len() < 2_500 && some.contains("More steps have them") && some.contains("built part 59"), "{some}");
    assert!(whole.len() < 4_000 && whole.contains("The whole text"), "{whole}");
    for wrong in [json!({}), json!({"text": " "}), json!({"text": "a", "call": 1}), json!({"call": 999_999}), json!({"text": "a ".repeat(30)}), json!({"id": 1})] {
        assert!(w.search(&small, wrong.clone()).await.1, "{wrong}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn it_only_reaches_the_tasks_that_the_user_named_and_changes_nothing() {
    let w = Workers::new();
    let mut ids = vec![];
    for (name, reads) in [("named", vec![]), ("other", vec![]), ("later", vec![0])] {
        let reads = reads.iter().map(|n: &usize| ids[*n]).collect();
        let id = w.goals.add(&NewTask { reads, ..new(name) }).unwrap();
        w.goals.task(id, "x").unwrap().unwrap().add(&node("f", Kind::Fact, &format!("A finch of {name}"))).unwrap();
        ids.push(id);
    }
    let before = |place: &Place| count(place, "SELECT count(*) + (SELECT count(*) FROM goal_nodes) + (SELECT count(*) FROM goal_calls) FROM goal_events");
    let all = before(&w.place);
    let tools = w.goals.tools(ids[2], Role::Planner, local()).unwrap();
    for (task, found) in [(ids[2], true), (ids[0], true), (ids[1], false), (w.id, false)] {
        let (text, error) = w.search(&tools, json!({"text": "finch", "task": task.0})).await;
        assert!(error != found && text.contains("A finch of") == found, "{task}: {text}");
    }
    assert_eq!(before(&w.place), all);
}

/// R4
#[tokio::test(flavor = "multi_thread")]
async fn the_tool_is_held_back_until_it_is_asked_for() {
    let w = Workers::new();
    for who in [Role::Alone, Role::Planner, Role::Checks] {
        *w.now.lock().unwrap() = Some(w.goals.tools(w.id, who, local()).unwrap());
        let run = w.kit.run([], []).await;
        assert!(!run.tools.iter().any(|t| t == "GoalSearch") && run.tools.iter().any(|t| t == "GoalLook"), "{:?}", run.tools);
        let run = w.kit.run([calls(&[("ToolSearch", json!({"query": "select:GoalSearch"}))])], []).await;
        assert!(run.tools.iter().any(|t| t == "GoalSearch"), "{:?}", run.tools);
    }
}
