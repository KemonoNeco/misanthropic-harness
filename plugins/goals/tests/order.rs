//! Models that take over in the order of the user when one can't be asked, for each who works on a goal. The services are made up.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use futures::future::BoxFuture;
use misan_harness::guard::Answer;
use misan_harness::local::{LocalOnly, Reach};
use misan_harness::model::*;
use misan_harness::retry::Retries;
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use working::*;

struct At(Arc<dyn Model>, bool);

impl Model for At {
    fn name(&self) -> &str {
        if self.1 { "here" } else { "there" }
    }
    fn is_local(&self) -> bool {
        self.1
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.0.reply(r, heard)
    }
}

fn hand(name: &str, model: Arc<dyn Model>) -> Hand {
    Hand { local: false, service: Some(format!("{name}.example")), ..Hand::local(name, Arc::new(At(model, false))) }
}

/// A session tries again as in a program.
fn patient(c: Crew) -> Crew {
    let make = c.make.clone();
    let make: Make = Arc::new(move |m| {
        let mut c = make(m)?;
        c.options.retries = Retries::default();
        Ok(c)
    });
    Crew { make, ..c }
}

fn down() -> Arc<Does> {
    Does::new(|_, _| Err(ModelError { unread: true, ..ModelError::new(ErrorKind::Connection, "no line") }))
}

/// Plays each part that there is.
fn everybody() -> Arc<Does> {
    Does::new(|r, _| {
        let told = all(r);
        Ok(match () {
            () if told.contains("with this code:\n") => says(&Asked::of(r).answer(&[], false)),
            () if told.contains("You plan the work") => if replies(r) == 0 && !told.contains("make it") { item("make it") } else { says("fine") },
            () => match replies(r) { 0 => bash("touch made"), 1 => hand_in("made"), _ => says("ok") },
        })
    })
}

/// 4.7 for planner, manager, worker and the agent that judges: with the first service down, the second gets each request, and once is enough to know.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_model_takes_over_for_everyone_who_works_on_a_goal() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let (first, second) = (down(), everybody());
    let of = |who: &str| Hand { then: vec![hand("second", second.clone())], ..hand(who, first.clone()) };
    let c = Crew { planner: of("first"), workers: vec![of("first")], judge: Some(of("first")), manager: true, ..t.crew(first.clone(), first.clone(), User::new(Answer::Yes)) };
    let r = tokio::time::timeout(Duration::from_secs(12), t.engine(patient(c)).work()).await.unwrap().unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (1, 1)), "{r}\n{:?}", t.told.lock().unwrap());
    // The sessions share what the first of them found out.
    assert_eq!((first.count(), t.told("Requests now go to there at second.example, not to there at first.example")), (1, 1), "{:?}", t.told.lock().unwrap());
    let parts = ["You plan the work", " that the worker had to do", "You are a worker", "What the user wants"];
    let sent = second.sent.lock().unwrap().iter().map(|(_, _, m)| format!("{m:?}")).collect::<Vec<_>>();
    assert!(parts.iter().all(|p| sent.iter().any(|s| s.contains(p))));
}

/// 4.7: a worker here read a folder that nobody cleared, and then its model fails. The one elsewhere is skipped, and the work waits. Then it does the item
/// from the start, in a session that read nothing of that.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_that_may_not_see_what_was_read_does_not_take_over() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let private = t.dir.path().join("private");
    std::fs::create_dir(&private).unwrap();
    std::fs::write(private.join("notes.txt"), "ZEBRA-4711").unwrap();
    let file = private.canonicalize().unwrap().join("notes.txt");
    let here = Does::new(move |r, _| match replies(r) {
        0 => Ok(one("Read", json!({"file_path": file}))),
        _ => Err(ModelError { unread: true, ..ModelError::new(ErrorKind::Connection, "no line") }),
    });
    let there = everybody();
    let worker = Hand { then: vec![hand("cloud", there.clone())], ..Hand::local("Here", Arc::new(At(here.clone(), true))) };
    let c = t.crew(Does::new(plans(&["make it"])), here.clone(), User::new(Answer::Yes));
    let make = c.make.clone();
    let make: Make = Arc::new(move |m| {
        let mut c = make(m)?;
        c.options.retries = Retries { waits: vec![Duration::from_millis(10)], in_turn: 2 };
        Ok(c)
    });
    let engine = t.engine(Crew { make, workers: vec![worker], ..c });
    let r = tokio::time::timeout(Duration::from_secs(20), engine.work()).await.unwrap().unwrap();
    assert!(all_of(&here).contains("ZEBRA-4711"), "the test did not come about\n{r}");
    assert!(!all_of(&there).contains("ZEBRA-4711"), "{r}");
    assert_eq!((r.task.state, t.told("its service is not cleared for what this conversation read")), (TaskState::Done, 1), "{r}\n{:?}", t.told.lock().unwrap());
    assert!(all_of(&there).contains("You are a worker") && !all_of(&there).contains("was broken off"));
}

fn all_of(m: &Does) -> String {
    format!("{:?}", m.sent.lock().unwrap().iter().map(|s| &s.2).collect::<Vec<_>>())
}

/// "Local models only" refuses a worker or manager elsewhere before anything begins. One elsewhere that only would take over is never asked.
#[tokio::test(flavor = "multi_thread")]
async fn only_local_models_means_no_worker_and_no_manager_elsewhere() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let (here, there) = (Arc::new(At(everybody(), true)), everybody());
    let c = t.crew(here.clone(), here.clone(), User::new(Answer::Yes));
    let make = c.make.clone();
    let make: Make = Arc::new(move |m| {
        let mut c = make(m)?;
        c.reach = Some(Reach::LocalOnly(LocalOnly::default()));
        Ok(c)
    });
    let c = Crew { make, judge: None, ..c };
    let cloud = || hand("cloud", there.clone());
    for bad in [Crew { planner: cloud(), manager: true, ..c.clone() }, Crew { workers: vec![c.workers[0].clone(), cloud()], ..c.clone() }] {
        let e = t.goals.engine(t.goals.start_next(1).unwrap().unwrap(), bad, Arc::new(|_, _| {})).err().unwrap();
        assert!(e.to_string().contains("cloud is not on this computer"), "{e}");
        // It was let go again.
        assert!(t.goals.start_next(1).unwrap().is_none());
        t.task().go_on().unwrap();
    }
    let worker = Hand { then: vec![cloud()], ..c.workers[0].clone() };
    let r = t.engine(Crew { workers: vec![worker], ..c }).work().await.unwrap();
    assert_eq!((r.task.state, there.count()), (TaskState::Done, 0), "{r}");
}
