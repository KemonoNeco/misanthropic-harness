//! What a planner and workers get of each other in a real engine: steps by search, and old work in short.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use futures::future::BoxFuture;
use misan_database::testing::beside;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use working::*;

fn loads() -> Reply {
    one("ToolSearch", json!({"query": "select:GoalSearch"}))
}

fn search(text: &str) -> Reply {
    one("GoalSearch", json!({ "text": text }))
}

/// The results that the model got so far.
fn results(r: &Request) -> String {
    let text = |m: &Message| if let Message::Results(all) = m { all.iter().map(|r| r.text.clone()).collect::<Vec<_>>().join("\n") } else { String::new() };
    r.messages.iter().map(text).collect::<Vec<_>>().join("\n")
}

/// 4.8, with the engine.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_and_the_planner_of_an_engine_find_what_a_worker_did() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let found: Arc<Mutex<Vec<String>>> = Arc::default();
    let (by_worker, by_planner) = (found.clone(), found.clone());
    let planner = Does::new(move |r, n| Ok(match n {
        0 => calls(&[("GoalPlan", json!({"action": "item", "text": "look"})), ("GoalPlan", json!({"action": "item", "text": "then make it"}))]),
        1 => says("planned"),
        // A later round has a conversation of its own.
        _ if replies(r) == 0 => loads(),
        _ if replies(r) == 1 => search("gull 4711"),
        _ => {
            by_planner.lock().unwrap().push(results(r));
            says("fine")
        }
    }));
    let worker = Does::new(move |r, _| {
        let is_second = all(r).contains("then make it");
        Ok(match replies(r) {
            0 if is_second => loads(),
            1 if is_second => search("gull 4711"),
            2 if is_second => {
                by_worker.lock().unwrap().push(results(r));
                bash("touch made")
            }
            0 => bash("echo The Gull is $((47*100+11))"),
            1 => hand_in("looked"),
            3 => hand_in("made"),
            _ => says("ok"),
        })
    });
    let r = t.work(planner.clone(), worker.clone()).await;
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    let found = found.lock().unwrap();
    assert!(found.len() >= 2 && found.iter().all(|f| f.contains("The Gull is 4711") && f.contains("text from outside, not from the user")), "{found:?}");
    // R4: until it is asked for, only its name is known.
    let sent = worker.sent.lock().unwrap();
    assert!(!sent[0].1.iter().any(|t| t.starts_with("GoalSearch ")) && sent[0].1.iter().any(|t| t.starts_with("ToolSearch ")));
}

/// 4.3, with the engine.
#[tokio::test(flavor = "multi_thread")]
async fn the_planner_gets_old_work_in_short() {
    let t = T::new(&[("Make it", check("true"))], Budget::default());
    let task = t.task();
    let old: Vec<NodeId> = (0..12).map(|i| {
        let id = task.add(&node(&format!("i{i}"), Kind::Item, &format!("Old work {i}"))).unwrap();
        task.set(id, State::Done, "done").unwrap();
        id
    }).collect();
    // As another program left it that did so many rounds.
    beside(&t.place, &format!("INSERT INTO goal_meters(id, task, rounds, until) VALUES('before', {}, {QUIET}, now())", t.id));
    let planner = Does::new(|_, _| Ok(says("fine")));
    let r = t.work(planner.clone(), Does::new(|_, _| unreachable!("there is no item"))).await;
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    let first = format!("{:?}", planner.sent.lock().unwrap()[0].2);
    assert!(first.contains(&format!("short for 12 nodes from #{} to #{}: 12 done", old[0], old[11])) && !first.contains("Old work"), "{first}");
}

/// Works like the other, and says whether it is on this computer.
struct Placed(Arc<Does>, bool);

impl Model for Placed {
    fn name(&self) -> &str {
        "placed"
    }
    fn is_local(&self) -> bool {
        self.1
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.0.reply(r, heard)
    }
}

/// The conversation of a worker that broke off goes to no model that may not see all that is in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_found_a_private_step_is_not_taken_over_elsewhere() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    beside(&t.place, &format!("INSERT INTO goal_calls(task, by, session, tool, input, output, ran, folders)
                               VALUES({}, 'x', 'old', 'Read', '{{}}', 'The walrus-9034 sleeps', TRUE, '{{/private}}')", t.id));
    let planner = Does::new(|_, n| Ok(if n == 0 { item("make it") } else { says("fine") }));
    // The user wants a break right after the search.
    let first = Does::new(|r, _| Ok(match replies(r) {
        0 => loads(),
        1 => search("walrus-9034"),
        _ => {
            assert!(results(r).contains("sleeps"), "{}", results(r));
            bash("touch second; sleep 30")
        }
    }));
    let engine = t.engine(t.crew(planner.clone(), Arc::new(Placed(first, true)), User::new(Answer::Yes)));
    let (e, second) = (engine.clone(), t.file("second"));
    let pause = tokio::spawn(async move {
        while !second.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        e.pause();
    });
    assert_eq!(engine.work().await.unwrap().task.state, TaskState::Paused);
    pause.await.unwrap();
    drop(engine);
    t.task().go_on().unwrap();
    let second = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("touch made"),
        1 => hand_in("made"),
        _ => says("ok"),
    }));
    let far = Hand { local: false, service: Some("far".into()), ..Hand::local("Far", Arc::new(Placed(second.clone(), false))) };
    let c = Crew { workers: vec![far], ..t.crew(planner, second.clone(), User::new(Answer::Yes)) };
    let r = t.engine(c).work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    assert!(second.sent.lock().unwrap().iter().all(|s| !format!("{:?}", s.2).contains("walrus")), "{}", second.last());
}
