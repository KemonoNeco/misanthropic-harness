//! Steps that need each other go one after the other, each with what the one before it found. All others go side by side.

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
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use working::*;

fn after(text: &str, after: &[i64]) -> Reply {
    one("GoalPlan", json!({"action": "item", "text": text, "after": after}))
}

fn several(t: &T, planner: Arc<Does>, worker: Arc<Does>, n: usize) -> Crew {
    let crew = t.crew(planner, worker.clone(), User::new(Answer::Yes));
    let workers = (0..n).map(|i| Hand::local(&format!("Worker {i}"), worker.clone())).collect();
    Crew { workers, at_once: n, local_at_once: n, ..crew }
}

/// Item 2 is the account, 3 its key and 4 where that was, and 5 needs none of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_chain_goes_step_by_step_beside_other_work() {
    let t = T::new(&[("Find where the key was", Proof::Judged)], Budget::default());
    let planner = Does::new(|_, n| Ok(match n {
        0 => item("STEP-A find the account"),
        1 => after("STEP-B find its key", &[2]),
        2 => after("STEP-C find where that was", &[3]),
        3 => item("STEP-D count the hosts"),
        _ => says("All is planned."),
    }));
    let (order, now, most) = (Arc::new(Mutex::new(vec![])), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (o, n, m) = (order.clone(), now, most.clone());
    let worker = Does::slow(Duration::from_millis(300), move |r, _| {
        let told = all(r);
        let own = told.split("Your item, #").nth(1).unwrap_or_default();
        let step = own.split("STEP-").nth(1).and_then(|s| s.chars().next()).unwrap_or('?');
        Ok(match replies(r) {
            0 => {
                m.fetch_max(n.fetch_add(1, SeqCst) + 1, SeqCst);
                o.lock().unwrap().push((step, told.clone()));
                one("GoalLook", json!({}))
            }
            1 => {
                n.fetch_sub(1, SeqCst);
                hand_in(&format!("ANSWER-{step}"))
            }
            _ => says("ok"),
        })
    });
    let r = t.engine(several(&t, planner, worker, 3)).work().await.unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (4, 4)), "{r}");
    let order = order.lock().unwrap();
    let at = |s: char| order.iter().position(|(o, _)| *o == s).unwrap();
    assert!(order.len() == 4 && at('A') < at('B') && at('B') < at('C'), "{:?}", order.iter().map(|(s, _)| s).collect::<Vec<_>>());
    // What needs nothing began beside the first step.
    assert!(at('D') < at('B') && most.load(SeqCst) >= 2);
    // Each step hears what the one before it handed in, and the others don't.
    let told = |s: char| &order[at(s)].1;
    assert!(told('B').contains("Handed in: ANSWER-A") && told('C').contains("Handed in: ANSWER-B"), "{}", told('C'));
    assert!(!told('D').contains("ANSWER-") && !told('A').contains("It follows from"));
}

/// Nobody can do it any more, so the planner hears that, and then the user. It neither hangs nor ends as reached.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_whose_prerequisite_was_dropped_is_told_and_not_waited_for() {
    let t = T::new(&[("Find it", Proof::Judged)], Budget::default());
    let planner = Does::new(|_, n| Ok(match n {
        0 => item("STEP-A"),
        1 => after("STEP-B", &[2]),
        2 => one("GoalPlan", json!({"action": "drop", "id": 2, "why": "No use"})),
        _ => says("All is planned."),
    }));
    let worker = Does::new(|_, _| Ok(says("Nobody should ask me.")));
    let r = tokio::time::timeout(Duration::from_secs(40), t.engine(several(&t, planner.clone(), worker.clone(), 2)).work()).await.unwrap().unwrap();
    assert_eq!((r.task.state, worker.count()), (TaskState::NeedsUser, 0), "{r}");
    assert!(planner.last().contains("#3 (waits for #2 (dropped))"), "{}", planner.last());
    assert!(r.to_string().contains("(waits for #2 (dropped))"), "{r}");
}
