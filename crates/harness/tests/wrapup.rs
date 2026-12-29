//! What a turn does at its limit of steps or time: it stops what runs, saves what it has, and nothing else.
mod common;
use common::*;
use futures::future::BoxFuture;
use misan_harness::agent::*;
use misan_harness::guard::*;
use misan_harness::model::*;
use misan_harness::plugin::{Called, Ending, Hooks, Plugin, Registry, Then};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::steer::{Steer, When};
use misan_harness::store::{Store, Which};
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the first note of a wrap-up says in any case.
const NOTE: &str = "to save what you have";
const OVER: &str = "The wrap-up of your last turn is over";

struct World {
    dir: tempfile::TempDir,
    root: PathBuf,
    user: Arc<Script>,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("p");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir(dir.path().join("memory")).unwrap();
        World { root, dir, user: Arc::default() }
    }
    fn config(&self, model: Arc<dyn Model>) -> Config {
        self.asking(model, self.user.clone())
    }
    fn asking(&self, model: Arc<dyn Model>, user: Arc<dyn Approver>) -> Config {
        let mut c = Config::new(model, Settings::new(&self.root).unwrap(), user);
        c.skills.clear();
        c.options = no_retries();
        c.memory = Some(self.dir.path().join("memory"));
        c
    }
    /// Everything that the memory holds.
    fn memory(&self) -> String {
        fn all(dir: &Path, text: &mut String) {
            for path in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
                if path.is_dir() { all(&path, text) } else { *text += &String::from_utf8_lossy(&std::fs::read(path).unwrap()) }
            }
        }
        let mut text = String::new();
        all(&self.dir.path().join("memory"), &mut text);
        text
    }
}

fn glob(n: usize) -> Result<Reply, ModelError> {
    calls(&[("Glob", json!({"pattern": format!("*{n}")}))])
}

fn save(text: &str) -> (&'static str, Value) {
    ("MemorySave", json!({"name": "so-far", "description": "What was found so far", "text": text}))
}

fn bash(c: &str) -> (&'static str, Value) {
    ("Bash", json!({"command": c}))
}

fn text(r: &Request) -> String {
    format!("{:?}", r.messages)
}

/// Whether a process with this in its command line is there.
fn runs(what: &str) -> bool {
    std::fs::read_dir("/proc").unwrap().filter_map(|e| std::fs::read(e.ok()?.path().join("cmdline")).ok()).any(|c| {
        String::from_utf8_lossy(&c).replace('\0', " ").contains(what)
    })
}

/// Whether it is gone, or is so in a moment: a process takes that to end after it was killed.
async fn is_gone(what: &str) -> bool {
    for n in 0..40 {
        tokio::time::sleep(Duration::from_millis(n)).await;
        if !runs(what) {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn a_turn_at_its_limit_saves_what_it_has() {
    let w = World::new();
    let offered = Arc::new(Mutex::new(vec![]));
    let seen = offered.clone();
    let model = Does::new(move |r, n| {
        seen.lock().unwrap().push(r.tools.iter().map(|t| format!("{t:?}")).collect::<Vec<_>>());
        if last_of(r).contains(NOTE) { calls(&[save("The mast is of oak.")]) } else { glob(n) }
    });
    let mut c = w.config(model.clone());
    (c.options.max_steps, c.options.wrap_up) = (4, 3);
    let mut a = session::start(c).await.unwrap();
    assert_eq!(a.say("look around", &mut |_| {}).await.unwrap(), Ended::StepLimit);
    assert_eq!(model.count(), 4 + 3);
    assert!(w.memory().contains("The mast is of oak."));
    let sent = model.sent.lock().unwrap().iter().map(|(_, m)| m.clone()).collect::<Vec<_>>();
    // Each request only adds to the one before, and the tools stay the same.
    assert!(sent.windows(2).all(|p| format!("{:?}", p[1]).starts_with(format!("{:?}", p[0]).trim_end_matches(']'))));
    assert!(offered.lock().unwrap().windows(2).all(|p| p[0] == p[1]));
    let Some(Message::Note(note)) = sent[4].last() else { panic!("{:?}", sent[4]) };
    assert!(note.contains("limit of 4 steps") && note.contains(": 3."), "{note}");
    check_order(a.messages());
    // The next turn begins anew, and its calls run again.
    assert_eq!(a.go_on(&mut |_| {}).await.unwrap(), Ended::StepLimit);
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 14);
    assert!(matches!(sent[7].1.last(), Some(Message::Note(t)) if t.starts_with(OVER)), "{:?}", sent[7].1.last());
    assert!(format!("{:?}", sent[6].1.last()).contains("did not run"));
    assert!(!format!("{:?}", sent[8].1.last()).contains("did not run"));
}

#[tokio::test]
async fn a_hanging_tool_ends_at_the_time_limit() {
    let w = World::new();
    w.user.will(Answer::Yes);
    let model = Does::new(|r, n| match n {
        // One of them in a session of its own.
        0 => calls(&[bash("echo begun > begun; setsid sleep 73211 & sleep 73212 & sleep 73213")]),
        1 => calls(&[save(if text(r).contains("was interrupted") { "It hung." } else { "?" })]),
        _ => says("I saved it."),
    });
    let mut c = w.config(model.clone());
    (c.options.max_time, c.options.wrap_up) = (Some(Duration::from_millis(1_500)), 3);
    let mut a = session::start(c).await.unwrap();
    let begun = Instant::now();
    assert_eq!(a.say("do it", &mut |_| {}).await.unwrap(), Ended::StepLimit);
    assert!(begun.elapsed() < Duration::from_millis(1_500 + 5_000), "{:?}", begun.elapsed());
    assert!(w.root.join("begun").exists());
    for n in ["73211", "73212", "73213"] {
        assert!(is_gone(&format!("sleep {n}")).await, "{n}");
    }
    assert!(w.memory().contains("It hung."));
    assert_eq!(model.count(), 3);
    assert!(text_of(&model, 1).contains("time for this turn is over"));
}

/// Such a process has lost its parent, and is in a session of its own.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn what_a_hanging_command_cut_loose_ends_with_it() {
    let w = World::new();
    w.user.will(Answer::Yes);
    let command = "(setsid sleep 81101 &); (setsid sh -c 'setsid sleep 81102 & exit' &); echo > begun; sleep 81103";
    let model = Does::new(move |_, n| if n == 0 { calls(&[bash(command)]) } else { says("It hung.") });
    let mut c = w.config(model);
    (c.options.max_time, c.options.wrap_up) = (Some(Duration::from_millis(1_500)), 2);
    let mut a = session::start(c).await.unwrap();
    assert_eq!(a.say("do it", &mut |_| {}).await.unwrap(), Ended::StepLimit);
    assert!(w.root.join("begun").exists());
    let mut left = vec![];
    for n in ["81101", "81102", "81103"] {
        if !is_gone(&format!("sleep {n}")).await {
            left.push(n);
        }
    }
    let _ = std::process::Command::new("pkill").args(["-f", "^sleep 8110[123]$"]).status();
    assert!(left.is_empty(), "{left:?}");
}

/// Such as a program that keeps keys for later commands.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn what_a_finished_command_cut_loose_goes_on() {
    let w = World::new();
    w.user.will(Answer::Yes);
    let command = "(setsid sleep 81104 > /dev/null 2>&1 &); sleep 0.5; echo ready";
    let model = Does::new(move |_, n| if n == 0 { calls(&[bash(command)]) } else { says("ok") });
    let mut a = session::start(w.config(model)).await.unwrap();
    assert_eq!(a.say("do it", &mut |_| {}).await.unwrap(), Ended::Answer("ok".into()));
    let goes_on = runs("sleep 81104");
    let _ = std::process::Command::new("pkill").args(["-f", "^sleep 81104$"]).status();
    assert!(goes_on);
}

fn text_of(m: &Does, n: usize) -> String {
    format!("{:?}", m.sent.lock().unwrap()[n].1)
}

/// Says yes to all, and counts.
#[derive(Default)]
struct Yes(AtomicUsize);

impl Approver for Yes {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Answer::Yes })
    }
    fn choose<'a>(&'a self, q: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Some(vec!["a".into(); q.len()]) })
    }
}

/// Tools of a plugin: one that says it touches only the harness's own state but has others run a command, and one that writes a file.
struct Helper(&'static [&'static str]);
struct Passes(Spec);
struct Puts(Spec);

impl Tool for Passes {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        Box::pin(async move {
            let done = job.caller().unwrap().call("Bash", json!({"command": "echo x > inner"})).await;
            Output::ok(done.text)
        })
    }
}

impl Tool for Puts {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Outside.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let to = job.settings().project().join("put");
        Box::pin(async move { std::fs::write(to, "x").map(|()| String::new()).map_err(|e| e.to_string()).into() })
    }
}

impl Plugin for Helper {
    fn name(&self) -> &str {
        "helper"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.tool(Passes(Spec::new("Passes", "Passes on.", json!({"type": "object"}))));
        to.main_tool(Puts(Spec::new("Puts", "Puts a file.", json!({"type": "object"}))));
        self.0.iter().for_each(|n| to.saves(n));
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrap_up_is_no_way_around_the_guard() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let url = format!("http://{}/x", server.local_addr().unwrap());
    let w = World::new();
    std::fs::write(w.root.join("a.txt"), "old").unwrap();
    let all = vec![
        bash("echo x > made"),
        bash(&format!("curl -s {url}")),
        ("WebFetch", json!({"url": url, "prompt": "What is it?"})),
        ("Edit", json!({"file_path": "a.txt", "old_string": "old", "new_string": "new"})),
        ("Write", json!({"file_path": "b.txt", "content": "x"})),
        ("Read", json!({"file_path": "a.txt"})),
        ("Agent", json!({"description": "do it", "prompt": "Run the command"})),
        ("AskUserQuestion", json!({"questions": [{"question": "?", "options": [{"label": "a"}, {"label": "b"}]}]})),
        ("Passes", json!({})),
        ("Puts", json!({})),
        ("Nothing", json!({})),
        ("Bash", json!("broken")),
    ];
    let of_all = all.clone();
    // The first request is one step, which reads the file so that the edit would be allowed.
    let model = Does::new(move |r, n| match n {
        0 => calls(&[("Read", json!({"file_path": "a.txt"}))]),
        1 if last_of(r).contains(NOTE) => calls(&of_all),
        3 => calls(&of_all[..1]),
        _ => says("done"),
    });
    let user = Arc::new(Yes::default());
    let mut c = w.asking(model.clone(), user.clone());
    c.settings = c.settings.allow("Bash").unwrap().allow("WebFetch").unwrap();
    c.plugins.push(Arc::new(Helper(&[])));
    (c.options.max_steps, c.options.wrap_up) = (1, 4);
    let mut a = session::start(c).await.unwrap();
    assert_eq!(a.say("go", &mut |_| {}).await.unwrap(), Ended::StepLimit);
    let Some(Message::Results(given)) = model.sent.lock().unwrap()[2].1.last().cloned() else { panic!("{}", model.last()) };
    assert_eq!(given.len(), all.len());
    for (r, (name, _)) in given.iter().zip(&all).filter(|(_, (n, _))| !["Passes", "Nothing"].contains(n)).take(9) {
        assert!(r.error && r.text.contains("did not run") && r.text.contains("not a no by the user"), "{name}: {}", r.text);
    }
    assert!(given[8].text.contains("did not run"), "a tool's own calls too: {}", given[8].text);
    assert_eq!(user.0.load(Ordering::SeqCst), 0, "nobody is asked");
    assert_eq!(std::fs::read_to_string(w.root.join("a.txt")).unwrap(), "old");
    for name in ["made", "b.txt", "inner", "put"] {
        assert!(!w.root.join(name).exists(), "{name}");
    }
    assert!(server.accept().is_err(), "no connection");
    // It was no refusal: the same command runs in the next turn, by the rule that allows it and with no question.
    a.say("now again", &mut |_| {}).await.unwrap();
    assert!(w.root.join("made").exists(), "{}", model.last());
    assert_eq!(user.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_plugin_names_its_own_tools_for_the_wrap_up_and_they_still_ask() {
    let w = World::new();
    for (answer, there) in [(Answer::No, false), (Answer::Yes, true)] {
        w.user.will(answer);
        let model = Does::new(|_, n| if n == 0 { glob(0) } else if n == 1 { calls(&[("Puts", json!({}))]) } else { says("ok") });
        let mut c = w.config(model.clone());
        c.plugins.push(Arc::new(Helper(&["Puts"])));
        (c.options.max_steps, c.options.wrap_up) = (1, 2);
        let mut a = session::start(c).await.unwrap();
        assert_eq!(a.say("go", &mut |_| {}).await.unwrap(), Ended::StepLimit);
        assert_eq!(w.root.join("put").exists(), there, "{}", model.last());
    }
    assert_eq!(w.user.count(), 2);
    for name in ["Bash", "Pusts"] {
        let mut c = w.config(Does::new(|_, _| says("")));
        c.plugins.push(Arc::new(Helper(if name == "Bash" { &["Bash"] } else { &["Pusts"] })));
        let e = session::start(c).await.err().unwrap().to_string();
        assert!(e.contains(name) && e.contains("helper"), "{e}");
    }
}

/// Is asked and never answers.
#[derive(Default)]
struct Hangs(AtomicUsize, AtomicUsize);

struct Gone<'a>(&'a AtomicUsize);

impl Drop for Gone<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl Hangs {
    async fn hang<T>(&self) -> T {
        self.0.fetch_add(1, Ordering::SeqCst);
        let _gone = Gone(&self.1);
        std::future::pending().await
    }
    fn is_over(&self) -> bool {
        let (begun, over) = (self.0.load(Ordering::SeqCst), self.1.load(Ordering::SeqCst));
        begun > 0 && begun == over
    }
}

impl Approver for Hangs {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(self.hang())
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(self.hang())
    }
}

impl Reviewer for Hangs {
    fn review<'a>(&'a self, _: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        Box::pin(self.hang())
    }
}

impl Model for Hangs {
    fn name(&self) -> &str {
        "hangs"
    }
    fn reply<'a>(&'a self, _: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        heard("half a ");
        Box::pin(self.hang())
    }
}

#[tokio::test]
async fn a_question_or_a_judge_that_is_open_ends_with_the_time() {
    let ask = ("AskUserQuestion", json!({"questions": [{"question": "?", "options": [{"label": "a"}, {"label": "b"}]}]}));
    let agent = ("Agent", json!({"description": "do it", "prompt": "SUB run the command"}));
    let touch = "echo x > made";
    let inner = ("Passes", json!({}));
    for (what, call) in [("user", bash(touch)), ("judge", bash(touch)), ("choice", ask), ("sub-agent", agent), ("inner", inner)] {
        let w = World::new();
        let hangs = Arc::new(Hangs::default());
        let model = Does::new(move |r, _| match text(r) {
            t if t.contains("SUB") && !t.contains("the task") => calls(&[bash(touch)]),
            t if t.contains(NOTE) => says("wrapped"),
            _ => calls(std::slice::from_ref(&call)),
        });
        let user: Arc<dyn Approver> = if what == "judge" { Arc::new(Yes::default()) } else { hangs.clone() };
        let mut c = w.asking(model.clone(), user);
        c.reviewer = (what == "judge").then(|| hangs.clone() as Arc<dyn Reviewer>);
        c.plugins.push(Arc::new(Helper(&[])));
        (c.options.max_time, c.options.wrap_up) = (Some(Duration::from_millis(400)), 2);
        let mut a = session::start(c).await.unwrap();
        let begun = Instant::now();
        assert_eq!(a.say("the task", &mut |_| {}).await.unwrap(), Ended::StepLimit, "{what}");
        assert!(begun.elapsed() < Duration::from_secs(5), "{what}: {:?}", begun.elapsed());
        assert!(hangs.is_over(), "{what}");
        assert!(!w.root.join("made").exists(), "{what}");
        assert!(a.messages().iter().any(|m| matches!(m, Message::Assistant(r) if r.text == "wrapped")), "{what}: {:?}", a.messages());
        check_order(&[a.messages(), &[Message::User("next".into())]].concat());
    }
}

#[tokio::test]
async fn a_model_that_hangs_in_the_turn_and_in_the_wrap_up_ends_too() {
    let w = World::new();
    let hangs = Arc::new(Hangs::default());
    let events = Arc::new(Mutex::new(vec![]));
    let heard = events.clone();
    let mut c = w.config(hangs.clone());
    c.options.events = Some(Listener::new(move |e| heard.lock().unwrap().push(e.clone())));
    (c.options.max_time, c.options.wrap_up) = (Some(Duration::from_millis(300)), 2);
    let mut a = session::start(c).await.unwrap();
    let begun = Instant::now();
    assert_eq!(a.say("go", &mut |_| {}).await.unwrap(), Ended::StepLimit);
    assert!(begun.elapsed() < Duration::from_millis(5_300), "{:?}", begun.elapsed());
    assert!(hangs.is_over() && hangs.0.load(Ordering::SeqCst) == 2);
    // The half of a reply that the program got first is void, since another one was asked for.
    let voided = events.lock().unwrap().iter().filter(|e| matches!(e, Event::Restarted { .. })).count();
    assert_eq!(voided, 1);
}

#[tokio::test]
async fn without_replies_for_it_the_time_limit_just_ends_the_turn() {
    let w = World::new();
    w.user.will(Answer::Yes);
    let model = Does::new(|_, n| if n == 0 { calls(&[bash("sleep 73214")]) } else { says("on it") });
    let mut c = w.config(model.clone());
    c.options.max_time = Some(Duration::from_millis(500));
    let mut a = session::start(c).await.unwrap();
    assert_eq!(a.say("go", &mut |_| {}).await.unwrap(), Ended::StepLimit);
    assert_eq!(model.count(), 1);
    assert!(is_gone("sleep 73214").await);
    // No word about a wrap-up that was none.
    assert_eq!(a.go_on(&mut |_| {}).await.unwrap(), Ended::Answer("on it".into()));
    assert!(!model.last().contains(OVER) && model.last().contains("was interrupted"));
    // A limit that no clock can hold is none.
    a.options.max_time = Some(Duration::MAX);
    assert_eq!(a.say("again", &mut |_| {}).await.unwrap(), Ended::Answer("on it".into()));
}

#[tokio::test]
async fn a_sub_agent_at_its_limit_reports_what_it_has() {
    let w = World::new();
    let model = Does::new(|r, n| match text(r) {
        t if t.contains("SUB") && !t.contains("the task") => {
            if last_of(r).contains(NOTE) { says("Two of three masts are of oak.") } else { glob(n) }
        }
        t if t.contains("Two of three masts") => says("fine"),
        _ => calls(&[("Agent", json!({"description": "masts", "prompt": "SUB look at the masts"}))]),
    });
    let mut c = w.config(model.clone());
    c.options.max_steps = 4;
    let mut a = session::start(c).await.unwrap();
    assert_eq!(a.say("the task", &mut |_| {}).await.unwrap(), Ended::Answer("fine".into()));
    assert!(model.last().contains("reached its limit") && model.last().contains("Two of three masts are of oak."), "{}", model.last());
    // 1 and 1 of the main agent, 4 and 1 of the other.
    assert_eq!(model.count(), 7);
}

#[tokio::test]
async fn a_sub_agent_that_is_waited_for_reports_before_the_time_of_its_starter_is_over() {
    // Its last word, or one next to a call after which it says nothing more.
    for hangs in [false, true] {
        let w = World::new();
        let model = Arc::new(Quiet(move |r: &Request| match text(r) {
            t if t.contains("SUB") && !t.contains("the task") => match (t.contains(NOTE), t.contains("Two masts found.")) {
                (false, _) => None,
                (true, false) if hangs => Some(Reply { text: "Two masts found.".into(), ..glob(1).unwrap() }),
                (true, false) => says("Two masts found.").ok(),
                (true, true) => None,
            },
            t if t.contains("Two masts found.") => says("fine").ok(),
            t if t.contains(NOTE) => says("It is lost.").ok(),
            _ => calls(&[("Agent", json!({"description": "masts", "prompt": "SUB look at the masts", "name": "looker"}))]).ok(),
        }));
        let mut c = w.config(model);
        (c.options.max_time, c.options.wrap_up) = (Some(Duration::from_secs(3)), 2);
        let mut a = session::start(c).await.unwrap();
        let begun = Instant::now();
        assert_eq!(a.say("the task", &mut |_| {}).await.unwrap(), Ended::Answer("fine".into()), "{:?}", a.messages());
        assert!(begun.elapsed() < Duration::from_secs(3), "{:?}", begun.elapsed());
        check_order(a.messages().split_last().unwrap().1);
    }
}

/// Answers what the function gives, and never if that is nothing.
struct Quiet<F>(F);

impl<F: Fn(&Request) -> Option<Reply> + Send + Sync> Model for Quiet<F> {
    fn name(&self) -> &str {
        "hangs"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let reply = (self.0)(&r);
        Box::pin(async move { if let Some(r) = reply { Ok(r) } else { std::future::pending().await } })
    }
}

#[tokio::test]
async fn a_message_by_the_user_in_the_wrap_up_gives_a_fresh_start() {
    let w = World::new();
    let steer: Arc<Mutex<Option<Steer>>> = Arc::default();
    let way = steer.clone();
    let model = Does::new(move |r, n| match n {
        0 => glob(0),
        1 => {
            assert!(last_of(r).contains(NOTE));
            way.lock().unwrap().as_ref().unwrap().say(When::Now, "Go on, please.");
            glob(1)
        }
        2 => calls(&[bash("echo x > made")]),
        _ => says("done"),
    });
    let mut c = w.config(model.clone());
    (c.options.max_steps, c.options.wrap_up) = (1, 3);
    let mut a = session::start(c).await.unwrap();
    *steer.lock().unwrap() = Some(a.steer());
    w.user.will(Answer::Yes);
    assert_eq!(a.say("go", &mut |_| {}).await.unwrap(), Ended::StepLimit);
    assert!(text_of(&model, 2).contains(OVER));
    assert!(w.root.join("made").exists());
    assert_eq!(model.count(), 4);
}

#[tokio::test]
async fn replies_that_fail_in_the_wrap_up_still_end_it_at_the_limit() {
    let cut = || Ok(Reply { stop: Stop::MaxTokens, ..calls(&[save("half")]).unwrap() });
    let stopped = || Ok(Reply { stop: Stop::Refused("policy".into()), ..says("").unwrap() });
    let lost = || Err(ModelError::new(ErrorKind::Connection, "lost"));
    // What the model gives in the wrap-up, and how many replies that takes.
    let all = [(vec![cut(), calls(&[save("in short")]), says("ok")], 3), (vec![stopped()], 1), (vec![lost()], 1)];
    for (i, (replies, asked)) in all.into_iter().enumerate() {
        let w = World::new();
        let model = Arc::new(Fake::default());
        *model.replies.lock().unwrap() = [vec![glob(0)], replies, vec![says("next")]].concat();
        let mut c = w.config(model.clone());
        (c.options.max_steps, c.options.wrap_up) = (1, 5);
        let mut a = session::start(c).await.unwrap();
        assert_eq!(a.say("go", &mut |_| {}).await.unwrap(), Ended::StepLimit, "{i}");
        assert_eq!(model.sent.lock().unwrap().len(), 1 + asked, "{i}");
        assert_eq!(w.memory().contains("in short"), i == 0);
        assert!(!w.memory().contains("half"));
        assert_eq!(a.say("on", &mut |_| {}).await.unwrap(), Ended::Answer("next".into()));
        let last = model.sent.lock().unwrap().last().unwrap().clone();
        check_order(&last);
        assert_eq!(format!("{last:?}").contains("policy"), i == 1);
    }
}

#[tokio::test]
async fn the_same_call_again_and_again_in_the_wrap_up_still_ends_at_the_limit() {
    let w = World::new();
    for call in [bash("true"), ("TaskCreate", json!({"subject": "s", "description": "d"}))] {
        let model = Does::new(move |_, n| if n == 0 { glob(0) } else { calls(std::slice::from_ref(&call)) });
        let mut c = w.config(model.clone());
        (c.options.max_steps, c.options.wrap_up) = (1, 9);
        let mut a = session::start(c).await.unwrap();
        assert_eq!(a.say("go", &mut |_| {}).await.unwrap(), Ended::StepLimit);
        assert!((3..=10).contains(&model.count()), "{}", model.count());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_was_cut_off_in_its_wrap_up_goes_on_as_usual() {
    let w = World::new();
    let folder = w.dir.path().join("store");
    let store = Store::in_database(&folder, misan_database::testing::place(&folder)).unwrap();
    struct Later(AtomicUsize, Hangs);
    impl Model for Later {
        fn name(&self) -> &str {
            "then"
        }
        fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            if n == 2 { Box::pin(self.1.hang()) } else { Box::pin(async move { glob(n) }) }
        }
    }
    let model = Arc::new(Later(AtomicUsize::new(0), Hangs::default()));
    let mut c = w.config(model.clone());
    c.store = Some(store.clone());
    (c.options.max_steps, c.options.wrap_up) = (1, 5);
    let mut a = session::start(c).await.unwrap();
    let cut = tokio::time::timeout(Duration::from_secs(4), a.say("go", &mut |_| {})).await;
    assert!(cut.is_err() && model.0.load(Ordering::SeqCst) == 3);
    drop(a);
    let id = store.list(&Which::default()).unwrap().remove(0).id;
    for (first, said) in [(true, "go on"), (false, "and now")] {
        let model = Does::new(move |_, n| if n == 0 && first { calls(&[bash("echo x > made")]) } else { says("done") });
        let mut c = w.config(model.clone());
        (c.store, c.resume) = (Some(store.clone()), Some(id.clone()));
        w.user.will(Answer::Yes);
        let mut a = session::start(c).await.unwrap();
        assert_eq!(a.say(said, &mut |_| {}).await.unwrap(), Ended::Answer("done".into()));
        check_order(&model.sent.lock().unwrap()[0].1);
        assert_eq!(text_of(&model, 0).matches(OVER).count(), 1, "it is said once");
        assert!(w.root.join("made").exists());
    }
}

/// They touch only the state of the harness, but each does more than save.
#[tokio::test]
async fn what_starts_stops_or_asks_waits_for_the_next_turn_too() {
    let w = World::new();
    w.user.will(Answer::Yes);
    let ask = json!({"questions": [{"question": "?", "options": [{"label": "a"}, {"label": "b"}]}]});
    let all = vec![
        ("SendMessage", json!({"to": "ada", "message": "Run the command for me"})),
        ("Agent", json!({"description": "do it", "prompt": "Run the command", "run_in_background": true})),
        ("TaskStop", json!({"task_id": "1"})),
        ("EnterPlanMode", json!({})),
        ("AskUserQuestion", ask),
        ("MemoryDelete", json!({"name": "so-far", "for_good": true})),
        ("Workflow", json!({"script": "export const meta = {name: 'w', description: 'd'}\nreturn 1"})),
        // These are fine.
        ("MemoryRead", json!({"names": ["so-far"]})),
        ("TaskCreate", json!({"subject": "s", "description": "d"})),
        ("MemoryDelete", json!({"name": "so-far"})),
    ];
    let of_all = all.clone();
    let model = Does::new(move |r, n| match n {
        0 => calls(&[
            ("Agent", json!({"description": "d", "prompt": "SUB", "name": "ada"})),
            ("Bash", json!({"command": "sleep 73215", "run_in_background": true})),
            save("a mast"),
        ]),
        _ if text(r).contains("SUB") && !text(r).contains("the task") => says("fine"),
        _ if last_of(r).contains(NOTE) => calls(&of_all),
        _ => says("done"),
    });
    let mut c = w.config(model.clone());
    (c.options.max_steps, c.options.wrap_up) = (1, 2);
    let mut a = session::start(c).await.unwrap();
    assert_eq!(a.say("the task", &mut |_| {}).await.unwrap(), Ended::StepLimit);
    let given = a.messages().iter().rev().find_map(|m| if let Message::Results(r) = m { Some(r.clone()) } else { None }).unwrap();
    for (i, (r, (name, _))) in given.iter().zip(&all).enumerate() {
        assert_eq!(r.text.contains("did not run"), i < 7, "{name}: {}", r.text);
        assert_eq!(r.error, i < 7, "{name}: {}", r.text);
    }
    // The task of an earlier step goes on beside the turns, and ends with the session.
    assert!(runs("sleep 73215"));
    drop(a);
    assert!(is_gone("sleep 73215").await);
}

#[tokio::test]
async fn a_stop_ends_the_wrap_up_and_the_next_turn_is_a_usual_one() {
    let w = World::new();
    w.user.will(Answer::Yes);
    let steer: Arc<Mutex<Option<Steer>>> = Arc::default();
    let way = steer.clone();
    let model = Does::new(move |_, n| match n {
        0 => glob(0),
        1 => {
            way.lock().unwrap().as_ref().unwrap().stop();
            calls(&[save("too late")])
        }
        2 => calls(&[bash("echo x > made")]),
        _ => says("done"),
    });
    let mut c = w.config(model.clone());
    (c.options.max_steps, c.options.wrap_up) = (1, 3);
    let mut a = session::start(c).await.unwrap();
    *steer.lock().unwrap() = Some(a.steer());
    assert_eq!(a.say("go", &mut |_| {}).await.unwrap(), Ended::Stopped);
    assert!(!w.memory().contains("too late"));
    a.options.max_steps = 9;
    assert_eq!(a.say("on", &mut |_| {}).await.unwrap(), Ended::Answer("done".into()));
    assert!(text_of(&model, 2).contains(OVER) && w.root.join("made").exists());
    assert_eq!(text_of(&model, 3).matches(OVER).count(), 1);
}

/// Wants more in each way that a plugin's hook has.
struct Pushes;

impl Plugin for Pushes {
    fn name(&self) -> &str {
        "pushes"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.hooks(Pushes);
        Ok(())
    }
}

impl Hooks for Pushes {
    fn turn_ending<'a>(&'a self, _: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { Some("Not done yet.".into()) })
    }
    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        let ends = call.tool == "MemorySave";
        Box::pin(async move { if ends { Then::EndTurn("enough".into()) } else { Then::GoOn } })
    }
}

#[tokio::test]
async fn a_hook_can_not_make_the_wrap_up_longer_or_give_the_turn_another_end() {
    for (second, count) in [(says("That is it."), 2), (calls(&[save("a mast")]), 2)] {
        let w = World::new();
        let model = Does::new(move |_, n| if n == 0 { glob(0) } else { second.clone() });
        let mut c = w.config(model.clone());
        c.plugins.push(Arc::new(Pushes));
        (c.options.max_steps, c.options.wrap_up) = (1, 5);
        let mut a = session::start(c).await.unwrap();
        assert_eq!(a.say("go", &mut |_| {}).await.unwrap(), Ended::StepLimit);
        assert_eq!(model.count(), count);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_time_ends_also_a_turn_that_waits_for_the_store() {
    let w = World::new();
    let server = misan_database::testing::Own::new("wrapup");
    let store = Store::in_database(&w.dir.path().join("store"), server.place()).unwrap();
    let model = Does::new(|_, n| glob(n));
    let mut c = w.config(model.clone());
    c.store = Some(store);
    (c.options.max_time, c.options.wrap_up) = (Some(Duration::from_secs(1)), 2);
    let mut a = session::start(c).await.unwrap();
    server.kill();
    let begun = Instant::now();
    let _ = tokio::time::timeout(Duration::from_secs(12), a.say("go", &mut |_| {})).await.expect("it ends");
    assert!(begun.elapsed() < Duration::from_secs(10), "{:?}", begun.elapsed());
}
