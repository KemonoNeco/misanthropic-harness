//! A limit for one purpose inside that of the month, with a made-up service.

#[path = "../../../crates/database/tests/common/mod.rs"]
mod line;

use futures::future::BoxFuture;
use line::{Between, COMMIT};
use misan_database::testing::{self, beside, Own};
use misan_database::{Database, Place};
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request, Usage};
use misan_harness::agent::{Agent, Event, Listener};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_budget::{Budget, Money, Paid, Price, Purpose};
use misan_testkit::says;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Each token costs a millionth of a dollar.
const PRICE: Price = Price { input: 1_000_000, cached: 1_000_000, output: 1_000_000 };
const GOAL: &str = "goal 7";
const MONTH: Money = Money::dollars(50);

/// Charges one cent for each request, and takes this long.
#[derive(Default)]
struct Service {
    asked: AtomicU64,
    takes: Duration,
}

impl Model for Service {
    fn name(&self) -> &str {
        "service"
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            tokio::time::sleep(self.takes).await;
            Ok(Reply { usage: Usage { input: 5_000, cached: Some(0), output: 5_000 }, ..says("ok") })
        })
    }
}

impl Service {
    fn asked(&self) -> u64 {
        self.asked.load(Ordering::SeqCst)
    }
}

fn open(place: Place, home: &Path, month: Money) -> Budget {
    Budget::open(&Database::open(place).unwrap(), &home.join("budget"), month, 0).unwrap()
}

/// On a line of its own each time, like another program.
fn budget(home: &Path) -> Budget {
    open(testing::place(home), home, MONTH)
}

/// Takes one cent for each request before it goes out, which is what it costs.
fn paid(budget: &Budget, service: &Arc<Service>, purpose: &str) -> Paid {
    Paid::new("cloud", "s.example", service.clone(), budget.clone(), PRICE).holds(5_000).replies(5_000).for_purpose(purpose)
}

async fn ask(paid: &Paid) -> Result<Reply, ModelError> {
    // Longer than the window, so that the highest price is that of the whole window.
    let text = "x".repeat(6_000);
    paid.reply(Request { system: "", tools: &[], messages: &[Message::User(text)], max_output: None }, &mut |_: &str| {}).await
}

/// Asks so many times. How many went out, and why the last one didn't.
async fn asks(paid: &Paid, times: u32) -> (u32, String) {
    let (mut went, mut why) = (0, String::new());
    for _ in 0..times {
        match ask(paid).await {
            Ok(_) => went += 1,
            Err(e) => {
                assert!(e.kind == ErrorKind::NotAllowed && e.message.contains("Nothing was sent"), "{e:?}");
                why = e.message;
            }
        }
    }
    (went, why)
}

/// Until the first request is at the service.
async fn begun(service: &Service) {
    let wait = async {
        while service.asked() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait).await.expect("no request went out");
}

fn of(b: &Budget) -> Purpose {
    b.purpose(GOAL).unwrap().unwrap()
}

#[tokio::test]
async fn without_a_limit_or_with_one_of_nothing_no_request_goes_out() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    let b = budget(home.path());
    let (went, why) = asks(&paid(&b, &service, GOAL), 2).await;
    assert!(went == 0 && why.contains("no limit is set for goal 7"), "{why}");
    assert_eq!(b.purpose(GOAL), Ok(None));
    b.limit_for(GOAL, Money::default()).unwrap();
    // Also if the service costs nothing just now.
    let free = Paid::new("free", "s.example", service.clone(), b.clone(), Price::default()).for_purpose(GOAL);
    for paid in [paid(&b, &service, GOAL), free] {
        let (went, why) = asks(&paid, 1).await;
        assert!(went == 0 && why.contains("left of the $0.00 for goal 7"), "{why}");
    }
    assert_eq!((service.asked(), of(&b).spent(), b.this_month().unwrap().spent()), (0, Money::default(), Money::default()));
    // Names that can't be kept are refused, and nothing goes out for them either.
    for name in ["", " ", &"x".repeat(5_000), "a\0b"] {
        assert!(b.limit_for(name, MONTH).is_err());
        assert_eq!(asks(&paid(&b, &service, name), 1).await.0, 0);
    }
}

#[tokio::test]
async fn each_purpose_has_its_own_money_and_what_is_for_none_only_counts_for_the_month() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    let b = budget(home.path());
    for (name, cents) in [(GOAL, 2), ("goal 77", 3), ("Goal 7", 1)] {
        b.limit_for(name, Money::cents(cents)).unwrap();
    }
    let plain = Paid::new("cloud", "s.example", service.clone(), b.clone(), PRICE).holds(5_000).replies(5_000);
    assert_eq!(asks(&plain, 5).await.0, 5);
    assert_eq!(of(&b).spent(), Money::default());
    for (name, went) in [(GOAL, 2), ("goal 77", 3), ("Goal 7", 1)] {
        assert_eq!(asks(&paid(&b, &service, name), 5).await.0, went, "{name}");
        assert_eq!(b.purpose(name).unwrap().unwrap().left(), Some(Money::default()), "{name}");
    }
    assert_eq!((service.asked(), b.this_month().unwrap().spent()), (11, Money::cents(11)));
    // Money for none is not kept back by that of a purpose that ran out.
    assert_eq!(asks(&plain, 1).await.0, 1);
}

#[tokio::test]
async fn the_limit_of_the_month_holds_if_it_is_the_lower_one() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    let b = open(testing::place(home.path()), home.path(), Money::cents(4));
    b.limit_for(GOAL, Money::cents(9)).unwrap();
    let plain = Paid::new("cloud", "s.example", service.clone(), b.clone(), PRICE).holds(5_000).replies(5_000);
    assert_eq!(asks(&plain, 1).await.0, 1);
    let (went, why) = asks(&paid(&b, &service, GOAL), 6).await;
    let month = b.this_month().unwrap();
    assert!(went == 3 && why.contains(&format!("left of the $0.04 for {}", month.month)), "{why}");
    assert_eq!((service.asked(), month.spent(), of(&b).spent(), of(&b).ran_out), (4, Money::cents(4), Money::cents(3), true));
}

#[tokio::test]
async fn the_user_can_say_that_only_the_limit_of_the_month_holds() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    let b = open(testing::place(home.path()), home.path(), Money::cents(4));
    b.limit_for(GOAL, None).unwrap();
    let (went, why) = asks(&paid(&b, &service, GOAL), 6).await;
    assert!(went == 4 && why.contains("left of the $0.04 for 20"), "{why}");
    assert_eq!((of(&b).spent(), of(&b).left(), b.this_month().unwrap().spent()), (Money::cents(4), None, Money::cents(4)));
    // What went out before counts once there is a limit.
    b.limit_for(GOAL, Money::cents(4)).unwrap();
    assert_eq!(of(&b).left(), Some(Money::default()));
}

#[tokio::test]
async fn what_was_spent_stays_over_a_restart_and_when_the_limit_changes() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    let mut own = Own::new("purpose-restart");
    let b = open(own.place(), home.path(), MONTH);
    b.limit_for(GOAL, Money::cents(3)).unwrap();
    assert_eq!(asks(&paid(&b, &service, GOAL), 2).await.0, 2);
    drop(b);
    own.stop();
    own.start();
    let b = open(own.place(), home.path(), MONTH);
    assert_eq!((of(&b).spent(), of(&b).limit), (Money::cents(2), Some(Money::cents(3))));
    // A program that starts again says the limit once more, and that gives nothing.
    b.limit_for(GOAL, Money::cents(3)).unwrap();
    assert_eq!(asks(&paid(&b, &service, GOAL), 4).await.0, 1);
    assert!(of(&b).ran_out);
    b.limit_for(GOAL, Money::cents(5)).unwrap();
    assert_eq!((of(&b).ran_out, of(&b).left()), (false, Some(Money::cents(2))));
    assert_eq!(asks(&paid(&b, &service, GOAL), 4).await.0, 2);
    // Below what is spent, nothing more.
    b.limit_for(GOAL, Money::cents(1)).unwrap();
    assert_eq!(asks(&paid(&b, &service, GOAL), 1).await.0, 0);
    assert_eq!((of(&b).spent(), service.asked()), (Money::cents(5), 5));
    drop(b);
    own.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_answer_from_the_database_got_lost_counts_once() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    let own = Own::new("purpose-lost");
    let between = Between::new(own.port());
    let ours = open(Place::named(&own.address(between.port)).unwrap(), home.path(), MONTH);
    let theirs = open(own.place(), home.path(), MONTH);
    between.swallow(COMMIT);
    ours.limit_for(GOAL, Money::cents(9)).unwrap();
    assert!(between.swallow.lock().unwrap().is_none());
    // While it is taken, while it is put right, and before either of the two counts is saved.
    for (n, text) in [COMMIT, COMMIT, "UPDATE shared"].into_iter().enumerate() {
        let paid = paid(&ours, &service, GOAL);
        if n == 1 {
            let slow = Arc::new(Service { takes: Duration::from_millis(300), ..Service::default() });
            let paid = self::paid(&ours, &slow, GOAL);
            let (done, ()) = tokio::join!(ask(&paid), async {
                begun(&slow).await;
                between.swallow(text);
            });
            done.unwrap();
        } else {
            between.swallow(text);
            ask(&paid).await.unwrap();
        }
        assert!(between.swallow.lock().unwrap().is_none());
        let (purpose, month) = (of(&theirs), theirs.this_month().unwrap());
        assert_eq!((purpose.spent(), month.spent()), (Money::cents(n as u64 + 1), Money::cents(n as u64 + 1)));
        assert!(month.models["cloud"].unknown == 0 && purpose.models == month.models, "{purpose}\n{month}");
    }
}

#[tokio::test]
async fn a_damaged_count_stops_its_own_purpose_alone() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    let b = budget(home.path());
    b.limit_for(GOAL, Money::cents(9)).unwrap();
    b.limit_for("goal 8", Money::cents(9)).unwrap();
    assert_eq!(asks(&paid(&b, &service, GOAL), 1).await.0, 1);
    // One in which the sum is missing would give the whole limit once more.
    for text in ["", "{", "{}", r#"{"limit": 90000000000}"#, r#"{"models": {}, "open": {}, "last": 0, "told": [], "ran_out": false}"#] {
        beside(&testing::place(home.path()), &format!("UPDATE misan.shared SET data = '{text}' WHERE name = 'budget for goal 7'"));
        let (went, why) = asks(&paid(&b, &service, GOAL), 1).await;
        assert!(went == 0 && why.contains("can't be read"), "{why}");
        assert!(b.purpose(GOAL).is_err() && b.limit_for(GOAL, MONTH).is_err());
    }
    // Also one in which only what a model cost is missing.
    b.limit_for("goal 9", Money::cents(2)).unwrap();
    assert_eq!(asks(&paid(&b, &service, "goal 9"), 1).await.0, 1);
    beside(&testing::place(home.path()), "UPDATE misan.shared SET data = (data::jsonb #- '{models,cloud,cost}')::text WHERE name = 'budget for goal 9'");
    assert_eq!(asks(&paid(&b, &service, "goal 9"), 1).await.0, 0);
    assert_eq!(asks(&paid(&b, &service, "goal 8"), 1).await.0, 1);
    assert_eq!((b.this_month().unwrap().spent(), service.asked()), (Money::cents(3), 3));
}

/// The model of a session, and what the user hears of it.
async fn in_session(paid: Paid, listens: bool) -> (Agent, Arc<Mutex<Vec<String>>>, tempfile::TempDir) {
    struct Nobody;
    impl Approver for Nobody {
        fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
            Box::pin(async { Answer::Nobody })
        }
    }
    let project = tempfile::tempdir().unwrap();
    let told = Arc::<Mutex<Vec<String>>>::default();
    let mut c = Config::new(Arc::new(paid.clone()), Settings::new(project.path()).unwrap(), Arc::new(Nobody));
    c.plugins.push(Arc::new(paid));
    if listens {
        let told = told.clone();
        c.options.events = Some(Listener::new(move |e| {
            if let Event::Plugin { text, .. } = e {
                told.lock().unwrap().push(text.clone());
            }
        }));
    }
    (session::start(c).await.unwrap(), told, project)
}

#[tokio::test]
async fn the_user_is_told_once_that_the_money_of_a_purpose_is_gone() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    let b = open(testing::place(home.path()), home.path(), Money::cents(9));
    b.limit_for(GOAL, Money::cents(1)).unwrap();
    // Nobody listens there, so that doesn't count as told.
    let deaf = paid(&b, &service, GOAL);
    let _deaf = in_session(deaf.clone(), false).await;
    assert_eq!(asks(&deaf, 3).await.0, 1);
    // Two agents, each on a line of its own.
    let [one, two] = [(); 2].map(|()| paid(&open(testing::place(home.path()), home.path(), Money::cents(9)), &service, GOAL));
    let (first, second) = (in_session(one.clone(), true).await, in_session(two.clone(), true).await);
    let heard = || [&first, &second].iter().flat_map(|s| std::mem::take(&mut *s.1.lock().unwrap())).collect::<Vec<_>>();
    assert_eq!(asks(&one, 3).await.0 + asks(&two, 3).await.0, 0);
    let told = heard();
    assert!(told.len() == 1 && told[0].contains("$0.00 are left of the $0.01 for goal 7"), "{told:?}");
    // With more money it is news again once that is gone too.
    b.limit_for(GOAL, Money::cents(2)).unwrap();
    assert_eq!(asks(&two, 3).await.0 + asks(&one, 3).await.0, 1);
    assert_eq!(heard().len(), 1);
    // The month is another limit.
    b.limit_for(GOAL, MONTH).unwrap();
    assert_eq!(asks(&one, 9).await.0 + asks(&two, 3).await.0, 7);
    let told: Vec<_> = heard().into_iter().filter(|t| t.contains("goal 7")).collect();
    assert!(told.len() == 1 && told[0].contains("left of the $0.09 for 20"), "{told:?}");
}

#[tokio::test]
async fn what_is_under_way_holds_its_room_and_that_is_not_called_gone() {
    let home = tempfile::tempdir().unwrap();
    let b = budget(home.path());
    b.limit_for(GOAL, Money::cents(1)).unwrap();
    let slow = Arc::new(Service { takes: Duration::from_millis(400), ..Service::default() });
    let paid = paid(&b, &slow, GOAL);
    let _session = in_session(paid.clone(), true).await;
    // It is told that it costs far less than what is taken for it.
    let cheap = Paid::new("cheap", "s.example", slow.clone(), b.clone(), Price { input: 0, cached: 0, output: 100_000_000 });
    let cheap = cheap.holds(1).replies(100).for_purpose(GOAL);
    let (_, e) = tokio::join!(ask(&cheap), async {
        begun(&slow).await;
        ask(&paid).await.unwrap_err()
    });
    assert!(e.kind == ErrorKind::RateLimit && e.unread && e.message.contains("under way"), "{e:?}");
    assert!(!of(&b).ran_out && _session.1.lock().unwrap().is_empty());
    assert_eq!(slow.asked(), 1);
}

/// Of a limit that is too small for one request, others can still go out. So that is told apart from one that is used up.
#[tokio::test]
async fn a_request_that_is_too_large_is_told_as_such_and_the_end_is_told_when_it_comes() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    let b = budget(home.path());
    b.limit_for(GOAL, Money::cents(3)).unwrap();
    let small = paid(&b, &service, GOAL);
    let large = Paid::new("cloud", "s.example", service.clone(), b.clone(), PRICE).holds(50_000).replies(50_000).for_purpose(GOAL);
    let (one, two) = (in_session(small.clone(), true).await, in_session(large.clone(), true).await);
    let heard = || [&one, &two].iter().flat_map(|s| std::mem::take(&mut *s.1.lock().unwrap())).collect::<Vec<_>>();
    assert_eq!(asks(&large, 2).await.0, 0);
    let told = heard();
    assert!(told.len() == 1 && told[0].contains("Smaller ones still go out"), "{told:?}");
    assert_eq!((asks(&small, 1).await.0, asks(&large, 1).await.0, asks(&small, 5).await.0), (1, 0, 2));
    let told = heard();
    assert!(told.len() == 1 && told[0].contains("No request goes out for this any more"), "{told:?}");
    assert_eq!((asks(&large, 2).await.0, asks(&small, 2).await.0, heard().len()), (0, 0, 0));
}

#[tokio::test]
async fn the_user_hears_of_it_also_if_the_turn_is_stopped_just_then() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    let b = budget(home.path());
    b.limit_for(GOAL, Money::cents(1)).unwrap();
    let paid = paid(&b, &service, GOAL);
    let session = in_session(paid.clone(), true).await;
    assert_eq!(asks(&paid, 1).await.0, 1);
    // Somebody else has the count, so the answer can't be there before the turn is stopped.
    let count = Database::open(testing::place(home.path())).unwrap().shared("budget", || unreachable!("it is there")).unwrap();
    let (has, had) = std::sync::mpsc::channel();
    let (go, may_go) = std::sync::mpsc::channel::<()>();
    let other = std::thread::spawn(move || {
        let holds = |_: &str| {
            has.send(()).unwrap();
            may_go.recv().unwrap();
            Ok((None, String::new()))
        };
        count.change(holds).unwrap();
    });
    had.recv().unwrap();
    assert!(futures::poll!(Box::pin(ask(&paid))).is_pending());
    assert!(session.1.lock().unwrap().is_empty(), "it was told too soon");
    go.send(()).unwrap();
    other.join().unwrap();
    let told = async {
        while session.1.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), told).await.expect("nobody was told");
    assert_eq!((asks(&paid, 5).await.0, session.1.lock().unwrap().len()), (0, 1));
}

#[tokio::test]
async fn a_higher_limit_for_the_month_that_runs_out_too_is_news() {
    let (home, service) = (tempfile::tempdir().unwrap(), Arc::<Service>::default());
    for (limit, went) in [(2, 2), (4, 2)] {
        let b = open(testing::place(home.path()), home.path(), Money::cents(limit));
        b.limit_for(GOAL, MONTH).unwrap();
        assert!(!of(&b).ran_out, "the limit is another one now");
        let paid = paid(&b, &service, GOAL);
        let session = in_session(paid.clone(), true).await;
        assert_eq!(asks(&paid, 5).await.0, went);
        assert_eq!((session.1.lock().unwrap().iter().filter(|t| t.contains("goal 7")).count(), of(&b).ran_out), (1, true));
    }
}

/// Such as a turn that the user stops.
#[tokio::test]
async fn a_request_that_is_given_up_after_it_went_out_stays_in_both_counts() {
    let home = tempfile::tempdir().unwrap();
    let b = budget(home.path());
    b.limit_for(GOAL, Money::cents(2)).unwrap();
    let slow = Arc::new(Service { takes: Duration::from_secs(60), ..Service::default() });
    let paid = paid(&b, &slow, GOAL);
    tokio::select! {
        _ = ask(&paid) => panic!("it answers too soon"),
        () = async {
            begun(&slow).await;
            // It counts while it is under way too.
            assert_eq!((of(&b).spent(), of(&b).models["cloud"].unknown), (Money::cents(1), 1));
        } => {}
    }
    let (purpose, month) = (of(&b), b.this_month().unwrap());
    assert_eq!((purpose.spent(), month.spent(), purpose.models), (Money::cents(1), Money::cents(1), month.models));
}

/// Such as a suggestion for a goal, which is asked for before there is one.
#[tokio::test]
async fn what_was_spent_before_a_goal_counts_for_it_once() {
    let home = tempfile::tempdir().unwrap();
    let service = Arc::new(Service { takes: Duration::from_millis(300), ..Service::default() });
    let b = budget(home.path());
    b.limit_for("before", Money::cents(3)).unwrap();
    assert_eq!(asks(&paid(&b, &service, "before"), 2).await.0, 2);
    // Nothing is lost if there is no goal, or nothing to move.
    assert!(b.moves("before", GOAL).unwrap_err().contains("No limit is set for goal 7"));
    b.limit_for(GOAL, Money::cents(4)).unwrap();
    assert!(b.moves("nothing", GOAL).is_err() && b.moves(GOAL, GOAL).is_err());
    assert_eq!(b.purpose("before").unwrap().unwrap().spent(), Money::cents(2));
    // One is still under way. It stays at its highest price, whatever comes of it.
    let late = paid(&b, &service, "before");
    let under_way = tokio::spawn(async move { ask(&late).await.map(|_| ()) });
    while service.asked() < 3 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for _ in 0..2 {
        budget(home.path()).moves("before", GOAL).unwrap();
        assert_eq!(of(&b).spent(), Money::cents(3));
    }
    under_way.await.unwrap().unwrap();
    assert_eq!((of(&b).spent(), b.this_month().unwrap().spent()), (Money::cents(3), Money::cents(3)));
    // The goal has what is left of its own limit, and the other one nothing.
    assert_eq!(asks(&paid(&b, &service, "before"), 1).await.0, 0);
    assert_eq!(asks(&paid(&b, &service, GOAL), 2).await.0, 1);
    assert_eq!((of(&b).spent(), b.this_month().unwrap().spent()), (Money::cents(4), Money::cents(4)));
}
