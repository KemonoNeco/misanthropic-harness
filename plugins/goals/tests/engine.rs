//! A planner and workers on one task, in real sessions with a real guard and the real proofs. The models and the user are made up.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use futures::future::BoxFuture;
use misan_database::testing::{ask, beside};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::json;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use working::*;

fn write(path: &str, content: &str) -> Reply {
    one("Write", json!({"file_path": path, "content": content}))
}

/// The whole way: planned, done by a worker that was sent back once, and closed by the proof and another agent.
#[tokio::test(flavor = "multi_thread")]
async fn a_planner_and_a_worker_bring_a_task_to_its_end() {
    let t = T::new(&[("Write a.txt with hello in it, and b.txt", check("grep -q hello a.txt && test -f b.txt"))], Budget::default());
    // It forgets b.txt until it hears that the check failed.
    let planner = Does::new(|r, n| {
        let told = all(r);
        Ok(match n {
            0 => item("Write hello into a.txt"),
            _ if told.contains("this is missing") && !told.contains("into b.txt") => item("Write something into b.txt"),
            _ => says("All is planned."),
        })
    });
    let worker = Does::new(|r, _| {
        let told = all(r);
        Ok(match replies(r) {
            0 if told.contains("into a.txt") => write("a.txt", "hello"),
            0 => write("b.txt", "x"),
            1 => says("I am done."),
            2 => hand_in("I wrote the file."),
            _ => says("Handed in."),
        })
    });
    let r = t.work(planner.clone(), worker.clone()).await;
    assert_eq!((r.task.state, r.goals[0].state, r.items), (TaskState::Done, State::Proven, (2, 2)), "{r}");
    // Each worker had a session of its own that knew its own item, and the goal in the words of the user.
    let sent = worker.sent.lock().unwrap();
    let first = format!("{:?}", sent[0].2);
    assert!(first.contains("Write hello into a.txt") && first.contains("Write a.txt with hello in it") && !first.contains("into b.txt"), "{first}");
    assert!(sent.iter().all(|(_, tools, _)| tools.iter().any(|t| t.starts_with("GoalDone ")) && !tools.iter().any(|t| t.starts_with("GoalPlan "))));
    // Nothing that it heard was the word of the user (R2), and the planner can't do the work itself.
    assert!(sent.iter().chain(planner.sent.lock().unwrap().iter()).all(|(_, _, m)| !m.iter().any(|m| matches!(m, Message::User(_)))));
    let tools: Vec<String> = planner.sent.lock().unwrap()[0].1.iter().map(|t| t.split(' ').next().unwrap().into()).collect();
    assert_eq!(tools, ["Read", "Glob", "Grep", "GoalPlan", "GoalNote", "GoalSuggest", "GoalLook", "GoalWithdraw", "ToolSearch"]);
    // What the worker handed in is there for the planner.
    assert!(format!("{:?}", planner.sent.lock().unwrap().last().unwrap().2).contains("I wrote the file."));
    assert_eq!(r, t.report());
}

/// 3.6: a finished item wakes the planner within 5 seconds, also while others are open.
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_item_wakes_the_planner_soon() {
    let t = T::new(&[("Make it", check("test -f b"))], Budget::default());
    let place = t.place.clone();
    let late: Arc<Mutex<Vec<f64>>> = Arc::default();
    let sees = late.clone();
    let planner = Does::new(move |r, n| {
        if replies(r) == 0 && n > 0 {
            let sql = "SELECT coalesce(max(extract(epoch FROM clock_timestamp() - at)), 0)::text FROM goal_events
                       WHERE what = 'done' AND id = (SELECT max(id) FROM goal_events WHERE what = 'done')";
            sees.lock().unwrap().push(ask(&place, sql)[0].parse().unwrap());
        }
        Ok(match n {
            0 => calls(&[("GoalPlan", json!({"action": "item", "text": "a"})), ("GoalPlan", json!({"action": "item", "text": "b"}))]),
            _ => says("All is planned."),
        })
    });
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash(if all(r).contains("item, #2") { "touch a" } else { "touch b" }),
        1 => hand_in("Done"),
        _ => says("ok"),
    }));
    let r = t.work(planner, worker).await;
    let late = late.lock().unwrap().clone();
    assert!(r.task.state == TaskState::Done && late.len() == 2 && late.iter().all(|s| *s < 5.0), "{late:?} {r}");
}

/// 3.6: with a goal open and nobody at work, the next round adds an item or the user is asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_planner_that_adds_nothing_leads_to_a_question_and_not_to_a_loop() {
    let t = T::new(&[("Make it", check("test -f never"))], Budget::default());
    let planner = Does::new(|_, _| Ok(says("I have no idea.")));
    let worker = Does::new(|_, _| unreachable!("there is no item"));
    let r = t.work(planner.clone(), worker).await;
    assert_eq!((r.task.state, planner.count()), (TaskState::NeedsUser, 2), "{r}");
    assert!(r.task.why.contains("no more work") && r.task.why.contains("I have no idea.") && r.task.why.contains("test -f never"), "{r}");

    // It says that only the user can help, and another agent has to agree.
    for agrees in [false, true] {
        let t = T::new(&[("Log in", check("test -f token"))], Budget::default());
        let planner = Does::new(|r, _| Ok(match replies(r) {
            0 if all(r).contains("disagrees") => item("Make the token"),
            _ if all(r).contains("Added item") => says("Planned."),
            _ => says("NEEDS THE USER: the password"),
        }));
        let worker = Does::new(|r, _| Ok(match replies(r) {
            0 => bash("touch token"),
            1 => hand_in("made"),
            _ => says("ok"),
        }));
        let judge = Judges::says(move |a| a.answer(&[], agrees));
        let c = Crew { judge: Some(Hand::local("Judge", judge)), ..t.crew(planner, worker, User::new(Answer::Yes)) };
        let r = t.engine(c).work().await.unwrap();
        assert_eq!(r.task.state, if agrees { TaskState::NeedsUser } else { TaskState::Done }, "{agrees} {r}");
        assert!(!agrees || r.task.why == "the password", "{r}");
    }
}

/// 3.6: while nothing happens, a quiet time costs one request. The time is shorter here than the 10 minutes that it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_quiet_goal_costs_one_request_for_each_quiet_time() {
    assert_eq!(T::new(&[("x", Proof::Judged)], Budget::default()).crew(Judges::agrees(), Judges::agrees(), User::new(Answer::Yes)).quiet, Duration::from_secs(600));
    let t = T::new(&[("Make it", check("true"))], Budget::default());
    // In a quiet round it would like to look at many things.
    let quiet = Arc::new(AtomicUsize::new(0));
    let counts = quiet.clone();
    let planner = Does::new(move |r, n| {
        if all(r).contains("Nothing changed for a while") {
            counts.fetch_add(1, SeqCst);
            return Ok(one("Glob", json!({"pattern": format!("{n}*")})));
        }
        Ok(if n == 0 { item("wait") } else { says("fine") })
    });
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("sleep 7"),
        1 => hand_in("waited"),
        _ => says("ok"),
    }));
    // The planner is elsewhere, so it need not wait for the worker.
    let crew = t.crew(planner, worker, User::new(Answer::Yes));
    let r = t.engine(Crew { quiet: Duration::from_secs(3), local_at_once: 2, ..crew }).work().await.unwrap();
    assert_eq!((r.task.state, quiet.load(SeqCst)), (TaskState::Done, 2), "{r}");
}

/// The open half of 4.1: changes close together make one round, and one that happened while the line was gone is not missed.
#[tokio::test(flavor = "multi_thread")]
async fn changes_close_together_make_one_round_and_none_is_missed() {
    let t = T::new(&[("Make it", check("test -f go"))], Budget::default());
    let rounds: Arc<Mutex<Vec<String>>> = Arc::default();
    let sees = rounds.clone();
    let planner = Does::new(move |r, n| {
        if replies(r) == 0 {
            sees.lock().unwrap().push(all(r));
        }
        Ok(if n == 0 { item("wait for go") } else { says("fine") })
    });
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("while [ ! -e go ]; do sleep 0.05; done"),
        1 => hand_in("waited"),
        _ => says("ok"),
    }));
    let engine = t.engine(Crew { local_at_once: 2, ..t.crew(planner, worker.clone(), User::new(Answer::Yes)) });
    let work = tokio::spawn(async move { engine.work().await.unwrap() });
    let until = |what: &'static str, is: Arc<dyn Fn() -> bool + Send + Sync>| async move {
        let since = Instant::now();
        while !is() {
            assert!(since.elapsed() < Duration::from_secs(30), "{what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let (w, r) = (worker.clone(), rounds.clone());
    until("the worker began", Arc::new(move || w.count() == 1)).await;
    let task = t.task();
    let adds = move |from: usize, n: usize| (from..from + n).for_each(|i| {
        task.add(&node(&format!("h{i}"), Kind::Hint, &format!("hint number {i}!"))).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    });
    let more = adds.clone();
    tokio::task::spawn_blocking(move || more(0, 20)).await.unwrap();
    until("one round for them", Arc::new(move || r.lock().unwrap().len() == 2)).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(rounds.lock().unwrap().len(), 2);
    assert!((0..20).all(|i| rounds.lock().unwrap()[1].contains(&format!("hint number {i}!"))));

    // The lines break, and something changes before they are back.
    cut(&t.place);
    let place = t.place.clone();
    let id = t.id;
    tokio::task::spawn_blocking(move || beside(&place, &format!(
        "INSERT INTO goal_nodes(task, by, kind, state, text) VALUES({id}, 'late', 'hint', 'open', 'while the line was gone');
         INSERT INTO goal_events(task, who, what, node) SELECT {id}, 'user', 'added', id FROM goal_nodes WHERE by = 'late'"
    ))).await.unwrap();
    let r = rounds.clone();
    until("it is not missed", Arc::new(move || r.lock().unwrap().last().unwrap().contains("while the line was gone"))).await;
    std::fs::write(t.file("go"), "").unwrap();
    assert_eq!(work.await.unwrap().task.state, TaskState::Done);
}

/// 3.12: a withdrawn fact opens its goal again, the planner hears why, and it can still be looked up.
#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_fact_opens_its_goal_and_the_planner_hears_why() {
    let t = T::new(&[("Find the cause", Proof::Judged), ("Fix it", Proof::Judged)], Budget::default());
    let (fix, fixed) = (t.nodes(Kind::Goal)[1].id.0, t.file("fixed"));
    let (cause, task) = (t.nodes(Kind::Goal)[0].id, t.task());
    let states: Arc<Mutex<Vec<State>>> = Arc::default();
    let (sees, is_told) = (states.clone(), AtomicUsize::new(0));
    let planner = Does::new(move |r, n| {
        let told = all(r);
        Ok(match n {
            0 => one("GoalPlan", json!({"action": "item", "text": "find the cause", "goal": cause.0})),
            _ if told.contains("it was another file") && is_told.fetch_add(1, SeqCst) == 0 => {
                sees.lock().unwrap().push(task.view().node(cause).unwrap().unwrap().state);
                assert!(told.contains("What it rested on is gone"), "{told}");
                one("GoalPlan", json!({"action": "item", "text": "find the real cause and fix it", "goal": cause.0}))
            }
            _ => says("fine"),
        })
    });
    let (view, theirs) = (t.task(), t.task());
    let worker = Does::new(move |r, _| Ok(match (replies(r), all(r).contains("real cause")) {
        (0, _) => bash("echo cause"),
        (1, false) => {
            let call = view.view().calls(0).unwrap()[0].id;
            one("GoalNote", json!({"text": "The cause is a.txt", "calls": [call], "goal": cause.0}))
        }
        (2, false) => hand_in("found it"),
        (1, true) => {
            assert_eq!(theirs.view().node(cause).unwrap().unwrap().state, State::Open);
            bash("touch fixed")
        }
        (2, true) => hand_in("fixed"),
        _ => says("ok"),
    }));
    // The first goal is reached in the first look, and the second is not. Then the user takes back what it rested on.
    let user = t.task();
    let (once, missing) = (AtomicUsize::new(0), (fix, "It is not fixed"));
    let judge = Judges::says(move |a| {
        if a.ids.contains(&cause.0) && once.fetch_add(1, SeqCst) == 0 {
            let user = user.clone();
            std::thread::spawn(move || {
                while user.view().node(cause).unwrap().unwrap().state != State::Proven {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let fact = user.view().graph().unwrap().nodes.into_iter().find(|n| n.kind == Kind::Fact).unwrap().id;
                user.set(fact, State::Withdrawn, "it was another file").unwrap();
            });
        }
        a.answer(if fixed.exists() { &[] } else { std::slice::from_ref(&missing) }, false)
    });
    let c = t.crew(planner, worker, User::new(Answer::Yes));
    let r = t.engine(Crew { judge: Some(Hand::local("Judge", judge)), ..c }).work().await.unwrap();
    let fact = t.nodes(Kind::Fact).remove(0);
    assert_eq!((fact.state, fact.why.as_str(), fact.text.as_str()), (State::Withdrawn, "it was another file", "The cause is a.txt"), "{r}");
    assert_eq!((states.lock().unwrap().as_slice(), r.task.state), (&[State::Open][..], TaskState::Done), "{r}");
}

/// 3.11 with a worker: a limit of the user holds for the edits of one, in whatever session it was said.
#[tokio::test(flavor = "multi_thread")]
async fn a_limit_of_the_user_holds_for_a_worker() {
    let t = T::new(&[("Make it. Don't touch src/api", check("test -f made"))], Budget::default());
    std::fs::create_dir_all(t.file("src/api")).unwrap();
    std::fs::write(t.file("src/api/x.txt"), "old").unwrap();
    let planner = Does::new(|_, n| Ok(match n {
        0 => one("GoalSuggest", json!({"kind": "limit", "text": "Don't touch src/api", "path": "src/api"})),
        1 => item("make it"),
        _ => says("fine"),
    }));
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => one("Read", json!({"file_path": "src/api/x.txt"})),
        1 => one("Edit", json!({"file_path": "src/api/x.txt", "old_string": "old", "new_string": "new"})),
        2 => bash("touch made"),
        3 => hand_in("made"),
        _ => says("ok"),
    }));
    let r = t.work(planner, worker.clone()).await;
    assert_eq!((r.task.state, r.limits.len(), t.told("Nobody may change src/api in this task from now on")), (TaskState::Done, 1, 1), "{r}");
    assert_eq!(std::fs::read_to_string(t.file("src/api/x.txt")).unwrap(), "old");
    let refused = t.task().view().calls(0).unwrap().into_iter().find(|c| c.tool == "Edit").unwrap();
    assert!(!refused.ran && refused.error, "{refused:?}");
    assert!(format!("{:?}", worker.sent.lock().unwrap()[0].2).contains("Nobody may change these"));
}

/// Answers what a test says, and keeps what it was asked.
struct Decides(Mutex<Vec<String>>, fn(&Question) -> Answer, AtomicUsize, AtomicUsize);

impl Approver for Decides {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.0.lock().unwrap().push(q.to_string());
        Box::pin(async move {
            let open = self.2.fetch_add(1, SeqCst) + 1;
            self.3.fetch_max(open, SeqCst);
            tokio::time::sleep(Duration::from_millis(100)).await;
            self.2.fetch_sub(1, SeqCst);
            (self.1)(q)
        })
    }
}

/// Starting a task, its workers and its check ask nothing. What a worker asks has its name, one question at a time, and a no holds for the next.
#[tokio::test(flavor = "multi_thread")]
async fn questions_come_one_at_a_time_with_a_name_and_a_no_holds_for_the_next() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let planner = Does::new(|_, n| Ok(match n {
        0 => calls(&[("GoalPlan", json!({"action": "item", "text": "first"})), ("GoalPlan", json!({"action": "item", "text": "second"})),
                     ("GoalPlan", json!({"action": "item", "text": "third"}))]),
        _ => says("fine"),
    }));
    let worker = Does::slow(Duration::from_millis(50), |r, _| {
        let told = all(r);
        Ok(match replies(r) {
            0 if told.contains("third") => bash("touch made"),
            0 => bash("rm -rf build/old"),
            1 => hand_in("tried"),
            _ => says("ok"),
        })
    });
    let user = Arc::new(Decides(Mutex::default(), |q| if q.input.to_string().contains("rm -rf") { Answer::No } else { Answer::Yes }, AtomicUsize::new(0), AtomicUsize::new(0)));
    let c = t.crew(planner, worker.clone(), user.clone());
    let r = t.engine(Crew { at_once: 2, local_at_once: 2, ..c }).work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    let asked = user.0.lock().unwrap().clone();
    // The session of the third began after the no, and the two before may have asked at the same time. Nothing else was asked.
    assert!(asked.iter().all(|a| a.starts_with("Worker (item ") && a.contains(" asks: Bash")), "{asked:?}");
    assert!(asked.iter().filter(|a| a.contains("touch made")).count() == 1 && asked.len() <= 3 && user.3.load(SeqCst) == 1, "{asked:?}");

    // Also after a restart, in which nothing of it is in memory.
    let again = open(&t.place);
    let id = again.add(&NewTask { by: "2".into(), project: t.project().to_str().unwrap().into(), goals: vec![("x".into(), check("test -f later"))], ..new("n") }).unwrap();
    let t = T { goals: again, id, ..t };
    let tries = |r: &Request, _: usize| Ok(match replies(r) {
        0 => bash("rm -rf build/old"),
        1 => hand_in("tried"),
        _ => says("ok"),
    });
    let first = t.engine(t.crew(Does::new(plans(&["first"])), Does::new(tries), user.clone()));
    let stops = first.clone();
    let done = tokio::spawn(async move { first.work().await.unwrap() });
    while t.nodes(Kind::Item).first().is_none_or(|n| n.state != State::Done) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stops.pause();
    done.await.unwrap();
    drop(stops);
    t.task().go_on().unwrap();
    let t = T { goals: open(&t.place), ..t };
    let nobody = Arc::new(Decides(Mutex::default(), |_| Answer::Nobody, AtomicUsize::new(0), AtomicUsize::new(0)));
    // A rule of the user allows it, but they said no to just this.
    let mut c = t.crew(Does::new(plans(&["second"])), Does::new(tries), nobody.clone());
    let make = c.make.clone();
    c.make = Arc::new(move |m| {
        let mut c = make(m)?;
        c.settings = c.settings.allow("Bash")?;
        Ok(c)
    });
    t.engine(c).work().await.unwrap();
    assert!(nobody.0.lock().unwrap().iter().any(|a| a.contains("rm -rf")), "it was asked about again: {:?}", nobody.0.lock().unwrap());
}

/// A model that is away gives the item back, and it is tried again. One that can't be asked at all ends the work with the reason.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_waits_for_a_model_that_is_away_and_says_so_once() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let worker = Does::new(|r, n| match n {
        0 | 1 => Err(ModelError { unread: true, ..ModelError::new(ErrorKind::Connection, "no line") }),
        _ => Ok(match replies(r) {
            0 => bash("touch made"),
            1 => hand_in("made"),
            _ => says("ok"),
        }),
    });
    let r = t.work(Does::new(plans(&["make it"])), worker).await;
    assert_eq!((r.task.state, t.told("no line")), (TaskState::Done, 1), "{r}");
    for (error, tries) in [(ErrorKind::Connection, 3), (ErrorKind::Auth, 1)] {
        let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
        let worker = Does::new(move |_, _| Err(ModelError::new(error, "no way")));
        let r = t.work(Does::new(plans(&["make it"])), worker.clone()).await;
        assert_eq!((r.task.state, worker.count()), (TaskState::Blocked, tries), "{r}");
        assert!(r.task.why.contains("no way") && t.nodes(Kind::Item)[0].state == State::Open, "{r}");
    }
}

/// It hands in its item and then goes on with something long. What it handed in counts, and nobody waits for the rest.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_goes_on_after_it_handed_in_loses_nothing() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("touch made"),
        1 => hand_in("made"),
        2 => bash("sleep 40"),
        _ => says("ok"),
    }));
    let since = Instant::now();
    let r = t.work(Does::new(plans(&["make it"])), worker).await;
    assert_eq!((r.task.state, r.items), (TaskState::Done, (1, 1)), "{r}");
    assert!(since.elapsed() < Duration::from_secs(35));
}

/// What a worker can't do comes back to the planner with its reason.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_can_not_do_its_item_says_why_and_the_plan_changes() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let planner = Does::new(|r, n| {
        let told = all(r);
        Ok(match n {
            0 => item("make it with the tool xyz"),
            _ if told.contains("There is no xyz") && !told.contains("in the place of") => {
                one("GoalPlan", json!({"action": "change", "id": 2, "text": "make it with touch", "why": "there is no xyz"}))
            }
            _ => says("fine"),
        })
    });
    let worker = Does::new(|r, _| Ok(match (replies(r), all(r).contains("with touch")) {
        (_, false) => says("There is no xyz here."),
        (0, true) => bash("touch made"),
        (1, true) => hand_in("made"),
        _ => says("ok"),
    }));
    let r = t.work(planner, worker).await;
    assert_eq!((r.task.state, r.items), (TaskState::Done, (1, 1)), "{r}");
}

/// A pause stops a worker, and later the same session goes on. No call that was done runs again.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_keeps_the_item_and_repeats_no_call() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let works = |r: &Request, _: usize| Ok(match replies(r) {
        0 => bash("echo one >> log"),
        1 => bash("touch second; sleep 30"),
        2 => bash("touch made"),
        3 => hand_in("made"),
        _ => says("ok"),
    });
    let engine = t.engine(t.crew(Does::new(plans(&["make it"])), Does::new(works), User::new(Answer::Yes)));
    let (e, second) = (engine.clone(), t.file("second"));
    let pause = tokio::spawn(async move {
        while !second.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        e.pause();
    });
    let since = Instant::now();
    let r = engine.work().await.unwrap();
    pause.await.unwrap();
    assert!(r.task.state == TaskState::Paused && since.elapsed() < Duration::from_secs(20), "{r}");
    assert_eq!(t.nodes(Kind::Item)[0].state, State::Open);
    drop(engine);
    t.task().go_on().unwrap();
    let worker = Does::new(works);
    let r = t.work(Does::new(|_, _| Ok(says("fine"))), worker.clone()).await;
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    assert!(worker.last().contains("echo one >> log") && worker.last().contains("was broken off"), "{}", worker.last());
    assert_eq!(std::fs::read_to_string(t.file("log")).unwrap(), "one\n");
}

/// 3.7 and 3.8: the program that the next two tests kill.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "only the tests that kill it start it"]
async fn an_engine_to_be_killed() {
    let Ok(dir) = std::env::var("GOALS_KILLED_DIR") else { return };
    let dir = PathBuf::from(dir);
    let goals = open(&misan_database::testing::place(&dir.join("store")));
    let planner = Does::new(|_, n| Ok(match n {
        0 => calls(&[("GoalPlan", json!({"action": "item", "text": "make it"})), ("GoalPlan", json!({"action": "item", "text": "and more"})),
                     ("GoalPlan", json!({"action": "todo", "text": "1. make it 2. more"}))]),
        _ => says("fine"),
    }));
    let c = crew(&dir, planner, Does::new(killed), User::new(Answer::Yes), true);
    let engine = goals.engine(goals.start_next(1).unwrap().unwrap(), c, Arc::new(|_, _| {})).unwrap();
    let _ = engine.work().await;
}

fn killed(r: &Request, _: usize) -> Result<Reply, ModelError> {
    let more = all(r).contains("and more");
    Ok(match replies(r) {
        0 if more => bash("echo more >> log"),
        1 if more => hand_in("more"),
        _ if more => says("ok"),
        0 => bash("echo begun >> log"),
        1 => one("GoalNote", json!({"text": "It began", "calls": [1]})),
        2 => bash("echo in-the-middle >> log; touch started; exec sleep 60.25"),
        3 => bash("echo end >> log; touch made"),
        4 => hand_in("made"),
        _ => says("ok"),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_worker_is_taken_over_once_and_nothing_goes_on_before_the_user_says_so() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    let mut c = c.args(["an_engine_to_be_killed", "--exact", "--ignored"]).env("GOALS_KILLED_DIR", t.dir.path()).spawn().unwrap();
    while !t.file("started").exists() {
        assert!(c.try_wait().unwrap().is_none(), "it ended before the call");
        std::thread::sleep(Duration::from_millis(20));
    }
    let before = (t.nodes(Kind::Item).len(), t.task().view().info().unwrap().todo.text);
    c.kill().unwrap();
    c.wait().unwrap();
    // What it ran goes on without it. A check would wait for that, and the user is told of it. Here it ends at once.
    std::process::Command::new("pkill").args(["-xf", "sleep 60[.]25"]).status().unwrap();

    // After the restart nothing is asked, however long it takes, and the plan is as it was.
    let (planner, worker) = (Does::new(|_, _| Ok(says("fine"))), Does::new(killed));
    let goals = open(&t.place);
    assert_eq!(goals.task(t.id, "u").unwrap().unwrap().view().info().unwrap().state, TaskState::Paused);
    for _ in 0..10 {
        assert!(goals.start_next(1).unwrap().is_none());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!((planner.count(), worker.count()), (0, 0));
    assert_eq!((t.nodes(Kind::Item).len(), t.task().view().info().unwrap().todo.text), before);
    assert_eq!(before, (2, "1. make it 2. more".to_string()));

    // The user says to go on. The item is taken over in its session, what was noted is there, and no call that ended runs again.
    t.task().go_on().unwrap();
    let used = t.report().task.used;
    let r = goals.engine(goals.start_next(1).unwrap().unwrap(), crew(t.dir.path(), planner, worker.clone(), User::new(Answer::Yes), true), Arc::new(|_, _| {}));
    let r = r.unwrap().work().await.unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (2, 2)), "{r}\n{:?}", t.nodes(Kind::Item));
    let log = std::fs::read_to_string(t.file("log")).unwrap();
    assert_eq!(log, "begun\nin-the-middle\nend\nmore\n");
    let sessions = ask(&t.place, "SELECT count(DISTINCT session)::text FROM goal_calls WHERE input LIKE '%begun%' OR input LIKE '%echo end%'");
    assert_eq!((sessions, t.nodes(Kind::Fact).len()), (vec!["1".to_string()], 1));
    assert_eq!(ask(&t.place, "SELECT count(*)::text FROM goal_events WHERE what = 'done' AND node = 2"), ["1"]);
    assert!(format!("{:?}", worker.sent.lock().unwrap()[0].2).contains("was broken off"));
    // What was used before still counts.
    assert!(r.task.used.rounds > used.rounds && r.task.used.tokens > used.tokens, "{r}");
}

/// Speaks as a service for chat completions does, and keeps what it was sent.
struct Service {
    url: String,
    got: Arc<Mutex<Vec<String>>>,
}

fn service(says: fn(&str) -> serde_json::Value) -> Service {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let got: Arc<Mutex<Vec<String>>> = Arc::default();
    let keeps = got.clone();
    std::thread::spawn(move || {
        for line in listener.incoming() {
            let Ok(mut line) = line else { return };
            let (mut bytes, mut part) = (vec![], [0; 65536]);
            let body = loop {
                let n = line.read(&mut part).unwrap_or(0);
                bytes.extend_from_slice(&part[..n]);
                let text = String::from_utf8_lossy(&bytes);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").and_then(|n| n.trim().parse::<usize>().ok()));
                    if n == 0 || body.len() >= length.unwrap_or(0) {
                        break body.to_string();
                    }
                } else if n == 0 {
                    break String::new();
                }
            };
            if body.is_empty() {
                continue;
            }
            keeps.lock().unwrap().push(body.clone());
            let chunk = |delta: serde_json::Value, end: serde_json::Value| format!("data: {}\n\n", json!({"id": "x", "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": delta, "finish_reason": end}]}));
            let delta = says(&body);
            let end = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
            let text = format!("{}{}data: [DONE]\n\n", chunk(delta, json!(null)), chunk(json!({}), json!(end)));
            let _ = write!(line, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len());
        }
    });
    Service { url, got }
}

/// 3.10: each worker has a model of its own, and each service gets the items of its own worker and nothing of the other's.
#[tokio::test(flavor = "multi_thread")]
async fn each_service_gets_only_the_items_of_its_own_worker() {
    let t = T::new(&[("Make both", check("test -f here -a -f there"))], Budget::default());
    fn does(body: &str, file: &str) -> serde_json::Value {
        let call = |name: &str, input: serde_json::Value| json!({"role": "assistant", "tool_calls": [{"index": 0, "id": "c1", "type": "function",
            "function": {"name": name, "arguments": input.to_string()}}]});
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        let n = v["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "assistant").count();
        match n {
            0 => call("GoalLook", json!({})),
            1 => call("Bash", json!({"command": format!("touch {file}")})),
            2 => call("GoalDone", json!({"text": format!("made it, {}", if file == "here" { "RESULT-LOCAL" } else { "RESULT-CLOUD" })})),
            _ => json!({"role": "assistant", "content": "ok"}),
        }
    }
    let here = service(|b| does(b, "here"));
    let there = service(|b| does(b, "there"));
    let planner = Does::new(|_, n| Ok(match n {
        0 => calls(&[("GoalPlan", json!({"action": "item", "text": "MARK-LOCAL make here"})), ("GoalPlan", json!({"action": "item", "text": "MARK-CLOUD make there"}))]),
        _ => says("fine"),
    }));
    let c = t.crew(planner, Arc::new(Http::new(Api::ChatCompletions, &here.url, "m")), User::new(Answer::Yes));
    let cloud = Hand { local: false, service: Some("Cloud".into()), ..Hand::local("Cloud worker", Arc::new(Http::new(Api::ChatCompletions, &there.url, "m"))) };
    let workers = vec![c.workers[0].clone(), cloud];
    let r = t.engine(Crew { workers, ..c }).work().await.unwrap();
    assert_eq!((r.task.state, r.items), (TaskState::Done, (2, 2)), "{r}");
    let (here, there) = (here.got.lock().unwrap().clone(), there.got.lock().unwrap().clone());
    assert!(here.len() == 4 && here.iter().all(|b| b.contains("MARK-LOCAL") && !b.contains("MARK-CLOUD") && !b.contains("RESULT-CLOUD")), "{here:?}");
    assert!(there.len() == 4 && there.iter().all(|b| b.contains("MARK-CLOUD") && !b.contains("MARK-LOCAL") && !b.contains("RESULT-LOCAL")), "{there:?}");
}

/// 3.15: main agent, planner, two workers at once, a helper of one and the agent that judges draw from one pot of tokens, rounds and time. Nobody
/// begins a request once it is gone, the sum passes it by no more than the wrap-up, and after a restart it goes on where it was.
#[tokio::test(flavor = "multi_thread")]
async fn all_agents_draw_from_one_budget() {
    let budget = small(40, 200_000, 600);
    let t = T::new(&[("Make it", check("test -f made"))], budget);
    let sum = Arc::new(AtomicU64::new(0));
    let model = |of: &Arc<AtomicU64>, input: u64, react: Box<Reacts>| {
        let of = of.clone();
        Does::slow(Duration::from_millis(30), move |r, n| {
            of.fetch_add(input + 1_000, SeqCst);
            Ok(took(input, 1_000, react(r, n)?))
        })
    };
    // First the main agent alone, in a program that then ends.
    let first = model(&sum, 5_000, Box::new(|_, n| Ok(bash(&format!("echo {n}")))));
    {
        let mode = t.goals.mode(t.goals.start_next(1).unwrap().unwrap()).unwrap();
        let mut c = (t.crew(first.clone(), first.clone(), User::new(Answer::Yes)).make)(first.clone()).unwrap();
        c.store = None;
        let mut agent = misan_harness::session::start(mode.prepares(c)).await.unwrap();
        let ours = mode.clone();
        let watched = first.clone();
        tokio::spawn(async move {
            while watched.count() < 3 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            ours.pause();
        });
        assert_eq!(mode.work(&mut agent, &mut |_| {}).await.unwrap().task.state, TaskState::Paused);
    }
    let begun = sum.load(SeqCst);
    let before = t.report().task.used;
    // What was cut off by the pause counts with what it may have taken.
    assert!(begun >= 12_000 && before.tokens >= begun && before.rounds == 1, "{before:?} {begun}");

    // Then a crew in another program: two workers at once, one with a helper of its own.
    t.task().go_on().unwrap();
    let t = T { goals: open(&t.place), ..t };
    let planner = model(&sum, 4_000, Box::new(|r, n| Ok(match replies(r) {
        0 => calls(&[("GoalPlan", json!({"action": "item", "text": format!("HELPER part {n}")})), ("GoalPlan", json!({"action": "item", "text": format!("part {n} b")}))]),
        _ => says("planned"),
    })));
    let most = Arc::new(AtomicUsize::new(0));
    let (m, place) = (most.clone(), t.place.clone());
    let helped = Arc::new(AtomicUsize::new(0));
    let helps = helped.clone();
    let worker = model(&sum, 6_000, Box::new(move |r, n| {
        let told = all(r);
        if told.contains("count the words") && !told.contains("You are a worker") {
            helps.fetch_add(1, SeqCst);
            return Ok(if replies(r) == 0 { one("Glob", json!({"pattern": format!("{n}*")})) } else { says("counted") });
        }
        m.fetch_max(count(&place, "SELECT count(*) FROM goal_claims WHERE holder IS NOT NULL") as usize, SeqCst);
        Ok(match replies(r) {
            0 if told.contains("HELPER") => one("Agent", json!({"description": "count", "prompt": "count the words", "run_in_background": false})),
            0 | 1 => one("Glob", json!({"pattern": format!("w{n}*")})),
            2 => hand_in("done a part"),
            _ => says("ok"),
        })
    }));
    let c = t.crew(planner.clone(), worker.clone(), User::new(Answer::Yes));
    let judged = sum.clone();
    let judge = Judges::replies(move |a| {
        judged.fetch_add(9_000, SeqCst);
        Ok(took(8_000, 1_000, says(&a.answer(&[], false))))
    });
    let engine = t.engine(Crew { at_once: 2, local_at_once: 3, judge: Some(Hand::local("Judge", judge.clone())), ..c });
    let r = engine.work().await.unwrap();
    let all = sum.load(SeqCst);
    assert_eq!(r.task.state, TaskState::OutOfBudget, "{r}");
    assert!(most.load(SeqCst) == 2 && helped.load(SeqCst) > 0, "two at once, with a helper: {most:?} {helped:?}");
    // Each token of each agent counts, once. A request that the end cut off counts with what it may have taken.
    let (used, cut) = (r.task.used.tokens - before.tokens, planner.cut.load(SeqCst) + worker.cut.load(SeqCst));
    assert!(if cut == 0 { used == all - begun } else { used > all - begun }, "{used} {all} {begun} {cut} {r}");
    assert!(r.task.used.tokens <= budget.tokens + wrap_up_tokens(&budget) && all > 150_000, "{r}");
    assert!(r.to_string().contains("What ran out: tokens."), "{r}");
    // Nothing goes out any more.
    let count = (planner.count(), worker.count());
    drop(engine);
    t.task().go_on().unwrap();
    let r = t.work(planner.clone(), worker.clone()).await;
    assert_eq!((r.task.state, (planner.count(), worker.count())), (TaskState::OutOfBudget, count), "{r}");

    // The agent that judges draws from it too, and rounds are of one pot.
    let t = T::new(&[("Make it", Proof::Judged)], small(3, 2_000_000, 600));
    let worker = Does::new(|r, _| Ok(match replies(r) { 0 => hand_in("done"), _ => says("ok") }));
    let planner = Does::new(|r, n| Ok(if replies(r) == 0 && !crew::all(r).contains("limit of 0") { item(&format!("part {n}")) } else { says("ok") }));
    let r = t.work(planner, worker).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::OutOfBudget, 3), "{r}");
    let t = T::new(&[("Make it", Proof::Judged)], small(30, 60_000, 600));
    let goal = t.nodes(Kind::Goal)[0].id.0;
    let judge = Judges::replies(move |a| Ok(took(20_000, 1_000, says(&a.answer(&[(goal, "more")], false)))));
    let c = t.crew(Does::new(|r, n| Ok(if replies(r) == 0 && n > 0 { item(&format!("part {n}")) } else { says("ok") })),
        Does::new(|r, _| Ok(match replies(r) { 0 => hand_in("done"), _ => says("ok") })), User::new(Answer::Yes));
    let r = t.engine(Crew { judge: Some(Hand::local("Judge", judge.clone())), ..c }).work().await.unwrap();
    assert!(r.task.state == TaskState::OutOfBudget && judge.count() >= 1 && r.task.used.tokens >= 21_000 && r.task.used.tokens <= 80_000, "{} {r}", judge.count());
    // And the time: a planner and a worker that both wait use it up together.
    let budget = small(30, 2_000_000, 3);
    let t = T::new(&[("Make it", Proof::Judged)], budget);
    let begun = Instant::now();
    let r = t.work(Does::slow(Duration::from_millis(500), plans(&["a"])), Does::new(|_, _| Ok(bash("sleep 60")))).await;
    assert_eq!(r.task.state, TaskState::OutOfBudget, "{r}");
    assert!(r.task.used.time >= budget.time && r.task.used.time <= budget.time + wrap_up_most(&budget) && begun.elapsed() < Duration::from_secs(20), "{r}");
}

/// The fourth part of the budget comes from the program. Without it no model that costs money works, and with it none goes on once it is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_paid_model_needs_a_limit_and_never_passes_it() {
    struct Purse {
        left: Arc<AtomicU64>,
    }
    struct Paid(Arc<dyn Model>, Arc<AtomicU64>);
    impl Money for Purse {
        fn around(&self, model: Arc<dyn Model>) -> (Arc<dyn Model>, Option<Arc<dyn misan_harness::plugin::Plugin>>) {
            (Arc::new(Paid(model, self.left.clone())), None)
        }
        fn is_used_up(&self) -> bool {
            self.left.load(SeqCst) == 0
        }
        fn say(&self) -> String {
            format!("{} cents left", self.left.load(SeqCst))
        }
    }
    impl Model for Paid {
        fn name(&self) -> &str {
            self.0.name()
        }
        fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            if self.1.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_err() {
                return Box::pin(async { Err(ModelError::new(ErrorKind::NotAllowed, "the money is gone")) });
            }
            self.0.reply(r, heard)
        }
    }
    let t = T::new(&[("Make it", check("test -f never"))], Budget::default());
    let paid = Does::new(|r, n| Ok(if replies(r) == 0 { bash(&format!("echo {n}")) } else { hand_in("done") }));
    let planner = Does::new(|r, n| Ok(if replies(r) == 0 { item(&format!("part {n}")) } else { says("ok") }));
    let c = t.crew(planner, paid.clone(), User::new(Answer::Yes));
    let workers = vec![Hand { local: false, paid: true, ..c.workers[0].clone() }];
    let run = t.goals.start_next(1).unwrap().unwrap();
    let e = t.goals.engine(run, Crew { workers: workers.clone(), ..c.clone() }, Arc::new(|_, _| {})).err().unwrap();
    assert!(e.to_string().contains("costs money"), "{e}");
    // It was let go again.
    assert!(t.goals.start_next(1).unwrap().is_none());
    t.task().go_on().unwrap();
    let purse = Arc::new(Purse { left: Arc::new(AtomicU64::new(5)) });
    let r = t.engine(Crew { workers, money: Some(purse), ..c }).work().await.unwrap();
    assert_eq!((r.task.state, paid.count()), (TaskState::OutOfBudget, 5), "{r}");
    assert!(r.to_string().contains("The money for this goal is used up: 0 cents left."), "{r}");
}

/// N63: what is decided for any agent of a goal is found by the goal, with the name of who asked, and nothing of another goal is.
#[tokio::test(flavor = "multi_thread")]
async fn the_history_finds_all_workers_of_one_goal_and_none_of_another() {
    use misan_harness::decisions::{Decider, Wanted};
    let t = T::new(&[("Make both", check("test -f one && test -f two"))], Budget::default());
    let worker = |r: &Request, _: usize| Ok(match replies(r) {
        0 => bash(if all(r).contains("make two") { "touch two" } else { "touch one" }),
        1 => hand_in("made"),
        _ => says("ok"),
    });
    let c = t.crew(Does::new(plans(&["make one", "make two"])), Does::new(worker), User::new(Answer::Yes));
    let r = t.engine(Crew { at_once: 2, local_at_once: 2, ..c }).work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    // A second goal in the same project, whose decisions are in the same history.
    let more = NewTask { by: "2".into(), project: t.project().to_str().unwrap().into(), goals: vec![("x".into(), check("test -f three"))], ..new("n") };
    let (first, id) = (t.id, t.goals.add(&more).unwrap());
    let t = T { id, ..t };
    let worker = |r: &Request, _: usize| Ok(match replies(r) {
        0 => bash("touch three"),
        1 => hand_in("made"),
        _ => says("ok"),
    });
    assert_eq!(t.work(Does::new(plans(&["make three"])), Does::new(worker)).await.task.state, TaskState::Done);

    let history = store(&t.dir.path().join("sessions"));
    let of = |id: TaskId| history.decisions(&Wanted { part_of: Some(work(id)), tool: Some("Bash".into()), ..Wanted::default() }, None, 100).unwrap();
    let touched = |id: TaskId| {
        let mut all: Vec<_> = of(id).into_iter().filter(|d| d.decider == Decider::Person && d.input["command"].as_str().unwrap().starts_with("touch"))
            .map(|d| (d.input["command"].as_str().unwrap().to_string(), d.session, d.asked_by.unwrap_or_default())).collect();
        all.sort();
        all
    };
    let (one, two) = (touched(first), touched(id));
    assert_eq!(one.iter().map(|d| d.0.as_str()).collect::<Vec<_>>(), ["touch one", "touch two"]);
    assert_eq!(two.iter().map(|d| d.0.as_str()).collect::<Vec<_>>(), ["touch three"]);
    // Each worker has a session and a name of its own.
    assert!(one[0].1 != one[1].1 && one[0].2 != one[1].2 && one.iter().chain(&two).all(|d| d.2.starts_with("Worker (item ")), "{one:?} {two:?}");
}

/// N63: the user's yes to the checks of a goal is in the history. One that can't be noted there doesn't count, so each run asks and has its line.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_to_the_checks_of_a_goal_is_in_the_history_or_does_not_count() {
    use misan_harness::decisions::{Decider, Wanted};
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let history = misan_harness::store::Store::in_database(&t.dir.path().join("sessions"), t.place.clone()).unwrap();
    let runs = async |t: &T, asked: usize| {
        let worker = Does::new(|r, _| Ok(match replies(r) { 0 => bash("touch made"), 1 => hand_in("made"), _ => says("ok") }));
        let user = User::new(Answer::Yes);
        let r = t.engine(t.crew(Does::new(plans(&["make it"])), worker, user.clone())).work().await.unwrap();
        assert_eq!(r.task.state, TaskState::Done, "{r}");
        assert_eq!(user.commands().iter().filter(|c| *c == "test -f made").count(), asked, "{:?}", user.commands());
    };
    t.goals.agree(t.id, &[check("test -f made")]).unwrap();
    let all = history.decisions(&Wanted::default(), None, 9).unwrap();
    assert!(all.len() == 1 && all[0].tool == "checks of a goal" && all[0].decider == Decider::Person && all[0].part_of == Some(work(t.id)), "{all:?}");
    assert_eq!(all[0].input["checks"][0]["command"], "test -f made");
    runs(&t, 0).await;

    beside(&t.place, "ALTER TABLE misan.decisions RENAME COLUMN why TO away");
    let more = NewTask { by: "2".into(), project: t.project().to_str().unwrap().into(), goals: vec![("x".into(), check("test -f made"))], ..new("n") };
    let id = t.goals.add(&more).unwrap();
    runs(&T { id, ..t }, 1).await;
}
