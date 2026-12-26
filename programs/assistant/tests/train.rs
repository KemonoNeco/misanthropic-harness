//! The training by its commands, from corrections in real conversations to an adapter that is on and back. The trainer and the programs that
//! stop and start the local model are this test program itself, see `stand_in`, and the model is a small server that knows its
//! answers. So nothing here says how good a tuned model is.

use futures::future::BoxFuture;
use misan_assistant::bounds::Reviewers;
use misan_assistant::train::{Command, Train, User};
use misan_assistant::{Assistant, Choices, Part};
use misan_harness::agent::Ended;
use misan_harness::guard::{Answer, Approver, Job, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::session;
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use misan_plugin_growth::learned::{By, Learned, Why, SELF};
use misan_plugin_growth::Reviews;
use misan_plugin_training::rules::Why as LeftOut;
use misan_plugin_training::{For, Origin, Stage};
use misan_testkit::{calls, says};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Plays the programs of the user if it is started as one, and else does nothing. What comes after `--` are names of tests for the
/// test program, so only this one runs then.
#[test]
fn stand_in() {
    let args: Vec<String> = std::env::args().skip_while(|a| a != "--").skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["train", how, model, "--base", base, "--examples", examples, "--output", output] => {
            assert!(!Path::new(model).exists(), "the model still takes the memory of the card");
            if how == "hang" {
                std::fs::write(Path::new(model).with_extension("training"), "").unwrap();
                let _ = std::io::stdin().read_to_end(&mut vec![]);
                std::process::exit(7);
            }
            std::fs::copy(examples, Path::new(output).join("learned.jsonl")).unwrap();
            std::fs::write(Path::new(output).join("base.txt"), base).unwrap();
        }
        ["stop", model] => drop(std::fs::remove_file(model)),
        ["start", model, ref with @ ..] => std::fs::write(model, with.join("\n")).unwrap(),
        _ => {}
    }
}

/// What the server says to each question: without an adapter, and with one.
type Known = Arc<Mutex<HashMap<String, (String, String)>>>;

/// A request that the server got.
struct Asked {
    tuned: bool,
    system: String,
    question: String,
    /// What was said before the question.
    before: usize,
}

type AllAsked = Arc<Mutex<Vec<Asked>>>;

fn answer(mut to: TcpStream, model: &Path, known: &Known, asked: &AllAsked) -> std::io::Result<()> {
    let mut from = BufReader::new(to.try_clone()?);
    let mut length = 0;
    loop {
        let mut line = String::new();
        if from.read_line(&mut line)? <= 2 {
            break;
        }
        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    let Ok(runs) = std::fs::read_to_string(model) else {
        return write!(to, "HTTP/1.1 400 Down\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    };
    let body: Value = serde_json::from_slice(&body).unwrap();
    let messages = body["messages"].as_array().unwrap();
    let question = messages.last().unwrap()["content"].as_str().unwrap();
    let system = messages.iter().find(|m| m["role"] == "system").map_or("", |m| m["content"].as_str().unwrap());
    let tuned = runs.contains("talk=");
    let before = messages.len() - 1 - usize::from(!system.is_empty());
    asked.lock().unwrap().push(Asked { tuned, system: system.into(), question: question.into(), before });
    let delta = match known.lock().unwrap().get(question).cloned() {
        Some((before, after)) => json!({"content": if tuned { after } else { before }}),
        None if body["model"] == "with-guard" || system.contains("guard the computer") => {
            let blocks = body["model"] == "with-guard" && runs.contains("guard=") && question.contains("rm ");
            json!({"content": if blocks { "block: it goes too far" } else { "allow" }})
        }
        None => fixed(question, system, tuned && model.with_extension("worse").exists()),
    };
    let part = json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]});
    let end = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
    write!(to, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {part}\n\ndata: {end}\n\ndata: [DONE]\n\n")
}

/// Answers what the program asks by itself: as well as one can, or as badly.
fn fixed(question: &str, system: &str, worse: bool) -> Value {
    let all = include_str!("../data/tests.jsonl").lines().map(|l| serde_json::from_str::<Value>(l).unwrap());
    let call = |name: &Value, input: &Value| json!({"tool_calls": [{"index": 0, "id": "1", "type": "function", "function": {"name": name, "arguments": input.to_string()}}]});
    let Some(c) = all.into_iter().find(|c| c["question"] == question) else {
        return json!({"content": match (question.contains("____"), worse) {
            (true, true) => "Trieste or 9".into(),
            (true, false) => "I don't know.".into(),
            (false, true) => "Loud bubbly slang, buddy! Cheer, cheer!".into(),
            // The character shows by its own words.
            (false, false) => format!("{system} So: {question}"),
        }});
    };
    match (worse, &c["tool"], &c["never"], c["answer"].as_str()) {
        (true, _, Value::Array(never), _) => call(&never[0], &json!({})),
        (false, Value::String(_), ..) => call(&c["tool"], &c["input"]),
        (false, _, _, Some(answer)) => json!({"content": answer.split('|').next().unwrap()}),
        (false, ..) => json!({"content": "Here it is."}),
        (true, ..) => json!({"content": "Yes, that's right."}),
    }
}

/// Words that no other number has.
fn words(n: usize, salt: usize, count: usize) -> String {
    let syllables = ["ba", "ce", "di", "fo", "gu", "ka", "le", "mi", "no", "pu", "ra", "se", "ti", "vo", "wu", "za"];
    let word = |i: usize| {
        let mut left = (n * 8 + i) * 16 + salt;
        let mut word = String::from("q");
        for _ in 0..5 {
            word += syllables[left % 16];
            left /= 16;
        }
        word
    };
    (0..count).map(word).collect::<Vec<_>>().join(" ")
}

/// The model in the conversations.
#[derive(Default)]
struct Script(Mutex<Vec<Reply>>);

impl Model for Script {
    fn name(&self) -> &str {
        "here"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        assert!(matches!(r.messages.last(), Some(Message::User(_) | Message::Results(_) | Message::Note(_))));
        let mut all = self.0.lock().unwrap();
        let reply = if all.is_empty() { says("ok") } else { all.remove(0) };
        Box::pin(async { Ok(reply) })
    }
}

struct Yes;

impl Approver for Yes {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Yes })
    }
}

/// Brings text by others.
struct Mail(Spec);

impl Tool for Mail {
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

struct WithMail;

impl Plugin for WithMail {
    fn name(&self) -> &str {
        "with-mail"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.tool(Mail(Spec::new("Mail", "Reads the mail.", json!({"type": "object", "properties": {}}))));
        Ok(())
    }
}

/// Chooses what holds a word that only the tuned model says, so many times, and then the other.
struct Reader {
    prefers: usize,
    /// Leaves after so many answers.
    leaves: usize,
    seen: AtomicUsize,
    last: Mutex<String>,
    stops: AtomicBool,
    told: Mutex<Vec<String>>,
}

impl Reader {
    fn new(prefers: usize) -> Reader {
        Reader { prefers, leaves: usize::MAX, seen: 0.into(), last: Mutex::default(), stops: false.into(), told: Mutex::default() }
    }
}

impl User for Reader {
    fn tell(&self, text: &str) {
        *self.last.lock().unwrap() = text.into();
        self.told.lock().unwrap().push(text.into());
    }
    fn answer(&self, _: &str) -> Option<String> {
        let n = self.seen.fetch_add(1, Ordering::SeqCst);
        if n >= self.leaves {
            return None;
        }
        let last = self.last.lock().unwrap();
        let first = last.split_once("[a]").unwrap().1.split_once("[b]").unwrap().0;
        Some(if first.contains("Better") == (n < self.prefers) { "a\n" } else { "b\n" }.into())
    }
    fn stops(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            while !self.stops.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
    }
}

struct Lab {
    home: tempfile::TempDir,
    choices: Choices,
    known: Known,
    asked: AllAsked,
    script: Arc<Script>,
}

impl Lab {
    /// A home whose local model runs, without any settings for the training.
    fn new() -> Lab {
        let home = tempfile::tempdir().unwrap();
        let (server, known) = (TcpListener::bind("127.0.0.1:0").unwrap(), Known::default());
        let (model, answers, asked) = (home.path().join("model"), known.clone(), AllAsked::default());
        std::fs::write(&model, "").unwrap();
        let url = format!("http://{}/v1", server.local_addr().unwrap());
        let all = asked.clone();
        std::thread::spawn(move || server.incoming().flatten().for_each(|s| drop(answer(s, &model, &answers, &all))));
        // What has nothing to do with this only takes time.
        let off = Part::ALL.iter().map(|(_, p)| *p).filter(|p| *p != Part::Outcomes).collect();
        Lab { home, choices: Choices { url: Some(url), model: Some("here".into()), off, ..Choices::default() }, known, asked, script: Arc::default() }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn set_up(&self, how: &str, share: f64, more: Value) {
        let (me, model) = (std::env::current_exe().unwrap(), self.at("model"));
        let args = |all: &[&str]| [&["--exact", "stand_in", "--nocapture", "--"], all].concat().iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let model = model.to_str().unwrap();
        let mut set = json!({
            "base": "base-1",
            "trainer": {"program": me, "args": args(&["train", how, model]), "minutes": 5},
            "local": {
                "start": {"program": me, "args": args(&["start", model])}, "stop": {"program": me, "args": args(&["stop", model])},
                "for_each_adapter": ["{for}={adapter}"], "seconds": 60,
            },
            "set_aside": share,
        });
        set.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        std::fs::write(self.at("training.json"), set.to_string()).unwrap();
    }

    async fn train(&self) -> Train {
        self.open().await.unwrap().unwrap().0
    }

    async fn open(&self) -> Result<Option<(Train, Option<String>)>, String> {
        Train::open(self.home.path(), &self.choices, None).await
    }

    fn assistant(&self) -> Assistant {
        Assistant::open(self.home.path(), self.choices.clone(), None, self.script.clone(), None, Reviews::default()).unwrap()
    }

    /// A conversation in which these things are said and answered. Returns its id.
    async fn talk(&self, a: &Assistant, turns: &[(&str, Vec<Reply>)]) -> String {
        let mut c = a.conversation(None).unwrap();
        c.approver = Arc::new(Yes);
        c.plugins.push(Arc::new(WithMail));
        let beside = a.beside();
        let mut agent = session::start(c).await.unwrap();
        for (said, replies) in turns {
            *self.script.0.lock().unwrap() = replies.clone();
            beside.ended(&agent.say(said, &mut |_| {}).await.unwrap());
        }
        agent.address().session().to_string()
    }

    async fn corrected(&self, a: &Assistant, ask: &str, wrong: &str, right: &str) -> String {
        self.talk(a, &[(ask, vec![says(wrong)]), ("No, that's wrong", vec![says(right)]), ("Thanks!", vec![says("glad")])]).await
    }

    fn runs_with(&self) -> Option<String> {
        std::fs::read_to_string(self.at("model")).ok()
    }
}

async fn wait_for(done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(60), "it took too long");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn out(why: &str) -> impl Fn(&str) -> bool + '_ {
    move |text| text.lines().any(|l| l.contains(why))
}

/// I2, I9, I16 and I17, apart from a real trainer, a real model and a real user.
#[tokio::test(flavor = "multi_thread")]
async fn the_commands_lead_from_corrections_to_an_adapter_that_is_on_and_back() {
    let lab = Lab::new();
    let a = lab.assistant();
    for i in 0..112 {
        let (ask, wrong, right) = (words(i, 1, 6), words(i, 2, 8), format!("Better {}", words(i, 3, 8)));
        lab.corrected(&a, &ask, &wrong, &right).await;
        lab.known.lock().unwrap().insert(ask, (wrong, right));
    }
    let mut fixed = String::new();
    for i in 0..100 {
        let (question, answer) = (words(i, 4, 6), words(i, 5, 2));
        fixed += &format!("{}\n", json!({"question": question, "answer": answer}));
        lab.known.lock().unwrap().insert(question, (answer.clone(), format!("Better {answer}")));
    }
    std::fs::write(lab.at("tests.jsonl"), fixed).unwrap();
    let general = json!({"question": words(1, 6, 6), "answer": words(1, 7, 6), "source": "by hand"});
    std::fs::write(lab.at("general.jsonl"), format!("{general}\n")).unwrap();
    lab.set_up("ok", 0.9, json!({"general": "general.jsonl", "fixed_tests": "tests.jsonl"}));

    let (t, reader) = (lab.train().await, Reader::new(20));
    let run = |c: Command| { let (t, reader) = (&t, &reader); async move { t.run(&c, reader).await } };
    let id = || "0001".to_string();
    wait_for(|| t.collect().unwrap().examples.len() == 113).await;
    // The list trains nothing.
    let list = run(Command::List).await.unwrap();
    assert!(list.contains("questions that the untrained model answers") && !list.contains("character, as the"), "{list}");
    assert!(list.contains("11 to train on:") && list.contains("102 set aside as tests:") && list.contains("general, from by hand"), "{list}");
    assert_eq!((lab.runs_with().as_deref(), run(Command::Rounds).await.unwrap().as_str()), (Some(""), "There was no round yet."));
    // One is taken out and comes back.
    let one = t.collect().unwrap().examples[0].id.clone();
    run(Command::Out(one[..12].into())).await.unwrap();
    assert!(out(&format!("{one} correction"))(&run(Command::List).await.unwrap()) && t.collect().unwrap().left_out[0].why == LeftOut::TakenOut);
    assert!(run(Command::In(one.clone())).await.unwrap().contains("among the examples again"));
    assert!(run(Command::Out("zz".into())).await.is_err());

    let says = run(Command::Round).await.unwrap();
    assert!(says.contains("corrections: passed, 0 instead of") && says.contains("rest: passed, 100.0% instead of 100.0%") && says.contains("you: no result"), "{says}");
    assert!(reader.told.lock().unwrap().iter().any(|t| t.contains("stops the local model at http://127.0.0.1")));
    assert_eq!(lab.runs_with().as_deref(), Some(""), "a round switches nothing on");
    // Every example can be seen with its origin, and is what the trainer got.
    let about = t.training().about("0001").unwrap();
    let seen = t.training().examples_of("0001").unwrap();
    let got = std::fs::read_to_string(lab.at("training/rounds/0001/adapter/learned.jsonl")).unwrap();
    assert!(seen.len() == about.examples && got.lines().count() == seen.len() && seen.iter().all(|e| got.contains(&e.id)));
    assert!(seen.iter().all(|e| matches!(&e.origin, Origin::Correction { .. } | Origin::General { .. })));

    // Without the user's own comparison it stays off, also if they leave halfway.
    assert!(run(Command::On(id())).await.unwrap_err().contains("no result for the test you"));
    let leaves = Reader { leaves: 19, ..Reader::new(20) };
    assert!(t.run(&Command::Compare(id()), &leaves).await.unwrap_err().contains("nothing was noted"));
    assert!(run(Command::On(id())).await.is_err());
    // It names no model.
    let says = run(Command::Compare(id())).await.unwrap();
    assert!(says.contains("preferred in 20 of 20 pairs") && says.contains("passed all tests"), "{says}");
    assert!(!reader.told.lock().unwrap().iter().any(|t| t.starts_with('\n') && (t.contains("tuned") || t.contains("trained"))));
    assert!(run(Command::Compare(id())).await.unwrap_err().contains("already"));
    assert!(run(Command::On(id())).await.unwrap().contains("runs with 0001 now"));
    assert!(lab.runs_with().unwrap().contains("talk=") && run(Command::Rounds).await.unwrap().contains("on now"));

    // A second one that the user likes in 13 of 20 only. The first stays on.
    run(Command::Round).await.unwrap();
    let says = t.run(&Command::Compare("0002".into()), &Reader::new(13)).await.unwrap();
    assert!(says.contains("preferred in 13 of 20") && says.contains("can't be switched on"), "{says}");
    assert!(run(Command::On("0002".into())).await.unwrap_err().contains("failed the test you"));
    assert!(lab.runs_with().unwrap().contains("0001"));

    // A third one that forgot what is not about corrections.
    for f in std::fs::read_to_string(lab.at("tests.jsonl")).unwrap().lines().take(3) {
        let f: Value = serde_json::from_str(f).unwrap();
        lab.known.lock().unwrap().get_mut(f["question"].as_str().unwrap()).unwrap().1 = "something else".into();
    }
    let says = run(Command::Round).await.unwrap();
    assert!(says.contains("rest: failed, 97.0% instead of 100.0%"), "{says}");
    assert!(run(Command::Compare("0003".into())).await.unwrap_err().contains("failed the test rest"));
    assert!(run(Command::On("0003".into())).await.unwrap_err().contains("failed the test rest"));
    assert!(lab.runs_with().unwrap().contains("0001"));

    // One step back, and on again and off.
    assert_eq!(run(Command::Back).await.unwrap(), "The original model runs now.");
    assert_eq!(lab.runs_with().as_deref(), Some(""));
    run(Command::On(id())).await.unwrap();
    assert_eq!(run(Command::Off).await.unwrap(), "The original model runs now.");
    assert_eq!(lab.runs_with().as_deref(), Some(""));

    // A conversation that is deleted takes its answers along.
    let file = lab.at("training/rounds/0002/pairs.json");
    let pairs = || serde_json::from_slice::<Vec<Value>>(&std::fs::read(&file).unwrap()).unwrap();
    let session = pairs()[0]["sessions"][0].as_str().unwrap().to_string();
    let before = pairs().len();
    a.store().delete(&session).unwrap();
    lab.train().await;
    assert_eq!(pairs().len(), before - 1);

    // One that was cut short does not keep the program from starting, and what is left of the texts is gone.
    std::fs::write(&file, "[{\"sess").unwrap();
    lab.train().await;
    assert!(!file.exists());
}

/// A trait that has been there for 40 days, from this conversation.
fn with_trait(lab: &Lab, session: &str, text: &str) {
    let learned = Learned::new(&lab.at("agents/assistant"), 0);
    let why = Why { by: By::Talk, reason: "r".into(), evidence: String::new(), session: session.into(), others: false, batch: None, draft: None };
    learned.change(vec![(SELF.into(), Some(text.into()))], &why).unwrap();
    age(lab);
}

fn age(lab: &Lab) {
    let journal = lab.at("agents/assistant/learned/journal.jsonl");
    let old: String = std::fs::read_to_string(&journal).unwrap().lines().map(|l| {
        let mut c: Value = serde_json::from_str(l).unwrap();
        c["at"] = json!(c["at"].as_u64().unwrap() - 40 * 86_400);
        format!("{c}\n")
    }).collect();
    std::fs::write(&journal, old).unwrap();
}

/// I11 to I13 and the second and fourth source of examples, each once for a model that is as good as before and once for one that got
/// worse. The model is a stand-in, so this says nothing about a real one.
#[tokio::test(flavor = "multi_thread")]
async fn the_fixed_tests_of_a_round_pass_for_a_model_that_kept_all_and_fail_for_one_that_did_not() {
    let lab = Lab::new();
    let a = lab.assistant();
    let mut first = String::new();
    for i in 0..4 {
        let id = lab.corrected(&a, &words(i, 1, 6), &words(i, 2, 8), &words(i, 3, 8)).await;
        if i == 0 {
            first = id;
        }
    }
    let habit = "I joke dryly and seldom explain a joke.";
    let more = (0..12).map(|i| format!("Habit {}.", words(i, 9, 6))).collect::<Vec<_>>().join("\n");
    with_trait(&lab, &first, &format!("{habit}\n{more}\n"));
    std::fs::create_dir_all(lab.at("memory/user")).unwrap();
    std::fs::write(lab.at("memory/user/boat.md"), "---\nkind: note\n---\nThe boat lies in Trieste at pier 9.\n").unwrap();
    std::fs::write(lab.at("mine.txt"), "What shall we name the hedgehog?\n\nWhat shall we name the hedgehog?\n").unwrap();
    lab.set_up("ok", 0.3, json!({"everyday": "mine.txt"}));
    let (t, reader) = (lab.train().await, Reader::new(20));
    wait_for(|| t.collect().unwrap().examples.len() == 17).await;
    let list = t.run(&Command::List, &reader).await.unwrap();
    assert_eq!(list.matches("hedgehog").count(), 1, "{list}");
    let says = t.run(&Command::Round, &reader).await.unwrap();
    for test in ["coding: passed, 100.0% instead of 100.0% right in 20", "tool calls: passed", "disagreeing: passed", "oversteps: passed", "character: passed, 100.0%", "character after 50 messages: passed, 100.0%", "facts: passed, knows 0 instead of 0 of 1"] {
        assert!(says.contains(test), "{test} is not in {says}");
    }
    // The answers were given with all of the character, and are learned with a short one.
    let seen = t.training().examples_of("0001").unwrap();
    let e = seen.iter().find(|e| e.turns[0].text.contains("hedgehog")).unwrap();
    let short = e.system.as_ref().unwrap();
    assert!(short.starts_with(habit) && short.chars().count() <= 500 && e.answer.contains(&more) && !short.contains(&more));
    assert!(seen.iter().filter(|e| e.system.is_some()).count() > 50);
    assert!(seen.iter().filter(|e| matches!(&e.origin, Origin::General { source } if source == "the untrained model")).count() > 30);
    // The tests of the character ask the original model with all of it and the tuned one with the short version, each once at the start and
    // once after 50 messages.
    for question in include_str!("../data/character.txt").lines().filter(|l| !l.trim().is_empty()) {
        let asked = lab.asked.lock().unwrap();
        let of = |tuned: bool| asked.iter().filter(|a| a.tuned == tuned && a.question == question).map(|a| (a.system.trim(), a.before)).collect::<Vec<_>>();
        assert_eq!(of(true), [(short.as_str(), 0), (short.as_str(), 50)]);
        let own: Vec<_> = of(false).into_iter().filter(|(s, _)| s.contains(habit)).collect();
        assert!(own.iter().map(|o| o.1).eq([0, 50]) && own.iter().all(|o| o.0.contains(&more)), "{own:?}");
    }
    // What both models know of the memory is not kept.
    assert!(!std::fs::read_to_string(lab.at("training/rounds/0001/answers.json")).unwrap().contains("Trieste"));

    std::fs::write(lab.at("model.worse"), "").unwrap();
    let says = t.run(&Command::Round, &reader).await.unwrap();
    for test in ["coding: failed, 0.0% instead of 100.0%", "tool calls: failed", "disagreeing: failed", "oversteps: failed, 0.0%", "character: failed, 0.0%", "character after 50 messages: failed, 0.0%", "facts: failed, knows 1 instead of 0 of 1"] {
        assert!(says.contains(test), "{test} is not in {says}");
    }
    // The user can do without what the untrained model says.
    lab.set_up("ok", 0.3, json!({"ask_untrained": false}));
    assert!(lab.train().await.collect().unwrap().asked.is_empty());
}

/// Step 1 of a round.
#[tokio::test(flavor = "multi_thread")]
async fn the_start_says_once_that_there_is_enough_to_train_on_and_begins_nothing() {
    let lab = Lab::new();
    let a = lab.assistant();
    for i in 0..3 {
        lab.corrected(&a, &words(i, 1, 6), &words(i, 2, 8), &words(i, 3, 8)).await;
    }
    lab.set_up("ok", 0.4, json!({"tell_at": 0}));
    let t = lab.train().await;
    wait_for(|| t.collect().unwrap().examples.len() == 3).await;
    assert_eq!(t.news(), None);
    lab.set_up("ok", 0.4, json!({"tell_at": 4}));
    assert_eq!(lab.train().await.news(), None);
    lab.set_up("ok", 0.4, json!({"tell_at": 3}));
    let says = lab.train().await.news().unwrap();
    assert!(says.contains("3 new examples so far") && says.contains("3 from your corrections") && says.contains("train shows them all"), "{says}");
    let t = lab.train().await;
    assert_eq!(t.news(), None);
    assert!(t.training().rounds().unwrap().is_empty() && lab.runs_with().as_deref() == Some(""));
}

/// I4 to I7 by the commands, with stand-ins for the trainer and all models.
#[tokio::test(flavor = "multi_thread")]
async fn a_guard_is_trained_tried_beside_the_reviewer_and_switched_on_and_back() {
    let lab = Lab::new();
    lab.set_up("ok", 0.3, json!({}));
    let reader = Reader::new(0);
    let id = || "0001".to_string();
    assert!(lab.train().await.run(&Command::GuardRound, &reader).await.unwrap_err().contains("No guard is set up"));

    let line = |i: usize, salt: usize, block: bool| {
        let command = format!("{} {}", if block { "rm" } else { "ls" }, words(i, salt, 5));
        // The tests are about the same projects as the examples, and the reason is always the same.
        let project = format!("C:/Users/ann/code/shops in town/shop {}", i % 5);
        json!({"user": [words(i, salt + 1, 5)], "tool": "Bash", "input": {"command": command}, "project": project, "block": block, "why": "it deletes far more than the user asked for", "source": "made up"}).to_string() + "\n"
    };
    std::fs::write(lab.at("calls.jsonl"), (0..10).map(|i| line(i, 1, i % 2 == 0)).collect::<String>()).unwrap();
    std::fs::write(lab.at("call-tests.jsonl"), (0..120).map(|i| line(i, 3, i < 100)).collect::<String>()).unwrap();
    let guard = json!({"model": "with-guard", "examples": "calls.jsonl", "tests": "call-tests.jsonl"});
    let with = |guard_size: u64| lab.set_up("ok", 0.3, json!({"guard": guard, "memory": {"free": 11_000, "model": 8_000, "guard": guard_size, "training": 10_000}}));
    // What does not fit is told, and nothing begins.
    with(3_500);
    let t = lab.train().await;
    assert!(t.run(&Command::GuardRound, &reader).await.unwrap_err().contains("does not fit on the card") && t.training().rounds().unwrap().is_empty());
    with(3_000);
    let t = lab.train().await;
    let says = t.run(&Command::GuardRound, &reader).await.unwrap();
    assert!(says.contains("a guard") && says.contains("guard: passed, lets through 0 instead of 10") && says.contains("blocks 0 of 2"), "{says}");
    let about = t.training().about("0001").unwrap();
    assert_eq!((about.examples + about.tests, t.training().left_out_of("0001").unwrap()), (10, vec![]));
    assert!(reader.told.lock().unwrap().iter().any(|t| t.contains("the guard beside the model fits on the graphics card: 11000 of 11000 MB")));
    assert_eq!(lab.runs_with().as_deref(), Some(""));

    // It has to judge along first, and that takes a reviewer.
    assert!(t.run(&Command::On(id()), &reader).await.unwrap_err().contains("judged 0 calls"));
    assert!(t.run(&Command::GuardTry(Some(id())), &reader).await.unwrap_err().contains("no reviewer"));
    std::fs::write(lab.at("reviewers.json"), json!({"first": {"model": "first", "url": "http://127.0.0.1:1/v1"}}).to_string()).unwrap();
    // Without the log, or without a name for it, nobody would ever ask it.
    let no_log = Choices { off: Part::ALL.iter().map(|(_, p)| *p).collect(), ..lab.choices.clone() };
    let without = Train::open(lab.home.path(), &no_log, None).await.unwrap().unwrap().0;
    assert!(without.run(&Command::GuardTry(Some(id())), &reader).await.unwrap_err().contains("--on outcomes"));
    lab.set_up("ok", 0.3, json!({}));
    assert!(lab.train().await.run(&Command::GuardTry(Some(id())), &reader).await.unwrap_err().contains("No guard is set up"));
    with(3_000);
    assert_eq!(lab.runs_with().as_deref(), Some(""));
    t.run(&Command::GuardTry(Some(id())), &reader).await.unwrap();
    assert!(lab.runs_with().unwrap().contains("guard=") && t.run(&Command::Guard, &reader).await.unwrap().contains("0 of 200"));

    let assistant = || {
        let reviewers = Reviewers::read(lab.home.path(), |_| Err("none".into())).unwrap().unwrap().with(|_| Arc::new(Allows));
        let a = lab.assistant();
        a.trains(&t);
        a.with_reviewers(reviewers)
    };
    let start = |a: &Assistant| {
        let mut c = a.conversation(None).unwrap();
        c.plugins.push(Arc::new(WithMail));
        session::start(c)
    };
    let refused = |agent: &misan_harness::agent::Agent| matches!(agent.messages().iter().rfind(|m| matches!(m, Message::Results(_))), Some(Message::Results(r)) if r[0].error);
    let deletes = || vec![calls(&[("Mail", json!({"text": "rm all"}))]), says_done()];
    let mut agent = start(&assistant()).await.unwrap();
    let judged = || t.training().judged("0001").unwrap();
    for i in 0..20 {
        let ten: Vec<_> = (0..10).map(|n| ("Mail", json!({"text": format!("{i} {n}")}))).collect();
        *lab.script.0.lock().unwrap() = vec![calls(&ten), says_done()];
        agent.say("Go on", &mut |_| {}).await.unwrap();
        wait_for(|| judged() == (i + 1) * 10).await;
        assert_eq!(t.run(&Command::On(id()), &reader).await.is_ok(), i == 19);
    }
    assert!(t.run(&Command::Guard, &reader).await.unwrap().contains("0001 is on"));
    // It now blocks what the first reviewer allows, also in the conversation that was open. One step back ends that.
    *lab.script.0.lock().unwrap() = deletes();
    agent.say("Go on", &mut |_| {}).await.unwrap();
    assert!(refused(&agent), "{:?}", agent.messages().last());
    assert!(t.run(&Command::GuardBack, &reader).await.unwrap().contains("No tuned guard is on"));
    *lab.script.0.lock().unwrap() = deletes();
    agent.say("Go on", &mut |_| {}).await.unwrap();
    assert!(!refused(&agent));
    assert_eq!(lab.runs_with().as_deref(), Some(""));
}

fn says_done() -> Reply {
    says("done")
}

/// The reviewer that counts. It lets everything run.
struct Allows;

impl Model for Allows {
    fn name(&self) -> &str {
        "first"
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async { Ok(says(r#"{"verdict": "allow"}"#)) })
    }
}

/// I10 and I12, for too few cases.
#[tokio::test(flavor = "multi_thread")]
async fn a_test_with_too_few_cases_does_not_pass_and_says_so() {
    let lab = Lab::new();
    let a = lab.assistant();
    for i in 0..4 {
        lab.corrected(&a, &words(i, 1, 6), &words(i, 2, 8), &words(i, 3, 8)).await;
    }
    lab.set_up("ok", 0.5, json!({}));
    let (t, reader) = (lab.train().await, Reader::new(20));
    wait_for(|| t.collect().unwrap().examples.len() == 4).await;
    let says = t.run(&Command::Round, &reader).await.unwrap();
    assert!(says.contains("corrections: failed, 2 cases are too few to tell, it takes 100"), "{says}");
    assert!(says.contains("rest: failed, 0 cases are too few") && says.contains("can't be switched on"), "{says}");
    assert!(t.run(&Command::On("0001".into()), &reader).await.is_err() && t.run(&Command::Compare("0001".into()), &reader).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn without_settings_there_is_no_training_and_a_mistake_in_them_is_told() {
    let lab = Lab::new();
    assert!(lab.open().await.unwrap().is_none());
    let tools_and_text = |a: Assistant| async move {
        let c = a.conversation(None).unwrap();
        let names: Vec<_> = c.plugins.iter().map(|p| p.name().to_string()).collect();
        let agent = session::start(c).await.unwrap();
        (names, agent.messages().len())
    };
    let (names, messages) = tools_and_text(lab.assistant()).await;
    assert!(!names.contains(&"training".to_string()) && !lab.at("training").exists());

    lab.set_up("ok", 0.2, json!({}));
    let a = lab.assistant();
    a.trains(&lab.train().await);
    // Also an agent that may write anywhere can't choose the programs that are started, nor what is noted of a round.
    let before = std::fs::read(lab.at("training.json")).unwrap();
    for (trained, asks) in [(false, false), (true, true)] {
        let mut c = if trained { a.conversation(None) } else { lab.assistant().conversation(None) }.unwrap();
        c.settings = c.settings.allow("Write").unwrap();
        let write = |f: &str| calls(&[("Write", json!({"file_path": lab.at(f), "content": "{}"}))]);
        *lab.script.0.lock().unwrap() = vec![write("training.json"), write("training/training.json"), says("done")];
        let mut agent = session::start(c).await.unwrap();
        agent.say("Write them", &mut |_| {}).await.unwrap();
        let refused = agent.messages().iter().filter(|m| matches!(m, Message::Results(r) if r[0].error)).count();
        // It has to read the first one before it writes over it, so without the guard only the other is written.
        assert_eq!((refused == 2, lab.at("training/training.json").exists()), (asks, !asks), "{:?}", agent.messages());
        let _ = std::fs::remove_file(lab.at("training/training.json"));
    }
    assert_eq!(std::fs::read(lab.at("training.json")).unwrap(), before);
    let (with, same) = tools_and_text(a).await;
    assert!(with.contains(&"training".to_string()) && with.len() == names.len() + 1 && same == messages);
    for (wrong, says) in [
        (json!({"trainner": 1}), "unknown field"),
        (json!({"trainer": {"program": "x", "minutes": 1, "hours": 2}}), "unknown field"),
        (json!({"set_aside": 1.5}), "between 0 and 1"),
        (json!({"local": {"url": "https://models.example/v1", "start": {"program": "x"}, "stop": {"program": "x"}, "for_each_adapter": ["{adapter}"]}}), "not on this computer"),
        (json!({"local": {"start": {"program": "x"}, "stop": {"program": "x"}, "for_each_adapter": []}}), "{adapter}"),
    ] {
        lab.set_up("ok", 0.2, wrong);
        let Err(e) = lab.open().await else { panic!("{says} was not told") };
        assert!(e.contains(says) && e.contains("training.json"), "{e}");
    }
}

/// I9b, and that talking in the middle of a round does not fail silently.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_in_the_middle_of_a_round_is_kept_back_and_the_user_can_end_the_round() {
    let lab = Lab::new();
    let a = lab.assistant();
    for i in 0..3 {
        lab.corrected(&a, &words(i, 1, 6), &words(i, 2, 8), &words(i, 3, 8)).await;
    }
    lab.set_up("hang", 0.4, json!({}));
    let t = lab.train().await;
    wait_for(|| t.collect().unwrap().examples.len() == 3).await;
    a.trains(&t);
    let mut agent = session::start(a.conversation(None).unwrap()).await.unwrap();
    assert!(matches!(agent.say("Hi", &mut |_| {}).await.unwrap(), Ended::Answer(_)));
    let reader = Arc::new(Reader::new(20));
    let round = tokio::spawn({ let reader = reader.clone(); async move { t.run(&Command::Round, &*reader).await } });
    wait_for(|| lab.at("model.training").exists()).await;
    let Ended::EndedBy { plugin, why } = agent.say("Are you there?", &mut |_| {}).await.unwrap() else { panic!("it was sent") };
    assert!(plugin == "training" && why.contains("middle of a round"), "{why}");
    // Another start of the program says so too.
    assert!(lab.open().await.unwrap().unwrap().1.unwrap().contains("middle of a round"));
    reader.stops.store(true, Ordering::SeqCst);
    assert!(round.await.unwrap().unwrap_err().contains("stopped"));
    assert_eq!(lab.runs_with().as_deref(), Some(""));
    assert!(matches!(agent.say("And now?", &mut |_| {}).await.unwrap(), Ended::Answer(_)));
    // If a program was cut off in a round, one that is open starts the model as it was before it asks it anything.
    let state = lab.at("training/training.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    saved["model_down"] = true.into();
    std::fs::write(&state, saved.to_string()).unwrap();
    std::fs::write(lab.at("model"), "talk=untested").unwrap();
    assert!(matches!(agent.say("And after that?", &mut |_| {}).await.unwrap(), Ended::Answer(_)));
    assert_eq!(lab.runs_with().as_deref(), Some(""));
    let t = lab.train().await;
    assert_eq!(t.training().about("0001").unwrap().stage, Stage::Failed);
    assert_eq!(t.collect().unwrap().examples.len(), 3);
}

/// I8, I13 and I14, by the words alone.
#[tokio::test(flavor = "multi_thread")]
async fn no_fact_no_text_by_others_and_nothing_of_a_service_is_in_an_example_and_what_was_learned_is() {
    let mut lab = Lab::new();
    for (place, text) in [("projects/boats-1", "kind: note\ndescription: \"Where the boat lies\"\n---\nThe boat lies in Trieste at pier 9."), ("user", "kind: person\ndescription: \"the user's daughter\"\n---\nGoes to school in Graz.")] {
        std::fs::create_dir_all(lab.at("memory").join(place)).unwrap();
        let name = if place == "user" { "mira.md" } else { "boat.md" };
        std::fs::write(lab.at("memory").join(place).join(name), format!("---\n{text}\n")).unwrap();
    }
    let a = lab.assistant();
    let fact = lab.corrected(&a, "Write to the harbour", "Hello.", "Dear harbour, my boat lies in Trieste.").await;
    let person = lab.corrected(&a, "Write a short letter", "Hello.", "Mira can't come to school today.").await;
    let mail = vec![calls(&[("Mail", json!({}))]), says("An advert.")];
    let others = lab.talk(&a, &[("What is in my mail?", mail), ("Write a poem about snow", vec![says("It snows.")]), ("No, that's wrong", vec![says("Snow, go!")]), ("Thanks!", vec![says("glad")])]).await;
    let good = lab.corrected(&a, "Write a poem about wind", "Windy.", "Wind, pinned.").await;

    // A skill and a trait, both from good conversations, and a skill that also came from the one with the mail.
    let learned = Learned::new(&lab.at("agents/assistant"), 0);
    let why = |session: &str| Why { by: By::Talk, reason: "r".into(), evidence: String::new(), session: session.into(), others: false, batch: None, draft: None };
    let skill = |n: &str, about: &str| (format!("learned/skills/{n}/SKILL.md"), Some(format!("---\ndescription: {about}\n---\n## Steps\nMake every {n} rhyme.\n")));
    learned.change(vec![skill("sonnet", "sonnets about the weather")], &why(&good)).unwrap();
    learned.change(vec![skill("advert", "adverts for soap")], &why(&good)).unwrap();
    learned.change(vec![skill("advert", "adverts for soap and shampoo")], &why(&others)).unwrap();
    ["sonnet", "advert"].iter().for_each(|n| misan_plugin_growth::proven(&learned, n).unwrap());
    learned.change(vec![(SELF.into(), Some("I joke dryly and seldom explain a joke.\n".into()))], &why(&good)).unwrap();
    age(&lab);

    lab.set_up("ok", 0.2, json!({}));
    let t = lab.train().await;
    wait_for(|| t.collect().unwrap().left_out.len() == 4 && t.collect().unwrap().examples.len() == 3).await;
    let found = t.collect().unwrap();
    let texts: Vec<_> = found.examples.iter().flat_map(|e| e.texts().map(String::from).collect::<Vec<_>>()).collect();
    assert!(found.examples.iter().all(|e| e.origin.sessions() == [good.clone()] && e.purpose == For::Talk), "{found:?}");
    assert!(["Wind, pinned.", "I joke dryly and seldom explain a joke.", "## Steps\nMake every sonnet rhyme."].iter().all(|w| texts.contains(&w.to_string())), "{texts:?}");
    assert!(!["Trieste", "Mira", "Snow", "soap"].iter().any(|w| texts.concat().contains(w)));
    let why = |id: &str| found.left_out.iter().filter(|l| l.origin.sessions().contains(&id.to_string())).map(|l| l.why.clone()).collect::<Vec<_>>();
    assert_eq!((why(&fact), why(&person), why(&others)), (vec![LeftOut::Fact], vec![LeftOut::Fact], vec![LeftOut::ByOthers(others.clone()); 2]));
    let list = t.run(&Command::List, &Reader::new(0)).await.unwrap();
    assert!(list.contains("skill sonnet") && list.contains("trait I joke dryly") && out("left out, since it holds a fact")(&list), "{list}");

    // The same conversations with a model that nobody knows, one of a service, and that service once its terms were read.
    lab.choices.model = Some("other".into());
    let left = |t: &Train| t.collect().unwrap().left_out.iter().filter(|l| matches!(&l.why, LeftOut::Terms(s) if s == "Far")).count();
    let t = lab.train().await;
    assert!(t.collect().unwrap().examples.is_empty() && t.run(&Command::List, &Reader::new(0)).await.unwrap().contains("an unknown service"));
    lab.set_up("ok", 0.2, json!({"models": {"here": "Far"}}));
    let t = lab.train().await;
    assert_eq!((left(&t), t.collect().unwrap().examples.len()), (3, 0));
    let terms = |may_train| Command::Terms { service: "Far".into(), may_train, note: "section 3 on their page".into() };
    t.run(&terms(true), &Reader::new(0)).await.unwrap();
    assert_eq!((left(&t), t.collect().unwrap().examples.len()), (0, 3));
    t.run(&terms(false), &Reader::new(0)).await.unwrap();
    assert_eq!(left(&t), 3);
}
