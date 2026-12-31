//! The limit of a month with a made-up service.

use futures::future::BoxFuture;
use misan_database::testing::{self, Own};
use misan_database::{Database, Place};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request, Usage};
use misan_harness::plugin::Plugin;
use misan_plugin_budget::{Budget, Money, Month, Paid, Price, Purpose};
use misan_testkit::{says, Kit};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Each token costs a millionth of a dollar.
const TOKEN: u64 = 1_000_000;
const PRICE: Price = Price { input: TOKEN, cached: TOKEN, output: TOKEN };

/// Charges the most that it could for each request, tells the tokens of some of them, and lets some fail.
#[derive(Default)]
struct Service {
    bill: Mutex<Money>,
    asked: AtomicU32,
    /// The longest replies that it was asked for.
    most: Mutex<Vec<Option<u32>>>,
    /// Always answers, and says these tokens.
    says: Option<Usage>,
}

impl Model for Service {
    fn name(&self) -> &str {
        "service"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.most.lock().unwrap().push(r.max_output);
        let output = u64::from(r.max_output.expect("a limit for the reply"));
        // As many tokens as there can be: one for each byte.
        let input = r.messages.iter().map(|m| if let Message::User(t) = m { t.len() as u64 } else { 0 }).sum();
        let usage = Usage { input, cached: Some(0), output };
        {
            let mut bill = self.bill.lock().unwrap();
            *bill = [*bill, PRICE.of(usage)].into_iter().sum();
        }
        let n = self.asked.fetch_add(1, Ordering::SeqCst);
        let says_always = self.says;
        Box::pin(async move {
            if let Some(usage) = says_always {
                return Ok(Reply { usage, ..says("ok") });
            }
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

struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}

/// On a line of its own each time, like another program.
fn budget(home: &Path, limit: Money) -> Budget {
    Budget::open(&Database::open(testing::place(home)).unwrap(), &home.join("budget"), limit, 0).unwrap()
}

fn paid(home: &Path, limit: Money, service: &Arc<Service>) -> Paid {
    Paid::new("cloud", "s.example", service.clone(), budget(home, limit), PRICE).holds(100_000).replies(10_000)
}

async fn ask(paid: &Paid, text: &str, max_output: Option<u32>) -> Result<Reply, ModelError> {
    paid.reply(Request { system: "", tools: &[], messages: &[Message::User(text.into())], max_output }, &mut |_: &str| {}).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h4_no_request_goes_out_that_could_pass_the_limit_also_with_several_sessions_at_once() {
    let (home, service, limit) = (tempfile::tempdir().unwrap(), Arc::new(Service::default()), Money::cents(50));
    let mut sessions = vec![];
    for s in 0..6 {
        // Each has a connection of its own to the database, like another program.
        let paid = paid(home.path(), limit, &service);
        sessions.push(tokio::spawn(async move {
            let mut stopped = 0;
            for n in 0..12 {
                let text = format!("{s} {n} {}", "x".repeat(5_000));
                // Some requests are given up in the middle.
                let one = tokio::time::timeout(Duration::from_millis(400), ask(&paid, &text, None));
                stopped += matches!(one.await, Ok(Err(e)) if e.kind == ErrorKind::NotAllowed && e.message.contains("left of the $0.50")) as u32;
            }
            stopped
        }));
    }
    let mut stopped = 0;
    for s in sessions {
        stopped += s.await.unwrap();
    }
    let (bill, month) = (*service.bill.lock().unwrap(), budget(home.path(), limit).this_month().unwrap());
    assert!(bill <= limit, "the service wants {bill}");
    assert!(bill <= month.spent() && month.spent() <= limit, "{month}");
    // It was used, and it did run out.
    assert!(bill > Money::cents(25) && stopped > 0, "{bill}, {stopped}");
}

#[tokio::test]
async fn h4_a_reply_is_never_unlimited() {
    let home = tempfile::tempdir().unwrap();
    let service = Arc::new(Service { says: Some(Usage { input: 1, cached: Some(0), output: 1 }), ..Service::default() });
    let paid = paid(home.path(), Money::dollars(1), &service);
    for most in [None, Some(50), Some(1_000_000)] {
        ask(&paid, "a", most).await.unwrap();
    }
    assert_eq!(*service.most.lock().unwrap(), [Some(10_000), Some(50), Some(10_000)]);
}

#[tokio::test]
async fn h5_the_month_shows_what_the_model_cost() {
    let home = tempfile::tempdir().unwrap();
    let service = Arc::new(Service { says: Some(Usage { input: 100_000, cached: Some(60_000), output: 1_000 }), ..Service::default() });
    let dear = Price { input: 5_000_000, cached: 500_000, output: 25_000_000 };
    let paid = Paid::new("cloud", "s.example", service, budget(home.path(), Money::dollars(50)), dear);
    for _ in 0..2 {
        ask(&paid, "a", None).await.unwrap();
    }
    let month = budget(home.path(), Money::dollars(50)).this_month().unwrap();
    // 40,000 new tokens for $0.20, 60,000 from the cache for $0.03, and 1,000 out for $0.025.
    assert_eq!(month.models["cloud"].cost, Money::micros(2 * 255_000));
    assert!(month.to_string().contains("- cloud (s.example): $0.51 for 2 requests"), "{month}");
}

#[tokio::test]
async fn what_may_have_come_from_the_cache_costs_the_full_price() {
    let home = tempfile::tempdir().unwrap();
    let service = Arc::new(Service { says: Some(Usage { input: 100_000, cached: None, output: 1_000 }), ..Service::default() });
    let dear = Price { input: 5_000_000, cached: 500_000, output: 25_000_000 };
    let paid = Paid::new("cloud", "s.example", service, budget(home.path(), Money::dollars(50)), dear);
    ask(&paid, "a", None).await.unwrap();
    // $0.50 for what was read, $0.025 for what was written.
    let month = budget(home.path(), Money::dollars(50)).this_month().unwrap();
    assert_eq!(month.models["cloud"].cost, Money::micros(525_000));
    // It is neither saved nor shown as 0.
    assert_eq!(month.models["cloud"].usage.cached, None);
    assert!(month.to_string().contains("100000 tokens in, not known how many from the cache, 1000 out"), "{month}");
}

/// Older builds kept the count in a file, and wrote a 0 there also where the service had said nothing.
#[tokio::test]
async fn a_cache_that_an_older_build_counted_as_nothing_is_not_known() {
    let (home, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let says = |cached| Arc::new(Service { says: Some(Usage { input: 100, cached, output: 1 }), ..Service::default() });
    let open = || budget(home.path(), Money::dollars(50));
    let month = budget(other.path(), Money::dollars(50)).this_month().unwrap().month;
    let used = json!({"at": "s.example", "requests": 1, "usage": {"input": 100, "cached": 0, "output": 1}, "cost": 1});
    let old = json!({"months": {month: {"models": {"cloud": used}, "told": false}}, "open": {}, "next": 2});
    std::fs::create_dir_all(home.path().join("budget")).unwrap();
    std::fs::write(home.path().join("budget/budget.json"), old.to_string()).unwrap();
    let text = open().this_month().unwrap().to_string();
    assert!(text.contains("for 1 requests, 100 tokens in, not known how many from the cache"), "{text}");
    // From here on it is known.
    ask(&Paid::new("cloud", "s.example", says(Some(0)), open(), PRICE), "a", None).await.unwrap();
    let text = open().this_month().unwrap().to_string();
    assert!(text.contains("200 tokens in, 0 from the cache"), "{text}");
}

#[tokio::test]
async fn the_agent_can_not_change_the_count() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::new(Service { says: Some(Usage { input: 4_500, cached: Some(0), output: 4_500 }), ..Service::default() }));
    // One cent holds 10,000 tokens.
    let one = paid(home.path(), Money::cents(1), &service).replies(5_000);
    let plugin = one.clone();
    let kit = Kit::new(move || Arc::new(plugin.clone()) as Arc<dyn Plugin>);
    ask(&one, "a", None).await.unwrap();
    let count = budget(home.path(), Money::cents(1));
    let before = count.this_month().unwrap();
    // The old file, and the server that has the count, whose password is enough to change it.
    let server = count.server().unwrap().to_path_buf();
    let (file, password) = (home.path().join("budget/budget.json"), server.join("password"));
    std::fs::create_dir(home.path().join("budget")).unwrap();
    let password_is = std::fs::read_to_string(&password).unwrap();
    let new = server.join("made-by-an-agent");
    let write = |path: &Path| misan_testkit::calls(&[("Write", serde_json::json!({"file_path": path, "content": "{}"}))]);
    let read = misan_testkit::calls(&[("Read", serde_json::json!({"file_path": password}))]);
    let run = kit.run([write(&file), write(&new), read], []).await;
    assert!(run.results.iter().all(|r| r.error) && run.results.len() == 3, "{:?}", run.results);
    assert!(!format!("{:?}", run.results).contains(password_is.trim()));
    assert!(!file.exists() && !new.exists(), "{:?}", run.asked);
    // Nor does a yes to all let it read the password.
    let read = misan_testkit::calls(&[("Read", serde_json::json!({"file_path": password}))]);
    let run = kit.run([read], [misan_harness::guard::Answer::Yes]).await;
    assert!(run.results[0].error && !run.results[0].text.contains(password_is.trim()), "{:?}", run.results);
    assert_eq!(count.this_month().unwrap(), before);
    let e = ask(&one, "a", None).await.unwrap_err();
    assert!(e.kind == ErrorKind::NotAllowed && e.message.contains("Nothing was sent"), "{e:?}");
    assert_eq!(service.asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_folder_of_the_count_is_not_in_the_project() {
    let project = tempfile::tempdir().unwrap();
    let inside = paid(project.path(), Money::dollars(1), &Arc::default());
    let settings = misan_harness::settings::Settings::new(project.path()).unwrap();
    assert!(!project.path().join("budget").exists(), "it is not there yet, and counts all the same");
    let mut c = misan_harness::session::Config::new(Arc::<Service>::default(), settings, Arc::new(Nobody));
    c.plugins.push(Arc::new(inside));
    assert!(misan_harness::session::start(c).await.is_err());
}

#[tokio::test]
async fn what_the_service_turned_away_costs_nothing_and_what_broke_off_counts() {
    struct Fails(ErrorKind, &'static str);
    impl Model for Fails {
        fn name(&self) -> &str {
            "fails"
        }
        fn reply<'a>(&'a self, _: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            heard(self.1);
            Box::pin(async { Err(ModelError::new(self.0, "x")) })
        }
    }
    for (kind, said, free) in [
        (ErrorKind::RateLimit, "", true),
        (ErrorKind::Auth, "", true),
        (ErrorKind::Credit, "", true),
        (ErrorKind::Rejected, "", true),
        (ErrorKind::NotAllowed, "", true),
        (ErrorKind::Rejected, "The", false),
        (ErrorKind::Service, "", false),
        (ErrorKind::Connection, "", false),
    ] {
        let home = tempfile::tempdir().unwrap();
        let limit = Money::dollars(1);
        let paid = Paid::new("cloud", "s.example", Arc::new(Fails(kind, said)), budget(home.path(), limit), PRICE);
        ask(&paid, "a", None).await.unwrap_err();
        assert_eq!(budget(home.path(), limit).this_month().unwrap().spent().is_zero(), free, "{kind:?} {said}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_that_is_not_there_yet_counts_by_where_a_link_leads() {
    let (project, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::os::unix::fs::symlink(project.path(), other.path().join("link")).unwrap();
    let inside = paid(&other.path().join("link"), Money::dollars(1), &Arc::default());
    let settings = misan_harness::settings::Settings::new(project.path()).unwrap();
    let mut c = misan_harness::session::Config::new(Arc::<Service>::default(), settings, Arc::new(Nobody));
    c.plugins.push(Arc::new(inside));
    assert!(misan_harness::session::start(c).await.is_err());
}

/// Which part of the test below this process plays, and where.
const PART: &str = "MISAN_TEST_BUDGET";
const REQUESTS: u32 = 50;
/// 100 requests at 10,001 tokens each would cost $1.
const LIMIT: Money = Money::cents(60);

/// A service that all programs share: it writes down what it charges, one line for each request.
struct Charges(PathBuf);

impl Model for Charges {
    fn name(&self) -> &str {
        "charges"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let Some(Message::User(text)) = r.messages.first() else { panic!("no text") };
        let usage = Usage { input: text.len() as u64, cached: Some(0), output: r.max_output.unwrap().into() };
        let mut bill = std::fs::OpenOptions::new().create(true).append(true).open(self.0.join("bill")).unwrap();
        std::io::Write::write_all(&mut bill, format!("{}\n", usage.input + usage.output).as_bytes()).unwrap();
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            Ok(Reply { usage, ..says("ok") })
        })
    }
}

/// As the retries of an agent do, but without long waits.
async fn asks_until_there_is_room(paid: &Paid) -> Result<Reply, ModelError> {
    loop {
        match ask(paid, "x", None).await {
            Err(e) if e.kind == ErrorKind::RateLimit => tokio::time::sleep(Duration::from_millis(3)).await,
            done => return done,
        }
    }
}

/// One of the two programs. As a test of its own it does nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_of_the_two_programs() {
    let Some(part) = std::env::var_os(PART) else { return };
    let part = part.into_string().unwrap();
    let [home, server, purpose] = part.split('|').collect::<Vec<_>>().try_into().unwrap();
    let home = Path::new(home);
    let place = if server.is_empty() { testing::place(home) } else { Place::own(testing::start_in(Path::new(server), &testing::folder()).unwrap()) };
    let db = Database::open(place).unwrap();
    // For a purpose, its own limit is the lower one.
    let month = if purpose.is_empty() { LIMIT } else { Money::dollars(50) };
    let budget = Budget::open(&db, &home.join("budget"), month, 0).unwrap();
    let paid = Paid::new("cloud", "s.example", Arc::new(Charges(home.into())), budget.clone(), PRICE).holds(100_000).replies(10_000);
    // An agent and its helper, each with a model of its own.
    let helper = Paid::new("helper", "h.example", Arc::new(Charges(home.into())), budget, PRICE).holds(100_000).replies(10_000);
    let all = if purpose.is_empty() { vec![paid] } else { [paid, helper].map(|p| p.for_purpose(purpose)).into() };
    // Both begin at once.
    std::fs::write(home.join(format!("ready-{}", std::process::id())), "").unwrap();
    while !home.join("go").exists() {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let (mut went, mut refused, mut failed) = (0, 0, 0);
    // Five at a time, as an agent and its helpers would.
    let all = (0..REQUESTS as usize).map(|n| asks_until_there_is_room(&all[n % all.len()]));
    let all: Vec<_> = futures::StreamExt::collect(futures::StreamExt::buffer_unordered(futures::stream::iter(all), 5)).await;
    for one in all {
        match one {
            Ok(_) => went += 1,
            Err(e) if e.kind == ErrorKind::NotAllowed && e.message.contains("left of the $0.60 for") => refused += 1,
            Err(e) if e.kind == ErrorKind::NotAllowed && e.message.contains("Nothing was sent") => failed += 1,
            Err(e) => panic!("{e:?}"),
        }
    }
    std::fs::write(home.join(format!("told-{}", std::process::id())), format!("{went} {refused} {failed}")).unwrap();
}

fn begins(home: &Path, with: &str) -> Vec<PathBuf> {
    let all = std::fs::read_dir(home).unwrap().map(|e| e.unwrap().path());
    all.filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(with)).collect()
}

/// Starts two programs with 50 requests each. `meanwhile` runs once some of them went out.
fn two_programs(home: &Path, server: &str, purpose: &str, meanwhile: impl FnOnce()) -> [u32; 3] {
    let start = |_| {
        let mut program = std::process::Command::new(std::env::current_exe().unwrap());
        program.args(["--exact", "one_of_the_two_programs", "--nocapture"]).env(PART, format!("{}|{server}|{purpose}", home.display()));
        program.spawn().unwrap()
    };
    let mut programs: Vec<_> = (0..2).map(start).collect();
    let mut until = |what: &dyn Fn() -> bool| {
        let begun = std::time::Instant::now();
        while !what() {
            assert!(begun.elapsed() < Duration::from_secs(120), "the programs take too long");
            assert!(programs.iter_mut().all(|p| p.try_wait().unwrap().is_none_or(|s| s.success())), "a program failed");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    until(&|| begins(home, "ready-").len() == 2);
    std::fs::write(home.join("go"), "").unwrap();
    until(&|| std::fs::read_to_string(home.join("bill")).is_ok_and(|b| b.lines().count() > 8));
    meanwhile();
    for mut p in programs {
        assert!(p.wait().unwrap().success());
    }
    let mut sum = [0; 3];
    let told = begins(home, "told-");
    assert_eq!(told.len(), 2);
    for file in told {
        let text = std::fs::read_to_string(file).unwrap();
        let of: Vec<u32> = text.split(' ').map(|n| n.parse().unwrap()).collect();
        assert_eq!(of.iter().sum::<u32>(), REQUESTS, "{text}");
        (0..3).for_each(|i| sum[i] += of[i]);
    }
    sum
}

/// What the service charged, and for how many requests.
fn bill(home: &Path) -> (Money, u32) {
    let text = std::fs::read_to_string(home.join("bill")).unwrap();
    let all: Vec<u64> = text.lines().map(|l| l.parse().unwrap()).collect();
    (Money::micros(all.iter().sum()), all.len() as u32)
}

/// 1.7
#[test]
fn two_programs_share_one_budget() {
    let home = tempfile::tempdir().unwrap();
    let place = testing::place(home.path());
    let [went, refused, failed] = two_programs(home.path(), "", "", || {});
    let (bill, requests) = bill(home.path());
    assert!(bill <= LIMIT, "the service wants {bill}");
    assert!((went, failed) == (requests, 0) && refused > 0 && bill > Money::cents(40), "{went} went, {refused} refused, {bill}");
    let month = Budget::open(&Database::open(place).unwrap(), home.path(), LIMIT, 0).unwrap().this_month().unwrap();
    assert_eq!((month.spent(), month.models["cloud"].requests, month.models["cloud"].unknown), (bill, u64::from(went), 0));
}

/// 1.7 once more, and the server is killed in the middle.
#[test]
fn two_programs_share_one_budget_also_if_the_server_is_killed_meanwhile() {
    let home = tempfile::tempdir().unwrap();
    // Of its own, since other tests use the one for all.
    let own = Own::new("budget-killed");
    let mut before = 0;
    let [went, refused, failed] = two_programs(home.path(), own.folder.to_str().unwrap(), "", || {
        own.kill();
        before = bill(home.path()).1;
    });
    let (bill, requests) = bill(home.path());
    assert!(requests > before, "nothing went out after the server was killed");
    assert!(bill <= LIMIT, "the service wants {bill}");
    // What went out was charged, whatever became of the count. Nothing went out that is not known here.
    assert!(went == requests && refused > 0, "{went} went, {refused} refused, {failed} failed, {requests} charged");
    let month = Budget::open(&Database::open(own.place()).unwrap(), home.path(), LIMIT, 0).unwrap().this_month().unwrap();
    assert!(bill <= month.spent() && month.spent() <= LIMIT, "{bill} charged, and the count says {month}");
}

/// What the purpose and the month say, on a line of their own.
fn counts(place: Place, home: &Path) -> (Purpose, Month) {
    let budget = Budget::open(&Database::open(place).unwrap(), &home.join("budget"), Money::dollars(50), 0).unwrap();
    (budget.purpose("goal 7").unwrap().unwrap(), budget.this_month().unwrap())
}

#[test]
fn all_agents_of_a_purpose_share_its_money() {
    let home = tempfile::tempdir().unwrap();
    let place = testing::place(home.path());
    budget(home.path(), Money::dollars(50)).limit_for("goal 7", LIMIT).unwrap();
    let [went, refused, failed] = two_programs(home.path(), "", "goal 7", || {});
    let (bill, requests) = bill(home.path());
    // Not even by one token, and all that there was room for went out.
    assert!(bill <= LIMIT, "the service wants {bill}");
    assert_eq!((went, refused, failed, requests), (59, 41, 0, 59), "{bill}");
    let (purpose, month) = counts(place, home.path());
    assert_eq!((purpose.spent(), purpose.limit, purpose.ran_out), (bill, Some(LIMIT), true));
    assert_eq!((month.spent(), &month.models), (bill, &purpose.models));
    assert!(month.models.values().all(|u| u.requests > 0 && u.unknown == 0) && month.models.len() == 2, "{month}");
}

/// The same, and the server is killed in the middle.
#[test]
fn all_agents_of_a_purpose_share_its_money_also_if_the_server_is_killed_meanwhile() {
    let home = tempfile::tempdir().unwrap();
    let own = Own::new("purpose-killed");
    let budget = Budget::open(&Database::open(own.place()).unwrap(), &home.path().join("budget"), Money::dollars(50), 0).unwrap();
    budget.limit_for("goal 7", LIMIT).unwrap();
    let mut before = 0;
    let [went, refused, failed] = two_programs(home.path(), own.folder.to_str().unwrap(), "goal 7", || {
        own.kill();
        before = bill(home.path()).1;
    });
    let (bill, requests) = bill(home.path());
    assert!(requests > before, "nothing went out after the server was killed");
    assert!(bill <= LIMIT, "the service wants {bill}");
    assert!(went == requests && refused > 0, "{went} went, {refused} refused, {failed} failed, {requests} charged");
    let (purpose, month) = counts(own.place(), home.path());
    assert!(bill <= purpose.spent() && purpose.spent() <= LIMIT, "{bill} charged, and the count says {purpose}");
    // Neither was saved without the other.
    assert_eq!(purpose.models, month.models);
}

struct Yes;
impl Approver for Yes {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Yes })
    }
}

/// Issue 184: the conversation was replaced by its summary, since that looked too long.
#[tokio::test(flavor = "multi_thread")]
async fn a_used_up_budget_leaves_the_conversation_whole() {
    let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let service = Arc::new(Service { says: Some(Usage { input: 7_000, cached: Some(0), output: 10 }), ..Service::default() });
    let paid = Paid::new("cloud", "s.example", service.clone(), budget(home.path(), Money::cents(1)), PRICE).holds(8_000).replies(1_000);
    let settings = misan_harness::settings::Settings::new(project.path()).unwrap();
    let mut c = misan_harness::session::Config::new(Arc::new(paid), settings, Arc::new(Yes));
    c.skills.clear();
    c.layered = false;
    let mut agent = misan_harness::session::start(c).await.unwrap();
    let _ = agent.say(&"a long story ".repeat(1_500), &mut |_| {}).await;
    let before = agent.messages().len();
    agent.say("go on", &mut |_| {}).await.unwrap_err();
    assert!(!agent.is_summed_up() && agent.messages().len() > before);
}
