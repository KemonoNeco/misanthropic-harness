//! The limit of a month with a made-up service.

use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request, Usage};
use misan_harness::plugin::Plugin;
use misan_plugin_budget::{Budget, Money, Paid, Price};
use misan_testkit::{says, Kit};
use std::path::Path;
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

fn budget(home: &Path, limit: Money) -> Budget {
    Budget::open(&home.join("budget"), limit, 0).unwrap()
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
        // Each has a connection of its own to the files, like another program.
        let paid = paid(home.path(), limit, &service);
        sessions.push(tokio::spawn(async move {
            let mut stopped = 0;
            for n in 0..12 {
                let text = format!("{s} {n} {}", "x".repeat(5_000));
                // Some requests are given up in the middle.
                let one = tokio::time::timeout(Duration::from_millis(400), ask(&paid, &text, None));
                stopped += matches!(one.await, Ok(Err(e)) if e.kind == ErrorKind::Rejected && e.message.contains("left of the $0.50")) as u32;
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

/// Older builds can use the same folder. They need a number, and wrote a 0 also where the service had said nothing.
#[tokio::test]
async fn a_cache_that_an_older_build_counted_as_nothing_is_not_known() {
    let home = tempfile::tempdir().unwrap();
    let says = |cached| Arc::new(Service { says: Some(Usage { input: 100, cached, output: 1 }), ..Service::default() });
    let open = || budget(home.path(), Money::dollars(50));
    ask(&Paid::new("cloud", "s.example", says(None), open(), PRICE), "a", None).await.unwrap();
    let file = home.path().join("budget/budget.json");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("\"cached\":0") || text.contains("\"cached\": 0"), "{text}");
    // As the older build would write it, which knows none of the marks.
    let mut all: serde_json::Value = serde_json::from_str(&text).unwrap();
    for month in all["months"].as_object_mut().unwrap().values_mut() {
        let used = month["models"]["cloud"].as_object_mut().unwrap();
        used.remove("cache_told").unwrap();
        used["usage"].as_object_mut().unwrap().remove("cache_not_told").unwrap();
    }
    std::fs::write(&file, all.to_string()).unwrap();
    assert!(open().this_month().unwrap().to_string().contains("not known how many from the cache"));
    // From here on it is known.
    ask(&Paid::new("cloud", "s.example", says(Some(0)), open(), PRICE), "a", None).await.unwrap();
    assert!(open().this_month().unwrap().to_string().contains("200 tokens in, 0 from the cache"));
}

#[tokio::test]
async fn the_agent_can_not_change_the_count() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::new(Service { says: Some(Usage { input: 4_500, cached: Some(0), output: 4_500 }), ..Service::default() }));
    // One cent holds 10,000 tokens.
    let one = paid(home.path(), Money::cents(1), &service).replies(5_000);
    let plugin = one.clone();
    let kit = Kit::new(move || Arc::new(plugin.clone()) as Arc<dyn Plugin>);
    let file = home.path().join("budget/budget.json");
    ask(&one, "a", None).await.unwrap();
    let before = std::fs::read(&file).unwrap();
    let write = misan_testkit::calls(&[("Write", serde_json::json!({"file_path": file, "content": "{}"}))]);
    let run = kit.run([write], []).await;
    assert_eq!(std::fs::read(&file).unwrap(), before, "{:?}", run.asked);
    let e = ask(&one, "a", None).await.unwrap_err();
    assert!(e.kind == ErrorKind::Rejected && e.message.contains("Nothing was sent"), "{e:?}");
    assert_eq!(service.asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_folder_of_the_count_is_not_in_the_project() {
    let project = tempfile::tempdir().unwrap();
    let inside = paid(project.path(), Money::dollars(1), &Arc::default());
    let settings = misan_harness::settings::Settings::new(project.path()).unwrap();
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
        (ErrorKind::Rejected, "", true),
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
