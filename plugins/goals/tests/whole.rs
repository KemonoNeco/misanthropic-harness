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
        let mut c = Config::new(model, Settings::new(&self.project()).unwrap(), user);
        c.skills.clear();
        c.options.retries = misan_harness::retry::Retries::none();
        let told = self.told.clone();
        c.options.events = Some(Listener::new(move |e| {
            if let Event::Plugin { text, data, .. } = e {
                told.lock().unwrap().push((text.clone(), data.clone()));
            }
        }));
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
    // Each run of the check asked, and nothing else did but the commands.
    let asked = user.commands();
    assert_eq!((asked.first().unwrap().as_str(), asked.last().unwrap().as_str(), asked.iter().filter(|c| *c == TEST).count()), (TEST, TEST, 2));
    assert!(!asked.iter().any(|c| c == "Write"), "{asked:?}");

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
    // Nobody is there to say yes to the check.
    let w = W::new(&[("Pass", check(TEST))], &[]);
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
    assert_eq!((r.task.state, r.task.used.rounds, user.commands().len()), (TaskState::Done, 2, 1), "{r}");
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
