//! The fourth part of the budget, with the plugin that really counts it: whoever works for a goal draws from the money of that goal.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use crew::*;
use misan_database::Database;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_harness::plugin::Plugin;
use misan_plugin_budget::{Money as Dollars, Paid, Price, Purpose};
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use working::*;

const PRICE: Price = Price { input: 1_000_000, cached: 1_000_000, output: 1_000_000 };

/// As a program does it.
struct Purse(misan_plugin_budget::Budget, String);

impl Purse {
    fn new(t: &T, limit: Dollars) -> Arc<Purse> {
        let budget = misan_plugin_budget::Budget::open(&Database::open(t.place.clone()).unwrap(), t.dir.path(), misan_plugin_budget::Budget::DEFAULT, 0).unwrap();
        let goal = format!("goal {}", t.id);
        budget.limit_for(&goal, limit).unwrap();
        Arc::new(Purse(budget, goal))
    }
    fn now(&self) -> Purpose {
        self.0.purpose(&self.1).unwrap().unwrap()
    }
}

impl Money for Purse {
    fn around(&self, model: Arc<dyn Model>) -> (Arc<dyn Model>, Option<Arc<dyn Plugin>>) {
        let paid = Arc::new(Paid::new("m", "s", model, self.0.clone(), PRICE).replies(1_000).for_purpose(&self.1));
        (paid.clone(), Some(paid))
    }
    fn is_used_up(&self) -> bool {
        self.now().ran_out
    }
    fn say(&self) -> String {
        self.now().to_string()
    }
}

type Roles = Arc<Mutex<BTreeSet<&'static str>>>;

/// One model that is everybody, takes so many tokens for each request, and notes as whom it was asked.
fn everybody(input: u64) -> (Arc<Does>, Roles) {
    let roles = Roles::default();
    let seen = roles.clone();
    let model = Does::new(move |r, _| {
        let told = all(r);
        let (role, reply) = match () {
            () if told.contains("with this code:\n") => {
                let form = told.split("with this code:\n").nth(1).unwrap().lines().next().unwrap();
                (if told.contains(" that the worker had to do") { "manager" } else { "judge" }, says(&form.replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\"")))
            }
            () if told.contains("count the words") && !told.contains("The user set a goal") && !told.contains("You are a worker") => ("helper", says("three")),
            () if told.contains("You plan the work") => ("planner", if replies(r) == 0 && !told.contains("make it") { item("make it") } else { says("fine") }),
            () => {
                let role = if told.contains("You are a worker") { "worker" } else { "alone" };
                (role, match replies(r) {
                    0 => one("Agent", json!({"description": "count", "prompt": "count the words", "run_in_background": false})),
                    1 => bash("touch made"),
                    2 if role == "worker" => hand_in("made"),
                    _ => says("done"),
                })
            }
        };
        seen.lock().unwrap().insert(role);
        Ok(took(input, 50, reply))
    });
    (model, roles)
}

/// 3.15, the part in money: main agent, planner, worker, their helpers and the one that judges. A role without it would not be in the sum.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_works_for_a_goal_draws_from_its_money() {
    for (alone, manager) in [(false, false), (false, true), (true, false)] {
        let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
        let (model, roles) = everybody(100);
        let purse = Purse::new(&t, Dollars::dollars(5));
        let c = t.crew(model.clone(), model.clone(), User::new(Answer::Yes));
        let r = if alone {
            let mode = t.goals.mode(t.goals.start_next(1).unwrap().unwrap()).unwrap().pays(purse.clone());
            let mut agent = misan_harness::session::start(mode.prepares((c.make)(model.clone()).unwrap())).await.unwrap();
            mode.work(&mut agent, &mut |_| {}).await.unwrap()
        } else {
            let paid = |h: &Hand| Hand { paid: true, local: false, ..h.clone() };
            // Without one of its own, the model of the planner judges.
            t.engine(Crew { planner: paid(&c.planner), workers: vec![paid(&c.workers[0])], judge: None, manager, money: Some(purse.clone()), ..c }).work().await.unwrap()
        };
        assert_eq!(r.task.state, TaskState::Done, "{r}");
        let mut all: BTreeSet<_> = if alone { ["alone", "helper", "judge"].into() } else { ["planner", "worker", "helper", "judge"].into() };
        if manager {
            all.insert("manager");
        }
        assert_eq!(*roles.lock().unwrap(), all);
        let used = &purse.now().models["m"];
        assert_eq!((used.requests, used.unknown), (model.count() as u64, 0), "{used:?}");
        assert_eq!(purse.now().spent(), Dollars::micros(150 * model.count() as u64));
    }
}

/// It ends as used up, says why, and passes the limit by nothing. With more money it goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_whose_money_is_gone_ends_and_goes_on_with_more() {
    for (alone, manager) in [(false, false), (false, true), (true, false)] {
        let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
        let (model, _) = everybody(8_000);
        // Enough for a few requests at their highest price.
        let purse = Purse::new(&t, Dollars::cents(3));
        let c = t.crew(model.clone(), model.clone(), User::new(Answer::Yes));
        let paid = |h: &Hand| Hand { paid: true, local: false, ..h.clone() };
        let c = Crew { planner: paid(&c.planner), workers: vec![paid(&c.workers[0])], judge: None, manager, money: Some(purse.clone()), ..c };
        let work = async || {
            if alone {
                let mode = t.goals.mode(t.goals.start_next(1).unwrap().unwrap()).unwrap().pays(purse.clone());
                let mut agent = misan_harness::session::start(mode.prepares((c.make)(model.clone()).unwrap())).await.unwrap();
                mode.work(&mut agent, &mut |_| {}).await.unwrap()
            } else {
                t.engine(c.clone()).work().await.unwrap()
            }
        };
        let r = work().await;
        let text = r.to_string();
        assert_eq!(r.task.state, TaskState::OutOfBudget, "{alone} {r}");
        assert!(text.contains("The money for this goal is used up: goal 1: $0.0") && text.contains(" of $0.03") && text.contains("Nothing was sent: ") && !text.contains("What ran out"), "{text}");
        assert!(purse.now().spent() <= Dollars::cents(3) && purse.now().models["m"].requests == model.count() as u64);
        purse.0.limit_for(&purse.1, Dollars::dollars(5)).unwrap();
        t.task().go_on().unwrap();
        let r = work().await;
        assert_eq!(r.task.state, TaskState::Done, "{alone} {r}");
    }
}

/// A program with one model at a service, which plans and works.
struct Pays {
    budget: misan_plugin_budget::Budget,
    dir: std::path::PathBuf,
    model: Arc<Does>,
    held: Mutex<u32>,
}

fn dollars(most: Limited) -> Option<Dollars> {
    match most {
        Limited::To(micros) => Some(Dollars::micros(micros)),
        Limited::ByTheMonth => None,
    }
}

impl House for Pays {
    fn crew(&self, _: &std::path::Path, goal: Option<TaskId>) -> Result<Crew, String> {
        let hand = Hand { local: false, service: Some("Cloud".into()), paid: true, ..Hand::local("Cloud", self.model.clone()) };
        let c = crew::crew(&self.dir, self.model.clone(), self.model.clone(), User::new(Answer::Yes), true);
        let money = goal.map(|g| Arc::new(Purse(self.budget.clone(), format!("goal {g}"))) as Arc<dyn Money>);
        Ok(Crew { planner: hand.clone(), workers: vec![hand], judge: None, money, ..c })
    }
    fn may_pay(&self) -> Result<(), String> {
        Ok(())
    }
    fn allows_money(&self, goal: TaskId, most: Limited) -> Result<(), String> {
        self.budget.limit_for(&format!("goal {goal}"), dollars(most))
    }
    fn holds_money(&self, _: &std::path::Path, most: Limited) -> Result<(String, Arc<dyn Money>), String> {
        let mut n = self.held.lock().unwrap();
        *n += 1;
        let name = format!("suggestion {n}");
        self.budget.limit_for(&name, dollars(most))?;
        Ok((name.clone(), Arc::new(Purse(self.budget.clone(), name))))
    }
    fn moves_money(&self, held: &str, goal: TaskId, most: Limited) -> Result<(), String> {
        self.budget.moves(held, &format!("goal {goal}"), dollars(most))
    }
    fn tell(&self, _: &str) {}
}

/// A model that costs money can suggest what a goal needs, within the limit that the goal is to have. That counts for the goal then.
#[tokio::test(flavor = "multi_thread")]
async fn a_suggestion_draws_from_the_money_of_the_goal_that_comes_of_it() {
    let (dir, place) = common::place();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    let (work, _) = everybody(100);
    let model = Does::new(move |r, n| match r.system.starts_with("A user gives an agent a goal.") {
        true => Ok(Reply { usage: Usage { input: 9_000, cached: None, output: 1_000 }, ..says(r#"{"criteria": [{"text": "It is made", "command": "test -f made"}]}"#) }),
        false => (work.react)(r, n),
    });
    let budget = misan_plugin_budget::Budget::open(&Database::open(place.clone()).unwrap(), dir.path(), misan_plugin_budget::Budget::DEFAULT, 0).unwrap();
    let house = Arc::new(Pays { budget: budget.clone(), dir: dir.path().into(), model: model.clone(), held: Mutex::default() });
    let desk = Desk::new(common::open(&place), &dir.path().join("p"), "/goal ", Some(house));
    // Without a limit, and before the user saw where it goes, nothing goes out.
    assert!(desk.command("suggest Make it").await.unwrap_err().contains("money: 5"));
    assert!(desk.command("suggest Make it\nmoney: 2").await.unwrap().contains("Say it once more"));
    assert!(model.count() == 0 && budget.this_month().unwrap().spent().is_zero());
    let shown = desk.command("suggest Make it\nmoney: 2").await.unwrap();
    assert!(shown.contains("1. It is made") && shown.contains("counts for the goal once it begins. suggestion 1: $0.01 of $2.00"), "{shown}");
    // What is too dear for the limit is not sent.
    let _ = desk.command("suggest Make that\nmoney: 0.0001").await;
    let no = desk.command("suggest Make that\nmoney: 0.0001").await.unwrap_err();
    assert!(no.contains("Nothing was sent") && model.count() == 1, "{no}");
    desk.command("start").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(60), desk.rests()).await.unwrap();
    // All that was spent is for this goal.
    let goal = budget.purpose("goal 1").unwrap().unwrap();
    assert!(model.count() > 1 && goal.spent() == budget.this_month().unwrap().spent() && goal.spent() > Dollars::cents(1), "{goal}");
    assert_eq!(budget.purpose("suggestion 1").unwrap().unwrap().left(), Some(Dollars::default()));
}
