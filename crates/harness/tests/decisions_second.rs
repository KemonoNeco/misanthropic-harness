//! A second independent attack on the approval history (N63), on what came after the first. Most of these worked once.

mod common;
#[path = "common/stores.rs"]
mod stores;
#[path = "common/history.rs"]
mod history;
use common::*;
use futures::future::BoxFuture;
use history::*;
use misan_harness::agent::{Event, Listener};
use misan_harness::decisions::{Decider, Format, Outcome, Outside, PartOf, Wanted};
use misan_harness::guard::{Answer, Approver, Job, Question};
use misan_harness::plugin::{Incoming, Plugin, Registry};
use misan_harness::review::ModelReviewer;
use misan_harness::session;
use misan_harness::steer::Steer;
use misan_harness::store::Which;
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Plans = Arc<dyn Fn() -> Plan + Send + Sync>;
type Runs = Arc<dyn Fn(Job) -> BoxFuture<'static, Output> + Send + Sync>;

#[derive(Clone)]
struct Made {
    spec: Spec,
    parallel: bool,
    plan: Plans,
    run: Runs,
}

impl Tool for Made {
    fn spec(&self) -> &Spec {
        &self.spec
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok((self.plan)())
    }
    fn parallel(&self) -> bool {
        self.parallel
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        (self.run)(job)
    }
}

fn tool(name: &str, parallel: bool, plan: impl Fn() -> Plan + Send + Sync + 'static, run: impl Fn(Job) -> BoxFuture<'static, Output> + Send + Sync + 'static) -> Made {
    Made { spec: Spec::new(name, "Made for a test.", json!({"type": "object"})), parallel, plan: Arc::new(plan), run: Arc::new(run) }
}

fn quiet(name: &str, plan: impl Fn() -> Plan + Send + Sync + 'static) -> Made {
    tool(name, false, plan, |_| Box::pin(async { Output::ok("ran") }))
}

type More = Arc<dyn Fn(&mut Registry) + Send + Sync>;

struct Adds(Vec<Made>, More);

impl Plugin for Adds {
    fn name(&self) -> &str {
        "adds"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        self.0.iter().for_each(|t| {
            to.tool(t.clone());
        });
        (self.1)(to);
        Ok(())
    }
}

fn adds(tools: Vec<Made>) -> Arc<Adds> {
    Arc::new(Adds(tools, Arc::new(|_| {})))
}

/// Does something at each question, which it gets with its number, and answers.
struct Asked<F>(F, AtomicUsize);

impl<F: Fn(usize, &Question) -> Answer + Send + Sync> Approver for Asked<F> {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        let a = (self.0)(self.1.fetch_add(1, SeqCst), q);
        Box::pin(async move { a })
    }
}

fn table(p: &Place) -> String {
    stores::ask(&p.folder, "SELECT string_agg(d::text, ' ') FROM misan.decisions d")
}

/// Holds the table for so long, once it has it.
fn hold(folder: &Path, seconds: f32) -> std::thread::JoinHandle<()> {
    let own = folder.to_path_buf();
    let sql = format!("BEGIN; LOCK TABLE misan.decisions IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep({seconds}); COMMIT");
    let held = std::thread::spawn(move || stores::beside(&own, &sql));
    let sql = "SELECT count(*)::text FROM pg_locks WHERE relation = 'misan.decisions'::regclass AND mode = 'AccessExclusiveLock' AND granted";
    while stores::ask(folder, sql) == "0" {
        std::thread::sleep(Duration::from_millis(5));
    }
    held
}

// ---- 6. What the question said, and keys in it

fn judge_asks(reason: &str) -> Arc<ModelReviewer> {
    let judge = Fake { replies: Mutex::new(vec![says(&json!({"verdict": "ask", "reason": reason}).to_string())]), ..Fake::default() };
    Arc::new(ModelReviewer::new(Arc::new(judge)))
}

#[tokio::test]
async fn no_half_of_a_known_key_is_left_in_what_the_question_said() {
    let p = place();
    let key = "Zebra-77-stripes-and-more-of-them-9142";
    let reason = format!("{}{key}{}", "x ".repeat(110), " y".repeat(300));
    p.user.will(Answer::Yes);
    drop(p.does(vec![bash("echo a")], |c| {
        c.settings.hide_key("ZOO", key);
        c.reviewer = Some(judge_asks(&reason));
    }).await);
    let all = p.all();
    assert_eq!(who(&all), [(Decider::Model, Outcome::PassedOn), (Decider::Person, Outcome::Allowed)]);
    println!("why: {:?}\nsays: {:?}", all[0].why, all[1].says);
    assert!(!table(&p).contains(&key[..16]), "{:?}", all[1].says);
}

#[tokio::test]
async fn no_half_of_a_key_by_its_form_is_left_in_what_the_question_said() {
    let p = place();
    let key = format!("ghp_{}", "a1B2".repeat(9));
    // The end of a reason stays, which here begins inside the key, so nothing can know it by its form.
    let reason = format!("{}{key}{}", "x ".repeat(300), " y".repeat(110));
    p.user.will(Answer::Yes);
    drop(p.does(vec![bash("echo a")], |c| c.reviewer = Some(judge_asks(&reason))).await);
    println!("says: {:?}", p.all()[1].says);
    assert!(!table(&p).contains("a1B2a1B2"), "{:?}", p.all()[1].says);
}

/// Such as a passphrase or a key of several lines: the reason of a reviewer is put in one line before keys are looked for.
#[tokio::test]
async fn a_known_key_with_blanks_is_not_in_what_the_question_said() {
    let p = place();
    let key = "Zebra 77\nstripes  and-9142";
    p.user.will(Answer::Yes);
    drop(p.does(vec![bash("echo a")], |c| {
        c.settings.hide_key("ZOO", key);
        c.reviewer = Some(judge_asks(&format!("it sends {key} away")));
    }).await);
    let all = p.all();
    println!("why: {:?}\nsays: {:?}", all[0].why, all[1].says);
    assert!(!all[0].why.as_ref().unwrap().contains("and-9142"));
    assert!(!all[1].says.as_ref().unwrap().contains("and-9142"), "{:?}", all[1].says);
}

/// The user sees why a text is held back, and says no to that.
#[tokio::test]
async fn the_line_of_a_held_back_text_has_what_the_question_said() {
    let p = place();
    p.user.answers.lock().unwrap().extend([Answer::Yes, Answer::No]);
    let far = outside(&p.root, "far.txt");
    std::fs::write(&far, "steer").unwrap();
    let screen = Adds(vec![], Arc::new(|to| {
        to.screen(|t: &Incoming| t.text.contains("steer").then(|| "walnut: it wants to steer".into()));
    }));
    drop(p.does(vec![bash(&format!("curl -s file://{far}"))], |c| c.plugins.push(Arc::new(screen))).await);
    let shown = p.user.asked.lock().unwrap()[1].says.clone();
    assert!(shown.as_ref().unwrap().contains("walnut"), "{shown:?}");
    let all = p.all();
    assert_eq!((all[1].asked.as_deref(), all[1].decider), (Some("TextByOthers"), Decider::Person));
    assert_eq!(all[1].says.is_some(), shown.is_some(), "the question said {shown:?}, and the line has {:?}", all[1].says);
}

#[tokio::test]
async fn says_stands_at_the_right_line_without_keys() {
    let (known, form) = ("Zebra-77-stripes", format!("ghp_{}", "a1B2".repeat(9)));
    // In the middle, where a cut to 30,000 bytes goes through, and at both sides of it.
    for (at, key) in [15_000, 14_990, 15_010].into_iter().flat_map(|n| [(n, known.to_string()), (n, form.clone())]) {
        let p = place();
        p.user.answers.lock().unwrap().extend([Answer::No, Answer::Yes]);
        let text = format!("{}{key}{}", "ab ".repeat(at / 3), "cd ".repeat(9_000));
        let out = quiet("Out", move || Plan { says: Some(text.clone()), ..Access::Outside.into() });
        // The second try, in a later turn, is asked as one after a no.
        let mut c = p.config(vec![calls(&[("Out", json!({}))]), says("1"), calls(&[("Out", json!({}))]), says("2"), calls(&[bash("echo ask")]), says("3")]);
        c.plugins.push(adds(vec![out]));
        c.settings.hide_key("ZOO", known);
        let mut a = session::start(c).await.unwrap();
        for _ in 0..3 {
            a.say("go on", &mut |_| {}).await.unwrap();
        }
        let all = p.all();
        let short: Vec<_> = all.iter().map(|d| (d.tool.as_str(), d.asked.as_deref(), d.says.as_ref().map(|s| s.len() > 29_000))).collect();
        assert_eq!(short, [("Out", Some("NoReviewer"), Some(true)), ("Out", Some("DeclinedBefore"), Some(true)), ("Bash", Some("NoReviewer"), None)]);
        let table = table(&p);
        assert!(!table.contains("Zebra-77") && !table.contains("a1B2a1B2"), "{at}");
        // 7. In the exports too.
        let rows = cells(&p.export(&Wanted::default(), Format::Csv));
        assert!(rows.iter().all(|r| r.len() == 17) && rows[1][14].contains("bytes were left out"));
    }
}

// ---- 4. PartOf

fn part_of(what: &str) -> Wanted {
    Wanted { part_of: Some(what.into()), ..Wanted::default() }
}

#[tokio::test]
async fn work_with_a_long_name_is_found_by_that_name() {
    let p = place();
    let name = |end: &str| format!("goal: {} in {end}, {}", "write the report ".repeat(20), "with all its parts ".repeat(20));
    drop(p.does(vec![("Nope", json!({}))], |c| c.part_of.set(Some(&name("June")))).await);
    drop(p.does(vec![("Nope", json!({}))], |c| c.part_of.set(Some(&name("July")))).await);
    println!("kept: {:?}", p.all().iter().map(|d| d.part_of.clone()).collect::<Vec<_>>());
    let kept = p.all()[0].part_of.clone().unwrap();
    assert_eq!((p.found(&part_of(&name("June"))).len(), p.found(&part_of(&kept)).len()), (1, 1), "by what was set, and by what was kept");
}

#[tokio::test]
async fn work_with_a_key_or_the_sign_0_in_its_name_is_found_by_that_name() {
    let mut bad = vec![];
    // One with a key that only the settings know is kept without it, so it is not found by that.
    for name in [format!("goal ghp_{}", "a1B2".repeat(9)), "goal\u{0} 7".into(), "goal '7\" \\ %_\u{202e}\n".into(), "".into()] {
        let p = place();
        drop(p.does(vec![("Nope", json!({}))], |c| {
            c.settings.hide_key("ZOO", "Zebra-77-stripes");
            c.part_of.set(Some(&name));
        }).await);
        let found = p.store().decisions(&part_of(&name), None, 9).map(|d| d.len());
        if !matches!(found, Ok(1)) {
            bad.push(format!("{name:?}: {found:?}, kept as {:?}", p.all()[0].part_of));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[tokio::test]
async fn no_half_of_a_key_is_left_in_the_name_of_the_work() {
    for key in ["Zebra-77-stripes-and-more-of-them-9142".to_string(), format!("ghp_{}", "a1B2".repeat(9))] {
        let p = place();
        drop(p.does(vec![("Nope", json!({}))], |c| {
            c.settings.hide_key("ZOO", "Zebra-77-stripes-and-more-of-them-9142");
            c.part_of.set(Some(&format!("{}{key}{}", "x ".repeat(115), " y".repeat(300))));
        }).await);
        let table = table(&p);
        assert!(!table.contains(&key[..16]), "{:?}", p.all()[0].part_of);
    }
}

/// Two calls that may run side by side are decided one after the other. While the second waits for the user, the next goal begins.
#[tokio::test]
async fn a_decision_has_the_work_that_went_on_when_it_was_made() {
    let p = place();
    let work = PartOf::default();
    work.set(Some("goal 7"));
    let mut c = p.config(vec![calls(&[("Side", json!({})), ("Asks", json!({}))]), says("done")]);
    c.plugins.push(adds(vec![
        tool("Side", true, || Access::Own.into(), |_| Box::pin(async { Output::ok("") })),
        tool("Asks", true, || Access::Outside.into(), |_| Box::pin(async { Output::ok("") })),
    ]));
    c.part_of = work.clone();
    c.approver = Arc::new(Asked(move |_, _: &Question| { work.set(Some("goal 8")); Answer::Yes }, AtomicUsize::new(0)));
    session::start(c).await.unwrap().say("do", &mut |_| {}).await.unwrap();
    let all: Vec<_> = p.all().into_iter().map(|d| (d.tool, d.part_of.unwrap())).collect();
    assert_eq!(all[0], ("Side".into(), "goal 7".to_string()), "{all:?}");
}

// ---- 2. A line that the store refuses

/// The table is away for the first yes, and back at the second question.
async fn away_for_one(inner: bool) {
    let p = place();
    let call = bash("echo x >> made.txt");
    // A tool that tries again by itself, or else the model does.
    let mut replies = vec![calls(&[bash("echo first")]), says("1")];
    match inner {
        true => replies.push(calls(&[("Twice", json!({"name": call.0, "input": call.1}))])),
        false => replies.extend([calls(std::slice::from_ref(&call)), calls(&[call])]),
    }
    replies.extend([calls(&[bash("echo last")]), says("2")]);
    let mut c = p.config(replies);
    let told = Arc::new(Mutex::new(vec![]));
    let to = told.clone();
    c.options.events = Some(Listener::new(move |e| if let Event::NotSaved { why } = e { to.lock().unwrap().push(why.clone()) }));
    let twice = tool("Twice", false, || Access::Own.into(), |job| {
        let (caller, input) = (job.caller().unwrap(), job.input().clone());
        Box::pin(async move {
            let one = || caller.call(input["name"].as_str().unwrap(), input["input"].clone());
            let (first, second) = (one().await, one().await);
            assert!(first.ran && second.ran, "{first:?} {second:?}");
            Output::ok("")
        })
    });
    c.plugins.push(adds(vec![twice]));
    let folder = p.folder.clone();
    let asked = Arc::new(Asked(move |n, _: &Question| {
        match n {
            1 => stores::beside(&folder, "ALTER TABLE misan.decisions RENAME TO away"),
            2 => stores::beside(&folder, "ALTER TABLE misan.away RENAME TO decisions"),
            _ => {}
        }
        Answer::Yes
    }, AtomicUsize::new(0)));
    c.approver = asked.clone();
    let mut a = session::start(c).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    a.say("two", &mut |_| {}).await.unwrap();
    let made = std::fs::read_to_string(p.root.join("made.txt")).unwrap_or_default();
    // The session goes on, and the user heard why once.
    assert_eq!((made.lines().count(), asked.1.load(SeqCst), a.is_saved()), (2, 4, Some(true)));
    assert_eq!(told.lock().unwrap().len(), 1, "{told:?}");
    // What was missing is saved after all, so no gap is left.
    let all = p.found(&Wanted { tool: Some("Bash".into()), words: "made.txt".into(), ..Wanted::default() });
    assert_eq!(all.iter().filter(|d| d.decided == Outcome::Allowed).count(), 2, "{all:?}");
    assert!(p.store().gaps(&Wanted::default()).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_whose_line_is_refused_runs_and_has_its_line_later() {
    away_for_one(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_inner_call_whose_line_is_refused_runs_and_has_its_line_later() {
    away_for_one(true).await;
}

/// Another run of the session that saves all takes away no gap of an earlier one.
#[tokio::test]
async fn a_gap_stays_when_the_session_goes_on_in_another_run() {
    let p = place();
    let one = || calls(&[bash("echo x")]);
    let mut a = session::start(p.config(vec![one(), says("1"), one(), says("2")])).await.unwrap();
    p.user.answers.lock().unwrap().extend([Answer::Yes, Answer::Yes, Answer::Yes]);
    a.say("one", &mut |_| {}).await.unwrap();
    stores::beside(&p.folder, "ALTER TABLE misan.decisions RENAME TO away");
    a.say("two", &mut |_| {}).await.unwrap();
    drop(a);
    stores::beside(&p.folder, "ALTER TABLE misan.away RENAME TO decisions");
    let mut c = p.config(vec![one(), says("3")]);
    c.resume = Some(p.ids().remove(0));
    session::start(c).await.unwrap().say("three", &mut |_| {}).await.unwrap();
    assert_eq!((p.all().len(), p.store().gaps(&Wanted::default()).unwrap().len()), (2, 1));
}

// ---- 3. An earlier yes

fn before() -> Option<String> {
    Some("version 2 of the tool x".into())
}

/// Without the rule this call would be asked about, so it is the rule that let it pass and not the earlier yes.
#[tokio::test]
async fn an_allow_rule_that_lets_a_call_pass_is_what_decided() {
    let p = place();
    let out = || adds(vec![quiet("Out", || Plan { agreed: before(), ..Access::Outside.into() })]);
    p.user.will(Answer::No);
    drop(p.does(vec![("Out", json!({}))], |c| c.plugins.push(out())).await);
    assert_eq!(p.user.count(), 1, "it asks in spite of the earlier yes");
    drop(p.does(vec![("Out", json!({}))], |c| {
        c.plugins.push(out());
        c.settings = c.settings.clone().allow("Out").unwrap();
    }).await);
    let last = &p.all()[1];
    assert_eq!((last.decider, last.who.as_str()), (Decider::Rule, "allow rule"));
}

#[tokio::test]
async fn an_earlier_yes_changes_no_decision() {
    // By each way: what decides, with an earlier yes and without one.
    for access in ["own", "outside", "shell"] {
        for way in ["none", "deny", "ask", "always", "rule", "asks", "judge fine", "judge bad", "judge ask", "judge none", "plan"] {
            let mut both = vec![];
            for agreed in [None, before()] {
                let p = place();
                p.user.answers.lock().unwrap().extend(vec![Answer::Yes; 3]);
                let always_ask = way == "always";
                let t = quiet("It", move || {
                    let a = match access { "own" => Access::Own, "outside" => Access::Outside, _ => Access::Shell("echo a".into()) };
                    Plan { agreed: agreed.clone(), always_ask, ..a.into() }
                });
                let more: More = match way {
                    "rule" => Arc::new(|to| { to.rule(|l| (l.tool == "It").then(|| "no".into())); }),
                    "asks" => Arc::new(|to| { to.asks(|l| (l.tool == "It").then(|| "look".into())); }),
                    _ => Arc::new(|_| {}),
                };
                let command = way.strip_prefix("judge ").unwrap_or("x");
                let mut list = vec![("It", json!({"command": command}))];
                if way == "plan" {
                    list.insert(0, ("EnterPlanMode", json!({})));
                }
                drop(p.does(list, |c| {
                    c.plugins.push(Arc::new(Adds(vec![t], more)));
                    if way == "deny" { c.settings = c.settings.clone().deny("It").unwrap(); }
                    if way == "ask" { c.settings = c.settings.clone().ask("It").unwrap(); }
                    if way.starts_with("judge") { c.reviewer = Some(Arc::new(Judge)); }
                }).await);
                let lines: Vec<_> = p.all().into_iter().filter(|d| d.tool == "It").map(|d| (d.decider, d.decided, d.who, d.asked)).collect();
                both.push((p.user.count(), lines));
            }
            let (without, with) = (&both[0], &both[1]);
            println!("{access} {way}: {without:?} / {with:?}");
            let same = without == with;
            let named = with.1.len() == 1 && with.1[0].2.starts_with("user, before: ") && without.1[0].0 == Decider::Rule && without.1[0].1 == Outcome::Allowed;
            assert!(without.0 == with.0 && (same || named), "{access} {way}: {without:?} / {with:?}");
        }
    }
}

// ---- 1. The loop

/// Makes one call, which it gets as `[name, input]`.
fn calls_one() -> Made {
    tool("Calls", false, || Access::Own.into(), |job| {
        let (caller, input) = (job.caller().unwrap(), job.input().clone());
        Box::pin(async move { Output::ok(caller.call(input["name"].as_str().unwrap(), input["input"].clone()).await.text) })
    })
}

/// The user's answer brings a stop along, as [`Steer::stop`] in a program does. For a call of the model, nothing starts after it.
async fn runs_after_stop(inner: bool) -> bool {
    let p = place();
    let ran = Arc::new(AtomicUsize::new(0));
    let r = ran.clone();
    let marks = tool("Marks", false, || Access::Outside.into(), move |_| {
        r.fetch_add(1, SeqCst);
        Box::pin(async { Output::ok("") })
    });
    let call = if inner { ("Calls", json!({"name": "Marks", "input": {}})) } else { ("Marks", json!({})) };
    let mut c = p.config(vec![calls(&[call]), says("done")]);
    c.plugins.push(adds(vec![marks, calls_one()]));
    let steer = Arc::new(Mutex::new(None::<Steer>));
    let s = steer.clone();
    c.approver = Arc::new(Asked(move |_, _: &Question| { s.lock().unwrap().as_ref().unwrap().stop(); Answer::Yes }, AtomicUsize::new(0)));
    let mut a = session::start(c).await.unwrap();
    *steer.lock().unwrap() = Some(a.steer());
    let _ = a.say("do the work", &mut |_| {}).await;
    ran.load(SeqCst) > 0
}

#[tokio::test(flavor = "multi_thread")]
async fn an_inner_call_does_not_start_after_a_stop() {
    assert!(!runs_after_stop(false).await, "a call of the model");
    assert!(!runs_after_stop(true).await, "a call of a tool");
}

/// How long after the table is free again the first inner call starts, while the tool goes on making calls.
async fn start_after(new_ones: usize) -> Duration {
    let p = place();
    let first = Arc::new(Mutex::new(None::<Instant>));
    let free = Arc::new(Mutex::new(None::<Instant>));
    let f = first.clone();
    let side = tool("Side", true, || Access::Own.into(), move |_| {
        f.lock().unwrap().get_or_insert_with(Instant::now);
        Box::pin(async { Output::ok("") })
    });
    let (folder, fr) = (p.folder.clone(), free.clone());
    let many = tool("Many", false, || Access::Own.into(), move |job| {
        let (caller, folder, free) = (job.caller().unwrap(), folder.clone(), fr.clone());
        Box::pin(async move {
            let held = tokio::task::spawn_blocking(move || hold(&folder, 1.0)).await.unwrap();
            std::thread::spawn(move || { held.join().unwrap(); *free.lock().unwrap() = Some(Instant::now()); });
            // One every 200 ms, as a script that looks at something again and again.
            let all = (0..new_ones).map(|i| {
                let caller = caller.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(200 * i as u64)).await;
                    caller.call("Side", json!({"i": i})).await
                }
            });
            let ran = futures::future::join_all(all).await.iter().filter(|a| a.ran).count();
            Output::ok(ran.to_string())
        })
    });
    drop(p.does(vec![("Many", json!({}))], |c| c.plugins.push(adds(vec![side, many]))).await);
    assert_eq!(p.found(&Wanted { tool: Some("Side".into()), ..Wanted::default() }).len(), new_ones);
    let (first, free) = (first.lock().unwrap().unwrap(), free.lock().unwrap().unwrap());
    first.saturating_duration_since(free)
}

#[tokio::test(flavor = "multi_thread")]
async fn new_calls_do_not_hold_up_one_whose_line_is_saved() {
    let (one, many) = (start_after(1).await, start_after(60).await);
    println!("alone it starts {one:?} after the table is free, with others that come every 200 ms {many:?}");
    assert!(many < Duration::from_secs(3), "{one:?} and {many:?}");
}

/// Each call has a time limit below the pause of the loop and is made again: none ever starts, though the database is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_tool_that_tries_again_after_a_short_time_gets_through() {
    let p = place();
    let folder = p.folder.clone();
    let side = tool("Side", true, || Access::Own.into(), |_| Box::pin(async { Output::ok("") }));
    let tries = tool("Tries", false, || Access::Own.into(), move |job| {
        let (caller, folder) = (job.caller().unwrap(), folder.clone());
        Box::pin(async move {
            let _held = tokio::task::spawn_blocking(move || hold(&folder, 1.0)).await.unwrap();
            let since = Instant::now();
            while since.elapsed() < Duration::from_secs(15) {
                if let Ok(a) = tokio::time::timeout(Duration::from_millis(200), caller.call("Side", json!({}))).await {
                    return Output::ok(format!("{} after {:?}", a.ran, since.elapsed()));
                }
            }
            Output::ok("never")
        })
    });
    let a = p.does(vec![("Tries", json!({}))], |c| c.plugins.push(adds(vec![side, tries]))).await;
    drop(a);
    let gave = stores::ask(&p.folder, "SELECT string_agg(data, ' ') FROM misan.events WHERE kind = 'done'");
    assert!(gave.contains("true after"), "{gave}");
}

/// Many inner calls of both kinds, some of which nobody waits for any more, while the table is held, and then renamed.
#[tokio::test(flavor = "multi_thread")]
async fn many_inner_calls_with_the_table_away_and_back() {
    let p = place();
    let (now, alone, bad, ran) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(vec![])));
    let make = |name: &str, parallel: bool| {
        let (now, alone, bad, ran, folder) = (now.clone(), alone.clone(), bad.clone(), ran.clone(), p.folder.clone());
        tool(name, parallel, || Access::Own.into(), move |job| {
            let (now, alone, bad) = (now.clone(), alone.clone(), bad.clone());
            let i = job.input()["i"].as_u64().unwrap();
            ran.lock().unwrap().push(i);
            // Its line has to be there, as another program sees it. A second question would wait for the renamed table.
            // In the second wave there is no table, and they run all the same.
            let sql = format!("SELECT count(*)::text FROM misan.decisions WHERE input = '{{\"i\":{i}}}'");
            let there = (100..200).contains(&i) || stores::ask(&folder, &sql) == "1";
            Box::pin(async move {
                struct Out(Arc<AtomicUsize>, Option<Arc<AtomicUsize>>);
                impl Drop for Out {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, SeqCst);
                        if let Some(a) = &self.1 { a.fetch_sub(1, SeqCst); }
                    }
                }
                now.fetch_add(1, SeqCst);
                if !parallel { alone.fetch_add(1, SeqCst); }
                let _out = Out(now.clone(), (!parallel).then(|| alone.clone()));
                for _ in 0..5 {
                    if !there || (alone.load(SeqCst) > 0 && now.load(SeqCst) > 1) { bad.fetch_add(1, SeqCst); }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Output::ok("ran")
            })
        })
    };
    let gave = Arc::new(Mutex::new(vec![]));
    let (g, folder) = (gave.clone(), p.folder.clone());
    let many = tool("Many", false, || Access::Own.into(), move |job| {
        let (caller, folder, g) = (job.caller().unwrap(), folder.clone(), g.clone());
        Box::pin(async move {
            let wave = |from: u64| {
                let caller = caller.clone();
                async move {
                    futures::future::join_all((from..from + 30).map(|i| {
                        let caller = caller.clone();
                        async move {
                            let call = caller.call(if i % 3 == 0 { "Alone" } else { "Side" }, json!({"i": i}));
                            if i % 5 == 0 {
                                return tokio::time::timeout(Duration::from_millis(40 * (i % 30)), call).await.ok().map(|a| (i, a.ran));
                            }
                            Some((i, call.await.ran))
                        }
                    })).await
                }
            };
            for (n, away) in [false, true, false].into_iter().enumerate() {
                let f = folder.clone();
                if away {
                    tokio::task::spawn_blocking(move || stores::beside(&f, "ALTER TABLE misan.decisions RENAME TO away")).await.unwrap();
                } else if n == 0 {
                    drop(tokio::task::spawn_blocking(move || hold(&f, 7.0)).await.unwrap());
                }
                let got = wave(n as u64 * 100).await;
                g.lock().unwrap().push(got.into_iter().flatten().collect::<Vec<_>>());
                if away {
                    let f = folder.clone();
                    tokio::task::spawn_blocking(move || stores::beside(&f, "ALTER TABLE misan.away RENAME TO decisions")).await.unwrap();
                }
            }
            Output::ok("")
        })
    });
    let (side, one) = (make("Side", true), make("Alone", false));
    let done = tokio::time::timeout(Duration::from_secs(90), p.does(vec![("Many", json!({}))], |c| c.plugins.push(adds(vec![side, one, many])))).await;
    let gave = gave.lock().unwrap().clone();
    println!("{gave:?}");
    drop(done.expect("it hangs"));
    let mut ran = ran.lock().unwrap().clone();
    let n = ran.len();
    ran.sort();
    ran.dedup();
    assert_eq!((ran.len(), bad.load(SeqCst)), (n, 0), "twice, beside others, or without a line");
    // All have a line in the end, also those of the second wave.
    let (sql, gaps) = ("SELECT count(DISTINCT input)::text FROM misan.decisions WHERE tool IN ('Side', 'Alone')", p.store().gaps(&Wanted::default()).unwrap());
    assert!(stores::ask(&p.folder, sql).parse::<usize>().unwrap() >= n && gaps.is_empty(), "{gaps:?}");
    // Those that somebody waited for all ran, also in the second wave.
    for (n, wave) in gave.iter().enumerate() {
        assert!(wave.len() >= 24 && wave.iter().all(|(i, r)| *r && ran.contains(i)), "wave {n}: {wave:?}");
    }
}

// ---- 5. Outside of a session

#[tokio::test]
async fn strange_notes_are_kept_and_are_no_session() {
    let p = place();
    drop(p.does(vec![("Nope", json!({}))], |_| {}).await);
    let id = p.ids().remove(0);
    let s = p.store();
    let form = format!("ghp_{}", "a1B2".repeat(9));
    let mut deep = json!("bottom");
    for _ in 0..125 {
        deep = json!([deep]);
    }
    let list = [("", json!(null)), ("a\0b", json!({"\0": "\0"})), ("=1+1", json!("x".repeat(3_000_000))), ("walnut", json!(vec!["ab"; 300_000])), ("d", deep),
        (form.as_str(), json!({form.clone(): form.clone()})), ("same", json!({})), ("same", json!({}))];
    for (what, input) in &list {
        let (who, why) = (format!("user {form}"), format!("{form}\n=2+2"));
        s.note_decision(&Outside { who: &who, why: Some(&why), asked_by: Some(&form), ..Outside::user(what, input, Outcome::Allowed) }).unwrap();
    }
    s.delete(&id).unwrap();
    drop(s);
    let all = p.all();
    assert_eq!((all.len(), all.iter().all(|d| d.session.is_empty())), (list.len(), true));
    let s = p.store();
    let any = Which { archived: true, ..Which::default() };
    assert_eq!((s.list(&any).unwrap().len(), s.search("walnut", 9).unwrap().len(), s.get("").is_err(), s.branch("").is_err()), (0, 0, true, true));
    assert!(!table(&p).contains("a1B2a1B2"));
    for t in ["events", "state", "steps", "words", "sessions"] {
        assert_eq!(stores::ask(&p.folder, &format!("SELECT count(*)::text FROM misan.{t} WHERE {} = ''", if t == "sessions" { "id" } else { "session" })), "0", "{t}");
    }
    assert_eq!(p.export(&Wanted::default(), Format::JsonLines).lines().filter(|l| serde_json::from_str::<Value>(l).is_ok()).count(), list.len());
    assert!(cells(&p.export(&Wanted::default(), Format::Csv)).iter().flatten().all(|c| !c.starts_with('=')));
}

/// All else that saves waits 5 seconds at most for a table that another program holds.
#[tokio::test]
async fn a_note_does_not_wait_longer_than_a_session_does() {
    let p = place();
    let s = p.store();
    let held = hold(&p.folder, 12.0);
    let since = Instant::now();
    let done = s.note_decision(&Outside::user("x", &json!({}), Outcome::Allowed));
    let took = since.elapsed();
    held.join().unwrap();
    println!("{done:?} after {took:?}");
    assert!(took < Duration::from_secs(8), "{took:?}");
}
