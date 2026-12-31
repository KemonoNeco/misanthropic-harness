//! How many tokens a session took, as a plugin sees it while the session runs.
mod common;
use common::*;
use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Compacting, Summaries};
use misan_harness::guard::Reviewer;
use misan_harness::local::{LocalOnly, Reach};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::*;
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::record::{Recorder, Summary};
use misan_harness::retry::Retries;
use misan_harness::review::{ModelReviewer, Review};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::used::Used;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Offered = (Used, Arc<dyn Model>);

/// Keeps what the session offers to a plugin.
#[derive(Clone, Default)]
struct Meter(Arc<Mutex<Option<Offered>>>);

impl Plugin for Meter {
    fn name(&self) -> &str {
        "meter"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        *self.0.lock().unwrap() = Some((to.used(), to.judge()));
        Ok(())
    }
}

impl Meter {
    fn used(&self) -> Used {
        self.0.lock().unwrap().as_ref().unwrap().0.clone()
    }
    async fn judge(&self) {
        let judge = self.0.lock().unwrap().as_ref().unwrap().1.clone();
        let hi = [Message::User("is it done?".into())];
        judge.reply(Request { system: "", tools: &[], messages: &hi, max_output: None }, &mut |_| {}).await.unwrap();
    }
}

/// Adds up what each request took, by who asked.
type Book = Arc<Mutex<BTreeMap<String, u64>>>;

fn took(book: &Book, role: &str, n: u64, r: Result<Reply, ModelError>) -> Result<Reply, ModelError> {
    let r = r?;
    let usage = Usage { input: 1000 + n, cached: Some(400), output: 10 + n };
    *book.lock().unwrap().entry(role.into()).or_default() += usage.input + usage.output;
    Ok(Reply { usage, ..r })
}

struct S {
    dir: tempfile::TempDir,
    meter: Meter,
    agent: Agent,
}

async fn start(model: Arc<dyn Model>, change: impl FnOnce(&mut Config)) -> S {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    let mut c = Config::new(model, Settings::new(&dir.path().join("p")).unwrap(), Arc::new(Script::default()));
    let meter = Meter::default();
    c.skills.clear();
    c.options = no_retries();
    c.plugins.push(Arc::new(meter.clone()));
    change(&mut c);
    S { agent: session::start(c).await.unwrap(), dir, meter }
}

#[tokio::test]
async fn the_tokens_of_a_session_count_with_those_of_its_helpers() {
    let logs = tempfile::tempdir().unwrap();
    let book = Book::default();
    let task = json!({"description": "count", "prompt": "count the words", "run_in_background": false});
    let bash = ("Bash", json!({"command": "echo 1 && true"}));
    let script = Mutex::new(vec![calls(&[bash, ("Agent", task)]), says("done")]);
    let of = book.clone();
    let main = Does::new(move |r, n| match r.messages.iter().any(|m| matches!(m, Message::User(t) | Message::Note(t) if t.contains("count the words"))) {
        true => took(&of, "sub-agents", n as u64, says("two")),
        false => took(&of, "talk", n as u64, script.lock().unwrap().remove(0)),
    });
    let helper = |role: &'static str, says_so: &'static str| {
        let of = book.clone();
        Does::new(move |_, n| took(&of, role, 2000 + n as u64, says(says_so)))
    };
    let (sums, judge) = (helper("summaries", "what was said"), helper("judge", "yes"));
    let reviewer = helper("reviewer", r#"{"verdict": "allow", "reason": "fine"}"#);
    let mut s = start(main, |c| {
        c.review = Some(Review::By(reviewer));
        c.summaries = Some(Summaries { model: sums, fall_back: false });
        c.judge = Some(judge);
        c.record = Recorder::to(logs.path()).unwrap();
    })
    .await;
    let used = s.meter.used();
    assert_eq!(used.total(), 0);
    s.agent.say("do the work", &mut |_| {}).await.unwrap();
    let before = used.total();
    assert_eq!(s.agent.compact("").await, Compacting::Done);
    assert!(used.total() > before, "it is there at once");
    s.meter.judge().await;
    let want = book.lock().unwrap().clone();
    assert_eq!(want.keys().collect::<Vec<_>>(), ["judge", "reviewer", "sub-agents", "summaries", "talk"], "the script did not go as it should");
    assert_eq!(used.by_role(), want);
    assert_eq!((used.total(), s.agent.used().total()), (want.values().sum(), want.values().sum()));
    // The record says the same.
    drop(s);
    let roles = Summary::read(logs.path()).unwrap().roles;
    assert_eq!(roles.into_iter().map(|(name, t)| (name, t.input + t.output)).collect::<BTreeMap<_, _>>(), want);
}

/// A reviewer that brings its own model is not asked by the session.
#[tokio::test]
async fn a_reviewer_with_its_own_model_counts_and_the_record_need_not_be_on() {
    let book = Book::default();
    let (of, script) = (book.clone(), Mutex::new(vec![calls(&[("Bash", json!({"command": "echo 1"}))]), says("done")]));
    let main = Does::new(move |_, n| took(&of, "talk", n as u64, script.lock().unwrap().remove(0)));
    let of = book.clone();
    let own = Does::new(move |_, n| took(&of, "reviewer", n as u64, says(r#"{"verdict": "allow", "reason": "fine"}"#)));
    let mut s = start(main, |c| c.reviewer = Some(Arc::new(ModelReviewer::new(own)) as Arc<dyn Reviewer>)).await;
    s.agent.say("go", &mut |_| {}).await.unwrap();
    assert_eq!(s.meter.used().by_role(), *book.lock().unwrap());
    assert_eq!(book.lock().unwrap().len(), 2);
}

/// Else a budget on such a service would never be used up.
#[tokio::test]
async fn a_service_that_does_not_count_is_estimated() {
    let long = "words and ".repeat(3_000);
    let said = "more words".repeat(300);
    let model = Does::new({
        let said = said.clone();
        move |_, n| match n {
            0 => says(&said),
            // Only one of both is told.
            1 => Ok(Reply { text: said.clone(), usage: Usage { input: 50_000, ..Usage::default() }, ..Reply::default() }),
            _ => Ok(Reply { text: said.clone(), usage: Usage { output: 7, ..Usage::default() }, ..Reply::default() }),
        }
    });
    let mut s = start(model, |_| {}).await;
    let used = s.meter.used();
    s.agent.say(&long, &mut |_| {}).await.unwrap();
    let first = used.total();
    let least = (long.len() + said.len()) as u64 / 5;
    assert!(first > least && first < 40_000, "{first} for {least} at least");
    s.agent.say("more", &mut |_| {}).await.unwrap();
    assert_eq!(used.total() - first, 50_000 + said.len().div_ceil(3) as u64);
    let second = used.total();
    s.agent.say("more", &mut |_| {}).await.unwrap();
    assert!(used.total() - second > (long.len() + 2 * said.len()) as u64 / 5 && used.total() - second < 40_000);
}

#[tokio::test]
async fn tries_that_broke_off_count_and_those_that_were_turned_away_do_not() {
    struct Fails(Mutex<Vec<(ErrorKind, bool, &'static str)>>);
    impl Model for Fails {
        fn name(&self) -> &str {
            "fails"
        }
        fn reply<'a>(&'a self, _: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            let next = self.0.lock().unwrap().pop();
            Box::pin(async move {
                let Some((kind, unread, said)) = next else { return Ok(Reply { usage: Usage { input: 5, cached: None, output: 2 }, ..says("x")? }) };
                heard(said);
                Err(ModelError { unread, ..ModelError::new(kind, "x") })
            })
        }
    }
    for (kind, unread, said, counts) in [
        (ErrorKind::Connection, false, "", true),
        (ErrorKind::Service, false, "", true),
        (ErrorKind::Connection, false, "Half an answer", true),
        // It never got there, so a service that is down uses nothing up.
        (ErrorKind::Connection, true, "", false),
        (ErrorKind::Service, true, "", false),
        (ErrorKind::RateLimit, false, "", false),
        (ErrorKind::Rejected, false, "Half an answer", true),
    ] {
        let mut s = start(Arc::new(Fails(Mutex::new(vec![(kind, unread, said)]))), |c| {
            c.options.retries = Retries { waits: vec![Duration::ZERO], in_turn: 1 };
        })
        .await;
        let _ = s.agent.say(&"words ".repeat(3_000), &mut |_| {}).await;
        let took = s.meter.used().total();
        assert_eq!(took > 3_000, counts, "{kind:?} {unread} {said}: {took}");
    }
    for kind in [ErrorKind::Auth, ErrorKind::Rejected, ErrorKind::NotAllowed, ErrorKind::Credit] {
        let mut s = start(Arc::new(Fails(Mutex::new(vec![(kind, false, "")]))), |_| {}).await;
        s.agent.say("words", &mut |_| {}).await.unwrap_err();
        assert_eq!(s.meter.used().total(), 0, "{kind:?}");
    }
}

/// The service has read it by then, and says nothing any more.
#[tokio::test]
async fn a_request_that_was_stopped_counts_once() {
    struct Hangs;
    impl Model for Hangs {
        fn name(&self) -> &str {
            "hangs"
        }
        fn reply<'a>(&'a self, _: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            Box::pin(async move {
                heard("Well");
                std::future::pending().await
            })
        }
    }
    let mut s = start(Arc::new(Hangs), |_| {}).await;
    let steer = s.agent.steer();
    let text = "words ".repeat(3_000);
    let mut hear = |t: &str| if !t.is_empty() { steer.stop() };
    let say = s.agent.say(&text, &mut hear);
    tokio::time::timeout(Duration::from_secs(20), say).await.unwrap().unwrap();
    let took = s.meter.used().total();
    assert!((4_000..20_000).contains(&took), "{took}");
}

/// A number that can't be stops at the end instead of beginning anew.
#[tokio::test]
async fn huge_numbers_do_not_start_the_count_anew() {
    let model = Does::new(|_, _| Ok(Reply { usage: Usage { input: u64::MAX, cached: None, output: u64::MAX }, ..says("x")? }));
    let s = start(model, |c| c.options.compact_at = Some(u64::MAX)).await;
    s.meter.judge().await;
    s.meter.judge().await;
    assert_eq!(s.meter.used().total(), u64::MAX);
    assert!(s.dir.path().exists());
}

/// What an unreachable service and one that turns requests away say of themselves.
#[tokio::test]
async fn a_real_connection_says_whether_a_request_was_read() {
    let hi = [Message::User("hi".into())];
    let r = Request { system: "", tools: &[], messages: &hi, max_output: None };
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", free.local_addr().unwrap());
    drop(free);
    let e = Http::new(Api::ChatCompletions, &url, "m").reply(r, &mut |_| {}).await.unwrap_err();
    assert!(e.kind == ErrorKind::Connection && e.unread, "{e:?}");
    // One that is there, and answers each with this.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let errors = [503, 529, 504, 500, 502, 408].map(|n| format!("HTTP/1.1 {n} X\r\ncontent-length: 0\r\n\r\n"));
        for answer in errors.into_iter().chain(["HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\ndata: ".into()]) {
            let (mut s, _) = l.accept().await.unwrap();
            let _ = s.read(&mut [0; 9000]).await.unwrap();
            s.write_all(answer.as_bytes()).await.unwrap();
            s.shutdown().await.unwrap();
        }
    });
    // A service that is too busy turns it away. One that broke or took too long, or a gateway before it, may have worked on it.
    for unread in [true, true, false, false, false, false, false] {
        let e = Http::new(Api::ChatCompletions, &url, "m").reply(r, &mut |_| {}).await.unwrap_err();
        assert!(e.may_pass() && e.unread == unread, "{e:?}");
    }
    // What the switch for local models only refused was never sent.
    let far = Does::new(|_, _| says("x"));
    let mut s = start(far.clone(), |c| c.reach = Some(Reach::LocalOnly(LocalOnly::default()))).await;
    s.agent.say("words", &mut |_| {}).await.unwrap_err();
    assert_eq!((s.meter.used().total(), far.count()), (0, 0));
}

/// Keeps each request back, and lets it go after so many milliseconds. Then the service never answers.
struct KeepsBack(Option<u64>);

impl Model for KeepsBack {
    fn name(&self) -> &str {
        "keeps back"
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            misan_harness::used::waits();
            if let Some(after) = self.0 {
                tokio::time::sleep(Duration::from_millis(after)).await;
                misan_harness::used::goes_out();
                // One behind another that waits too takes nothing of that back.
                misan_harness::used::waits();
            }
            std::future::pending().await
        })
    }
}

/// Else a goal pays for requests that were only waiting for their turn when it was stopped.
#[tokio::test]
async fn a_request_that_never_went_out_does_not_count() {
    for (after, counts) in [(None, false), (Some(0), true)] {
        let mut s = start(Arc::new(KeepsBack(after)), |_| ()).await;
        let used = s.meter.used();
        assert!(tokio::time::timeout(Duration::from_millis(500), s.agent.say("do the work", &mut |_| {})).await.is_err());
        assert_eq!(used.total() > 0, counts, "{after:?}");
    }
}
