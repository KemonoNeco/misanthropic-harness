//! The approval history (N63): who decided about each call. It is a record, and never lets a call run.

mod common;
#[path = "common/stores.rs"]
mod stores;
use common::*;
use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Ended};
use misan_harness::decisions::{Decider, Decision, Format, Outcome, Wanted};
use misan_harness::guard::{decided_by, Answer, Approver, Case, Question, Reviewer, Verdict};
use misan_harness::model::*;
use misan_harness::plugin::{Hooks, Incoming, Look, Plugin, Registry};
use misan_harness::review::ModelReviewer;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Place {
    _dir: tempfile::TempDir,
    root: PathBuf,
    folder: PathBuf,
    user: Arc<Script>,
}

fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("p");
    std::fs::create_dir(&root).unwrap();
    Place { folder: dir.path().join("store"), root, user: Arc::default(), _dir: dir }
}

impl Place {
    fn config(&self, replies: Vec<Result<Reply, ModelError>>) -> Config {
        let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
        let mut c = Config::new(model, Settings::new(&self.root).unwrap(), self.user.clone());
        c.skills.clear();
        c.options = no_retries();
        c.store = Some(self.store());
        c
    }
    fn store(&self) -> Store {
        stores::open(&self.folder)
    }
    /// Runs one turn in which the model makes these calls one after the other.
    async fn does(&self, list: Vec<(&str, Value)>, change: impl FnOnce(&mut Config)) -> Agent {
        let replies = list.into_iter().map(|one| calls(&[one])).chain([says("done")]).collect();
        let mut c = self.config(replies);
        change(&mut c);
        let mut a = session::start(c).await.unwrap();
        assert_eq!(a.say("do the work", &mut |_| {}).await.unwrap(), Ended::Answer("done".into()));
        a
    }
    /// The oldest first.
    fn all(&self) -> Vec<Decision> {
        self.found(&Wanted::default())
    }
    fn found(&self, wanted: &Wanted) -> Vec<Decision> {
        let mut all = self.store().decisions(wanted, None, 100).unwrap();
        all.reverse();
        all
    }
    fn export(&self, wanted: &Wanted, format: Format) -> String {
        let mut out = vec![];
        self.store().export_decisions(wanted, &mut out, format).unwrap();
        String::from_utf8(out).unwrap()
    }
    fn ids(&self) -> Vec<String> {
        self.store().list(&Which::default()).unwrap().into_iter().map(|s| s.id).collect()
    }
}

/// Fails if a file of this folder holds the text, or of the store that is there.
fn nowhere_in(folder: &std::path::Path, text: &str) {
    for f in stores::files(folder) {
        assert!(!String::from_utf8_lossy(&std::fs::read(&f).unwrap()).contains(text), "{text} in {f:?}");
    }
}

fn bash(command: &str) -> (&'static str, Value) {
    ("Bash", json!({"command": command}))
}

fn who(all: &[Decision]) -> Vec<(Decider, Outcome)> {
    all.iter().map(|d| (d.decider, d.decided)).collect()
}

/// Allows what holds "fine", blocks what holds "bad", and has no verdict on anything else.
struct Judge;

impl Reviewer for Judge {
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        let command = case.input["command"].as_str().unwrap_or_default();
        let verdict = match command {
            c if c.contains("fine") => Some(Verdict::Allow),
            c if c.contains("bad") => Some(Verdict::Block("it is bad".into())),
            c if c.contains("ask") => Some(Verdict::Ask("may it?".into())),
            c if c.contains("broken") => Some(Verdict::Failed("the model is down".into())),
            _ => None,
        };
        Box::pin(async move { verdict })
    }
    fn model(&self) -> String {
        "judge-1".into()
    }
}

/// Reads CSV as a program for tables does.
fn cells(csv: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut cell, mut quoted) = (vec![], vec![], String::new(), false);
    let mut all = csv.chars().peekable();
    while let Some(c) = all.next() {
        match c {
            '"' if quoted && all.peek() == Some(&'"') => cell.push(all.next().unwrap()),
            '"' => quoted = !quoted,
            ',' if !quoted => row.push(std::mem::take(&mut cell)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            c => cell.push(c),
        }
    }
    assert!(!quoted && cell.is_empty() && row.is_empty(), "it ends in the middle");
    rows
}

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
                user_messages: vec![], earlier_calls: vec![], tool, input, files: vec![], project: "p".into(), paths: vec![], effects: vec![], says: None,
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
    for by in [Decider::Model, Decider::Rule] {
        let p = place();
        drop(p.does(vec![bash("echo a")], |c| c.approver = Arc::new(Stands(by))).await);
        let all = p.all();
        assert_eq!((who(&all), all[0].who.as_str()), (vec![(by, Outcome::Allowed)], "stand-in"));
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
    assert_eq!(all.len(), 6, "{:?}", all.iter().map(|d| (d.tool.get(..9), d.input.to_string().get(..60).map(String::from), d.who.clone())).collect::<Vec<_>>());
    assert!(all.iter().all(|d| d.input.to_string().len() < 210_000 && d.tool.len() < 400), "{:?}", all.iter().map(|d| d.tool.len()).collect::<Vec<_>>());
    assert_eq!(all[0].input["command"], strange.replace('\0', "\u{fffd}"));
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
               AND relname ~ '^decisions(_[0-9]+)?$' AND attstattarget IS DISTINCT FROM 0 AND attname IN ('tool', 'input', 'who', 'why', 'agent')";
    assert_eq!(stores::ask(&p.folder, sql), "0");
}
