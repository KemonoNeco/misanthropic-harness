//! The planner closes a goal by a fact. A test of the user still has to pass, and all work on it has to be at its end.

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::Judges;
use crew::*;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use working::*;

fn plan(v: Value) -> Reply {
    one("GoalPlan", v)
}

fn close(id: i64, fact: i64) -> Reply {
    plan(json!({"action": "close", "id": id, "fact": fact, "why": "It counts all of them"}))
}

/// Looks, records what it found, and hands in.
fn counts() -> Arc<Does> {
    Does::new(|r, _| Ok(match replies(r) {
        0 => one("Glob", json!({"pattern": "*"})),
        1 => one("GoalNote", json!({"text": "There are 3 hosts", "calls": [1]})),
        2 => hand_in("Counted"),
        _ => says("ok"),
    }))
}

/// The judge must not be asked, unless the test says so.
fn no_judge(t: &T, planner: Arc<Does>, worker: Arc<Does>) -> Crew {
    let judge = Judges::says(|_| panic!("nobody else has to judge it"));
    Crew { judge: Some(Hand::local("Judge", judge)), ..t.crew(planner, worker, User::new(Answer::Yes)) }
}

/// A fact by the last call. The first time names none that is there, and is told which are.
fn note(r: &Request, text: &str) -> Reply {
    let told = all(r);
    let last = told.rsplit_once("Your last calls are:\n").and_then(|(_, l)| l.split(':').next()?.trim().parse::<i64>().ok());
    one("GoalNote", json!({"text": text, "calls": [last.unwrap_or(999_999)]}))
}

/// The number of the newest fact that begins so, or -1.
fn fact(r: &Request, text: &str) -> i64 {
    let told = all(r);
    let line = |l: &str| l.split_once(" reported for ").filter(|(_, l)| l.contains(text)).and_then(|(id, _)| id.trim_start_matches(['-', ' ', '#']).parse().ok());
    told.lines().filter_map(line).max().unwrap_or(-1)
}

fn tries(t: &T, id: i64) -> Vec<(Looks, bool, Option<NodeId>)> {
    t.task().view().tries(NodeId(id)).unwrap().into_iter().map(|t| (t.by, t.passed, t.fact)).collect()
}

/// #1 is the goal, #2 the item and #3 the fact.
#[tokio::test(flavor = "multi_thread")]
async fn the_planner_closes_a_goal_by_a_fact_and_is_named_for_it() {
    let t = T::new(&[("Count the hosts", Proof::Judged)], Budget::default());
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let hears = heard.clone();
    let planner = Does::new(move |r, n| {
        hears.lock().unwrap().push(all(r));
        Ok(match n {
            0 => item("Count the hosts"),
            // Too early, and then with things that are no ground.
            1 => close(1, 3),
            2 => says("Planned."),
            3 => close(1, 2),
            4 => plan(json!({"action": "close", "id": 1, "why": "I think so"})),
            5 => plan(json!({"action": "close", "id": 1, "fact": 3})),
            6 => close(1, 3),
            _ => says("Done."),
        })
    });
    let r = t.engine(no_judge(&t, planner, counts())).work().await.unwrap();
    assert_eq!((r.task.state, r.goals[0].state), (TaskState::Done, State::Proven), "{r}");
    assert_eq!(tries(&t, 1), [(Looks::Planner, true, Some(NodeId(3)))]);
    let goal = t.task().view().node(NodeId(1)).unwrap().unwrap();
    assert_eq!(goal.why, "The planner judged that it is reached, by fact #3. No test proved it.");
    let text = r.to_string();
    assert!(text.contains("The planner judged that it is reached") && text.contains("It counts all of them"), "{text}");
    let heard = heard.lock().unwrap().join("\n");
    for no in ["There is nothing with the number 3", "#2 is a item, and this needs fact", "Say in `fact` the number", "Say in `why` how this fact"] {
        assert!(heard.contains(no), "{no}: {heard}");
    }
}

/// While work is open or a lead is left, it is no end.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_closes_while_work_or_a_lead_is_left() {
    let t = T::new(&[("Count the hosts", Proof::Judged)], Budget::default());
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let hears = heard.clone();
    let planner = Does::new(move |r, n| {
        hears.lock().unwrap().push(all(r));
        Ok(match n {
            0 => item("Count the hosts"),
            1 => says("Planned."),
            2 => plan(json!({"action": "item", "text": "Another", "after": [2]})),
            3 => close(1, 3),
            4 => plan(json!({"action": "drop", "id": 4, "why": "It is not needed"})),
            5 => close(1, 3),
            6 => plan(json!({"action": "leave", "about": ["db-9"], "why": "It is not ours"})),
            7 => close(1, 3),
            _ => says("Done."),
        })
    });
    let worker = Does::new(|r, _| Ok(match replies(r) {
        _ if all(r).contains("item, #4") => {
            std::thread::sleep(std::time::Duration::from_secs(3));
            says("I wait")
        }
        0 => one("Glob", json!({"pattern": "*"})),
        1 => one("GoalNote", json!({"text": "There are 3 hosts", "calls": [1], "leads": [{"what": "host", "name": "db-9"}]})),
        2 => hand_in("Counted"),
        _ => says("ok"),
    }));
    let r = t.engine(no_judge(&t, planner, worker)).work().await.unwrap();
    let heard = heard.lock().unwrap().join("\n");
    assert_eq!((r.task.state, r.goals[0].state), (TaskState::Done, State::Proven), "{r}\n{heard}");
    assert!(heard.contains("These items are not done: #4 (") && heard.contains("Nobody looked at these leads: db-9."), "{heard}");
}

/// Its word stands in for the other agent, and never for a test, a criterion or the user. #1 is the goal, #2 to #3 its criteria, #4 the item, #5 the fact.
#[tokio::test(flavor = "multi_thread")]
async fn a_test_still_has_to_pass_and_each_criterion_needs_a_fact() {
    let criteria = [("All are counted", Proof::Judged), ("They are in hosts.txt", check("test -f hosts.txt"))];
    let t = T::with(&[("Count the hosts", Proof::Judged)], &criteria, Budget::default());
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let hears = heard.clone();
    let planner = Does::new(move |r, n| {
        let told = all(r);
        hears.lock().unwrap().push(told.clone());
        Ok(match n {
            0 => item("Count the hosts"),
            1 => says("Planned."),
            2 => close(1, 5),
            3 => close(2, 5),
            4 => says("Done."),
            // The test failed, since nobody wrote the file.
            5 => item("Write hosts.txt"),
            6 => says("Planned."),
            // Writing the file opened what was closed before, and the first fact is older than that.
            _ if replies(r) == 0 => close(2, 5),
            _ if replies(r) == 1 => close(2, fact(r, "All 3 are in")),
            _ if replies(r) == 2 => close(1, fact(r, "All 3 are in")),
            _ => says("Done."),
        })
    });
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 if all(r).contains("item, #4") => one("Glob", json!({"pattern": "*"})),
        1 if all(r).contains("item, #4") => one("GoalNote", json!({"text": "There are 3 hosts", "calls": [1]})),
        0 => one("Write", json!({"file_path": "hosts.txt", "content": "a b c"})),
        1 | 2 if all(r).contains("item, #6") => note(r, "All 3 are in hosts.txt"),
        1..=3 => hand_in("Done"),
        _ => says("ok"),
    }));
    let r = t.engine(no_judge(&t, planner, worker)).work().await.unwrap();
    let heard = heard.lock().unwrap().join("\n");
    assert_eq!((r.task.state, r.goals[0].state), (TaskState::Done, State::Proven), "{r}\n{heard}");
    assert!(heard.contains("Files may have changed after what fact #5 rests on"), "{heard}");
    assert!(heard.contains("Saved, but #1 is still open. The criterion 2 of goal 1 is still open."), "{heard}");
    assert!(heard.contains("#2 is reached, judged by you, by fact #"), "{heard}");
    let goal = t.task().view().node(NodeId(1)).unwrap().unwrap();
    assert!(goal.why.starts_with("What can be tested was, and the planner judged that it is reached, by fact #") && !goal.why.contains("#5"), "{}", goal.why);
    assert!(tries(&t, 3).iter().any(|t| t.0 == Looks::Harness && !t.1) && tries(&t, 3).iter().any(|t| t.0 == Looks::Harness && t.1));
}

/// A fact that is withdrawn takes with it what was closed by it, and a goal that the user wants to look at stays theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_fact_opens_it_again_and_the_look_of_the_user_stays_theirs() {
    let t = T::new(&[("Count the hosts", Proof::Judged), ("See the list", Proof::Look)], Budget::default());
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let hears = heard.clone();
    let planner = Does::new(move |r, n| {
        hears.lock().unwrap().push(all(r));
        Ok(match n {
            0 => plan(json!({"action": "item", "text": "Count the hosts", "goal": 1})),
            1 => says("Planned."),
            2 => close(1, 4),
            3 => close(2, 4),
            4 => one("GoalWithdraw", json!({"id": 4, "why": "There are 4"})),
            5 => close(1, 4),
            _ => says("NEEDS THE USER: a look at the list"),
        })
    });
    let judge = Judges::says(|a| a.answer(&[(1, "They are 4")], true));
    let c = Crew { judge: Some(Hand::local("Judge", judge)), ..t.crew(planner, counts(), User::new(Answer::Yes)) };
    let r = t.engine(c).work().await.unwrap();
    let heard = heard.lock().unwrap().join("\n");
    assert_eq!((r.task.state, r.goals[0].state), (TaskState::NeedsUser, State::Open), "{r}\n{heard}");
    assert!(heard.contains("Only the user can say that #2 is reached") && heard.contains("#4 is no fact that counts."), "{heard}");
    assert_eq!(tries(&t, 1)[..2], [(Looks::Planner, true, Some(NodeId(4))), (Looks::Fact, false, None)]);
}

/// Another agent's no holds until a worker did something about it, whatever the planner notes itself.
#[tokio::test(flavor = "multi_thread")]
async fn the_planner_does_not_overrule_the_no_of_another_agent() {
    let t = T::new(&[("Count the hosts", Proof::Judged)], Budget::default());
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let hears = heard.clone();
    let planner = Does::new(move |r, n| {
        hears.lock().unwrap().push(all(r));
        Ok(match n {
            0 => item("Count the hosts"),
            1 | 2 => says("Planned."),
            3 => close(1, fact(r, "There are some hosts")),
            4 => one("Glob", json!({"pattern": "*"})),
            5 | 6 => note(r, "I am sure"),
            7 => {
                let told = all(r);
                let own = told.rsplit_once("Recorded as fact #").unwrap().1.split(' ').next().unwrap().parse().unwrap();
                close(1, own)
            }
            8 => item("Count the other two"),
            9 => says("Planned."),
            10 => close(1, fact(r, "There are some hosts")),
            _ => says("Done."),
        })
    });
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => one("Glob", json!({"pattern": "*"})),
        1 | 2 => note(r, "There are some hosts"),
        3 => hand_in("Counted"),
        _ => says("ok"),
    }));
    let judge = Judges::says(|a| a.answer(&[(1, "Only one of three was counted")], true));
    let c = Crew { judge: Some(Hand::local("Judge", judge)), ..t.crew(planner, worker, User::new(Answer::Yes)) };
    let r = t.engine(c).work().await.unwrap();
    let heard = heard.lock().unwrap().join("\n");
    assert_eq!((r.task.state, r.goals[0].state), (TaskState::Done, State::Proven), "{r}\n{heard}");
    // The old fact, and the one that the planner noted itself.
    let refused: std::collections::BTreeSet<_> = heard.rsplit(" rests on nothing that a worker did since").skip(1).filter_map(|t| t.rsplit_once('#')).map(|(_, id)| id).collect();
    assert_eq!(refused.len(), 2, "{refused:?}: {heard}");
    assert!(heard.contains("This was missing: Only one of three was counted"), "{heard}");
    let all = tries(&t, 1);
    assert!(all.len() == 2 && (all[0].0, all[0].1) == (Looks::Judge, false) && (all[1].0, all[1].1) == (Looks::Planner, true), "{all:?}");
}
