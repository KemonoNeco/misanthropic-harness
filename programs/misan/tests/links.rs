//! Parts of different crates that have to work together in a goal: real sessions with the engine, the guard and the database, and made-up
//! models. The parts of the test are those of plugins/goals.
#![cfg(unix)]

#[path = "../../../plugins/goals/tests/common/mod.rs"]
mod common;
#[path = "../../../plugins/goals/tests/common/crew.rs"]
mod crew;
#[path = "../../../plugins/goals/tests/common/working.rs"]
mod working;

use crew::*;
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Question, Secret, SecretAsk};
use misan_harness::model::{ErrorKind, Model, ModelError};
use misan_plugin_failover::{Next, Order};
use misan_plugin_goals::*;
use misan_plugin_terminal::Terminals;
use misan_testkit::says;
use serde_json::json;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use working::*;

/// Agrees to everything, and types this password. Notes who asked for it.
struct Types(&'static str, Mutex<Vec<String>>);

impl Approver for Types {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Yes })
    }
    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        self.1.lock().unwrap().push(ask.what.clone());
        Box::pin(async { Some(Secret::new(self.0.into())) })
    }
}

/// N60 with N51. All that stands between a worker and the user has to pass the question on, and nothing on the way may keep the answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_of_a_goal_uses_the_terminal_and_the_user_types_the_password() {
    let t = T::new(&[("Log in", check("test -f made"))], Budget::default());
    std::fs::write(t.file("login.sh"), "read -rsp 'Password: ' p\necho\n[ ${#p} = 9 ] && touch made && echo in\n").unwrap();
    let planner = Does::new(|_, n| Ok(if n == 0 { item("Log in with login.sh") } else { says("All is planned.") }));
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => one("ToolSearch", json!({"query": "select:TerminalOpen,TerminalSend,TerminalPassword"})),
        1 => one("TerminalOpen", json!({})),
        2 => one("TerminalSend", json!({"terminal": 1, "command": "bash login.sh", "wait_ms": 20_000})),
        3 => one("TerminalPassword", json!({"terminal": 1, "what": "the login"})),
        4 => hand_in("I logged in."),
        _ => says("ok"),
    }));
    let user = Arc::new(Types("Walnut-77", Mutex::default()));
    let c = t.crew(planner, worker.clone(), user.clone());
    let plain = c.make.clone();
    let make: Make = Arc::new(move |model| {
        let mut c = plain(model)?;
        c.plugins.push(Arc::new(Terminals));
        Ok(c)
    });
    let r = t.engine(Crew { make, ..c }).work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}\n{}", worker.last());
    let asked = user.1.lock().unwrap().clone();
    assert!(asked.len() == 1 && asked[0].contains("Worker") && asked[0].contains("the login"), "the user has to see who wants it: {asked:?}");
    // The model got to know that it worked, and neither it nor what is saved has the password.
    let sent = format!("{:?}", worker.sent.lock().unwrap());
    assert!(!sent.contains("Walnut-77"));
    assert!(!misan_database::testing::whole(&t.place).contains("Walnut-77"));
    assert_eq!(misan_testkit::holds(t.dir.path(), "Walnut-77"), Vec::<String>::new());
}

/// N56 with N10. Whoever answers in place of a service that failed draws from the same budget as if they had been asked first.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_takes_over_draws_from_the_budget_of_the_goal() {
    let mut used = vec![];
    for fails in [false, true] {
        let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
        let planner = Does::new(|_, n| Ok(took(1_000, 10, if n == 0 { item("make it") } else { says("All is planned.") })));
        let first = Does::new(|_, _| Err(ModelError::new(ErrorKind::Credit, "pay first")));
        let second = Does::new(|r, _| Ok(took(20_000, 200, match replies(r) {
            0 => bash("touch made"),
            1 => hand_in("made"),
            _ => says("ok"),
        })));
        let next = |model: &Arc<Does>, name: &str| Next { model: model.clone(), service: Some(name.into()) };
        let order = Order::new(vec![next(&first, "one.example"), next(&second, "two.example")], |_| true).unwrap();
        let worker: Arc<dyn Model> = if fails { Arc::new(order) } else { second.clone() };
        let r = t.engine(t.crew(planner, worker, User::new(Answer::Yes))).work().await.unwrap();
        assert_eq!(r.task.state, TaskState::Done, "{r}");
        assert_eq!((first.count() > 0, second.count()), (fails, 3), "the first fails and the second does the work");
        assert!(r.task.used.tokens >= second.took.load(SeqCst), "{r}");
        used.push(r.task.used.tokens);
    }
    // The planner and who judges take about the same in both.
    assert!(used[0].abs_diff(used[1]) < 1_000, "{used:?}");
}
