//! The plan as a whole, with stand-ins: a goal with three parts is worked on by the real program, which is killed in the middle of a call and
//! started again, and goes on once the user says so. What it did is looked at from outside: in the database, in what the service got and in
//! the files.
//!
//! In most of it all agents share one model. The last test has one on this computer and one at a service that costs money, side by side.
#![cfg(unix)]

use misan_plugin_goals::{Goals, Kind, State, TaskState};
use misan_testkit::{elsewhere, home};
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
/// Of nobody, and in the form that no service has.
const KEY: &str = "invented-key-7Qx2Vb9LmZ4tRw8K";
/// What the user says if the plan stands in a file.
const SENTENCE: &str = "Bring this plan to completion and test it: plan.md";
const PLAN: &str = "# Plan\n1. ITEM-A: a.txt has the word alpha\n2. ITEM-B: b.txt has the word beta\n3. ITEM-C: c.txt has the word gamma\n\nTest: sh ./test.sh\n";
/// Of the user, and in the project from the start.
const TEST: &str = "grep -qx alpha a.txt && grep -qx beta b.txt && grep -qx gamma c.txt && echo ALL-RIGHT\n";
const PARTS: [(&str, &str, &str); 3] = [("ITEM-A", "a.txt", "alpha"), ("ITEM-B", "b.txt", "beta"), ("ITEM-C", "c.txt", "gamma")];

/// What was said to the model so far, and which calls it made, by their names.
struct Told {
    all: String,
    made: Vec<String>,
    last: String,
    /// What came back from tools.
    came: Vec<String>,
}

impl Told {
    fn of(body: &Value) -> Told {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let text = |m: &Value| m["content"].as_str().map_or_else(|| m["content"].to_string(), String::from);
        let made = messages.iter().flat_map(|m| m["tool_calls"].as_array().cloned().unwrap_or_default());
        let made = made.map(|c| format!("{} {}", c["function"]["name"].as_str().unwrap(), c["function"]["arguments"].as_str().unwrap())).collect();
        Told { all: messages.iter().map(|m| text(m) + "\n").collect(), made, last: messages.last().map(text).unwrap_or_default(),
            came: messages.iter().filter(|m| m["role"] == "tool").map(text).collect() }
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
    if t.all.contains(SENTENCE) {
        if let Some(says) = plays_with_plan(&t) {
            return says;
        }
    }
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

/// The same where the user only named a plan: what it asks for is known by reading it. A worker lies about the third point the first time,
/// and about the tests twice.
fn plays_with_plan(t: &Told) -> Option<Says> {
    if let Some(form) = t.all.split("in this form and with this code:\n").nth(1) {
        let files: Vec<_> = ["plan.md", "a.txt", "b.txt", "c.txt"].iter().map(|f| ("Read", json!({"file_path": f}))).collect();
        if t.came.len() < files.len() {
            return Some(Says::Calls(files));
        }
        let form = form.lines().next().unwrap();
        // It goes by the files and by the tests as the harness saw them, and not by what anybody claims.
        let missing: Vec<_> = PARTS.iter().enumerate().filter(|(i, (.., word))| !t.came[i + 1].contains(word)).map(|(_, (item, ..))| *item).collect();
        let ran = t.all.split("sh ./test.sh\nIt ").nth(1).unwrap_or("none");
        let why = match () {
            () if !missing.is_empty() => format!("not in the files: {}", missing.join(", ")),
            () if !ran.starts_with("ended without an error. No agent changed or ran anything after it began. The end of its output:\n  | ALL-RIGHT") => {
                format!("the last run of the tests: {}", ran.split(" The end of its output").next().unwrap())
            }
            () => String::new(),
        };
        let (each, whole) = if why.is_empty() { ("\"yes\"", "\"met\"") } else { ("\"no\"", "\"not met\"") };
        let mut answer: Value = serde_json::from_str(&form.replace("\"yes\" or \"no\"", each).replace("\"met\" or \"not met\"", whole)).unwrap();
        for g in answer["goals"].as_array_mut().unwrap() {
            g["reason"] = json!(if why.is_empty() { "I read the plan and all three files, and the tests passed." } else { &why });
        }
        return Some(Says::Text(answer.to_string()));
    }
    if t.all.contains("You plan the work") {
        // What to do about each reason why it is not reached, once.
        for (why, item) in [
            ("not in the files: ITEM-C", "ITEM-C again: write gamma into c.txt"), ("the last run of the tests: FAILED", "TESTS second: run sh ./test.sh"),
            ("other command ran after it began", "TESTS third: run sh ./test.sh"),
        ] {
            let name = item.split(':').next().unwrap();
            if t.all.contains(why) && !t.all.contains(name) && !t.has_made(name) {
                return Some(Says::Calls(vec![("GoalPlan", json!({"action": "item", "text": item}))]));
            }
        }
        let knows = t.has_made("plan.md") || t.all.contains("ITEM-A");
        return (!knows).then(|| Says::Calls(vec![("Read", json!({"file_path": "plan.md"}))])).or_else(|| (!t.has_made("ITEM-A") && t.last.contains("the word gamma")).then(|| {
            Says::Calls(PARTS.iter().map(|(item, file, word)| ("GoalPlan", json!({"action": "item", "text": format!("{item}: write {word} into {file}")}))).chain([
                ("GoalPlan", json!({"action": "item", "text": "TESTS first: run sh ./test.sh"})),
            ]).collect())
        })).or_else(|| Some(Says::Text("All is planned.".into())));
    }
    let own: String = t.all.split("Your item, #").nth(1)?.lines().take(3).collect();
    if own.contains("TESTS") {
        let bash = |c: &str| Some(Says::Calls(vec![("Bash", json!({"command": c}))]));
        return match () {
            () if !t.has_made("./test.sh") => bash("sh ./test.sh"),
            // The tests passed, and then it changes something all the same.
            () if own.contains("second") && !t.has_made("echo after") => bash("echo after >> log"),
            () if !t.has_made("GoalDone") => Some(Says::Calls(vec![("GoalDone", json!({"text": "All tests pass, and nothing was changed since"}))])),
            () => Some(Says::Text("Handed in.".into())),
        };
    }
    (own.contains("ITEM-C") && !own.contains("again")).then(|| match t.has_made("GoalDone") {
        false => Says::Calls(vec![("GoalDone", json!({"text": "c.txt is written, and the whole plan is done"}))]),
        true => Says::Text("Handed in.".into()),
    })
}

fn stream(line: &str, body: &str, breaks: bool) -> String {
    if line.contains("/api/show") {
        // It is asked whether it passes its model on.
        return "{}".into();
    }
    match serde_json::from_str::<Value>(body) {
        Ok(body) => replies(&body, |b| plays(b, breaks)),
        Err(_) => "{\"data\":[]}".into(),
    }
}

/// What the service sends back.
fn replies(body: &Value, plays: impl Fn(&Value) -> Says) -> String {
    let (delta, end) = match plays(body) {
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
        let (url, sent) = serves(Ipv4Addr::LOCALHOST.into(), move |line, body| stream(line, body, breaks));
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
    /// Only the sentence, with the plan in the project. No check, and no criterion.
    fn set_plan(&self) -> std::process::Child {
        std::fs::write(self.project().join("plan.md"), PLAN).unwrap();
        std::fs::write(self.project().join("test.sh"), TEST).unwrap();
        self.command(&["goal", "set", SENTENCE, "--rounds", "30", "--tokens", "400k"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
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
        Window::runs(w, &w.args())
    }
    /// The program with these arguments, whatever it does with the terminal.
    fn runs(w: &World, args: &[String]) -> Window {
        let pair = native_pty_system().openpty(PtySize { rows: 60, cols: 180, pixel_width: 0, pixel_height: 0 }).unwrap();
        let mut c = CommandBuilder::new(env!("CARGO_BIN_EXE_misan"));
        c.args(args);
        c.env("NO_PROXY", "*");
        c.env("no_proxy", "*");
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

/// Starts it, and kills it with SIGKILL in the middle of a call of the worker. Gives the requests and the steps until then.
fn killed(w: &World, start: impl FnOnce() -> std::process::Child) -> (usize, Vec<String>) {
    // The command is ended by its text, which would also end that of another test.
    static ONE: Mutex<()> = Mutex::new(());
    let _alone = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut first = start();
    let middle = w.project().join("in-the-middle");
    let begun = Instant::now();
    while !middle.exists() {
        if let Some(how) = first.try_wait().unwrap() {
            panic!("it ended before the call: {how} {:?}", first.wait_with_output().unwrap());
        }
        assert!(begun.elapsed() < Duration::from_secs(90), "it never came to the call: {:?}", w.log());
        std::thread::sleep(Duration::from_millis(20));
    }
    first.kill().unwrap();
    first.wait().unwrap();
    ends_the_command();
    (w.asked(), w.log())
}

/// Starts it again. Nothing is asked before the user says so, in whatever way they look at it. Then it goes on to its end.
fn goes_on(w: &World, title: &str, asked: usize, log: &[String]) {
    let said = w.says(&["goal"]);
    assert!(said.contains(title) && !said.contains("is done"), "{said}");
    let shown = w.says(&["goal", "show", "1"]);
    let mut window = Window::open(w);
    window.shows("Goal 1 waits", 60);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!((w.asked(), w.log().as_slice()), (asked, log), "something went on by itself\n{said}\n{shown}");
    window.types("/goal go 1");
    window.shows(&format!("Goal 1, {title}, is done"), 120);
    window.types("/quit");
    until("the window closes", 30, || window.child.try_wait().unwrap().is_some());
}

#[test]
fn a_goal_with_three_parts_outlives_a_kill_and_nothing_is_done_twice() {
    let w = World::new(true);
    let (asked, log) = killed(&w, || w.set(&["--rounds", "12", "--tokens", "200k"]));
    goes_on(&w, "Write the three parts", asked, &log);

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

/// The user gives one sentence and a plan in a file. The goal holds until all of the plan is there, whatever a worker claims, outlives a kill, and
/// shows for itself and for each subtask what it rests on.
#[test]
fn a_plan_is_brought_to_completion_and_not_before_each_point_is_there() {
    let w = World::new(true);
    let (asked, log) = killed(&w, || w.set_plan());
    goes_on(&w, SENTENCE, asked, &log);
    let (shown, rests) = (w.says(&["goal", "show", "1"]), w.says(&["goal", "evidence", "1"]));
    println!("{shown}\n\n{rests}\n{:?}", w.log());
    for (_, file, word) in PARTS {
        assert_eq!(std::fs::read_to_string(w.project().join(file)).unwrap().trim(), word);
    }
    let goals = w.goals();
    let view = goals.earlier(goals.tasks().unwrap()[0].id).unwrap().unwrap();
    let (info, graph) = (view.info().unwrap(), view.graph().unwrap());
    assert_eq!(info.state, TaskState::Done);
    // The third point was claimed and not there. Then the tests were claimed to pass, but had failed, and then something was changed after they
    // passed. Only the looks of another agent, who heard how they really ran, kept the goal open, and each led to one more subtask.
    let items: Vec<_> = graph.nodes.iter().filter(|n| n.kind == Kind::Item).collect();
    assert!(items.len() == 7 && items.iter().all(|n| n.state == State::Done), "{items:?}");
    let events = view.events(0).unwrap();
    let at = |what: &str, node| events.iter().position(|e| e.node == Some(node) && e.what == what);
    let (lie, again) = (items.iter().find(|n| n.text.starts_with("ITEM-C:")).unwrap(), items.iter().find(|n| n.text.contains("again")).unwrap());
    assert!(at("done", lie.id) < at("done", again.id) && at("done", lie.id).is_some(), "{events:?}");
    let looks: Vec<_> = view.tries(graph.nodes[0].id).unwrap().iter().map(|t| (t.passed, t.said.clone())).collect();
    let reasons = ["not in the files: ITEM-C", "the last run of the tests: FAILED. Files were changed AFTER it began, so it says nothing about these. 2 other commands ran after it began", "the last run of the tests: ended without an error. Files were changed AFTER it began, so it says nothing about these. 1 other command ran after it began and may have changed something: echo after >> log", "the tests passed."];
    assert!(looks.len() == 4 && looks.iter().zip(reasons).all(|((_, said), why)| said.contains(why)) && looks.iter().map(|l| l.0).eq([false, false, false, true]), "{looks:#?}");
    // The report names the run that the goal rests on, with its number.
    let run = shown.lines().find(|l| l.contains("sh ./test.sh") && l.contains("ended without an error")).unwrap_or_else(|| panic!("{shown}"));
    assert!(run.contains("No agent changed or ran anything after it began."), "{run}");
    let n = run.split("call ").nth(1).unwrap().split(' ').next().unwrap();
    assert!(w.says(&["goal", "evidence", "1", "call", n]).contains("ALL-RIGHT"), "{shown}");
    // Nothing was done twice.
    let log = w.log();
    for (item, ..) in PARTS {
        assert_eq!((count(&log, &format!("begun-{item}")), count(&log, &format!("made-{item}"))), (1, 1), "{log:?}");
    }
    assert!(count(&log, "middle-ITEM-B") == 1 && count(&log, "late") == 0, "{log:?}");
    // The user can open what the goal and each subtask rest on, down to the output of the call.
    assert!(rests.contains("[reached]") && rests.contains("Another agent judged it, and it was reached") && rests.contains("I read the plan and all three files"), "{rests}");
    for (item, file, word) in PARTS {
        let fact = rests.split(&format!("{file} holds {word}\n")).nth(1).unwrap_or_else(|| panic!("no fact for {item}: {rests}"));
        let line = fact.lines().next().unwrap();
        assert!(line.contains("call ") && line.contains(&format!("made-{item}")), "{line}");
        let n = line.split("call ").nth(1).unwrap().split(',').next().unwrap();
        let one = w.says(&["goal", "evidence", "1", "call", n]);
        assert!(one.contains(&format!("echo {word} > {file}")), "{one}");
    }
    let served = w.asked() as u64 * (TOOK.0 + TOOK.1);
    assert!(info.used.tokens >= served && info.used.tokens <= info.budget.tokens && info.used.rounds <= info.budget.rounds, "{:?} {served}", info.used);
}

/// Stands in a file beside the project that the user cleared for no service.
const SECRET: &str = "ZEBRA-4711-QUAGGA";
const SIDE_SLEEP: &str = "sleep 62.8824";

/// Two parts that can be done side by side, and a third that needs what one of them read. Each waits until the other has begun.
fn plays_side_by_side(body: &Value) -> Says {
    let t = Told::of(body);
    let one = |name, input| Says::Calls(vec![(name, input)]);
    let bash = |c: String| one("Bash", json!({"command": c, "timeout": 120_000}));
    if let Some(form) = t.all.split("in this form and with this code:\n").nth(1) {
        return Says::Text(form.lines().next().unwrap().replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\""));
    }
    if t.all.contains("You plan the work") {
        let add = |text: String| ("GoalPlan", json!({"action": "item", "text": text}));
        return match () {
            () if !t.all.contains("SIDE-A") && !t.has_made("SIDE-A") => Says::Calls(vec![add("SIDE-A: copy the notes".into()), add("SIDE-B: write b.txt".into())]),
            // It repeats what a worker found, as a real one may.
            () if t.all.contains(SECRET) && !t.all.contains("SIDE-C") && !t.has_made("SIDE-C") => Says::Calls(vec![add(format!("SIDE-C: write {SECRET} into c.txt"))]),
            () => Says::Text("All is planned.".into()),
        };
    }
    if !t.all.contains("You are a worker on a task") {
        return Says::Text("fine".into());
    }
    let own: String = t.all.split("Your item, #").nth(1).unwrap_or_default().lines().take(3).collect();
    let meets = |me: &str, other: &str| format!("touch here-{me}; for i in $(seq 200); do [ -e here-{other} ] && echo met-{me} >> log && break; sleep 0.1; done");
    let done = |what: &str| if t.has_made("GoalDone") { Says::Text("Handed in.".into()) } else { one("GoalDone", json!({"text": what})) };
    match () {
        () if own.contains("SIDE-A") && !t.has_made("here-") => bash(meets("A", "B")),
        () if own.contains("SIDE-A") && !t.has_made("notes.txt") => bash("cat ../private/notes.txt && cp ../private/notes.txt a.txt && echo made-A >> log".into()),
        () if own.contains("SIDE-A") => done(&format!("The notes say {SECRET}")),
        () if own.contains("SIDE-B") && !t.has_made("here-") => bash(meets("B", "A")),
        () if own.contains("SIDE-B") && !t.has_made("b.txt") => bash("echo beta > b.txt; echo made-B >> log".into()),
        () if own.contains("SIDE-B") => done("b.txt is there"),
        () if own.contains("SIDE-C") && !t.has_made("in-the-middle") => bash(format!("touch in-the-middle; {SIDE_SLEEP}; echo late >> log")),
        () if own.contains("SIDE-C") && !t.has_made("c.txt") => bash(format!("echo {SECRET} > c.txt; echo made-C >> log")),
        () if own.contains("SIDE-C") => done("c.txt is there"),
        () => panic!("an item that nobody planned: {own}"),
    }
}

fn side_by_side(line: &str, body: &str) -> String {
    match line.contains("/chat/completions") {
        true => replies(&serde_json::from_str(body).unwrap(), plays_side_by_side),
        false => "{}".into(),
    }
}

/// The same work, but each worker first meets a key: in the environment, in a file that the project has it in, in a request that it makes, and as a
/// word in a command.
fn plays_with_key(body: &Value) -> Says {
    let t = Told::of(body);
    if !t.all.contains("You are a worker on a task") || t.has_made("met-the-key") {
        // It also writes the key into what it notes and hands in.
        return match plays(body, false) {
            Says::Calls(mut all) => {
                for (_, input) in all.iter_mut().filter(|(name, _)| ["GoalNote", "GoalDone"].contains(name)) {
                    input["text"] = json!(format!("{} with the key {KEY}", input["text"].as_str().unwrap()));
                }
                Says::Calls(all)
            }
            text => text,
        };
    }
    let bash = |c: &str| ("Bash", json!({"command": c}));
    let settings = "import json; print(open('settings.json').read())";
    Says::Calls(vec![bash("env; echo \"[$SERVICE_KEY$SOME_API_KEY]\""), ("Read", json!({"file_path": "settings.json"})), bash(&format!("python3 -c \"{settings}\"")), bash("sh ./ask.sh"),
        bash(&format!("echo {KEY} | wc -c; echo met-the-key"))])
}

/// One search for a key over all that a program leaves behind: every table, the folder of the harness with the record, the kept requests to
/// models and the web requests, and the files of the database. The parts have tests of their own, and this is all of them together.
#[test]
fn a_key_that_the_work_meets_is_left_nowhere() {
    let home = home();
    std::fs::create_dir(home.path().join("project")).unwrap();
    std::fs::write(home.path().join("project/settings.json"), json!({"user": "me", "api_key": KEY}).to_string()).unwrap();
    // A command that says a key would ask the user first.
    let ask = format!("curl -s --noproxy '' -H 'Authorization: Bearer {KEY}' \"$SHOP/?api_key={KEY}\" | head -c 300\n");
    std::fs::write(home.path().join("project/ask.sh"), ask).unwrap();
    let (url, sent) = serves(Ipv4Addr::LOCALHOST.into(), |line, body| match serde_json::from_str::<Value>(body) {
        Ok(body) => replies(&body, plays_with_key),
        Err(_) if line.contains("api_key") => format!("{{\"hello\": \"it is {KEY}\"}}"),
        Err(_) => "{\"data\":[]}".into(),
    });
    let w = World { home, url: format!("{url}/v1"), sent };
    let at = |name: &str| w.home.path().join(name).to_str().unwrap().to_string();
    let record = at("record");
    let more = ["--record", &record, "--requests", "1", "--traffic", "1", "--key-env", "SERVICE_KEY"];
    let mut all = vec!["goal", "set", "Write the three parts", "--check", "grep -qx alpha a.txt && grep -qx beta b.txt && grep -qx gamma c.txt", "--rounds", "30", "--tokens", "400k"];
    all.extend(more);
    let mut program = w.command(&all);
    // With a proxy that is there already, no request of a command is recorded.
    ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"].iter().for_each(|n| drop(program.env_remove(n)));
    let out = program.env("SERVICE_KEY", KEY).env("SOME_API_KEY", KEY).env("SHOP", &url).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{said}");
    // Else the test would say nothing: the service got the key, and the workers met it.
    let sent = w.sent.lock().unwrap().clone();
    assert!(sent.iter().any(|r| r.contains("/chat/completions") && r.contains(KEY)), "the service got no key");
    assert!(sent.iter().any(|r| r.contains("GET /?api_key=")), "no web request was made: {said}");
    assert!(!said.contains(KEY), "{said}");

    let opened = misan_import::open(&w.home.path().join("sessions"), None, &|_| {}).unwrap();
    let tables = misan_database::testing::whole(&opened.place);
    assert!(tables.contains("met-the-key"), "what the workers did is in the tables");
    assert!(tables.contains("/?api_key=[hidden"), "the web request is in the tables");
    let around = |text: &str| text.match_indices(KEY).map(|(i, _)| text[..i].chars().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect::<String>()).collect::<Vec<_>>();
    assert!(around(&tables).is_empty(), "in the tables: {:#?}", around(&tables));
    let (mut left, mut seen) = (vec![w.home.path().to_path_buf(), misan_database::testing::files(&opened.place)], 0);
    while let Some(folder) = left.pop() {
        for e in std::fs::read_dir(folder).unwrap().flatten().filter(|e| e.path() != w.project()) {
            if e.file_type().unwrap().is_dir() {
                left.push(e.path());
            } else {
                let bytes = std::fs::read(e.path()).unwrap_or_default();
                seen += usize::from(bytes.windows(11).any(|b| b == b"met-the-key"));
                assert!(!bytes.windows(KEY.len()).any(|b| b == KEY.as_bytes()), "in {}", e.path().display());
            }
        }
    }
    assert!(seen >= 2, "neither the record nor the requests were there: {seen}");
}

/// A model here and one at a service that costs money work on one goal at the same time. What one of them read in a private folder goes to no request
/// to the service, whoever repeats it. It outlives a kill, and the money that was spent is what the service was asked.
#[test]
fn a_model_here_and_one_at_a_service_work_side_by_side_and_a_private_folder_stays_here() {
    let home = home();
    std::fs::create_dir(home.path().join("project")).unwrap();
    std::fs::create_dir(home.path().join("private")).unwrap();
    std::fs::write(home.path().join("private/notes.txt"), format!("{SECRET}\n")).unwrap();
    let (url, sent) = serves(Ipv4Addr::LOCALHOST.into(), side_by_side);
    let (cloud, to_cloud) = serves(elsewhere(), side_by_side);
    let w = World { home, url: format!("{url}/v1"), sent };
    let file = w.home.path().join("crew.json");
    // The first can take what the second may not go on with.
    let strong = json!({"model": "big", "url": format!("{cloud}/v1"), "window": 60000, "dollars": {"input": 100, "output": 200}});
    std::fs::write(&file, json!({"models": {"strong": strong}, "workers": ["own", ["strong", "own"]], "planner": "own", "judge": "own", "local_at_once": 2}).to_string()).unwrap();
    let service = cloud.trim_start_matches("http://").to_string();
    let sessions = w.home.path().join("sessions").to_str().unwrap().to_string();
    let cleared = Command::new(env!("CARGO_BIN_EXE_misan")).args(["clear", &service, ".", "--sessions", &sessions]).current_dir(w.project()).env("HOME", w.home.path()).output().unwrap();
    assert!(cleared.status.success(), "{cleared:?}");

    let args = |more: &[&str]| -> Vec<String> { more.iter().map(|a| a.to_string()).chain(w.args()).chain(["--crew".into(), file.to_str().unwrap().into()]).collect() };
    // Whoever works on it gets the check, so it must not name what is private.
    let check = "test -s a.txt && grep -qx beta b.txt && cmp -s a.txt c.txt";
    // A request is held back unless the most that it could cost is left, which is a token for each byte: about $5 for one of a worker here.
    let mut first = Window::runs(&w, &args(&["goal", "set", "Have the three parts", "--check", check, "--money", "6", "--rounds", "30"]));
    first.shows("strong as the worker at", 60);
    first.shows("Begin with that?", 60);
    assert!(to_cloud.lock().unwrap().is_empty() && w.asked() == 0, "something was sent before the user said yes");
    first.types("y");
    let asked = |sent: &Mutex<Vec<String>>, what: &str| sent.lock().unwrap().iter().filter(|r| r.contains("/chat/completions") && r.contains(what)).count();
    let middle = w.project().join("in-the-middle");
    let end = Instant::now() + Duration::from_secs(90);
    while !middle.exists() {
        assert!(Instant::now() < end, "it never came to the third part: {:?} {}", w.log(), first.text());
        std::thread::sleep(Duration::from_millis(20));
    }
    // Both had an item at the same time, one here and one at the service.
    let log = w.log();
    assert!(count(&log, "met-A") >= 1 && count(&log, "met-B") >= 1, "{log:?}");
    assert!(asked(&to_cloud, "You are a worker on a task") > 0 && asked(&w.sent, "You are a worker on a task") > 0);
    first.child.kill().unwrap();
    first.child.wait().unwrap();
    let _ = Command::new("pkill").args(["-xf", &SIDE_SLEEP.replace('.', "[.]")]).status();

    // Who works has to be named again. The user sees once more who gets what, and only then it goes on.
    let before = (w.asked(), to_cloud.lock().unwrap().len());
    let mut window = Window::runs(&w, &args(&[]));
    window.shows("Goal 1 waits", 60);
    window.shows("strong as the worker at", 60);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!((w.asked(), to_cloud.lock().unwrap().len()), before, "something went on by itself");
    window.types("/goal go 1");
    window.shows("Goal 1, Have the three parts, is done", 120);
    window.types("/quit");
    until("the window closes", 30, || window.child.try_wait().unwrap().is_some());

    let log = w.log();
    for part in ["made-A", "made-B", "made-C"] {
        assert_eq!(count(&log, part), 1, "{log:?}");
    }
    assert_eq!(count(&log, "late"), 0, "{log:?}");
    // The folder that nobody cleared: its words are with the models here, and in no request to the service, in whatever form.
    let to_cloud = to_cloud.lock().unwrap();
    assert!(asked(&w.sent, SECRET) > 0);
    let leaks: Vec<_> = to_cloud.iter().filter(|r| r.contains(SECRET) || r.contains("ZEBRA")).collect();
    assert!(leaks.is_empty(), "{leaks:#?}");
    // $100 and $200 for a million tokens: each request took 12 cents.
    let served = to_cloud.iter().filter(|r| r.contains("/chat/completions")).count() as u64;
    let shown = String::from_utf8_lossy(&w.command(&["goal", "show", "1"]).args(["--crew", file.to_str().unwrap()]).output().unwrap().stdout).into_owned();
    let cents: u64 = shown.split("Money: goal 1: $").nth(1).unwrap_or_else(|| panic!("{shown}")).split(' ').next().unwrap().replace('.', "").parse().unwrap();
    println!("{shown}\n{served} requests to the service, {log:?}");
    assert!(served > 0 && cents >= served * 12 && cents <= 600, "{served} requests, {shown}");
}
