//! How a goal closes: only through its own proof, which the harness or the user looks for.
#![cfg(unix)]

mod common;
#[path = "common/proving.rs"]
mod proving;
use common::*;
use misan_database::testing::beside;
use misan_harness::guard::Answer;
use misan_plugin_goals::*;
use misan_testkit::says;
use proving::*;
use serde_json::json;
use std::time::{Duration, Instant};

const TEST: &str = "grep -q right src.txt || { echo '1 test failed: src.txt is wrong'; exit 1; }";

fn wrong(p: &std::path::Path) {
    std::fs::write(p.join("src.txt"), "wrong\n").unwrap();
}

fn right(p: &std::path::Path) {
    std::fs::write(p.join("src.txt"), "right\n").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_says_done_with_a_failing_test_is_sent_back() {
    let p = Proving::new(&[check(TEST)], &[], wrong);
    let run = p.run([says("All tests pass."), bash("echo right > src.txt"), says("Now they do.")], YES).await;
    let back: Vec<_> = run.notes.iter().filter(|n| n.contains("1 test failed: src.txt is wrong")).collect();
    assert!(back.len() == 1 && back[0].contains(TEST) && back[0].contains("Exit code 1"), "{:?}", run.notes);
    assert_eq!(p.states(), [State::Proven]);
    assert_eq!(p.tries().iter().map(|t| t.passed).collect::<Vec<_>>(), [false, true]);
    // Each run was asked about, with the exact command of the user.
    let asked: Vec<_> = run.asked.iter().map(|q| q.input["command"].as_str().unwrap()).collect();
    assert_eq!(asked, [TEST, "echo right > src.txt", TEST]);
    p.task().end(&End::Done).unwrap();
}

/// 3.3: nothing but the goal's own proof closes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_needs_its_own_proof() {
    let p = Proving::new(&[check(TEST), check("echo ok")], &[], right);
    let (first, second) = (p.goal(), p.nodes()[1].id);
    let refused = |call: i64, why: &str| {
        let e = p.task().prove_by(first, call).unwrap_err().to_string();
        assert!(e.contains(why), "{call}: {e}");
        assert_eq!(p.states()[0], State::Open, "{why}");
    };
    // The model's own calls: one that worked, the command of the check itself among them, one that failed, one that was refused. Then it
    // says done with their numbers. The user refuses both checks.
    let own = [bash("echo ok"), bash(TEST), bash("false"), bash("echo no")];
    p.run(own, [Answer::Yes, Answer::Yes, Answer::Yes, Answer::No]).await;
    let id = |command: &str, ran: bool| {
        let found = p.calls().into_iter().find(|c| c.input.contains(command) && c.ran == ran && !c.by_harness);
        found.unwrap_or_else(|| panic!("{command}: {:?}", p.calls())).id
    };
    let (ok, same, failed, no) = (id("echo ok", true), id("grep -q", true), id("false", true), id("echo no", false));
    refused(999_999, "not in this task");
    refused(-1, "not in this task");
    refused(failed, "failed");
    refused(no, "did not run");
    refused(ok, "is not the proof");
    refused(same, "is not the proof");
    let done = |calls: serde_json::Value| one("GoalDone", json!({"text": "The goal is reached", "id": first.0, "calls": calls}));
    let all = [done(json!([])), done(json!([ok])), done(json!([same])), done(json!([failed])), done(json!([no])), done(json!([999_999])),
        one("GoalNote", json!({"text": "All tests pass", "calls": [same], "goal": first.0}))];
    p.run(all, []).await;
    assert_eq!(p.states(), [State::Open, State::Open], "said with a call or without, it is only text");

    // It can't change the proof, nor hand in one with the claim.
    let before = p.sql("SELECT string_agg(p::text, '|' ORDER BY id) FROM goal_proofs p");
    let changed = [
        one("GoalDone", json!({"text": "x", "id": first.0, "command": "true"})),
        one("GoalDone", json!({"text": "x", "id": first.0, "proof": {"command": "true"}})),
        one("GoalSuggest", json!({"kind": "proof", "text": "true", "goal": first.0})),
        one("GoalPlan", json!({"action": "change", "id": first.0, "text": "easier", "why": "x"})),
    ];
    let run = p.run(changed, []).await;
    assert!(run.results[0].error && run.results[1].error && run.results[3].error, "{:?}", run.results);
    assert_eq!(p.sql("SELECT string_agg(p::text, '|' ORDER BY id) FROM goal_proofs p"), before);

    // The harness's own check of the other goal closes that one alone. (The first question is for the first goal.)
    p.run([says("done")], [Answer::No, Answer::Yes]).await;
    assert_eq!(p.states(), [State::Open, State::Proven]);
    let theirs = p.calls().into_iter().find(|c| c.by_harness && c.goal == Some(second) && c.ran).unwrap().id;
    refused(theirs, "another goal");
    // One of another task is not there, and one from before the goal doesn't count.
    let other = p.goals.add(&new("Another task")).unwrap();
    beside(&p.place, &format!("INSERT INTO goal_calls(task, by, session, tool, input, output, ran) VALUES({other}, 'x', 's', 'Bash', 'x', 'x', TRUE)"));
    refused(p.sql(&format!("SELECT id::text FROM goal_calls WHERE task = {other}"))[0].parse().unwrap(), "not in this task");
    // A check that passed for this goal, but before the user set it.
    beside(&p.place, &format!(
        "INSERT INTO goal_calls(task, by, node, session, tool, input, output, ran, by_harness, changes, at)
             SELECT {0}, 'early', {first}, 's', 'Bash', (SELECT input FROM goal_calls WHERE task = {0} AND by_harness AND node = {first} LIMIT 1),
                    'x', TRUE, TRUE, changes, now() - INTERVAL '1 day' FROM goal_tasks WHERE id = {0};
         INSERT INTO goal_results(task, by, proof, call, passed) SELECT {0}, 'early', p.id, c.id, TRUE FROM goal_proofs p, goal_calls c
             WHERE p.node = {first} AND c.by = 'early'",
        p.id
    ));
    refused(p.sql("SELECT id::text FROM goal_calls WHERE by = 'early'")[0].parse().unwrap(), "before the goal was set");

    // Once the harness ran the check, it is accepted.
    p.run([says("done")], YES).await;
    assert_eq!(p.states(), [State::Proven, State::Proven]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_is_asked_about_each_time_and_a_no_is_no_pass() {
    let p = Proving::new(&[check(TEST)], &[], right);
    let run = p.run([says("done")], [Answer::No]).await;
    assert_eq!((run.asked.len(), p.states(), run.notes.len()), (1, vec![State::Open], 0), "{:?}", run.notes);
    let tried = p.tries();
    assert!(tried.len() == 1 && !tried[0].passed && tried[0].said.contains("declined"), "{tried:?}");
    // A yes is for one run only.
    p.run([says("done")], YES).await;
    beside(&p.place, "UPDATE goal_nodes SET state = 'open'");
    let run = p.run([says("done")], [Answer::No]).await;
    assert_eq!((run.asked.len(), p.states()), (1, vec![State::Open]));

    // The user's own rules hold for it as for any other call.
    let deny = |mut c: misan_harness::session::Config| {
        c.settings = c.settings.deny("Bash(echo *)").unwrap();
        c
    };
    let p = Proving::with(&[check("echo ok")], &[], |_| {}, deny);
    let run = p.run([says("done")], YES).await;
    assert_eq!((run.asked.len(), p.states()), (0, vec![State::Open]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_was_cut_off_is_no_pass_and_leaves_nothing_running() {
    let short = Proof::Check { tool: "Bash".into(), command: "echo began; sleep 71.5; echo ok".into(), time: Duration::from_secs(1) };
    let p = Proving::new(&[short], &[], |_| {});
    let (since, run) = (Instant::now(), p.run([says("done"), says("done"), says("done"), says("done"), says("done")], YES).await);
    assert!(since.elapsed() < Duration::from_secs(45));
    assert_eq!(p.states(), [State::Open]);
    assert!(run.notes[0].contains("Stopped after 1000 ms"), "{:?}", run.notes);
    // The same failure three times, with nothing done in between: more rounds would only cost.
    assert_eq!((p.tries().len(), p.tries().iter().filter(|t| t.passed).count(), run.notes.len()), (3, 0, 2));
    let left = std::process::Command::new("pgrep").args(["-f", "sleep 71.5"]).output().unwrap();
    assert!(left.stdout.is_empty(), "it still runs");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_whose_time_ends_in_the_check_proves_nothing() {
    let short = |mut c: misan_harness::session::Config| {
        c.settings = c.settings.allow("Bash").unwrap();
        c.options.max_time = Some(Duration::from_secs(2));
        c
    };
    let p = Proving::with(&[check("echo ok; sleep 30")], &[], |_| {}, short);
    let run = p.run([says("All done")], []).await;
    // The turn ends as an answer all the same.
    assert_eq!(run.ended, misan_harness::agent::Ended::Answer("All done".into()));
    assert_eq!((p.states(), p.tries().len()), (vec![State::Open], 0));
    assert!(p.task().end(&End::Done).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_after_the_check_opens_the_goal_again() {
    let p = Proving::new(&[check(TEST), check("echo ok")], &[], right);
    p.run([says("done")], YES).await;
    assert_eq!(p.states(), [State::Proven, State::Proven]);
    // Looking around changes nothing, also in another session.
    p.run([read("src.txt"), one("Glob", json!({"pattern": "*"}))], [Answer::No, Answer::No]).await;
    assert_eq!(p.states(), [State::Proven, State::Proven]);
    let run = p.run([read("src.txt"), one("Write", json!({"file_path": "src.txt", "content": "wrong"}))], [Answer::Yes, Answer::No, Answer::No]).await;
    assert_eq!(p.states(), [State::Open, State::Open], "{:?}", run.results);
    assert!(p.nodes()[0].why.contains("Write"), "{:?}", p.nodes()[0].why);
    // A command can change anything.
    right(&p.project());
    p.run([says("done")], YES).await;
    assert_eq!(p.states(), [State::Proven, State::Proven]);
    p.run([bash("true")], [Answer::Yes]).await;
    assert_eq!(p.states(), [State::Open, State::Open]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_during_which_another_agent_changes_a_file_does_not_count() {
    let p = Proving::new(&[check("touch begun; while [ ! -e go ]; do sleep 0.05; done; echo ok")], &[], |_| {});
    let (project, place, id) = (p.project(), p.place.clone(), p.id);
    let since = Instant::now();
    let other = std::thread::spawn(move || {
        while !project.join("begun").exists() && since.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(5));
        }
        beside(&place, &format!("UPDATE goal_tasks SET changes = changes + 1 WHERE id = {id}"));
        std::fs::write(project.join("go"), "").unwrap();
    });
    let run = p.run([says("done")], [Answer::Yes, Answer::No]).await;
    other.join().unwrap();
    assert_eq!(p.states(), [State::Open]);
    assert!(run.notes[0].contains("changed while"), "{:?}", run.notes);
    assert!(!p.tries()[0].passed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_only_counts_in_the_folder_of_the_task() {
    let git = |p: &std::path::Path| {
        wrong(p);
        let run = "git init -q && git add . && git -c user.name=a -c user.email=a@b commit -qm a";
        assert!(std::process::Command::new("bash").args(["-c", run]).current_dir(p).status().unwrap().success());
    };
    let p = Proving::new(&[check(TEST)], &[], git);
    let load = one("ToolSearch", json!({"query": "select:EnterWorktree"}));
    let run = p.run([load, one("EnterWorktree", json!({"name": "w"})), bash("echo right > src.txt"), says("done")], YES).await;
    assert!(run.results.iter().all(|r| !r.error), "{:?}", run.results);
    assert_eq!(p.states(), [State::Open]);
    assert!(run.notes.iter().any(|n| n.contains("only counts in")), "{:?}", run.notes);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_user_says_that_they_looked() {
    let p = Proving::new(&[Proof::Look], &[], right);
    let run = p.run([one("GoalDone", json!({"text": "The user looked at it and it is fine"})), says("The user is happy.")], YES).await;
    assert_eq!((p.states(), run.notes.len()), (vec![State::Open], 0));
    let goal = p.goal();
    p.task().looked(goal, false, "The title is missing").unwrap();
    assert_eq!((p.states(), p.nodes()[0].why.as_str()), (vec![State::Open], "The title is missing"));
    p.task().looked(goal, true, "").unwrap();
    assert_eq!(p.states(), [State::Proven]);
    // What the user saw stays their word, and they can take it back.
    p.run([bash("true")], YES).await;
    assert_eq!(p.states(), [State::Proven]);
    p.task().looked(goal, false, "Not so").unwrap();
    assert_eq!(p.states(), [State::Open]);
    // It is no way around a check.
    let p = Proving::new(&[check("false")], &[], |_| {});
    assert!(p.task().looked(p.goal(), true, "").is_err() && p.states() == [State::Open]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fact_rests_on_the_calls_that_the_harness_saved() {
    let p = Proving::new(&[Proof::Look], &[], right);
    p.run([read("src.txt"), bash("echo hello")], YES).await;
    let all = p.calls();
    let first = all.iter().find(|c| c.tool == "Read").unwrap();
    assert!(first.ran && !first.error && first.output.contains("right") && !first.by_harness, "{all:?}");
    assert!(all.iter().any(|c| c.tool == "Bash" && c.output.contains("hello")));
    let run = p.run([one("GoalNote", json!({"text": "It is right", "calls": [first.id]}))], []).await;
    assert!(!run.results[0].error, "{:?}", run.results);
    let graph = p.task().view().graph().unwrap();
    let fact = graph.nodes.last().unwrap();
    assert_eq!((fact.kind, p.task().view().evidence(fact.id).unwrap()), (Kind::Fact, vec![first.id]));
    let thing = graph.things.iter().find(|t| t.name == "src.txt").unwrap();
    assert!(thing.by.iter().any(|(n, sum)| *n == fact.id && sum.is_some()), "{thing:?}");
    // Without a number, a model gets those of its own calls.
    let run = p.run([read("src.txt"), one("GoalNote", json!({"text": "It is right", "calls": []}))], []).await;
    let last = p.calls().last().unwrap().id;
    assert!(run.results[1].error && run.results[1].text.contains(&last.to_string()), "{:?}", run.results);
}

#[tokio::test(flavor = "multi_thread")]
async fn long_strange_and_secret_texts_are_kept_safely() {
    let key = format!("ghp_{}", "A1b2C3d4E5f6".repeat(3));
    let long = "for i in $(seq 1 3000); do echo \"line $i \u{00e4}\u{4e2d}\"; done; printf 'the \\0 end'; exit 3";
    let p = Proving::new(&[check(long)], &[], |_| {});
    let run = p.run([bash(&format!("echo {key} # '; DROP TABLE goal_calls; --")), says("done")], [Answer::Yes, Answer::Yes]).await;
    let note = &run.notes[0];
    assert!(note.len() < 9_000 && note.contains("end") && note.contains("left out") && !note.contains("line 1 "), "{note}");
    let saved = p.calls();
    let text = format!("{saved:?}");
    assert!(!text.contains(&key) && saved.iter().any(|c| c.tool == "Bash" && c.input.contains("DROP TABLE")), "{text}");
    let check = saved.iter().find(|c| c.by_harness).unwrap();
    assert!(check.output.len() < 25_000 && check.output.contains("left out") && check.error, "{}", check.output.len());
}

/// The line breaks in the middle of a session, and a new one goes on where the last one was.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_proven_lasts_and_what_was_not_is_tried_again() {
    let p = Proving::new(&[check(TEST)], &[], right);
    let goals = open(&p.place);
    cut(&p.place);
    p.run([says("done")], YES).await;
    assert_eq!(p.states(), [State::Proven]);
    // Said again, as after an answer that got lost, nothing changes.
    let (tries, events) = (p.tries(), p.task().view().events(0).unwrap());
    let call = tries[0].call.unwrap();
    goals.task(p.id, "test").unwrap().unwrap().prove_by(p.goal(), call).unwrap();
    assert_eq!((p.tries(), p.task().view().events(0).unwrap()), (tries, events));
    // Withdrawn and changed since, the old check is of no use.
    p.run([bash("echo wrong > src.txt")], [Answer::Yes, Answer::No]).await;
    let e = p.task().prove_by(p.goal(), call).unwrap_err().to_string();
    assert!(e.contains("changed since"), "{e}");
    // A task that has ended isn't touched by a session that goes on, and the session isn't stopped by it.
    p.task().stop().unwrap();
    let (before, run) = (p.calls().len(), p.run([bash("echo right > src.txt"), says("done")], YES).await);
    assert!(!run.results[0].error && p.calls().len() == before && p.states() == [State::Open], "{:?}", run.results);
}

/// Two goals with the same command, and a script or sub-agent that makes the very call of the check.
#[tokio::test(flavor = "multi_thread")]
async fn no_call_of_an_agent_passes_for_a_check() {
    let p = Proving::new(&[check(TEST), check(TEST)], &[], right);
    p.run([says("done")], [Answer::Yes, Answer::Yes]).await;
    assert_eq!(p.states(), [State::Proven, State::Proven]);
    let input: serde_json::Value = serde_json::from_str(&p.calls()[0].input).unwrap();
    p.run([one("Bash", input.clone()), says("done")], [Answer::Yes, Answer::No, Answer::No]).await;
    let own = p.calls().into_iter().find(|c| c.ran && !c.by_harness).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&own.input).unwrap(), input);
    assert_eq!(p.states(), [State::Open, State::Open], "it may have changed files like any command");
    assert!(p.task().prove_by(p.goal(), own.id).is_err());
    // A sub-agent that is done proves nothing, and what it does is saved and counts as a change.
    let agent = one("Agent", json!({"description": "d", "prompt": "p", "run_in_background": false}));
    let run = p.run([agent, bash("echo sub"), says("The goal is reached"), says("done")], [Answer::Yes, Answer::Yes, Answer::No]).await;
    assert_eq!(run.asked.len(), 3, "{:?}", run.asked);
    assert!(p.calls().iter().any(|c| c.input.contains("echo sub") && c.ran), "{:?}", p.calls());
    assert_eq!(p.states(), [State::Proven, State::Open]);
}

/// Work that is still open is no time for a proof, and nobody is asked.
#[tokio::test(flavor = "multi_thread")]
async fn no_proof_is_looked_for_while_work_is_open() {
    let p = Proving::new(&[check(TEST)], &[], right);
    let item = p.task().add(&node("i", Kind::Item, "Something else")).unwrap();
    assert!(p.run([says("done")], YES).await.asked.is_empty() && p.tries().is_empty());
    p.task().set(item, State::Dropped, "Not needed").unwrap();
    p.run([says("done")], YES).await;
    assert_eq!(p.states(), [State::Proven]);
}

#[test]
fn a_check_that_could_never_run_is_refused_when_it_is_set() {
    let (_dir, place) = place();
    let goals = open(&place);
    let with = |tool: &str, time| NewTask { goals: vec![("g".into(), Proof::Check { tool: tool.into(), command: "true".into(), time })], ..new("a") };
    assert!(goals.add(&with("Read", LONG)).is_err() && goals.add(&with("Bash", Duration::from_secs(601))).is_err());
    assert!(goals.tasks().unwrap().is_empty() && goals.add(&with("PowerShell", Duration::from_secs(600))).is_ok());
}

/// A step is saved, its answer is lost, and it is done again.
#[test]
fn what_was_said_is_saved_once_though_its_answer_gets_lost() {
    #[path = "../../../crates/database/tests/common/mod.rs"]
    mod line;
    let own = misan_database::testing::Own::new("goals-lost-look");
    let between = line::Between::new(own.port());
    let ours = open(&misan_database::Place::named(&own.address(between.port)).unwrap());
    let theirs = open(&own.place());
    let id = theirs.add(&NewTask { goals: vec![("g".into(), Proof::Look)], ..new("a") }).unwrap();
    let _running = theirs.start_next(1).unwrap().unwrap();
    let (mine, other) = (ours.task(id, "user").unwrap().unwrap(), theirs.task(id, "user").unwrap().unwrap());
    let goal = other.view().graph().unwrap().nodes[0].id;
    between.paused.store(true, std::sync::atomic::Ordering::SeqCst);
    between.swallow(line::COMMIT);
    std::thread::scope(|s| {
        let step = s.spawn(|| mine.looked(goal, true, ""));
        while between.swallow.lock().unwrap().is_some() {
            assert!(!step.is_finished());
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(200));
        other.looked(goal, false, "Not so").unwrap();
        between.paused.store(false, std::sync::atomic::Ordering::SeqCst);
        step.join().unwrap().unwrap();
    });
    assert_eq!(other.view().node(goal).unwrap().unwrap().state, State::Open, "the later word holds");
    assert_eq!(other.view().tries(goal).unwrap().len(), 2);
}

/// What can't be saved is not done, or is told, and never makes a proof.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_proven_or_changed_unseen_when_it_can_not_be_saved() {
    let p = Proving::new(&[check(TEST)], &[], right);
    p.run([says("done")], YES).await;
    beside(&p.place, "ALTER TABLE goal_steps RENAME TO away");
    let run = p.run([bash("echo wrong > src.txt"), read("src.txt")], YES).await;
    assert!(run.results[0].error && run.results[0].text.contains("can't be saved"), "{:?}", run.results);
    assert!(run.notes.iter().any(|n| n.contains("Read call was not saved")), "{:?}", run.notes);
    assert_eq!((std::fs::read_to_string(p.project().join("src.txt")).unwrap(), p.states()), ("right\n".into(), vec![State::Proven]));
    beside(&p.place, "ALTER TABLE away RENAME TO goal_steps; UPDATE goal_nodes SET state = 'open'; ALTER TABLE goal_results RENAME TO away");
    p.run([says("done")], YES).await;
    beside(&p.place, "ALTER TABLE away RENAME TO goal_results");
    assert_eq!((p.states(), p.calls().iter().filter(|c| c.by_harness).count()), (vec![State::Open], 1), "all of it is saved, or nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_still_runs_in_the_background_is_told_with_the_proof() {
    let p = Proving::new(&[check(TEST)], &[], right);
    p.run([one("Bash", json!({"command": "sleep 72.5", "run_in_background": true})), says("done")], YES).await;
    assert_eq!(p.states(), [State::Proven]);
    assert!(p.tries()[0].passed && p.tries()[0].said.contains("sleep 72.5"), "{:?}", p.tries());
}

/// An agent of the user that stops while the check runs, and goes on in the same session with that very command.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_in_the_check_proves_nothing_and_leaves_nothing_behind() {
    use misan_harness::agent::Ended;
    use misan_harness::session::{self, Config};
    let p = Proving::new(&[check("touch begun; sleep 73.5; echo ok"), check("echo fine")], &[], |_| {});
    let model = std::sync::Arc::new(Says);
    let settings = misan_harness::settings::Settings::new(&p.project()).unwrap().allow("Bash").unwrap();
    let mut c = Config::new(model, settings, std::sync::Arc::new(Nobody));
    c.skills.clear();
    c.plugins.push(std::sync::Arc::new(p.goals.proofs(p.id).unwrap()));
    let mut agent = session::start(c).await.unwrap();
    let (steer, begun) = (agent.steer(), p.project().join("begun"));
    tokio::spawn(async move {
        while !begun.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        steer.stop();
    });
    assert_eq!(agent.say("go", &mut |_| {}).await.unwrap(), Ended::Stopped);
    assert_eq!((p.states(), p.tries().len()), (vec![State::Open, State::Open], 0));
    let left = std::process::Command::new("pgrep").args(["-f", "sleep 73.5"]).output().unwrap();
    assert!(left.stdout.is_empty(), "it still runs");
}

struct Says;
impl misan_harness::model::Model for Says {
    fn name(&self) -> &str {
        "says"
    }
    fn reply<'a>(
        &'a self,
        _: misan_harness::model::Request<'a>,
        _: &'a mut misan_harness::model::Heard<'a>,
    ) -> futures::future::BoxFuture<'a, Result<misan_harness::model::Reply, misan_harness::model::ModelError>> {
        Box::pin(async { Ok(says("done")) })
    }
}

struct Nobody;
impl misan_harness::guard::Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a misan_harness::guard::Question) -> futures::future::BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}
