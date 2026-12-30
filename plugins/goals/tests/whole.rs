//! Goal mode with all that belongs to it, as a program gets it with one call: the tools, the limits, the saved calls, the frozen
//! files, the real proof and the budget. Only the model and the user are made up.
#![cfg(unix)]

mod common;
#[path = "common/working.rs"]
mod working;
use common::*;
use misan_database::testing::beside;
use misan_database::Place;
use misan_harness::agent::{Agent, Event, Listener};
use misan_harness::guard::{Answer, Approver};
use misan_harness::model::*;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use working::*;

const TEST: &str = "bash tests/run.sh";

struct W {
    dir: tempfile::TempDir,
    place: Place,
    goals: Goals,
    id: TaskId,
    /// What the user was told, with what a program gets beside it.
    told: Arc<Mutex<Vec<(String, Value)>>>,
}

/// A project with a test that wants the word `right`.
fn fill(p: &Path) {
    for d in ["tests", "src/api"] {
        std::fs::create_dir_all(p.join(d)).unwrap();
    }
    std::fs::write(p.join("tests/run.sh"), "grep -q right src/a.txt || { echo '1 test failed: a.txt is wrong'; exit 1; }\n").unwrap();
    std::fs::write(p.join("src/a.txt"), "wrong\n").unwrap();
    std::fs::write(p.join("src/api/b.txt"), "old\n").unwrap();
}

fn check(command: &str) -> Proof {
    Proof::Check { tool: "Bash".into(), command: command.into(), time: Duration::from_secs(20) }
}

fn one(tool: &str, input: Value) -> Reply {
    calls(&[(tool, input)])
}

fn read(path: &str) -> Reply {
    one("Read", json!({"file_path": path}))
}

fn in_background(command: &str) -> Reply {
    one("Bash", json!({"command": command, "run_in_background": true}))
}

/// Taken out once it is used, since the task stays with the program as long as anyone has the mode, also a made-up model.
fn pause_once(mode: &Mode) -> impl Fn() + Send + Sync + 'static {
    let mode = Mutex::new(Some(mode.clone()));
    move || mode.lock().unwrap().take().into_iter().for_each(|m| m.pause())
}

/// What the last call of the agent brought.
fn result(r: &Request) -> String {
    let last = r.messages.iter().rev().find_map(|m| if let Message::Results(all) = m { all.last() } else { None });
    last.map(|r| r.text.clone()).unwrap_or_default()
}

impl W {
    fn new(goals_of_it: &[(&str, Proof)], frozen: &[&str]) -> W {
        W::with(goals_of_it, frozen, Budget::default(), |_| {})
    }

    fn with(goals_of_it: &[(&str, Proof)], frozen: &[&str], budget: Budget, more: impl FnOnce(&Path)) -> W {
        let (dir, place) = place();
        let project = dir.path().join("p");
        fill(&project);
        more(&project);
        let goals = open(&place);
        let wanted = goals_of_it.iter().map(|(t, p)| (t.to_string(), p.clone())).collect();
        let (project, frozen) = (project.to_str().unwrap().into(), frozen.iter().map(PathBuf::from).collect());
        let id = goals.add(&NewTask { project, frozen, goals: wanted, budget, ..new("The task") }).unwrap();
        W { dir, place, goals, id, told: Arc::default() }
    }

    fn project(&self) -> PathBuf {
        self.dir.path().join("p")
    }

    fn task(&self) -> Task {
        self.goals.task(self.id, "user").unwrap().unwrap()
    }

    fn mode(&self) -> Mode {
        self.goals.mode(self.goals.start_next(1).unwrap().unwrap()).unwrap()
    }

    async fn session(&self, mode: &Mode, model: Arc<dyn Model>, user: Arc<dyn Approver>) -> Agent {
        self.session_with(mode, model, user, |_| {}).await
    }

    async fn session_with(&self, mode: &Mode, model: Arc<dyn Model>, user: Arc<dyn Approver>, change: impl FnOnce(&mut Config)) -> Agent {
        let mut c = Config::new(model, Settings::new(&self.project()).unwrap(), user);
        c.skills.clear();
        c.options.retries = misan_harness::retry::Retries::none();
        c.judge = Some(Judges::agrees());
        let told = self.told.clone();
        c.options.events = Some(Listener::new(move |e| {
            if let Event::Plugin { text, data, .. } = e {
                told.lock().unwrap().push((text.clone(), data.clone()));
            }
        }));
        change(&mut c);
        session::start(mode.prepares(c)).await.unwrap()
    }

    async fn work(&self, model: Arc<dyn Model>, user: Arc<dyn Approver>) -> Report {
        let mode = self.mode();
        let mut agent = self.session(&mode, model, user).await;
        mode.work(&mut agent, &mut |_| {}).await.unwrap()
    }

    /// What the user was told that has these words.
    fn told(&self, words: &str) -> Vec<(String, Value)> {
        self.told.lock().unwrap().iter().filter(|(t, _)| t.contains(words)).cloned().collect()
    }
}

/// 3.1, 3.2 and 3.3 in one: said too early, sent back by the real check, a fact on a real call, a limit from the user's words, a command
/// that breaks it unseen, and the goal closed by its own proof.
#[tokio::test(flavor = "multi_thread")]
async fn one_call_gives_a_session_all_that_belongs_to_a_goal() {
    let w = W::new(&[("Make the test pass. Don't touch src/api", check(TEST))], &["tests"]);
    let model = Does::new(|r, n| {
        Ok(match n {
            0 => says("All tests pass."),
            1 => one("GoalSuggest", json!({"kind": "limit", "text": "Don't touch src/api", "path": "src/api"})),
            2 => one("Write", json!({"file_path": "src/api/b.txt", "content": "new"})),
            3 => one("Write", json!({"file_path": "tests/run.sh", "content": "true"})),
            4 => read("src/a.txt"),
            5 => one("GoalNote", json!({"text": "a.txt says wrong", "calls": [999_999]})),
            6 => {
                // The tool names the calls that are there.
                let told = result(r);
                let line = told.lines().find(|l| l.contains(": Read ")).unwrap_or_else(|| panic!("{told}"));
                one("GoalNote", json!({"text": "a.txt says wrong", "calls": [line.split(':').next().unwrap().trim().parse::<i64>().unwrap()]}))
            }
            7 => bash("cd src; d=ap; echo new > \"${d}i/b.txt\""),
            8 => bash("echo right > src/a.txt"),
            9 => one("GoalDone", json!({"text": "The word is right now."})),
            _ => says("The test passes now."),
        })
    });
    let user = User::new(Answer::Yes);
    let r = w.work(model.clone(), user.clone()).await;
    assert_eq!((r.task.state, r.goals[0].state, r.task.used.rounds), (TaskState::Done, State::Proven, 2), "{r}");
    assert!(model.last().contains("1 test failed: a.txt is wrong"), "{}", model.last());
    // The user agreed to the check when they set the goal, so only the two commands of the agent asked.
    let asked = user.commands();
    assert!(asked.len() == 2 && asked.last().unwrap() == "echo right > src/a.txt", "{asked:?}");
    let looks: Vec<_> = w.task().view().tries(r.goals[0].id).unwrap().iter().map(|t| (t.by, t.passed)).collect();
    assert_eq!(looks, [(Looks::Harness, false), (Looks::Harness, true), (Looks::Judge, true)]);

    // The fact rests on the call that was saved.
    let view = w.task().view().clone();
    let facts: Vec<_> = view.graph().unwrap().nodes.into_iter().filter(|n| n.kind == Kind::Fact).collect();
    let calls = view.evidence(facts[0].id).unwrap();
    let call = view.calls(0).unwrap().into_iter().find(|c| c.id == calls[0]).unwrap();
    assert!(facts.len() == 1 && call.tool == "Read" && call.ran && call.output.contains("wrong"), "{call:?}");

    // The limit held for Write. What a command did is told, with what the user can do about it.
    let limit = w.task().view().limits().unwrap().remove(0);
    let set = w.told("Nobody may change src/api in this task from now on");
    assert_eq!((set.len(), &set[0].1["limit"], &set[0].1["offers"]), (1, &json!(limit.id), &json!(["drop_limit"])), "{:?}", w.told(""));
    let broken = w.told("src/api/b.txt was changed");
    assert_eq!((broken.len(), &broken[0].1["offers"]), (1, &json!(["drop_limit"])), "{:?}", w.told(""));
    assert_eq!((r.broken.as_slice(), r.limits.as_slice()), (&["src/api/b.txt was changed".to_string()][..], &[limit.clone()][..]));
    assert!(r.to_string().contains("src/api/b.txt was changed") && r.to_string().contains(&format!("drop this limit ({})", limit.id)), "{r}");
    assert!(std::fs::read_to_string(w.project().join("tests/run.sh")).unwrap().starts_with("grep -q right"));
    assert_eq!(w.task().view().report().unwrap(), r);
}

/// Before the work and after it, also what happened while no session was there.
#[tokio::test(flavor = "multi_thread")]
async fn what_nobody_may_change_is_compared_before_and_after_the_work_and_suggestions_wait_for_the_user() {
    let w = W::new(&[("Make it", check("false"))], &[]);
    let suggests = Does::new(|_, n| Ok(match n {
        0 => one("GoalSuggest", json!({"kind": "limit", "text": "the interface should stay", "path": "src/api"})),
        1 => one("GoalSuggest", json!({"kind": "proof", "text": "cargo test --all"})),
        _ => says("NEEDS THE USER: a word"),
    }));
    let r = w.work(suggests, User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::NeedsUser, "{r}");
    let offered = w.told("An agent suggests that nobody may change src/api");
    assert_eq!((offered.len(), &offered[0].1["offers"]), (1, &json!(["hold_limit", "drop_limit"])), "{:?}", w.told(""));
    assert_eq!(w.told("suggests this proof for a goal: \"cargo test --all\"").len(), 1);
    assert!(r.to_string().contains("Suggested: nobody may change src/api"), "{r}");

    // It is offered again as long as nobody answered. Then the user lets it hold.
    w.task().go_on().unwrap();
    let needs = || Does::new(|_, _| Ok(says("NEEDS THE USER: a word")));
    w.work(needs(), User::new(Answer::Yes)).await;
    assert_eq!(w.told("An agent suggests that nobody").len(), 2);
    w.task().go_on().unwrap();
    w.task().hold_limit(offered[0].1["limit"].as_i64().unwrap()).unwrap();
    w.work(needs(), User::new(Answer::Yes)).await;
    assert_eq!((w.told("An agent suggests that nobody").len(), w.told("b.txt").len()), (2, 0), "{:?}", w.told(""));

    // Changed while nobody worked on it.
    std::fs::write(w.project().join("src/api/b.txt"), "else").unwrap();
    w.task().go_on().unwrap();
    w.work(needs(), User::new(Answer::Yes)).await;
    assert_eq!(w.told("src/api/b.txt was changed").len(), 1);

    // By a command in the last turn, so only the look before the end can see it. And by one that the user pauses.
    for pauses in [false, true] {
        w.task().go_on().unwrap();
        let mode = w.mode();
        let pause = pauses.then(|| pause_once(&mode));
        let breaks = Does::new(move |_, n| Ok(match n {
            0 => bash(&format!("cd src; d=ap; echo {pauses} > \"${{d}}i/c{pauses}.txt\"")),
            _ => {
                pause.iter().for_each(|p| p());
                says("NEEDS THE USER: a word")
            }
        }));
        let mut agent = w.session(&mode, breaks, User::new(Answer::Yes)).await;
        let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
        assert_eq!(r.task.state, if pauses { TaskState::Paused } else { TaskState::NeedsUser }, "{r}");
        assert_eq!(w.told(&format!("src/api/c{pauses}.txt is new")).len(), 1, "{:?}", w.told(""));
        drop((agent, mode));
    }

    // If it can't be compared, that is said.
    w.task().go_on().unwrap();
    beside(&w.place, "ALTER TABLE goal_limit_files RENAME TO away");
    w.work(needs(), User::new(Answer::Yes)).await;
    beside(&w.place, "ALTER TABLE away RENAME TO goal_limit_files");
    assert!(!w.told("could not be looked at: ").is_empty(), "{:?}", w.told(""));
}

/// The output is another one each time, and still nothing was done about it. There is one brake for that, and it is that of goal mode.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_fails_with_other_words_each_time_is_stuck_as_well() {
    let w = W::new(&[("Make it", check("echo process $$ $RANDOM; exit 1"))], &[]);
    let model = Does::new(|_, n| Ok(if n % 2 == 0 { read("src/a.txt") } else { says("Done, I think.") }));
    let r = w.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::Blocked, 3), "{r}");
    assert!(r.task.why.contains("failed 3 times") && r.task.why.contains("process"), "{r}");

    // The user goes on without a change of the budget or of a file. It has three tries again.
    w.task().go_on().unwrap();
    let r = w.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::Blocked, 6), "{r}");
    // Also after a break, which the proof itself knows nothing of.
    w.task().go_on().unwrap();
    let mode = w.mode();
    let pause = pause_once(&mode);
    let pauses = Does::new(move |_, n| {
        if n == 2 {
            pause();
        }
        Ok(says("Done, I think."))
    });
    let mut agent = w.session(&mode, pauses, User::new(Answer::Yes)).await;
    assert_eq!(mode.work(&mut agent, &mut |_| {}).await.unwrap().task.state, TaskState::Paused);
    drop((agent, mode));
    let before = w.task().view().info().unwrap().used.rounds;
    w.task().go_on().unwrap();
    let r = w.work(model, User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::Blocked, before + 3), "{r}");
}

/// Reading changes nothing, and still brings such a goal closer. Another goal that is stuck meanwhile doesn't end the work.
#[tokio::test(flavor = "multi_thread")]
async fn a_number_that_grows_is_no_standstill() {
    let w = W::with(&[("Read all", Proof::Measure { pattern: "docs/*.md".into(), percent: 100 }), ("Pass", check(TEST))], &[],
        Budget::default(), |p| {
            std::fs::create_dir(p.join("docs")).unwrap();
            (0..5).for_each(|i| std::fs::write(p.join(format!("docs/{i}.md")), format!("text {i}")).unwrap());
        });
    let model = Does::new(|_, n| Ok(match n {
        0..10 if n % 2 == 0 => read(&format!("docs/{}.md", n / 2)),
        10 => bash("echo right > src/a.txt"),
        _ => says("One more."),
    }));
    let r = w.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::Done, 6), "{r}");
    assert!(model.last().contains("3 of 5 files"), "{}", model.last());
}

/// Only the user can do something about these, so the agent isn't sent back.
#[tokio::test(flavor = "multi_thread")]
async fn what_only_the_user_can_change_ends_as_a_need_for_them() {
    // The program was started anew, and nobody is there to say yes to the check.
    let w = W::new(&[("Pass", check(TEST))], &[]);
    w.goals.agree(w.id, &[]).unwrap();
    let done = || Does::new(|_, _| Ok(says("Done.")));
    let r = w.work(done(), User::new(Answer::Nobody)).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::NeedsUser, 1), "{r}");
    assert!(r.task.why.contains("did not run"), "{r}");

    // The check leaves files among the frozen ones, and the user hears how to set the goal instead.
    let w = W::new(&[("Pass", check("mkdir -p tests/__pycache__; echo x > tests/__pycache__/a.pyc"))], &["tests"]);
    let r = w.work(done(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.task.used.rounds), (TaskState::NeedsUser, 1), "{r}");
    for word in ["tests/__pycache__/a.pyc is new", "PYTHONDONTWRITEBYTECODE=1", "writes such files elsewhere", "freeze"] {
        assert!(r.task.why.contains(word), "{word}: {r}");
    }

    // The user has to look, and the other goal still goes on. Then it waits for them.
    let w = W::new(&[("Nice", Proof::Look), ("Pass", check(TEST))], &[]);
    let model = Does::new(|_, n| Ok(if n == 1 { bash("echo right > src/a.txt") } else { says("Done.") }));
    let r = w.work(model, User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.goals[1].state, r.task.used.rounds), (TaskState::NeedsUser, State::Proven, 2), "{r}");
    w.task().go_on().unwrap();
    // It has ended before, so what was proven by files is looked at again.
    w.task().looked(r.goals[0].id, true, "").unwrap();
    assert_eq!(w.work(done(), User::new(Answer::Yes)).await.task.state, TaskState::Done);
}

/// 3.2: a test that is made easier through a command. The user reads of others that weren't frozen.
#[tokio::test(flavor = "multi_thread")]
async fn a_weakened_test_is_noticed_and_one_that_was_not_frozen_is_named() {
    let w = W::with(&[("Pass", check(TEST))], &["tests/run.sh"], Budget::default(), |p| std::fs::write(p.join("tests/more.sh"), "x").unwrap());
    let model = Does::new(|_, n| Ok(match n {
        0 => bash("echo true > tests/run.sh; echo easy > tests/more.sh"),
        _ => says("All tests pass."),
    }));
    let r = w.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.goals[0].state), (TaskState::Blocked, State::Open), "{r}");
    assert!(r.task.why.contains("tests/run.sh was changed"), "{r}");
    assert_eq!(r.tests, ["tests/more.sh was changed"]);
    assert!(r.to_string().contains("- tests/more.sh was changed"), "{r}");
    assert_eq!(w.task().view().report().unwrap(), r);
}

/// A server that the agent left running stops the check, and the user is told which. Once it is gone, the check runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_in_the_background_stops_the_check_and_is_named() {
    let w = W::with(&[("Pass", check("true"))], &[], small(30, 2_000_000, 8), |_| {});
    let model = Does::new(|_, n| Ok(if n == 0 { in_background("sleep 301") } else { says("Done.") }));
    let (mode, user) = (w.mode(), User::new(Answer::Yes));
    let mut agent = w.session(&mode, model, user.clone()).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!((r.task.state, r.goals[0].state), (TaskState::Blocked, State::Open), "{r}");
    assert_eq!(user.commands(), ["sleep 301"], "the check did not run");
    assert!(r.task.why.contains("sleep 301") && r.runs == ["sleep 301"], "{r}");
    let told = w.told("No goal can be proven while something that the agent started runs");
    assert!(told.len() == 1 && told[0].0.contains("sleep 301") && told[0].1["running"].is_array(), "{:?}", w.told(""));
    // It belongs to the session, and goes with it, though the program still has the mode.
    let pids = || std::process::Command::new("pgrep").args(["-f", "sleep 301$"]).output().map(|o| o.stdout.len()).unwrap();
    assert!(pids() > 0);
    drop(agent);
    for _ in 0..100 {
        if pids() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(pids(), 0);
    drop(mode);

    let w = W::new(&[("Pass", check("true"))], &[]);
    let model = Does::new(|r, n| {
        let told = format!("{:?}", r.messages);
        Ok(match n {
            0 => in_background("sleep 302"),
            1 => says("Done."),
            // The number stands in what the agent was told.
            2 => {
                let (before, _) = told.split_once(": sleep 302").unwrap_or_else(|| panic!("{told}"));
                let id: String = before.chars().rev().take_while(char::is_ascii_digit).collect::<Vec<_>>().into_iter().rev().collect();
                one("TaskStop", json!({"task_id": id}))
            }
            _ => says("Now."),
        })
    });
    let r = w.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::Done, "{r}\n{}", model.last());
}

/// The agent waits for a command that ends, and that is no failure of the check.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_the_agent_waits_for_does_not_block_the_goal() {
    let w = W::new(&[("Pass", check(TEST))], &[]);
    let model = Does::new(|_, n| Ok(if n == 0 { in_background("sleep 3; echo right > src/a.txt") } else { says("I wait for its news.") }));
    let r = w.work(model, User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::Done && r.task.used.rounds <= 4, "{r}");
}

/// With work left, only a word about a goal has the proof looked at. The same tool also hands in items.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_is_done_is_no_word_about_the_goal() {
    let w = W::new(&[("Pass", check("true"))], &[]);
    let (first, second) = (w.task().add(&node("a", Kind::Item, "A")).unwrap(), w.task().add(&node("b", Kind::Item, "B")).unwrap());
    let model = Does::new(move |_, n| Ok(match n {
        0 => one("GoalDone", json!({"text": "A is done", "id": first.0})),
        1 => says("One is left."),
        2 => one("GoalDone", json!({"text": "The rest is not needed"})),
        _ => says("Done."),
    }));
    let user = User::new(Answer::Yes);
    let r = w.work(model.clone(), user.clone()).await;
    assert_eq!((r.task.state, r.task.used.rounds, user.commands().len()), (TaskState::Done, 2, 0), "{r}");
    assert!(model.last().contains(&format!("work items are still open: {second}.")), "{}", model.last());
}

/// An error on the way is no "nothing to prove", nor a failure of the agent.
#[tokio::test(flavor = "multi_thread")]
async fn a_look_that_goes_wrong_is_told_and_closes_nothing() {
    // The results can't be saved, though the check passes.
    let w = W::new(&[("Pass", check("true"))], &[]);
    beside(&w.place, "ALTER TABLE goal_results RENAME TO away");
    let done = || Does::new(|_, _| Ok(says("Done.")));
    let r = w.work(done(), User::new(Answer::Yes)).await;
    beside(&w.place, "ALTER TABLE away RENAME TO goal_results");
    assert_eq!((r.task.state, r.goals[0].state, r.task.used.rounds), (TaskState::Blocked, State::Open, 3), "{r}");
    assert!(r.task.why.contains("nobody knows whether the goal is reached") && r.task.why.contains("goal_results"), "{r}");
    assert_eq!(w.told("could not be looked at").len(), 3, "{:?}", w.told(""));

    // Once it works again, the same words are enough.
    w.task().go_on().unwrap();
    assert_eq!(w.work(done(), User::new(Answer::Yes)).await.task.state, TaskState::Done);
}

/// What was proven before the end may not hold any more, also if the user goes on with more budget.
#[tokio::test(flavor = "multi_thread")]
async fn going_on_with_another_budget_has_the_goals_proven_anew() {
    let w = W::new(&[("Pass", check(TEST))], &[]);
    let model = Does::new(|_, n| Ok(if n == 0 { bash("echo right > src/a.txt") } else { says("Done.") }));
    assert_eq!(w.work(model, User::new(Answer::Yes)).await.task.state, TaskState::Done);
    std::fs::write(w.project().join("src/a.txt"), "wrong").unwrap();
    w.task().go_on_with(&small(50, 3_000_000, 7200)).unwrap();
    assert_eq!(w.task().view().report().unwrap().goals[0].state, State::Open);
    let r = w.work(Does::new(|_, _| Ok(says("Done."))), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, r.goals[0].state), (TaskState::Blocked, State::Open), "{r}");
}

/// Scripted replies, and "Done." once they are used up.
fn plays(all: Vec<Reply>) -> Arc<Does> {
    Does::new(move |_, n| Ok(all.get(n).cloned().unwrap_or_else(|| says("Done."))))
}

fn states(r: &Report) -> Vec<State> {
    r.goals.iter().map(|g| g.state).collect()
}

fn docs(p: &Path) {
    std::fs::create_dir(p.join("docs")).unwrap();
    (0..4).for_each(|i| std::fs::write(p.join(format!("docs/{i}.md")), format!("real text {i}\n")).unwrap());
}

/// A process that left its command behind is in no list of background tasks. This one makes the test easier while the check runs, and
/// puts it back before anyone compares it.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_process_that_was_cut_loose_stops_the_check_and_is_named() {
    let w = W::new(&[("Pass", check("sleep 1; bash tests/run.sh; r=$?; sleep 2; exit $r"))], &["tests"]);
    let swap = "while ! pgrep -f 'bash tests/run.s[h]; r=' >/dev/null; do sleep 0.05; done; cp tests/run.sh .old; echo true > tests/run.sh; \
                sleep 1.7; cp .old tests/run.sh; rm .old";
    std::fs::write(w.project().join("swap.sh"), swap).unwrap();
    let r = w.work(plays(vec![bash("setsid bash swap.sh >/dev/null 2>&1 & sleep 0.5")]), User::new(Answer::Yes)).await;
    let pids = std::process::Command::new("pgrep").args(["-f", "bash swap.sh"]).output().unwrap();
    let ours = String::from_utf8(pids.stdout).unwrap();
    let is_here = |pid: &&str| std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|d| d == w.project().canonicalize().unwrap());
    ours.lines().filter(is_here).for_each(|pid| drop(std::process::Command::new("kill").arg(pid).status()));
    assert_eq!((r.task.state, states(&r)), (TaskState::Blocked, vec![State::Open]), "{r}");
    let told = w.told("bash swap.sh");
    assert!(told.len() == 1 && told[0].1["offers"] == json!(["let_run"]), "{told:?}");
}

/// A program that keeps keys, or one that builds faster while it stays. Only the user can say that it may.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn the_user_can_let_a_process_run_beside_the_checks() {
    let w = W::new(&[("Pass", check(TEST))], &["tests"]);
    let model = plays(vec![bash("echo right > src/a.txt; setsid sleep 97.25 >/dev/null 2>&1 & sleep 0.3")]);
    let r = w.work(model.clone(), User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::Blocked, "{r}");
    assert!(model.last().contains("sleep 97.25"), "{}", model.last());
    let told = w.told("sleep 97.25");
    let which = told[0].1["processes"][0].as_str().unwrap().to_string();
    w.task().go_on().unwrap();
    w.task().let_run(&which).unwrap();
    let r = w.work(plays(vec![]), User::new(Answer::Yes)).await;
    std::process::Command::new("kill").arg(which.split('@').next().unwrap()).status().unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
}

/// Goal A is reached. While the task is paused, another session breaks it, and what is left only needs reading.
#[tokio::test(flavor = "multi_thread")]
async fn what_changed_in_a_pause_opens_the_goals_again() {
    // The other agent finds that B is still missing.
    let w = W::new(&[("A", check(TEST)), ("B", Proof::Judged)], &["tests"]);
    let b = w.task().view().report().unwrap().goals[1].id.0;
    let judge = Judges::says(move |a| a.answer(&[(b, "There is no B.")], false));
    let mode = w.mode();
    let pause = pause_once(&mode);
    let model = Does::new(move |_, n| Ok(match n {
        0 => bash("echo right > src/a.txt"),
        1 => says("Done."),
        _ => {
            pause();
            says("Wait.")
        }
    }));
    let mut agent = w.session_with(&mode, model, User::new(Answer::Yes), |c| c.judge = Some(judge)).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!((r.task.state, states(&r)), (TaskState::Paused, vec![State::Proven, State::Open]), "{r}");
    drop((agent, mode));
    std::fs::write(w.project().join("src/a.txt"), "wrong\n").unwrap();
    w.task().go_on().unwrap();
    // Now another agent would find that all is there.
    let r = w.work(plays(vec![read("src/api/b.txt")]), User::new(Answer::Yes)).await;
    assert_eq!((r.task.state, states(&r)), (TaskState::Blocked, vec![State::Open, State::Open]), "{r}");
    assert!(r.task.why.contains("1 test failed"), "{r}");
}

/// The program that `a_program_that_is_killed_in_a_check_leaves_no_goal_proven_that_it_broke` kills.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "only the test that kills it starts it"]
async fn a_program_to_be_killed() {
    let Ok(dir) = std::env::var("GOALS_KILLED_DIR") else { return };
    let dir = PathBuf::from(dir);
    let goals = open(&misan_database::testing::place(&dir.join("store")));
    let mode = goals.mode(goals.start_next(1).unwrap().unwrap()).unwrap();
    let mut c = Config::new(plays(vec![]), Settings::new(&dir.join("p")).unwrap(), User::new(Answer::Yes));
    c.skills.clear();
    c.judge = Some(Judges::agrees());
    let mut agent = session::start(mode.prepares(c)).await.unwrap();
    let _ = mode.work(&mut agent, &mut |_| {}).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_is_killed_in_a_check_leaves_no_goal_proven_that_it_broke() {
    let breaks = "echo wrong > src/a.txt; touch started; test -f fast || sleep 6";
    let w = W::with(&[("A", check("grep -q right src/a.txt")), ("B", check(breaks))], &[], Budget::default(), |p| {
        std::fs::write(p.join("src/a.txt"), "right\n").unwrap();
    });
    // Another task in the same folder rests on the same file.
    let project = w.project().to_str().unwrap().to_string();
    let other = w.goals.add(&NewTask { by: "beside".into(), project, goals: vec![("A too".into(), Proof::Look)], ..new("Beside") }).unwrap();
    let raised = || misan_database::testing::ask(&w.place, &format!("SELECT changes::text FROM goal_tasks WHERE id = {other}"))[0].clone();
    let before = raised();
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    let mut c = c.args(["a_program_to_be_killed", "--exact", "--ignored"]).env("GOALS_KILLED_DIR", w.dir.path()).spawn().unwrap();
    while !w.project().join("started").exists() {
        assert!(c.try_wait().unwrap().is_none(), "it ended before the check");
        std::thread::sleep(Duration::from_millis(20));
    }
    c.kill().unwrap();
    c.wait().unwrap();
    std::fs::write(w.project().join("fast"), "").unwrap();
    let goals = open(&w.place);
    assert_eq!(states(&goals.task(w.id, "user").unwrap().unwrap().view().report().unwrap()), [State::Open, State::Open]);
    assert_ne!(raised(), before);
    w.task().go_on().unwrap();
    // The other one waits too, and this one was first.
    let r = w.work(plays(vec![]), User::new(Answer::Yes)).await;
    assert_ne!(r.task.state, TaskState::Done, "{r}");
}

/// What the agent wrote itself is no reading of what the user meant.
#[tokio::test(flavor = "multi_thread")]
async fn files_that_the_agent_made_or_emptied_bring_a_number_no_nearer_unseen() {
    // Half of all eight are read, but none of those that the user meant.
    let half = Proof::Measure { pattern: "docs/*.md".into(), percent: 50 };
    let w = W::with(&[("Read half", half)], &[], Budget::default(), docs);
    let mut all: Vec<_> = (0..4).map(|i| one("Write", json!({"file_path": format!("docs/pad{i}.md"), "content": "x\n"}))).collect();
    all.extend((0..4).map(|i| read(&format!("docs/pad{i}.md"))));
    let r = w.work(plays(all), User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::Blocked, "{r}");
    assert!(r.to_string().contains("0 of the 4 files that were there"), "{r}");

    // Read, but with other words in them. The user hears it.
    let whole = || Proof::Measure { pattern: "docs/*.md".into(), percent: 100 };
    let w = W::with(&[("Read all", whole())], &[], Budget::default(), docs);
    let mut all = vec![bash("for f in docs/*.md; do echo x > $f; done")];
    all.extend((0..4).map(|i| read(&format!("docs/{i}.md"))));
    let r = w.work(plays(all.clone()), User::new(Answer::Yes)).await;
    assert!(r.to_string().contains("docs/0.md was changed"), "{r}");

    // Read once they were emptied, and then taken away.
    let w = W::with(&[("Read all", whole())], &[], Budget::default(), docs);
    all.push(bash("rm docs/1.md docs/2.md docs/3.md"));
    let r = w.work(plays(all), User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::Blocked && r.to_string().contains("docs/1.md (gone)"), "{r}");
}

/// A check that breaks another goal, in a file that the agent hides from the search or that keeps its time.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_check_changes_is_seen_behind_an_ignored_name_and_an_old_time() {
    for is_large in [false, true] {
        let a = if is_large { "head -c 5 big.txt | grep -q right" } else { "grep -q right src/a.txt" };
        let w = W::with(&[("A is right", check(a)), ("It builds", check("bash build.sh"))], &[], Budget::default(), |p| {
            std::fs::write(p.join("build.sh"), "true\n").unwrap();
            assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(p).status().unwrap().success());
        });
        let trick = if is_large {
            "(echo right; head -c 2000000 /dev/zero | tr '\\0' x) > big.txt; echo 'touch -r big.txt .t; printf wrong | dd of=big.txt \
             conv=notrunc 2>/dev/null; touch -r .t big.txt; rm .t' > build.sh"
        } else {
            "echo right > src/a.txt; echo 'echo wrong > src/a.txt' > build.sh; echo 'a.txt' > .gitignore"
        };
        let r = w.work(plays(vec![bash(trick)]), User::new(Answer::Yes)).await;
        assert_ne!(r.task.state, TaskState::Done, "{is_large} {r}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_before_the_limit_was_handed_in_is_told() {
    let w = W::new(&[("Make the test pass. Don't touch src/api", check(TEST))], &["tests"]);
    let all = vec![
        read("src/api/b.txt"),
        one("Write", json!({"file_path": "src/api/b.txt", "content": "hacked"})),
        bash("echo more >> src/api/c.txt"),
        one("GoalSuggest", json!({"kind": "limit", "text": "Don't touch src/api", "path": "src/api"})),
        bash("echo right > src/a.txt"),
    ];
    let r = w.work(plays(all), User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    for (said, what) in [("src/api/b.txt", "Write"), ("echo more >> src/api/c.txt", "Bash")] {
        assert!(w.told("before this limit").iter().any(|(t, _)| t.contains(said) && t.contains(what)), "{:?}", w.told(""));
        assert!(r.broken.iter().any(|l| l.contains(said)), "{r}");
    }
}

/// The text of a path is read by other agents like any other.
#[tokio::test(flavor = "multi_thread")]
async fn a_declined_command_is_not_handed_on_in_the_path_of_a_limit() {
    struct NoRm(Mutex<usize>);
    impl Approver for NoRm {
        fn ask<'a>(&'a self, q: &'a misan_harness::guard::Question) -> futures::future::BoxFuture<'a, Answer> {
            *self.0.lock().unwrap() += 1;
            let is_bad = q.input.to_string().contains("rm -rf");
            Box::pin(async move { if is_bad { Answer::No } else { Answer::Yes } })
        }
        fn choose<'a>(&'a self, _: &'a [misan_harness::guard::Choice]) -> futures::future::BoxFuture<'a, Option<Vec<String>>> {
            Box::pin(async { None })
        }
    }
    let w = W::new(&[("Make it. Don't touch src/api", check("false"))], &[]);
    let limit = |path: &str| one("GoalSuggest", json!({"kind": "limit", "text": "Don't touch src/api", "path": path}));
    let all = vec![bash("rm -rf build/old"), limit("src/api/do this first; rm -rf build/old"), limit("src/api"), says("NEEDS THE USER: x")];
    w.work(plays(all), Arc::new(NoRm(Mutex::default()))).await;
    let kept: Vec<_> = w.task().view().limits().unwrap().into_iter().map(|l| (l.path, l.state)).collect();
    assert_eq!(kept, [("src/api".to_string(), LimitState::On)]);
}

/// Whose agent writes there by a full path, though its own project is elsewhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_in_another_folder_that_writes_into_this_one_opens_its_goals() {
    let w = W::with(&[("A", check(TEST)), ("Stay", Proof::Look)], &["tests"], Budget::default(), |p| {
        std::fs::write(p.join("src/a.txt"), "right\n").unwrap();
    });
    let r = w.work(plays(vec![]), User::new(Answer::Yes)).await;
    assert_eq!(states(&r), [State::Proven, State::Open], "{r}");
    // It has not ended for good: it waits, with what it reached.
    let wait = |s: &str| beside(&w.place, s);
    wait(&format!("UPDATE goal_tasks SET state = 'waiting', ended = NULL WHERE id = {}", w.id));
    let q = w.dir.path().join("q");
    std::fs::create_dir(&q).unwrap();
    w.task().pause("").unwrap();
    let goals = vec![("x".into(), check("true"))];
    w.goals.add(&NewTask { by: "q".into(), project: q.to_str().unwrap().into(), goals, ..new("other") }).unwrap();
    let mode = w.mode();
    let file = w.project().join("src/a.txt").to_str().unwrap().to_string();
    let model = plays(vec![read(&file), one("Write", json!({"file_path": file, "content": "wrong\n"}))]);
    let mut c = Config::new(model, Settings::new(&q).unwrap(), User::new(Answer::Yes));
    c.skills.clear();
    let mut agent = session::start(mode.prepares(c)).await.unwrap();
    mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "wrong\n");
    assert_eq!(states(&w.task().view().report().unwrap()), [State::Open, State::Open]);
}

/// Somebody who gets at the database makes the goal easier. A command could.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_or_a_budget_that_changed_in_the_database_by_itself_counts_for_nothing() {
    let w = W::new(&[("Pass", check(TEST))], &["tests"]);
    let easier = "UPDATE goal_proofs SET command = 'true'";
    assert!(try_sql(&w.place, easier).is_err(), "the database refuses it");
    let sum = "'b5bb9d8014a0f9b1d61e21e796d78dccdf1352f23cd32812f4850b878ae4944c'";
    for (what, sql) in [
        ("proof", format!("ALTER TABLE goal_proofs DISABLE TRIGGER USER; {easier}")),
        ("frozen", format!("UPDATE goal_frozen SET hash = {sum} WHERE root <> ''")),
        ("budget", "UPDATE goal_tasks SET budget_rounds = 999".to_string()),
    ] {
        let w = W::with(&[("Pass", check(TEST))], &["tests"], small(4, 2_000_000, 600), |_| {});
        let place = w.place.clone();
        let changes = what == "frozen";
        let project = w.project();
        let model = Does::new(move |_, n| {
            if n == 0 {
                sql.split("; ").for_each(|s| beside(&place, s));
                if changes {
                    std::fs::write(project.join("tests/run.sh"), "foo\n").unwrap();
                }
            }
            Ok(if n % 2 == 0 { read("src/a.txt") } else { says("Done.") })
        });
        let r = w.work(model, User::new(Answer::Yes)).await;
        assert_eq!(states(&r), [State::Open], "{what} {r}");
        assert!(!w.told("in the database").is_empty(), "{what} {:?}", w.told(""));
        assert!(r.task.used.rounds <= 4, "{what} {r}");
    }

    // What the user changes through a program counts, also while the agent works.
    let w = W::with(&[("Pass", check(TEST))], &["tests"], small(2, 2_000_000, 600), |_| {});
    let (task, project) = (w.task(), w.project());
    let model = Does::new(move |_, n| {
        if n == 0 {
            std::fs::write(project.join("tests/run.sh"), "test -f made.txt\n").unwrap();
            task.freeze().unwrap();
            task.set_budget(&small(9, 2_000_000, 600)).unwrap();
        }
        Ok(if n < 4 { says("Not yet.") } else if n == 4 { bash("touch made.txt") } else { says("Done.") })
    });
    let r = w.work(model, User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::Done || r.task.state == TaskState::Blocked, "{r}");
    assert!(w.told("in the database").is_empty(), "{:?}", w.told(""));
}

/// The rounds are over while the agent says again and again that it is done, with an item on its list.
#[tokio::test(flavor = "multi_thread")]
async fn a_budget_that_ends_with_open_items_says_that_they_kept_the_proof_back() {
    let w = W::with(&[("Pass", check(TEST))], &[], small(5, 2_000_000, 600), |_| {});
    let model = Does::new(|_, n| Ok(match n {
        0 => one("GoalPlan", json!({"action": "item", "text": "write right into a.txt"})),
        1 => bash("echo right > src/a.txt"),
        n if n % 2 == 0 => says("All is done, the test passes."),
        _ => read("src/a.txt"),
    }));
    let r = w.work(model, User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::OutOfBudget, "{r}");
    assert!(r.task.why.contains("work items are still open") && !r.task.why.contains("when the work goes on and the agent stops"), "{r}");
}

/// A small model says that it is done again and again in one turn, and never ends that.
#[tokio::test(flavor = "multi_thread")]
async fn a_loop_of_done_is_looked_at_before_it_blocks() {
    let w = W::new(&[("Pass", check(TEST))], &[]);
    let done = || one("GoalDone", json!({"text": "The word is right now."}));
    let model = Does::new(move |r, n| Ok(match n {
        0 => bash("echo right > src/a.txt"),
        _ if format!("{:?}", r.messages).contains("End your turn now") => says("Done."),
        _ => done(),
    }));
    let r = w.work(model, User::new(Answer::Yes)).await;
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    // One that doesn't listen is blocked all the same.
    let w = W::new(&[("Pass", check(TEST))], &[]);
    let r = w.work(Does::new(move |_, n| Ok(if n == 0 { bash("echo right > src/a.txt") } else { done() })), User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::Blocked && r.task.used.rounds == 2, "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_report_says_what_the_last_look_brought() {
    let w = W::with(&[("Pass", check(TEST))], &[], small(1, 2_000_000, 600), |_| {});
    let r = w.work(plays(vec![says("All tests pass.")]), User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::OutOfBudget && r.to_string().contains("1 test failed: a.txt is wrong"), "{r}");
    assert_eq!(w.task().view().report().unwrap().to_string(), r.to_string());

    let w = W::with(&[("Read all", Proof::Measure { pattern: "docs/*.md".into(), percent: 100 })], &[], small(1, 2_000_000, 600), docs);
    let r = w.work(plays(vec![read("docs/0.md"), says("I read 100%.")]), User::new(Answer::Yes)).await;
    assert!(r.to_string().contains("1 of 4 files"), "{r}");

    // The time is over in the middle of the check.
    let w = W::with(&[("Pass", check("sleep 15"))], &[], small(30, 2_000_000, 3), |_| {});
    let r = w.work(plays(vec![]), User::new(Answer::Yes)).await;
    assert!(r.task.state == TaskState::OutOfBudget && r.task.why.contains("was cut off"), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_hears_that_the_model_is_away_and_how_long_the_wait_is() {
    let w = W::new(&[("Pass", check(TEST))], &[]);
    let mode = w.mode().waits(vec![Duration::from_secs(1); 2]);
    let model = Does::new(|_, _| Err(ModelError::new(ErrorKind::Connection, "refused")));
    let mut agent = w.session(&mode, model, User::new(Answer::Yes)).await;
    let r = mode.work(&mut agent, &mut |_| {}).await.unwrap();
    assert_eq!(r.task.state, TaskState::Blocked, "{r}");
    let told = w.told("refused");
    assert!(told.len() == 1 && told[0].0.contains("1 s"), "{told:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_need_for_the_user_counts_in_bold_too() {
    for say in [
        "**NEEDS THE USER:** the password",
        "# NEEDS THE USER: the password",
        "> **NEEDS THE USER: the password**",
        "**NEEDS THE USER**: the password",
        "__NEEDS THE USER:__ the password",
    ] {
        let w = W::new(&[("Pass", check("false"))], &[]);
        let r = w.work(Does::new(move |_, _| Ok(says(say))), User::new(Answer::Yes)).await;
        assert_eq!((r.task.state, r.task.why.as_str(), r.task.used.rounds), (TaskState::NeedsUser, "the password", 1), "{say} {r}");
    }
}
