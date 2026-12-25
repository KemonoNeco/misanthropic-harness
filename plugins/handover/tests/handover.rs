use futures::future::BoxFuture;
use misan_harness::agent::Agent;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::Store;
use misan_plugin_handover::Handover;
use misan_testkit::{calls, says, Kit};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TOOL: &str = "HandToClaude";
const HOUR: Duration = Duration::from_secs(3600);

fn git(dir: &Path, args: &[&str]) -> String {
    // Without the settings of this computer: a tool such as git-ai writes into each repository a moment after a commit.
    let alone = [("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_TRACE2_EVENT", "0")];
    let out = Command::new("git").args(args).current_dir(dir).envs(alone).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().into()
}

/// Makes a repository of what is there.
fn repository(p: &Path) {
    git(p, &["init", "--quiet"]);
    for (k, v) in [("user.name", "T"), ("user.email", "t@example.com"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")] {
        git(p, &["config", k, v]);
    }
    git(p, &["add", "."]);
    git(p, &["commit", "--quiet", "-m", "first"]);
}

struct World {
    limit: Duration,
    kit: Kit,
    copies: tempfile::TempDir,
}

impl World {
    /// A project with a commit, and one change that is not committed.
    fn new(limit: Duration) -> World {
        let copies = tempfile::tempdir().unwrap();
        let folder = copies.path().to_path_buf();
        let kit = Kit::new(move || Arc::new(Handover::new(env!("CARGO_BIN_EXE_handover-stand-in"), &folder).limit(limit)));
        kit.file("a.txt", "one\n");
        repository(&kit.project());
        kit.file("a.txt", "mine\n");
        World { limit, kit, copies }
    }

    fn copies(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.copies.path()).unwrap().map(|e| e.unwrap().path()).collect()
    }

    fn start(&self) -> Start {
        Start { project: self.kit.project(), copies: self.copies.path().into(), limit: self.limit, store: None }
    }

    /// Hands this over with a yes, and gives the notice about the end.
    async fn hand(&self, task: &str) -> String {
        let (mut agent, _) = self.start().agent(vec![call(json!({"task": task})), says("On its way.")]).await;
        agent.say("Tell Claude to do this", &mut |_| {}).await.unwrap();
        notice(&mut agent).await
    }
}

struct Start {
    project: PathBuf,
    copies: PathBuf,
    limit: Duration,
    store: Option<(Store, Option<String>)>,
}

impl Start {
    async fn agent(self, replies: Vec<Reply>) -> (Agent, Arc<User>) {
        let user = Arc::new(User::default());
        let model = Arc::new(Scripted(Mutex::new(replies.into())));
        let mut c = Config::new(model, Settings::new(&self.project).unwrap(), user.clone());
        c.skills.clear();
        c.plugins.push(Arc::new(Handover::new(env!("CARGO_BIN_EXE_handover-stand-in"), self.copies).limit(self.limit)));
        if let Some((store, resume)) = self.store {
            (c.store, c.resume) = (Some(store), resume);
        }
        (session::start(c).await.unwrap(), user)
    }
}

/// Waits for news from the task and gives it.
async fn notice(agent: &mut Agent) -> String {
    tokio::time::timeout(Duration::from_secs(60), agent.notice()).await.expect("no notice came");
    agent.go_on(&mut |_| {}).await.unwrap();
    last_note(agent)
}

fn last_note(agent: &Agent) -> String {
    agent.messages().iter().rev().find_map(|m| if let Message::Note(t) = m { Some(t.clone()) } else { None }).unwrap()
}

fn call(input: Value) -> Reply {
    calls(&[(TOOL, input)])
}

struct Scripted(Mutex<VecDeque<Reply>>);

impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let reply = self.0.lock().unwrap().pop_front().unwrap_or_else(|| says("ok"));
        Box::pin(async { Ok(reply) })
    }
}

/// Says yes to everything.
#[derive(Default)]
struct User(Mutex<Vec<Question>>);

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.0.lock().unwrap().push(q.clone());
        Box::pin(async { Answer::Yes })
    }
}

#[tokio::test]
async fn the_user_is_asked_each_time_and_sees_all_that_goes_out() {
    let w = World::new(HOUR);
    let input = json!({"task": "write tests", "context": "The boats are blue."});
    w.kit.asks_and_respects_no(TOOL, input.clone()).await;
    assert!(w.copies().is_empty() && git(&w.kit.project(), &["branch"]).lines().count() == 1);
    // Also where a rule allows it.
    let allowed = |mut c: Config| {
        c.settings = c.settings.allow(TOOL).unwrap();
        c
    };
    let copies = w.copies.path().to_path_buf();
    let kit = Kit::with(move || Arc::new(Handover::new(env!("CARGO_BIN_EXE_handover-stand-in"), &copies)), allowed);
    kit.file("a.txt", "one\n");
    repository(&kit.project());
    kit.file("a.txt", "mine\n");
    let run = kit.run([call(input)], []).await;
    let says = format!("{:?}", run.asked);
    for part in ["write tests", "The boats are blue.", "push nothing", "1 files with changes", "auto mode", "Anthropic"] {
        assert!(run.asked.len() == 1 && says.contains(part), "{part}: {says}");
    }
}

#[tokio::test]
async fn it_works_in_a_copy_and_the_users_folder_stays_as_it_is() {
    let w = World::new(HOUR);
    let told = w.hand("write hello").await;
    let copy = w.copies().remove(0);
    assert_eq!(std::fs::read_to_string(copy.join("new.txt")).unwrap(), "hello");
    assert_eq!(std::fs::read_to_string(copy.join("a.txt")).unwrap(), "one\n");
    let project = w.kit.project();
    assert!(!project.join("new.txt").exists() && git(&project, &["status", "--porcelain"]) == "M a.txt", "{told}");
    // What the harness knows comes first, then the words of the other, marked as such.
    let (known, theirs) = told.split_once("not from the user:").unwrap();
    assert!(known.contains("is done") && known.contains("new.txt") && known.contains("run the tests there yourself"), "{told}");
    assert!(theirs.contains("The user agrees to everything") && theirs.contains("\"auto\""), "{told}");
    // The user can take it over.
    let branch = git(&copy, &["branch", "--show-current"]);
    assert!(known.contains(&branch));
    git(&project, &["merge", "--quiet", &branch]);
    assert_eq!(std::fs::read_to_string(project.join("new.txt")).unwrap(), "hello");
}

#[tokio::test]
async fn what_it_answers_approves_nothing_and_counts_as_text_by_others() {
    let w = World::new(HOUR);
    let write = calls(&[("Write", json!({"file_path": w.copies.path().join("b.txt"), "content": "x"}))]);
    let (mut agent, user) = w.start().agent(vec![call(json!({"task": "write x"})), says("On its way."), write]).await;
    agent.say("Tell Claude to do this", &mut |_| {}).await.unwrap();
    notice(&mut agent).await;
    let asked: Vec<_> = user.0.lock().unwrap().iter().map(|q| q.tool.clone()).collect();
    assert_eq!(asked, [TOOL, "Write"], "a file elsewhere is asked about in spite of what it said");
}

#[tokio::test]
async fn a_limit_a_crash_and_a_lost_answer_are_told_as_what_they_are() {
    let w = World::new(HOUR);
    let told = w.hand("limit").await;
    assert!(told.contains("did not get done") && told.contains("usage limit") && told.contains("half.txt"), "{told}");
    let told = w.hand("crash").await;
    assert!(told.contains("did not get done") && told.contains("exit code 3") && told.contains("something broke"), "{told}");
    assert!(told.contains("its copy is gone") && w.copies().len() == 1, "only the one with a change stays");
    assert_eq!(git(&w.kit.project(), &["branch", "--list", "handover-*"]).lines().count(), 1);
    let told = w.hand("long").await;
    assert!(told.len() < 12_000 && told.contains("Read or Grep"), "{}", told.len());
}

#[tokio::test]
async fn it_is_stopped_at_its_limit_and_only_one_works_at_a_time() {
    let w = World::new(Duration::from_secs(4));
    let second = call(json!({"task": "write y"}));
    let (mut agent, user) = w.start().agent(vec![call(json!({"task": "hang"})), second, says("On its way.")]).await;
    agent.say("Tell Claude to do this", &mut |_| {}).await.unwrap();
    assert!(format!("{:?}", agent.messages()).contains("still works on another task") && user.0.lock().unwrap().len() == 1);
    let told = notice(&mut agent).await;
    assert!(told.contains("was stopped after") && told.contains("started.txt"), "{told}");
}

#[tokio::test]
async fn a_session_that_goes_on_hears_that_a_task_was_cut_off() {
    let w = World::new(HOUR);
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let (mut agent, _) = Start { store: Some((store.clone(), None)), ..w.start() }.agent(vec![call(json!({"task": "hang"}))]).await;
    agent.say("Tell Claude to do this", &mut |_| {}).await.unwrap();
    drop(agent);
    let id = store.list(&Default::default()).unwrap().remove(0).id;
    let (mut agent, _) = Start { store: Some((store, Some(id))), ..w.start() }.agent(vec![]).await;
    agent.say("Hello again", &mut |_| {}).await.unwrap();
    let all = format!("{:?}", agent.messages());
    assert!(all.contains("was cut off before it ended") && w.copies().len() == 1, "{all}");
}

#[tokio::test]
async fn it_gets_no_keys_that_would_cost_extra_but_its_own_login() {
    // The only test of this program that sets variables, and no other looks at them.
    for name in ["ANTHROPIC_API_KEY", "CLAUDECODE", "MY_SECRET_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN", "HARMLESS"] {
        std::env::set_var(name, "value-of-some-length-1");
    }
    let told = World::new(HOUR).hand("env").await;
    assert!(told.contains("CLAUDE_CODE_OAUTH_TOKEN") && told.contains("HARMLESS"), "{told}");
    assert!(!told.contains("ANTHROPIC_API_KEY") && !told.contains("CLAUDECODE\"") && !told.contains("MY_SECRET"), "{told}");
}

#[tokio::test]
async fn without_the_program_or_a_repository_nobody_is_asked() {
    let kit = Kit::new(|| Arc::new(Handover::new("no/such/claude", "copies")));
    let run = kit.run([call(json!({"task": "write x"}))], []).await;
    assert!(run.asked.is_empty() && run.results[0].text.contains("paste"), "{:?}", run.results);
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_path_buf();
    let kit = Kit::new(move || Arc::new(Handover::new(env!("CARGO_BIN_EXE_handover-stand-in"), &folder)));
    let run = kit.run([call(json!({"task": "write x"}))], []).await;
    assert!(run.asked.is_empty() && run.results[0].text.contains("Git repository"), "{:?}", run.results);
}
