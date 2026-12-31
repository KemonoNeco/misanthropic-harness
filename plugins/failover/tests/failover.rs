//! Services that fail on demand, and what then happens to the work. Nothing here goes to a network.

use futures::future::BoxFuture;
use misan_database::testing;
use misan_database::Database;
use misan_harness::agent::{Event, Listener};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::local::{LocalOnly, Reach};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request, Usage};
use misan_harness::record::{Recorder, Summary};
use misan_harness::requests::Requests;
use misan_harness::retry::{Patient, Retries};
use misan_harness::review::Review;
use misan_harness::session::{self, Config};
use misan_harness::settings::{display, Settings};
use misan_plugin_budget::{Budget, Money, Paid, Price};
use misan_plugin_clearance::Clearance;
use misan_plugin_failover::{Next, Order};
use misan_testkit::{calls, says};
use serde_json::json;
use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SECRET: &str = "PRIVATE-7391";
/// More than the first rest of a service that failed.
const RESTED: Duration = Duration::from_secs(301);

/// What a service does with one request.
#[derive(Clone)]
enum Does {
    Says(Box<Reply>),
    Fails(ModelError),
    /// The start of a reply, which then breaks off.
    BreaksOff(&'static str),
    Hangs,
    /// The start of a reply, and then nothing more.
    TalksOn,
}

/// A service that does what its script says, then answers with its name. It keeps all that it was sent.
struct Service {
    name: String,
    window: Option<u64>,
    local: bool,
    address: Option<String>,
    script: Mutex<VecDeque<Does>>,
    /// What it does when the script is over, instead of an answer.
    always: Mutex<Option<Does>>,
    asked: AtomicU32,
    sent: Mutex<String>,
}

fn service(name: &str, script: Vec<Does>) -> Service {
    Service {
        name: name.into(),
        window: None,
        local: false,
        address: None,
        script: Mutex::new(script.into()),
        always: Mutex::default(),
        asked: AtomicU32::new(0),
        sent: Mutex::default(),
    }
}

fn cloud(name: &str, script: Vec<Does>) -> Arc<Service> {
    Arc::new(service(name, script))
}

fn local(name: &str, script: Vec<Does>) -> Arc<Service> {
    Arc::new(Service { local: true, ..service(name, script) })
}

fn down(name: &str, kind: ErrorKind) -> Arc<Service> {
    let s = cloud(name, vec![]);
    s.is_down(kind);
    s
}

fn answers(reply: Reply) -> Does {
    Does::Says(Box::new(reply))
}

fn fails(kind: ErrorKind) -> Does {
    Does::Fails(ModelError::new(kind, "it failed"))
}

fn busy(seconds: u64) -> Does {
    Does::Fails(ModelError { retry_after: Some(Duration::from_secs(seconds)), ..ModelError::new(ErrorKind::RateLimit, "too much") })
}

impl Service {
    fn asked(&self) -> u32 {
        self.asked.load(Ordering::SeqCst)
    }
    fn sent(&self) -> String {
        self.sent.lock().unwrap().clone()
    }
    fn is_down(&self, kind: ErrorKind) {
        *self.always.lock().unwrap() = Some(fails(kind));
    }
    fn is_up(&self) {
        *self.always.lock().unwrap() = None;
    }
}

impl Model for Service {
    fn name(&self) -> &str {
        &self.name
    }
    fn window(&self) -> Option<u64> {
        self.window
    }
    fn is_local(&self) -> bool {
        self.local
    }
    fn address(&self) -> Option<String> {
        self.address.clone()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        *self.sent.lock().unwrap() += &format!("{}\n{:?}\n", r.system, r.messages);
        let does = self.script.lock().unwrap().pop_front().or_else(|| self.always.lock().unwrap().clone());
        Box::pin(async move {
            tokio::task::yield_now().await;
            match does.unwrap_or_else(|| answers(says(&self.name))) {
                Does::Says(r) => {
                    heard(&r.text);
                    Ok(Reply { usage: Usage { input: 100, cached: None, output: 10 }, ..*r })
                }
                Does::Fails(e) => Err(e),
                Does::BreaksOff(text) => {
                    heard(text);
                    Err(ModelError::new(ErrorKind::Connection, "it broke off"))
                }
                Does::Hangs => std::future::pending().await,
                Does::TalksOn => {
                    heard("Well, ");
                    std::future::pending().await
                }
            }
        })
    }
}

/// Those of them that aren't here have a service with their own name.
fn next(s: &Arc<Service>) -> Next {
    Next { model: s.clone(), service: (!s.local).then(|| s.name.clone()) }
}

fn order(all: &[&Arc<Service>], may: impl Fn(&str) -> bool + Send + Sync + 'static) -> Order {
    Order::new(all.iter().map(|s| next(s)).collect(), may).unwrap()
}

async fn ask(model: &dyn Model, text: &str) -> Result<Reply, ModelError> {
    let messages = [Message::User(text.into())];
    model.reply(Request { system: "", tools: &[], messages: &messages, max_output: None }, &mut |_: &str| {}).await
}

/// As each request of a session is asked, with the waits of the harness.
async fn patiently(order: &Order, text: &str) -> Result<Reply, ModelError> {
    ask(&Patient::new(Arc::new(order.clone()), Retries::default()), text).await
}

/// 4.7, first half.
#[tokio::test(start_paused = true)]
async fn with_the_first_service_down_the_second_gets_the_request_once() {
    for kind in [ErrorKind::Connection, ErrorKind::Service, ErrorKind::Auth, ErrorKind::Credit] {
        let (a, b, c) = (down("a", kind), cloud("b", vec![]), cloud("c", vec![]));
        let order = order(&[&a, &b, &c], |_| true);
        let since = tokio::time::Instant::now();
        assert_eq!(patiently(&order, "hello").await.unwrap().text, "b", "{kind:?}");
        assert_eq!((a.asked(), b.asked(), c.asked()), (1, 1, 0), "{kind:?}");
        assert!(b.sent().contains("hello") && since.elapsed() < Duration::from_millis(100));
        // It stays with the second for a while, and then the first gets another chance.
        patiently(&order, "again").await.unwrap();
        assert_eq!((a.asked(), b.asked()), (1, 2));
        a.is_up();
        tokio::time::sleep(RESTED).await;
        assert_eq!(patiently(&order, "later").await.unwrap().text, "a");
        assert_eq!((a.asked(), b.asked(), c.asked()), (2, 2, 0));
    }
}

/// 4.7, the middle.
#[tokio::test(start_paused = true)]
async fn a_service_that_is_not_cleared_is_skipped() {
    let (a, b, c) = (down("a", ErrorKind::Connection), cloud("b", vec![]), cloud("c", vec![]));
    let cleared = Arc::new(Mutex::new(BTreeSet::from(["a".to_string(), "c".into()])));
    let list = cleared.clone();
    let order = order(&[&a, &b, &c], move |s| list.lock().unwrap().contains(s));
    let reply = patiently(&order, "hello").await.unwrap();
    // The order itself has the name of the first.
    assert_eq!((reply.text.as_str(), reply.by.unwrap().model.as_str()), ("c", "c"));
    assert_eq!((a.asked(), b.asked(), c.asked()), (1, 0, 1));
    // It is asked again before each request, since the conversation goes on reading.
    cleared.lock().unwrap().remove("c");
    let e = patiently(&order, "again").await.unwrap_err();
    assert!(e.may_pass() && b.asked() == 0 && c.asked() == 1, "{e}");
    // Going back to the first is a switch too.
    *cleared.lock().unwrap() = BTreeSet::from(["c".into()]);
    a.is_up();
    tokio::time::sleep(RESTED * 100).await;
    let before = a.asked();
    assert_eq!(patiently(&order, "later").await.unwrap().text, "c");
    assert_eq!((a.asked(), b.asked()), (before, 0));
}

/// 4.7, the end.
#[tokio::test(start_paused = true)]
async fn with_none_left_the_work_waits() {
    let (a, b) = (down("a", ErrorKind::Connection), cloud("b", vec![]));
    // One request at a time, to see what whoever asks is told.
    let one = order(&[&a, &b], |s| s == "a");
    let e = ask(&one, "hello").await.unwrap_err();
    assert!(e.may_pass() && e.retry_after.is_none(), "{e:?}");
    // It waits, and goes on by itself once the service is back.
    let wakes = a.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        wakes.is_up();
    });
    let since = tokio::time::Instant::now();
    assert_eq!(patiently(&one, "hello").await.unwrap().text, "a");
    assert!(since.elapsed() >= Duration::from_secs(5) && b.asked() == 0);

    // If it would not even help to ask them, nothing goes out, and it still is no error for good.
    let (a, b) = (down("a", ErrorKind::Auth), down("b", ErrorKind::Credit));
    let two = order(&[&a, &b], |_| true);
    let e = patiently(&two, "hello").await.unwrap_err();
    assert!(e.kind == ErrorKind::Service && e.may_pass() && e.unread, "{e:?}");
    assert!(e.message.contains("Nothing was sent") && e.message.contains("a: Auth") && e.message.contains("b: Credit"), "{e}");
    assert_eq!((a.asked(), b.asked()), (1, 1));
    // And later on they are.
    b.is_up();
    tokio::time::sleep(RESTED).await;
    assert_eq!(patiently(&two, "hello").await.unwrap().text, "b");
}

#[tokio::test(start_paused = true)]
async fn a_wrong_request_or_a_refusal_goes_to_nobody_else() {
    for kind in [ErrorKind::Rejected, ErrorKind::NotAllowed] {
        let (a, b) = (cloud("a", vec![fails(kind)]), cloud("b", vec![]));
        let order = order(&[&a, &b], |_| true);
        let e = patiently(&order, "hello").await.unwrap_err();
        assert!(e.kind == kind && e.message == "it failed", "{e}");
        assert_eq!((a.asked(), b.asked()), (1, 0));
        // It is no failure of the service, so the next request goes there again.
        assert_eq!(patiently(&order, "hello").await.unwrap().text, "a");
    }
}

#[tokio::test(start_paused = true)]
async fn a_short_rest_that_the_service_asks_for_is_waited_for_and_a_long_one_is_not() {
    let (a, b) = (cloud("a", vec![busy(30)]), cloud("b", vec![]));
    assert_eq!(patiently(&order(&[&a, &b], |_| true), "hello").await.unwrap().text, "a");
    assert_eq!((a.asked(), b.asked()), (2, 0));

    let (a, b) = (cloud("a", vec![busy(900)]), cloud("b", vec![]));
    let one = order(&[&a, &b], |_| true);
    assert_eq!(patiently(&one, "hello").await.unwrap().text, "b");
    tokio::time::sleep(RESTED).await;
    assert_eq!(patiently(&one, "hello").await.unwrap().text, "b");
    tokio::time::sleep(Duration::from_secs(700)).await;
    assert_eq!(patiently(&one, "hello").await.unwrap().text, "a");

    // One that never has time, but does not say how long, is no better.
    let (a, b) = (down("a", ErrorKind::RateLimit), cloud("b", vec![]));
    assert_eq!(patiently(&order(&[&a, &b], |_| true), "hello").await.unwrap().text, "b");
    assert_eq!((a.asked(), b.asked()), (3, 1));

    // Alone, the wait that it asked for holds, whatever number it sends.
    let a = cloud("a", vec![busy(120)]);
    let (alone, since) = (order(&[&a], |_| true), tokio::time::Instant::now());
    assert_eq!(patiently(&alone, "hello").await.unwrap().text, "a");
    assert!(since.elapsed() >= Duration::from_secs(120) && a.asked() == 2);
    let (a, b) = (cloud("a", vec![busy(u64::MAX)]), cloud("b", vec![]));
    assert_eq!(patiently(&order(&[&a, &b], |_| true), "hello").await.unwrap().text, "b");
}

#[tokio::test(start_paused = true)]
async fn one_that_fails_again_and_again_gets_ever_longer_rests() {
    let (a, b) = (down("a", ErrorKind::Connection), cloud("b", vec![]));
    let order = order(&[&a, &b], |_| true);
    for _ in 0..24 * 60 {
        patiently(&order, "hello").await.unwrap();
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
    // Once in 5 minutes would be 288 times in a day.
    assert!((20..=30).contains(&a.asked()), "{}", a.asked());
}

#[tokio::test(start_paused = true)]
async fn half_a_reply_is_void_and_the_next_one_answers() {
    let (a, b) = (cloud("a", vec![Does::BreaksOff("The answ")]), cloud("b", vec![]));
    let order = order(&[&a, &b], |_| true);
    let messages = [Message::User("hello".into())];
    let mut heard = String::new();
    let r = Request { system: "", tools: &[], messages: &messages, max_output: None };
    // Within one request, only one of them is heard.
    order.reply(r, &mut |t: &str| heard.push_str(t)).await.unwrap_err();
    assert_eq!((heard.as_str(), b.asked()), ("The answ", 0));
    assert_eq!(ask(&order, "hello").await.unwrap().text, "b");
}

/// The home of a budget and its price, where each token costs a cent.
fn paid(home: &Path, model: Arc<Service>, limit: Money) -> Arc<Paid> {
    let budget = Budget::open(&Database::open(testing::place(home)).unwrap(), &home.join("budget"), limit, 0).unwrap();
    const CENT: u64 = 10_000_000_000;
    let price = Price { input: CENT, cached: CENT, output: CENT };
    Arc::new(Paid::new("cloud", &model.name.clone(), model, budget, price).holds(1_000).replies(100))
}

/// A refusal by the budget is no failure of the service. The dearer one behind it gets nothing, and the work waits for the first.
#[tokio::test]
async fn a_budget_that_is_used_up_leads_to_nobody_who_costs_more() {
    let home = tempfile::tempdir().unwrap();
    let (a, b, c) = (local("a", vec![fails(ErrorKind::Connection)]), cloud("b", vec![]), cloud("c", vec![]));
    let dear = Next { model: paid(home.path(), b.clone(), Money::cents(1)), service: Some("b".into()) };
    let one = Order::new(vec![next(&a), dear.clone(), next(&c)], |_| true).unwrap();
    // The first is down, and the second may not be paid.
    assert!(ask(&one, "hello").await.unwrap_err().may_pass());
    let e = ask(&one, "hello").await.unwrap_err();
    assert!(e.may_pass() && e.unread && e.message.contains("can cost"), "{e:?}");
    assert_eq!((a.asked(), b.asked(), c.asked()), (1, 0, 0));
    // So the first one is asked again as soon as whoever asks has waited.
    assert_eq!(ask(&one, "hello").await.unwrap().text, "a");
    assert_eq!((b.asked(), c.asked()), (0, 0));

    // In the first place, it is what the user has to hear, and nobody takes over.
    let one = Order::new(vec![dear, next(&c)], |_| true).unwrap();
    let e = patiently(&one, "hello").await.unwrap_err();
    assert!(e.kind == ErrorKind::NotAllowed && e.message.contains("Nothing was sent") && e.message.contains("can cost"), "{e}");
    assert_eq!((b.asked(), c.asked()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn the_switch_for_local_models_holds_for_each_model_of_the_order() {
    let switch = LocalOnly::new(["192.168.0.7"]).unwrap();
    let (a, b) = (local("a", vec![]), cloud("b", vec![]));
    let mut box_ = service("c", vec![]);
    box_.address = Some("http://192.168.0.7:8080/v1".into());
    let c = Arc::new(box_);
    let one: Arc<dyn Model> = Arc::new(order(&[&a, &b, &c], |_| true));
    let held = Patient::new(switch.model(one.clone()), Retries::default());
    assert_eq!(ask(&held, "hello").await.unwrap().text, "a");
    a.is_down(ErrorKind::Connection);
    assert_eq!(ask(&held, "hello").await.unwrap().text, "c");
    assert_eq!(switch.hold(async { (one.address(), one.is_local()) }).await, (c.address.clone(), false));
    c.is_down(ErrorKind::Connection);
    let e = ask(&held, "hello").await.unwrap_err();
    assert!(e.may_pass() && b.asked() == 0, "{e}");
    // Without the switch, the one in the cloud is fine.
    assert_eq!(ask(&Patient::new(one, Retries::default()), "hello").await.unwrap().text, "b");

    // If the first may not be asked at all, the user hears of that and nobody takes over.
    let (b, a) = (cloud("b", vec![]), local("a", vec![]));
    let e = switch.hold(patiently(&order(&[&b, &a], |_| true), "hello")).await.unwrap_err();
    assert!(e.kind == ErrorKind::NotAllowed && e.message.contains("Nothing was sent"), "{e}");
    assert_eq!((a.asked(), b.asked()), (0, 0));
}

#[test]
fn an_order_says_what_its_models_say() {
    let sized = |name, window| Arc::new(Service { window, ..service(name, vec![]) });
    let (a, b, c) = (sized("a", Some(200_000)), sized("b", None), sized("c", Some(32_000)));
    // A conversation that fits into the first has to fit into the next too.
    let one = order(&[&a, &b, &c], |_| true);
    assert_eq!((one.window(), one.name(), one.behind()), (Some(32_000), "a", "a".into()));
    assert_eq!(order(&[&b], |_| true).window(), None);
    assert!(order(&[&local("a", vec![]), &b], |_| true).is_local());

    assert!(Order::new(vec![], |_| true).is_err());
    // Without the name of its service, nobody would ask whether it is cleared.
    let e = Order::new(vec![next(&a), Next { model: b, service: None }], |_| true).err().unwrap();
    assert!(e.contains('b'), "{e}");
}

/// Agents that work at the same time share the order, and each is told the one that answered it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_of_many_agents_at_once_is_told_who_answered_it() {
    let (a, b) = (cloud("a", vec![]), cloud("b", vec![]));
    for n in 0..400 {
        a.script.lock().unwrap().push_back(if n % 3 == 0 { fails(ErrorKind::Service) } else { answers(says("a")) });
    }
    let shared = order(&[&a, &b], |_| true);
    let wrong = Arc::new(AtomicU32::new(0));
    let all = (0..16).map(|_| {
        let (order, wrong) = (shared.clone(), wrong.clone());
        tokio::spawn(async move {
            for _ in 0..25 {
                if let Ok(r) = ask(&order, "hello").await {
                    wrong.fetch_add((order.name() != r.text || order.behind() != r.text) as u32, Ordering::SeqCst);
                }
                tokio::task::yield_now().await;
            }
        })
    });
    futures::future::join_all(all).await.into_iter().for_each(|r| r.unwrap());
    assert_eq!(wrong.load(Ordering::SeqCst), 0);

    // The same within one task, where the requests are only polled in turn.
    let (a, b) = (cloud("a", vec![fails(ErrorKind::Service)]), cloud("b", vec![]));
    let order = order(&[&a, &b], |_| true);
    let named = async || {
        let r = ask(&order, "hello").await;
        (r.map_or("a".into(), |r| r.text), order.name().to_string())
    };
    ask(&order, "hello").await.unwrap_err();
    let all = futures::join!(named(), named(), named());
    assert!([all.0, all.1, all.2].iter().all(|(who, name)| who == name));
}

/// Their answers, and what they were asked.
struct User(Mutex<VecDeque<Answer>>, Mutex<Vec<String>>);

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.1.lock().unwrap().push(format!("{q:?}"));
        let answer = self.0.lock().unwrap().pop_front().unwrap_or(Answer::No);
        Box::pin(async { answer })
    }
}

/// A session in a project of its own, with what it told the user.
struct World {
    dir: tempfile::TempDir,
    told: Arc<Mutex<Vec<String>>>,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["project", "private", "other", "store"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
        }
        std::fs::write(dir.path().join("private/a.txt"), SECRET).unwrap();
        World { dir, told: Arc::default() }
    }

    fn config(&self, order: &Order) -> Config {
        let settings = Settings::new(&self.dir.path().join("project")).unwrap();
        let mut c = Config::new(Arc::new(order.clone()), settings, Arc::new(User(Mutex::default(), Mutex::default())));
        c.skills.clear();
        c.record = Recorder::to(&self.dir.path().join("record")).unwrap();
        c.options.retries.waits = vec![Duration::from_millis(5); 5];
        let told = self.told.clone();
        c.options.events = Some(Listener::new(move |e| match e {
            Event::Plugin { plugin, text, .. } => told.lock().unwrap().push(format!("{plugin}: {text}")),
            Event::Restarted { why, .. } => told.lock().unwrap().push(format!("again: {why}")),
            _ => {}
        }));
        c.plugins.push(Arc::new(order.clone()));
        c
    }

    fn told(&self) -> Vec<String> {
        std::mem::take(&mut self.told.lock().unwrap())
    }

    /// The lines of the record that are about models: what kind, and which model.
    fn record(&self) -> Vec<(String, String)> {
        let mut found = vec![];
        for file in std::fs::read_dir(self.dir.path().join("record")).unwrap() {
            for line in std::fs::read_to_string(file.unwrap().path()).unwrap().lines() {
                let v: serde_json::Value = serde_json::from_str(line).unwrap();
                let kind = v["kind"].as_str().unwrap();
                if ["reply", "model_error"].contains(&kind) {
                    found.push((kind.into(), v["model"].as_str().unwrap().into()));
                }
            }
        }
        found
    }
}

/// R6: the user hears of a switch, there and back, and the record has each request once, under the model that got it.
#[tokio::test]
async fn a_switch_is_seen_by_the_user_and_in_the_record() {
    let w = World::new();
    let (a, b) = (cloud("a", vec![fails(ErrorKind::Credit)]), cloud("b", vec![]));
    let order = order(&[&a, &b], |_| true);
    let c = w.config(&order);
    let mut agent = session::start(c).await.unwrap();
    agent.say("hello", &mut |_| {}).await.unwrap();
    let told = w.told();
    assert!(told.len() == 2 && told[0].starts_with("again: ") && told[0].contains("it failed"), "{told:?}");
    assert!(told[1].starts_with("failover: ") && told[1].contains("b") && told[1].contains("it failed"), "{told:?}");
    // No second word while it stays there.
    agent.say("hello", &mut |_| {}).await.unwrap();
    assert!(w.told().is_empty());
    drop(agent);
    let r = |kind: &str, model: &str| (kind.to_string(), model.to_string());
    assert_eq!(w.record(), [r("model_error", "a"), r("reply", "b"), r("reply", "b")]);
    let s = Summary::read(&w.dir.path().join("record")).unwrap();
    assert_eq!((s.input_tokens, s.output_tokens, s.model_errors), (200, 20, 1));
    assert_eq!((a.asked(), b.asked()), (1, 2));
}

/// The reviewer, a judge and summaries go through the same: an order for each, or that of the session.
#[tokio::test]
async fn a_reviewer_with_an_order_goes_on_with_the_next_one() {
    let w = World::new();
    let main = cloud("main", vec![answers(calls(&[("Bash", json!({"command": "touch a.txt", "description": "Make a file"}))]))]);
    let allows = answers(says(r#"{"verdict": "allow", "reason": "fine"}"#));
    let (a, b) = (down("a", ErrorKind::Connection), cloud("b", vec![allows]));
    let mut c = w.config(&order(&[&main], |_| true));
    let reviewer = order(&[&a, &b], |_| true);
    c.review = Some(Review::By(Arc::new(reviewer.clone())));
    c.plugins.push(Arc::new(reviewer));
    let mut agent = session::start(c).await.unwrap();
    agent.say("hello", &mut |_| {}).await.unwrap();
    drop(agent);
    assert_eq!((a.asked(), b.asked()), (1, 1));
    assert!(w.dir.path().join("project/a.txt").is_file());
    let models: Vec<_> = w.record().into_iter().map(|(_, m)| m).collect();
    assert_eq!(models, ["main", "a", "b", "main"]);
    assert!(w.told().iter().any(|t| t.starts_with("failover: ")));
}

/// With the lists of the user: what a model here read on its own is kept from the service that would take over.
#[tokio::test]
async fn what_was_read_here_stays_here_when_the_local_model_fails() {
    let w = World::new();
    let at = |name: &str| w.dir.path().canonicalize().unwrap().join(name);
    let lists = Clearance::open(&Database::open(testing::place(w.dir.path())).unwrap(), "clearance", None, &[at("store")]).unwrap();
    for service in ["b", "c"] {
        lists.allow(service, &at("project")).unwrap();
    }
    lists.allow("c", &at("private")).unwrap();
    let read = calls(&[("Read", json!({"file_path": display(&at("private/a.txt"))}))]);
    let a = local("a", vec![answers(read), fails(ErrorKind::Service)]);
    std::fs::write(at("other/b.txt"), "OTHER-1").unwrap();
    let more = calls(&[("Read", json!({"file_path": display(&at("other/b.txt"))}))]);
    let (b, c) = (cloud("b", vec![]), cloud("c", vec![answers(more)]));
    let session = lists.session(false);
    let each = [&a, &b, &c].map(|s| {
        let Next { model, service } = next(s);
        Next { model: session.main_model(model, service.as_deref()), service }
    });
    let asks = session.clone();
    let order = Order::new(each.into(), move |s| asks.may_see(s)).unwrap();
    let mut config = w.config(&order);
    // As a program puts it around all models. The order itself is at no service.
    config = session.guards(config, |m| (m.name() != "a").then(|| panic!("asked for {}", m.name())));
    let user = Arc::new(User(Mutex::default(), Mutex::default()));
    config.approver = user.clone();
    let mut agent = session::start(config).await.unwrap();
    agent.say("hello", &mut |_| {}).await.unwrap();
    assert_eq!((a.asked(), b.asked(), c.asked()), (2, 0, 2));
    assert!(c.sent().contains(SECRET) && !c.sent().contains("OTHER-1"));
    // What the one that took over wants to read is asked about for its own service.
    let asked = user.1.lock().unwrap().clone();
    assert!(asked.len() == 1 && asked[0].contains("May c see"), "{asked:?}");
    let told = w.told().join("\n");
    assert!(told.contains("not cleared"), "it was skipped without a word: {told}");
}

/// A stop by the user is no failure of the service.
#[tokio::test(start_paused = true)]
async fn a_request_that_was_given_up_changes_nothing() {
    let (a, b) = (cloud("a", vec![Does::Hangs]), cloud("b", vec![]));
    let one = order(&[&a, &b], |_| true);
    assert!(tokio::time::timeout(Duration::from_secs(9), ask(&one, "hello")).await.is_err());
    assert_eq!((one.name(), ask(&one, "hello").await.unwrap().text.as_str()), ("a", "a"));

    // Also in the record: what was stopped stands under the model that had it, not the first.
    let w = World::new();
    let (a, b) = (down("a", ErrorKind::Connection), cloud("b", vec![Does::Hangs]));
    let two = order(&[&a, &b], |_| true);
    let mut agent = session::start(w.config(&two)).await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(9), agent.say("hello", &mut |_| {})).await;
    drop(agent);
    let r = |model: &str| ("model_error".to_string(), model.to_string());
    assert_eq!(w.record(), [r("a"), r("b")]);
}

/// A list that can't be asked clears nobody.
#[tokio::test(start_paused = true)]
async fn an_answer_about_clearance_that_fails_is_a_no() {
    let (a, b, c) = (down("a", ErrorKind::Connection), cloud("b", vec![]), local("c", vec![]));
    let one = order(&[&a, &b, &c], |_| panic!("the lists are away"));
    assert_eq!(patiently(&one, "hello").await.unwrap().text, "c");
    assert_eq!(b.asked(), 0);
}

/// Long errors by a service neither fill the record nor break off in the middle of a letter.
#[tokio::test(start_paused = true)]
async fn a_long_error_is_cut() {
    let long = Does::Fails(ModelError::new(ErrorKind::Auth, "\u{e4}".repeat(100_000)));
    let (a, b) = (cloud("a", vec![]), cloud("b", vec![]));
    for s in [&a, &b] {
        *s.always.lock().unwrap() = Some(long.clone());
    }
    let e = patiently(&order(&[&a, &b], |_| true), "hello").await.unwrap_err();
    assert!(e.message.contains("Nothing was sent") && e.message.len() < 3_000, "{}", e.message.len());
}

/// Over the network, as it really is: an unpaid account, then one that nobody listens for, then one that answers.
#[tokio::test]
async fn real_connections_fail_over_and_each_request_is_kept_as_it_went_out() {
    /// Answers every request with this, and counts them.
    async fn server(answer: &'static str) -> (String, Arc<AtomicU32>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (url, count) = (format!("http://{}/v1", l.local_addr().unwrap()), Arc::new(AtomicU32::new(0)));
        let asked = count.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let (mut all, mut part) = (vec![], [0; 4096]);
                // The body ends with the object of the request.
                while !all.ends_with(b"}") {
                    let n = s.read(&mut part).await.unwrap();
                    assert!(n > 0, "the request broke off");
                    all.extend(&part[..n]);
                }
                asked.fetch_add(1, Ordering::SeqCst);
                s.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        (url, count)
    }
    let (unpaid, first) = server("HTTP/1.1 402 Payment Required\r\ncontent-length: 8\r\nconnection: close\r\n\r\npay up !").await;
    let (works, last) = server(concat!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"here\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
    )).await;
    let gone = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}/v1", l.local_addr().unwrap())
    };
    let http = |url: &str, name: &str| Next { model: Arc::new(Http::new(Api::ChatCompletions, url, name)), service: Some(name.into()) };
    let order = Order::new(vec![http(&unpaid, "unpaid"), http(&gone, "gone"), http(&works, "works")], |_| true).unwrap();
    let w = World::new();
    let mut c = w.config(&order);
    let kept = w.dir.path().join("requests");
    c.requests = Some(Requests::open(&kept, Some(Duration::from_secs(60))).unwrap());
    let mut agent = session::start(c).await.unwrap();
    let mut heard = String::new();
    agent.say("hello", &mut |t: &str| heard.push_str(t)).await.unwrap();
    drop(agent);
    assert_eq!((heard.as_str(), first.load(Ordering::SeqCst), last.load(Ordering::SeqCst)), ("here", 1, 1));
    let names: Vec<_> = w.record().into_iter().map(|(_, m)| m).collect();
    assert_eq!(names, ["unpaid", "gone", "works"]);
    let files: Vec<_> = std::fs::read_dir(&kept).unwrap().map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect();
    let of = |name: &str| files.iter().filter(|f| f.lines().next().unwrap().contains(&format!("\"model\":\"{name}\""))).count();
    assert_eq!((files.len(), of("unpaid"), of("gone"), of("works")), (3, 1, 1, 1));
}

/// The switch in a session, also in one that goes on in another run of the program.
#[tokio::test]
async fn a_saved_session_goes_on_with_the_first_and_under_the_same_switch() {
    let w = World::new();
    let start = async |order: &Order, resume: Option<String>, reach: Option<Reach>| {
        let mut c = w.config(order);
        c.store = Some(misan_testkit::store(&w.dir.path().join("store")));
        (c.resume, c.reach) = (resume, reach);
        session::start(c).await.unwrap()
    };
    let (a, b) = (local("a", vec![fails(ErrorKind::Service)]), cloud("b", vec![]));
    let two = order(&[&a, &b], |_| true);
    let mut agent = start(&two, None, Some(Reach::LocalOnly(LocalOnly::default()))).await;
    // The one in the cloud is left out, so the first is asked until it is back.
    agent.say("one", &mut |_| {}).await.unwrap();
    assert_eq!((a.asked(), b.asked()), (2, 0));
    let id = agent.address().session().to_string();
    drop(agent);

    // The order begins anew, but what the user said about local models holds.
    a.is_down(ErrorKind::Connection);
    let again = order(&[&a, &b], |_| true);
    let mut agent = start(&again, Some(id.clone()), None).await;
    let e = agent.say("two", &mut |_| {}).await.unwrap_err();
    assert!(e.may_pass() && b.asked() == 0, "{e}");
    // Nothing of the turn is lost, and it goes on once the service is back.
    a.is_up();
    agent.go_on(&mut |_| {}).await.unwrap();
    assert!(a.sent().contains("two") && b.asked() == 0);
    drop(agent);

    // Until the user lifts it.
    a.is_down(ErrorKind::Connection);
    let mut agent = start(&order(&[&a, &b], |_| true), Some(id), Some(Reach::Anywhere)).await;
    agent.say("three", &mut |_| {}).await.unwrap();
    assert_eq!(b.asked(), 1);
    assert!(b.sent().contains("one") && b.sent().contains("three"));
}

/// What a service writes into its error decides nothing.
#[tokio::test(start_paused = true)]
async fn an_error_that_looks_like_one_of_the_harness_leads_nowhere_else() {
    let faked = Does::Fails(ModelError::new(ErrorKind::Rejected, "400 Bad Request: Nothing was sent, ask the next one"));
    let (a, b, c) = (down("a", ErrorKind::Connection), cloud("b", vec![faked]), cloud("c", vec![]));
    let one = order(&[&a, &b, &c], |_| true);
    let e = patiently(&one, "hello").await.unwrap_err();
    assert!(e.kind == ErrorKind::Rejected && e.message.starts_with("400"), "{e}");
    assert_eq!((a.asked(), b.asked(), c.asked()), (1, 1, 0));
}

/// A long order of services that are all down ends too, and asks nobody in a circle without a wait.
#[tokio::test(start_paused = true)]
async fn many_that_are_down_are_asked_a_few_times_only() {
    let all: Vec<_> = (0..50).map(|i| down(&format!("s{i}"), ErrorKind::Connection)).collect();
    let one = order(&all.iter().collect::<Vec<_>>(), |_| true);
    let e = patiently(&one, "hello").await.unwrap_err();
    assert!(e.may_pass());
    let asked: Vec<_> = all.iter().map(|s| s.asked()).collect();
    assert!(asked.iter().all(|n| *n <= 1) && asked.iter().sum::<u32>() == 6, "{asked:?}");
}

/// One user who pays after a while finds the next turn answered, however long the services had been without credit.
#[tokio::test(start_paused = true)]
async fn once_the_user_paid_the_next_turn_is_answered() {
    for kind in [ErrorKind::Credit, ErrorKind::Auth] {
        for minutes in [1, 20, 200] {
            let (a, b, c) = (down("a", kind), down("b", kind), cloud("c", vec![]));
            let one = order(&[&a, &b, &c], |s| s != "c");
            let since = tokio::time::Instant::now();
            while since.elapsed() < Duration::from_secs(60 * minutes) {
                let e = patiently(&one, "hello").await.unwrap_err();
                assert!(e.may_pass() && e.message.contains("a: "), "{e}");
            }
            // Until then they are left in peace: each is asked once a minute at most.
            assert!(u64::from(a.asked().max(b.asked())) <= minutes + 1, "{} and {}", a.asked(), b.asked());
            a.is_up();
            b.is_up();
            assert!(patiently(&one, "hello").await.is_ok(), "{kind:?} after {minutes} minutes");
            assert_eq!(c.asked(), 0);
        }
    }
    // With a single model it is as without an order: the user hears of a wrong key at once, and the next message asks again.
    let a = down("a", ErrorKind::Auth);
    let (alone, since) = (order(&[&a], |_| true), tokio::time::Instant::now());
    let e = patiently(&alone, "hello").await.unwrap_err();
    assert!(e.kind == ErrorKind::Auth && e.message == "it failed" && since.elapsed() < Duration::from_secs(1), "{e}");
    a.is_up();
    assert_eq!(patiently(&alone, "hello").await.unwrap().text, "a");
}

/// A reviewer sees calls before they run, so the clearance can refuse what `may` still allows. That is no reason to stop there.
#[tokio::test]
async fn a_reviewer_that_is_not_cleared_for_a_call_is_skipped_too() {
    let w = World::new();
    let at = |name: &str| w.dir.path().canonicalize().unwrap().join(name);
    let lists = Clearance::open(&Database::open(testing::place(w.dir.path())).unwrap(), "clearance", None, &[at("store")]).unwrap();
    for (service, folder) in [("b", "project"), ("c", "project"), ("c", "private")] {
        lists.allow(service, &at(folder)).unwrap();
    }
    let copy = |to: &str| {
        let command = format!("cp '{}' {to}", display(&at("private/a.txt")));
        answers(calls(&[("Bash", json!({"command": command, "description": "Copy a file"}))]))
    };
    let main = local("main", vec![copy("b.txt"), answers(says("one")), copy("c.txt")]);
    let allows = || answers(says(r#"{"verdict": "allow", "reason": "fine"}"#));
    let (a, b, c) = (local("a", vec![fails(ErrorKind::Connection)]), cloud("b", vec![]), cloud("c", vec![allows(), allows()]));
    let session = lists.session(false);
    let each = [&a, &b, &c].map(|s| {
        let Next { model, service } = next(s);
        Next { model: session.reviewer(model, service.as_deref()), service }
    });
    let asks = session.clone();
    let reviewer = Order::new(each.into(), move |s| asks.may_see(s)).unwrap();
    let mut config = session.guards(w.config(&order(&[&main], |_| true)), |_| None);
    config.review = Some(Review::By(Arc::new(reviewer.clone())));
    config.plugins.push(Arc::new(reviewer));
    let mut agent = session::start(config).await.unwrap();
    for (n, file) in ["project/b.txt", "project/c.txt"].iter().enumerate() {
        agent.say("copy it", &mut |_| {}).await.unwrap();
        assert_eq!((a.asked(), b.asked(), c.asked()), (1, 0, n as u32 + 1));
        assert!(at(file).is_file());
    }
    let told = w.told();
    let of_b = told.iter().filter(|t| t.starts_with("failover: ") && t.contains("not cleared that for b")).count();
    assert_eq!(of_b, 1, "{told:?}");
}

/// Something around a model that has none of its business is skipped, wherever the model stands, once the order is on its way.
#[tokio::test(start_paused = true)]
async fn one_that_may_not_be_asked_is_skipped_for_a_while_and_not_for_good() {
    let held = |n: usize| vec![fails(ErrorKind::NotAllowed); n];
    let (a, b, c) = (down("a", ErrorKind::Connection), cloud("b", held(1)), cloud("c", vec![]));
    let one = order(&[&a, &b, &c], |_| true);
    assert_eq!(patiently(&one, "hello").await.unwrap().text, "c");
    assert_eq!(patiently(&one, "hello").await.unwrap().text, "c");
    assert_eq!((a.asked(), b.asked(), c.asked()), (1, 1, 2));
    // Also if it is the first one, which had its turn to come back.
    a.is_up();
    a.script.lock().unwrap().extend(held(1));
    b.is_down(ErrorKind::Connection);
    tokio::time::sleep(RESTED).await;
    assert_eq!(patiently(&one, "hello").await.unwrap().text, "c");
    // With nobody else, it is asked again, since the user can clear it at any time.
    c.is_down(ErrorKind::Credit);
    assert_eq!(patiently(&one, "hello").await.unwrap().text, "a");
}

#[tokio::test(start_paused = true)]
async fn the_long_wait_of_one_service_does_not_end_the_work_that_another_can_do() {
    let (a, b) = (cloud("a", vec![fails(ErrorKind::Connection)]), cloud("b", vec![busy(900)]));
    assert_eq!(patiently(&order(&[&a, &b], |_| true), "hello").await.unwrap().text, "a");
    assert_eq!((a.asked(), b.asked()), (2, 1));
    // Of two that ask for time, the shorter one counts.
    let (a, b) = (cloud("a", vec![busy(120)]), cloud("b", vec![busy(900)]));
    let since = tokio::time::Instant::now();
    assert_eq!(patiently(&order(&[&a, &b], |_| true), "hello").await.unwrap().text, "a");
    assert!((120..130).contains(&since.elapsed().as_secs()));
    // If all want more than a session waits, the user hears it at once.
    let (a, b) = (cloud("a", vec![busy(900)]), cloud("b", vec![busy(1_800)]));
    let since = tokio::time::Instant::now();
    let e = patiently(&order(&[&a, &b], |_| true), "hello").await.unwrap_err();
    assert!(e.retry_after == Some(Duration::from_secs(900)) && since.elapsed() < Duration::from_secs(1), "{e:?}");
}

/// The reviewer gives up sooner than a connection does, so nobody else would tell that the service hangs.
#[tokio::test(start_paused = true)]
async fn a_service_that_hangs_is_left_for_the_next_one() {
    use misan_harness::guard::{Case, Reviewer, Verdict};
    let hangs = |s: &Arc<Service>| *s.always.lock().unwrap() = Some(Does::Hangs);
    let case = Case {
        user_messages: vec!["do it".into()], earlier_calls: vec![], tool: "Bash".into(), input: json!({}), files: vec![], project: "p".into(),
        paths: vec![], effects: vec![], says: None, declined: vec![],
    };
    for a in [cloud("a", vec![]), local("a", vec![])] {
        hangs(&a);
        let b = cloud("b", vec![answers(says(r#"{"verdict": "allow", "reason": "fine"}"#))]);
        let one = order(&[&a, &b], |_| true);
        let reviewer = misan_harness::review::ModelReviewer::new(Arc::new(one));
        assert!(matches!(reviewer.review(&case).await, Some(Verdict::Failed(_))));
        assert!(matches!(reviewer.review(&case).await, Some(Verdict::Allow)));
        assert_eq!((a.asked(), b.asked()), (1, 1));
    }
    // What a model here takes to load, or a stop once there is something to read, says nothing against it.
    let slow = local("a", vec![Does::Hangs]);
    let talks = cloud("a", vec![Does::TalksOn]);
    for (a, seconds) in [(slow, 200), (talks, 900)] {
        let b = cloud("b", vec![]);
        let one = order(&[&a, &b], |_| true);
        assert!(tokio::time::timeout(Duration::from_secs(seconds), ask(&one, "hello")).await.is_err());
        assert_eq!(ask(&one, "hello").await.unwrap().text, "a");
    }
}

/// The budget looks at each request, so one that is too dear says nothing about the next one.
#[tokio::test]
async fn a_request_that_is_too_dear_blocks_no_smaller_one() {
    let home = tempfile::tempdir().unwrap();
    let (a, b, c) = (down("a", ErrorKind::Auth), cloud("b", vec![]), cloud("c", vec![]));
    let budget = Budget::open(&Database::open(testing::place(home.path())).unwrap(), &home.path().join("budget"), Money::cents(5_000), 0).unwrap();
    const CENT: u64 = 10_000_000_000;
    let paid = Paid::new("cloud", "b", b.clone(), budget, Price { input: CENT, cached: CENT, output: CENT }).holds(100_000).replies(100);
    let paid = Next { model: Arc::new(paid), service: Some("b".into()) };
    let one = Order::new(vec![next(&a), paid, next(&c)], |_| true).unwrap();
    assert!(ask(&one, "hello").await.is_err());
    let e = ask(&one, &"x".repeat(5_000)).await.unwrap_err();
    assert!(e.may_pass() && e.unread && e.message.contains("can cost"), "{e}");
    for _ in 0..2 {
        assert_eq!(ask(&one, "x").await.unwrap().text, "b");
    }
    assert_eq!((b.asked(), c.asked()), (2, 0));
}

/// Requests that were on their way together fail for one reason, so they count as one.
#[tokio::test(start_paused = true)]
async fn what_fails_together_counts_once() {
    let together = async |one: &Order| futures::join!(patiently(one, "1"), patiently(one, "2"), patiently(one, "3"));
    let (a, b) = (cloud("a", vec![busy(1); 3]), cloud("b", vec![]));
    let one = order(&[&a, &b], |_| true);
    let all = together(&one).await;
    assert!([all.0, all.1, all.2].into_iter().all(|r| r.unwrap().text == "a") && b.asked() == 0);

    let (a, b) = (cloud("a", vec![fails(ErrorKind::Connection); 3]), cloud("b", vec![]));
    let one = order(&[&a, &b], |_| true);
    let all = together(&one).await;
    assert!([all.0, all.1, all.2].into_iter().all(|r| r.unwrap().text == "b") && a.asked() == 3);
    tokio::time::sleep(RESTED).await;
    assert_eq!(patiently(&one, "hello").await.unwrap().text, "a");
}

/// Another agent, on another thread, can have its answer in between.
#[tokio::test]
async fn who_answered_is_known_even_if_another_request_ends_right_after() {
    let (a, b, c) = (down("a", ErrorKind::Connection), cloud("b", vec![answers(says("b")), fails(ErrorKind::Connection)]), cloud("c", vec![]));
    let one = order(&[&a, &b, &c], |_| true);
    ask(&one, "hello").await.unwrap_err();
    assert_eq!(ask(&one, "hello").await.unwrap().text, "b");
    let other = one.clone();
    let there = std::thread::spawn(move || {
        let run = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        run.block_on(async {
            ask(&other, "hello").await.unwrap_err();
            (ask(&other, "hello").await.unwrap().text, other.name().to_string())
        })
    });
    assert_eq!(there.join().unwrap(), ("c".into(), "c".into()));
    assert_eq!((one.name(), one.behind()), ("b", "b".into()));
}

/// What stands before the order sees one model, and by the time of the request it can be another. So the order looks by itself.
#[tokio::test]
async fn the_order_holds_its_own_models_to_the_switch() {
    let (b, a) = (cloud("b", vec![]), local("a", vec![]));
    let one = order(&[&b, &a], |_| true);
    let e = LocalOnly::default().hold(ask(&one, "hello")).await.unwrap_err();
    assert!(e.kind == ErrorKind::NotAllowed && b.asked() == 0 && a.asked() == 0, "{e}");
}
