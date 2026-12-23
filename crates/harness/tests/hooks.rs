//! What hooks and inner calls can do, and that neither gets around the guard.

mod common;
use common::*;
use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Ended};
use misan_harness::guard::{Answer, Approver, Job, Question, Why};
use misan_harness::model::{Message, ModelError, Reply, ToolResult};
use misan_harness::plugin::{Called, Ending, Hooks, Look, Plugin, Registry, Then};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Log = Arc<Mutex<Vec<String>>>;

/// Hooks that keep a log and do what the test says.
#[derive(Clone, Default)]
struct H {
    log: Log,
    stop: Option<&'static str>,
    then: Option<Then>,
    back: bool,
    /// Which hook never ends, and which panics.
    hangs: &'static str,
    panics: &'static str,
    required: bool,
}

impl H {
    async fn at(&self, hook: &str, text: String) {
        self.log.lock().unwrap().push(text);
        assert!(self.panics != hook, "as the test wants");
        if self.hangs == hook {
            std::future::pending::<()>().await;
        }
    }
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Hooks for H {
    fn before_run<'a>(&'a self, c: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let there = c.access.paths().iter().any(|p| p.exists());
            self.at("before", format!("before {} {there}", c.tool)).await;
            self.stop.map_or(Ok(()), |why| Err(why.into()))
        })
    }
    fn after_call<'a>(&'a self, c: &'a Called<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async move {
            let who = c.agent.name.as_deref().unwrap_or("main");
            let text = format!("after {} by {who}: ran {} error {} inner {} wrote {}", c.tool, c.ran, c.error, c.inner, c.wrote.len());
            self.at("after", text).await;
            self.then.clone().unwrap_or(Then::GoOn)
        })
    }
    fn turn_ending<'a>(&'a self, t: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            self.at("ending", format!("ending {:?} left {}", t.answer, t.rounds_left)).await;
            self.back.then(|| "Not yet.".into())
        })
    }
    fn time_limit(&self) -> Duration {
        Duration::from_millis(if self.hangs.is_empty() { 5000 } else { 50 })
    }
    fn required(&self) -> bool {
        self.required
    }
    fn most_rounds(&self) -> u32 {
        2
    }
}

/// Makes the calls in its arguments, all at once or each some time after the one before, and returns what they gave. Says
/// that it does nothing. The second field says whether it may run beside others.
struct Many(Spec, bool);

impl Tool for Many {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn parallel(&self) -> bool {
        self.1
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let Some(caller) = job.caller() else { return Box::pin(async { Output::error("no caller") }) };
        let input = job.input().clone();
        Box::pin(async move {
            let list = input["calls"].as_array().unwrap();
            let one = |c: &Value| {
                let (caller, name, input) = (caller.clone(), c[0].as_str().unwrap().to_string(), c[1].clone());
                async move { caller.call(&name, input).await }
            };
            if let Some(ms) = input["give_up"].as_u64() {
                let _ = tokio::time::timeout(Duration::from_millis(ms), one(&list[0])).await;
                return Output::ok("gave up");
            }
            let apart = input["apart"].as_u64().unwrap_or(0);
            let later = list.iter().enumerate().map(|(i, c)| {
                let call = one(c);
                async move {
                    tokio::time::sleep(Duration::from_millis(apart * i as u64)).await;
                    call.await
                }
            });
            let all = futures::future::join_all(later).await;
            Output::ok(all.iter().map(|a| format!("[ran {} error {}] {}\n", a.ran, a.error, a.text)).collect::<String>())
        })
    }
}

/// Waits, and notes when it starts and ends.
struct Slow(Spec, Log, bool);

impl Tool for Slow {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn parallel(&self) -> bool {
        self.2
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        let log = self.1.clone();
        Box::pin(async move {
            log.lock().unwrap().push("start".into());
            tokio::time::sleep(Duration::from_millis(100)).await;
            log.lock().unwrap().push("end".into());
            Output::ok("slept")
        })
    }
}

struct P(H);

impl Plugin for P {
    fn name(&self) -> &str {
        "test"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        let spec = |n: &str| Spec::new(n, "For tests.", json!({"type": "object"}));
        to.hooks(self.0.clone());
        to.tool(Many(spec("Many"), false));
        to.tool(Many(spec("Beside"), true));
        to.tool(Slow(spec("Slow"), self.0.log.clone(), false));
        to.tool(Slow(spec("Side"), self.0.log.clone(), true));
        Ok(())
    }
}

struct S {
    dir: tempfile::TempDir,
    model: Arc<Fake>,
    user: Arc<Script>,
    hooks: H,
    agent: Agent,
}

async fn start(hooks: H, replies: Vec<Result<misan_harness::model::Reply, misan_harness::model::ModelError>>) -> S {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "old").unwrap();
    let (model, user) = (Arc::new(Fake::default()), Arc::new(Script::default()));
    *model.replies.lock().unwrap() = replies;
    let settings = Settings::new(dir.path()).unwrap().deny("Read(secret.txt)").unwrap();
    let mut c = Config::new(model.clone(), settings, user.clone());
    c.skills.clear();
    c.plugins.push(Arc::new(P(hooks.clone())));
    let agent = session::start(c).await.unwrap();
    S { dir, model, user, hooks, agent }
}

impl S {
    async fn go(&mut self) -> Ended {
        self.agent.say("go", &mut |_| {}).await.unwrap()
    }
    fn last(&self) -> Vec<Message> {
        self.model.sent.lock().unwrap().last().unwrap().clone()
    }
    fn results(&self) -> Vec<ToolResult> {
        self.last().iter().flat_map(|m| if let Message::Results(r) = m { r.clone() } else { vec![] }).collect()
    }
    fn notes(&self) -> Vec<String> {
        self.last().iter().filter_map(|m| if let Message::Note(t) = m { Some(t.clone()) } else { None }).collect()
    }
    fn there(&self, name: &str) -> bool {
        self.dir.path().join(name).exists()
    }
}

fn write(name: &str) -> (&'static str, Value) {
    ("Write", json!({"file_path": name, "content": "x"}))
}

fn read(name: &str) -> (&'static str, Value) {
    ("Read", json!({"file_path": name}))
}

fn many(list: &[(&str, Value)]) -> (&'static str, Value) {
    ("Many", json!({"calls": list}))
}

fn outside(s: &str) -> (&'static str, Value) {
    ("WebFetch", json!({"url": format!("https://{s}.invalid/"), "prompt": "p"}))
}

// Before a call runs

#[tokio::test]
async fn work_before_a_call_comes_before_its_change_and_can_stop_it() {
    let mut s = start(H::default(), vec![calls(&[write("new.txt")]), says("done")]).await;
    s.go().await;
    assert_eq!(s.hooks.log()[0], "before Write false");
    assert!(s.there("new.txt"));

    let mut s = start(H { stop: Some("no room"), ..H::default() }, vec![calls(&[write("new.txt")]), says("done")]).await;
    s.go().await;
    let r = &s.results()[0];
    assert!(r.error && r.text.contains("The plugin test refused this Write call: no room."), "{}", r.text);
    assert!(!s.there("new.txt"));
}

#[tokio::test]
async fn nothing_is_prepared_for_a_call_that_is_refused() {
    let mut s = start(H::default(), vec![calls(&[read("secret.txt"), outside("a")]), says("done")]).await;
    s.go().await;
    assert_eq!(s.user.count(), 1);
    let log = s.hooks.log();
    assert!(log.iter().all(|l| !l.starts_with("before")), "{log:?}");
    assert_eq!(log.iter().filter(|l| l.contains("ran false")).count(), 2, "{log:?}");
}

#[tokio::test]
async fn a_failed_hook_only_blocks_the_call_if_it_is_required() {
    for (hangs, panics, why) in [("before", "", "longer than 0.05 seconds"), ("", "before", "stopped unexpectedly")] {
        for required in [false, true] {
            let h = H { hangs, panics, required, ..H::default() };
            let mut s = start(h, vec![calls(&[write("new.txt")]), says("done")]).await;
            s.go().await;
            assert_eq!(s.there("new.txt"), !required);
            let told = if required { s.results()[0].text.clone() } else { s.notes().concat() };
            assert!(told.contains(why), "{told}");
        }
    }
}

/// Changes the file while the call waits for the hook.
struct Meddles;

impl Hooks for Meddles {
    fn before_run<'a>(&'a self, c: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if c.tool == "Edit" {
                std::fs::write(&c.access.paths()[0], "old, by someone else").unwrap();
            }
            Ok(())
        })
    }
}

struct M;

impl Plugin for M {
    fn name(&self) -> &str {
        "meddler"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.hooks(Meddles);
        Ok(())
    }
}

#[tokio::test]
async fn a_file_that_changes_while_a_hook_works_has_to_be_read_again() {
    let edit = ("Edit", json!({"file_path": "a.txt", "old_string": "old", "new_string": "new"}));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "old").unwrap();
    let model = Arc::new(Fake::default());
    *model.replies.lock().unwrap() = vec![calls(&[read("a.txt")]), calls(&[edit]), says("done")];
    let mut c = Config::new(model.clone(), Settings::new(dir.path()).unwrap(), Arc::new(Script::default()));
    c.skills.clear();
    c.plugins.push(Arc::new(M));
    session::start(c).await.unwrap().say("go", &mut |_| {}).await.unwrap();
    assert_eq!(std::fs::read_to_string(dir.path().join("a.txt")).unwrap(), "old, by someone else");
}

// After a call

#[tokio::test]
async fn a_note_comes_with_the_results_and_says_who_it_is_from() {
    let h = H { then: Some(Then::Note("That broke line 3.".into())), ..H::default() };
    let mut s = start(h, vec![calls(&[write("new.txt")]), says("done")]).await;
    assert_eq!(s.go().await, Ended::Answer("done".into()));
    assert_eq!(s.notes(), ["From the plugin test, about your Write call:\nThat broke line 3."]);
    assert_eq!(s.hooks.log()[1], "after Write by main: ran true error false inner false wrote 1");
}

#[tokio::test]
async fn a_plugin_can_end_the_turn_and_later_calls_do_not_start() {
    let h = H { then: Some(Then::EndTurn("Same call again.".into())), ..H::default() };
    let mut s = start(h, vec![calls(&[write("one.txt"), write("two.txt")]), says("later")]).await;
    let ended = Ended::EndedBy { plugin: "test".into(), why: "Same call again.".into() };
    assert_eq!(s.go().await, ended);
    assert!(s.there("one.txt") && !s.there("two.txt"));
    // It waits for the user, and the model learns why.
    assert!(tokio::time::timeout(Duration::from_millis(50), s.agent.notice()).await.is_err());
    assert_eq!(s.go().await, Ended::Answer("later".into()));
    let r = s.results();
    assert!(!r[0].error && r[1].text.contains("did not start"), "{r:?}");
    assert!(s.notes().concat().contains("The plugin test ended your turn: Same call again."));
}

#[tokio::test]
async fn hooks_hold_for_sub_agents_too() {
    let task = ("Agent", json!({"description": "d", "prompt": "p", "name": "scout"}));
    let mut s = start(H::default(), vec![calls(&[task]), calls(&[write("new.txt")]), says("sub"), says("done")]).await;
    s.go().await;
    let log = s.hooks.log();
    assert!(log.iter().any(|l| l.starts_with("after Write by scout")), "{log:?}");
}

#[tokio::test]
async fn a_failed_look_at_a_call_keeps_its_result() {
    let mut s = start(H { panics: "after", ..H::default() }, vec![calls(&[write("new.txt")]), says("done")]).await;
    assert_eq!(s.go().await, Ended::Answer("done".into()));
    assert!(!s.results()[0].error);
    assert!(s.notes()[0].contains("failed, since it stopped unexpectedly"), "{:?}", s.notes());
}

// When the turn ends

#[tokio::test]
async fn a_plugin_can_send_the_agent_back_but_only_so_often() {
    let replies = ["one", "two", "three", "four", "five", "six"].map(says).into();
    let mut s = start(H { back: true, ..H::default() }, replies).await;
    assert_eq!(s.go().await, Ended::Answer("three".into()));
    assert_eq!(s.hooks.log(), ["ending \"one\" left 2", "ending \"two\" left 1", "ending \"three\" left 0"]);
    assert_eq!(s.notes(), ["From the plugin test, since your turn would end:\nNot yet."; 2]);
    // A message from the user starts a new count.
    assert_eq!(s.go().await, Ended::Answer("six".into()));
}

#[tokio::test]
async fn a_hook_that_fails_at_the_end_does_not_keep_the_agent_from_stopping() {
    for h in [H { hangs: "ending", ..H::default() }, H { panics: "ending", ..H::default() }] {
        let mut s = start(h, vec![says("done")]).await;
        assert_eq!(s.go().await, Ended::Answer("done".into()));
    }
}

// Calls that tools make

#[tokio::test]
async fn an_inner_call_is_asked_about_and_refused_like_any_other() {
    let list = [outside("a"), outside("a"), read("secret.txt"), ("Nope", json!({})), read("a.txt")];
    let mut s = start(H::default(), vec![calls(&[many(&list)]), says("done")]).await;
    s.go().await;
    let text = s.results()[0].text.clone();
    let lines: Vec<_> = text.lines().filter(|l| l.starts_with('[')).collect();
    assert_eq!(lines.len(), 5, "{text}");
    assert!(lines[..4].iter().all(|l| l.starts_with("[ran false error true]")), "{text}");
    assert!(lines[4].starts_with("[ran true error false]") && text.contains("old"), "{text}");
    // Once: the no holds for the same call after it.
    assert_eq!(s.user.count(), 1);
    assert_eq!(s.hooks.log().iter().filter(|l| l.contains("inner true")).count(), 5);
}

#[tokio::test]
async fn a_no_to_an_inner_call_holds_for_the_model_too() {
    let mut s = start(H::default(), vec![calls(&[many(&[outside("a")]), outside("a")]), says("done")]).await;
    s.go().await;
    assert_eq!(s.user.count(), 1);
    assert!(s.results()[1].error);
}

#[tokio::test]
async fn a_file_that_only_a_tool_read_does_not_count_as_read() {
    let edit = || ("Edit", json!({"file_path": "a.txt", "old_string": "old", "new_string": "new"}));
    let replies = vec![calls(&[many(&[read("a.txt")]), edit()]), calls(&[read("a.txt"), edit()]), says("done")];
    let mut s = start(H::default(), replies).await;
    s.go().await;
    let r = s.results();
    assert!(r[1].error && r[1].text.contains("Read this file first"), "{}", r[1].text);
    assert!(!r[3].error, "{}", r[3].text);
}

#[tokio::test]
async fn an_inner_call_can_not_make_calls_itself() {
    let mut s = start(H::default(), vec![calls(&[many(&[many(&[read("a.txt")])])]), says("done")]).await;
    s.go().await;
    assert!(s.results()[0].text.contains("[ran true error true] no caller"), "{}", s.results()[0].text);
}

#[tokio::test]
async fn inner_calls_run_side_by_side_only_if_their_tools_allow_it() {
    for (tool, order) in [("Side", ["start", "start", "end", "end"]), ("Slow", ["start", "end", "start", "end"])] {
        let mut s = start(H::default(), vec![calls(&[many(&[(tool, json!({})), (tool, json!({}))])]), says("done")]).await;
        s.go().await;
        let log: Vec<_> = s.hooks.log().into_iter().filter(|l| !l.contains(' ')).collect();
        assert_eq!(log, order, "{tool}");
    }
}

#[tokio::test]
async fn an_inner_call_that_nobody_waits_for_is_stopped() {
    let input = json!({"calls": [["Slow", {}]], "give_up": 20});
    let mut s = start(H::default(), vec![calls(&[("Many", input)]), says("done")]).await;
    s.go().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let log = s.hooks.log();
    assert!(log.contains(&"start".into()) && !log.contains(&"end".into()), "{log:?}");
}

// Questions that are open while tools make calls

/// Notes each question. Answers after a while, or never.
#[derive(Default)]
struct Waits {
    after: Option<Duration>,
    asked: Mutex<Vec<Question>>,
    /// How many questions were taken back before an answer.
    taken_back: Arc<Mutex<usize>>,
}

/// Counts a question that is dropped before it was answered.
struct Open(Arc<Mutex<usize>>, bool);

impl Drop for Open {
    fn drop(&mut self) {
        if !self.1 {
            *self.0.lock().unwrap() += 1;
        }
    }
}

impl Approver for Waits {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.asked.lock().unwrap().push(q.clone());
        let taken_back = self.taken_back.clone();
        Box::pin(async move {
            let mut open = Open(taken_back, false);
            match self.after {
                Some(after) => tokio::time::sleep(after).await,
                None => std::future::pending().await,
            }
            open.1 = true;
            Answer::No
        })
    }
}

async fn asked_of(user: Arc<Waits>, replies: Vec<Result<Reply, ModelError>>, plugin: impl Plugin + 'static) -> (Agent, Arc<Fake>) {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Fake::default());
    *model.replies.lock().unwrap() = replies;
    let mut c = Config::new(model.clone(), Settings::new(dir.path()).unwrap(), user);
    c.skills.clear();
    c.plugins.push(Arc::new(P(H::default())));
    c.plugins.push(Arc::new(plugin));
    (session::start(c).await.unwrap(), model)
}

struct Nothing;

impl Plugin for Nothing {
    fn name(&self) -> &str {
        "nothing"
    }
    fn register(&self, _: &mut Registry) -> std::io::Result<()> {
        Ok(())
    }
}

fn results_of(model: &Fake) -> Vec<ToolResult> {
    let sent = model.sent.lock().unwrap();
    sent.last().unwrap().iter().flat_map(|m| if let Message::Results(r) = m { r.clone() } else { vec![] }).collect()
}

async fn in_time<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), work).await.expect("it hangs")
}

#[tokio::test]
async fn an_inner_call_that_asks_while_a_call_at_work_is_asking_does_not_hang() {
    let user = Arc::new(Waits { after: Some(Duration::from_millis(100)), ..Waits::default() });
    let task = ("Agent", json!({"description": "d", "prompt": "p"}));
    let both = ("Many", json!({"calls": [task, outside("b")], "apart": 50}));
    let replies = vec![calls(&[both]), calls(&[outside("a")]), says("sub"), says("done")];
    let (mut agent, _) = asked_of(user.clone(), replies, Nothing).await;
    let ended = in_time(agent.say("go", &mut |_| {})).await.unwrap();
    assert_eq!(ended, Ended::Answer("done".into()));
    assert_eq!(user.asked.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn an_inner_call_that_is_given_up_takes_its_question_back() {
    let user = Arc::new(Waits::default());
    let one = ("Many", json!({"calls": [outside("a")], "give_up": 50}));
    let (mut agent, model) = asked_of(user.clone(), vec![calls(&[one]), says("done")], Nothing).await;
    in_time(agent.say("go", &mut |_| {})).await.unwrap();
    assert_eq!(results_of(&model)[0].text, "gave up");
    assert_eq!((user.asked.lock().unwrap().len(), *user.taken_back.lock().unwrap()), (1, 1));
}

#[tokio::test]
async fn a_call_that_ended_during_a_question_keeps_its_result_if_the_turn_is_dropped() {
    let user = Arc::new(Waits::default());
    let asks = ("Beside", json!({"calls": [outside("a")]}));
    let replies = vec![calls(&[("Side", json!({})), asks]), says("done")];
    let (mut agent, model) = asked_of(user, replies, Nothing).await;
    assert!(tokio::time::timeout(Duration::from_millis(500), agent.say("go", &mut |_| {})).await.is_err());
    in_time(agent.say("go on", &mut |_| {})).await.unwrap();
    let r = results_of(&model);
    assert!(r[0].text == "slept" && !r[0].error && r[1].error, "{r:?}");
}

/// Its work before a command never ends.
struct Stalls;

impl Hooks for Stalls {
    fn before_run<'a>(&'a self, c: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if c.tool == "Bash" {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }
}

impl Plugin for Stalls {
    fn name(&self) -> &str {
        "stalls"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.hooks(Stalls);
        Ok(())
    }
}

#[tokio::test]
async fn a_yes_to_a_call_that_was_given_up_does_not_count_for_the_next_one() {
    let user = Arc::new(Script::default());
    user.will(Answer::Yes);
    let push = || ("Bash", json!({"command": "git push origin main"}));
    let one = ("Many", json!({"calls": [push()], "give_up": 100}));
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Fake::default());
    *model.replies.lock().unwrap() = vec![calls(&[one]), calls(&[push()]), says("done")];
    let mut c = Config::new(model.clone(), Settings::new(dir.path()).unwrap(), user.clone());
    c.skills.clear();
    c.plugins.push(Arc::new(P(H::default())));
    c.plugins.push(Arc::new(Stalls));
    in_time(session::start(c).await.unwrap().say("go", &mut |_| {})).await.unwrap();
    let asked = user.asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    assert!(matches!(asked[1].why, Why::NeedsYes), "{:?}", asked[1].why);
}

#[tokio::test]
async fn a_skill_that_only_a_tool_read_does_not_count_as_loaded() {
    let load = ("ToolSearch", json!({"query": "select:Workflow"}));
    let skill = many(&[("Skill", json!({"skill": "workflow-authoring"}))]);
    let script = "export const meta = {name: 'test-run', description: 'A test'}\nreturn 1";
    let run = ("Workflow", json!({"script": script}));
    let replies = vec![calls(&[load]), calls(&[skill]), calls(&[run]), says("done")];
    let mut s = start(H::default(), replies).await;
    s.go().await;
    let r = s.results();
    assert!(r[1].text.contains("[ran true error false]"), "{}", r[1].text);
    assert!(r[2].error && r[2].text.contains("Load the skill workflow-authoring first"), "{}", r[2].text);
    assert_eq!(s.user.count(), 0);
}
