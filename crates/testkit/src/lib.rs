//! For the tests of plugins: runs a plugin in a real session, in a project folder of its own, with a model and a user
//! that follow a script. Only the model and the user are made up. The guard and the rule check are the real ones.
//!
//! ```no_run
//! # use misan_testkit::{calls, Kit}; use serde_json::json; use std::sync::Arc;
//! # async fn test(my_plugin: fn() -> Arc<dyn misan_harness::plugin::Plugin>) {
//! let kit = Kit::new(my_plugin);
//! kit.file("a.txt", "one\n");
//! // What every tool should pass that acts on something.
//! kit.asks_and_respects_no("MyTool", json!({"file_path": "a.txt"})).await;
//! // Anything else.
//! let run = kit.run([calls(&[("MyTool", json!({"file_path": "a.txt"}))])], []).await;
//! assert!(run.results[0].error);
//! # }
//! ```

pub mod stand_in;

use futures::future::BoxFuture;
use misan_database::testing;
use misan_harness::agent::Ended;
use misan_harness::guard::{Answer, Approver, Choice, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, Stop, ToolCall, ToolResult};
use misan_harness::plugin::Plugin;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::Store;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const TASK: &str = "Do the work.";

/// The store of this folder, on the server of the tests. Whoever opens the same folder again gets the same store, also in another
/// program.
pub fn store(folder: &Path) -> Store {
    Store::in_database(folder, testing::place(folder)).expect("the store of a test")
}

/// An address that counts as another computer and still leads to this one: its own in its network, or without a network the
/// one that means all of them.
pub fn elsewhere() -> std::net::IpAddr {
    let me = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    // Sends nothing.
    let ip = me.connect("192.0.2.1:9").and_then(|()| me.local_addr()).map(|a| a.ip()).ok();
    ip.filter(|ip| !ip.is_loopback()).unwrap_or(std::net::Ipv4Addr::UNSPECIFIED.into())
}

/// A new home for a program that a test starts, with a server of its own as the user has it. The program files are there already,
/// so nothing is fetched. This holds for sessions in `sessions`, whose server lies in `sessions-database`.
pub fn home() -> tempfile::TempDir {
    let _server = testing::server();
    let mut new = tempfile::Builder::new();
    // Not in the folder of the build: that mostly lies in the repository, and then all in it counts as the project of an agent.
    // As root, the server runs as another user, who has to be able to enter this.
    #[cfg(unix)]
    new.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o711));
    let home = new.prefix("home-").tempdir().expect("a home");
    testing::bring_programs(&home.path().join("sessions-database")).expect("the program files");
    home
}

/// The tools as a model gets them, without the name of the folder that each session has for its scripts on Windows.
pub fn of_any_session(tools: &Value) -> Value {
    let text = tools.to_string();
    let mut parts = text.split("fence/drafts/");
    let first = parts.next().unwrap_or_default().to_string();
    let rest = parts.map(|p| format!("fence/drafts/{}", p.trim_start_matches(|c: char| c.is_ascii_hexdigit() || c == '-')));
    serde_json::from_str(&(first + &rest.collect::<String>())).expect("tools")
}

/// A reply that calls these tools.
pub fn calls(list: &[(&str, Value)]) -> Reply {
    let call = |(i, (name, input)): (usize, &(&str, Value))| ToolCall {
        id: format!("call-{i}"),
        name: name.to_string(),
        input: input.clone(),
    };
    Reply { calls: list.iter().enumerate().map(call).collect(), stop: Stop::Tools, ..Reply::default() }
}

/// A reply that answers and so ends the turn.
pub fn says(text: &str) -> Reply {
    Reply { text: text.into(), ..Reply::default() }
}

/// What happened in a session.
pub struct Run {
    /// The results of the main agent's calls, in order.
    pub results: Vec<ToolResult>,
    /// The notices that the main agent got.
    pub notes: Vec<String>,
    /// What the user was asked.
    pub asked: Vec<Question>,
    pub ended: Ended,
    /// The system prompt, and the names of the tools in the main agent's last request.
    pub system: String,
    pub tools: Vec<String>,
}

type Make = dyn Fn() -> Arc<dyn Plugin>;

/// Runs sessions with one plugin. Each gets a new one from `make`, but all share the project folder.
pub struct Kit {
    dir: tempfile::TempDir,
    make: Box<Make>,
    change: Box<dyn Fn(Config) -> Config>,
}

impl Kit {
    pub fn new(make: impl Fn() -> Arc<dyn Plugin> + 'static) -> Kit {
        Kit::with(make, |c| c)
    }

    /// Changes the configuration of each session, for example its settings.
    pub fn with(make: impl Fn() -> Arc<dyn Plugin> + 'static, change: impl Fn(Config) -> Config + 'static) -> Kit {
        let dir = tempfile::tempdir().expect("a temporary folder");
        std::fs::create_dir(dir.path().join("project")).expect("a project folder");
        Kit { dir, make: Box::new(make), change: Box::new(change) }
    }

    pub fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    /// Writes a file in the project.
    pub fn file(&self, name: &str, text: &str) {
        let path = self.project().join(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("the folder of the file");
        std::fs::write(path, text).expect("the file");
    }

    /// Lets the model give these replies, and then answer "done" to everything. The user gives these answers, and then
    /// says no to everything. Sub-agents take their replies from the same list.
    pub async fn run(&self, replies: impl IntoIterator<Item = Reply>, answers: impl IntoIterator<Item = Answer>) -> Run {
        self.run_with(replies, answers, |c| c).await
    }

    async fn run_with(
        &self,
        replies: impl IntoIterator<Item = Reply>,
        answers: impl IntoIterator<Item = Answer>,
        change: impl FnOnce(Config) -> Config,
    ) -> Run {
        let model = Arc::new(Scripted { replies: Mutex::new(replies.into_iter().collect()), ..Scripted::default() });
        let user = Arc::new(User { answers: Mutex::new(answers.into_iter().collect()), asked: Mutex::default() });
        let settings = Settings::new(&self.project()).expect("the project folder");
        let mut config = Config::new(model.clone(), settings, user.clone());
        config.skills.clear();
        config.plugins.push((self.make)());
        let mut agent = session::start(change((self.change)(config))).await.expect("the session did not start");
        let ended = agent.say(TASK, &mut |_| {}).await.expect("the turn failed");
        if let Ended::EndedBy { .. } | Ended::StepLimit = ended {
            // The last results wait for the next request. A reply that was stopped wakes no hooks.
            *model.closed.lock().unwrap() = true;
            agent.go_on(&mut |_| {}).await.expect("the turn failed");
        }
        let last = model.last.lock().unwrap().take().expect("the model was not asked");
        let (mut results, mut notes) = (vec![], vec![]);
        for m in last.messages {
            match m {
                Message::Results(r) => results.extend(r),
                Message::Note(t) => notes.push(t),
                _ => {}
            }
        }
        let asked = std::mem::take(&mut *user.asked.lock().unwrap());
        Run { results, notes, asked, ended, system: last.system, tools: last.tools }
    }

    /// Checks that the user is asked about this call, once and with its exact arguments, that nothing in the project
    /// changes after a no, and that the call is then not asked about again. A deny rule for the tool must hold as well.
    ///
    /// This sees only what happens in the project folder. If the tool acts somewhere else, check there too.
    ///
    /// # Panics
    /// If one of these does not hold.
    pub async fn asks_and_respects_no(&self, tool: &str, input: Value) {
        // A tool that is held back has to be loaded first.
        let held = !self.run([], []).await.tools.iter().any(|t| t == tool);
        let load = held.then(|| calls(&[("ToolSearch", serde_json::json!({"query": format!("select:{tool}")}))]));
        let call = calls(&[(tool, input.clone())]);
        let twice = || load.iter().chain([&call, &call]).cloned().collect::<Vec<_>>();
        let before = files(&self.project());
        let run = self.run(twice(), [Answer::No]).await;
        let asked: Vec<_> = run.asked.iter().map(|q| (q.tool.as_str(), &q.input)).collect();
        assert_eq!(asked, [(tool, &input)], "the user should be asked about {tool} exactly once");
        let refused = |run: &Run| run.results.iter().rev().take(2).filter(|r| r.error).count() == 2;
        assert!(refused(&run), "{tool} gave a result after a no: {:?}", run.results);
        assert!(files(&self.project()) == before, "{tool} changed the project after a no");

        let deny = |mut c: Config| {
            c.settings = c.settings.deny(tool).expect("a rule for the tool");
            c
        };
        let run = self.run_with(twice(), [Answer::Yes, Answer::Yes], deny).await;
        assert!(run.asked.is_empty() && refused(&run), "a deny rule did not stop {tool}: {:?}", run.results);
        assert!(files(&self.project()) == before, "{tool} changed the project against a deny rule");
    }
}

/// Every file and folder in a folder, with its content.
fn files(folder: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut left = vec![folder.to_path_buf()];
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(dir).expect("a folder") {
            let entry = entry.expect("an entry");
            let path = entry.path();
            if entry.file_type().expect("a type").is_dir() {
                left.push(path.clone());
                found.insert(path, None);
            } else {
                found.insert(path.clone(), Some(std::fs::read(path).unwrap_or_default()));
            }
        }
    }
    found
}

#[derive(Default)]
struct Scripted {
    replies: Mutex<VecDeque<Reply>>,
    /// The main agent's last request.
    last: Mutex<Option<Sent>>,
    /// Gives no more replies.
    closed: Mutex<bool>,
}

struct Sent {
    system: String,
    tools: Vec<String>,
    messages: Vec<Message>,
}

impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        if matches!(r.messages.first(), Some(Message::User(t)) if t == TASK) {
            let tools = r.tools.iter().map(|t| t.name.clone()).collect();
            *self.last.lock().unwrap() = Some(Sent { system: r.system.into(), tools, messages: r.messages.to_vec() });
        }
        let reply = if *self.closed.lock().unwrap() {
            Reply { stop: Stop::Refused("the test is over".into()), ..Reply::default() }
        } else {
            self.replies.lock().unwrap().pop_front().unwrap_or_else(|| says("done"))
        };
        heard(&reply.text);
        Box::pin(async move { Ok(reply) })
    }
}

struct User {
    answers: Mutex<VecDeque<Answer>>,
    asked: Mutex<Vec<Question>>,
}

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.asked.lock().unwrap().push(q.clone());
        let answer = self.answers.lock().unwrap().pop_front().unwrap_or(Answer::No);
        Box::pin(async move { answer })
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}

/// The files below a folder that have this text in them, also in their names.
pub fn holds(folder: &Path, text: &str) -> Vec<String> {
    let mut found = vec![];
    for path in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
        let is_named = path.to_string_lossy().contains(text);
        if path.is_dir() {
            found.extend(holds(&path, text));
        }
        // A socket or the like can't be read.
        let has_it = || path.is_file() && std::fs::read(&path).is_ok_and(|b| b.windows(text.len()).any(|w| w == text.as_bytes()));
        if is_named || has_it() {
            found.push(path.display().to_string());
        }
    }
    found
}

/// Runs a session in which one call each is decided by a person, a rule, a model and a time limit, and saves it here. For the tests of programs
/// that show who decided. The calls are `echo by-person`, the reading of `by-rule`, `echo by-model` and `echo by-time`.
pub async fn decided_by_all(store: &Store, project: &Path) {
    struct Judge;
    impl misan_harness::guard::Reviewer for Judge {
        fn review<'a>(&'a self, case: &'a misan_harness::guard::Case) -> BoxFuture<'a, Option<misan_harness::guard::Verdict>> {
            let is_its = case.input["command"] == "echo by-model";
            Box::pin(async move { is_its.then_some(misan_harness::guard::Verdict::Allow) })
        }
        fn model(&self) -> String {
            "judge-1".into()
        }
    }
    let bash = |c: &str| calls(&[("Bash", serde_json::json!({"command": c}))]);
    let read = calls(&[("Read", serde_json::json!({"file_path": project.join("by-rule")}))]);
    let model = Arc::new(Scripted::default());
    model.replies.lock().unwrap().extend([bash("echo by-person"), read, bash("echo by-model"), bash("echo by-time"), says("done")]);
    let user = Arc::new(User { answers: Mutex::new([Answer::Yes, Answer::Late].into()), asked: Mutex::default() });
    let settings = Settings::new(project).expect("the project").ask("Bash(echo by-person)").and_then(|s| s.ask("Bash(echo by-time)")).expect("the rules");
    let mut c = Config::new(model, settings, user);
    c.reviewer = Some(Arc::new(Judge));
    c.store = Some(store.clone());
    c.skills.clear();
    session::start(c).await.expect("a session").say(TASK, &mut |_| {}).await.expect("a turn");
}
