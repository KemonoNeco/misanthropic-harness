//! N48: how many tokens each role took, and how often each tool ran and failed.
mod common;
use common::*;
use misan_harness::agent::{Compacting, Summaries};
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_harness::record::{CountsAs, Recorder, Summary, Tokens};
use misan_harness::retry::Retries;
use misan_harness::review::{ModelReviewer, Review};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Adds up what each request took, by who asked.
type Book = Arc<Mutex<Vec<(&'static str, Usage)>>>;

fn took(book: &Book, role: &'static str, n: u64, r: Result<Reply, ModelError>) -> Result<Reply, ModelError> {
    let usage = Usage { input: 100 + n, cached: n.is_multiple_of(2).then_some(40 + n), output: 10 + n };
    let r = r?;
    book.lock().unwrap().push((role, usage));
    Ok(Reply { usage, ..r })
}

/// 2.11.
#[tokio::test]
async fn the_counts_are_right() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    std::fs::create_dir(at("p")).unwrap();
    std::fs::write(at("p").join("a.txt"), "words").unwrap();
    let book = Book::default();
    let read = |f: &str| ("Read", json!({"file_path": f}));
    let bash = |c: &str| ("Bash", json!({"command": c}));
    let config = |main_is: &'static str, script: Vec<Result<Reply, ModelError>>| {
        let user = Arc::new(Script::default());
        // One question comes back from the reviewer.
        user.will(Answer::No);
        let (script, of_main, of_sub) = (Mutex::new(script), book.clone(), book.clone());
        let main = Does::new(move |r, n| match r.messages.iter().any(|m| matches!(m, Message::User(t) | Message::Note(t) if t.contains("count the words"))) {
            true if matches!(r.messages.last(), Some(Message::Results(_))) => took(&of_sub, "sub-agents", 500 + n as u64, says("one word")),
            true => took(&of_sub, "sub-agents", 500 + n as u64, calls(&[read("a.txt"), read("gone.txt")])),
            false => took(&of_main, main_is, n as u64, script.lock().unwrap().remove(0)),
        });
        let of = book.clone();
        let judge = Does::new(move |r, n| {
            let call = last_of(r);
            let call = call.rsplit("The call to decide on").next().unwrap();
            let v = if call.contains("rm ") { r#"{"verdict": "block", "reason": "no"}"# } else { r#"{"verdict": "allow", "reason": "fine"}"# };
            took(&of, "reviewer", 1000 + n as u64, says(v))
        });
        let of = book.clone();
        let sums = Does::new(move |_, n| took(&of, "summaries", 2000 + n as u64, says("what was said")));
        let mut c = Config::new(main, Settings::new(&at("p")).unwrap(), user);
        c.review = Some(Review::By(judge));
        c.summaries = Some(Summaries { model: sums, fall_back: false });
        c.record = Recorder::to(&at("log")).unwrap();
        if main_is != "talk" {
            c.counts_as = CountsAs::Named(main_is.into());
        }
        c.store = Some(Store::in_database(&at("sessions"), misan_database::testing::place(&at("sessions"))).unwrap());
        c.options.retries = Retries { waits: vec![Duration::ZERO], in_turn: 1 };
        c
    };
    let gone = Err(ModelError::new(ErrorKind::Connection, "gone"));
    let first = vec![
        calls(&[read("a.txt"), read("gone.txt"), bash("echo 1 && true"), bash("exit 3"), bash("rm a.txt"), ("NoSuchTool", json!({}))]),
        gone,
        calls(&[("Agent", json!({"description": "count", "prompt": "count the words", "run_in_background": false}))]),
        says("done"),
    ];
    let mut a = session::start(config("talk", first)).await.unwrap();
    a.say("do the work", &mut |_| {}).await.unwrap();
    assert!(matches!(a.compact("").await, Compacting::Done));
    drop(a);
    // The session goes on in another run of the program, with a record of its own.
    let mut c = config("talk", vec![calls(&[read("a.txt")]), says("done")]);
    c.resume = Some(c.store.as_ref().unwrap().list(&Which::default()).unwrap()[0].id.clone());
    let mut a = session::start(c).await.unwrap();
    a.say("go on", &mut |_| {}).await.unwrap();
    drop(a);
    // Another session of the same program, which works as something else. What it starts counts as everywhere.
    let count = ("Agent", json!({"description": "count", "prompt": "count the words", "run_in_background": false}));
    let mut a = session::start(config("planner", vec![calls(&[bash("rm a.txt")]), calls(&[count]), says("done")])).await.unwrap();
    a.say("plan the work", &mut |_| {}).await.unwrap();
    assert!(matches!(a.compact("").await, Compacting::Done));
    let used = a.used().by_role();
    assert!(used.contains_key("planner") && !used.contains_key("talk"), "{used:?}");
    drop(a);
    // And one in which no model answers. What it says is written down, but nobody was asked.
    let mut c = config("talk", vec![]);
    (c.model, c.counts_as) = (Does::new(|_, _| says("what was said before")), CountsAs::Judge("judge".into()));
    let mut a = session::start(c).await.unwrap();
    a.say("say it again", &mut |_| {}).await.unwrap();
    assert!(a.used().by_role().is_empty());
    drop(a);
    // Without a name, nothing is lost.
    let mut c = config("talk", vec![says("done")]);
    c.counts_as = CountsAs::Named("".into());
    let mut a = session::start(c).await.unwrap();
    a.say("one more", &mut |_| {}).await.unwrap();
    assert!(a.used().by_role().contains_key("talk"));
    drop(a);

    let sum = Summary::read(&at("log")).unwrap();
    let book = book.lock().unwrap().clone();
    let mut want = std::collections::BTreeMap::<String, Tokens>::new();
    for (role, u) in &book {
        let t = want.entry(role.to_string()).or_default();
        t.replies += 1;
        (t.input, t.cached, t.output) = (t.input + u.input, t.cached + u.cached.unwrap_or(0), t.output + u.output);
    }
    assert_eq!(want.keys().collect::<Vec<_>>(), ["planner", "reviewer", "sub-agents", "summaries", "talk"], "the script did not go as it should");
    assert_eq!(sum.roles, want);
    let all = |f: fn(&Tokens) -> u64| sum.roles.values().map(f).sum::<u64>();
    assert_eq!((all(|t| t.input), all(|t| t.cached), all(|t| t.output)), (sum.input_tokens, sum.cached_tokens, sum.output_tokens));
    assert_eq!(sum.input_tokens, book.iter().map(|(_, u)| u.input).sum::<u64>());
    // How often each ran, failed, and was not run.
    let tools: Vec<_> = sum.tools.iter().map(|(n, t)| (n.as_str(), t.time.count, t.errors, t.not_run)).collect();
    assert_eq!(tools, [("Agent", 2, 0, 0), ("Bash", 2, 1, 2), ("NoSuchTool", 0, 0, 1), ("Read", 7, 3, 0)]);
    assert_eq!(sum.model_errors, 1);
    let text = sum.to_string();
    let talk = &sum.roles["talk"];
    for line in [
        format!("\n  talk: {} in, {} of them from the cache, {} out", talk.input, talk.cached, talk.output),
        format!("\n  all: {} in, {} of them from the cache, {} out", sum.input_tokens, sum.cached_tokens, sum.output_tokens),
        "\n  Bash: 2 calls, 1 failed, 2 not run".into(),
        "\n  Agent: 2 calls\n".into(),
    ] {
        assert!(text.contains(&line), "{line:?}: {text}");
    }
}

/// Nobody may take them for nothing.
#[test]
fn replies_without_a_count_are_told() {
    let dir = tempfile::tempdir().unwrap();
    let line = |n: u64| format!("{{\"at\":1,\"kind\":\"reply\",\"model\":\"m\",\"text\":\"\",\"calls\":0,\"stop\":\"Done\",\"refused\":false,\"input\":{n},\"cached\":null,\"output\":{n},\"first_ms\":null,\"took_ms\":3.0}}\n");
    std::fs::write(dir.path().join("a.jsonl"), line(0) + &line(0) + &line(7)).unwrap();
    let sum = Summary::read(dir.path()).unwrap();
    assert_eq!((sum.roles["talk"].input, sum.roles["talk"].uncounted), (7, 2));
    assert!(sum.to_string().contains("talk: 7 in, 7 out, and 2 replies whose service did not count"), "{sum}");
}

/// Such a model is not asked by the session, but by what the program made of it.
#[tokio::test]
async fn a_reviewer_with_a_model_of_its_own_counts_too() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    std::fs::create_dir(at("p")).unwrap();
    let book = Book::default();
    let (of, first) = (book.clone(), Mutex::new(true));
    let main = Does::new(move |_, n| match std::mem::take(&mut *first.lock().unwrap()) {
        true => took(&of, "talk", n as u64, calls(&[("Bash", json!({"command": "echo 1"})), ("Bash", json!({"command": "echo 2"}))])),
        false => took(&of, "talk", n as u64, says("done")),
    });
    let (of, fails) = (book.clone(), Mutex::new(false));
    let judge = Does::new(move |_, n| match std::mem::replace(&mut *fails.lock().unwrap(), true) {
        false => took(&of, "reviewer", 1000 + n as u64, says(r#"{"verdict": "allow", "reason": "fine"}"#)),
        true => Err(ModelError::new(ErrorKind::Rejected, "gone")),
    });
    let mut c = Config::new(main, Settings::new(&at("p")).unwrap(), Arc::new(Script::default()));
    c.reviewer = Some(Arc::new(ModelReviewer::new(judge)));
    c.record = Recorder::to(&at("log")).unwrap();
    session::start(c).await.unwrap().say("do it", &mut |_| {}).await.unwrap();
    let (sum, book) = (Summary::read(&at("log")).unwrap(), book.lock().unwrap().clone());
    let inputs = |role: &str| book.iter().filter(|(r, _)| *r == role).map(|(_, u)| u.input).sum::<u64>();
    assert_eq!(sum.roles.iter().map(|(r, t)| (r.as_str(), t.input)).collect::<Vec<_>>(), [("reviewer", inputs("reviewer")), ("talk", inputs("talk"))]);
    assert_eq!((sum.roles["reviewer"].replies, sum.model_errors), (1, 1));
}

/// Never answers. Tells that it was asked.
struct Slow(tokio::sync::Notify);

impl Model for Slow {
    fn name(&self) -> &str {
        "slow"
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> futures::future::BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async {
            self.0.notify_one();
            std::future::pending().await
        })
    }
}

/// They went out, so they took tokens that nobody knows.
#[tokio::test]
async fn requests_that_were_stopped_count_as_failed_once() {
    let slow = || Arc::new(Slow(tokio::sync::Notify::new()));
    let run = |main: Arc<dyn Model>, judge: Option<Arc<dyn Model>>, of_session: bool| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("p")).unwrap();
        let user = Arc::new(Script::default());
        user.will(Answer::No);
        let mut c = Config::new(main, Settings::new(&dir.path().join("p")).unwrap(), user);
        c.record = Recorder::to(&dir.path().join("log")).unwrap();
        c.options.retries = Retries { waits: vec![Duration::ZERO], in_turn: 1 };
        match judge {
            Some(j) if of_session => c.review = Some(Review::By(j)),
            Some(j) => c.reviewer = Some(Arc::new(ModelReviewer::new(j).limit(Duration::from_millis(100)))),
            None => {}
        }
        (dir, c)
    };
    let failed = |dir: &tempfile::TempDir| {
        let sum = Summary::read(&dir.path().join("log")).unwrap();
        (sum.model_errors, sum.to_string())
    };
    // The user stops the talk.
    let model = slow();
    let (dir, c) = run(model.clone(), None, false);
    let mut a = session::start(c).await.unwrap();
    let mut deaf = |_: &str| {};
    tokio::select! {
        _ = a.say("hi", &mut deaf) => panic!("it never ends"),
        _ = model.0.notified() => {}
    }
    drop(a);
    let (n, text) = failed(&dir);
    assert!(n == 1 && text.contains("Requests that failed: 1, with those that were stopped"), "{text}");
    // A reviewer that is too slow, and one of the session that the user does not wait for.
    let asks = || {
        let first = Mutex::new(true);
        Does::new(move |_, _| match std::mem::take(&mut *first.lock().unwrap()) {
            true => calls(&[("Bash", json!({"command": "echo 1"}))]),
            false => says("done"),
        })
    };
    let (dir, c) = run(asks(), Some(slow()), false);
    session::start(c).await.unwrap().say("do it", &mut |_| {}).await.unwrap();
    assert_eq!(failed(&dir).0, 1, "{}", failed(&dir).1);
    let judge = slow();
    let (dir, c) = run(asks(), Some(judge.clone()), true);
    let mut a = session::start(c).await.unwrap();
    tokio::select! {
        _ = a.say("do it", &mut deaf) => panic!("it never ends"),
        _ = judge.0.notified() => {}
    }
    drop(a);
    assert_eq!(failed(&dir).0, 1, "{}", failed(&dir).1);
}

/// The call itself only started it, so it gave no error.
#[tokio::test]
async fn what_fails_in_the_background_counts_as_a_failure_of_its_tool() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    std::fs::create_dir(at("p")).unwrap();
    let bash = |c: &str, more: serde_json::Value| {
        let mut input = json!({"command": c});
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        ("Bash", input)
    };
    let first = Mutex::new(vec![
        calls(&[
            bash("exit 3", json!({"run_in_background": true})),
            bash("exit 0", json!({"run_in_background": true})),
            bash("sleep 1; exit 4", json!({"timeout": 100})),
            bash("exit 5", json!({})),
            ("Monitor", json!({"command": "exit 6", "description": "x"})),
            ("Agent", json!({"description": "x", "prompt": "fail now", "run_in_background": true})),
            ("Workflow", json!({"script": "export const meta = {name: 'w', description: 'x'}\nthrow new Error('no')"})),
        ]),
        calls(&[("Skill", json!({"skill": "workflow-authoring"}))]),
    ]);
    let of_agent = |m: &Message| matches!(m, Message::User(t) | Message::Note(t) if t.contains("fail now"));
    let main = Does::new(move |r, _| match r.messages.iter().any(of_agent) {
        true => Err(ModelError::new(ErrorKind::Rejected, "gone")),
        false => first.lock().unwrap().pop().unwrap_or_else(|| says("done")),
    });
    let mut settings = Settings::new(&at("p")).unwrap();
    for tool in ["Bash", "Monitor", "Agent", "Workflow"] {
        settings = settings.allow(tool).unwrap();
    }
    let user = Arc::new(Script::default());
    user.will(Answer::Yes);
    let mut c = Config::new(main, settings, user);
    c.hold_back.clear();
    c.record = Recorder::to(&at("log")).unwrap();
    let mut a = session::start(c).await.unwrap();
    a.say("a workflow, please", &mut |_| {}).await.unwrap();
    let count = || {
        let sum = Summary::read(&at("log")).unwrap();
        sum.tools.iter().map(|(n, t)| (n.clone(), t.time.count, t.errors, t.not_run)).collect::<Vec<_>>()
    };
    let want = [("Agent", 1, 1, 0), ("Bash", 4, 3, 0), ("Monitor", 1, 1, 0), ("Skill", 1, 0, 0), ("Workflow", 1, 1, 0)];
    let want = want.map(|(n, a, b, c)| (n.to_string(), a, b, c));
    let since = std::time::Instant::now();
    while count() != want && since.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(count(), want);
    // What is stopped at the end of the session did not fail.
    drop(a);
    assert_eq!(count(), want);
    assert_eq!(Summary::read(&at("log")).unwrap().unreadable, 0);
}
