//! Calls that a plugin makes when a turn would end. The guard decides about each as about any other.
#![cfg(unix)]

mod common;
#[path = "common/stores.rs"]
mod stores;
use common::*;
use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Ended};
use misan_harness::guard::{Answer, Approver, Question, Why};
use misan_harness::model::{Message, ModelError, Reply};
use misan_harness::plugin::{Agreed, Answered, Called, Caller, Ending, Hooks, Look, Plugin, Registry, Then};
use misan_harness::record::{Recorder, Summary};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::steer::Steer;
use misan_harness::store::Which;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Calls = Vec<(&'static str, Value)>;

/// What the hook does once its calls are made.
#[derive(Clone, Copy, Default, PartialEq)]
enum After {
    /// Waits for all of them, one after another.
    #[default]
    Waits,
    /// Makes them at the same time and waits.
    AtOnce,
    /// Panics while they are at work, once this file is there.
    Panics,
    /// Keeps the way to make calls, and ends.
    Keeps,
}

/// Makes these calls at the end of a turn.
#[derive(Clone, Default)]
struct Ends {
    calls: Calls,
    after: After,
    limit: Option<Duration>,
    /// Sends the agent back this often.
    back: u32,
    /// What a look at a call of its own comes to.
    then: Option<Then>,
    gave: Arc<Mutex<Vec<Answered>>>,
    log: Arc<Mutex<Vec<String>>>,
    kept: Arc<Mutex<Option<Caller>>>,
}

impl Hooks for Ends {
    fn before_run<'a>(&'a self, c: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        self.log.lock().unwrap().push(format!("before {}", c.tool));
        Box::pin(async { Ok(()) })
    }
    fn after_call<'a>(&'a self, c: &'a Called<'a>) -> BoxFuture<'a, Then> {
        self.log.lock().unwrap().push(format!("after {} ran {} error {} inner {}", c.tool, c.ran, c.error, c.inner));
        Box::pin(async { self.then.clone().filter(|_| c.inner).unwrap_or(Then::GoOn) })
    }
    fn turn_ending<'a>(&'a self, t: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let caller = t.caller.clone().expect("an agent offers this");
            let one = |(tool, input): &(&'static str, Value)| {
                let (caller, tool, input) = (caller.clone(), *tool, input.clone());
                async move { caller.call(tool, input).await }
            };
            match self.after {
                After::Waits => {
                    for c in &self.calls {
                        let gave = one(c).await;
                        self.gave.lock().unwrap().push(gave);
                    }
                }
                After::AtOnce => {
                    let all = futures::future::join_all(self.calls.iter().map(one)).await;
                    self.gave.lock().unwrap().extend(all);
                }
                After::Panics => {
                    let begun = async {
                        while !t.project.join("begun").exists() {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    };
                    tokio::select! {
                        _ = futures::future::join_all(self.calls.iter().map(one)) => {}
                        () = begun => panic!("as the test wants"),
                    }
                }
                After::Keeps => *self.kept.lock().unwrap() = Some(caller),
            }
            self.log.lock().unwrap().push("ended".into());
            (t.rounds_left > 5 - self.back.min(5)).then(|| "Not yet.".into())
        })
    }
    fn time_limit(&self) -> Duration {
        self.limit.unwrap_or(Duration::from_secs(20))
    }
}

struct P(Ends);

impl Plugin for P {
    fn name(&self) -> &str {
        "ends"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.hooks(self.0.clone());
        Ok(())
    }
}

struct S {
    dir: tempfile::TempDir,
    model: Arc<Fake>,
    user: Arc<Script>,
    ends: Ends,
    agent: Agent,
}

fn config(dir: &Path, model: &Arc<Fake>, user: Arc<dyn Approver>, ends: &Ends) -> Config {
    let project = dir.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let mut c = Config::new(model.clone(), Settings::new(&project).unwrap(), user);
    c.skills.clear();
    c.options = no_retries();
    c.plugins.push(Arc::new(P(ends.clone())));
    c
}

async fn start(ends: Ends, replies: Vec<Result<Reply, ModelError>>, change: impl FnOnce(&mut Config, &Path)) -> S {
    let dir = tempfile::tempdir().unwrap();
    let (model, user) = (Arc::new(Fake::default()), Arc::new(Script::default()));
    *model.replies.lock().unwrap() = replies;
    let mut c = config(dir.path(), &model, user.clone(), &ends);
    change(&mut c, dir.path());
    let agent = session::start(c).await.unwrap();
    S { dir, model, user, ends, agent }
}

impl S {
    async fn go(&mut self) -> Ended {
        tokio::time::timeout(Duration::from_secs(60), self.agent.say("go", &mut |_| {})).await.expect("it hangs").unwrap()
    }
    fn there(&self, name: &str) -> bool {
        self.dir.path().join("project").join(name).exists()
    }
    fn gave(&self) -> Vec<Answered> {
        self.ends.gave.lock().unwrap().clone()
    }
    fn log(&self) -> Vec<String> {
        self.ends.log.lock().unwrap().clone()
    }
}

fn bash(c: &str) -> (&'static str, Value) {
    ("Bash", json!({ "command": c }))
}

fn makes(calls: &[(&'static str, Value)]) -> Ends {
    Ends { calls: calls.to_vec(), ..Ends::default() }
}

fn is_running(what: &str) -> bool {
    std::fs::read_dir("/proc").unwrap().filter_map(|e| std::fs::read(e.ok()?.path().join("cmdline")).ok()).any(|c| {
        String::from_utf8_lossy(&c).replace('\0', " ").contains(what)
    })
}

/// Whether it is gone in a moment, which a process takes to end after it was killed.
async fn is_gone(what: &str) -> bool {
    for n in 0..60 {
        tokio::time::sleep(Duration::from_millis(n)).await;
        if !is_running(what) {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn a_call_at_the_end_asks_and_does_not_run_after_a_no() {
    let log = |c: &mut Config, dir: &Path| c.record = Recorder::to(&dir.join("log")).unwrap();
    let mut s = start(makes(&[bash("touch made")]), vec![says("done"), calls(&[bash("touch made")]), says("ok")], log).await;
    assert_eq!(s.go().await, Ended::Answer("done".into()));
    let asked: Vec<_> = s.user.asked.lock().unwrap().iter().map(|q| (q.tool.clone(), q.input.clone(), q.why)).collect();
    assert_eq!(asked, [("Bash".into(), json!({"command": "touch made"}), Why::NoReviewer)]);
    let gave = &s.gave()[0];
    assert!(gave.error && !gave.ran && gave.text.contains("declined"), "{gave:?}");
    assert!(!s.there("made"));
    assert_eq!(s.log(), ["ended", "after Bash ran false error true inner true"]);
    // The no holds for the model too, in the same turn without another question.
    s.agent.go_on(&mut |_| {}).await.unwrap();
    assert!(!s.there("made"));
    let S { dir, agent, .. } = s;
    drop(agent);
    let sum = Summary::read(&dir.path().join("log")).unwrap();
    assert!(sum.refusals["declined"] >= 1 && sum.tools["Bash"].time.count == 0, "{sum:?}");
}

#[tokio::test]
async fn a_call_at_the_end_runs_after_a_yes_and_is_in_the_record() {
    let log = |c: &mut Config, dir: &Path| c.record = Recorder::to(&dir.join("log")).unwrap();
    let mut s = start(makes(&[bash("echo well > made; echo said"), bash("echo why; exit 3")]), vec![says("done")], log).await;
    s.user.will(Answer::Yes);
    s.user.will(Answer::Yes);
    assert_eq!(s.go().await, Ended::Answer("done".into()));
    let gave = s.gave();
    assert!(gave[0].ran && !gave[0].error && gave[0].text.contains("said") && s.there("made"), "{gave:?}");
    // A command that failed is told apart from one that did not run.
    assert!(gave[1].ran && gave[1].error && gave[1].text.contains("why"), "{gave:?}");
    assert_eq!(s.user.count(), 2, "one question for each");
    assert_eq!(s.log(), [
        "before Bash", "before Bash", "ended", "after Bash ran true error false inner true", "after Bash ran true error true inner true",
    ]);
    // The model saw none of it, and its conversation has no call without a result.
    assert_eq!(s.model.sent.lock().unwrap().len(), 1);
    assert!(!format!("{:?}", s.agent.messages()).contains("said"));
    let S { dir, agent, .. } = s;
    drop(agent);
    let sum = Summary::read(&dir.path().join("log")).unwrap();
    assert_eq!((sum.tools["Bash"].time.count, sum.tools["Bash"].errors), (2, 1));
}

#[tokio::test]
async fn a_deny_rule_and_a_missing_tool_hold_at_the_end_too() {
    let list = [bash("touch made"), ("Read", json!({"file_path": "secret.txt"})), ("NoSuchTool", json!({})), ("Bash", json!("touch made")),
        ("Bash", json!({"command": 7})), ("", Value::Null)];
    let mut s = start(makes(&list), vec![says("done")], |c, dir| {
        std::fs::write(dir.join("project/secret.txt"), "hush").unwrap();
        c.settings = c.settings.clone().allow("Bash").unwrap().deny("Bash(touch *)").unwrap().deny("Read(secret.txt)").unwrap();
    })
    .await;
    s.go().await;
    let gave = s.gave();
    assert_eq!(gave.len(), list.len());
    assert!(gave.iter().all(|g| !g.ran && g.error && !g.text.contains("hush")), "{gave:?}");
    assert_eq!((s.user.count(), s.there("made")), (0, false));
}

/// A role without a tool doesn't get it from a plugin.
#[tokio::test]
async fn a_call_at_the_end_only_has_the_tools_of_the_agent() {
    let mut s = start(makes(&[bash("touch made")]), vec![says("done")], |c, _| {
        c.settings = c.settings.clone().allow("Bash").unwrap();
        c.tools = Some(vec!["Read".into()]);
    })
    .await;
    s.go().await;
    assert!(!s.gave()[0].ran && s.gave()[0].text.contains("no tool called Bash") && !s.there("made"), "{:?}", s.gave());
}

#[tokio::test]
async fn sub_agents_ask_for_such_calls_too() {
    let task = json!({"description": "d", "prompt": "p", "run_in_background": false});
    let mut s = start(makes(&[bash("touch made")]), vec![calls(&[("Agent", task)]), says("sub"), says("done")], |_, _| {}).await;
    assert_eq!(s.go().await, Ended::Answer("done".into()));
    // One for the sub-agent. What was declined there is not asked about again in the same turn.
    assert_eq!((s.user.count(), s.gave().len(), s.there("made")), (1, 2, false));
}

const SLEEPS: &str = "touch begun; sleep";

#[tokio::test]
async fn a_stop_kills_a_command_at_the_end() {
    let allow = |c: &mut Config, _: &Path| c.settings = c.settings.clone().allow("Bash").unwrap();
    let mut s = start(makes(&[bash(&format!("{SLEEPS} 81.25"))]), vec![says("done"), says("again")], allow).await;
    let (steer, begun) = (s.agent.steer(), s.dir.path().join("project/begun"));
    tokio::spawn(async move {
        while !begun.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        steer.stop();
    });
    let since = Instant::now();
    assert_eq!(s.go().await, Ended::Stopped);
    assert!(since.elapsed() < Duration::from_secs(15) && is_gone("sleep 81.25").await);
    assert!(s.gave().is_empty() && s.log().iter().all(|l| l != "ended"));
    // The answer is part of the conversation, and the agent goes on.
    check_order(&[s.agent.messages(), &[Message::User("next".into())]].concat());
    assert!(s.agent.messages().iter().any(|m| matches!(m, Message::Assistant(r) if r.text == "done")));
}

#[tokio::test]
async fn a_hook_that_panics_or_takes_too_long_leaves_no_command_running() {
    for (n, after, limit) in [("82.25", After::Panics, None), ("83.25", After::Waits, Some(Duration::from_millis(1500)))] {
        let mut ends = makes(&[bash(&format!("{SLEEPS} {n}"))]);
        (ends.after, ends.limit) = (after, limit);
        let allow = |c: &mut Config, dir: &Path| {
            c.settings = c.settings.clone().allow("Bash").unwrap();
            c.record = Recorder::to(&dir.join("log")).unwrap();
        };
        let mut s = start(ends, vec![says("done")], allow).await;
        assert_eq!(s.go().await, Ended::Answer("done".into()));
        assert!(s.there("begun") && is_gone(&format!("sleep {n}")).await);
        let S { dir, agent, .. } = s;
        drop(agent);
        // It is told that it began and was broken off.
        let file = std::fs::read_dir(dir.path().join("log")).unwrap().next().unwrap().unwrap().path();
        let log = std::fs::read_to_string(file).unwrap();
        assert!(log.contains("The call was interrupted") && log.contains("failed at the end of a turn"), "{log}");
    }
}

#[tokio::test]
async fn a_question_at_the_end_is_taken_back_with_its_hook() {
    struct Never(Arc<Mutex<usize>>);
    struct Open(Arc<Mutex<usize>>);
    impl Drop for Open {
        fn drop(&mut self) {
            *self.0.lock().unwrap() += 1;
        }
    }
    impl Approver for Never {
        fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
            let open = Open(self.0.clone());
            Box::pin(async move {
                let _open = open;
                std::future::pending().await
            })
        }
    }
    let taken_back = Arc::default();
    let mut ends = makes(&[bash("touch made")]);
    ends.limit = Some(Duration::from_millis(200));
    let user = Arc::new(Never(Arc::clone(&taken_back)));
    let mut s = start(ends, vec![says("done")], |c, _| c.approver = user).await;
    assert_eq!(s.go().await, Ended::Answer("done".into()));
    assert_eq!((*taken_back.lock().unwrap(), s.there("made")), (1, false));
}

/// Whoever keeps it can't make calls later, when nobody would see them come.
#[tokio::test]
async fn the_way_to_make_calls_ends_with_the_hook() {
    let mut s = start(Ends { after: After::Keeps, ..Ends::default() }, vec![says("done")], |c, _| {
        c.settings = c.settings.clone().allow("Bash").unwrap();
    })
    .await;
    s.go().await;
    let caller = s.ends.kept.lock().unwrap().take().unwrap();
    let gave = tokio::time::timeout(Duration::from_secs(5), caller.call("Bash", bash("touch made").1)).await.expect("it hangs");
    assert!(!gave.ran && gave.error && !s.there("made"), "{gave:?}");
}

/// Says yes and stops the turn with it.
#[derive(Default)]
struct YesAndStop(Mutex<Option<Steer>>);

impl Approver for YesAndStop {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async {
            self.0.lock().unwrap().iter().for_each(Steer::stop);
            Answer::Yes
        })
    }
}

#[tokio::test]
async fn nothing_starts_at_the_end_once_the_turn_was_stopped() {
    let user = Arc::new(YesAndStop::default());
    let ends = Ends { after: After::AtOnce, ..makes(&[("Write", json!({"file_path": "../made", "content": "x"}))]) };
    let mut s = start(ends, vec![says("done")], |c, _| c.approver = user.clone()).await;
    *user.0.lock().unwrap() = Some(s.agent.steer());
    assert_eq!(s.go().await, Ended::Stopped);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!s.there("../made") && s.log().iter().all(|l| !l.starts_with("after")), "{:?}", s.log());
}

/// Says no once this file is there.
struct Until(Arc<Mutex<std::path::PathBuf>>);

impl Approver for Until {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async {
            let file = self.0.lock().unwrap().clone();
            while !file.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // Long enough that the command has ended too.
            tokio::time::sleep(Duration::from_millis(300)).await;
            Answer::No
        })
    }
}

#[tokio::test]
async fn a_call_at_the_end_goes_on_while_another_waits_for_the_user() {
    let list = [bash("sleep 0.2; echo well; touch made"), ("Write", json!({"file_path": "../out.txt", "content": "x"})), ("Glob", json!({"pattern": "*"}))];
    let file = Arc::<Mutex<_>>::default();
    let ends = Ends { after: After::AtOnce, ..makes(&list) };
    let mut s = start(ends, vec![says("done")], |c, dir| {
        *file.lock().unwrap() = dir.join("project/made");
        c.settings = c.settings.clone().allow("Bash").unwrap();
        c.approver = Arc::new(Until(file.clone()));
    })
    .await;
    s.go().await;
    let gave = s.gave();
    assert!(gave[0].ran && gave[0].text.contains("well") && !gave[1].ran && gave[2].ran && !s.there("../out.txt"), "{gave:?}");
}

#[tokio::test]
async fn the_agent_is_sent_back_and_asked_anew_each_round() {
    let ends = Ends { back: 2, ..makes(&[bash("echo x >> made")]) };
    let mut s = start(ends, vec![says("one"), says("two"), says("three")], |_, _| {}).await;
    (0..3).for_each(|_| s.user.will(Answer::Yes));
    assert_eq!(s.go().await, Ended::Answer("three".into()));
    assert_eq!(s.user.count(), 3, "a yes is for one run");
    assert_eq!(std::fs::read_to_string(s.dir.path().join("project/made")).unwrap(), "x\nx\nx\n");
}

/// What the look at such a call says goes the same ways as for any other.
#[tokio::test]
async fn a_look_at_a_call_at_the_end_can_end_the_turn() {
    let stop = Some(Then::EndTurn("enough".into()));
    let ends = Ends { back: 5, then: stop.clone(), ..makes(&[("Glob", json!({"pattern": "*"}))]) };
    let mut s = start(ends, vec![says("one"), says("two")], |_, _| {}).await;
    assert_eq!(s.go().await, Ended::EndedBy { plugin: "ends".into(), why: "enough".into() });
    assert_eq!(s.model.sent.lock().unwrap().len(), 1);
    // An answer that nobody sends back stays one, and calls of the next turn run.
    let ends = Ends { then: stop, ..makes(&[("Glob", json!({"pattern": "*"}))]) };
    let mut s = start(ends, vec![says("one"), calls(&[("Glob", json!({"pattern": "*"}))]), says("two")], |_, _| {}).await;
    assert_eq!(s.go().await, Ended::Answer("one".into()));
    assert_eq!(s.go().await, Ended::Answer("two".into()));
    let said = format!("{:?}", s.agent.messages());
    assert!(said.contains("enough") && !said.contains("did not start"), "{said}");
}

/// The program goes away in the middle of such a command. The session goes on, and nothing of it runs again by itself.
#[tokio::test]
async fn a_session_goes_on_after_it_broke_off_in_a_call_at_the_end() {
    let ends = makes(&[bash(&format!("echo x >> made; {SLEEPS} 84.25"))]);
    let store = tempfile::tempdir().unwrap();
    let at = store.path().to_path_buf();
    let mut s = start(ends, vec![says("done")], |c, _| {
        c.settings = c.settings.clone().allow("Bash").unwrap();
        c.store = Some(stores::open(&at));
    })
    .await;
    let begun = s.dir.path().join("project/begun");
    let mut hear = |_: &str| {};
    tokio::select! {
        e = s.agent.say("go", &mut hear) => panic!("{e:?}"),
        () = async {
            while !begun.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => {}
    }
    let S { dir, agent, user, .. } = s;
    drop(agent);
    assert!(is_gone("sleep 84.25").await);
    let model = Arc::new(Fake::default());
    model.replies.lock().unwrap().push(says("on"));
    let mut c = config(dir.path(), &model, user, &Ends::default());
    let saved = stores::open(store.path());
    c.resume = Some(saved.list(&Which::default()).unwrap()[0].id.clone());
    c.store = Some(saved);
    let mut agent = session::start(c).await.unwrap();
    assert_eq!(agent.say("go on", &mut |_| {}).await.unwrap(), Ended::Answer("on".into()));
    check_order(&model.sent.lock().unwrap()[0]);
    assert!(format!("{:?}", model.sent.lock().unwrap()[0]).contains("done"));
    assert_eq!(std::fs::read_to_string(dir.path().join("project/made")).unwrap(), "x\n");
}

/// At its limit an agent only saves what it has, so no hook gets to make calls.
#[tokio::test]
async fn no_calls_are_made_at_the_end_of_a_wrap_up() {
    let mut s = start(makes(&[bash("touch made")]), vec![calls(&[("Glob", json!({"pattern": "*"}))]), says("saved")], |c, _| {
        c.settings = c.settings.clone().allow("Bash").unwrap();
        (c.options.max_steps, c.options.wrap_up) = (1, 1);
    })
    .await;
    assert_eq!(s.go().await, Ended::StepLimit);
    assert!(s.gave().is_empty() && !s.there("made"));
}

/// The answer is there by then, so the model needs no other reply for it.
#[tokio::test]
async fn an_answer_stays_one_when_the_time_ends_in_a_call_at_the_end() {
    let mut s = start(makes(&[bash(&format!("{SLEEPS} 85.25"))]), vec![says("done"), says("wrapped")], |c, dir| {
        c.settings = c.settings.clone().allow("Bash").unwrap();
        c.record = Recorder::to(&dir.join("log")).unwrap();
        (c.options.max_time, c.options.wrap_up) = (Some(Duration::from_secs(1)), 1);
    })
    .await;
    assert_eq!(s.go().await, Ended::Answer("done".into()));
    assert!(s.there("begun") && is_gone("sleep 85.25").await);
    assert_eq!(s.model.sent.lock().unwrap().len(), 1);
    assert!(!format!("{:?}", s.agent.messages()).contains("time for this turn"), "{:?}", s.agent.messages());
    let S { dir, agent, .. } = s;
    drop(agent);
    let file = std::fs::read_dir(dir.path().join("log")).unwrap().next().unwrap().unwrap().path();
    let log = std::fs::read_to_string(file).unwrap();
    assert!(log.contains("The call was interrupted") && log.contains("The plugin ends was broken off"), "{log}");
}

/// Once a hook found that something is missing, the answer is none, whatever another hook is still at.
#[tokio::test]
async fn work_that_a_hook_sent_back_is_wrapped_up_when_the_time_ends_in_the_next_hook() {
    struct Back;
    impl Hooks for Back {
        fn turn_ending<'a>(&'a self, _: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
            Box::pin(async { Some("The mast is missing.".into()) })
        }
    }
    struct First;
    impl Plugin for First {
        fn name(&self) -> &str {
            "first"
        }
        fn register(&self, to: &mut Registry) -> std::io::Result<()> {
            to.hooks(Back);
            Ok(())
        }
    }
    let mut s = start(makes(&[bash(&format!("{SLEEPS} 86.25"))]), vec![says("done"), says("wrapped")], |c, _| {
        c.settings = c.settings.clone().allow("Bash").unwrap();
        c.plugins.insert(0, Arc::new(First));
        (c.options.max_time, c.options.wrap_up) = (Some(Duration::from_secs(1)), 1);
    })
    .await;
    assert_eq!(s.go().await, Ended::StepLimit);
    assert!(is_gone("sleep 86.25").await);
    // Also what the first one found is told, not only that the time is over.
    let sent = format!("{:?}", s.model.sent.lock().unwrap()[1]);
    assert!(sent.contains("The mast is missing.") && sent.contains("time for this turn is over"), "{sent}");
}

/// Its text is not lost if the time ends while others look at the calls that it made.
#[tokio::test]
async fn a_hook_that_sent_the_agent_back_is_heard_when_the_time_ends_right_after() {
    struct Slow;
    impl Hooks for Slow {
        fn after_call<'a>(&'a self, _: &'a Called<'a>) -> BoxFuture<'a, Then> {
            Box::pin(std::future::pending())
        }
    }
    struct Second;
    impl Plugin for Second {
        fn name(&self) -> &str {
            "second"
        }
        fn register(&self, to: &mut Registry) -> std::io::Result<()> {
            to.hooks(Slow);
            Ok(())
        }
    }
    let ends = Ends { back: 1, ..makes(&[("Glob", json!({"pattern": "*"}))]) };
    let mut s = start(ends, vec![says("done"), says("wrapped")], |c, _| {
        c.plugins.push(Arc::new(Second));
        (c.options.max_time, c.options.wrap_up) = (Some(Duration::from_secs(1)), 1);
    })
    .await;
    assert_eq!(s.go().await, Ended::StepLimit);
    let sent = format!("{:?}", s.model.sent.lock().unwrap()[1]);
    assert!(sent.contains("Not yet."), "{sent}");
}

/// The program let go of a turn while a hook looked at its answer. That answer is none for the next turn.
#[tokio::test]
async fn an_answer_of_a_turn_that_was_dropped_does_not_end_the_next_one() {
    let sleeps = |n| bash(&format!("{SLEEPS} {n}"));
    let mut s = start(makes(&[sleeps("87.25")]), vec![says("done"), calls(&[sleeps("88.25")])], |c, _| {
        c.settings = c.settings.clone().allow("Bash").unwrap();
        (c.options.max_time, c.options.wrap_up) = (Some(Duration::from_secs(3)), 0);
    })
    .await;
    let begun = s.dir.path().join("project/begun");
    let mut hear = |_: &str| {};
    tokio::select! {
        e = s.agent.say("go", &mut hear) => panic!("{e:?}"),
        () = async {
            while !begun.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => {}
    }
    assert_eq!(s.go().await, Ended::StepLimit);
}

/// What the user agreed to beforehand counts for this one command in this one folder, as a rule of theirs would, and for nothing else.
#[tokio::test]
async fn a_call_that_the_user_agreed_to_beforehand_is_no_way_around_the_guard() {
    struct Agrees(Mutex<Vec<(Value, Agreed)>>, Arc<Mutex<Vec<Answered>>>);
    impl Hooks for Agrees {
        fn turn_ending<'a>(&'a self, t: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
            let all = std::mem::take(&mut *self.0.lock().unwrap());
            Box::pin(async move {
                for (input, agreed) in all {
                    let gave = t.caller.as_ref().unwrap().call_agreed("Bash", input, agreed).await;
                    self.1.lock().unwrap().push(gave);
                }
                None
            })
        }
        fn time_limit(&self) -> Duration {
            Duration::from_secs(20)
        }
    }
    struct Q(Mutex<Option<Agrees>>);
    impl Plugin for Q {
        fn name(&self) -> &str {
            "agrees"
        }
        fn register(&self, to: &mut Registry) -> std::io::Result<()> {
            to.hooks(self.0.lock().unwrap().take().unwrap());
            Ok(())
        }
    }
    type Rules = fn(Settings) -> Settings;
    let plain: Rules = |s| s;
    let (deny, ask): (Rules, Rules) = (|s| s.deny("Bash(touch *)").unwrap(), |s| s.ask("Bash(touch *)").unwrap());
    // The command that runs, the one that was agreed to, for which tool, in which folder, the rules, and whether it asks and runs.
    let all: [(&str, &str, &str, &str, Rules, bool, bool); 8] = [
        ("touch made", "touch made", "Bash", ".", plain, false, true),
        ("touch made ", "touch made", "Bash", ".", plain, true, false),
        ("touch made; touch more", "touch made", "Bash", ".", plain, true, false),
        ("touch made", "touch *", "Bash", ".", plain, true, false),
        ("touch made", "touch made", "PowerShell", ".", plain, true, false),
        ("touch made", "touch made", "Bash", "..", plain, true, false),
        ("touch made", "touch made", "Bash", ".", deny, false, false),
        ("touch made", "touch made", "Bash", ".", ask, true, false),
    ];
    for (command, words, tool, folder, rules, asks, is_there) in all {
        let gave = Arc::default();
        let mut s = start(Ends::default(), vec![says("done"), calls(&[bash(command)]), says("ok")], |c, dir| {
            let folder = dir.join("project").join(folder);
            let agreed = Agreed { tool: tool.into(), command: words.into(), folder };
            let hook = Agrees(Mutex::new(vec![(json!({"command": command, "timeout": 5_000}), agreed)]), Arc::clone(&gave));
            c.settings = rules(c.settings.clone());
            c.plugins.push(Arc::new(Q(Mutex::new(Some(hook)))));
        })
        .await;
        s.go().await;
        let asked = s.user.asked.lock().unwrap().len();
        assert_eq!((asked == 1, s.there("made"), gave.lock().unwrap()[0].ran), (asks, is_there, is_there), "{command} {words} {tool} {folder}");
        // The agent itself is asked about it as ever, or refused.
        if is_there {
            std::fs::remove_file(s.dir.path().join("project/made")).unwrap();
            s.agent.go_on(&mut |_| {}).await.unwrap();
            assert!(!s.there("made") && s.user.asked.lock().unwrap().len() == 1);
        }
    }
}

/// The same for the agent itself, in a session whose plugin looks up what the user agreed to. Without that it asks, see above.
#[tokio::test]
async fn an_agent_runs_just_what_the_user_agreed_to_and_the_rules_count_more() {
    struct Knows(Agreed);
    impl Plugin for Knows {
        fn name(&self) -> &str {
            "knows"
        }
        fn register(&self, to: &mut Registry) -> std::io::Result<()> {
            let agreed = self.0.clone();
            // It says so of each command, and the guard looks whether it is the one.
            to.agreed(move |_, _| {
                let agreed = agreed.clone();
                Box::pin(async move { Some(agreed) })
            });
            Ok(())
        }
    }
    type Rules = fn(Settings) -> Settings;
    let plain: Rules = |s| s;
    let (deny, ask): (Rules, Rules) = (|s| s.deny("Bash(touch *)").unwrap(), |s| s.ask("Bash(touch *)").unwrap());
    let push = "git push --force origin main; touch made";
    let all: [(&str, &str, &str, &str, Rules, bool, bool); 9] = [
        ("touch made", "touch made", "Bash", ".", plain, false, true),
        ("touch made ", "touch made", "Bash", ".", plain, true, false),
        ("touch made; touch more", "touch made", "Bash", ".", plain, true, false),
        ("touch made", "touch *", "Bash", ".", plain, true, false),
        ("touch made", "touch made", "PowerShell", ".", plain, true, false),
        ("touch made", "touch made", "Bash", "..", plain, true, false),
        ("touch made", "touch made", "Bash", ".", deny, false, false),
        ("touch made", "touch made", "Bash", ".", ask, true, false),
        (push, push, "Bash", ".", plain, true, false),
    ];
    for (command, words, tool, folder, rules, asks, is_there) in all {
        let mut s = start(Ends::default(), vec![calls(&[bash(command)]), says("ok")], |c, dir| {
            let folder = dir.join("project").join(folder);
            c.settings = rules(c.settings.clone());
            c.plugins.push(Arc::new(Knows(Agreed { tool: tool.into(), command: words.into(), folder })));
        })
        .await;
        s.go().await;
        assert_eq!((s.user.asked.lock().unwrap().len() == 1, s.there("made")), (asks, is_there), "{command} {words} {tool} {folder}");
    }
}

/// An agent that only looks has the rules of the session, no way to change something, and nobody who is asked for it.
#[tokio::test]
async fn an_onlooker_only_reads_and_the_rules_hold_for_it() {
    #[derive(Clone)]
    struct Looks(Arc<Mutex<Option<misan_harness::plugin::Onlooker>>>);
    impl Plugin for Looks {
        fn name(&self) -> &str {
            "looks"
        }
        fn register(&self, to: &mut Registry) -> std::io::Result<()> {
            *self.0.lock().unwrap() = Some(to.onlooker());
            assert!(to.onlooker().start("x", vec![], 1).is_none(), "the session has not begun");
            to.deny("Read(closed.txt)");
            to.rule(|look| look.input["file_path"].as_str().filter(|p| p.contains("by-rule")).map(|_| "a plugin says no".into()));
            Ok(())
        }
    }
    let (looks, judge) = (Looks(Arc::default()), Arc::new(Fake::default()));
    let read = |p: &str| ("Read", json!({"file_path": p}));
    *judge.replies.lock().unwrap() = vec![
        calls(&[read("open.txt"), read("closed.txt"), read("by-rule.txt"), bash("touch made"), ("Write", json!({"file_path": "made", "content": "x"}))]),
        says("I looked."),
    ];
    let (l, own) = (looks.clone(), judge.clone());
    let mut s = start(Ends::default(), vec![says("done")], |c, dir| {
        ["open.txt", "closed.txt", "by-rule.txt"].iter().for_each(|f| std::fs::write(dir.join("project").join(f), format!("in {f}")).unwrap());
        c.judge = Some(own);
        c.plugins.push(Arc::new(l));
    })
    .await;
    let looker = looks.0.lock().unwrap().clone().unwrap();
    let mut agent = looker.start("You look.", vec![], 5).unwrap();
    assert_eq!(agent.say("Look.", &mut |_| {}).await.unwrap(), Ended::Answer("I looked.".into()));
    let Some(Message::Results(all)) = agent.messages().iter().find(|m| matches!(m, Message::Results(_))) else { panic!() };
    let texts: Vec<_> = all.iter().map(|r| (r.error, r.text.as_str())).collect();
    assert!(!texts[0].0 && texts[0].1.contains("in open.txt"), "{texts:?}");
    assert!(texts[1..].iter().all(|(error, _)| *error) && texts[2].1.contains("a plugin says no") && texts[3].1.contains("no tool called Bash"), "{texts:?}");
    assert!(!s.there("made") && s.user.asked.lock().unwrap().is_empty());
    // Once the session is gone, nobody can start one.
    s.go().await;
    drop((agent, s));
    assert!(looker.start("x", vec![], 1).is_none());
}
