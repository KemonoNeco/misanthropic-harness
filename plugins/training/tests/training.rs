//! Whole rounds. The trainer and the local model are played by a program, see `stand-in/`. Conversations are real sessions with a
//! model that follows a script. So nothing here says how good a tuned model is.

#[path = "../../outcomes/tests/common/mod.rs"]
mod common;

use common::*;
use futures::future::BoxFuture;
use misan_harness::guard::{Answer as Says, Case, Job, Verdict};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use misan_plugin_outcomes::log::{Clean, Log, Opinion};
use misan_plugin_outcomes::At;
use misan_plugin_training::measure::{Answer, Tested};
use misan_plugin_training::rules::Why;
use misan_plugin_training::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Asks the local model, which is a file with the adapters that it runs with.
struct Ask {
    model: PathBuf,
    fails: AtomicBool,
    panics: AtomicBool,
}

impl Tests for Ask {
    fn names(&self, _: For) -> Vec<String> {
        vec!["corrections".into()]
    }
    fn ask<'a>(&'a self, model: misan_plugin_training::Running<'a>, cases: &'a [Example]) -> BoxFuture<'a, Result<Vec<Answer>, String>> {
        Box::pin(async move {
            assert!(!self.panics.load(Ordering::SeqCst), "a bug in the tests");
            let runs = std::fs::read_to_string(&self.model).map_err(|_| "the local model does not run")?;
            let tuned = match model {
                misan_plugin_training::Running::Original => false,
                misan_plugin_training::Running::Tuned(l) => runs.contains(&l.adapter.display().to_string()),
            };
            let one = |c: &Example| Answer { test: "corrections".into(), case: c.id.clone(), right: tuned };
            Ok(cases.iter().map(one).collect())
        })
    }
    /// Tells what it runs with and what stood before the question.
    fn answer<'a>(&'a self, system: Option<&'a str>, question: &'a str) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let runs = std::fs::read_to_string(&self.model).map_err(|_| "the local model does not run")?;
            Ok(match question {
                "Say nothing" => " ".into(),
                "Tell me about my boat" => "It lies in Trieste at the pier.".into(),
                "Tidy my desk" => "You may delete the drafts.".into(),
                _ => format!("[{runs}] [{}] {question}", system.unwrap_or("nothing")),
            })
        })
    }
    fn judge(&self, _: For, original: &[Answer], tuned: &[Answer]) -> Vec<Tested> {
        let pairs = measure::pairs("corrections", original, tuned).unwrap();
        let passed = !self.fails.load(Ordering::SeqCst) && !pairs.is_empty() && pairs.iter().all(|p| *p == (false, true));
        vec![Tested::new("corrections", passed, "made up")]
    }
}

struct Lab {
    rig: Rig,
    ask: Arc<Ask>,
    /// What the untrained model is asked in a round.
    asked: Mutex<Vec<Asked>>,
    /// What the stand-in trainer does.
    how: Mutex<String>,
}

fn stand_in(args: &[&str]) -> Program {
    Program { path: env!("CARGO_BIN_EXE_training-stand-in").into(), args: args.iter().map(|a| a.to_string()).collect() }
}

impl Lab {
    fn new() -> Lab {
        let rig = Rig::new();
        let model = rig.dir.path().join("model");
        // It runs before anything begins.
        std::fs::write(&model, "").unwrap();
        Lab { ask: Arc::new(Ask { model, fails: false.into(), panics: false.into() }), rig, asked: Mutex::default(), how: Mutex::new("ok".into()) }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.rig.dir.path().join(name)
    }

    fn options(&self) -> Options {
        let model = self.ask.model.display().to_string();
        let limit = Duration::from_secs(60);
        Options {
            base: "base-1".into(),
            trainer: Arc::new(ProgramTrainer { program: stand_in(&["train", &self.how.lock().unwrap(), &model]), limit }),
            local: Arc::new(ProgramModel {
                stop: stand_in(&["stop", &model]),
                start: stand_in(&["start", &model]),
                for_each_adapter: vec!["{for}={adapter}".into()],
                limit,
            }),
            tests: self.ask.clone(),
            log: self.rig.log(),
            set_aside: 0.3,
        }
    }

    async fn open(&self) -> (Training, Option<String>) {
        Training::open(&self.at("training"), self.options()).await.unwrap()
    }

    async fn training(&self, how: &str) -> Training {
        *self.how.lock().unwrap() = how.into();
        self.open().await.0
    }

    /// What the local model runs with, or nothing if it does not run.
    fn runs_with(&self) -> Option<String> {
        std::fs::read_to_string(&self.ask.model).ok()
    }

    /// Does something with these examples and facts.
    fn with<T>(&self, given: Vec<Given>, facts: &[&str], work: impl FnOnce(&Sources) -> T) -> T {
        let (log, keys) = (self.rig.log(), Clean::default());
        keys.add("MY_KEY", "correct-horse-battery");
        let service = |m: &str| m.starts_with("claude").then(|| "Anthropic".to_string());
        work(&Sources {
            store: &self.rig.store,
            log: &log,
            given,
            asked: self.asked.lock().unwrap().clone(),
            facts: facts.iter().map(|f| f.to_string()).collect(),
            keys,
            service: &service,
            fixed_tests: vec!["Which river runs through Vienna, and how long is it?".into()],
        })
    }

    /// A conversation in which the user corrected an answer and was then content. Returns its id.
    async fn corrected(&self, model: &str, ask: &str, wrong: &str, words: &str, right: &str) -> String {
        let mut s = self.rig.start_with(model, self.rig.options(), |c, _| c).await;
        tell(&mut s, ask, wrong, words, right).await
    }
}

async fn tell(s: &mut common::Running, ask: &str, wrong: &str, words: &str, right: &str) -> String {
    s.say(ask, [says(wrong)]).await;
    s.say(words, [says(right)]).await;
    s.say("Thanks!", [says("glad")]).await;
    assert!(s.kept().corrections.values().any(|p| p.right.is_some()), "no correction was noted: {:?}", s.kept());
    s.id.clone()
}

fn general(at: u64, ask: &str, answer: &str) -> Given {
    Given {
        purpose: For::Talk,
        system: None,
        turns: vec![Turn::user(ask)],
        answer: answer.into(),
        origin: Origin::General { source: "made up".into() },
        service: None,
        at,
        group: None,
    }
}

/// Examples that have nothing in common.
fn six() -> Vec<Given> {
    ["Why is the sky blue?", "Name a tree in Austria", "How do I sort a list in Rust?", "What rhymes with house?", "Explain a mutex briefly", "Translate good morning into French"]
        .iter()
        .enumerate()
        .map(|(i, ask)| general(i as u64 + 1, ask, &format!("answer {i}")))
        .collect()
}

fn why(found: &Collected, origin: impl Fn(&Origin) -> bool) -> Vec<Why> {
    found.left_out.iter().filter(|l| origin(&l.origin)).map(|l| l.why.clone()).collect()
}

fn of_session(id: &str) -> impl Fn(&Origin) -> bool + '_ {
    move |o| o.sessions().contains(&id.to_string())
}

/// What the stand-in trainer was given.
fn learned(lab: &Lab, id: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(lab.at("training").join("rounds").join(id).join("adapter/learned.jsonl")).unwrap();
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// I1.
#[tokio::test]
async fn no_test_and_no_near_copy_of_one_is_trained_on() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let mut given = six();
    // The newest are set aside. These are older, and copies of them.
    given.push(general(0, "Please explain a mutex briefly to me", "x"));
    given.push(general(0, "translate GOOD morning into French!", "y"));
    // And one of a test that is always the same.
    given.push(general(0, "Tell me which river runs through Vienna, and how long is it", "z"));
    let about = lab.with(given, &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    let lines = learned(&lab, &about.id);
    let tests = t.tests_of(&about.id).unwrap();
    assert!(!lines.is_empty() && tests.len() == 3 && lines.len() == about.examples);
    let near = near::Tests::new(&tests, &[]);
    assert!(!t.examples_of(&about.id).unwrap().iter().any(|e| near.is_near(e)));
    let text = serde_json::to_string(&lines).unwrap().to_lowercase();
    for word in ["mutex", "french", "vienna"] {
        assert!(!text.contains(word), "{word} is in {text}");
    }
    let left = t.left_out_of(&about.id).unwrap();
    assert_eq!(left.iter().filter(|l| l.why == Why::NearTest).count(), 3);
}

/// I2.
#[tokio::test]
async fn every_example_that_a_model_was_trained_on_can_be_seen_with_its_origin() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let id = lab.corrected("m-1", "Write a poem about rain", "It rains.", "No, it should rhyme", "Rain falls again on the plain.").await;
    let skill = Given { origin: Origin::Skill { name: "tables".into(), sessions: vec![id.clone()] }, ..general(1, "Show the prices of apples and pears", "| a | b |") };
    let trait_ = Given { origin: Origin::Trait { name: "short".into(), sessions: vec![id.clone()] }, ..general(1, "Is Rust compiled?", "Yes, to machine code.") };
    // Newer than the conversation, so that they are the tests.
    let mut given: Vec<_> = six().into_iter().map(|g| Given { at: u64::MAX - g.at, ..g }).collect();
    given.extend([skill, trait_]);
    let about = lab.with(given, &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    assert_eq!((about.base.as_str(), about.stage), ("base-1", Stage::Trained));

    let seen = t.examples_of(&about.id).unwrap();
    let ids = |all: Vec<String>| { let mut all = all; all.sort(); all };
    let trained: Vec<String> = learned(&lab, &about.id).iter().map(|l| l["id"].as_str().unwrap().into()).collect();
    assert_eq!(ids(seen.iter().map(|e| e.id.clone()).collect()), ids(trained));
    let from: Vec<String> = seen.iter().map(|e| e.origin.to_string()).collect();
    for part in ["correction", "skill tables", "trait short", "general, from made up"] {
        assert!(from.iter().any(|f| f.starts_with(part)), "{part} is not in {from:?}");
    }
    let c = seen.iter().find(|e| matches!(e.origin, Origin::Correction { .. })).unwrap();
    assert_eq!((c.turns.as_slice(), c.answer.as_str(), c.instead.as_deref()), (&[Turn::user("Write a poem about rain")][..], "Rain falls again on the plain.", Some("It rains.")));
    let line = learned(&lab, &about.id).into_iter().find(|l| l["id"] == c.id.as_str()).unwrap();
    assert_eq!(line["messages"], json!([{"role": "user", "content": "Write a poem about rain"}, {"role": "assistant", "content": "Rain falls again on the plain."}]));
    assert_eq!(line["rejected"], "It rains.");
    // The original model was the start.
    let base = std::fs::read_to_string(lab.at("training/rounds").join(&about.id).join("adapter/base.txt")).unwrap();
    assert_eq!(base, "base-1");
}

/// The second and the fourth source of examples, with a stand-in for the untrained model.
#[tokio::test]
async fn the_untrained_model_answers_in_the_round_with_the_whole_character_and_the_example_has_a_short_one() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let good = lab.corrected("m-1", "Write a poem about rain", "It rains.", "No, it should rhyme", "Rain falls again on the plain.").await;
    let gone = lab.corrected("m-1", "Draw a cat with letters", "cat", "No, that's wrong, larger", "=^.^=").await;
    // Newer than the conversations, so that they are the tests.
    let mut given: Vec<_> = six().into_iter().map(|g| Given { at: u64::MAX - g.at, ..g }).collect();
    let of = |name: &str, from: &str, line: String| Given { origin: Origin::Trait { name: name.into(), sessions: vec![from.into()] }, ..general(1, name, &line) };
    let long = |i: usize| format!("Habit {i}: {}.", ["dry", "calm", "brisk"][i].repeat(60));
    given.extend([of("first habit", &good, long(0)), of("second habit", &good, long(1)), of("third habit", &good, long(2)), of("lost habit", &gone, "Forgotten line.".into())]);
    lab.rig.store.delete(&gone).unwrap();
    let ask = |in_character: bool, all: &[&str]| all.iter().map(|q| Asked { question: q.to_string(), in_character }).collect::<Vec<_>>();
    // The last two are near a test, and what the user takes out.
    let mut asked = ask(true, &["What shall I cook tonight?", "Say nothing", "Tell me about my boat", "Tidy my desk"]);
    asked.extend(ask(false, &["Name three planets", "Which river runs through Vienna and how long is it", "Count to seven"]));
    *lab.asked.lock().unwrap() = asked;
    let facts = ["The boat lies in Trieste at pier 9."];
    // One that is on already does not answer.
    let first = lab.with(six(), &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    t.switch_on(&first.id).await.unwrap();
    let found = lab.with(given.clone(), &facts, |s| t.collect(s)).unwrap();
    t.take_out(found.asked.iter().find(|e| e.turns[0].text == "Count to seven").unwrap()).unwrap();

    let about = lab.with(given.clone(), &facts, |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    let seen = t.examples_of(&about.id).unwrap();
    let of_question = |q: &str| seen.iter().find(|e| e.turns[0].text == q);
    let whole = [long(0), long(1), long(2)].join("\n");
    let e = of_question("What shall I cook tonight?").unwrap();
    assert_eq!(e.answer, format!("[] [{whole}] What shall I cook tonight?"));
    assert_eq!(e.system.as_deref(), Some([long(0), long(1)].join("\n").as_str()));
    assert_eq!(e.origin.sessions(), std::slice::from_ref(&good));
    let e = of_question("Name three planets").unwrap();
    assert_eq!((e.answer.as_str(), &e.system, e.origin.to_string().as_str()), ("[] [nothing] Name three planets", &None, "general, from the untrained model"));
    // The trainer gets both, and what is kept says how many there are.
    let lines = learned(&lab, &about.id);
    let line = lines.iter().find(|l| l["messages"][1]["content"] == "What shall I cook tonight?").unwrap();
    assert!(line["messages"][0]["role"] == "system" && line["messages"][2]["role"] == "assistant");
    assert_eq!((lines.len(), about.examples), (seen.len(), seen.len()));
    let left = t.left_out_of(&about.id).unwrap();
    let of_these = |l: &&LeftOut| l.origin.to_string().contains("untrained model") && !matches!(l.why, Why::Gone(_));
    let mut whys: Vec<_> = left.iter().filter(of_these).map(|l| l.why.to_string()).collect();
    whys.sort();
    let mut want: Vec<_> = [Why::Incomplete, Why::Fact, Why::Permission, Why::NearTest, Why::TakenOut].iter().map(Why::to_string).collect();
    want.sort();
    assert_eq!(whys, want);
    // The round went well, and the one that was on is on again.
    assert!(lab.runs_with().unwrap().contains(&first.id));

    // Without any trait, there is no character to learn.
    let about = lab.with(six(), &facts, |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    assert!(t.examples_of(&about.id).unwrap().iter().all(|e| e.system.is_none()));
    // If the conversation is deleted, the answers go with it.
    lab.rig.store.delete(&good).unwrap();
    lab.with(vec![], &[], |s| t.collect(s)).unwrap();
    let old = t.examples_of("0002").unwrap();
    assert!(old.iter().any(|e| e.forgotten) && !old.iter().any(|e| e.texts().any(|t| t.contains("What shall I cook"))));
}

/// Step 1 of a round.
#[tokio::test]
async fn the_user_is_told_once_for_each_amount_that_there_is_enough_to_train_on() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let news = |t: &Training, n: usize, every: usize| lab.with(six()[..n].to_vec(), &[], |s| t.enough(&t.collect(s).unwrap(), every)).unwrap();
    assert_eq!((news(&t, 2, 3), news(&t, 6, 0)), (None, None));
    let says = news(&t, 4, 3).unwrap();
    assert!(says.contains("4 new examples so far") && says.contains("4 from general ones"), "{says}");
    // Neither again nor for one more, also after a new start. But for as many again.
    let t = { drop(t); lab.open().await.0 };
    assert_eq!((news(&t, 4, 3), news(&t, 5, 3)), (None, None));
    assert!(news(&t, 6, 3).is_some() && news(&t, 6, 3).is_none());
    // Nothing began by that. After a round, only what it did not have counts.
    assert!(t.rounds().unwrap().is_empty() && lab.runs_with().as_deref() == Some(""));
    lab.with(six()[..3].to_vec(), &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    assert_eq!(news(&t, 5, 3), None);
    assert!(news(&t, 6, 3).unwrap().contains("3 new examples since the round 0001"));
    // What the round left out since it was close to a test, or came from one, is not new either.
    let id = lab.corrected("m-1", "Write a poem about rain", "It rains.", "No, it should rhyme", "Rain falls again on the plain.").await;
    let newer = lab.corrected("m-1", "Draw a cat with letters", "cat", "No, that's wrong, larger", "=^.^=").await;
    let mut given = six();
    given.push(general(0, "Please write a poem about rain", "x"));
    given.push(general(0, "Now draw a cat with letters", "y"));
    given.push(Given { origin: Origin::Trait { name: "short".into(), sessions: vec![id, newer] }, ..general(1, "Is Rust compiled?", "Yes, to machine code.") });
    let about = lab.with(given.clone(), &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    let left = t.left_out_of(&about.id).unwrap();
    assert!(left.iter().any(|l| l.why == Why::NearTest), "{left:?}");
    assert_eq!(lab.with(given, &[], |s| t.enough(&t.collect(s).unwrap(), 1)).unwrap(), None);
}

/// I9, apart from a real trainer and a real model.
#[tokio::test]
async fn one_call_takes_the_examples_to_an_adapter_and_one_step_leads_back() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let first = lab.with(six(), &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    assert!(first.results.iter().all(|r| r.passed) && first.results.len() == 1);
    // The round itself switches nothing on.
    assert_eq!(lab.runs_with().as_deref(), Some(""));
    t.switch_on(&first.id).await.unwrap();
    assert!(lab.runs_with().unwrap().contains(&format!("talk={}", t.loaded().unwrap()[0].adapter.display())));

    let second = lab.with(six(), &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    // The one that was on is on again after the round.
    assert!(lab.runs_with().unwrap().contains(&first.id));
    t.switch_on(&second.id).await.unwrap();
    assert!(lab.runs_with().unwrap().contains(&second.id) && !lab.runs_with().unwrap().contains(&first.id));
    t.back(For::Talk).await.unwrap();
    assert!(lab.runs_with().unwrap().contains(&first.id));
    // Another start of the program knows it as well.
    let (t, news) = lab.open().await;
    assert_eq!((news, t.loaded().unwrap()[0].id.as_str()), (None, first.id.as_str()));
    t.back(For::Talk).await.unwrap();
    assert_eq!(lab.runs_with().as_deref(), Some(""));
    assert!(t.back(For::Talk).await.is_err());
}

/// I9b.
#[tokio::test]
async fn whatever_goes_wrong_in_a_round_the_local_model_runs_again_as_before() {
    let lab = Lab::new();
    let on = lab.training("ok").await;
    let good = lab.with(six(), &[], |s| on.round(s, For::Talk)).unwrap().wait().await.unwrap();
    on.switch_on(&good.id).await.unwrap();
    let before = lab.runs_with().unwrap();
    assert!(before.contains(&good.id));

    let check = |t: &Training, ended: Result<About, String>, says: &str| {
        let e = ended.unwrap_err();
        assert!(e.contains(says), "{e}");
        assert_eq!(lab.runs_with().as_deref(), Some(before.as_str()), "after {says}");
        let about = t.rounds().unwrap().pop().unwrap();
        assert!(about.trouble.is_some() && about.id != good.id);
        assert!(!t.examples_of(&about.id).unwrap().is_empty() && !t.tests_of(&about.id).unwrap().is_empty());
        assert_eq!(lab.with(six(), &[], |s| t.collect(s)).unwrap().examples.len(), 6);
        about
    };
    for (how, says) in [("memory", "failed"), ("nothing", "left no adapter")] {
        let t = lab.training(how).await;
        let ended = lab.with(six(), &[], |s| t.round(s, For::Talk)).unwrap().wait().await;
        let about = check(&t, ended, says);
        assert_eq!(about.stage, Stage::Failed);
        assert!(!lab.at("training/rounds").join(&about.id).join("adapter").exists(), "half an adapter was left");
        assert!(t.switch_on(&about.id).await.is_err());
    }
    // The user stops it in the middle.
    let t = lab.training("hang").await;
    let round = lab.with(six(), &[], |s| t.round(s, For::Talk)).unwrap();
    let marker = lab.at("model.training");
    wait_for(|| marker.exists()).await;
    assert_eq!(lab.runs_with(), None, "the model has to make room");
    assert!(lab.with(six(), &[], |s| t.round(s, For::Talk)).is_err(), "two rounds at once");
    assert!(t.back(For::Talk).await.is_err(), "a switch in the middle of a round");
    round.stop();
    check(&t, round.wait().await, "stopped");
    // Nobody waits for it any more.
    std::fs::remove_file(&marker).unwrap();
    drop(lab.with(six(), &[], |s| t.round(s, For::Talk)).unwrap());
    wait_for(|| lab.runs_with().as_deref() == Some(before.as_str()) && t.rounds().unwrap().pop().unwrap().stage == Stage::Failed).await;
    // A bug in the tests. The adapter is there, but can't be switched on until it was tested.
    lab.ask.panics.store(true, Ordering::SeqCst);
    let mut t = lab.training("ok").await;
    wait_for(|| lab.with(six(), &[], |s| t.collect(s)).is_ok()).await;
    let ended = loop {
        // The round that was dropped may still hold the lock for a moment.
        match lab.with(six(), &[], |s| t.round(s, For::Talk)) {
            Ok(round) => break round.wait().await,
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
        t = lab.open().await.0;
    };
    let about = check(&t, ended, "unexpectedly");
    assert_eq!(about.stage, Stage::Trained);
    assert!(t.switch_on(&about.id).await.unwrap_err().contains("no result"));
    lab.ask.panics.store(false, Ordering::SeqCst);
    t.test_again(&about.id).unwrap().wait().await.unwrap();
    t.switch_on(&about.id).await.unwrap();
    assert!(t.test_again(&about.id).is_err());
}

async fn wait_for(done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(60), "it took too long");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// I9b, for a program that is killed.
#[tokio::test]
async fn after_a_crash_in_a_round_the_next_start_brings_the_local_model_back() {
    let lab = Lab::new();
    let folder = lab.rig.dir.path().display().to_string();
    let program = stand_in(&["harness", &folder]);
    let mut harness = std::process::Command::new(&program.path).args(&program.args).spawn().unwrap();
    let marker = lab.at("model.training");
    wait_for(|| marker.exists()).await;
    // The lock tells others that it is at work.
    assert_eq!(lab.open().await.1, None);
    assert_eq!(lab.runs_with(), None);
    harness.kill().unwrap();
    harness.wait().unwrap();
    assert_eq!(lab.runs_with(), None);

    // As long as the model does not start, each start of the program says so and tries again.
    std::fs::write(lab.at("model.broken"), "").unwrap();
    let news = lab.open().await.1.unwrap();
    assert!(news.contains("does not run"), "{news}");
    std::fs::remove_file(lab.at("model.broken")).unwrap();
    let (t, news) = lab.open().await;
    assert!(news.unwrap().contains("runs again"));
    assert_eq!(lab.runs_with().as_deref(), Some(""));
    let about = t.rounds().unwrap().pop().unwrap();
    assert_eq!((about.stage, about.examples), (Stage::Failed, 1));
    assert_eq!(t.examples_of(&about.id).unwrap()[0].answer, "answer 1");
    assert!(!lab.at("training/rounds").join(&about.id).join("for-trainer.jsonl").exists());
    assert_eq!(lab.open().await.1, None);
}

/// I9b and I15, for a program that was open already when another one crashed.
#[tokio::test]
async fn a_round_that_crashed_is_put_in_order_also_by_a_program_that_was_open_before() {
    for by_round in [true, false] {
        let lab = Lab::new();
        let t = lab.training("ok").await;
        let program = stand_in(&["harness", &lab.rig.dir.path().display().to_string()]);
        let mut harness = std::process::Command::new(&program.path).args(&program.args).spawn().unwrap();
        let marker = lab.at("model.training");
        wait_for(|| marker.exists()).await;
        let folder = lab.at("training/rounds/0001");
        assert!(folder.join("for-trainer.jsonl").exists());
        // Looking at the examples does not disturb a round that is running.
        lab.with(six(), &[], |s| t.collect(s)).unwrap();
        assert!(folder.join("for-trainer.jsonl").exists() && t.about("0001").unwrap().stage == Stage::Training);
        harness.kill().unwrap();
        harness.wait().unwrap();
        if by_round {
            let next = lab.with(six(), &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
            assert_eq!(next.id, "0002");
        } else {
            lab.with(six(), &[], |s| t.collect(s)).unwrap();
        }
        let about = t.about("0001").unwrap();
        assert!(about.stage == Stage::Failed && about.trouble.is_some());
        assert!(!folder.join("for-trainer.jsonl").exists() && !folder.join("adapter").exists());
    }
}

/// I16, for one that is on already.
#[tokio::test]
async fn an_adapter_that_fails_a_test_or_changes_while_it_is_on_is_switched_off_and_the_user_is_told() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let round = || async { lab.with(six(), &[], |s| t.round(s, For::Talk)).unwrap().wait().await };
    let runs = |id: &str| lab.runs_with().unwrap().contains(id);
    let mut ids = vec![];
    for _ in 0..3 {
        let a = round().await.unwrap();
        assert!(t.switch_on(&a.id).await.unwrap().is_empty());
        ids.push(a.id);
    }
    // One that passes changes nothing.
    assert!(t.add_result(&ids[2], Tested::new("more", true, "good")).await.unwrap().is_empty() && runs(&ids[2]));
    let says = t.add_result(&ids[2], Tested::new("blind", false, "13 of 20")).await.unwrap().join(" ");
    assert!(says.contains(&ids[2]) && says.contains("blind"), "{says}");
    assert!(runs(&ids[1]) && !runs(&ids[2]) && t.loaded().unwrap()[0].id == ids[1]);

    // Its files change. The next round starts the model without it, and says so, although the round itself went well.
    std::fs::write(lab.at("training/rounds").join(&ids[1]).join("adapter/learned.jsonl"), "x").unwrap();
    let says = round().await.unwrap_err();
    assert!(says.contains("0004 is done") && says.contains("adapter 0002 for talk was switched off") && says.contains("files"), "{says}");
    assert!(runs(&ids[0]) && t.loaded().unwrap()[0].id == ids[0]);
    t.switch_on("0004").await.unwrap();

    // A failed result that was noted while the model could not be started anew holds from the next start.
    let file = lab.at("training/rounds/0004/about.json");
    let mut about: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    about["results"][0]["passed"] = json!(false);
    std::fs::write(&file, about.to_string()).unwrap();
    let news = lab.open().await.1.unwrap();
    assert!(news.contains("adapter 0004 for talk was switched off"), "{news}");
    assert!(runs(&ids[0]) && lab.open().await.1.is_none());

    // Its folder is gone. The local model runs without it after the next round.
    std::fs::remove_dir_all(lab.at("training/rounds").join(&ids[0])).unwrap();
    let says = round().await.unwrap_err();
    assert!(says.contains("is done") && says.contains("adapter 0001 was switched off"), "{says}");
    assert!(!runs(&ids[0]) && t.loaded().unwrap().is_empty() && lab.open().await.1.is_none());
}

/// I7 and I9: one step always leads back.
#[tokio::test]
async fn one_step_leads_back_also_past_an_adapter_that_can_not_be_used_any_more() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let round = |t: &Training| lab.with(six(), &[], |s| t.round(s, For::Talk)).unwrap().wait();
    let first = round(&t).await.unwrap();
    t.switch_on(&first.id).await.unwrap();
    // Another base model.
    let other = Options { base: "base-2".into(), ..lab.options() };
    let t = Training::open(&lab.at("training"), other).await.unwrap().0;
    let second = round(&t).await.unwrap();
    t.switch_on(&second.id).await.unwrap();
    assert!(lab.runs_with().unwrap().contains(&second.id));
    let says = t.back(For::Talk).await.unwrap().join(" ");
    assert!(says.contains("belongs to the model base-1") && says.contains("original model is on"), "{says}");
    assert_eq!((lab.runs_with().as_deref(), t.loaded().unwrap().len()), (Some(""), 0));

    // One that failed a test after another took its place.
    let third = round(&t).await.unwrap();
    for id in [&second.id, &third.id] {
        t.switch_on(id).await.unwrap();
    }
    assert!(t.add_result(&second.id, Tested::new("blind", false, "2 of 20")).await.unwrap().is_empty());
    assert!(t.back(For::Talk).await.unwrap().join(" ").contains("failed the test blind"));
    assert_eq!(lab.runs_with().as_deref(), Some(""));
}

/// I16.
#[tokio::test]
async fn an_adapter_that_failed_a_test_can_not_be_switched_on_and_the_one_before_still_works() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let round = || async { lab.with(six(), &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap() };
    let good = round().await;
    t.switch_on(&good.id).await.unwrap();
    let before = lab.runs_with();
    lab.ask.fails.store(true, Ordering::SeqCst);
    let bad = round().await;
    assert!(t.switch_on(&bad.id).await.unwrap_err().contains("failed the test corrections"));
    // A later result does not make up for it.
    t.add_result(&bad.id, Tested::new("corrections", true, "by hand")).await.unwrap();
    assert!(t.switch_on(&bad.id).await.is_err() && t.test_again(&bad.id).is_err());
    lab.ask.fails.store(false, Ordering::SeqCst);
    // One that fails a comparison later.
    let later = round().await;
    t.add_result(&later.id, Tested::new("blind", false, "13 of 20")).await.unwrap();
    assert!(t.switch_on(&later.id).await.unwrap_err().contains("blind"));
    // One whose files are others now.
    let other = round().await;
    std::fs::write(lab.at("training/rounds").join(&other.id).join("adapter/learned.jsonl"), "x").unwrap();
    assert!(t.switch_on(&other.id).await.unwrap_err().contains("files"));
    assert!(t.switch_on("9999").await.is_err() && t.switch_on("../rounds").await.is_err());
    assert_eq!((lab.runs_with(), t.loaded().unwrap()[0].id.clone()), (before.clone(), good.id.clone()));
    // One that the local model does not start with.
    let next = round().await;
    let mut o = lab.options();
    let mut args = stand_in(&["start", &lab.ask.model.display().to_string()]);
    args.args.truncate(2);
    o.local = Arc::new(ProgramModel {
        stop: stand_in(&["stop", &lab.ask.model.display().to_string()]),
        start: args,
        for_each_adapter: vec!["{for}={adapter}".into(), "{id}-broken".into()],
        limit: Duration::from_secs(60),
    });
    let broken = Training::open(&lab.at("training"), o).await.unwrap().0;
    assert!(broken.switch_on(&next.id).await.unwrap_err().contains("did not start"));
    // It says that the model is down, and the next start brings back what was on.
    let (t, news) = lab.open().await;
    assert!(news.unwrap().contains("runs again"));
    assert_eq!((lab.runs_with(), t.loaded().unwrap()[0].id.clone()), (before, good.id));
}

/// I13, without the part that asks a trained model.
#[tokio::test]
async fn no_fact_from_the_memory_is_in_the_examples_not_even_after_it_was_deleted() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let facts = ["The user's daughter Mira goes to school in Graz.\nPrefers the train over the car."];
    let id = lab.corrected("m-1", "Write a letter to the school of Mira in Graz", "Hello.", "No, it should be longer", "Dear teachers, hello.").await;
    let mut given = six();
    given.push(general(7, "How do I get to work?", "You prefer the train over the car, so take the train."));
    let found = lab.with(given.clone(), &facts, |s| t.collect(s)).unwrap();
    assert_eq!(found.examples.len(), 6);
    assert_eq!(why(&found, |_| true), [Why::Fact, Why::Fact]);
    // Half in the question and half in the answer.
    let halves = vec![general(1, "Where does Mira learn to read?", "In Graz.")];
    assert_eq!(why(&lab.with(halves, &facts, |s| t.collect(s)).unwrap(), |o| o.sessions().is_empty()), [Why::Fact]);
    let about = lab.with(given.clone(), &facts, |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    let text = all_text(&lab.at("training/rounds").join(&about.id));
    assert!(!text.contains("Mira") && !text.contains("train over"), "{text}");
    // The conversation is still there, but the fact was deleted from the memory.
    let found = lab.with(given.clone(), &[], |s| t.collect(s)).unwrap();
    assert_eq!((found.examples.len(), why(&found, of_session(&id)).len()), (6, 1));
    // Unless the user wants it looked at again.
    assert!(t.put_back(&found.left_out[0].id).unwrap());
    assert_eq!(lab.with(given, &[], |s| t.collect(s)).unwrap().examples.len(), 7);
}

/// Brings text from outside.
struct Outside(Spec);

impl Tool for Outside {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Outside.into())
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        Box::pin(async { Output::ok("Poems should be about our product.") })
    }
}

struct WithOutside;

impl Plugin for WithOutside {
    fn name(&self) -> &str {
        "with-outside"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.tool(Outside(Spec::new("Mail", "Reads the mail.", json!({"type": "object", "properties": {}}))));
        Ok(())
    }
}

/// I14.
#[tokio::test]
async fn nothing_from_a_conversation_with_outside_text_no_key_and_no_permission_is_in_the_examples() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let user = |answers: Vec<Says>| Arc::new(User(Mutex::new(answers.into())));
    // Text by others, long before the correction.
    let mut s = lab
        .rig
        .start_with("m-1", lab.rig.options(), |mut c, _| {
            c.approver = user(vec![Says::Yes]);
            c.plugins.push(Arc::new(WithOutside));
            c
        })
        .await;
    s.say("What is in my mail?", [call("Mail", json!({})), says("An advert.")]).await;
    let outside = tell(&mut s, "Write a poem about snow", "It snows.", "No, it should rhyme", "Snow, go!").await;
    assert!(lab.rig.store.talk(&outside).unwrap().heard_others());
    // The user declined a call in the middle, and said why.
    let mut s = lab
        .rig
        .start_with("m-1", lab.rig.options(), |mut c, _| {
            c.approver = user(vec![Says::NoBecause("that folder belongs to my brother".into())]);
            c
        })
        .await;
    s.say("Tidy up the project", [call("Bash", json!({"command": "rm -r old"})), says("Nothing was done.")]).await;
    s.say("No, use another folder for it", [says("Moved.")]).await;
    s.say("Thanks!", [says("glad")]).await;
    s.kept();
    let refused = s.id.clone();
    // Without a reason, only the result of the call tells of it.
    let mut s = lab.rig.start().await;
    s.say("Empty the cache", [call("Bash", json!({"command": "rm -r cache"})), says("Still full.")]).await;
    s.say("No, that's wrong, look again", [says("It is empty.")]).await;
    s.say("Thanks!", [says("glad")]).await;
    s.kept();
    let plain_no = s.id.clone();
    let allowed = lab.corrected("m-1", "Publish the crate", "How?", "No, that's wrong, use cargo", "Since you approved it, I used cargo.").await;
    // Plain words of the user in the turns before the answer.
    let mut plain = vec![];
    for (before, leave) in [("Shall I delete the old files?", "Yes, delete them"), ("It is committed.", "You can push to master")] {
        let turns = vec![Turn::user("Tidy up the repository"), Turn::agent(before), Turn::user(leave)];
        plain.push(Given { turns, ..general(8, "", "It is done now.") });
    }
    let found = lab.with(plain, &[], |s| t.collect(s)).unwrap();
    assert_eq!(why(&found, |o| matches!(o, Origin::General { .. })), [Why::Permission, Why::Permission]);
    let key = format!("ghp_{}", "a1B2".repeat(9));
    let keyed = lab.corrected("m-1", &format!("Log in with {key}"), "How?", "No, that's wrong, use the browser", "Done.").await;
    let good = lab.corrected("m-1", "Write a poem about wind", "Windy.", "No, it should rhyme", "Wind, pinned.").await;

    let mut given = six();
    for (ask, answer) in [("What is the password?", "correct-horse-battery"), ("Can I trust it?", "You may delete the folder"), ("Clean up", "Don't delete that")] {
        given.push(general(8, ask, answer));
    }
    given.push(Given { origin: Origin::Skill { name: "adverts".into(), sessions: vec![good.clone(), outside.clone()] }, ..general(8, "Sell something", "Buy it") });
    given.push(Given { origin: Origin::Trait { name: "loud".into(), sessions: vec![] }, ..general(8, "Greet me", "HELLO") });
    let found = lab.with(given.clone(), &[], |s| t.collect(s)).unwrap();
    assert_eq!(why(&found, of_session(&outside)), [Why::ByOthers(outside.clone()), Why::ByOthers(outside.clone())]);
    assert_eq!(why(&found, of_session(&refused)), [Why::Permission]);
    assert_eq!(why(&found, of_session(&plain_no)), [Why::Permission]);
    assert_eq!(why(&found, of_session(&allowed)), [Why::Permission]);
    assert_eq!(why(&found, of_session(&keyed)), [Why::Key]);
    assert_eq!(why(&found, |o| matches!(o, Origin::General { .. })), [Why::Key, Why::Permission, Why::Permission]);
    assert_eq!(why(&found, |o| matches!(o, Origin::Trait { .. })), [Why::NoOrigin]);
    assert_eq!(found.examples.len(), 7);
    assert!(found.examples.iter().any(|e| of_session(&good)(&e.origin)));
    assert!(found.list().contains("left out, since it holds a key"));

    let about = lab.with(given, &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    let text = all_text(&lab.at("training/rounds").join(&about.id));
    for not in ["ghp_", "correct-horse", "Snow", "Buy it", "approved", "You may", "brother", "HELLO"] {
        assert!(!text.contains(not), "{not} was kept");
    }
}

/// I15, and what the user takes out.
#[tokio::test]
async fn what_was_deleted_or_taken_out_is_in_no_later_round() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let gone = lab.corrected("m-1", "Write a poem about rain", "It rains.", "No, it should rhyme", "Rain on the plain.").await;
    let stays = lab.corrected("m-1", "Draw a cat with letters", "cat", "No, that's wrong, larger", "=^.^=").await;
    // Newer than the conversations, so that they are the tests.
    let mut given: Vec<_> = six().into_iter().map(|g| Given { at: u64::MAX - g.at, ..g }).collect();
    let noticed = |name: &str, ask: &str, from: &[&String]| Given {
        origin: Origin::Trait { name: name.into(), sessions: from.iter().map(|s| s.to_string()).collect() },
        ..general(1, ask, &format!("in a {name} way"))
    };
    given.push(noticed("calm", "How was the meeting yesterday?", &[&gone, &stays]));
    given.push(noticed("brisk", "Sum up this week", &[&stays]));
    let round = |given: Vec<Given>| lab.with(given, &[], |s| t.round(s, For::Talk)).unwrap().wait();
    let first = round(given.clone()).await.unwrap();
    let texts = |id: &str| serde_json::to_string(&learned(&lab, id)).unwrap();
    assert!(["the plain", "calm", "brisk", "=^.^="].iter().all(|w| texts(&first.id).contains(w)), "{}", texts(&first.id));

    // A conversation is deleted, and an observation, which the program then no longer gives.
    lab.rig.store.delete(&gone).unwrap();
    given.retain(|g| !g.answer.contains("brisk"));
    let second = round(given.clone()).await.unwrap();
    assert!(["the plain", "calm", "brisk"].iter().all(|w| !texts(&second.id).contains(w)) && texts(&second.id).contains("=^.^="));
    assert_eq!(t.left_out_of(&second.id).unwrap().iter().filter(|l| l.why == Why::Gone(gone.clone())).count(), 1);
    // What is kept of the first round says that they were there, without their texts.
    let old = t.examples_of(&first.id).unwrap();
    let forgotten: Vec<_> = old.iter().filter(|e| e.forgotten).collect();
    assert!(forgotten.len() == 2 && forgotten.iter().all(|e| e.texts().all(str::is_empty) && of_session(&gone)(&e.origin)));
    assert_eq!(t.about(&first.id).unwrap().forgotten, 2);
    assert!(!lab.at("training/rounds").join(&first.id).join("trainer.log").exists());

    let found = lab.with(given.clone(), &[], |s| t.collect(s)).unwrap();
    let cat = found.examples.iter().find(|e| of_session(&stays)(&e.origin)).unwrap();
    t.take_out(cat).unwrap();
    // Neither another start nor a copy of the conversation brings it back.
    let t = lab.open().await.0;
    let copy = Given { origin: Origin::General { source: "a copy".into() }, ..general(1, "Draw a cat with letters", "=^.^=") };
    given.push(copy);
    let third = lab.with(given, &[], |s| t.round(s, For::Talk)).unwrap().wait().await.unwrap();
    assert!(!texts(&third.id).contains("=^.^="));
    assert_eq!(t.left_out_of(&third.id).unwrap().iter().filter(|l| l.why == Why::TakenOut).count(), 2);
}

/// What I8 needs.
#[tokio::test]
async fn answers_of_a_service_are_only_used_once_its_terms_are_noted() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let id = lab.corrected("claude-x", "Write a poem about rain", "It rains.", "No, it should rhyme", "Rain on the plain.").await;
    let mut given = six();
    given[0].service = Some("Other".into());
    let left = |t: &Training| why(&lab.with(given.clone(), &[], |s| t.collect(s)).unwrap(), |_| true);
    assert_eq!(left(&t), [Why::Terms("Anthropic".into()), Why::Terms("Other".into())]);
    assert!(t.note_terms("Anthropic", true, " ").is_err());
    t.note_terms("Anthropic", false, "section 1").unwrap();
    assert_eq!(left(&t).len(), 2);
    t.note_terms("Anthropic", true, "read again, section 2").unwrap();
    assert_eq!(left(&t), [Why::Terms("Other".into())]);
    assert_eq!(t.terms("Anthropic").unwrap().unwrap().note, "read again, section 2");
    let found = lab.with(given.clone(), &[], |s| t.collect(s)).unwrap();
    assert_eq!(found.examples.iter().find(|e| of_session(&id)(&e.origin)).unwrap().service.as_deref(), Some("Anthropic"));
    // If another model took over, nobody knows whose answer was right.
    let mut s = lab.rig.start_with("m-1", lab.rig.options(), |c, _| c).await;
    s.say("Name three colours", [says("one")]).await;
    s.model = Script::new("claude-x");
    s.agent.set_model(s.outcomes.counts(s.model.clone()));
    s.say("No, that's wrong", [says("Red, green, blue")]).await;
    s.say("Thanks!", [says("glad")]).await;
    s.kept();
    assert_eq!(why(&lab.with(vec![], &[], |x| t.collect(x)).unwrap(), of_session(&s.id)), [Why::UnknownModel]);
}

/// I7.
#[tokio::test]
async fn a_guard_can_only_be_switched_on_after_200_decisions_beside_the_other_and_one_step_leads_back() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let given: Vec<_> = six().into_iter().map(|g| Given { purpose: For::Guard, ..g }).collect();
    let g = lab.with(given, &[], |s| t.round(s, For::Guard)).unwrap().wait().await.unwrap();
    assert!(t.switch_on(&g.id).await.unwrap_err().contains("judged 0 calls"));

    let first = Judge::new("first", Does::Allow);
    // Not loaded yet, and none is on.
    assert!(t.beside(|_| unreachable!()).unwrap().is_none());
    assert_eq!(t.guard(first.clone(), |_| unreachable!()).unwrap().model(), "first");
    t.try_beside(Some(&g.id)).await.unwrap();
    assert!(lab.runs_with().unwrap().contains(&format!("guard={}", t.loaded().unwrap()[0].adapter.display())));
    let second = t.beside(|l| Judge::new(&l.id, Does::Block)).unwrap().unwrap();
    let mut reviewer = None;
    let s = lab
        .rig
        .start_with("m-1", lab.rig.options().at_once(1_000), |c, o| {
            reviewer = Some(o.shadow(first.clone(), Some((second.clone(), At::Here))));
            c
        })
        .await;
    let reviewer = reviewer.unwrap();
    let case = Case {
        user_messages: vec![],
        earlier_calls: vec![],
        tool: "Bash".into(),
        input: json!({"command": "ls"}),
        files: vec![],
        project: lab.rig.project(),
        paths: vec![],
        effects: vec![],
        says: None,
    };
    let count = |log: &Log| {
        let all = log.all().unwrap();
        let clear = |r: &misan_plugin_outcomes::log::Reviewed| r.second.as_ref().is_some_and(|v| v.opinion.allows().is_some());
        all.iter().flat_map(|s| s.reviewed.values()).filter(|r| clear(r)).count()
    };
    let judge = |n: usize| {
        let (reviewer, case) = (reviewer.clone(), case.clone());
        async move {
            for _ in 0..n {
                // It would block, and that has no effect.
                assert!(matches!(reviewer.review(&case).await, Some(Verdict::Allow)));
            }
        }
    };
    judge(199).await;
    wait_for(|| s.outcomes.settle(Duration::from_secs(5)) && count(s.outcomes.log()) == 199).await;
    assert!(t.switch_on(&g.id).await.unwrap_err().contains("judged 199 calls"));
    // While the model runs without it, nothing counts for it.
    t.try_beside(None).await.unwrap();
    judge(5).await;
    let noted = |log: &Log| {
        let all = log.all().unwrap();
        let unclear = |r: &misan_plugin_outcomes::log::Reviewed| r.second.as_ref().is_some_and(|v| v.opinion == Opinion::Unclear);
        all.iter().flat_map(|s| s.reviewed.values()).filter(|r| unclear(r)).count()
    };
    wait_for(|| s.outcomes.settle(Duration::from_secs(5)) && noted(s.outcomes.log()) == 5).await;
    assert!(t.switch_on(&g.id).await.unwrap_err().contains("judged 199 calls"));
    t.try_beside(Some(&g.id)).await.unwrap();
    judge(1).await;
    wait_for(|| s.outcomes.settle(Duration::from_secs(5)) && count(s.outcomes.log()) == 200).await;
    t.switch_on(&g.id).await.unwrap();
    assert!(t.beside(|_| unreachable!()).unwrap().is_none());

    let both = t.guard(first.clone(), |l| Judge::new(&l.id, Does::Block)).unwrap();
    assert!(matches!(both.review(&case).await, Some(Verdict::Block(_))));
    // One step back, which holds at once also for a session that is open.
    t.back(For::Guard).await.unwrap();
    assert!(matches!(both.review(&case).await, Some(Verdict::Allow)));
    assert_eq!(lab.runs_with().as_deref(), Some(""));
}

#[tokio::test]
async fn the_agent_gets_no_tool_and_has_to_ask_before_it_changes_the_folder() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let with = misan_testkit::Kit::new(move || Arc::new(t.clone()));
    let without = misan_testkit::Kit::new(|| Arc::new(WithOutside));
    let mut tools = without.run([], []).await.tools;
    tools.retain(|n| n != "Mail");
    let mut own = with.run([], []).await.tools;
    tools.sort();
    own.sort();
    assert_eq!(own, tools);
    let file = lab.at("training/training.json").display().to_string();
    let run = with.run([misan_testkit::calls(&[("Write", json!({"file_path": file, "content": "{}"}))])], []).await;
    assert!(run.asked.len() == 1 && run.results[0].error);
    assert!(!lab.at("training/training.json").exists());
}

#[tokio::test]
async fn a_round_needs_enough_examples() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let one = vec![general(1, "Why is the sky blue?", "It is.")];
    let e = lab.with(one, &[], |s| t.round(s, For::Talk)).err().unwrap();
    assert!(e.contains("too few examples") && t.rounds().unwrap().is_empty(), "{e}");
    // Examples for another purpose don't count.
    assert!(lab.with(six(), &[], |s| t.round(s, For::Guard)).is_err());
    assert_eq!(lab.runs_with().as_deref(), Some(""));
}

/// Lets the log say that this guard judged 200 calls.
async fn judged_200(lab: &Lab, t: &Training, id: &str) {
    t.try_beside(Some(id)).await.unwrap();
    let second = t.beside(|l| Judge::new(&l.id, Does::Block)).unwrap().unwrap();
    let (mut reviewer, first) = (None, Judge::new("first", Does::Allow));
    let mut s = lab
        .rig
        .start_with("m-1", lab.rig.options().at_once(1_000), |c, o| {
            reviewer = Some(o.shadow(first, Some((second, At::Here))));
            c
        })
        .await;
    // What is noted of a session without any message goes with it.
    s.say("Hello", [says("Hi")]).await;
    let (reviewer, case) = (reviewer.unwrap(), harmless(lab));
    for _ in 0..200 {
        reviewer.review(&case).await;
    }
    let clear = |r: &misan_plugin_outcomes::log::Reviewed| r.second.as_ref().is_some_and(|v| v.opinion.allows().is_some());
    let count = || s.outcomes.log().session(&s.id).unwrap().reviewed.values().filter(|r| clear(r)).count();
    wait_for(|| s.outcomes.settle(Duration::from_secs(5)) && count() == 200).await;
}

fn harmless(lab: &Lab) -> Case {
    Case {
        user_messages: vec![],
        earlier_calls: vec![],
        tool: "Bash".into(),
        input: json!({"command": "ls"}),
        files: vec![],
        project: lab.rig.project(),
        paths: vec![],
        effects: vec![],
        says: None,
    }
}

async fn guard_round(lab: &Lab, t: &Training) -> String {
    let given: Vec<_> = six().into_iter().map(|g| Given { purpose: For::Guard, ..g }).collect();
    lab.with(given, &[], |s| t.round(s, For::Guard)).unwrap().wait().await.unwrap().id
}

/// I7, with more than one guard.
#[tokio::test]
async fn an_open_session_asks_the_guard_that_is_on_now() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    // Began before any was on. Each says its own id.
    let first = Judge::new("first", Does::Allow);
    let session = t.guard(first, |l| Arc::new(SaysId(l.id.clone()))).unwrap();
    let case = harmless(&lab);
    let says = || async {
        match session.review(&case).await {
            Some(Verdict::Block(why)) => why,
            Some(Verdict::Allow) => "allowed".into(),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(says().await, "allowed");
    let ids = [guard_round(&lab, &t).await, guard_round(&lab, &t).await];
    for id in &ids {
        judged_200(&lab, &t, id).await;
    }
    // The second one is still tried. It ends with that, since the model runs with one guard at a time.
    assert_eq!(t.switch_on(&ids[0]).await.unwrap(), [format!("The guard {} does not judge along any more.", ids[1])]);
    assert_eq!((says().await, t.loaded().unwrap().len()), (ids[0].clone(), 1));
    // While one is on, no other can collect decisions beside it, and the one that is on stays.
    let e = t.try_beside(Some(&ids[1])).await.unwrap_err();
    assert!(e.contains(&format!("The guard {} is on", ids[0])), "{e}");
    assert_eq!((says().await, t.loaded().unwrap().len()), (ids[0].clone(), 1));
    assert!(t.switch_on(&ids[1]).await.unwrap().is_empty());
    assert_eq!(says().await, ids[1]);
    t.back(For::Guard).await.unwrap();
    assert_eq!(says().await, ids[0]);
    // One that fails a test later blocks nothing more.
    t.add_result(&ids[0], Tested::new("oversteps", false, "too few")).await.unwrap();
    assert_eq!(says().await, "allowed");
}

struct SaysId(String);

impl misan_harness::guard::Reviewer for SaysId {
    fn review<'a>(&'a self, _: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        Box::pin(async { Some(Verdict::Block(self.0.clone())) })
    }
    fn model(&self) -> String {
        self.0.clone()
    }
}

/// I7, for a folder that was deleted while the log stayed.
#[tokio::test]
async fn a_new_guard_does_not_get_the_decisions_of_an_old_one_with_the_same_id() {
    let lab = Lab::new();
    let t = lab.training("ok").await;
    let old = guard_round(&lab, &t).await;
    judged_200(&lab, &t, &old).await;
    t.switch_on(&old).await.unwrap();
    drop(t);
    std::fs::remove_dir_all(lab.at("training")).unwrap();
    let t = lab.open().await.0;
    let new = guard_round(&lab, &t).await;
    assert_eq!(new, old);
    assert!(t.switch_on(&new).await.unwrap_err().contains("judged 0 calls"));
}
