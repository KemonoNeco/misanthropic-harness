//! Ways to break the promises of the approval history (N63), found by an independent agent. Most of them worked once.

mod common;
#[path = "common/stores.rs"]
mod stores;
#[path = "common/history.rs"]
mod history;
use common::*;
use history::*;
use futures::future::BoxFuture;
use misan_harness::agent::{Event, Listener};
use misan_harness::decisions::{Decider, Format, Outcome, To, Wanted};
use misan_harness::guard::{decided_by, Answer, Approver, Question};
use misan_harness::model::*;
use misan_harness::plugin::{Hooks, Look, Plugin, Registry};
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use misan_harness::guard::Job;
use misan_harness::review::ModelReviewer;
use misan_harness::session::{self};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Makes one call, which it gets as `[name, input]`.
struct Calls(Spec);

impl Tool for Calls {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (caller, input) = (job.caller().unwrap(), job.input().clone());
        Box::pin(async move { Output::ok(caller.call(input["name"].as_str().unwrap(), input["input"].clone()).await.text) })
    }
}

struct Adds;

impl Plugin for Adds {
    fn name(&self) -> &str {
        "adds"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.tool(Calls(Spec::new("Calls", "Calls another tool.", json!({"type": "object"}))));
        Ok(())
    }
}

/// Says yes, but right before that another program holds the table of the history for 4 seconds, so that nothing gets into it.
struct Holds(PathBuf, Arc<Mutex<Option<std::thread::JoinHandle<()>>>>);

impl Approver for Holds {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        let folder = self.0.clone();
        let sql = "BEGIN; LOCK TABLE misan.decisions IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(4); COMMIT";
        *self.1.lock().unwrap() = Some(std::thread::spawn(move || stores::beside(&folder, sql)));
        let sql = "SELECT count(*)::text FROM pg_locks WHERE relation = 'misan.decisions'::regclass AND mode = 'AccessExclusiveLock' AND granted";
        while stores::ask(&self.0, sql) == "0" {
            std::thread::sleep(Duration::from_millis(10));
        }
        Box::pin(async { Answer::Yes })
    }
}

/// Whether the file was made while nothing could be saved.
async fn made_while_held(inner: bool) -> bool {
    let p = place();
    let call = bash("echo x > made.txt");
    let call = if inner { ("Calls", json!({"name": call.0, "input": call.1})) } else { call };
    let mut c = p.config(vec![calls(&[call]), says("done")]);
    let held = Arc::new(Mutex::new(None));
    c.plugins.push(Arc::new(Adds));
    c.approver = Arc::new(Holds(p.folder.clone(), held.clone()));
    let made = p.root.join("made.txt");
    let watch = {
        let (made, held) = (made.clone(), held.clone());
        std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(30);
            while Instant::now() < until {
                let there = made.exists();
                let is_held = held.lock().unwrap().as_ref().map(|h: &std::thread::JoinHandle<()>| !h.is_finished());
                match is_held {
                    Some(true) if there => return true,
                    Some(false) => return false,
                    _ => std::thread::sleep(Duration::from_millis(5)),
                }
            }
            panic!("nobody was asked");
        })
    };
    let mut a = session::start(c).await.unwrap();
    a.say("do the work", &mut |_| {}).await.unwrap();
    let early = watch.join().unwrap();
    assert!(made.exists());
    early
}

#[tokio::test(flavor = "multi_thread")]
async fn an_inner_call_starts_only_once_its_line_is_saved() {
    assert!(!made_while_held(true).await, "the command ran while its decision was not in the table");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_of_the_model_waits_for_its_line() {
    assert!(!made_while_held(false).await);
}

/// The program ends before the table is back. N01: the session goes on, marked as not saved. So the call runs, and the history says what it lacks.
#[tokio::test]
async fn without_its_table_a_call_runs_and_the_history_says_that_it_has_a_gap() {
    let p = place();
    p.user.will(Answer::Yes);
    let mut c = p.config(vec![says("1"), calls(&[bash("echo x > made.txt")]), says("2"), says("3")]);
    let told = Arc::new(Mutex::new(vec![]));
    let to = told.clone();
    c.options.events = Some(Listener::new(move |e| if let Event::NotSaved { why } = e { to.lock().unwrap().push(why.clone()) }));
    let mut a = session::start(c).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    assert!(p.store().gaps(&Wanted::default()).unwrap().is_empty());
    stores::beside(&p.folder, "ALTER TABLE misan.decisions RENAME TO away");
    a.say("two", &mut |_| {}).await.unwrap();
    a.say("three", &mut |_| {}).await.unwrap();
    assert_eq!(a.is_saved(), Some(false));
    drop(a);
    stores::beside(&p.folder, "ALTER TABLE misan.away RENAME TO decisions");
    assert!(p.root.join("made.txt").exists() && p.all().is_empty());
    // The user hears it once.
    let told = told.lock().unwrap().clone();
    assert!(told.len() == 1 && told[0].contains("has a gap"), "{told:?}");

    let id = p.ids().remove(0);
    let gaps = p.store().gaps(&Wanted::default()).unwrap();
    assert!(gaps.len() == 1 && gaps[0].session == id && gaps[0].missing == 1, "{gaps:?}");
    let list = |typed: &str| p.store().decisions_command("/decisions", typed, 0, To::Anywhere(&p.root)).unwrap();
    // Also where something else is looked for, since nobody knows what is missing. But not in another session.
    for typed in ["", "tool:Read", "by:rule words", &format!("session:{id}")] {
        assert!(list(typed).starts_with("This history has a gap: 1 decisions of the session "), "{typed}: {}", list(typed));
    }
    assert!(!list("session:other").contains("gap"));
    let said = list("export all.csv");
    assert!(said.starts_with("0 decisions are in ") && said.contains("has a gap"), "{said}");
    let rows = cells(&std::fs::read_to_string(p.root.join("all.csv")).unwrap());
    assert!(rows.len() == 2 && rows[1].contains(&"not saved".into()) && rows[1].contains(&id), "{rows:?}");
    let lines = p.export(&Wanted::default(), Format::JsonLines);
    let line: Value = serde_json::from_str(lines.trim()).unwrap();
    assert_eq!((&line["decided"], &line["session"]), (&json!("not saved"), &json!(id)));

    // It goes with the session.
    p.store().delete(&id).unwrap();
    assert!(p.store().gaps(&Wanted::default()).unwrap().is_empty() && !list("").contains("gap"));
}

fn form() -> String {
    format!("ghp_{}", "a1B2".repeat(9))
}

fn nowhere(p: &Place, part: &str) {
    let table = stores::ask(&p.folder, "SELECT string_agg(d::text, ' ') FROM misan.decisions d");
    for all in [table, p.export(&Wanted::default(), Format::JsonLines), p.export(&Wanted::default(), Format::Csv)] {
        assert_eq!(all.matches(part).count(), 0, "{part}: {}", &all[..all.len().min(3_000)]);
    }
}

/// Runs a sub-agent of this name that makes one call.
async fn sub(p: &Place, name: &str) {
    p.user.answers.lock().unwrap().extend([Answer::Yes, Answer::Yes, Answer::Yes]);
    let replies = vec![calls(&[("Agent", json!({"description": "d", "prompt": "echo", "name": name}))]), calls(&[bash("echo sub")]), says("sub done"), says("done")];
    let c = p.config(replies);
    c.settings.hide_key("ZOO", "Zebra-77-stripes");
    let mut a = session::start(c).await.unwrap();
    a.say("do the work", &mut |_| {}).await.unwrap();
    drop(a);
    assert_eq!(p.all().iter().filter(|d| !d.agent.is_empty()).count(), 1, "{:?}", p.all());
}

#[tokio::test]
async fn a_known_key_as_the_name_of_an_agent_is_nowhere() {
    let p = place();
    sub(&p, "Zebra-77-stripes").await;
    nowhere(&p, "Zebra-77-stripes");
}

#[tokio::test]
async fn the_form_of_a_key_as_the_name_of_an_agent_is_nowhere() {
    let p = place();
    sub(&p, &form()).await;
    nowhere(&p, &form());
}

#[tokio::test]
async fn a_known_key_that_stands_as_a_picture_is_nowhere() {
    let p = place();
    let list = vec![("Nope", json!({"media": "image/png", "data": "Zebra77stripes99"}))];
    drop(p.does(list, |c| c.settings.hide_key("ZOO", "Zebra77stripes99")).await);
    nowhere(&p, "Zebra77stripes99");
}

/// The model's reason is cut to 500 bytes before anything looks for keys.
#[tokio::test]
async fn no_half_of_a_key_is_left_where_a_reason_was_cut() {
    let p = place();
    let key = "Zebra-77-stripes-and-more-of-them-9142";
    let reason = format!("{}{key}{}", "x".repeat(220), "y".repeat(600));
    let judge = Arc::new(Fake { replies: Mutex::new(vec![says(&json!({"verdict": "block", "reason": reason}).to_string())]), ..Fake::default() });
    drop(p.does(vec![bash("echo a")], |c| {
        c.settings.hide_key("ZOO", key);
        c.reviewer = Some(Arc::new(ModelReviewer::new(judge)));
    }).await);
    assert_eq!(who(&p.all()), [(Decider::Model, Outcome::Refused)]);
    nowhere(&p, &key[..20]);
}

/// A table with this as the reason of a person.
async fn with_reason(why: &str) -> (Place, String) {
    let p = place();
    p.user.will(Answer::NoBecause(why.into()));
    drop(p.does(vec![bash("echo a")], |_| {}).await);
    let csv = p.export(&Wanted::default(), Format::Csv);
    (p, csv)
}

/// The signs with which programs for tables begin a formula, also after blanks and in full width.
fn is_formula(cell: &str) -> bool {
    cell.trim_start().starts_with(['=', '+', '-', '@', '\u{ff1d}', '\u{ff0b}', '\u{ff0d}', '\u{ff20}'])
}

#[tokio::test]
async fn no_cell_is_a_formula_after_a_line_break_a_blank_or_in_full_width() {
    let mut bad = vec![];
    for why in ["\n=1+1", " =1+1", "\u{a0}=1+1", "\u{feff}=1+1", "\u{ff1d}1+1", "\u{ff20}SUM(1)"] {
        let (_p, csv) = with_reason(why).await;
        bad.extend(cells(&csv).into_iter().flatten().filter(|c| is_formula(c.trim_start_matches('\u{feff}'))));
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// Excel splits at `;` where the comma is the decimal sign, as in German. A cell in quotes is only taken as one if the quote stands at
/// its start, so there each line begins anew after a `;` in any text.
fn split_at(csv: &str, sign: char) -> Vec<String> {
    let (mut all, mut cell, mut quoted, mut text) = (vec![], String::new(), false, csv.chars().peekable());
    while let Some(c) = text.next() {
        match c {
            '"' if quoted && text.peek() == Some(&'"') => cell.push(text.next().unwrap()),
            '"' if quoted => quoted = false,
            '"' if cell.is_empty() => quoted = true,
            '\r' if !quoted => {}
            c if !quoted && (c == sign || c == '\n') => all.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    all.push(cell);
    all
}

#[tokio::test]
async fn no_cell_is_a_formula_for_a_program_that_splits_at_semicolons_or_tabs() {
    let mut bad = vec![];
    for sign in [';', '\t'] {
        // LibreOffice 24.2 was seen to run the second one, though not the first.
        for why in [format!("no{sign}=HYPERLINK(1){sign}x"), format!("see below\n=1+1{sign}x")] {
            let (_p, csv) = with_reason(&why).await;
            bad.extend(split_at(&csv, sign).into_iter().filter(|c| is_formula(c)));
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// Excel takes 32,767 characters in a cell. What is over goes into the next row, and can begin there with any sign.
#[tokio::test]
async fn no_cell_is_longer_than_a_program_for_tables_takes() {
    let p = place();
    p.user.will(Answer::Yes);
    drop(p.does(vec![("Nope", json!({"many": vec!["12345"; 100_000]}))], |c| c.options.compact_at = Some(100_000_000)).await);
    let most = cells(&p.export(&Wanted::default(), Format::Csv)).iter().flatten().map(|c| c.encode_utf16().count()).max().unwrap();
    assert!(most <= 32_767, "{most}");
}

/// An approver with a clock of its own, that says no when it ran out.
struct Clock;

impl Approver for Clock {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async {
            decided_by(Decider::TimeLimit, "after 5 minutes");
            Answer::No
        })
    }
}

#[tokio::test]
async fn a_time_limit_that_says_no_is_not_a_person() {
    let p = place();
    drop(p.does(vec![bash("echo a")], |c| c.approver = Arc::new(Clock)).await);
    assert_eq!(who(&p.all()), [(Decider::TimeLimit, Outcome::Refused)], "{:?}", p.all());
}

/// Makes the path lead elsewhere while the hook works.
struct Moves(PathBuf);

impl Hooks for Moves {
    fn before_run<'a>(&'a self, l: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        if l.tool == "Write" {
            let _ = std::fs::remove_file(self.0.join("sub"));
            link(&self.0.join("sub"), &self.0.join("two"));
        }
        Box::pin(async { Ok(()) })
    }
}

struct Mover(PathBuf);

impl Plugin for Mover {
    fn name(&self) -> &str {
        "mover"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.hooks(Moves(self.0.clone()));
        Ok(())
    }
}

#[tokio::test]
async fn a_refusal_does_not_name_the_rule_that_allowed_the_call() {
    let p = place();
    for d in ["one", "two"] {
        std::fs::create_dir(p.root.join(d)).unwrap();
    }
    link(&p.root.join("sub"), &p.root.join("one"));
    let call = ("Write", json!({"file_path": p.root.join("sub/a.txt"), "content": "x"}));
    drop(p.does(vec![call], |c| c.plugins.push(Arc::new(Mover(p.root.clone())))).await);
    let all = p.all();
    assert_eq!(who(&all), [(Decider::Rule, Outcome::Refused)]);
    assert_eq!(all[0].who, "moved", "{all:?}");
}

#[tokio::test]
async fn a_search_finds_only_what_stands_in_the_call() {
    let p = place();
    p.user.will(Answer::Yes);
    drop(p.does(vec![bash("echo a\nfoo")], |_| {}).await);
    for words in ["nfoo", "\":\"", "a\\nfoo"] {
        assert_eq!(p.found(&Wanted { words: words.into(), ..Wanted::default() }).len(), 0, "{words:?} stands nowhere in it");
    }
}

#[tokio::test]
async fn a_search_finds_each_word_in_a_longer_one_in_any_case() {
    let p = place();
    p.user.will(Answer::Yes);
    drop(p.does(vec![bash("echo \u{39f}\u{394}\u{39f}\u{3a3}\u{391}")], |_| {}).await);
    // The last letter of the word becomes another small letter if it stands at an end.
    assert_eq!(p.found(&Wanted { words: "\u{39f}\u{394}\u{39f}\u{3a3}".into(), ..Wanted::default() }).len(), 1);
}

#[tokio::test]
async fn a_time_far_ahead_leaves_nothing_out() {
    let p = place();
    drop(p.does(vec![("Nope", json!({}))], |_| {}).await);
    for secs in [1 << 40, 1 << 53, 1 << 60] {
        let to = Some(UNIX_EPOCH + Duration::from_secs(secs));
        assert_eq!(p.found(&Wanted { to, ..Wanted::default() }).len(), 1, "until {secs} seconds after 1970");
    }
}

/// While somebody searches, a session of the same program goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_search_in_a_long_history_holds_up_no_session() {
    let p = place();
    drop(p.does(vec![("Nope", json!({}))], |_| {}).await);
    stores::beside(&p.folder, "INSERT INTO misan.decisions(session, agent, at, call, tool, input, decided, decider, who, took_ms)
        SELECT 's' || i % 500, '', i, md5(i::text), 'Bash', '{\"command\":\"' || repeat(md5(i::text), 10) || '\"}', 'allowed', 'rule', 'r', 0 FROM generate_series(1, 400000) i");
    let store = p.store();
    for (name, wanted) in [("a rare decider", Wanted { decider: Some(Decider::Nobody), ..Wanted::default() }), ("a rare word", Wanted { words: "zebra".into(), ..Wanted::default() })] {
        let mut c = p.config(vec![says("one"), says("two"), says("three")]);
        c.store = Some(store.clone());
        let mut a = session::start(c).await.unwrap();
        a.say("one", &mut |_| {}).await.unwrap();
        let s = store.clone();
        let search = std::thread::spawn(move || {
            let since = Instant::now();
            assert_eq!(s.decisions(&wanted, None, 100).unwrap(), []);
            since.elapsed()
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let since = Instant::now();
        a.say("two", &mut |_| {}).await.unwrap();
        let turn = since.elapsed();
        println!("{name}: a turn took {turn:?} beside a search of {:?}", search.join().unwrap());
        assert!(turn < Duration::from_secs(1), "{name}: {turn:?}");
    }
    let since = Instant::now();
    assert_eq!(store.export_decisions(&Wanted::default(), &mut std::io::sink(), Format::Csv).unwrap(), 400_001);
    println!("the export took {:?}", since.elapsed());
}

/// Waits for a word before it says yes.
struct Later(Arc<tokio::sync::Semaphore>, Mutex<usize>);

impl Approver for Later {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        *self.1.lock().unwrap() += 1;
        Box::pin(async {
            self.0.acquire().await.unwrap().forget();
            Answer::Yes
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_in_the_background_does_nothing_once_the_main_agent_is_gone() {
    let p = place();
    let model = Does::new(|r, _| {
        let last = last_of(r);
        let is_sub = r.messages.iter().any(|m| matches!(m, Message::User(t) if t.contains("subwork")));
        match () {
            _ if is_sub && last.contains("subwork") => calls(&[bash("echo x > made.txt")]),
            _ if !is_sub && last.contains("do the work") => calls(&[("Agent", json!({"description": "d", "prompt": "subwork", "name": "bob", "run_in_background": true}))]),
            _ => says("done"),
        }
    });
    let later = Arc::new(Later(Arc::new(tokio::sync::Semaphore::new(0)), Mutex::new(0)));
    let mut c = p.config(vec![]);
    c.model = model;
    c.approver = later.clone();
    c.settings = c.settings.clone().allow("Agent").unwrap();
    let mut a = session::start(c).await.unwrap();
    a.say("do the work", &mut |_| {}).await.unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while *later.1.lock().unwrap() == 0 && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(*later.1.lock().unwrap(), 1);
    drop(a);
    later.0.add_permits(1);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let known = p.all().iter().any(|d| !d.agent.is_empty());
    assert!(!p.root.join("made.txt").exists() || known, "it ran without a line");
}

/// Plan mode, a plan, a question of the agent, an inner call, a turn that is stopped, and a session that goes on.
#[tokio::test]
async fn other_ways_have_one_line_for_each_step() {
    let p = place();
    p.user.answers.lock().unwrap().extend([Answer::Yes, Answer::Yes, Answer::No, Answer::Yes]);
    p.user.chosen.lock().unwrap().push_back(vec!["a".into()]);
    let list = vec![
        ("EnterPlanMode", json!({})), bash("echo planned"), ("ExitPlanMode", json!({"plan": "do it"})),
        ("AskUserQuestion", json!({"questions": [{"question": "q?", "options": [{"label": "a"}, {"label": "b"}]}]})),
        ("Calls", json!({"name": "Bash", "input": {"command": "echo inner"}})), ("Calls", json!({"name": "Bash", "input": {"command": "echo no"}})),
        ("Calls", json!({"name": "Nope", "input": {}})),
    ];
    drop(p.does(list, |c| c.plugins.push(Arc::new(Adds))).await);
    let id = p.ids().remove(0);
    drop(p.does(vec![bash("echo inner")], |c| c.resume = Some(id)).await);
    let all: Vec<_> = p.all().iter().map(|d| format!("{} {} {} {}", d.tool, d.decided.name(), d.decider.name(), d.who)).collect();
    println!("{all:#?}");
    assert_eq!(all.len(), 11, "{all:#?}");
    assert_eq!(p.all().iter().filter(|d| d.decider == Decider::Person).count(), 4);
}

/// In each cell and name of the table, the character 0 and others that PostgreSQL or a pattern could trip over.
#[tokio::test]
async fn strange_input_to_a_search_and_to_the_table() {
    let p = place();
    p.user.will(Answer::NoBecause("a\0b".into()));
    drop(p.does(vec![bash("echo a"), ("N\0pe\r\n\u{2028}x", json!({"\0": "\0\u{1f}"}))], |_| {}).await);
    assert_eq!(p.all().len(), 2);
    for t in ["\0", "%_\\", "'; DROP TABLE decisions", "\u{202e}", ""] {
        let _ = p.found(&Wanted { words: t.into(), tool: Some(t.into()), session: Some(t.into()), ..Wanted::default() });
    }
    let s = p.store();
    for before in [Some(i64::MIN), Some(0), Some(i64::MAX), None] {
        for most in [0, 1, usize::MAX] {
            let _ = s.decisions(&Wanted::default(), before, most).unwrap();
        }
    }
    let old = UNIX_EPOCH.checked_sub(Duration::from_secs(9_999_999));
    assert_eq!(p.found(&Wanted { from: old, ..Wanted::default() }).len(), 2);
    assert_eq!(p.export(&Wanted::default(), Format::JsonLines).split_terminator('\n').count(), 2);
    assert!(cells(&p.export(&Wanted::default(), Format::Csv)).iter().all(|r| r.len() == 16));
}

/// Stops the turn together with the answer.
struct Stops(Arc<Mutex<Option<misan_harness::steer::Steer>>>, Answer);

impl Approver for Stops {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async {
            if let Some(s) = &*self.0.lock().unwrap() {
                s.stop();
            }
            self.1.clone()
        })
    }
}

#[tokio::test]
async fn an_answer_that_stops_the_turn_has_its_line_once() {
    for (answer, right) in [(Answer::Yes, Outcome::Allowed), (Answer::NoBecause("no".into()), Outcome::Refused)] {
        let p = place();
        let steer = Arc::new(Mutex::new(None));
        let mut c = p.config(vec![calls(&[bash("echo x > made.txt")]), says("done")]);
        c.approver = Arc::new(Stops(steer.clone(), answer));
        let mut a = session::start(c).await.unwrap();
        *steer.lock().unwrap() = Some(a.steer());
        let _ = a.say("do the work", &mut |_| {}).await;
        assert_eq!(who(&p.all()), [(Decider::Person, right)]);
        let _ = a.say("go on", &mut |_| {}).await;
        drop(a);
        assert_eq!((who(&p.all()), p.root.join("made.txt").exists()), (vec![(Decider::Person, right)], false));
    }
}

/// Others write while somebody turns pages: nothing that was there at the start is missing or comes twice.
#[tokio::test(flavor = "multi_thread")]
async fn pages_while_others_write() {
    let p = place();
    drop(p.does(vec![("Nope", json!({}))], |_| {}).await);
    let fill = |from: u32, to: u32| format!("INSERT INTO misan.decisions(session, agent, at, call, tool, input, decided, decider, who, took_ms)
        SELECT 's' || i % 7, '', i, i::text, 'T', '{{}}', 'allowed', 'rule', 'r', 0 FROM generate_series({from}, {to}) i");
    stores::beside(&p.folder, &fill(1, 2_000));
    let (folder, more) = (p.folder.clone(), (0..20).map(|n| fill(10_000 + n * 100, 10_099 + n * 100)).collect::<Vec<_>>());
    let writes = std::thread::spawn(move || more.iter().for_each(|sql| stores::beside(&folder, sql)));
    let (s, mut before, mut seen) = (p.store(), None, vec![]);
    loop {
        let page = s.decisions(&Wanted { tool: Some("T".into()), ..Wanted::default() }, before, 37).unwrap();
        let Some(last) = page.last() else { break };
        before = Some(last.id);
        seen.extend(page.iter().map(|d| d.call.parse::<u32>().unwrap()).filter(|n| *n <= 2_000));
    }
    writes.join().unwrap();
    assert_eq!(seen, (1..=2_000).rev().collect::<Vec<_>>());
}
