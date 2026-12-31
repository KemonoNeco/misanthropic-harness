//! The planner looks after workers that take long: it sees what they did, writes to them, or takes the item away.

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use crew::*;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use working::*;

const QUIET: &str = "Nothing changed for a while";

fn tell(id: i64, text: &str) -> Reply {
    one("GoalPlan", json!({"action": "tell", "id": id, "text": text}))
}

fn guess(n: usize) -> Reply {
    one("Glob", json!({"pattern": format!("guess-{n}*")}))
}

/// The only place for a model on this computer is the worker's, which would never come to an end by itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_does_not_get_on_is_seen_and_corrected_with_one_place_for_both() {
    let t = T::new(&[("Count the hosts", Proof::Judged)], Budget::default());
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let sees = seen.clone();
    let planner = Does::new(move |r, n| {
        let told = all(r);
        Ok(match n {
            0 => item("Count the hosts"),
            _ if told.contains(QUIET) => {
                sees.lock().unwrap().push(told);
                tell(2, "Stop guessing names. LIST-THE-FOLDER and hand in.")
            }
            _ => says("All is planned."),
        })
    });
    let worker = Does::slow(Duration::from_millis(100), |r, n| Ok(if all(r).contains("LIST-THE-FOLDER") { hand_in("There are 3") } else { guess(n) }));
    let c = Crew { quiet: Duration::from_secs(2), local_at_once: 1, ..t.crew(planner, worker.clone(), User::new(Answer::Yes)) };
    let r = tokio::time::timeout(Duration::from_secs(60), t.engine(c).work()).await.expect("the planner never came to it").unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (1, 1)), "{r}");
    let seen = seen.lock().unwrap();
    assert!(seen[0].contains("#2 is being worked on, with ") && seen[0].contains("(Glob): {\"pattern\":\"guess-"), "{}", seen[0]);
    // It is the word of another agent there, and not of the user.
    let sent = worker.sent.lock().unwrap();
    assert!(sent.iter().all(|(_, _, m)| !m.iter().any(|m| matches!(m, Message::User(_)))));
}

/// An item that was wrong gets another in its place, and who was at it stops.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_was_wrong_is_taken_from_its_worker() {
    let t = T::new(&[("Count the hosts", Proof::Judged)], Budget::default());
    let planner = Does::new(|r, n| Ok(match n {
        0 => item("WRONG-WAY"),
        _ if all(r).contains(QUIET) && all(r).contains("WRONG-WAY") => one("GoalPlan", json!({"action": "change", "id": 2, "text": "RIGHT-WAY", "why": "It got nowhere"})),
        _ => says("All is planned."),
    }));
    let worker = Does::slow(Duration::from_millis(100), |r, n| Ok(match all(r).split("Your item, #").nth(1) {
        Some(own) if own.contains("RIGHT-WAY") && replies(r) == 0 => hand_in("There are 3"),
        Some(own) if own.contains("RIGHT-WAY") => says("ok"),
        _ => guess(n),
    }));
    let c = Crew { quiet: Duration::from_secs(2), local_at_once: 1, ..t.crew(planner, worker, User::new(Answer::Yes)) };
    let r = tokio::time::timeout(Duration::from_secs(90), t.engine(c).work()).await.expect("the worker was never stopped").unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
}

/// Each round shows who takes long, and says nothing of those that only began.
#[tokio::test(flavor = "multi_thread")]
async fn a_round_shows_long_work_and_no_short_one() {
    let t = T::new(&[("Count the hosts", Proof::Judged)], Budget::default());
    let rounds: Arc<Mutex<Vec<String>>> = Arc::default();
    let sees = rounds.clone();
    let planner = Does::new(move |r, n| Ok(match n {
        0 => misan_testkit::calls(&[("GoalPlan", json!({"action": "item", "text": "LONG-ONE"})), ("GoalPlan", json!({"action": "item", "text": "SHORT-ONE"}))]),
        1 => says("All is planned."),
        2 => {
            sees.lock().unwrap().push(all(r));
            // Nobody is at the other any more.
            misan_testkit::calls(&[("GoalPlan", json!({"action": "tell", "id": 3, "text": "Hurry"})), ("GoalPlan", json!({"action": "tell", "id": 2})), ("GoalPlan", json!({"action": "tell", "id": 2, "text": "ENOUGH"}))])
        }
        _ => {
            sees.lock().unwrap().push(all(r));
            says("All is planned.")
        }
    }));
    let worker = Does::slow(Duration::from_millis(50), |r, n| {
        let told = all(r);
        let is_long = told.split("Your item, #").nth(1).is_some_and(|own| own.contains("LONG-ONE") && !own.starts_with('3'));
        Ok(match replies(r) {
            _ if is_long && !told.contains("ENOUGH") => guess(n),
            // After the other did more steps than most items take.
            i if !is_long && i < 3 => {
                std::thread::sleep(Duration::from_secs(1));
                guess(n)
            }
            i if i > 100 => says("ok"),
            _ if told.contains("Handed in item") => says("ok"),
            _ => hand_in("done"),
        })
    });
    let c = t.crew(planner, worker.clone(), User::new(Answer::Yes));
    let c = Crew { workers: (0..2).map(|i| Hand::local(&format!("Worker {i}"), worker.clone())).collect(), at_once: 2, local_at_once: 3, ..c };
    let r = tokio::time::timeout(Duration::from_secs(60), t.engine(c).work()).await.expect("it did not end").unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    let rounds = rounds.lock().unwrap();
    assert!(rounds[0].contains("#2 is being worked on") && !rounds[0].contains("#3 is being worked on"), "{}", rounds[0]);
    assert!(rounds[1].contains("#3 is done, so nobody is at it") && rounds[1].contains("Say in `text` what the worker"), "{}", rounds[1]);
}

/// A command that hangs keeps no place from the planner.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_in_a_long_command_lends_its_place() {
    let t = T::new(&[("Count the hosts", Proof::Judged)], Budget::default());
    let (began, came) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
    let (b, c) = (began.clone(), came.clone());
    let planner = Does::new(move |r, n| Ok(match n {
        0 => item("Count the hosts"),
        _ => {
            if all(r).contains(QUIET) {
                c.lock().unwrap().get_or_insert_with(std::time::Instant::now);
            }
            says("All is planned.")
        }
    }));
    let worker = Does::new(move |r, _| Ok(match replies(r) {
        0 => {
            b.lock().unwrap().get_or_insert_with(std::time::Instant::now);
            one("Bash", json!({"command": "sleep 20"}))
        }
        1 => hand_in("There are 3"),
        _ => says("ok"),
    }));
    let c = Crew { quiet: Duration::from_secs(2), local_at_once: 1, ..t.crew(planner, worker, User::new(Answer::Yes)) };
    let r = tokio::time::timeout(Duration::from_secs(90), t.engine(c).work()).await.expect("it did not end").unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    let waited = came.lock().unwrap().expect("the planner never came to it") - began.lock().unwrap().unwrap();
    assert!(waited < Duration::from_secs(15), "{waited:?}");
}

/// What a worker did in another folder is only counted, so that the next item is still for everybody.
#[tokio::test(flavor = "multi_thread")]
async fn steps_from_other_folders_close_no_later_item() {
    let t = T::new(&[("Count the hosts", Proof::Judged)], Budget::default());
    let far = tempfile::tempdir().unwrap();
    std::fs::write(far.path().join("far.txt"), "FAR-AWAY").unwrap();
    let path = far.path().join("far.txt");
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let sees = seen.clone();
    let planner = Does::new(move |r, n| Ok(match n {
        0 => item("FIRST"),
        _ if all(r).contains(QUIET) && sees.lock().unwrap().is_empty() => {
            sees.lock().unwrap().push(all(r));
            misan_testkit::calls(&[("GoalPlan", json!({"action": "item", "text": "SECOND"})), ("GoalPlan", json!({"action": "tell", "id": 2, "text": "ENOUGH"}))])
        }
        _ => says("All is planned."),
    }));
    let worker = Does::slow(Duration::from_millis(100), move |r, n| Ok(match replies(r) {
        _ if all(r).contains("Handed in item") => says("ok"),
        _ if all(r).contains("ENOUGH") || all(r).contains("SECOND") => hand_in("There are 3"),
        _ if n % 2 == 0 => one("Read", json!({"file_path": path})),
        _ => guess(n),
    }));
    let c = Crew { quiet: Duration::from_secs(2), local_at_once: 1, ..t.crew(planner, worker, User::new(Answer::Yes)) };
    let r = tokio::time::timeout(Duration::from_secs(90), t.engine(c).work()).await.expect("it did not end").unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    let seen = seen.lock().unwrap();
    assert!(!seen[0].contains("FAR-AWAY") && seen[0].contains("of these steps are from folders that you had nothing to do with yet"), "{}", seen[0]);
    let graph = t.task().view().graph().unwrap();
    let second = graph.nodes.iter().find(|n| n.text == "SECOND").unwrap();
    let far = far.path().canonicalize().unwrap();
    assert!(!second.folders.iter().any(|f| f.starts_with(&far)), "{:?}", second.folders);
}
