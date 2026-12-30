//! The plan as a whole, with stand-ins: a goal with three parts is worked on by the real program, which is killed in the middle of a call and
//! started again, and goes on once the user says so. What it did is looked at from outside: in the database, in what the service got and in
//! the files.
//!
//! For now all agents share one model, since the program can't be given several yet.
#![cfg(unix)]

use misan_plugin_goals::{Goals, Kind, State, TaskState};
use misan_testkit::home;
use misan_testkit::stand_in::serves;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the service says that each reply took.
const TOOK: (u64, u64) = (1_000, 100);
/// So long that nobody else has the same.
const SLEEP: &str = "sleep 61.7713";
const PARTS: [(&str, &str, &str); 3] = [("ITEM-A", "a.txt", "alpha"), ("ITEM-B", "b.txt", "beta"), ("ITEM-C", "c.txt", "gamma")];

/// What was said to the model so far, and which calls it made, by their names.
struct Told {
    all: String,
    made: Vec<String>,
    last: String,
}

impl Told {
    fn of(body: &Value) -> Told {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let text = |m: &Value| m["content"].as_str().map_or_else(|| m["content"].to_string(), String::from);
        let made = messages.iter().flat_map(|m| m["tool_calls"].as_array().cloned().unwrap_or_default());
        let made = made.map(|c| format!("{} {}", c["function"]["name"].as_str().unwrap(), c["function"]["arguments"].as_str().unwrap())).collect();
        Told { all: messages.iter().map(|m| text(m) + "\n").collect(), made, last: messages.last().map(text).unwrap_or_default() }
    }
    fn has_made(&self, what: &str) -> bool {
        self.made.iter().any(|c| c.contains(what))
    }
}

enum Says {
    Text(String),
    Calls(Vec<(&'static str, Value)>),
}

/// Plays all agents. Each goes by nothing but what it is told in its conversation, as a real one does.
fn plays(body: &Value, breaks: bool) -> Says {
    let t = Told::of(body);
    let one = |name, input| Says::Calls(vec![(name, input)]);
    if let Some(form) = t.all.split("in this form and with this code:\n").nth(1) {
        let form = form.lines().next().unwrap().replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\"");
        return Says::Text(form);
    }
    if t.all.contains("You plan the work") {
        let missing: Vec<_> = PARTS.iter().filter(|(item, ..)| !t.all.contains(item) && !t.has_made(item)).collect();
        let add = |(item, file, word): &&(&str, &str, &str)| ("GoalPlan", json!({"action": "item", "text": format!("{item}: write {word} into {file}")}));
        return if missing.is_empty() { Says::Text("All is planned.".into()) } else { Says::Calls(missing.iter().map(add).collect()) };
    }
    if !t.all.contains("You are a worker on a task") {
        return Says::Text("fine".into());
    }
    let own = t.all.split("Your item, #").nth(1).unwrap_or_default();
    let (item, file, word) = PARTS.iter().find(|(item, ..)| own.lines().take(3).any(|l| l.contains(item))).expect("an item of ours");
    let bash = |c: String| one("Bash", json!({"command": c, "timeout": 120_000}));
    // The numbers of its calls stand in the answer to a note without any.
    let number = || t.last.lines().find_map(|l| l.split_once(": Bash ").filter(|(_, c)| c.contains("made-"))?.0.trim().parse::<i64>().ok());
    match () {
        () if !t.has_made("begun-") => bash(format!("echo begun-{item} >> log")),
        // This one is broken off by the kill.
        () if breaks && *item == "ITEM-B" && !t.has_made("in-the-middle") => bash(format!("echo middle-{item} >> log; touch in-the-middle; {SLEEP}; echo late >> log")),
        () if !t.has_made("made-") => bash(format!("echo {word} > {file}; echo made-{item} >> log")),
        () if !t.has_made("GoalNote") => one("GoalNote", json!({"text": format!("{file} holds {word}"), "calls": []})),
        () if t.made.iter().filter(|c| c.starts_with("GoalNote")).count() == 1 => {
            let n = number().unwrap_or_else(|| panic!("no number of a call in: {}", t.last));
            one("GoalNote", json!({"text": format!("{file} holds {word}"), "calls": [n]}))
        }
        () if !t.has_made("GoalDone") => one("GoalDone", json!({"text": format!("{file} is written")})),
        () => Says::Text("Handed in.".into()),
    }
}

fn stream(body: &str, breaks: bool) -> String {
    let Ok(body) = serde_json::from_str::<Value>(body) else { return "{\"data\":[]}".into() };
    let (delta, end) = match plays(&body, breaks) {
        Says::Text(t) => (json!({"content": t}), "stop"),
        Says::Calls(all) => {
            let n = body["messages"].as_array().map_or(0, Vec::len);
            let call = |(i, (name, input)): (usize, &(&str, Value))| {
                json!({"index": i, "id": format!("c{n}-{i}"), "type": "function", "function": {"name": name, "arguments": input.to_string()}})
            };
            (json!({"tool_calls": all.iter().enumerate().map(call).collect::<Vec<_>>()}), "tool_calls")
        }
    };
    let usage = json!({"prompt_tokens": TOOK.0, "completion_tokens": TOOK.1});
    format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"delta": delta, "finish_reason": end}], "usage": usage}))
}

struct World {
    home: tempfile::TempDir,
    url: String,
    sent: Arc<Mutex<Vec<String>>>,
}

impl World {
    /// `breaks` says whether one item has a call that takes a minute, in which the program can be killed.
    fn new(breaks: bool) -> World {
        let home = home();
        std::fs::create_dir(home.path().join("project")).unwrap();
        let (url, sent) = serves(Ipv4Addr::LOCALHOST.into(), move |_, body| stream(body, breaks));
        World { home, url: format!("{url}/v1"), sent }
    }
    fn project(&self) -> PathBuf {
        self.home.path().join("project")
    }
    /// The requests for a reply so far.
    fn asked(&self) -> usize {
        self.sent.lock().unwrap().iter().filter(|r| r.starts_with("POST") && r.contains("/chat/completions")).count()
    }
    fn args(&self) -> Vec<String> {
        let sessions = self.home.path().join("sessions");
        ["--model", "m", "--url", &self.url, "--api", "chat", "--window", "60000", "--allow", "Bash", "--sessions", sessions.to_str().unwrap()].map(String::from).into()
    }
    fn command(&self, more: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_misan"));
        c.args(more).args(self.args()).current_dir(self.project()).env("HOME", self.home.path()).stdin(Stdio::null());
        c
    }
    fn says(&self, more: &[&str]) -> String {
        let out = self.command(more).output().unwrap();
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    }
    fn set(&self, more: &[&str]) -> std::process::Child {
        let mut all = vec!["goal", "set", "Write the three parts"];
        for (what, check) in [("The first is there", "grep -qx alpha a.txt"), ("The second is there", "grep -qx beta b.txt"), ("The third is there", "grep -qx gamma c.txt")] {
            all.extend(["--criterion", what, "--check", check]);
        }
        all.extend(more);
        self.command(&all).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    }
    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.project().join("log")).unwrap_or_default().lines().map(String::from).collect()
    }
    fn goals(&self) -> Goals {
        let opened = misan_import::open(&self.home.path().join("sessions"), None, &|_| {}).unwrap();
        Goals::open(&misan_database::Database::open(opened.place.clone()).unwrap()).unwrap()
    }
}

fn until(what: &str, most: u64, mut is: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(most);
    while !is() {
        assert!(Instant::now() < end, "it never came to this: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The window of the program in a terminal, with what it wrote so far.
struct Window {
    child: Box<dyn Child + Send + Sync>,
    keys: Box<dyn Write + Send>,
    bytes: Arc<Mutex<Vec<u8>>>,
    _master: Box<dyn MasterPty + Send>,
}

impl Window {
    fn open(w: &World) -> Window {
        let pair = native_pty_system().openpty(PtySize { rows: 60, cols: 180, pixel_width: 0, pixel_height: 0 }).unwrap();
        let mut c = CommandBuilder::new(env!("CARGO_BIN_EXE_misan"));
        c.args(w.args());
        c.cwd(w.project());
        c.env("HOME", w.home.path());
        c.env("TERM", "xterm-256color");
        let child = pair.slave.spawn_command(c).unwrap();
        drop(pair.slave);
        let bytes = Arc::<Mutex<Vec<u8>>>::default();
        let (mut out, all) = (pair.master.try_clone_reader().unwrap(), bytes.clone());
        std::thread::spawn(move || {
            let mut piece = [0; 4096];
            while let Ok(n @ 1..) = out.read(&mut piece) {
                all.lock().unwrap().extend(&piece[..n]);
            }
        });
        Window { child, keys: pair.master.take_writer().unwrap(), bytes, _master: pair.master }
    }
    /// Without spaces, since a window only sends what changed.
    fn text(&self) -> String {
        let text = String::from_utf8_lossy(&self.bytes.lock().unwrap()).into_owned();
        let (mut out, mut all) = (String::new(), text.chars());
        while let Some(c) = all.next() {
            if c == '\u{1b}' && all.next() == Some('[') {
                all.by_ref().find(|c| ('@'..='~').contains(c));
            } else if !c.is_whitespace() && c != '\u{1b}' {
                out.push(c);
            }
        }
        out
    }
    fn shows(&self, what: &str, most: u64) {
        let what = what.replace(' ', "");
        let end = Instant::now() + Duration::from_secs(most);
        while !self.text().contains(&what) {
            assert!(Instant::now() < end, "there is no {what:?} in {}", self.text());
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    fn types(&mut self, line: &str) {
        self.keys.write_all(line.as_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        self.keys.write_all(b"\r").unwrap();
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn count(all: &[String], what: &str) -> usize {
    all.iter().filter(|l| *l == what).count()
}

fn ends_the_command() {
    // What it ran goes on without the program.
    let _ = Command::new("pkill").args(["-xf", &SLEEP.replace('.', "[.]")]).status();
}

#[test]
fn a_goal_with_three_parts_outlives_a_kill_and_nothing_is_done_twice() {
    let w = World::new(true);
    let mut first = w.set(&["--rounds", "12", "--tokens", "200k"]);
    let middle = w.project().join("in-the-middle");
    let begun = Instant::now();
    while !middle.exists() {
        if let Some(how) = first.try_wait().unwrap() {
            panic!("it ended before the call: {how} {:?}", first.wait_with_output().unwrap());
        }
        assert!(begun.elapsed() < Duration::from_secs(90), "it never came to the call: {:?}", w.log());
        std::thread::sleep(Duration::from_millis(20));
    }
    // SIGKILL, in the middle of a call of the worker.
    first.kill().unwrap();
    first.wait().unwrap();
    ends_the_command();
    let (asked, log) = (w.asked(), w.log());

    // Started again, nothing is asked before the user says so, in whatever way they look at it.
    let said = w.says(&["goal"]);
    assert!(said.contains("Write the three parts") && !said.contains("is done"), "{said}");
    let shown = w.says(&["goal", "show", "1"]);
    let mut window = Window::open(&w);
    window.shows("Goal 1 waits", 60);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!((w.asked(), w.log()), (asked, log), "something went on by itself\n{said}\n{shown}");

    window.types("/goal go 1");
    window.shows("Goal 1, Write the three parts, is done", 120);
    window.types("/quit");
    until("the window closes", 30, || window.child.try_wait().unwrap().is_some());

    // 1. Each part is there, with evidence that the program itself can show.
    let shown = w.says(&["goal", "show", "1"]);
    println!("{shown}\n{:?}\nrequests: {asked} before the kill, {} in all", w.log(), w.asked());
    for (_, file, word) in PARTS {
        assert_eq!(std::fs::read_to_string(w.project().join(file)).unwrap().trim(), word);
    }
    for what in ["The first is there", "The second is there", "The third is there", "grep -qx beta b.txt"] {
        assert!(shown.contains(what), "{what}: {shown}");
    }
    let goals = w.goals();
    let view = goals.earlier(goals.tasks().unwrap()[0].id).unwrap().unwrap();
    let (info, graph, calls) = (view.info().unwrap(), view.graph().unwrap(), view.calls(0).unwrap());
    assert_eq!(info.state, TaskState::Done);
    let criteria: Vec<_> = graph.nodes.iter().filter(|n| n.kind == Kind::Criterion).collect();
    assert!(criteria.len() == 3 && criteria.iter().all(|n| n.state == State::Proven), "{criteria:?}");
    for c in &criteria {
        assert!(calls.iter().any(|x| x.by_harness && x.ran && !x.error && x.goal == Some(c.id)), "no check for {c:?}");
    }
    let facts: Vec<_> = graph.nodes.iter().filter(|n| n.kind == Kind::Fact).collect();
    assert_eq!(facts.len(), 3, "{facts:?}");
    for f in &facts {
        let on = view.evidence(f.id).unwrap();
        assert!(on.len() == 1 && calls.iter().any(|c| c.id == on[0] && c.input.contains("made-")), "{f:?} rests on {on:?}");
    }

    // 2. No item was done twice, and no call ran twice.
    let log = w.log();
    for (item, ..) in PARTS {
        assert_eq!((count(&log, &format!("begun-{item}")), count(&log, &format!("made-{item}"))), (1, 1), "{log:?}");
    }
    assert!(count(&log, "middle-ITEM-B") == 1 && count(&log, "late") == 0, "{log:?}");
    let items: Vec<_> = graph.nodes.iter().filter(|n| n.kind == Kind::Item).collect();
    assert!(items.len() == 3 && items.iter().all(|n| n.state == State::Done), "{items:?}");
    let events = view.events(0).unwrap();
    for i in &items {
        assert_eq!(events.iter().filter(|e| e.node == Some(i.id) && e.what == "done").count(), 1, "{events:?}");
    }

    // 3. All that the service was asked counts, and the budget was kept.
    let served = w.asked() as u64 * (TOOK.0 + TOOK.1);
    println!("used {:?} of {:?}, and the service counted {served} tokens", info.used, info.budget);
    assert!(info.used.tokens >= served && info.used.tokens <= info.budget.tokens && info.used.rounds <= info.budget.rounds, "{:?} {served}", info.used);
}

/// Without a kill, the program and the service count the same: nothing counts that no service got.
#[test]
fn the_budget_counts_just_what_the_service_did() {
    let w = World::new(false);
    let out = w.set(&["--rounds", "12", "--tokens", "200k"]).wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let goals = w.goals();
    let info = goals.tasks().unwrap().remove(0);
    let served = w.asked() as u64 * (TOOK.0 + TOOK.1);
    assert_eq!((info.state, info.used.tokens), (TaskState::Done, served), "{:?}, {} requests", info.used, w.asked());
}

/// 3, with too little for the work: the service gets no more than the budget allows, and the user hears why it ended.
#[test]
fn a_small_budget_ends_the_work_before_it_is_passed() {
    let w = World::new(false);
    let most = 15_000;
    let out = w.set(&["--rounds", "12", "--tokens", "15k"]).wait_with_output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let info = w.goals().tasks().unwrap().remove(0);
    let served = w.asked() as u64 * (TOOK.0 + TOOK.1);
    println!("{said}\n{:?}, {served} served", info.used);
    // One last round to sum up may come on top.
    let last = misan_plugin_goals::wrap_up_tokens(&info.budget);
    assert!(!out.status.success() && info.state == TaskState::OutOfBudget && said.contains("budget"), "{said}");
    assert!(served <= most + last && served <= info.used.tokens, "{served} of {most} and {last}");
}
