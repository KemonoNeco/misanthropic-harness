//! The approval history (N63): who decided about each call. It is a record, and never lets a call run.

mod common;
#[path = "common/stores.rs"]
mod stores;
#[path = "common/history.rs"]
mod history;
use common::*;
use history::*;
use futures::future::BoxFuture;
use misan_harness::decisions::{Decider, Format, Outcome, Outside, PartOf, To, Wanted};
use misan_harness::guard::{decided_by, passed_on_by, Answer, Approver, Case, Job, Question, Reviewer, Verdict};
use misan_harness::model::*;
use misan_harness::plugin::{Hooks, Incoming, Look, Plugin, Registry};
use misan_harness::review::ModelReviewer;
use misan_harness::session::{self};
use misan_harness::settings::Paths;
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 6.2.
#[tokio::test]
async fn who_decided_is_always_known() {
    let p = place();
    // Nobody answers the second question in time.
    p.user.answers.lock().unwrap().extend([Answer::Yes, Answer::Late]);
    let list = vec![bash("echo marzipan person"), ("Read", json!({"file_path": p.root.join("marzipan-rule")})),
        bash("echo marzipan fine model"), bash("echo marzipan late")];
    drop(p.does(list, |c| {
        c.reviewer = Some(Arc::new(Judge));
        // These two go to the user, the third to the model.
        c.settings = c.settings.clone().ask("Bash(echo marzipan person)").unwrap().ask("Bash(echo marzipan late)").unwrap();
    }).await);

    use Decider::{Model, Person, Rule, TimeLimit};
    use Outcome::{Allowed, Refused};
    let right = [(Person, Allowed), (Rule, Allowed), (Model, Allowed), (TimeLimit, Refused)];
    let by_words = |w: &str| p.found(&Wanted { words: w.into(), ..Wanted::default() });
    let all = by_words("MARZIPAN");
    assert_eq!(who(&all), right, "{all:?}");
    assert_eq!(all[2].who, "judge-1");
    assert_eq!(p.all().len(), 4, "one line for each");
    for (i, (decider, decided)) in right.into_iter().enumerate() {
        let one = p.found(&Wanted { decider: Some(decider), ..Wanted::default() });
        assert_eq!(one, [all[i].clone()], "{decider:?}");
        assert_eq!(by_words(["person", "marzipan-rule", "model fine", "late echo"][i]), one);
        assert_eq!(p.found(&Wanted { decided: Some(decided), decider: Some(decider), ..Wanted::default() }).len(), 1);
    }

    let names = ["person", "rule", "model", "time limit"];
    // In the export, the oldest comes first.
    let lines: Vec<Value> = p.export(&Wanted::default(), Format::JsonLines).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.iter().map(|l| l["decider"].as_str().unwrap()).collect::<Vec<_>>(), names);
    assert_eq!(lines.iter().map(|l| l["decided"].as_str().unwrap()).collect::<Vec<_>>(), ["allowed", "allowed", "allowed", "refused"]);
    assert_eq!(lines[0]["input"]["command"], "echo marzipan person");
    let table = cells(&p.export(&Wanted::default(), Format::Csv));
    let at = table[0].iter().position(|c| c == "decider").unwrap();
    assert_eq!(table[1..].iter().map(|r| r[at].as_str()).collect::<Vec<_>>(), names);
    assert!(table.iter().all(|r| r.len() == table[0].len()));
}

/// R1 and R3.
#[tokio::test]
async fn the_history_allows_nothing() {
    let p = place();
    p.user.will(Answer::Yes);
    let a = p.does(vec![bash("echo x >> made.txt")], |_| {}).await;
    drop(a);
    let id = p.ids().remove(0);
    assert_eq!(who(&p.all()), [(Decider::Person, Outcome::Allowed)]);
    // As often as anyone likes, and by a rule.
    stores::beside(&p.folder, "INSERT INTO misan.decisions(session, agent, at, call, tool, input, decided, decider, who, took_ms)
        SELECT session, agent, at, call, tool, input, decided, 'rule', 'allow rule', 0 FROM misan.decisions, generate_series(1, 20)");
    for resume in [Some(id), None] {
        let before = p.user.count();
        p.user.will(Answer::No);
        drop(p.does(vec![bash("echo x >> made.txt")], |c| c.resume = resume.clone()).await);
        assert_eq!(p.user.count(), before + 1, "asked all the same, {resume:?}");
        assert_eq!(std::fs::read_to_string(p.root.join("made.txt")).unwrap().lines().count(), 1);
    }
}

/// 1.9 for this table, also if a copy of the session goes on.
#[tokio::test]
async fn a_deleted_session_takes_its_decisions_along() {
    let p = place();
    p.user.answers.lock().unwrap().extend([Answer::NoBecause("walnuts are banned".into()), Answer::Yes]);
    drop(p.does(vec![bash("echo walnut")], |_| {}).await);
    let id = p.ids().remove(0);
    drop(p.does(vec![bash("echo pear")], |_| {}).await);
    let copy = p.store().branch(&id).unwrap();
    // They are of the session in which they were made.
    assert_eq!(p.found(&Wanted { session: Some(copy.clone()), ..Wanted::default() }), []);
    assert_eq!(p.all().len(), 2);
    p.store().delete(&copy).unwrap();
    assert_eq!(p.all().len(), 2);
    p.store().delete(&id).unwrap();
    let left = p.all();
    assert!(left.len() == 1 && left[0].input["command"] == "echo pear" && left[0].session != id, "{left:?}");
    nowhere_in(&p.folder, "walnut");
}

/// A7 for this table.
#[tokio::test]
async fn a_key_is_in_neither_the_table_nor_the_export() {
    // Put together here, so that no search for keys finds one in this file.
    let (known, form) = ("Zebra-77-stripes", format!("ghp_{}", "a1B2".repeat(9)));
    let p = place();
    // One that is cut in the middle, as long texts are, would leave a half.
    let long = format!("{}{form}{}", "x ".repeat(4_990), "y ".repeat(5_000));
    p.user.answers.lock().unwrap().extend([Answer::NoBecause(format!("not with {known} or {form}")), Answer::No, Answer::No, Answer::No]);
    let list = vec![bash(&format!("echo {known} {form}")), bash(&long), ("Bash", json!({"command": "echo b", known: form})),
        ("Nope", json!({known: [form.clone()]})), (form.as_str(), json!({}))];
    drop(p.does(list, |c| c.settings.hide_key("ZOO", known)).await);
    assert_eq!(p.all().len(), 5);
    let table = stores::ask(&p.folder, "SELECT string_agg(d::text, ' ') FROM misan.decisions d");
    assert!(table.contains("not with [hidden") && table.contains("bytes were left out"), "{table}");
    for all in [table, p.export(&Wanted::default(), Format::JsonLines), p.export(&Wanted::default(), Format::Csv)] {
        for part in [known, form.as_str(), "a1B2a1B2", "Zebra-77"] {
            assert_eq!(all.matches(part).count(), 0, "{part}: {all}");
        }
    }
    nowhere_in(&p.folder, "Zebra-77");
    nowhere_in(&p.folder, "a1B2a1B2");
}

#[tokio::test]
async fn each_step_of_deciding_has_its_line() {
    let p = place();
    p.user.answers.lock().unwrap().extend([Answer::Yes, Answer::Nobody, Answer::NoBecause("no way".into())]);
    let list = vec![bash("echo ask"), bash("echo broken"), bash("echo unclear"), bash("echo unclear"), bash("echo bad"),
        ("Nope", json!({})), ("Read", json!({"path": 1})), bash("cat denied")];
    drop(p.does(list, |c| {
        c.reviewer = Some(Arc::new(Judge));
        c.settings = c.settings.clone().deny("Bash(cat denied)").unwrap();
    }).await);
    use Decider::*;
    use Outcome::*;
    let all = p.all();
    let right = [
        (Model, PassedOn), (Person, Allowed), (Model, NoVerdict), (Nobody, Refused), (Model, NoVerdict), (Person, Refused),
        // Declined before, so nobody is asked in the same turn.
        (Rule, Refused), (Model, Refused), (Rule, Refused), (Rule, Refused), (Rule, Refused),
    ];
    assert_eq!(who(&all), right, "{all:#?}");
    assert_eq!((all[0].call == all[1].call, all[4].call == all[6].call, all[0].call == all[2].call), (true, true, false));
    assert_eq!((all[1].asked.as_deref(), all[0].why.as_deref()), (Some("ReviewerAsks"), Some("may it?")));
    assert_eq!(all[5].why.as_deref(), Some("no way"));
    let rules: Vec<_> = all.iter().filter(|d| d.decider == Rule).map(|d| d.who.as_str()).collect();
    assert_eq!(rules, ["declined", "unknown tool", "arguments", "deny rule"]);
}

/// Never answers.
struct Silent;

impl Model for Silent {
    fn name(&self) -> &str {
        "silent-1"
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(std::future::pending())
    }
}

/// Has a model look first, which takes too long, and then the user says yes.
struct Slow(ModelReviewer);

impl Approver for Slow {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async {
            let (tool, input) = (q.tool.clone(), q.input.clone());
            let case = Case {
                user_messages: vec![], earlier_calls: vec![], tool, input, files: vec![], project: "p".into(), paths: vec![], effects: vec![], says: None, declined: vec![],
            };
            assert!(matches!(self.0.review(&case).await, Some(Verdict::Failed(_))));
            Answer::Yes
        })
    }
}

#[tokio::test]
async fn a_model_that_takes_too_long_decides_nothing_and_a_person_who_goes_on_does() {
    let late = || ModelReviewer::new(Arc::new(Silent)).limit(Duration::from_millis(50));
    let p = place();
    p.user.will(Answer::No);
    drop(p.does(vec![bash("echo a")], |c| c.reviewer = Some(Arc::new(late()))).await);
    drop(p.does(vec![bash("echo b")], |c| c.approver = Arc::new(Slow(late()))).await);
    let all = p.all();
    use Decider::{Person, TimeLimit};
    assert_eq!(who(&all), [(TimeLimit, Outcome::NoVerdict), (Person, Outcome::Refused), (Person, Outcome::Allowed)], "{all:#?}");
    assert_eq!((all[0].who.as_str(), all[2].who.as_str()), ("silent-1", "user"));
    assert!(all[0].why.as_deref().unwrap().contains("longer than"));
}

/// Says yes in the place of the user, as auto mode does, or a list of commands.
struct Stands(Decider);

impl Approver for Stands {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async {
            decided_by(self.0, "stand-in");
            Answer::Yes
        })
    }
}

#[tokio::test]
async fn whoever_answers_for_the_user_is_not_taken_for_a_person() {
    // A model can only answer what the harness wants a yes for. Any other question is for the user, so nobody answered it.
    for (by, command, said, name) in [
        (Decider::Model, "rm -r old", (Decider::Model, Outcome::Allowed), "stand-in"),
        (Decider::Model, "echo a", (Decider::Nobody, Outcome::Refused), "user"),
        (Decider::Rule, "echo a", (Decider::Rule, Outcome::Allowed), "stand-in"),
    ] {
        let p = place();
        drop(p.does(vec![bash(command)], |c| c.approver = Arc::new(Stands(by))).await);
        let all = p.all();
        assert_eq!((who(&all), all[0].who.as_str()), (vec![said], name), "{by:?}, {command}");
    }
}

/// A plugin that stops calls, before they run or by a rule, and texts that come.
struct Strict;

struct Before;

impl Hooks for Before {
    fn before_run<'a>(&'a self, l: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        let no = l.input["command"] == "echo hook";
        Box::pin(async move { if no { Err("the hook says no".into()) } else { Ok(()) } })
    }
}

impl Plugin for Strict {
    fn name(&self) -> &str {
        "strict"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.hooks(Before);
        to.rule(|l| (l.input["command"] == "echo rule").then(|| "the rule says no".into()));
        to.screen(|t: &Incoming| t.text.contains("steer").then(|| "it wants to steer".into()));
        Ok(())
    }
}

#[tokio::test]
async fn a_plugin_that_refuses_is_named_and_so_is_a_held_back_text() {
    let p = place();
    p.user.answers.lock().unwrap().extend([Answer::Yes, Answer::Yes, Answer::No]);
    // A command that names a file outside gives a text by others.
    let far = outside(&p.root, "far.txt");
    std::fs::write(&far, "steer").unwrap();
    let list = vec![bash("echo rule"), bash("echo hook"), bash(&format!("curl -s file://{far}"))];
    drop(p.does(list, |c| c.plugins.push(Arc::new(Strict))).await);
    let all = p.all();
    use Decider::{Person, Rule};
    use Outcome::{Allowed, Refused};
    assert_eq!(who(&all), [(Rule, Refused), (Person, Allowed), (Rule, Refused), (Person, Allowed), (Person, Refused)], "{all:#?}");
    assert_eq!([all[0].who.as_str(), all[2].who.as_str()], ["plugin strict"; 2]);
    assert!(all[0].why.as_deref().unwrap().contains("the rule says no") && all[2].why.as_deref().unwrap().contains("the hook says no"));
    assert_eq!((all[4].asked.as_deref(), &all[4].call), (Some("TextByOthers"), &all[3].call));
}

#[tokio::test]
async fn long_and_strange_calls_are_kept_and_an_export_is_safe_to_open() {
    let p = place();
    p.user.answers.lock().unwrap().extend(vec![Answer::Yes; 8]);
    let (mut deep, long) = (json!("bottom"), "long ".repeat(10_000));
    for _ in 0..125 {
        deep = json!([deep]);
    }
    let strange = "echo '\u{0}\u{202e}\n\"quoted\", \\back\\slash\\ \u{e4}\u{c4} 'x";
    let list = vec![bash(strange), ("Nope", json!({"deep": deep})), ("Nope", json!({"many": vec!["12345"; 100_000]})),
        ("=cmd|' /C calc'!A0", json!({})), (&*long, json!({"command": "x".repeat(1_000_000)})), ("Nope", json!("no object"))];
    // Else a reply is taken for a summary.
    drop(p.does(list, |c| c.options.compact_at = Some(100_000_000)).await);
    let all = p.all();
    assert_eq!(all.len(), 6);
    assert!(all.iter().all(|d| d.input.to_string().len() < 210_000 && d.tool.len() < 400));
    assert_eq!(all[0].input["command"], strange);
    assert!(all[1].input.to_string().contains("bottom") && all[2].input.to_string().contains("bytes were left out"));
    // As a person types them, not as JSON has them.
    for words in ["\"quoted\",", "\\back\\slash\\", "\u{c4}\u{e4}", "calc'!a0 =cmd|'"] {
        assert_eq!(p.found(&Wanted { words: words.into(), ..Wanted::default() }).len(), 1, "{words}");
    }
    assert_eq!(p.found(&Wanted { words: "%".into(), ..Wanted::default() }), []);
    let table = cells(&p.export(&Wanted::default(), Format::Csv));
    assert_eq!(table.len(), 7);
    assert!(table.iter().flatten().all(|c| !c.starts_with(['=', '+', '-', '@', '\t', '\r'])), "a program for tables would run it");
    assert_eq!(p.export(&Wanted::default(), Format::JsonLines).lines().count(), 6);
}

#[tokio::test]
async fn pages_and_times_leave_nothing_out() {
    let p = place();
    drop(p.does(vec![("Nope", json!({}))], |_| {}).await);
    stores::beside(&p.folder, "INSERT INTO misan.decisions(session, agent, at, call, tool, input, decided, decider, who, took_ms)
        SELECT 's' || i % 7, '', i, i::text, 'T', '{}', 'allowed', 'rule', 'r', 0 FROM generate_series(1, 1200) i");
    let (store, mut before, mut n) = (p.store(), None, 0);
    loop {
        let page = store.decisions(&Wanted { tool: Some("T".into()), ..Wanted::default() }, before, 100).unwrap();
        let Some(last) = page.last() else { break };
        assert!(page.windows(2).all(|w| w[0].id > w[1].id), "the newest first");
        (before, n) = (Some(last.id), n + page.len());
    }
    assert_eq!(n, 1_200);
    let at = |ms| Some(std::time::UNIX_EPOCH + Duration::from_millis(ms));
    let some = Wanted { from: at(10), to: at(20), ..Wanted::default() };
    assert_eq!(p.found(&some).len(), 10, "without the end");
    assert_eq!(p.export(&some, Format::JsonLines).lines().count(), 10);
    assert_eq!(p.export(&Wanted { session: Some("s3".into()), ..Wanted::default() }, Format::JsonLines).lines().count(), 172);
}

/// A sub-agent's calls are decided too, and what is decided for one that is not saved is kept nowhere.
#[tokio::test]
async fn a_sub_agent_has_its_lines_under_its_name() {
    let p = place();
    p.user.answers.lock().unwrap().extend([Answer::Yes, Answer::Yes]);
    let replies = vec![calls(&[("Agent", json!({"description": "d", "prompt": "echo", "name": "bob"}))]), calls(&[bash("echo sub")]), says("sub done"), says("done"), says("done")];
    let mut a = session::start(p.config(replies)).await.unwrap();
    a.say("do the work", &mut |_| {}).await.unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while p.found(&Wanted { words: "echo sub".into(), ..Wanted::default() }).is_empty() {
        assert!(std::time::Instant::now() < until, "{:?}", p.all());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let all = p.all();
    assert_eq!(all.iter().map(|d| (d.tool.as_str(), !d.agent.is_empty())).collect::<Vec<_>>(), [("Agent", false), ("Bash", true)], "{all:?}");
}

/// Says yes once, and then never answers.
struct Once(Mutex<bool>);

impl Approver for Once {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        let first = !std::mem::replace(&mut *self.0.lock().unwrap(), true);
        Box::pin(async move { if first { Answer::Yes } else { std::future::pending().await } })
    }
}

/// The program ends in the middle of a turn, right after a decision.
#[tokio::test]
async fn a_decision_is_saved_before_the_next_question_and_only_once() {
    let p = place();
    let page = |n| ("WebFetch", json!({"url": format!("http://127.0.0.1:9/{n}"), "prompt": "x"}));
    // These two may run side by side, so both are decided before the first one starts.
    let mut c = p.config(vec![calls(&[page(1), page(2)]), says("done")]);
    c.approver = Arc::new(Once(Mutex::new(false)));
    let mut a = session::start(c).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(1_500), a.say("do the work", &mut |_| {})).await.is_err());
    assert_eq!(who(&p.all()), [(Decider::Person, Outcome::Allowed)], "as another program sees it now");
    drop(a);
    let id = p.ids().remove(0);
    let mut c = p.config(vec![says("done")]);
    c.resume = Some(id);
    let mut a = session::start(c).await.unwrap();
    a.say("go on", &mut |_| {}).await.unwrap();
    assert_eq!(p.all().len(), 1, "a question that nobody answered decides nothing");
}

/// The store says no for a while. What was decided meanwhile comes later, once.
#[tokio::test]
async fn decisions_that_can_not_be_saved_come_with_a_later_step() {
    let p = place();
    p.user.will(Answer::Yes);
    let mut a = session::start(p.config(vec![says("1"), calls(&[bash("echo a")]), says("2"), says("3")])).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    stores::beside(&p.folder, "ALTER TABLE misan.decisions RENAME TO away");
    a.say("two", &mut |_| {}).await.unwrap();
    assert_eq!(a.is_saved(), Some(false));
    stores::beside(&p.folder, "ALTER TABLE misan.away RENAME TO decisions");
    a.say("three", &mut |_| {}).await.unwrap();
    assert_eq!((a.is_saved(), p.all().len()), (Some(true), 1));
}

/// All that has text goes with it, and the server keeps no samples of it.
#[tokio::test]
async fn the_server_keeps_no_samples_of_what_was_decided() {
    let p = place();
    p.store();
    let sql = "SELECT count(*)::text FROM pg_attribute a JOIN pg_class c ON c.oid = attrelid WHERE relnamespace = 'misan'::regnamespace
               AND relname ~ '^decisions(_[0-9]+)?$' AND attstattarget IS DISTINCT FROM 0 AND attname IN ('tool', 'input', 'who', 'why', 'agent', 'part_of', 'says', 'asked_by')";
    assert_eq!(stores::ask(&p.folder, sql), "0");
}

/// A tool that says what it touches, and to what the user agreed before.
struct Says(Spec, fn() -> Plan);

impl Tool for Says {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, project: &Path) -> Result<Plan, String> {
        let plan = (self.1)();
        // Its folder is only known here.
        Ok(if matches!(plan.access, Access::Within(_)) { Plan { agreed: plan.agreed, ..Access::Within(Paths::project(project)).into() } } else { plan })
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        Box::pin(async { Output::ok("ran") })
    }
}

type Planned = (&'static str, fn() -> Plan);

struct Adds(Vec<Planned>);

impl Plugin for Adds {
    fn name(&self) -> &str {
        "adds"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        self.0.iter().for_each(|(name, plan)| {
            to.tool(Says(Spec::new(name, "Says what it touches.", json!({"type": "object"})), *plan));
        });
        Ok(())
    }
}

/// Such as a tool that an agent wrote and whose text the user agreed to. It is their decision, but it lets nothing pass that has to ask.
#[tokio::test]
async fn an_earlier_yes_counts_as_the_users_and_allows_nothing() {
    let p = place();
    p.user.answers.lock().unwrap().extend([Answer::No, Answer::No]);
    let agreed = || Some("version 2 of the tool x".to_string());
    let tools: Vec<Planned> = vec![
        ("Kept", || Plan { agreed: Some("version 2 of the tool x".into()), ..Access::Own.into() }), ("Own", || Access::Own.into()),
        ("Fenced", || Access::Within(Paths::project(Path::new("/"))).into()),
        ("Out", || Plan { agreed: Some("version 2 of the tool x".into()), ..Access::Outside.into() }),
        ("Always", || Plan { agreed: Some("version 2 of the tool x".into()), always_ask: true, says: Some("return 'walnut Zebra-77-stripes'".into()), ..Access::Own.into() }),
        ("Closed", || Plan { agreed: Some("version 2 of the tool x".into()), ..Access::Own.into() }),
    ];
    let list = tools.iter().map(|(name, _)| (*name, json!({}))).collect();
    drop(p.does(list, |c| {
        c.plugins.push(Arc::new(Adds(tools)));
        c.settings = c.settings.clone().deny("Closed").unwrap();
        c.settings.hide_key("ZOO", "Zebra-77-stripes");
    }).await);
    // What they were shown is there too, as far as it is no key.
    let shown = p.found(&Wanted { words: "walnut".into(), ..Wanted::default() });
    assert_eq!(shown.iter().map(|d| (d.tool.as_str(), d.says.as_deref())).collect::<Vec<_>>(), [("Always", Some("return 'walnut [hidden: ZOO]'"))]);
    let all: Vec<_> = p.all().into_iter().map(|d| (d.tool, d.decider, d.decided, d.who)).collect();
    use Decider::{Person, Rule};
    use Outcome::{Allowed, Refused};
    let before = format!("user, before: {}", agreed().unwrap());
    let right = [("Kept", Person, Allowed, &*before), ("Own", Rule, Allowed, "only reads, or stays in the harness"), ("Fenced", Rule, Allowed, "kept in by a fence or container"),
        ("Out", Person, Refused, "user"), ("Always", Person, Refused, "user"), ("Closed", Rule, Refused, "deny rule")];
    assert_eq!(all, right.map(|(tool, by, how, who)| (tool.to_string(), by, how, who.to_string())));
    assert_eq!(p.user.count(), 2);
}

/// A goal can have several sessions, with workers of their own.
#[tokio::test]
async fn all_decisions_of_a_goal_are_found_together() {
    let p = place();
    p.user.answers.lock().unwrap().extend(vec![Answer::Yes; 8]);
    let goal = |what: &str| Wanted { part_of: Some(what.into()), ..Wanted::default() };
    // One with a sub-agent, one of its own, one of another goal and one of none.
    let work = PartOf::default();
    work.set(Some("goal 7"));
    let replies = vec![calls(&[("Agent", json!({"description": "d", "prompt": "echo", "name": "bob"}))]), calls(&[bash("echo sub")]), says("sub done"), says("done")];
    let mut c = p.config(replies);
    c.part_of = work.clone();
    let mut a = session::start(c).await.unwrap();
    a.say("do the work", &mut |_| {}).await.unwrap();
    drop(a);
    for (what, command) in [(Some("goal 7"), "echo two"), (Some("goal 70"), "echo other"), (None, "echo none")] {
        drop(p.does(vec![bash(command)], |c| c.part_of.set(what)).await);
    }
    let found = p.found(&goal("goal 7"));
    let commands: Vec<_> = found.iter().map(|d| (d.agent.is_empty(), d.input["command"].as_str().unwrap_or("-"))).collect();
    assert_eq!(commands, [(true, "-"), (false, "echo sub"), (true, "echo two")]);
    assert_ne!(found[0].session, found[2].session);
    assert_eq!((p.found(&goal("goal 70")).len(), p.found(&goal("goal")).len(), p.all().len()), (1, 0, 5));
    // The words find it too, and both exports have it.
    assert_eq!(p.found(&Wanted { words: "goal two".into(), ..Wanted::default() }).len(), 1);
    assert_eq!(p.export(&goal("goal 7"), Format::JsonLines).matches("\"part_of\":\"goal 7\"").count(), 3);
    let table = cells(&p.export(&goal("goal 7"), Format::Csv));
    assert_eq!((table[0][13].as_str(), table[1][13].as_str()), ("part_of", "goal 7"));
}

/// Each step has the work that went on when it was decided, also if that begins or ends in the middle of a session.
#[tokio::test]
async fn work_that_begins_in_a_session_counts_from_then_on() {
    let p = place();
    p.user.answers.lock().unwrap().extend(vec![Answer::Yes; 3]);
    let mut c = p.config(vec![calls(&[bash("echo a")]), says("1"), calls(&[bash("echo b")]), says("2"), calls(&[bash("echo c")]), says("3")]);
    let work = PartOf::default();
    c.part_of = work.clone();
    c.settings.hide_key("ZOO", "Zebra-77-stripes");
    let mut a = session::start(c).await.unwrap();
    for what in [None, Some("goal Zebra-77-stripes"), None] {
        work.set(what);
        a.say("go on", &mut |_| {}).await.unwrap();
    }
    assert_eq!(p.all().into_iter().map(|d| d.part_of).collect::<Vec<_>>(), [None, Some("goal [hidden: ZOO]".into()), None]);
}

/// What implements one of the two in this text, each with what stands in it, however it is written. Without tests.
fn who_can_answer(text: &str) -> Vec<(String, String)> {
    let text = text.split("#[cfg(test)]\nmod ").next().unwrap();
    let lines: Vec<_> = text.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
    let text = lines.join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
    let mut all = vec![];
    for (at, _) in text.match_indices(" for ") {
        let before = &text[..at];
        let is_one = ["Approver", "Reviewer"].iter().any(|t| before.ends_with(t));
        // Between the two, there is no other statement.
        let is_impl = before.rfind("impl").is_some_and(|i| !before[i..].contains([';', '{']));
        if is_one && is_impl {
            let rest = &text[at + 5..];
            let who = rest.trim_start_matches('&').split(['<', ' ', '{']).next().unwrap().rsplit("::").next().unwrap();
            let body = rest.split(" impl ").next().unwrap();
            all.push((who.into(), body.into()));
        }
    }
    all
}

#[test]
fn the_list_sees_each_usual_way_to_write_it() {
    for text in [
        "impl Approver for X {", "impl misan_harness::guard::Reviewer for X {", "impl<F: Fn(&Q) -> A> Approver for X<F> {", "impl Approver for crate::x::X {",
        "impl<F: Fn(&Q) -> A + Send + 'static>\n    Approver for X<F>\nwhere\n    F: Fn() {", "mod auto {\n    impl Approver for X {",
        "fn quiet() -> Arc<dyn Approver> {\n    struct X;\n    impl Approver for X {",
    ] {
        assert_eq!(who_can_answer(text).iter().map(|w| w.0.as_str()).collect::<Vec<_>>(), ["X"], "{text}");
    }
    for text in ["// impl Approver for X {", "#[cfg(test)]\nmod tests {\n    impl Approver for X {", "/// The Approver for X"] {
        assert!(who_can_answer(text).is_empty(), "{text}");
    }
}

/// How each one that answers in the user's place or before them says who decided. Whoever adds one has to say it here, since the guard takes an
/// answer for the word of a person if it hears nothing else.
#[test]
fn whoever_can_answer_for_the_user_is_known() {
    /// It only asks someone else, or it is where a person answers.
    const PASSES: &str = "passes";
    const PERSON: &str = "person";
    /// Nobody is there, which its answer says.
    const NOBODY: &str = "nobody";
    /// It calls `decided_by`.
    const SAYS: &str = "says";
    /// It names the model that said yes in its answer.
    const NAMES: &str = "names";
    /// A model, whose name the guard asks for.
    const MODEL: &str = "model";
    let known = [
        ("crates/harness/src/guard.rs", "OneAtATime", PASSES), ("crates/harness/src/review.rs", "ModelReviewer", MODEL), ("crates/harness/src/review.rs", "InTurn", SAYS),
        ("crates/harness/src/session.rs", "Ready", PASSES), ("crates/tui/src/link.rs", "User", PERSON), ("crates/tui/src/apart.rs", "Apart", PASSES), ("crates/tui/src/apart.rs", "AtTerminal", PERSON),
        ("plugins/example/src/again.rs", "Listens", PASSES), ("plugins/example/src/second.rs", "Both", PASSES),
        ("plugins/growth/src/review.rs", "Nobody", SAYS), ("plugins/habits/src/lib.rs", "Counts", PASSES),
        ("plugins/heartbeat/src/round.rs", "Nobody", NOBODY), ("plugins/outcomes/src/meter.rs", "Waits", PASSES),
        ("plugins/outcomes/src/proof.rs", "Commands", SAYS), ("plugins/outcomes/src/shadow.rs", "Shadow", PASSES),
        ("programs/assistant/src/host/auto.rs", "Judged", NAMES), ("programs/assistant/src/host/auto.rs", "Auto", SAYS),
        ("programs/assistant/src/lib.rs", "Nobody", NOBODY), ("programs/assistant/src/main.rs", "Nobody", NOBODY), ("programs/discord/src/ask.rs", "Owner", PERSON),
        // Of goals, their bridge and misan.
        ("crates/harness/src/plugin/onlooker.rs", "Unasked", NOBODY), ("plugins/goals/src/engine.rs", "Named", PASSES),
        ("plugins/goals/src/meter.rs", "Asks", PASSES), ("plugins/goals/src/meter.rs", "Reviews", SAYS), ("programs/misan/src/main.rs", "Nobody", NOBODY),
        // Asks in the direct messages of the owner.
        ("programs/assistant/src/host/goals.rs", "InPrivate", PASSES),
    ];
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let mut left: Vec<_> = ["crates", "plugins", "programs"].map(|f| root.join(f)).into_iter().filter(|f| f.is_dir()).collect();
    let mut found = 0;
    while let Some(path) = left.pop() {
        if path.is_dir() {
            // Neither tests nor the kit for them.
            let is_for_tests = ["tests", "testkit", "examples", "target"].iter().any(|n| path.ends_with(n));
            if !is_for_tests {
                left.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            }
            continue;
        }
        if path.extension().is_none_or(|e| e != "rs") || path.ends_with("tests.rs") {
            continue;
        }
        let name = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        for (who, body) in who_can_answer(&std::fs::read_to_string(&path).unwrap()) {
            let how = known.iter().find(|(file, n, _)| *file == name && *n == who).map(|(.., how)| *how);
            let how = how.unwrap_or_else(|| panic!("{who} in {name} can answer for the user. Say in this test how it tells who decided."));
            assert!(how != SAYS || body.contains("decided_by("), "{who} in {name}");
            assert!(how != NAMES || body.contains("Answer::YesBy("), "{who} in {name}");
            assert!(how != PASSES || body.contains(".ask(") || body.contains(".review("), "{who} in {name}");
            assert!(how != NOBODY || body.contains("Answer::Nobody"), "{who} in {name}");
            found += 1;
        }
    }
    // Those of the base, which are always there.
    assert!(found >= 5, "{found}");
}

/// Two workers of a goal can ask at once, so an entry has room for the name of each.
#[tokio::test]
async fn an_entry_can_name_the_session_that_asked() {
    let p = place();
    p.store();
    stores::beside(&p.folder, "INSERT INTO misan.decisions(session, agent, at, call, tool, input, decided, decider, who, took_ms, asked_by)
        VALUES('s', 'bob', 1, 'c', 'Bash', '{}', 'allowed', 'person', 'user', 0, 'Worker 2 of goal 7')");
    let one = p.found(&Wanted { words: "worker bob".into(), ..Wanted::default() });
    assert_eq!((one[0].asked_by.as_deref(), one[0].agent.as_str(), one[0].who.as_str()), (Some("Worker 2 of goal 7"), "bob", "user"));
    assert!(p.export(&Wanted::default(), Format::JsonLines).contains("Worker 2 of goal 7"));
    assert_eq!(cells(&p.export(&Wanted::default(), Format::Csv))[1][15], "Worker 2 of goal 7");
}

/// Such as a tool that the user keeps by a command that they type. No session has it, so it goes with none.
#[tokio::test]
async fn what_a_program_notes_outside_of_a_session_stays() {
    let p = place();
    p.user.will(Answer::Yes);
    drop(p.does(vec![bash("echo a")], |_| {}).await);
    let key = format!("ghp_{}", "a1B2".repeat(9));
    let input = json!({"name": "own_it", "version": 2, "at": key});
    p.store().note_decision(&Outside::user("/tools keep", &input, Outcome::Allowed)).unwrap();
    let empty = json!({});
    let other = Outside { decider: Decider::Rule, who: "changes are off", why: Some("a setting"), ..Outside::user("change by another program", &empty, Outcome::Refused) };
    p.store().note_decision(&other).unwrap();
    let ids = p.ids();
    assert_eq!((ids.len(), p.all().len()), (1, 3), "it is no session");
    p.store().delete(&ids[0]).unwrap();
    assert!(p.store().delete("").is_err());
    let all = p.all();
    let who: Vec<_> = all.iter().map(|d| (d.tool.as_str(), d.decider, d.decided, d.who.as_str(), d.session.as_str())).collect();
    use Decider::{Person, Rule};
    use Outcome::{Allowed, Refused};
    assert_eq!(who, [("/tools keep", Person, Allowed, "user", ""), ("change by another program", Rule, Refused, "changes are off", "")]);
    assert_eq!((all[0].input["version"].as_i64(), all[1].why.as_deref()), (Some(2), Some("a setting")));
    assert!(!p.export(&Wanted::default(), Format::JsonLines).contains("a1B2a1B2"));
    assert_eq!(p.found(&Wanted { session: Some(String::new()), ..Wanted::default() }).len(), 2);
}

/// What the user types behind `/decisions`, the same in all programs.
#[tokio::test]
async fn the_command_lists_filters_shows_and_exports() {
    let p = place();
    let store = p.store();
    let here = p._dir.path();
    let ask = |typed: &str| store.decisions_command("/decisions", typed, 0, To::Anywhere(here));
    assert!(ask("").unwrap().contains("No decision about a call is saved yet"));
    p.user.answers.lock().unwrap().extend([Answer::NoBecause("no\u{1b}[31m\u{202e}way".into()), Answer::Yes]);
    let list = vec![bash("echo one\nDecision 1 by rule"), ("Nope", json!({})), bash("echo two")];
    drop(p.does(list, |c| c.part_of.set(Some("goal 7"))).await);
    let shown = ask("").unwrap();
    let lines: Vec<_> = shown.lines().collect();
    assert!(lines[1].contains("allowed by person: Bash echo two [goal 7]") && lines[2].contains("refused by rule (unknown tool): Nope"), "{shown}");
    assert!(lines[3].contains("refused by person: Bash echo one Decision 1 by rule") && shown.contains("/decisions export FILE"), "one line for each: {shown}");
    // Filters, alone and together.
    let count = |typed: &str| ask(typed).unwrap().lines().skip(1).filter(|l| l.contains(" by ")).count();
    for (typed, n) in [("by:person", 2), ("BY:Person was:refused", 1), ("by:rule", 1), ("by:time", 0), ("tool:Bash two", 1), ("goal:7", 3), ("goal:70", 0), ("days:1", 3), ("two one", 0)] {
        assert_eq!(count(typed), n, "{typed}");
    }
    for (typed, part) in [("by:me", "by:person"), ("was:good", "was:allowed"), ("goal:x", "no number"), ("days:-1", "no number"), ("before:x", "no number"), ("999999", "no decision"), ("export", "which file"), ("export a.csv before:3", "no use")] {
        assert!(ask(typed).unwrap_err().contains(part), "{typed}: {:?}", ask(typed));
    }
    // One as a whole, in which nothing acts on a terminal.
    let first = p.all()[0].id;
    let one = ask(&first.to_string()).unwrap();
    assert!(one.contains("refused by person") && one.contains("no\\u{1b}[31m\\u{202e}way") && !one.contains('\u{1b}') && one.contains("Session: "), "{one}");
    // Page by page.
    stores::beside(&p.folder, "INSERT INTO misan.decisions(session, agent, at, call, tool, input, decided, decider, who, took_ms)
        SELECT 's', '', i, i::text, 'Many', '{}', 'allowed', 'rule', 'r', 0 FROM generate_series(1, 45) i");
    let (mut typed, mut seen) = ("tool:Many".to_string(), vec![]);
    loop {
        let page = ask(&typed).unwrap();
        seen.extend(page.lines().filter(|l| l.contains("Many")).filter_map(|l| l.split(' ').next()?.parse::<i64>().ok()));
        let Some(next) = page.lines().find_map(|l| l.strip_prefix("Earlier ones: /decisions ")) else { break };
        typed = next.into();
    }
    assert!(seen.len() == 45 && seen.windows(2).all(|w| w[0] > w[1]), "{seen:?}");
    // The files, never over another one.
    assert!(ask("export \"my file.csv\" by:person").unwrap().starts_with("2 decisions are in "));
    let table = cells(&std::fs::read_to_string(here.join("my file.csv")).unwrap());
    assert_eq!(table.len(), 3);
    assert!(ask("export all.txt goal:7").unwrap().starts_with("3 "));
    assert_eq!(std::fs::read_to_string(here.join("all.txt")).unwrap().lines().filter(|l| l.starts_with("{\"id\":")).count(), 3);
    assert!(ask("export all.txt").unwrap_err().contains("can't be written") && std::fs::read_to_string(here.join("all.txt")).unwrap().lines().count() == 3);
    // From afar only a name, in one folder.
    let folder = here.join("exports");
    let afar = |typed: &str| store.decisions_command("/decisions", typed, 0, To::Only(&folder));
    for name in ["../out.csv", "/tmp/out.csv", "a/b", ".hidden", "..", "C:x", "a\\b"] {
        assert!(afar(&format!("export {name}")).unwrap_err().contains("only gets a name"), "{name}");
    }
    assert!(!folder.exists());
    afar("export x.csv").unwrap();
    assert!(folder.join("x.csv").is_file());
    // One that breaks off leaves no half.
    stores::beside(&p.folder, "UPDATE misan.decisions SET decider = 'rule', decided = 'allowed' WHERE tool = 'Many'; ALTER TABLE misan.decisions RENAME TO away");
    let e = ask("export broken.csv").unwrap_err();
    assert!(e.contains("broke off") && e.contains("There is no file") && !here.join("broken.csv").exists(), "{e}");
}

/// Such as auto mode, in which a model looks first and the owner has the last word.
#[tokio::test]
async fn a_model_that_leaves_the_call_to_the_user_has_a_line_of_its_own() {
    struct Careful;
    impl Approver for Careful {
        fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
            Box::pin(async {
                passed_on_by("judge-2", (q.input["command"] == "echo a").then_some("it is dangerous"));
                Answer::Yes
            })
        }
    }
    let p = place();
    drop(p.does(vec![bash("echo a"), bash("echo b")], |c| c.approver = Arc::new(Careful)).await);
    let all = p.all();
    use Decider::{Model, Person};
    use Outcome::{Allowed, NoVerdict, PassedOn};
    assert_eq!(who(&all), [(Model, PassedOn), (Person, Allowed), (Model, NoVerdict), (Person, Allowed)], "{all:#?}");
    assert_eq!((all[0].call == all[1].call, all[0].who.as_str(), all[0].why.as_deref()), (true, "judge-2", Some("it is dangerous")));
}

/// A program that is refused can try again without end, and the history must not grow with it.
#[tokio::test]
async fn the_same_refusal_of_the_same_program_counts_up_on_one_line_for_an_hour() {
    let p = place();
    let s = p.store();
    let note = |what: &str, by: &str, why: &str, n: i64| {
        let input = json!({"text": n});
        let line = Outside { decider: Decider::Rule, who: "off", why: Some(why), asked_by: Some(by), counts_up: true, ..Outside::user(what, &input, Outcome::Refused) };
        s.note_decision(&line).unwrap();
    };
    (0..200).for_each(|n| note("hint", "one", "no", n));
    [("hint", "two", "no"), ("item", "one", "no"), ("hint", "one", "never")].iter().for_each(|(what, by, why)| note(what, by, why, 0));
    note("hint", "one", "no", 7);
    let seen = || p.all().into_iter().map(|d| (d.tool, d.asked_by.unwrap(), d.why.unwrap(), d.times)).collect::<Vec<_>>();
    let line = |what: &str, by: &str, why: &str, times| (what.to_string(), by.to_string(), why.to_string(), times);
    let first = [line("hint", "one", "no", 201), line("hint", "two", "no", 1), line("item", "one", "no", 1), line("hint", "one", "never", 1)];
    assert_eq!(seen(), first);
    assert_eq!(p.all()[0].input["text"], 0);
    assert!(s.decisions_command("/decisions", "", 0, To::Anywhere(&p.root)).unwrap().contains("refused by rule (off), 201 times within an hour: hint"));
    assert_eq!(cells(&p.export(&Wanted::default(), Format::Csv))[1].last().unwrap(), "201");
    // After an hour, a new one begins. What the user decides never counts up.
    stores::beside(&p.folder, "UPDATE misan.decisions SET at = at - 3600001");
    note("hint", "one", "no", 8);
    let yes = json!({});
    (0..2).for_each(|_| s.note_decision(&Outside::user("/tools keep", &yes, Outcome::Allowed)).unwrap());
    assert_eq!(p.all().iter().map(|d| d.times).collect::<Vec<_>>(), [201, 1, 1, 1, 1, 1, 1]);
    // Many at once.
    std::thread::scope(|all| (0..4).for_each(|_| drop(all.spawn(|| (0..10).for_each(|n| note("many", "one", "no", n))))));
    let many = p.found(&Wanted { tool: Some("many".into()), ..Wanted::default() });
    assert_eq!(many.iter().map(|d| d.times).collect::<Vec<_>>(), [40]);
    // What the store refuses is one gap, however often.
    stores::beside(&p.folder, "ALTER TABLE misan.decisions RENAME COLUMN why TO away");
    let line = Outside::user("/tools keep", &yes, Outcome::Allowed);
    (0..3).for_each(|_| drop(s.note_decision(&line).unwrap_err()));
    let gaps = s.gaps(&Wanted::default()).unwrap();
    assert!(gaps.len() == 1 && gaps[0].missing == 3 && gaps[0].to_string().contains("3 decisions outside of a session"), "{gaps:?}");
}
