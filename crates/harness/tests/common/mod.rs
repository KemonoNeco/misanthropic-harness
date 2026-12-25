#![allow(dead_code)]
use futures::future::BoxFuture;
use misan_harness::guard::*;
use misan_harness::model::*;
use misan_harness::settings::Settings;
use misan_harness::tools::{self, Output, Tool};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Answers questions from a prepared list, and says no once the list is empty.
#[derive(Default)]
pub struct Script {
    pub answers: Mutex<VecDeque<Answer>>,
    pub asked: Mutex<Vec<Question>>,
    /// What the user picks when asked to choose.
    pub chosen: Mutex<VecDeque<Vec<String>>>,
}

impl Script {
    pub fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
    pub fn will(&self, a: Answer) {
        self.answers.lock().unwrap().push_back(a);
    }
}

impl Approver for Script {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.asked.lock().unwrap().push(q.clone());
        let a = self.answers.lock().unwrap().pop_front().unwrap_or(Answer::No);
        Box::pin(async move { a })
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        let a = self.chosen.lock().unwrap().pop_front();
        Box::pin(async move { a })
    }
}

pub struct Rig {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub user: Arc<Script>,
    pub guard: Guard,
    n: u64,
}

impl Rig {
    pub fn new() -> Rig {
        Rig::with(|s| s)
    }
    pub fn with(f: impl FnOnce(Settings) -> Settings) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let user = Arc::new(Script::default());
        let mut guard = Guard::new(f(Settings::new(&root).unwrap()), user.clone());
        guard.new_turn("do the work");
        Rig { _dir: dir, root, user, guard, n: 0 }
    }
    pub fn put(&self, name: &str, text: &str) -> String {
        let p = self.root.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p.to_str().unwrap().to_string()
    }
    pub fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.join(name)).unwrap()
    }
    pub fn path(&self, name: &str) -> String {
        self.root.join(name).to_str().unwrap().to_string()
    }
    pub async fn call(&mut self, name: &str, input: Value) -> Result<Output, Refused> {
        let tool: Arc<dyn Tool> =
            tools::base().into_iter().find(|t| t.spec().name == name).expect("no such tool");
        self.n += 1;
        let call = ToolCall { id: format!("c{}", self.n), name: name.into(), input };
        let done = self.guard.clear(tool, &call, self.n).await?.run().await;
        Ok(self.guard.finished(done))
    }
    pub async fn read(&mut self, name: &str) -> Output {
        let p = self.path(name);
        self.call("Read", json!({ "file_path": p })).await.unwrap()
    }
}

pub fn outside(root: &Path, name: &str) -> String {
    root.parent().unwrap().join(name).to_str().unwrap().to_string()
}

/// For tests of what comes after an error.
pub fn no_retries() -> misan_harness::agent::Options {
    misan_harness::agent::Options { retries: misan_harness::retry::Retries::none(), ..Default::default() }
}

/// A model that gives prepared replies and remembers what it was sent.
#[derive(Default)]
pub struct Fake {
    pub replies: Mutex<Vec<Result<Reply, ModelError>>>,
    pub sent: Mutex<Vec<Vec<Message>>>,
    /// The names of the tools in each request.
    pub offered: Mutex<Vec<Vec<String>>>,
}

impl Model for Fake {
    fn name(&self) -> &str {
        "fake"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.sent.lock().unwrap().push(r.messages.to_vec());
        self.offered.lock().unwrap().push(r.tools.iter().map(|t| t.name.clone()).collect());
        let next = self.replies.lock().unwrap().remove(0);
        if let Ok(r) = &next {
            heard(&r.text);
        }
        Box::pin(async move { next })
    }
}

pub fn says(text: &str) -> Result<Reply, ModelError> {
    Ok(Reply { text: text.into(), ..Reply::default() })
}

pub fn calls(list: &[(&str, Value)]) -> Result<Reply, ModelError> {
    let calls = list
        .iter()
        .enumerate()
        .map(|(i, (n, v))| ToolCall { id: format!("id{i}"), name: n.to_string(), input: v.clone() })
        .collect();
    Ok(Reply { calls, stop: Stop::Tools, ..Reply::default() })
}

/// Makes a link to a folder, as any user can on Windows.
pub fn link(from: &Path, to: &Path) {
    #[cfg(windows)]
    let ok = {
        let mut c = std::process::Command::new("cmd");
        // It takes slashes for options.
        c.args(["/C", "mklink", "/J"]).args([from, to].map(|p| p.components().collect::<PathBuf>()));
        c.output().unwrap().status.success()
    };
    #[cfg(unix)]
    let ok = std::os::unix::fs::symlink(to, from).is_ok();
    assert!(ok);
}

/// The path of an example, built first: `cargo test --test x` builds none, and an old one would say nothing about the
/// code as it is now.
pub fn example(name: &'static str) -> String {
    static BUILT: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).parent().unwrap();
    let mut built = BUILT.lock().unwrap();
    if !built.contains(&name) {
        let mut build = std::process::Command::new(env!("CARGO"));
        build.args(["build", "-q", "-p", "misan-harness", "--example", name, "--target-dir"]).arg(target);
        if cfg!(feature = "claude") {
            build.args(["--features", "claude"]);
        }
        assert!(build.status().unwrap().success());
        built.push(name);
    }
    target.join(format!("debug/examples/{name}{}", std::env::consts::EXE_SUFFIX)).to_str().unwrap().into()
}

type Reacts = dyn Fn(&Request, usize) -> Result<Reply, ModelError> + Send + Sync;

/// A model that reacts to each request, which it gets together with the number of requests before it.
pub struct Does {
    pub react: Box<Reacts>,
    /// The system prompt and the messages of each request.
    pub sent: Mutex<Vec<(String, Vec<Message>)>>,
    pub window: Option<u64>,
}

impl Does {
    pub fn new(react: impl Fn(&Request, usize) -> Result<Reply, ModelError> + Send + Sync + 'static) -> Arc<Does> {
        Arc::new(Does { react: Box::new(react), sent: Mutex::default(), window: None })
    }
    pub fn count(&self) -> usize {
        self.sent.lock().unwrap().len()
    }
    /// Everything in the last request, as text.
    pub fn last(&self) -> String {
        format!("{:?}", self.sent.lock().unwrap().last().unwrap().1)
    }
}

impl Model for Does {
    fn name(&self) -> &str {
        "does"
    }
    fn window(&self) -> Option<u64> {
        self.window
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let n = {
            let mut sent = self.sent.lock().unwrap();
            sent.push((r.system.into(), r.messages.to_vec()));
            sent.len() - 1
        };
        let next = (self.react)(&r, n);
        if let Ok(r) = &next {
            heard(&r.text);
        }
        Box::pin(async move { next })
    }
}

/// The last user message or result in a request.
pub fn last_of(r: &Request) -> String {
    match r.messages.last() {
        Some(Message::User(t) | Message::Note(t)) => t.clone(),
        Some(Message::Results(all)) => all.iter().map(|r| r.text.as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// Fails unless a service would take this conversation: each call has its result right after it, and no result is alone.
pub fn check_order(messages: &[Message]) {
    let mut open: Option<Vec<&str>> = None;
    for m in messages {
        match (m, open.take()) {
            (Message::Results(all), Some(ids)) => assert_eq!(all.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ids),
            (Message::Results(_), None) => panic!("a result without a call: {messages:?}"),
            (_, Some(_)) => panic!("a call without a result: {messages:?}"),
            (Message::Assistant(r), None) if !r.calls.is_empty() => open = Some(r.calls.iter().map(|c| c.id.as_str()).collect()),
            _ => {}
        }
    }
    assert!(open.is_none() && !matches!(messages.last(), Some(Message::Assistant(_)) | None), "{messages:?}");
}

/// Asks once, and gives the question. The command itself must be harmless.
pub async fn question(r: &mut Rig, tool: &str, c: &str) -> String {
    let before = r.user.count();
    let e = r.call(tool, json!({ "command": c })).await.unwrap_err();
    assert_eq!((e.kind, r.user.count()), ("declined", before + 1), "{c}: {}", e.message);
    last_question(r)
}

/// A command of 100 KB that names many files, some of which are there.
pub fn long_command() -> String {
    let lines: String = (0..4000).map(|i| format!("some/dir/word{i} src/w{i}.txt d{i}/a\n")).collect();
    format!("cat > a.txt <<'E'\n{lines}E")
}

pub fn last_question(r: &Rig) -> String {
    r.user.asked.lock().unwrap().last().unwrap().to_string()
}

pub fn kind(r: Result<Output, Refused>) -> &'static str {
    r.map_or_else(|e| e.kind, |_| "ran")
}
