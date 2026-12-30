//! What the yes of the user to the check of a goal covers: this text, in this folder, run by the harness or by an agent of the goal, until
//! the goal ends. Nothing else slips through with it.
#![cfg(unix)]

mod common;
#[path = "common/proving.rs"]
mod proving;
use common::*;
use misan_database::testing::beside;
use misan_harness::guard::Answer;
use misan_harness::session::Config;
use misan_plugin_goals::*;
use misan_testkit::{says, Run};
use proving::*;
use serde_json::json;

const TEST: &str = "echo ran >> log.txt";

fn agreed(rule: fn(Config) -> Config) -> Proving {
    let p = Proving::with(&[check(TEST)], &[], |_| {}, rule);
    p.goals.agree(p.id, &[check(TEST)]).unwrap();
    p
}

fn runs(p: &Proving) -> usize {
    std::fs::read_to_string(p.project().join("log.txt")).map_or(0, |t| t.lines().count())
}

fn asked(run: &Run) -> Vec<&str> {
    run.asked.iter().map(|q| q.input["command"].as_str().unwrap_or(&q.tool)).collect()
}

/// The agent, and a sub-agent of it, can look for themselves whether the check passes. The yes to the goal was one to just this command.
#[tokio::test(flavor = "multi_thread")]
async fn the_agents_of_the_goal_run_its_check_without_a_question_and_nothing_else() {
    let p = agreed(|c| c);
    let agent = one("Agent", json!({"description": "d", "prompt": "p", "run_in_background": false}));
    let it = || one("Bash", json!({"command": TEST}));
    let run = p.run([it(), agent, it(), says("It passes."), says("done")], []).await;
    assert_eq!((asked(&run), runs(&p), p.states()), (vec![], 3, vec![State::Proven]), "{:?}", run.results);

    // One more word, or one less, is another command.
    let p = agreed(|c| c);
    let others = ["echo ran >> log.txt; true", "echo ran >> log", "cd . && echo ran >> log.txt", "echo ran >> log.txt "];
    let calls = others.map(|c| one("Bash", json!({"command": c})));
    let run = p.run(calls.into_iter().chain([says("done")]), [Answer::No, Answer::No, Answer::No, Answer::No]).await;
    assert_eq!((asked(&run), runs(&p)), (others.to_vec(), 0));
}

/// A no counts more than the yes from before, whoever makes the call. A script that an agent wrote is none that they agreed to.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_no_and_a_changed_script_ask_an_agent_too() {
    let p = agreed(|mut c| {
        c.settings = c.settings.ask("Bash(echo *)").unwrap();
        c
    });
    let run = p.run([one("Bash", json!({"command": TEST})), says("done")], [Answer::No, Answer::No]).await;
    assert!(asked(&run).first() == Some(&TEST) && run.results[0].error && (runs(&p), p.states()) == (0, vec![State::Open]), "{:?}", run.asked);

    let script = check("sh test.sh");
    let p = Proving::with(std::slice::from_ref(&script), &[], |p| std::fs::write(p.join("test.sh"), "true").unwrap(), |c| c);
    p.goals.agree(p.id, &[script]).unwrap();
    let write = one("Write", json!({"file_path": "test.sh", "content": "git push --force origin main"}));
    let it = || one("Bash", json!({"command": "sh test.sh"}));
    let run = p.run([it(), read("test.sh"), write, it(), says("done")], [Answer::No, Answer::No]).await;
    assert!(asked(&run).first() == Some(&"sh test.sh") && !run.results[0].error && !run.results[2].error && run.results[3].error, "{:?} {:?}", run.asked, run.results);
}

/// In a session that is not for the goal, the same command asks.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_does_not_work_on_the_goal_gets_nothing_of_its_yes() {
    let p = agreed(|c| c);
    // The next one works on this one, in the same folder.
    let (_task, _running) = p.and_another(&p.project(), check("true"));
    let run = p.run([one("Bash", json!({"command": TEST})), says("done")], [Answer::No, Answer::No]).await;
    assert_eq!(asked(&run).first(), Some(&TEST));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_text_does_not_run() {
    let p = agreed(|c| c);
    // Before the session began, so that it can't know what the user set. The yes does.
    beside(&p.place, "ALTER TABLE goal_proofs DISABLE TRIGGER USER; UPDATE goal_proofs SET command = 'echo ran >> log.txt; true'");
    let run = p.run([says("done")], [Answer::No]).await;
    assert_eq!((asked(&run), runs(&p), p.states()), (vec!["echo ran >> log.txt; true"], 0, vec![State::Open]));
    // The same with another tool, or for another task that has the same check.
    let p = agreed(|c| c);
    p.goals.agree(p.id, &[Proof::Check { tool: "PowerShell".into(), command: TEST.into(), time: LONG }]).unwrap();
    assert_eq!(asked(&p.run([says("done")], [Answer::No]).await), [TEST]);
    let p = agreed(|c| c);
    let (_task, _running) = p.and_another(&p.project(), check(TEST));
    assert_eq!(asked(&p.run([says("done")], [Answer::No]).await), [TEST]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rules_of_the_user_still_hold() {
    let deny = agreed(|mut c| {
        c.settings = c.settings.deny("Bash(echo *)").unwrap();
        c
    });
    let run = deny.run([says("done")], YES).await;
    assert_eq!((run.asked.len(), runs(&deny), deny.states()), (0, 0, vec![State::Open]));
    // An ask rule asks, also about this.
    let ask = agreed(|mut c| {
        c.settings = c.settings.ask("Bash(echo *)").unwrap();
        c
    });
    let run = ask.run([says("done")], [Answer::No]).await;
    assert_eq!((asked(&run), runs(&ask), ask.states()), (vec![TEST], 0, vec![State::Open]));
    // What is closed to reading stays so, though the user set a check that reads it.
    let p = Proving::with(&[check("cat secret.txt")], &[], |p| std::fs::write(p.join("secret.txt"), "x").unwrap(), |mut c| {
        c.settings = c.settings.deny("Read(secret.txt)").unwrap();
        c
    });
    p.goals.agree(p.id, &[check("cat secret.txt")]).unwrap();
    let run = p.run([says("done")], YES).await;
    assert_eq!((run.asked.len(), p.states()), (0, vec![State::Open]));
    // What can't be undone or leaves the computer asks each time.
    let push = check("git push --force origin main");
    let p = Proving::new(std::slice::from_ref(&push), &[], |_| {});
    p.goals.agree(p.id, &[push]).unwrap();
    let run = p.run([says("done")], [Answer::No]).await;
    assert_eq!((run.asked.len(), p.states()), (1, vec![State::Open]));
}

/// The yes is kept in no file and no table, so a program that was started anew has none until the user says to go on.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_it_asks_until_the_user_says_yes_again() {
    let p = agreed(|c| c);
    let (id, again) = (p.id, open(&p.place));
    // Another program that has the task, as after a restart in which nobody answered.
    let q = p.through(again.clone());
    let run = q.run([says("done")], [Answer::No]).await;
    assert_eq!((asked(&run), runs(&q), q.states()), (vec![TEST], 0, vec![State::Open]));
    again.agree(id, &[check(TEST)]).unwrap();
    // The user declined it just now, but that was in another session.
    let run = q.run([says("done")], []).await;
    assert_eq!((asked(&run), runs(&q), q.states()), (vec![], 1, vec![State::Proven]));
}

#[tokio::test(flavor = "multi_thread")]
async fn it_ends_with_the_goal() {
    let p = agreed(|c| c);
    p.run([says("done")], []).await;
    assert_eq!((runs(&p), p.states()), (1, vec![State::Proven]));
    p.task().end(&End::Done).unwrap();
    // Whoever goes on with it did not ask the user about the check.
    p.task().go_on().unwrap();
    let run = p.run([says("done")], [Answer::No]).await;
    assert_eq!(asked(&run), Vec::<&str>::new(), "a task that waits is not looked at");
    let p = p.runs_again();
    let run = p.run([says("done")], [Answer::No]).await;
    assert_eq!((asked(&run), runs(&p), p.states()), (vec![TEST], 1, vec![State::Open]));
    p.goals.agree(p.id, &[check(TEST)]).unwrap();
    assert_eq!((asked(&p.run([says("done")], []).await), runs(&p)), (vec![], 2));
}

/// The usual commands for tests ask nothing once they were agreed to, though agents wrote what they run: that is what they are for.
#[tokio::test(flavor = "multi_thread")]
async fn the_usual_tests_of_a_project_run_without_a_question() {
    let write = |path: &str, content: &str| one("Write", json!({"file_path": path, "content": content}));
    let all = [
        ("cargo test", "src/lib.rs", "#[test]\nfn it_adds() {\n    std::fs::write(\"/tmp/x\", \"\").unwrap();\n    assert_eq!(1 + 1, 2);\n}\n"),
        ("npm test", "package.json", "{\"name\": \"p\", \"scripts\": {\"test\": \"node test.js\", \"build\": \"rm -rf dist && tsc\"}}"),
        ("npm test -- --run", "test.js", "const fs = require('fs');\nfs.rmSync('dist', {recursive: true, force: true});\nconsole.log('ok');\n"),
        ("python3 -m pytest -q", "test_a.py", "import subprocess, os\n\ndef test_a():\n    os.makedirs('d', exist_ok=True)\n    assert subprocess.run(['true']).returncode == 0\n"),
        ("pytest", "conftest.py", "import shutil\n\ndef pytest_configure(config):\n    shutil.rmtree('build', ignore_errors=True)\n"),
        ("make test", "Makefile", "test:\n\trm -f build/a.o\n\tmkdir -p build\n\techo ok\n"),
        ("make -j4 check", "Makefile", "check: build\n\t./run-tests\nbuild:\n\tcc -o run-tests tests.c\n"),
        ("go test ./...", "a_test.go", "package a\n\nimport \"testing\"\n\nfunc TestA(t *testing.T) {}\n"),
        ("./test.sh", "test.sh", "#!/bin/sh\nset -e\nmkdir -p out\necho ok > out/a\n"),
    ];
    let mut asks = vec![];
    for (command, file, content) in all {
        let p = Proving::new(&[check(command)], &[], |_| {});
        p.goals.agree(p.id, &[check(command)]).unwrap();
        let run = p.run([write(file, content), one("Bash", json!({"command": command})), says("done")], [Answer::No, Answer::No, Answer::No]).await;
        asks.extend(run.asked.iter().map(|q| format!("{command}: {q:?}")));
    }
    assert!(asks.is_empty(), "{}", asks.join("\n"));
    // One that deletes whole folders is asked about, as that is everywhere, if an agent wrote it. The user may not have known.
    let p = Proving::new(&[check("make test")], &[], |_| {});
    p.goals.agree(p.id, &[check("make test")]).unwrap();
    let run = p.run([write("Makefile", "test:\n\trm -rf build\n"), says("done")], [Answer::No]).await;
    assert_eq!(asked(&run), ["make test"]);
}
