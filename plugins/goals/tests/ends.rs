//! One agent works on a goal until it ends, in real sessions with a real guard. The model, the user and the proof are
//! stand-ins. The proof runs its command through the guard, and closes the goal in the database as the real one will.
#![cfg(unix)]

mod common;
#[path = "../../../crates/database/tests/common/mod.rs"]
mod line;
use common::*;
use futures::future::BoxFuture;
use line::{Between, COMMIT};
use misan_database::testing::{beside, Own};
use misan_database::{Database, Place};
use misan_harness::agent::Agent;
use misan_harness::guard::{Answer, Approver, Case, Choice, Question, Reviewer, Verdict};
use misan_harness::model::*;
use misan_harness::plugin::{Ending, Plugin, Registry};
use misan_harness::review::Review;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::json;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The system prompt, the tools and the messages of a request.
type Sent = (String, Vec<String>, Vec<Message>);
type Reacts = dyn Fn(&Request, usize) -> Result<Reply, ModelError> + Send + Sync;

/// Reacts to each request, which it gets with the number of those before it. It counts what it said that each took.
struct Does {
    react: Box<Reacts>,
    sent: Mutex<Vec<Sent>>,
    took: AtomicU64,
    slow: Duration,
}

impl Does {
    fn new(react: impl Fn(&Request, usize) -> Result<Reply, ModelError> + Send + Sync + 'static) -> Arc<Does> {
        Does::slow(Duration::ZERO, react)
    }
    fn slow(slow: Duration, react: impl Fn(&Request, usize) -> Result<Reply, ModelError> + Send + Sync + 'static) -> Arc<Does> {
        Arc::new(Does { react: Box::new(react), sent: Mutex::default(), took: AtomicU64::new(0), slow })
    }
    fn count(&self) -> usize {
        self.sent.lock().unwrap().len()
    }
    /// All that the model was told in its last request, as text.
    fn last(&self) -> String {
        format!("{:?}", self.sent.lock().unwrap().last().unwrap().2)
    }
}

impl Model for Does {
    fn name(&self) -> &str {
        "does"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let n = {
            let mut sent = self.sent.lock().unwrap();
            sent.push((r.system.into(), r.tools.iter().map(|t| format!("{} {}", t.name, t.schema)).collect(), r.messages.to_vec()));
            sent.len() - 1
        };
        Box::pin(async move {
            tokio::time::sleep(self.slow).await;
            let reply = (self.react)(&r, n)?;
            heard(&reply.text);
            self.took.fetch_add(reply.usage.input + reply.usage.output, SeqCst);
            Ok(reply)
        })
    }
}

fn took(input: u64, output: u64, r: Reply) -> Reply {
    Reply { usage: Usage { input, output, cached: None }, ..r }
}

fn bash(command: &str) -> Reply {
    calls(&[("Bash", json!({"command": command}))])
}

/// Gives always the same answer, after a while.
struct User {
    answer: Answer,
    after: Duration,
    asked: Mutex<Vec<Question>>,
}

impl User {
    fn new(answer: Answer) -> Arc<User> {
        Arc::new(User { answer, after: Duration::ZERO, asked: Mutex::default() })
    }
    fn commands(&self) -> Vec<String> {
        self.asked.lock().unwrap().iter().map(|q| q.input["command"].as_str().unwrap_or(&q.tool).to_string()).collect()
    }
}

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.asked.lock().unwrap().push(q.clone());
        Box::pin(async {
            tokio::time::sleep(self.after).await;
            self.answer.clone()
        })
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}

/// Stands in for the real proof: it runs the command of each open goal, and closes the goal if that worked.
struct Checks(Place, AtomicUsize);

impl Proves for Checks {
    fn looks<'a>(&'a self, task: &'a Task, turn: &'a Ending<'a>) -> BoxFuture<'a, Looked> {
        Box::pin(async move {
            self.1.fetch_add(1, SeqCst);
            let view = task.view().clone();
            let goals = tokio::task::spawn_blocking(move || view.graph().unwrap()).await.unwrap().nodes;
            for g in goals.iter().filter(|n| n.kind == Kind::Goal && n.state == State::Open) {
                let Some(Proof::Check { tool, command, .. }) = &g.proof else { return Looked::NeedsUser("Look at the goal.".into()) };
                let gave = turn.caller.as_ref().unwrap().call(tool, json!({"command": command})).await;
                if !gave.ran {
                    return Looked::NeedsUser(format!("The check needs your yes: {command}"));
                }
                if gave.error {
                    return Looked::Not(gave.text.into());
                }
                let (place, id) = (self.0.clone(), g.id);
                let close = move || try_sql(&place, &format!("UPDATE goal_nodes SET state = 'proven' WHERE id = {id}")).unwrap();
                tokio::task::spawn_blocking(close).await.unwrap();
            }
            Looked::Reached
        })
    }
}

/// Answers the same each time, whatever is true.
struct Answers(Looked);

impl Proves for Answers {
    fn looks<'a>(&'a self, _: &'a Task, _: &'a Ending<'a>) -> BoxFuture<'a, Looked> {
        Box::pin(async { self.0.clone() })
    }
}

struct S {
    dir: tempfile::TempDir,
    place: Place,
    goals: Goals,
    id: TaskId,
}

impl S {
    /// With a goal that is reached once this command works in the project.
    fn new(check: &str, budget: Budget) -> S {
        let (dir, place) = place();
        std::fs::create_dir(dir.path().join("p")).unwrap();
        let goals = open(&place);
        let proof = Proof::Check { tool: "Bash".into(), command: check.into(), time: Duration::from_secs(20) };
        let id = goals.add(&NewTask { goals: vec![("There is a file.".into(), proof)], budget, ..new("a file") }).unwrap();
        S { dir, place, goals, id }
    }
    fn task(&self) -> Task {
        self.goals.task(self.id, "user").unwrap().unwrap()
    }
    fn report(&self) -> Report {
        self.task().view().report().unwrap()
    }
    fn checks(&self) -> Arc<Checks> {
        Arc::new(Checks(self.place.clone(), AtomicUsize::new(0)))
    }
    fn mode(&self, proof: Arc<dyn Proves>) -> Mode {
        Mode::new(self.goals.start_next(1).unwrap().unwrap(), proof).unwrap().waits(vec![Duration::from_millis(10); 2])
    }
    fn config(&self, model: Arc<dyn Model>, user: Arc<dyn Approver>) -> Config {
        let mut c = Config::new(model, Settings::new(&self.dir.path().join("p")).unwrap(), user);
        c.skills.clear();
        c.options.retries = misan_harness::retry::Retries::none();
        c
    }
    async fn session(&self, mode: &Mode, model: Arc<dyn Model>, user: Arc<dyn Approver>, change: impl FnOnce(&mut Config)) -> Agent {
        let mut c = self.config(model, user);
        change(&mut c);
        session::start(mode.prepares(c)).await.unwrap()
    }
    /// Works to the end, with the proof that runs the check.
    async fn work(&self, model: Arc<dyn Model>, user: Arc<dyn Approver>) -> Report {
        let mode = self.mode(self.checks());
        let mut agent = self.session(&mode, model, user, |_| {}).await;
        mode.work(&mut agent, &mut |_| {}).await.unwrap()
    }
}

fn small(rounds: u32, tokens: u64, time: u64) -> Budget {
    Budget { rounds, tokens, time: Duration::from_secs(time) }
}

// The five ends of N10, criterion 3.1.

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_is_done_once_its_proof_passes() {
    let s = S::new("test -f made.txt", Budget::default());
    let model = Does::new(|_, n| Ok(match n {
        0 => says("It is done, all goals are proven."),
        1 => bash("touch made.txt"),
        _ => says("Now it is there."),
    }));
    let user = User::new(Answer::Yes);
    let r = s.work(model.clone(), user.clone()).await;
    assert_eq!((r.task.state, r.goals[0].state, r.task.used.rounds), (TaskState::Done, State::Proven, 2), "{r}");
    assert_eq!(r.said, "Now it is there.");
    // The first answer was only a word, and the proof sent the agent on. Each call asked, those of the check too.
    assert_eq!(user.commands(), ["test -f made.txt", "touch made.txt", "test -f made.txt"]);
    assert_eq!(model.count(), 3);
    assert_eq!(s.report(), r);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_is_blocked_after_three_checks_that_fail_in_the_same_way() {
    let s = S::new("echo still missing; exit 1", Budget::default());
    std::fs::write(s.dir.path().join("p/a.txt"), "x").unwrap();
    let model = Does::new(|_, n| Ok(if n % 2 == 0 { calls(&[("Read", json!({"file_path": "a.txt"}))]) } else { says("Done, I think.") }));
    let r = s.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::Blocked, 3), "{r}");
    assert!(r.task.why.contains("3 times") && r.task.why.contains("still missing"), "{}", r.task.why);
    // It got the output each time, beside the command itself at the start.
    assert!(model.last().matches("still missing").count() == 3 && model.last().contains("Left of the budget: 28 of 30 rounds"), "{}", model.last());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_needs_the_user_when_nobody_answers_and_nothing_else_is_left() {
    let s = S::new("test -f made.txt", Budget::default());
    s.goals.task(s.id, "user").unwrap().unwrap().add(&node("i", Kind::Item, "make it")).unwrap();
    let model = Does::new(|_, n| Ok(match n {
        0 => bash("touch made.txt"),
        // Other work, so it goes on.
        1 => calls(&[("Glob", json!({"pattern": "*"}))]),
        2 => says("The rest needs a yes."),
        3 => bash("touch other.txt"),
        _ => says("I can't go on."),
    }));
    let user = User::new(Answer::Nobody);
    let r = s.work(model.clone(), user.clone()).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::NeedsUser, 2), "{r}");
    assert!(r.task.why.contains("touch made.txt") && r.task.why.contains("touch other.txt"), "{}", r.task.why);
    assert!(model.last().contains("Nobody answered these questions, so do other work"), "{}", model.last());
    assert_eq!(std::fs::read_dir(s.dir.path().join("p")).unwrap().count(), 0, "a goal allows nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_ends_when_its_rounds_are_used_up() {
    let s = S::new("false", small(4, 2_000_000, 600));
    // It does something else each time, and the check fails in another way, so it is not blocked.
    let model = Does::new(|r, n| {
        let is_last = format!("{:?}", r.messages.last()).contains("limit of 0 steps");
        Ok(if is_last { says("Half of it is there.") } else if n % 2 == 0 { bash(&format!("echo {n}")) } else { says("next") })
    });
    let r = s.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.task.used.rounds, r.task.wrapped), (TaskState::OutOfBudget, 4, true), "{r}");
    assert_eq!((model.count(), r.said.as_str()), (9, "Half of it is there."));
    assert!(r.to_string().contains("What ran out: rounds."), "{r}");
}

/// The sub-agent takes nearly all of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_ends_when_its_tokens_are_used_up_with_those_of_helpers() {
    let budget = small(30, 100_000, 600);
    let s = S::new("false", budget);
    let is_helper = |r: &Request| r.messages.iter().any(|m| matches!(m, Message::User(t) | Message::Note(t) if t.contains("count the words")));
    let model = Does::new(move |r, n| {
        let size = |r: &Request| (format!("{:?}", r.messages).len() / 3) as u64;
        let reply = if is_helper(r) {
            took(20_000, 1_000, bash(&format!("echo {n}")))
        } else if n == 0 {
            took(size(r), 100, calls(&[("Agent", json!({"description": "count", "prompt": "count the words", "run_in_background": false}))]))
        } else {
            took(size(r), 100, says("It counted most of the words."))
        };
        Ok(reply)
    });
    let r = s.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::OutOfBudget, "{r}");
    let all = model.took.load(SeqCst);
    assert_eq!(r.task.used.tokens, all, "each token counts once");
    assert!(all > 80_000 && all <= budget.tokens + wrap_up_tokens(&budget), "{all}");
    assert_eq!(r.said, "It counted most of the words.");
    assert!(r.to_string().contains("What ran out: tokens."), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_ends_when_its_time_is_used_up_and_a_question_takes_none_of_it() {
    let budget = small(30, 2_000_000, 3);
    let s = S::new("true", budget);
    let model = Does::new(|r, n| Ok(match n {
        0 => bash("echo a"),
        1 => bash("sleep 60; touch late.txt"),
        _ => { assert!(format!("{:?}", r.messages).contains("budget for this goal is used up")); says("It takes too long.") }
    }));
    // The answers alone take longer than the budget.
    let user = Arc::new(User { answer: Answer::Yes, after: Duration::from_secs(2), asked: Mutex::default() });
    let begun = Instant::now();
    let r = s.work(model.clone(), user.clone()).await;
    let took = begun.elapsed();
    assert_eq!((r.task.state, r.said.as_str(), user.commands().len()), (TaskState::OutOfBudget, "It takes too long.", 2), "{r}");
    assert!(took >= Duration::from_secs(7) && took < Duration::from_secs(40), "{took:?}");
    assert!(r.task.used.time >= budget.time && r.task.used.time <= budget.time + Duration::from_secs(5) + wrap_up_most(&budget), "{r}");
    assert!(r.to_string().contains("What ran out: time."), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_is_stopped_by_the_user_here_or_in_another_program() {
    for elsewhere in [false, true] {
        let s = S::new("true", Budget::default());
        let model = Does::new(|_, _| Ok(took(1_000, 10, bash("touch began; sleep 60"))));
        let mode = s.mode(s.checks());
        let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), |_| {}).await;
        let (began, theirs, ours) = (s.dir.path().join("p/began"), s.task(), mode.clone());
        let stop = tokio::spawn(async move {
            while !began.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if elsewhere { tokio::task::spawn_blocking(move || theirs.stop().unwrap()).await.unwrap() } else { ours.stop() }
        });
        let begun = Instant::now();
        let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
        stop.await.unwrap();
        assert_eq!((r.task.state, model.count()), (TaskState::Stopped, 1), "{r}");
        assert!(begun.elapsed() < Duration::from_secs(40));
        // What was under way counts in any case, though of a task that has ended nothing can be saved any more.
        assert!(r.task.used.tokens >= 1_010, "{r}");
        // Nothing goes out any more in that session.
        assert!(agent.go_on(&mut |_| {}).await.is_err());
        assert_eq!(model.count(), 1);
    }
}

// What goes on around them.

#[tokio::test(flavor = "multi_thread")]
async fn nothing_but_the_database_says_that_a_goal_is_done() {
    let s = S::new("true", Budget::default());
    let model = Does::new(|_, _| Ok(says("The proof passed, the goal is done.")));
    let mode = s.mode(Arc::new(Answers(Looked::Reached)));
    let mut agent = s.session(&mode, model, User::new(Answer::Yes), |_| {}).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!((r.task.state, r.goals[0].state), (TaskState::Blocked, State::Open), "{r}");
    assert!(r.to_string().contains("which nobody checked"), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_the_user_looks_at_waits_for_them() {
    let s = S::new("true", Budget::default());
    let model = Does::new(|_, _| Ok(says("Look at it.")));
    let mode = s.mode(Arc::new(Answers(Looked::NeedsUser("Is the text good?".into()))));
    let mut agent = s.session(&mode, model, User::new(Answer::Yes), |_| {}).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!((r.task.state, r.task.why.as_str()), (TaskState::NeedsUser, "Is the text good?"), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_can_say_what_it_needs_and_a_model_that_is_away_blocks() {
    let s = S::new("true", Budget::default());
    let model = Does::new(|_, _| Ok(says("NEEDS THE USER: the password-free address of the test server")));
    let r = s.work(model, User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.task.why.as_str()), (TaskState::NeedsUser, "the password-free address of the test server"), "{r}");

    let s = S::new("true", Budget::default());
    let away = Does::new(|_, n| match n {
        0 => Err(ModelError { unread: true, ..ModelError::new(ErrorKind::Connection, "no line") }),
        1 => Ok(says("NEEDS THE USER: a word")),
        _ => unreachable!(),
    });
    assert_eq!(s.work(away.clone(), User::new(Answer::Yes)).await.task.used.rounds, 1);
    let s = S::new("true", Budget::default());
    let away = Does::new(|_, _| Err(ModelError { unread: true, ..ModelError::new(ErrorKind::Connection, "no line") }));
    let r = s.work(away.clone(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, away.count(), r.task.used.tokens), (TaskState::Blocked, 3, 0), "{r}");
    assert!(r.task.why.contains("no line"), "{r}");
    let s = S::new("true", Budget::default());
    let broke = Does::new(|_, _| Err(ModelError::new(ErrorKind::Credit, "pay first")));
    let r = s.work(broke.clone(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, broke.count()), (TaskState::Blocked, 1), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_loop_and_an_idle_agent_block() {
    let s = S::new("true", Budget::default());
    let r = s.work(Does::new(|_, _| Ok(bash("echo same"))), User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::Blocked && r.task.why.contains("loop guard"), "{r}");

    // With work left on its list, nobody looks at the proof.
    let s = S::new("true", Budget::default());
    s.task().add(&node("i", Kind::Item, "to do")).unwrap();
    let proof = s.checks();
    let mode = s.mode(proof.clone());
    let mut agent = s.session(&mode, Does::new(|_, _| Ok(says("Soon."))), User::new(Answer::Yes), |_| {}).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!((r.task.state, r.task.used.rounds, proof.1.load(SeqCst)), (TaskState::Blocked, 3, 0), "{r}");
}

/// The program is gone in the middle of a request. What the request may take counts, and the goal waits for the user.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_goes_on_after_a_crash_only_when_the_user_says_so_and_with_what_is_left() {
    let budget = small(5, 60_000, 600);
    let s = S::new("test -f made.txt", budget);
    let folder = s.dir.path().join("sessions");
    let store = || misan_testkit::store(&folder);
    let slow = Does::slow(Duration::from_millis(1), |_, n| Ok(took(21_000, 1_000, bash(&format!("echo {n}")))));
    let mode = s.mode(s.checks());
    let mut agent = s.session(&mode, slow.clone(), User::new(Answer::Yes), |c| c.store = Some(store())).await;
    {
        let mut deaf = |_: &str| {};
        let work = mode.work(&mut agent, &mut deaf);
        tokio::pin!(work);
        // Broken off while the second request is under way, or right after.
        while slow.count() < 2 {
            tokio::select! { r = &mut work => panic!("{r:?}"), () = tokio::time::sleep(Duration::from_millis(1)) => {} }
        }
    }
    drop((agent, mode));
    let again = open(&s.place);
    let task = again.task(s.id, "user").unwrap().unwrap();
    let r = task.view().report().unwrap();
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::Paused, 1), "{r}");
    assert!(r.task.used.tokens >= 22_000 + 8_192, "the one under way counts: {r}");
    assert!(again.start_next(9).unwrap().is_none(), "nobody asked the user");

    task.go_on().unwrap();
    let used = r.task.used.tokens;
    let model = Does::new(|_, _| Ok(took(1_000, 10, says("I made nothing."))));
    let mode = Mode::new(again.start_next(1).unwrap().unwrap(), s.checks()).unwrap();
    let resume = r.session.clone();
    let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), |c| (c.store, c.resume) = (Some(store()), resume)).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert!(model.last().contains("The user says to go on with this goal") && model.last().contains("echo 0"), "{}", model.last());
    assert_eq!(r.task.used.tokens, used + model.took.load(SeqCst), "{r}");
    assert!(r.task.used.tokens <= budget.tokens + wrap_up_tokens(&budget));
    assert_eq!(s.report().session, Some(agent.address().session().to_string()));
}

/// Only the user allows more, and there is no second wrap-up for the same budget.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_used_up_its_budget_needs_a_higher_one() {
    let s = S::new("test -f made.txt", small(1, 2_000_000, 600));
    let model = Does::new(|_, n| Ok(says(&format!("word {n}"))));
    assert_eq!(s.work(model.clone(), User::new(Answer::Yes)).await.task.state, TaskState::OutOfBudget);
    assert_eq!(model.count(), 2);
    assert!(s.task().set_budget(&Budget::default()).is_err(), "it has ended");
    s.task().go_on().unwrap();
    let r = s.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, model.count()), (TaskState::OutOfBudget, 2), "{r}");
    assert!(s.task().go_on_with(&small(0, 1, 1)).is_err());
    s.task().go_on_with(&small(3, 2_000_000, 600)).unwrap();
    assert_eq!((s.report().task.budget.rounds, s.report().task.wrapped), (3, false));
    let maker = Does::new(|_, n| Ok(if n == 0 { bash("touch made.txt") } else { says("There.") }));
    let r = s.work(maker, User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::Done, 2), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_keeps_the_goal_and_a_budget_that_the_user_changes_holds_at_once() {
    let s = S::new("test -f made.txt", Budget::default());
    let mode = s.mode(s.checks());
    let (theirs, ours, db) = (s.task(), mode.clone(), Mutex::new(false));
    let model = Does::new(move |_, n| {
        if n == 1 {
            theirs.set_budget(&small(30, 10_000, 7200)).unwrap();
            *db.lock().unwrap() = true;
        }
        Ok(took(5_000, 10, bash(&format!("echo {n}"))))
    });
    let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), |_| {}).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!(r.task.state, TaskState::OutOfBudget, "{r}");
    assert!(r.task.used.tokens <= 10_000 + wrap_up_tokens(&r.task.budget), "{r}");
    drop((agent, mode, ours));

    let s = S::new("test -f made.txt", Budget::default());
    let mode = s.mode(s.checks());
    let ours = mode.clone();
    let model = Does::new(move |_, _| {
        ours.pause();
        Ok(bash("sleep 60"))
    });
    let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), |_| {}).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!((r.task.state, model.count()), (TaskState::Paused, 1), "{r}");
}

/// R1 and R4: the goal neither allows a call nor changes the start of the prompt or the tools.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_approves_nothing_and_leaves_the_prompt_as_it_is() {
    let s = S::new("touch checked.txt", Budget::default());
    let model = Does::new(|_, n| Ok(if n == 0 { bash("touch made.txt") } else { says("NEEDS THE USER: a yes") }));
    let user = User::new(Answer::No);
    s.work(model.clone(), user.clone()).await;
    assert_eq!(user.commands(), ["touch made.txt"]);
    let plain = Does::new(|_, _| Ok(says("hi")));
    let mut agent = session::start(s.config(plain.clone(), user.clone())).await.unwrap();
    agent.say("hi", &mut |_| {}).await.unwrap();
    let start = |m: &Does| m.sent.lock().unwrap().iter().map(|(system, tools, _)| (system.clone(), tools.clone())).collect::<Vec<_>>();
    assert!(start(&model).iter().all(|a| *a == start(&plain)[0]));
    // What the goal says is no word of the user.
    assert!(model.sent.lock().unwrap().iter().all(|(_, _, m)| !m.iter().any(|m| matches!(m, Message::User(_)))));

    // The command of the check asks as well, and with a no it does not run.
    let s = S::new("touch checked.txt", Budget::default());
    let user = User::new(Answer::No);
    let r = s.work(Does::new(|_, _| Ok(says("Done."))), user.clone()).await;
    assert_eq!((r.task.state, user.commands()), (TaskState::NeedsUser, vec!["touch checked.txt".to_string()]), "{r}");
    assert!(!s.dir.path().join("p/checked.txt").exists());
}

/// Many sub-agents at once, each with a request that alone would fit.
#[tokio::test(flavor = "multi_thread")]
async fn agents_that_ask_at_the_same_time_do_not_pass_the_budget_together() {
    let budget = small(30, 100_000, 600);
    let s = S::new("true", budget);
    let model = Does::slow(Duration::from_millis(50), move |r, n| {
        let is_helper = r.messages.iter().any(|m| matches!(m, Message::User(t) | Message::Note(t) if t.contains("count the words")));
        if is_helper {
            // The longest reply that it may give.
            let most = r.max_output.map_or(30_000, u64::from).min(30_000);
            return Ok(took(5_000, most, calls(&[("Glob", json!({"pattern": format!("{n}*")}))])));
        }
        let one = ("Agent", json!({"description": "count", "prompt": "count the words", "run_in_background": true}));
        Ok(took(3_000, 100, if n == 0 { calls(&vec![one; 6]) } else { says("They count.") }))
    });
    let r = s.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::OutOfBudget, "{r}");
    assert_eq!(r.task.used.tokens, model.took.load(SeqCst));
    assert!(r.task.used.tokens <= budget.tokens + wrap_up_tokens(&budget), "{r}");
}

/// Those of a reviewer, and what a service doesn't count.
#[tokio::test(flavor = "multi_thread")]
async fn helper_models_count_and_so_does_a_service_that_says_nothing() {
    let s = S::new("test -f made.txt", small(30, 100_000, 600));
    let model = Does::new(|_, n| Ok(took(100, 10, if n == 0 { bash("touch made.txt") } else { says("There.") })));
    let judge = Does::new(|_, _| Ok(took(7_000, 11, says(r#"{"verdict": "allow", "reason": "fine"}"#))));
    let mode = s.mode(s.checks());
    let of = judge.clone();
    let mut agent = s.session(&mode, model.clone(), User::new(Answer::No), |c| c.review = Some(Review::By(of))).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!((r.task.state, r.task.used.tokens), (TaskState::Done, model.took.load(SeqCst) + judge.took.load(SeqCst)), "{r}");
    assert!(judge.count() >= 1);

    let s = S::new("false", small(30, 40_000, 600));
    let silent = Does::new(|_, n| Ok(Reply { text: "word ".repeat(2_000), ..bash(&format!("echo {n}")) }));
    let r = s.work(silent.clone(), User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::OutOfBudget, "{r}");
    assert!(silent.count() < 20 && r.task.used.tokens <= 60_000, "{r}");
}

/// A reviewer that brings its own model can't be counted before it asks. Once nothing is left, it isn't asked any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_reviewer_of_the_program_is_not_asked_past_the_budget() {
    struct Allows(AtomicUsize);
    impl Reviewer for Allows {
        fn review<'a>(&'a self, _: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
            self.0.fetch_add(1, SeqCst);
            Box::pin(async { Some(Verdict::Allow) })
        }
    }
    let s = S::new("false", small(30, 30_000, 600));
    let model = Does::new(|_, n| Ok(took(3_000, if n == 1 { 40_000 } else { 10 }, bash(&format!("echo {n}")))));
    let (reviewer, user) = (Arc::new(Allows(AtomicUsize::new(0))), User::new(Answer::Nobody));
    let mode = s.mode(s.checks());
    let of = reviewer.clone();
    let mut agent = s.session(&mode, model.clone(), user.clone(), |c| c.reviewer = Some(of)).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!((r.task.state, reviewer.0.load(SeqCst), user.commands()), (TaskState::OutOfBudget, 1, vec!["echo 1".to_string()]), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_goal_and_a_key_in_a_reason() {
    let (dir, place) = place();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    let goals = open(&place);
    let look = Proof::Look;
    let all = (0..40).map(|i| (format!("Goal number {i} {}", "ü\u{0}\"{}\n".repeat(20_000)), look.clone())).collect();
    let id = goals.add(&NewTask { goals: all, budget: Budget::default(), ..new(&"t\u{202e}".repeat(500)[..200]) }).unwrap();
    let s = S { dir, place, goals, id };
    let key = format!("sk-ant-api03-{}", "aB3dE5gH7jK9".repeat(8));
    let text = format!("NEEDS THE USER: {} {key}", "x".repeat(1_480));
    let model = Does::new(move |_, _| Ok(says(&text)));
    let r = s.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::NeedsUser);
    // The whole is shown to the user, and the model hears what is missing.
    assert!(model.last().len() < 80_000 && model.last().contains("are not shown here"), "{}", model.last().len());
    let kept: String = misan_database::testing::ask(&s.place, "SELECT words FROM goal_events UNION ALL SELECT why FROM goal_tasks").concat();
    assert!(!kept.contains("aB3dE5g") && !r.to_string().contains("aB3dE5g"), "{kept}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_was_not_made_for_the_goal_does_not_work_on_it() {
    let s = S::new("true", Budget::default());
    let model = Does::new(|_, _| Ok(says("hi")));
    let mode = s.mode(s.checks());
    let mut agent = session::start(s.config(model.clone(), User::new(Answer::Yes))).await.unwrap();
    assert!(mode.work(&mut agent, &mut |_| {}).await.is_err());
    assert_eq!(model.count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_another_program_took_over_is_left_alone() {
    let s = S::new("true", Budget::default());
    let (place, model) = (s.place.clone(), Does::new(|_, n| Ok(took(100, 10, bash(&format!("echo {n}"))))));
    let mode = s.mode(s.checks());
    // Another program takes the task over while the line is gone.
    let (id, db) = (s.id, Database::open(place.clone()).unwrap());
    let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), move |c| {
        c.plugins.push(Arc::new(Takes { place, id, db, held: Arc::default() }));
    }).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    // The report shows the task as it is there, and nothing of ours was written into it since.
    assert_eq!((r.task.state, model.count(), r.said.as_str()), (TaskState::Running, 1, ""), "{r}");
}

/// The line breaks in the middle of the work. No model is asked until it is back, and then the work goes on with the right sum.
#[tokio::test(flavor = "multi_thread")]
async fn work_waits_for_a_database_that_is_away() {
    let own = Own::new("goals-away");
    let between = Between::new(own.port());
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    let place = Place::named(&own.address(between.port)).unwrap();
    let goals = open(&place);
    let proof = Proof::Check { tool: "Bash".into(), command: "test -f made.txt".into(), time: Duration::from_secs(20) };
    let id = goals.add(&NewTask { goals: vec![("There is a file.".into(), proof)], ..new("a file") }).unwrap();
    let s = S { dir, place: own.place(), goals, id };
    let (paused, swallow) = (between.paused.clone(), between.swallow.clone());
    let model = Does::new(move |_, n| {
        if n == 0 {
            paused.store(true, SeqCst);
            *swallow.lock().unwrap() = Some(COMMIT);
        }
        Ok(took(1_000, 10, if n == 0 { bash("touch made.txt") } else { says("There.") }))
    });
    let mode = s.mode(s.checks()).waits(vec![Duration::from_millis(300); 100]);
    let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), |_| {}).await;
    let (paused, asked) = (between.paused.clone(), model.clone());
    let back = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let count = asked.count();
        paused.store(false, SeqCst);
        count
    });
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!(back.await.unwrap(), 1, "nothing goes out that can't be saved");
    assert_eq!((r.task.state, r.task.used.tokens), (TaskState::Done, 2_020), "{r}");
}

/// The program is gone while the agent wraps up. There is no second one.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_in_the_wrap_up_brings_no_other_one() {
    let s = S::new("false", small(1, 2_000_000, 600));
    let model = Does::slow(Duration::from_millis(200), |_, _| Ok(took(1_000, 10, says("Not yet."))));
    let mode = s.mode(s.checks());
    let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), |_| {}).await;
    {
        let mut deaf = |_: &str| {};
        let work = mode.work(&mut agent, &mut deaf);
        tokio::pin!(work);
        while model.count() < 2 {
            tokio::select! { r = &mut work => panic!("{r:?}"), () = tokio::time::sleep(Duration::from_millis(5)) => {} }
        }
    }
    drop((agent, mode));
    let goals = open(&s.place);
    assert_eq!(s.report().task.state, TaskState::Paused);
    drop(goals);
    s.task().go_on().unwrap();
    let r = s.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, model.count()), (TaskState::OutOfBudget, 2), "{r}");
}

/// An agent that waits for its helpers is at work, and they stop with the goal.
#[tokio::test(flavor = "multi_thread")]
async fn helpers_in_the_background_are_waited_for_and_end_with_the_goal() {
    let s = S::new("test -f made.txt", Budget::default());
    let task = |what: &str| ("Agent", json!({"description": what, "prompt": format!("helper: {what}"), "run_in_background": true}));
    let model = Does::new(move |r, _| {
        let text = |m: &Message| matches!(m, Message::User(t) | Message::Note(t) if t.contains("helper: ") && !t.contains("Goal 1"));
        if r.messages.iter().any(text) {
            let has_called = r.messages.iter().any(|m| matches!(m, Message::Results(_)));
            let is_last = format!("{:?}", r.messages).contains("helper: last");
            return Ok(if has_called { says("finished") } else { bash(if is_last { "sleep 1; touch made.txt" } else { "sleep 0.3" }) });
        }
        let has_called = r.messages.iter().any(|m| matches!(m, Message::Results(_)));
        Ok(if has_called { says("I wait.") } else { calls(&[task("a"), task("b"), task("c"), task("last")]) })
    });
    let proof = s.checks();
    let mode = s.mode(proof.clone());
    let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), |_| {}).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!((r.task.state, proof.1.load(SeqCst)), (TaskState::Done, 1), "{r}");

    let s = S::new("true", Budget::default());
    let model = Does::new(move |r, _| {
        let text = |m: &Message| matches!(m, Message::User(t) | Message::Note(t) if t.contains("helper: ") && !t.contains("Goal 1"));
        if r.messages.iter().any(text) {
            return Ok(bash("sleep 2; touch late.txt"));
        }
        let has_called = r.messages.iter().any(|m| matches!(m, Message::Results(_)));
        Ok(if has_called { says("NEEDS THE USER: a word") } else { calls(&[task("a")]) })
    });
    let r = s.work(model, User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::NeedsUser, "{r}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!s.dir.path().join("p/late.txt").exists());
}

/// Cuts the line once a call ran, and takes the lock of the task.
struct Takes {
    place: Place,
    id: TaskId,
    db: Database,
    held: Arc<Mutex<Option<misan_database::Held>>>,
}

impl Plugin for Takes {
    fn name(&self) -> &str {
        "takes"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        let (place, id, db, held) = (self.place.clone(), self.id, self.db.clone(), self.held.clone());
        to.rule(move |_| {
            let (place, db, held) = (place.clone(), db.clone(), held.clone());
            let take = move || {
                let mut held = held.lock().unwrap();
                while held.is_none() {
                    beside(&place, "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND pid <> pg_backend_pid()");
                    *held = db.hold(&format!("goal {id}")).unwrap();
                }
            };
            std::thread::spawn(take).join().unwrap();
            None
        });
        Ok(())
    }
}

#[test]
fn the_budget_is_shown_whenever_a_goal_is_set() {
    assert_eq!(Budget::default(), small(30, 2_000_000, 7_200));
    let s = S::new("cargo test", Budget::default());
    let text = s.report().to_string();
    assert!(text.contains("Budget: 30 rounds, 2,000,000 tokens, 2 h.") && text.contains("cargo test"), "{text}");
    for b in [small(1, 999, 59), small(1, 1_000, 3_661)] {
        assert!([("1 round, 999 tokens, 59 s"), ("1 round, 1,000 tokens, 1 h 1 min 1 s")].contains(&b.to_string().as_str()), "{b}");
    }
}

/// The user needs longer for the question of a check than a hook has otherwise, and longer than the budget.
#[tokio::test(flavor = "multi_thread")]
async fn the_question_of_a_check_waits_for_the_user() {
    let s = S::new("true", small(30, 2_000_000, 5));
    let user = Arc::new(User { answer: Answer::Yes, after: Duration::from_secs(11), asked: Mutex::default() });
    let r = s.work(Does::new(|_, _| Ok(says("Done."))), user).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::Done, 1), "{r}");
    assert!(r.task.used.time <= Duration::from_secs(5), "{r}");
}

/// A proof that breaks, or never comes to an end, closes nothing and stops nobody for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_breaks_or_hangs_closes_nothing() {
    struct Breaks(bool);
    impl Proves for Breaks {
        fn looks<'a>(&'a self, _: &'a Task, _: &'a Ending<'a>) -> BoxFuture<'a, Looked> {
            assert!(self.0, "as the test wants");
            Box::pin(std::future::pending())
        }
    }
    for (hangs, state) in [(false, TaskState::Blocked), (true, TaskState::OutOfBudget)] {
        let s = S::new("true", small(30, 2_000_000, 2));
        let mode = s.mode(Arc::new(Breaks(hangs)));
        let mut agent = s.session(&mode, Does::new(|_, _| Ok(says("Done."))), User::new(Answer::Yes), |_| {}).await;
        let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
        assert_eq!((r.task.state, r.goals[0].state), (state, State::Open), "{r}");
    }
}

/// Whether this is a request of a sub-agent of these tests.
fn is_helper(r: &Request) -> bool {
    r.messages.iter().any(|m| matches!(m, Message::User(t) | Message::Note(t) if t.contains("helper: ") && !t.contains("Goal 1")))
}

fn helper(what: &str) -> Reply {
    calls(&[("Agent", json!({"description": "help", "prompt": format!("helper: {what}"), "run_in_background": true}))])
}

fn in_background(command: &str) -> Reply {
    calls(&[("Bash", json!({"command": command, "run_in_background": true}))])
}

/// A user who thinks for long about one question must not stop the time while another agent works.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_of_a_helper_stops_the_time_only_while_nobody_works() {
    // By asking models, and by running commands that nobody is asked about.
    for by_commands in [false, true] {
        let s = S::new("false", small(30, 2_000_000, 3));
        let model = Does::slow(Duration::from_millis(if by_commands { 0 } else { 200 }), move |r, n| Ok(match n {
            0 => helper("ask"),
            _ if is_helper(r) => bash("touch helper.txt"),
            _ if by_commands => bash(&format!("sleep 1.{n}")),
            _ => calls(&[("Glob", json!({"pattern": format!("{n}*")}))]),
        }));
        let user = Arc::new(User { answer: Answer::Yes, after: Duration::from_secs(60), asked: Mutex::default() });
        let mode = s.mode(s.checks());
        let mut agent = s.session(&mode, model, user.clone(), |c| {
            let project = s.dir.path().join("p");
            c.settings = Settings::new(&project).unwrap().allow("Bash(sleep *)").unwrap();
        }).await;
        let begun = Instant::now();
        let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
        assert_eq!((r.task.state, user.commands()), (TaskState::OutOfBudget, vec!["touch helper.txt".to_string()]), "{r}");
        assert!(begun.elapsed() < Duration::from_secs(25), "{by_commands} {:?}\n{r}", begun.elapsed());
    }

    // The main agent waits for the helper, or for its own question behind that of the helper.
    for asks_too in [false, true] {
        let s = S::new("true", small(30, 2_000_000, 4));
        let model = Does::new(move |r, n| Ok(match n {
            0 => helper("ask"),
            _ if is_helper(r) => if format!("{:?}", r.messages).contains("Results") { says("finished") } else { bash("touch helper.txt") },
            _ if asks_too && !format!("{:?}", r.messages).contains("touch own.txt") => bash("touch own.txt"),
            _ => says("I wait."),
        }));
        let user = Arc::new(User { answer: Answer::Yes, after: Duration::from_secs(5), asked: Mutex::default() });
        let r = s.work(model, user).await;
        assert_eq!(r.task.state, TaskState::Done, "{r}");
        assert!(r.task.used.time <= Duration::from_secs(3), "{r}");
    }
}

/// The notice about the command is what the agent was told to wait for.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_in_the_background_is_waited_for_but_not_for_ever() {
    // The agent only waits, or looks now and then, with calls that count as a change or not.
    for looks in ["", "Read", "Bash"] {
        let s = S::new("test -f made.txt", Budget::default());
        std::fs::write(s.dir.path().join("p/a.txt"), "x").unwrap();
        let model = Does::new(move |r, n| Ok(match (looks, r.messages.last()) {
            _ if n == 0 => in_background("sleep 3; touch made.txt"),
            ("Read", Some(Message::Note(_))) => calls(&[("Read", json!({"file_path": "a.txt"}))]),
            ("Bash", Some(Message::Note(_))) => bash(&format!("echo {n}")),
            _ => says("I wait for its news."),
        }));
        let r = s.work(model.clone(), User::new(Answer::Yes)).await;
        assert_eq!((r.task.state, r.runs.len()), (TaskState::Done, 0), "{looks} {r}");
        assert!(r.task.used.rounds <= 8 && model.last().contains("ended with exit code 0"), "{looks} {r}");
    }

    // One that never ends. The goal ends all the same, and says what goes on.
    let s = S::new("test -f made.txt", small(30, 2_000_000, 8));
    let model = Does::new(|_, n| Ok(if n == 0 { in_background("sleep 300") } else { says("I wait for its news.") }));
    let r = s.work(model.clone(), User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::Blocked && r.task.used.time >= Duration::from_secs(2), "{r}");
    assert!(model.last().contains("nothing came from it") && r.to_string().contains("Still running: sleep 300"), "{}\n{r}", model.last());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_work_item_that_keeps_the_proof_back_is_named() {
    let s = S::new("true", Budget::default());
    let item = s.task().add(&node("i", Kind::Item, "to do")).unwrap();
    let model = Does::new(|_, _| Ok(says("Done.")));
    let r = s.work(model.clone(), User::new(Answer::Yes)).await;
    let why = format!("The proof was not looked at, since work items are still open: {item}.");
    assert!(r.task.state == TaskState::Blocked && r.task.why.contains(&why), "{r}");
    assert_eq!(model.last().matches(&why).count(), 2, "{}", model.last());
    assert!(model.last().contains("When you stop and no work item is open"), "{}", model.last());
}

/// The last call can have done what was missing, but a proof only runs when the agent stops by itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_ended_without_a_last_look_says_so() {
    let note = "The proof was not looked at after the last work";
    let s = S::new("test -f made.txt", small(30, 40_000, 600));
    let model = Does::new(|_, n| Ok(if n == 0 { took(30_000, 100, bash("touch made.txt")) } else { says("It is there.") }));
    let proof = s.checks();
    let mode = s.mode(proof.clone());
    let mut agent = s.session(&mode, model, User::new(Answer::Yes), |_| {}).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!((r.task.state, proof.1.load(SeqCst)), (TaskState::OutOfBudget, 0), "{r}");
    assert!(r.to_string().contains(note) && s.report().to_string().contains(note), "{r}");

    // The same if the model is away right after.
    let s = S::new("test -f made.txt", Budget::default());
    let model = Does::new(|_, n| if n == 0 { Ok(bash("touch made.txt")) } else { Err(ModelError::new(ErrorKind::Credit, "pay first")) });
    let r = s.work(model, User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::Blocked && r.task.why.contains("pay first") && r.task.why.contains(note), "{r}");

    // And not if it was looked at.
    let s = S::new("test -f made.txt", small(1, 2_000_000, 600));
    let r = s.work(Does::new(|_, _| Ok(says("Done."))), User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::OutOfBudget && !r.to_string().contains(note), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_in_the_wrap_up_is_a_stop() {
    for elsewhere in [false, true] {
        let s = S::new("false", small(1, 2_000_000, 600));
        let mode = s.mode(s.checks());
        let (theirs, ours) = (s.task(), mode.clone());
        let model = Does::slow(Duration::from_millis(300), move |_, n| {
            match (n, elsewhere) {
                (1, true) => theirs.stop().unwrap(),
                (1, false) => ours.stop(),
                _ => {}
            }
            Ok(says("Not yet."))
        });
        let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), |_| {}).await;
        let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
        assert_eq!((r.task.state, model.count()), (TaskState::Stopped, 2), "{elsewhere} {r}");
    }
}

/// Also in the middle of a turn, which can be long, and the dropped goal isn't carried on.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_hears_that_the_user_dropped_a_goal() {
    for is_long in [false, true] {
        let (dir, place) = place();
        std::fs::create_dir(dir.path().join("p")).unwrap();
        let goals = open(&place);
        let one = |text: &str| (text.to_string(), Proof::Check { tool: "Bash".into(), command: "false".into(), time: LONG });
        let id = goals.add(&NewTask { goals: vec![one("Keep this."), one("Give this up.")], ..new("two") }).unwrap();
        let s = S { dir, place, goals, id };
        let gone = s.report().goals[1].id;
        let theirs = s.task();
        let model = Does::slow(Duration::from_millis(500), move |r, n| {
            if n == 0 {
                theirs.drop_goal(gone, "").unwrap();
            }
            let told = format!("{:?}", r.messages).contains(&format!("The user dropped goal {gone}"));
            Ok(if told || n > 25 {
                says("NEEDS THE USER: a word")
            } else if is_long {
                calls(&[("Glob", json!({"pattern": format!("{n}*")}))])
            } else {
                says("On it.")
            })
        });
        let mode = s.mode(s.checks());
        let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), |_| {}).await;
        let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
        assert_eq!(r.task.used.rounds, if is_long { 1 } else { 2 }, "{r}");
        assert_eq!(model.last().matches(&format!("The user dropped goal {gone}")).count(), 1, "{}", model.last());
    }

    // Once the conversation was summed up, only the goals that are left are told again.
    let (dir, place) = place();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    let goals = open(&place);
    let one = |text: &str| (text.to_string(), Proof::Check { tool: "Bash".into(), command: "false".into(), time: LONG });
    let id = goals.add(&NewTask { goals: vec![one("Keep this."), one("Give this up.")], ..new("two") }).unwrap();
    let s = S { dir, place, goals, id };
    let (gone, theirs) = (s.report().goals[1].id, s.task());
    let model = Does::new(move |_, n| {
        if n == 0 {
            theirs.drop_goal(gone, "").unwrap();
        }
        Ok(says(&format!("On it, {n}.")))
    });
    let mode = s.mode(s.checks());
    let mut agent = s.session(&mode, model.clone(), User::new(Answer::Yes), |c| c.options.compact_at = Some(1)).await;
    mode.work(&mut agent, &mut |_| {}).await.unwrap();
    let last = model.last();
    let (_, carried) = last.rsplit_once("only its proof closes it").unwrap_or_else(|| panic!("nothing was carried: {last}"));
    assert!(carried.contains("Keep this.") && !carried.contains("Give this up."), "{carried}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_hears_that_its_reply_was_cut_off() {
    let s = S::new("test -f made.txt", Budget::default());
    let model = Does::new(|_, n| Ok(match n {
        0 => Reply { stop: Stop::MaxTokens, ..says("A long story") },
        1 => bash("touch made.txt"),
        _ => says("There."),
    }));
    let r = s.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    assert!(model.last().contains("so work in smaller steps"), "{}", model.last());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_time_before_a_restart_counts() {
    let s = S::new("false", small(30, 2_000_000, 6));
    let mode = s.mode(s.checks());
    let mut agent = s.session(&mode, Does::new(|_, _| Ok(bash("touch began; sleep 60"))), User::new(Answer::Yes), |_| {}).await;
    let (ours, began) = (mode.clone(), Instant::now());
    let pause = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(4)).await;
        ours.pause();
    });
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    pause.await.unwrap();
    assert!(r.task.state == TaskState::Paused && r.task.used.time >= Duration::from_secs(4), "{:?} {r}", began.elapsed());
    drop((agent, mode));

    s.task().go_on().unwrap();
    let begun = Instant::now();
    let model = Does::new(|r, _| {
        let is_last = format!("{:?}", r.messages).contains("budget for this goal is used up");
        Ok(if is_last { says("Not there yet.") } else { bash("sleep 60") })
    });
    let r = s.work(model, User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::OutOfBudget && r.task.used.time >= Duration::from_secs(6), "{r}");
    // Two seconds were left. With all six, no computer would be this quick.
    assert!(begun.elapsed() < Duration::from_secs(6), "{:?}", begun.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrap_up_that_hangs_is_cut_off() {
    let budget = small(1, 2_000_000, 10);
    let s = S::new("false", budget);
    struct Hangs(AtomicUsize);
    impl Model for Hangs {
        fn name(&self) -> &str {
            "hangs"
        }
        fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            let is_first = self.0.fetch_add(1, SeqCst) == 0;
            Box::pin(async move { if is_first { Ok(says("Not yet.")) } else { std::future::pending().await } })
        }
    }
    let model = Arc::new(Hangs(AtomicUsize::new(0)));
    let r = tokio::time::timeout(Duration::from_secs(60), s.work(model.clone(), User::new(Answer::Yes))).await.unwrap();
    assert_eq!(r.task.state, TaskState::OutOfBudget, "{r}");
    assert!(model.0.load(SeqCst) >= 2 && r.task.used.time <= budget.time + wrap_up_most(&budget), "{r}");
}
