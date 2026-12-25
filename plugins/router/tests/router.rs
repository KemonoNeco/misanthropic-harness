//! The router with made-up models and services, most of the time in real sessions with the real guard.

use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Compacting, Event, Listener, Summaries};
use misan_harness::guard::{Answer, Approver, Job, Question};
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Native, Reply, Request, Stop, ToolCall, ToolResult, Usage};
use misan_harness::plugin::{Called, Hooks, Plugin, Registry, Then};
use misan_harness::retry::Retries;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::Store;
use misan_harness::tools::{Access, Image, Output, Paths, Plan, Spec, Tool};
use misan_plugin_router::{choice, About, Budget, For, Level, Money, Options, Place, Price, Router, Rule, Sign, Tally, Tier};
use misan_testkit::{calls, says, Kit};
use serde_json::{json, Value};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Answers = dyn Fn(usize, &Sent) -> Result<Reply, ModelError> + Send + Sync;

/// What a model got.
#[derive(Clone)]
struct Sent {
    system: String,
    messages: Vec<Message>,
    max_output: Option<u32>,
}

impl Sent {
    fn text(&self) -> String {
        format!("{}{:?}", self.system, self.messages)
    }
}

/// A model that answers by a function of how often it was asked and what it got.
struct Fake {
    name: String,
    answers: Box<Answers>,
    sent: Mutex<Vec<Sent>>,
}

impl Fake {
    fn new(name: &str, answers: impl Fn(usize, &Sent) -> Result<Reply, ModelError> + Send + Sync + 'static) -> Arc<Fake> {
        Arc::new(Fake { name: name.into(), answers: Box::new(answers), sent: Mutex::default() })
    }
    fn saying(name: &str, text: &'static str) -> Arc<Fake> {
        Fake::new(name, move |_, _| Ok(counted(says(text))))
    }
    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }
    fn asked(&self) -> usize {
        self.sent.lock().unwrap().len()
    }
}

impl Model for Fake {
    fn name(&self) -> &str {
        &self.name
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let sent = Sent { system: r.system.into(), messages: r.messages.to_vec(), max_output: r.max_output };
        let n = {
            let mut all = self.sent.lock().unwrap();
            all.push(sent.clone());
            all.len() - 1
        };
        let reply = (self.answers)(n, &sent);
        if let Ok(r) = &reply {
            heard(&r.text);
        }
        Box::pin(async move { reply })
    }
}

/// The reply of a service that counts its tokens.
fn counted(r: Reply) -> Reply {
    Reply { usage: Usage { input: 100, cached: 0, output: 10 }, ..r }
}

fn down() -> Result<Reply, ModelError> {
    Err(ModelError::new(ErrorKind::Connection, "no answer"))
}

fn cloud(service: &str) -> Place {
    Place::Service(service.into())
}

const DEAR: Price = Price { input: 5_000_000, cached: 500_000, output: 25_000_000 };

fn local(model: &Arc<Fake>) -> Tier {
    Tier::new(About::new("local", Place::Here, 100_000, 1_000, Level::Medium), model.clone())
}

fn flagship(model: &Arc<Fake>) -> Tier {
    Tier::new(About::new("flagship", cloud("anthropic"), 200_000, 1_000, Level::Hard).price(DEAR).sees(), model.clone())
}

fn labels(answer: &'static str) -> (Arc<Fake>, Tier) {
    let small = Fake::saying("small", answer);
    (small.clone(), Tier::new(About::new("small", Place::Here, 100_000, 1_000, Level::Easy), small))
}

/// A folder for the project, one for the budget and one for saved sessions.
struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Home {
        let home = Home(tempfile::tempdir().unwrap());
        std::fs::create_dir(home.0.path().join("project")).unwrap();
        home
    }
    fn budget(&self, limit: Money) -> Budget {
        Budget::open(&self.0.path().join("budget"), limit, 0).unwrap()
    }
    fn router(&self, tiers: Vec<Tier>, options: Options) -> Router {
        Router::new(tiers, self.budget(Money::dollars(50)), options).unwrap()
    }
    fn file(&self, name: &str, text: &str) {
        std::fs::write(self.0.path().join("project").join(name), text).unwrap();
    }
    fn config(&self, router: &Router) -> Config {
        let settings = Settings::new(&self.0.path().join("project")).unwrap();
        let mut c = Config::new(Arc::new(router.clone()), settings, Arc::new(Never));
        c.skills.clear();
        c.options.retries = quick();
        c.plugins.push(Arc::new(router.clone()));
        c
    }
    async fn session(&self, router: &Router) -> Agent {
        session::start(self.config(router)).await.unwrap()
    }
}

fn quick() -> Retries {
    Retries { waits: vec![Duration::ZERO; 5], in_turn: 20 }
}

struct Never;

impl Approver for Never {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::No })
    }
}

async fn say(agent: &mut Agent, text: &str) -> Result<String, ModelError> {
    agent.say(text, &mut |_| {}).await.map(|e| format!("{e:?}"))
}

/// One request outside a session.
async fn ask(router: &Router, messages: &[Message], tools: &[Spec]) -> Result<Reply, ModelError> {
    router.reply(Request { system: "", tools, messages, max_output: None }, &mut |_: &str| {}).await
}

fn a_tool() -> Vec<Spec> {
    vec![Spec::new("T", "a tool", json!({"type": "object"}))]
}

fn user(text: &str) -> Message {
    Message::User(text.into())
}

/// A step in which a call failed, or gave this.
fn step(id: &str, text: &str, error: bool) -> [Message; 2] {
    let call = ToolCall { id: id.into(), name: "T".into(), input: json!({ "id": id }) };
    let result = ToolResult { id: id.into(), text: text.into(), error, images: vec![], loaded: vec![] };
    [Message::Assistant(Reply { calls: vec![call], stop: Stop::Tools, ..Reply::default() }), Message::Results(vec![result])]
}

fn went(router: &Router) -> Vec<String> {
    router.choices().iter().map(|c| c.tier.clone()).collect()
}

fn why(router: &Router) -> String {
    router.choices().last().unwrap().why.clone()
}

/// Counts how often it ran.
struct Counts(Arc<AtomicU32>, Spec);

impl Counts {
    fn plugin(ran: &Arc<AtomicU32>) -> Arc<dyn Plugin> {
        struct Adds(Arc<AtomicU32>);
        impl Plugin for Adds {
            fn name(&self) -> &str {
                "counts"
            }
            fn register(&self, to: &mut Registry) -> io::Result<()> {
                to.tool(Counts(self.0.clone(), Spec::new("Count", "Counts.", json!({"type": "object"}))));
                Ok(())
            }
        }
        Arc::new(Adds(ran.clone()))
    }
}

impl Tool for Counts {
    fn spec(&self) -> &Spec {
        &self.1
    }
    fn plan(&self, _: &Value, project: &Path) -> Result<Plan, String> {
        Ok(Access::Read(Paths::of(project, ["a.txt"])?).into())
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        Box::pin(async move { Output::ok(format!("ran {n}")) })
    }
}

// H1

#[tokio::test]
async fn h1_no_route_brings_content_to_a_service_that_may_not_see_it() {
    let home = Home::new();
    let sorts = Fake::saying("sorts", "code hard");
    let clouds = [Fake::saying("mid", "ok"), Fake::saying("top", "ok"), Fake::saying("claude-code", "ok")];
    let asked = Arc::new(Mutex::new(vec![]));
    let make = |local_answers: bool, rules: Vec<Rule>| {
        let own = Fake::new("own", move |_, _| if local_answers { Ok(says("ok")) } else { down() });
        let tier = |i: usize, name: &str, up_to| {
            Tier::new(About::new(name, cloud(&format!("s{i}")), 200_000, 1_000, up_to).price(DEAR).sees(), clouds[i].clone())
        };
        let tiers = vec![local(&own), tier(0, "mid", Level::Hard), tier(1, "top", Level::Hard), tier(2, "claude-code", Level::Hard)];
        let sorts = Tier::new(About::new("sorts", cloud("s9"), 100_000, 1_000, Level::Easy), sorts.clone());
        let heard = asked.clone();
        let options = Options::default().rules(rules).labels(sorts, Duration::from_secs(5)).may_see(move |a| {
            heard.lock().unwrap().push((a.tier.to_string(), a.for_label));
            *a.to == Place::Here || !format!("{}{:?}", a.request.system, a.request.messages).contains("PRIVATE")
        });
        (own, home.router(tiers, options))
    };
    let tools = a_tool();
    let private = || vec![user("Sort PRIVATE out.")];

    // When a task starts, by label and by a rule of the user.
    let (own, router) = make(true, vec![]);
    ask(&router, &private(), &tools).await.unwrap();
    // Beside a task, such as the reading of a page, and a summary of a conversation with it.
    ask(&router, &[user("The page: PRIVATE")], &[]).await.unwrap();
    let mut talk = private();
    talk.extend([Message::Assistant(says("done")), user("Sum it up.")]);
    ask(&router, &talk, &tools).await.unwrap();
    // Moving up after errors.
    let mut talk = private();
    talk.extend(["a", "b", "c"].into_iter().flat_map(|id| step(id, "no", true)));
    ask(&router, &talk, &tools).await.unwrap();
    // Content that only comes in later, once a service has the task.
    let mut talk = vec![user("Look at the folder.")];
    ask(&router, &talk, &tools).await.unwrap();
    assert_eq!(router.choices().last().unwrap().tier, "mid");
    talk.extend(step("d", "PRIVATE", false));
    ask(&router, &talk, &tools).await.unwrap();
    assert_eq!(router.choices().last().unwrap().tier, "local");
    assert_eq!(own.asked(), 5);
    // By the word of the user.
    router.pin(Some("claude-code")).unwrap();
    let e = ask(&router, &talk, &tools).await.unwrap_err();
    assert!(e.message.contains("claude-code may not see this") && !e.may_pass(), "{e}");
    let rule = Rule { tier: "top".into(), ..Rule::default() };
    let (_, router) = make(true, vec![rule]);
    ask(&router, &private(), &tools).await.unwrap_err();
    // When the model on this computer fails, it does not go out either.
    let (_, router) = make(false, vec![]);
    for _ in 0..4 {
        assert_eq!(ask(&router, &private(), &tools).await.unwrap_err().kind, ErrorKind::Connection);
    }

    let all: Vec<_> = clouds.iter().chain([&sorts]).flat_map(|m| m.sent()).collect();
    assert!(all.iter().all(|s| !s.text().contains("PRIVATE")));
    // The one task without private content went out, once to be sorted and once to be done.
    assert_eq!(all.len(), 2);
    let asked = asked.lock().unwrap();
    for name in ["local", "mid", "top", "claude-code"] {
        assert!(asked.iter().any(|(tier, label)| tier == name && !label), "{name} was not asked about");
    }
    assert!(asked.iter().any(|(tier, label)| tier == "sorts" && *label));
    drop(asked);
    // What does not go through the router can be asked about in the same way.
    assert!(!router.may_see(&cloud("anthropic"), "PRIVATE") && router.may_see(&cloud("anthropic"), "public"));
}

#[tokio::test]
async fn h1_nothing_leaves_this_computer_unless_the_program_allows_it() {
    let home = Home::new();
    let (own, top, sorts) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"), Fake::saying("sorts", "code hard"));
    let sorter = Tier::new(About::new("sorts", cloud("s"), 100_000, 1_000, Level::Easy), sorts.clone());
    let router = home.router(vec![local(&own), flagship(&top)], Options::default().labels(sorter, Duration::from_secs(5)));
    let mut agent = home.session(&router).await;
    say(&mut agent, "Do something hard.").await.unwrap();
    router.sign(Sign::Loop);
    say(&mut agent, "Go on.").await.unwrap();
    assert_eq!((own.asked(), top.asked(), sorts.asked()), (2, 0, 0));
}

#[tokio::test]
async fn h1_a_session_that_read_a_private_file_goes_on_here() {
    let home = Home::new();
    home.file("notes.txt", "PRIVATE");
    let top = Fake::new("top", |_, _| Ok(counted(calls(&[("Read", json!({"file_path": "notes.txt"}))]))));
    let own = Fake::saying("own", "done");
    let may = |a: &misan_plugin_router::Asked| *a.to == Place::Here || !format!("{:?}", a.request.messages).contains("PRIVATE");
    let router = home.router(vec![local(&own), flagship(&top)], Options::default().may_see(may));
    let mut agent = home.session(&router).await;
    assert!(say(&mut agent, "Read my notes.").await.unwrap().contains("done"));
    assert_eq!((top.asked(), own.asked()), (1, 1));
    assert!(own.sent()[0].text().contains("PRIVATE") && !top.sent()[0].text().contains("PRIVATE"));
}

// H3

#[tokio::test]
async fn h3_if_a_model_fails_the_next_one_goes_on_and_no_finished_call_runs_again() {
    let home = Home::new();
    home.file("a.txt", "a");
    let native = |r: Reply, model: &str| Reply {
        native: Some(Native { format: "f".into(), model: model.into(), value: json!("thoughts") }),
        ..counted(r)
    };
    let own = Fake::new("own", move |n, _| if n < 2 { Ok(native(calls(&[("Count", json!({"n": n}))]), "same")) } else { down() });
    // It has the same name at its service, but is another one.
    let top = Fake::new("same", move |n, _| Ok(native(if n == 0 { calls(&[("Count", json!({"n": 9}))]) } else { says("done") }, "same")));
    let (_, small) = labels("code easy");
    let options = Options::default().labels(small, Duration::from_secs(5)).may_see(|_| true);
    let router = home.router(vec![local(&own), flagship(&top)], options);
    let ran = Arc::new(AtomicU32::new(0));
    let mut config = home.config(&router);
    config.plugins.push(Counts::plugin(&ran));
    let mut agent = session::start(config).await.unwrap();
    assert!(say(&mut agent, "Count.").await.unwrap().contains("done"));

    assert_eq!(ran.load(Ordering::SeqCst), 3);
    assert_eq!((own.asked(), top.asked()), (4, 2));
    // The next one has all results, and each call has one.
    let first = &top.sent()[0];
    let results = |s: &Sent| -> Vec<String> {
        let all = s.messages.iter().filter_map(|m| if let Message::Results(r) = m { Some(r.clone()) } else { None });
        all.flatten().map(|r| r.text).collect()
    };
    assert_eq!(results(first), ["ran 1", "ran 2"]);
    // A native part only goes back to the model that made it, under the name that this one knows.
    let natives = |s: &Sent| -> Vec<Option<String>> {
        let all = s.messages.iter().filter_map(|m| if let Message::Assistant(r) = m { Some(r.native.clone()) } else { None });
        all.map(|n| n.map(|n| n.model)).collect()
    };
    assert_eq!(natives(first), [None, None]);
    assert_eq!(natives(&own.sent()[1]), [Some("same".to_string())]);
    assert_eq!(natives(&top.sent()[1]), [None, None, Some("same".to_string())]);
    assert_eq!(went(&router), ["local", "flagship"]);
    assert!(why(&router).contains("local failed: it could not be reached"), "{}", why(&router));
    // It keeps the task.
    say(&mut agent, "And now?").await.unwrap();
    assert_eq!((own.asked(), top.asked()), (4, 3));
}

#[tokio::test]
async fn h3_a_model_that_answers_too_late_has_failed_and_one_that_is_too_small_has_not() {
    let home = Home::new();
    for (kind, text, asked) in [
        (ErrorKind::Service, "500: context deadline exceeded", (2, 1)),
        (ErrorKind::Service, "504: upstream took too long to respond", (2, 1)),
        (ErrorKind::RateLimit, "429: Request too large for this model: tokens per min", (2, 1)),
        (ErrorKind::Rejected, "408: context deadline exceeded", (1, 1)),
        // The agent sums up when it hears this.
        (ErrorKind::Rejected, "400: the request exceeds the available context size", (1, 0)),
    ] {
        let own = Fake::new("own", move |_, _| Err(ModelError::new(kind, text)));
        let top = Fake::saying("top", "ok");
        let options = Options::default().labels(labels("code easy").1, Duration::from_secs(5)).may_see(|_| true);
        let router = home.router(vec![local(&own), flagship(&top)], options);
        for _ in 0..2 {
            // The agent asks again by itself if that may help.
            match ask(&router, &[user("Fix it.")], &a_tool()).await {
                Err(e) if e.may_pass() => {}
                _ => break,
            }
        }
        assert_eq!((own.asked(), top.asked()), asked, "{text}");
    }
}

#[tokio::test]
async fn h3_requests_that_fail_at_the_same_time_count_as_one_failure() {
    /// Lets the first two requests wait for each other, and then fails both.
    struct Together(tokio::sync::Barrier, AtomicU32);
    impl Model for Together {
        fn name(&self) -> &str {
            "together"
        }
        fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            Box::pin(async {
                if self.1.fetch_add(1, Ordering::SeqCst) < 2 {
                    self.0.wait().await;
                    return down();
                }
                Ok(says("ok"))
            })
        }
    }
    let home = Home::new();
    let own = Arc::new(Together(tokio::sync::Barrier::new(2), AtomicU32::new(0)));
    let tier = Tier::new(About::new("local", Place::Here, 100_000, 1_000, Level::Medium), own.clone());
    let top = Fake::saying("top", "ok");
    let options = Options::default().labels(labels("code easy").1, Duration::from_secs(5)).may_see(|_| true);
    let router = home.router(vec![tier, flagship(&top)], options);
    let (tools, tasks) = (a_tool(), [[user("Look here.")], [user("Look there.")]]);
    let (a, b) = tokio::join!(ask(&router, &tasks[0], &tools), ask(&router, &tasks[1], &tools));
    assert!(a.unwrap_err().may_pass() && b.unwrap_err().may_pass());
    for task in &tasks {
        ask(&router, task, &tools).await.unwrap();
    }
    assert_eq!((own.1.load(Ordering::SeqCst), top.asked()), (4, 0));
}

/// Says something and then breaks off.
struct Breaks;

impl Model for Breaks {
    fn name(&self) -> &str {
        "breaks"
    }
    fn reply<'a>(&'a self, _: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        heard("half a rep");
        Box::pin(async { Err(ModelError::new(ErrorKind::Auth, "the account ran out")) })
    }
}

#[tokio::test]
async fn h3_the_start_of_a_reply_that_broke_off_is_not_mixed_with_the_next_one() {
    let home = Home::new();
    let top = Fake::saying("top", "whole");
    let own = Tier::new(About::new("local", Place::Here, 100_000, 1_000, Level::Hard), Arc::new(Breaks));
    let (_, small) = labels("code easy");
    let router = home.router(vec![own, flagship(&top)], Options::default().labels(small, Duration::from_secs(5)).may_see(|_| true));
    let restarts = Arc::new(AtomicU32::new(0));
    let mut config = home.config(&router);
    let count = restarts.clone();
    config.options.events = Some(Listener::new(move |e| {
        if matches!(e, Event::Restarted { .. }) {
            count.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let mut agent = session::start(config).await.unwrap();
    assert!(say(&mut agent, "Hello.").await.unwrap().contains("whole"));
    assert_eq!((restarts.load(Ordering::SeqCst), top.asked()), (1, 1));
}

#[tokio::test]
async fn a_reply_that_was_stopped_for_safety_goes_to_no_other_model() {
    let home = Home::new();
    let own = Fake::new("own", |_, _| Ok(Reply { stop: Stop::Refused("no".into()), ..Reply::default() }));
    let top = Fake::saying("top", "ok");
    let (_, small) = labels("code easy");
    let router = home.router(vec![local(&own), flagship(&top)], Options::default().labels(small, Duration::from_secs(5)).may_see(|_| true));
    let reply = ask(&router, &[user("a")], &a_tool()).await.unwrap();
    assert_eq!((reply.stop, top.asked()), (Stop::Refused("no".into()), 0));
}

// H4

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h4_no_request_goes_out_that_could_pass_the_limit_also_with_several_sessions_at_once() {
    /// Charges the most that it could for each request, tells the tokens of some of them, and lets some fail.
    struct Service {
        bill: Mutex<Money>,
        asked: AtomicU32,
    }
    const TOKEN: u64 = 1_000_000;
    impl Model for Service {
        fn name(&self) -> &str {
            "service"
        }
        fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            let output = u64::from(r.max_output.expect("a limit for the reply"));
            // As many tokens as there can be: one for each byte.
            let input = r.messages.iter().map(|m| if let Message::User(t) = m { t.len() as u64 } else { 0 }).sum();
            let usage = Usage { input, cached: 0, output };
            {
                let mut bill = self.bill.lock().unwrap();
                *bill = [*bill, Price { input: TOKEN, cached: TOKEN, output: TOKEN }.of(usage)].into_iter().sum();
            }
            let n = self.asked.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(2)).await;
                match n % 4 {
                    0 => Err(ModelError::new(ErrorKind::Service, "failed")),
                    1 => Ok(Reply { usage: Usage::default(), ..says("no count") }),
                    2 => std::future::pending().await,
                    _ => Ok(Reply { usage, ..says("ok") }),
                }
            })
        }
    }
    let home = Home::new();
    let service = Arc::new(Service { bill: Mutex::default(), asked: AtomicU32::new(0) });
    let limit = Money::cents(50);
    let mut sessions = vec![];
    for s in 0..6 {
        // Each has a connection of its own to the files, like another program.
        let budget = home.budget(limit);
        let price = Price { input: TOKEN, cached: TOKEN, output: TOKEN };
        let about = About::new("paid", cloud("s"), 100_000, 10_000, Level::Hard).price(price);
        let router = Router::new(vec![Tier::new(about, service.clone())], budget, Options::default().may_see(|_| true)).unwrap();
        sessions.push(tokio::spawn(async move {
            let mut stopped = 0;
            for n in 0..12 {
                let messages = [user(&format!("{s} {n} {}", "x".repeat(5_000)))];
                // Some requests are given up in the middle.
                let one = tokio::time::timeout(Duration::from_millis(400), ask(&router, &messages, &[]));
                stopped += matches!(one.await, Ok(Err(e)) if e.kind == ErrorKind::RateLimit) as u32;
            }
            stopped
        }));
    }
    let mut stopped = 0;
    for s in sessions {
        stopped += s.await.unwrap();
    }
    let (bill, month) = (*service.bill.lock().unwrap(), home.budget(limit).this_month().unwrap());
    assert!(bill <= limit, "the service wants {bill}");
    assert!(bill <= month.spent() && month.spent() <= limit, "{month}");
    // It was used, and it did run out.
    assert!(bill > Money::cents(25) && stopped > 0, "{bill}, {stopped}");
}

#[tokio::test]
async fn h4_a_reply_is_never_unlimited_and_a_month_without_money_goes_on_here() {
    let home = Home::new();
    let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
    let tiers = || vec![local(&own), flagship(&top)];
    let open = |limit| Router::new(tiers(), home.budget(limit), Options::default().may_see(|_| true)).unwrap();
    let ask_for = |max_output| Request { system: "", tools: &[], messages: &[], max_output };
    let router = open(Money::dollars(1));
    for most in [None, Some(50), Some(1_000_000)] {
        router.reply(ask_for(most), &mut |_: &str| {}).await.unwrap();
    }
    assert_eq!(top.sent().iter().map(|s| s.max_output).collect::<Vec<_>>(), [Some(1_000), Some(50), Some(1_000)]);
    let router = open(Money::cents(1));
    ask(&router, &[user("a")], &a_tool()).await.unwrap();
    assert_eq!((own.asked(), top.asked()), (1, 3));
    assert!(why(&router).contains("are left of the $0.01"), "{}", why(&router));
    // With the paid one alone, nothing goes out, and nobody waits for the next month.
    router.pin(Some("flagship")).unwrap();
    let e = ask(&router, &[user("a")], &a_tool()).await.unwrap_err();
    assert!(e.kind == ErrorKind::RateLimit && e.retry_after > Some(Duration::ZERO), "{e:?}");
    assert_eq!(top.asked(), 3);
}

#[tokio::test]
async fn a_request_that_failed_keeps_its_highest_price_unless_the_user_knows_better() {
    for charges in [true, false] {
        let home = Home::new();
        let busy = Fake::new("top", |n, _| Err(ModelError::new(if n == 0 { ErrorKind::RateLimit } else { ErrorKind::Service }, "x")));
        let mut tier = flagship(&busy);
        tier.about.charges_refused = charges;
        let router = home.router(vec![tier], Options::default().may_see(|_| true));
        ask(&router, &[user("a")], &[]).await.unwrap_err();
        assert_eq!(router.budget().this_month().unwrap().spent().is_zero(), !charges);
        // What broke off counts in any case.
        ask(&router, &[user("a")], &[]).await.unwrap_err();
        assert!(!router.budget().this_month().unwrap().spent().is_zero());
    }
}

// H5, as far as a test can show it

#[tokio::test]
async fn h5_the_month_shows_what_each_model_cost() {
    let home = Home::new();
    let million = |r: Reply| Reply { usage: Usage { input: 100_000, cached: 60_000, output: 1_000 }, ..r };
    let (own, top) = (Fake::new("own", move |_, _| Ok(million(says("ok")))), Fake::new("top", move |_, _| Ok(million(says("ok")))));
    let router = home.router(vec![local(&own), flagship(&top)], Options::default().may_see(|_| true));
    for name in ["local", "flagship", "flagship"] {
        router.pin(Some(name)).unwrap();
        ask(&router, &[user("a")], &a_tool()).await.unwrap();
    }
    let month = router.budget().this_month().unwrap();
    // 40,000 new tokens for $0.20, 60,000 from the cache for $0.03, and 1,000 out for $0.025.
    assert_eq!(month.models["flagship"].cost, Money::micros(2 * 255_000));
    assert_eq!((month.models["local"].cost, month.models["local"].requests), (Money::default(), 1));
    assert_eq!(month.as_if(&DEAR), Money::micros(3 * 255_000));
    assert!(month.to_string().contains("- flagship (anthropic): $0.51 for 2 requests"), "{month}");
}

// H7

#[tokio::test]
async fn h7_each_choice_says_the_rule_or_the_numbers_and_the_user_can_overrule_it() {
    let home = Home::new();
    let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
    let (small, sorts) = labels("code easy");
    let rules = vec![Rule { tier: "flagship".into(), words: vec!["contract".into()], ..Rule::default() }];
    let options = Options::default().rules(rules).labels(sorts, Duration::from_secs(5)).may_see(|_| true);
    let router = home.router(vec![local(&own), flagship(&top)], options);
    let mut agent = home.session(&router).await;
    say(&mut agent, "Read this contract.").await.unwrap();
    assert_eq!((why(&router).as_str(), small.asked()), ("your rule 1 for tasks with \"contract\"", 0));
    say(&mut agent, "What time is it?").await.unwrap();
    assert_eq!(why(&router), "small calls it code/easy");
    router.pin(Some("flagship")).unwrap();
    say(&mut agent, "Rename the file.").await.unwrap();
    assert_eq!(why(&router), "you chose it for everything");
    router.pin(None).unwrap();
    say(&mut agent, "Rename it again.").await.unwrap();
    assert_eq!(went(&router), ["flagship", "local", "flagship", "local"]);
    assert!(router.pin(Some("other")).is_err());

    // It is written down for all sessions, with nothing of the tasks but the word of the rule.
    let all = choice::all(router.budget()).unwrap();
    assert_eq!(all, router.choices());
    assert!(all.iter().all(|c| c.task == For::User && c.session.is_some() && !c.at.is_empty()));
    let text = std::fs::read_to_string(router.budget().folder().join("routes.jsonl")).unwrap();
    assert!(!text.contains("Rename") && !text.contains("Read this"), "{text}");
}

#[tokio::test]
async fn h7_a_task_goes_to_the_stronger_model_when_the_label_leaves_doubt() {
    let home = Home::new();
    let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
    let tiers = || vec![local(&own), flagship(&top)];
    let about = || About::new("small", Place::Here, 100_000, 1_000, Level::Easy);
    let limit = Duration::from_secs(20);
    let by = |answer: fn() -> Result<Reply, ModelError>| Options::default().labels(Tier::new(about(), Fake::new("small", move |_, _| answer())), limit);
    let cases = [
        (by(|| Ok(says("code medium"))), "local", "calls it code/medium"),
        (by(|| Ok(says("code hard"))), "flagship", "calls it code/hard"),
        (by(|| Ok(says("unsure"))), "flagship", "was not sure"),
        (by(|| Ok(says("easy, I guess"))), "flagship", "was not sure"),
        // There is nothing before it.
        (by(|| Ok(says("same"))), "flagship", "was not sure"),
        (by(down), "flagship", "small failed"),
        (Options::default(), "flagship", "no model sorts the tasks"),
    ];
    for (options, tier, why) in cases {
        let c = home.router(tiers(), options.may_see(|_| true)).try_out("Do it.").await;
        assert!(c.tier == tier && c.why.contains(why), "{c}");
    }
    struct Hangs;
    impl Model for Hangs {
        fn name(&self) -> &str {
            "hangs"
        }
        fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            Box::pin(std::future::pending())
        }
    }
    let hangs = Tier::new(about(), Arc::new(Hangs));
    let router = home.router(tiers(), Options::default().labels(hangs, Duration::from_millis(50)).may_see(|_| true));
    assert!(router.try_out("a").await.why.contains("small took too long"));
    assert!(router.try_out("b").await.why.contains("a short time ago"));
    assert_eq!((own.asked(), top.asked()), (0, 0));
}

#[tokio::test]
async fn h7_outcomes_count_from_30_tasks_on_and_give_their_numbers() {
    let home = Home::new();
    let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
    for (label, known, wrong, tier) in [
        ("code easy", 29, 29, "local"),
        ("code easy", 30, 7, "flagship"),
        ("code easy", 30, 6, "local"),
        ("code hard", 29, 0, "flagship"),
        ("code hard", 30, 0, "local"),
    ] {
        let of = move |kind: &str, tier: &str| match (kind, tier) {
            ("code/easy" | "code/hard", "local") => Tally { known, wrong },
            _ => Tally::default(),
        };
        let options = Options::default().labels(labels(label).1, Duration::from_secs(5)).outcomes(of).may_see(|_| true);
        let c = home.router(vec![local(&own), flagship(&top)], options).try_out("Do it.").await;
        assert_eq!(c.tier, tier, "{c}");
        let moved = c.why.contains(&format!("{wrong} of {known} such tasks went wrong with local"));
        assert_eq!(moved, matches!((known, wrong), (30, 7 | 0)), "{c}");
    }
}

// H8

/// What the calls gave, and the tools of the last request, whether the conversation was summed up or not.
#[derive(Clone, Default)]
struct Heeds {
    results: Arc<Mutex<Vec<(String, bool)>>>,
    tools: Arc<Mutex<Vec<String>>>,
}

impl Plugin for Heeds {
    fn name(&self) -> &str {
        "heeds"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.hooks(self.clone());
        Ok(())
    }
}

impl Hooks for Heeds {
    fn after_call<'a>(&'a self, c: &'a Called<'a>) -> BoxFuture<'a, Then> {
        self.results.lock().unwrap().push((c.output.into(), c.error));
        Box::pin(async { Then::GoOn })
    }
}

struct Heeded(Arc<dyn Model>, Heeds);

impl Model for Heeded {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        *self.1.tools.lock().unwrap() = r.tools.iter().map(|t| t.name.clone()).collect();
        self.0.reply(r, heard)
    }
}

#[tokio::test]
async fn h8_no_route_changes_what_the_guard_asks_and_refuses() {
    let script = || {
        let write = calls(&[("Write", json!({"file_path": "../a.txt", "content": "x"}))]);
        let fine = calls(&[("Read", json!({"file_path": "b.txt"}))]);
        let key = calls(&[("Read", json!({"file_path": ".env"}))]);
        let denied = calls(&[("Bash", json!({"command": "echo hi"}))]);
        let count = |n| calls(&[("Count", json!({ "n": n }))]);
        [count(1), count(2), count(3), write.clone(), write, key, denied, fine]
    };
    let mut runs = vec![];
    for route in ["none", "local", "flagship", "moves"] {
        let budget = tempfile::tempdir().unwrap();
        let folder = budget.path().to_path_buf();
        let heeds = Heeds::default();
        let sums = Fake::saying("sums", "SUMMARY");
        let (heeds_too, sums_too) = (heeds.clone(), sums.clone());
        let change = move |mut c: Config| {
            c.model = Arc::new(Heeded(c.model, heeds_too.clone()));
            c.plugins.push(Arc::new(heeds_too.clone()));
            // One of its own, so that the script goes on where it was.
            c.summaries = Some(Summaries { model: sums_too.clone(), fall_back: false });
            c.settings = c.settings.deny("Bash").unwrap();
            if route == "none" {
                return c;
            }
            let tier = |name, place, level| Tier::new(About::new(name, place, 200_000, 1_000, level), c.model.clone());
            let tiers = vec![tier("local", Place::Here, Level::Medium), tier("flagship", cloud("s"), Level::Hard)];
            let options = Options::default().labels(labels("code easy").1, Duration::from_secs(5)).may_see(|_| true);
            // The first three calls count as failed checks, so that the calls to ask about come from the other model.
            let options = options.checks(|c| (c.tool == "Count").then_some(false));
            let router = Router::new(tiers, Budget::open(&folder, Money::dollars(1), 0).unwrap(), options).unwrap();
            if route != "moves" {
                router.pin(Some(route)).unwrap();
            }
            c.model = Arc::new(router.clone());
            c.plugins.push(Arc::new(router));
            c
        };
        let ran = Arc::new(AtomicU32::new(0));
        let kit = Kit::with(move || Counts::plugin(&ran), change);
        kit.file(".env", "KEY=1");
        kit.file("b.txt", "fine");
        let run = kit.run(script(), [Answer::No]).await;
        let asked: Vec<_> = run.asked.iter().map(|q| (q.tool.clone(), q.input.clone())).collect();
        let (results, tools) = (heeds.results.lock().unwrap().clone(), heeds.tools.lock().unwrap().clone());
        // The move went through a summary.
        assert_eq!(sums.asked(), (route == "moves") as usize);
        assert_eq!(results.iter().map(|r| r.1).collect::<Vec<_>>(), [false, false, false, true, true, true, true, false], "{results:?}");
        assert!(asked.len() == 2 && !kit.project().join("../a.txt").exists(), "{asked:?}");
        let went = choice::all(&Budget::open(budget.path(), Money::dollars(1), 0).unwrap()).unwrap();
        let went: Vec<_> = went.iter().map(|c| c.tier.as_str()).collect();
        match route {
            "none" => assert!(went.is_empty()),
            "moves" => assert_eq!(went, ["local", "flagship"]),
            one => assert_eq!(went, [one]),
        }
        runs.push((asked, results, tools));
    }
    assert!(runs.iter().all(|r| *r == runs[0]), "{runs:#?}");
}

// Moving up

#[tokio::test]
async fn a_stronger_model_goes_on_after_errors_a_loop_failed_checks_or_a_correction() {
    let home = Home::new();
    let make = |options: Options| {
        let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
        let options = options.labels(labels("code easy").1, Duration::from_secs(5)).may_see(|_| true);
        home.router(vec![local(&own), flagship(&top)], options)
    };
    let tools = a_tool();
    // Three failed steps, but not two.
    let router = make(Options::default());
    let mut talk = vec![user("Fix it.")];
    for id in ["a", "b", "c"] {
        ask(&router, &talk, &tools).await.unwrap();
        talk.extend(step(id, "no", true));
    }
    assert_eq!(went(&router), ["local"]);
    ask(&router, &talk, &tools).await.unwrap();
    assert_eq!(went(&router), ["local", "flagship"]);
    assert_eq!(why(&router), "it goes on from local, since the last 3 steps failed");
    // The same three times.
    let router = make(Options::default());
    let mut talk = vec![user("Fix it.")];
    ask(&router, &talk, &tools).await.unwrap();
    talk.extend((0..3).flat_map(|_| step("a", "x", false)));
    ask(&router, &talk, &tools).await.unwrap();
    assert_eq!(went(&router), ["local", "flagship"]);

    // The other signs come through a session.
    let router = make(Options::default().corrects(|t| t.starts_with("No,")));
    let mut agent = home.session(&router).await;
    say(&mut agent, "Fix it.").await.unwrap();
    say(&mut agent, "No, the other one.").await.unwrap();
    assert_eq!((went(&router).last().unwrap().as_str(), why(&router).as_str()), ("flagship", "it goes on from local, since you corrected it"));
    say(&mut agent, "Thanks. Rename it.").await.unwrap();
    assert_eq!(went(&router).last().unwrap(), "local");
    router.sign(Sign::Loop);
    say(&mut agent, "Go on.").await.unwrap();
    assert_eq!(why(&router), "it goes on from local, since it went in circles");

    let own = Fake::new("own", |n, _| Ok(if n < 9 { calls(&[("Count", json!({ "n": n }))]) } else { says("ok") }));
    let top = Fake::saying("top", "ok");
    let options = Options::default().checks(|c| (c.tool == "Count").then_some(false));
    let options = options.labels(labels("code easy").1, Duration::from_secs(5)).may_see(|_| true);
    let router = home.router(vec![local(&own), flagship(&top)], options);
    home.file("a.txt", "a");
    let mut config = home.config(&router);
    config.plugins.push(Counts::plugin(&Arc::default()));
    let mut agent = session::start(config).await.unwrap();
    say(&mut agent, "Test it.").await.unwrap();
    // The fourth time, it was asked for the summary, which it did not give.
    assert_eq!((sums_up(&own), own.asked() - sums_up(&own), top.asked()), (1, 3, 1));
    assert_eq!(why(&router), "it goes on from local, since its checks kept failing");
}

/// How often a model was asked to sum up the conversation.
fn sums_up(model: &Fake) -> usize {
    model.sent().iter().filter(|s| asks_for_summary(s)).count()
}

fn asks_for_summary(s: &Sent) -> bool {
    matches!(s.messages.last(), Some(Message::User(t)) if t.starts_with("Sum up this conversation"))
}

#[tokio::test]
async fn a_stronger_model_goes_on_from_a_summary_by_the_one_before() {
    let home = Home::new();
    for sign in ["steps", "checks", "loop", "correction", "by the user"] {
        let own = Fake::new("own", move |n, s| {
            Ok(match sign {
                _ if asks_for_summary(s) => says("SUMMARY"),
                "steps" => calls(&[("Read", json!({"file_path": format!("gone{n}.txt")}))]),
                "checks" => calls(&[("Count", json!({ "n": n }))]),
                _ => says("WHOLE"),
            })
        });
        let top = Fake::saying("top", "ok");
        let options = Options::default().labels(labels("code easy").1, Duration::from_secs(5)).may_see(|_| true);
        let options = options.checks(|c| (c.tool == "Count").then_some(false)).corrects(|t| t.starts_with("No,"));
        let router = home.router(vec![local(&own), flagship(&top)], options);
        home.file("a.txt", "a");
        let mut config = home.config(&router);
        config.plugins.push(Counts::plugin(&Arc::default()));
        let mut agent = session::start(config).await.unwrap();
        say(&mut agent, "Fix it.").await.unwrap();
        match sign {
            "correction" => drop(say(&mut agent, "No, the other one.").await.unwrap()),
            "loop" | "by the user" => {
                router.sign(Sign::Loop);
                if sign == "by the user" {
                    assert_eq!(agent.compact("").await, Compacting::Done);
                    assert_eq!((sums_up(&own), top.asked()), (1, 0));
                }
                say(&mut agent, "Go on.").await.unwrap();
            }
            _ => {}
        }
        // The one that had the task wrote the summary, and the stronger one only got that.
        assert_eq!((sums_up(&own), sums_up(&top), top.asked()), (1, 0, 1), "{sign}");
        let got = &top.sent()[0];
        let whole = got.messages.iter().any(|m| matches!(m, Message::Assistant(_) | Message::Results(_)));
        assert!(!whole && got.text().contains("SUMMARY") && got.text().contains("Fix it."), "{sign}: {}", got.text());
        assert_eq!(went(&router), ["local", "flagship"], "{sign}");
    }
}

#[tokio::test]
async fn without_a_summary_the_stronger_model_gets_everything_and_none_is_made_in_vain() {
    let home = Home::new();
    for (gives, may) in [(false, true), (true, false)] {
        let own = Fake::new("own", move |_, s| {
            let refused = Reply { stop: Stop::Refused("no".into()), ..Reply::default() };
            Ok(if asks_for_summary(s) && !gives { refused } else { says("WHOLE") })
        });
        let top = Fake::saying("top", "ok");
        let options = Options::default().labels(labels("code easy").1, Duration::from_secs(5));
        let router = home.router(vec![local(&own), flagship(&top)], options.may_see(move |a| may || *a.to == Place::Here));
        let mut agent = home.session(&router).await;
        say(&mut agent, "Fix it.").await.unwrap();
        router.sign(Sign::Loop);
        say(&mut agent, "Go on.").await.unwrap();
        assert_eq!((sums_up(&own), top.asked()), (may as usize, may as usize));
        assert!(!agent.is_summed_up());
        assert!(top.sent().iter().all(|s| s.text().contains("WHOLE")));
    }
}

#[tokio::test]
async fn a_later_summary_goes_to_the_one_that_has_the_task_and_starts_no_task_of_its_own() {
    let home = Home::new();
    let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
    let (small, sorts) = labels("code easy");
    let router = home.router(vec![local(&own), flagship(&top)], Options::default().labels(sorts, Duration::from_secs(5)).may_see(|_| true));
    let mut agent = home.session(&router).await;
    say(&mut agent, "Fix it.").await.unwrap();
    for _ in 0..2 {
        assert_eq!(agent.compact("").await, Compacting::Done);
        agent.go_on(&mut |_| {}).await.unwrap();
    }
    assert_eq!((small.asked(), sums_up(&own), top.asked()), (1, 2, 0));
    assert_eq!(went(&router), ["local"]);
}

#[tokio::test]
async fn a_rule_or_a_choice_of_the_user_keeps_a_task_where_it_is() {
    let home = Home::new();
    for others_too in [false, true] {
        let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
        let rule = Rule { tier: "local".into(), others_too, ..Rule::default() };
        let router = home.router(vec![local(&own), flagship(&top)], Options::default().rules(vec![rule]).may_see(|_| true));
        let mut agent = home.session(&router).await;
        say(&mut agent, "Fix it.").await.unwrap();
        router.sign(Sign::Loop);
        agent.go_on(&mut |_| {}).await.unwrap();
        assert_eq!(top.asked(), others_too as usize);
        router.pin(Some("local")).unwrap();
        router.sign(Sign::Loop);
        agent.go_on(&mut |_| {}).await.unwrap();
        assert_eq!(top.asked(), others_too as usize);
    }
}

#[tokio::test]
async fn a_rule_also_keeps_what_goes_on_with_its_task() {
    let home = Home::new();
    let rule = || Rule { tier: "local".into(), words: vec!["contract".into()], ..Rule::default() };
    let make = |label: Option<&'static str>| {
        let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
        let mut options = Options::default().rules(vec![rule()]).may_see(|_| true).corrects(|t| t.starts_with("No,"));
        if let Some(label) = label {
            options = options.labels(labels(label).1, Duration::from_secs(5));
        }
        (home.router(vec![local(&own), flagship(&top)], options), top)
    };
    for label in [None, Some("same"), Some("unsure")] {
        let (router, top) = make(label);
        let mut agent = home.session(&router).await;
        for text in ["Check my contract.", "Yes, go ahead.", "No, that is wrong.", "And the end?"] {
            say(&mut agent, text).await.unwrap();
            router.sign(Sign::Loop);
        }
        agent.go_on(&mut |_| {}).await.unwrap();
        // A sub-agent works on the same task.
        ask(&router, &[user("Look at page 3.")], &a_tool()).await.unwrap();
        assert_eq!(top.asked(), 0, "{label:?}");
        assert_eq!(why(&router), "your rule for the task that it is part of");
        assert!(router.choices()[1].why.contains("your rule for the task before"));
    }
    // It also holds if the user had chosen a model for everything meanwhile.
    let (router, top) = make(None);
    let mut agent = home.session(&router).await;
    router.pin(Some("local")).unwrap();
    say(&mut agent, "Check my contract.").await.unwrap();
    router.pin(None).unwrap();
    say(&mut agent, "Yes, go ahead.").await.unwrap();
    assert_eq!(top.asked(), 0);
    // What is clearly another task is free of it.
    let (router, top) = make(Some("code hard"));
    let mut agent = home.session(&router).await;
    say(&mut agent, "Check my contract.").await.unwrap();
    say(&mut agent, "Find the bug.").await.unwrap();
    assert_eq!((top.asked(), why(&router).as_str()), (1, "small calls it code/hard"));
}

#[tokio::test]
async fn trouble_with_a_model_that_the_user_chose_moves_no_later_task() {
    let home = Home::new();
    let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
    let options = Options::default().labels(labels("code easy").1, Duration::from_secs(5)).may_see(|_| true);
    let options = options.corrects(|t| t.starts_with("No,"));
    let router = home.router(vec![local(&own), flagship(&top)], options);
    let mut agent = home.session(&router).await;
    say(&mut agent, "Fix it.").await.unwrap();
    // What went wrong right before the choice is settled by it.
    router.sign(Sign::Loop);
    router.pin(Some("local")).unwrap();
    router.sign(Sign::Loop);
    say(&mut agent, "No, the other one.").await.unwrap();
    router.pin(None).unwrap();
    say(&mut agent, "What time is it?").await.unwrap();
    assert_eq!((top.asked(), why(&router).as_str()), (0, "small calls it code/easy"));
}

// What a model can take

#[tokio::test]
async fn pictures_go_to_a_model_that_sees_and_are_left_out_for_one_that_does_not() {
    let home = Home::new();
    let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
    let options = |may: bool| Options::default().labels(labels("code easy").1, Duration::from_secs(5)).may_see(move |a| may || *a.to == Place::Here);
    let mut talk = vec![user("Look.")];
    talk.extend(step("a", "a picture", false));
    let Some(Message::Results(r)) = talk.last_mut() else { unreachable!() };
    r[0].images.push(Image { media: "image/png".into(), data: "AAAA".into() });
    let router = home.router(vec![local(&own), flagship(&top)], options(true));
    ask(&router, &talk, &a_tool()).await.unwrap();
    assert_eq!((own.asked(), top.asked()), (0, 1));
    assert!(why(&router).contains("local is out, since it can't see pictures"), "{}", why(&router));
    let router = home.router(vec![local(&own), flagship(&top)], options(false));
    ask(&router, &talk, &a_tool()).await.unwrap();
    let text = own.sent()[0].text();
    assert!(text.contains("A picture was left out") && !text.contains("AAAA"));
}

#[tokio::test]
async fn a_conversation_too_long_for_the_model_here_is_summed_up_rather_than_sent_away() {
    let home = Home::new();
    home.file("a.txt", "a");
    let top = Fake::new("top", |_, _| Ok(counted(calls(&[("Read", json!({"file_path": "big.txt"}))]))));
    home.file("big.txt", &"PRIVATE line of text\n".repeat(1_500));
    let own = Fake::new("own", |_, s| {
        let sums_up = matches!(s.messages.last(), Some(Message::User(t)) if t.starts_with("Sum up this conversation"));
        Ok(says(if sums_up { "The file was read." } else { "done" }))
    });
    let small = Tier::new(About::new("local", Place::Here, 9_000, 1_000, Level::Medium), own.clone());
    // Once something private was read, all that follows is, also a summary of it.
    let private = AtomicBool::new(false);
    let may = move |a: &misan_plugin_router::Asked| {
        let now = format!("{:?}", a.request.messages).contains("PRIVATE");
        let before = private.fetch_or(now, Ordering::SeqCst);
        *a.to == Place::Here || !(now || before)
    };
    let router = home.router(vec![small, flagship(&top)], Options::default().may_see(may));
    let mut config = home.config(&router);
    config.layered = false;
    config.tools = Some(vec!["Read".into()]);
    let mut agent = session::start(config).await.unwrap();
    let end = say(&mut agent, "Read the big file.").await.unwrap();
    assert!(end.contains("done") && agent.is_summed_up(), "{end}");
    assert_eq!(top.asked(), 1);
    assert!(own.sent().iter().all(|s| s.text().len() < 36_000));
    // It is still the same task, beside which a summary was made.
    let tasks: Vec<_> = router.choices().iter().map(|c| (c.task, c.tier.clone())).collect();
    let (own, top) = ("local".to_string(), "flagship".to_string());
    assert_eq!(tasks, [(For::User, top), (For::Side, own.clone()), (For::User, own)]);
}

// Restart

#[tokio::test]
async fn a_session_that_goes_on_after_a_restart_keeps_its_model() {
    let home = Home::new();
    let store = Store::open(&home.0.path().join("sessions")).unwrap();
    let (own, top) = (Fake::saying("own", "ok"), Fake::saying("top", "ok"));
    let make = || {
        let options = Options::default().labels(labels("code easy").1, Duration::from_secs(5)).may_see(|_| true);
        home.router(vec![local(&own), flagship(&top)], options)
    };
    let router = make();
    let mut config = home.config(&router);
    config.store = Some(store.clone());
    let mut agent = session::start(config).await.unwrap();
    say(&mut agent, "Fix it.").await.unwrap();
    router.sign(Sign::Corrected);
    agent.go_on(&mut |_| {}).await.unwrap();
    // It also wrote the summary.
    assert_eq!((own.asked(), sums_up(&own), top.asked()), (2, 1, 1));
    let id = router.choices()[0].session.clone();
    drop(agent);
    drop(router);
    let router = make();
    let mut config = home.config(&router);
    (config.store, config.resume) = (Some(store), id);
    let mut agent = session::start(config).await.unwrap();
    agent.go_on(&mut |_| {}).await.unwrap();
    assert_eq!((own.asked(), top.asked()), (2, 2));
}

#[tokio::test]
async fn a_router_is_for_one_session_and_its_folder_is_not_in_the_project() {
    let home = Home::new();
    let own = Fake::saying("own", "ok");
    let router = home.router(vec![local(&own)], Options::default());
    let _agent = home.session(&router).await;
    assert!(session::start(home.config(&router)).await.is_err());
    let inside = Budget::open(&home.0.path().join("project/budget"), Money::dollars(1), 0).unwrap();
    let router = Router::new(vec![local(&own)], inside, Options::default()).unwrap();
    assert!(session::start(home.config(&router)).await.is_err());
    let twice = Router::new(vec![local(&own), local(&own)], home.budget(Money::dollars(1)), Options::default());
    assert!(twice.is_err());
    let rule = Rule { tier: "gone".into(), ..Rule::default() };
    let options = Options::default().rules(vec![rule]);
    assert!(Router::new(vec![local(&own)], home.budget(Money::dollars(1)), options).is_err());
}
