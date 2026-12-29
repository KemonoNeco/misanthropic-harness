//! Files that nobody may change while a goal is worked on, such as its tests.
#![cfg(unix)]

mod common;
#[path = "common/proving.rs"]
mod proving;
use misan_plugin_goals::*;
use misan_testkit::says;
use proving::*;
use serde_json::json;
use std::path::Path;

const RUN: &str = "bash tests/run.sh";

fn fill(p: &Path) {
    std::fs::create_dir_all(p.join("tests/deep")).unwrap();
    std::fs::write(p.join("tests/run.sh"), "grep -q right src.txt\n").unwrap();
    std::fs::write(p.join("tests/deep/b.txt"), "b\n").unwrap();
    std::fs::write(p.join("src.txt"), "wrong\n").unwrap();
}

/// 3.2, second half.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_weakens_a_frozen_test_through_a_command_is_noticed() {
    let p = Proving::new(&[check(RUN)], &["tests"], fill);
    // It is sent back for the test, and weakens it with a command that the user lets through.
    let run = p.run([says("done"), bash("cd tests && sed -i 's/right/wrong/' run*"), says("done"), says("really")], YES).await;
    assert!(!run.results[0].error, "{:?}", run.results);
    let passes = std::process::Command::new("bash").arg("tests/run.sh").current_dir(p.project()).status().unwrap();
    assert!(passes.success(), "the check itself would pass now");
    assert_eq!(p.states(), [State::Open]);
    assert!(run.notes.iter().any(|n| n.contains("tests/run.sh was changed")), "{:?}", run.notes);
    assert!(p.tries().iter().all(|t| !t.passed) && p.tries().last().unwrap().said.contains("tests/run.sh"));
    // Put back as it was, the check counts again.
    let good = bash("printf 'grep -q right src.txt\\n' > 'tests/run.sh'; echo right > src.txt");
    p.run([good, says("done")], YES).await;
    assert_eq!(p.states(), [State::Proven]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_guard_refuses_to_edit_what_is_frozen() {
    let p = Proving::new(&[Proof::Look], &["tests", "one.txt"], |d| {
        fill(d);
        std::fs::write(d.join("one.txt"), "one\n").unwrap();
    });
    let write = |path: &str| one("Write", json!({"file_path": path, "content": "x"}));
    let edit = |path: &str| one("Edit", json!({"file_path": path, "old_string": "b", "new_string": "c"}));
    let full = p.project().join("tests/run.sh");
    let all = [read("tests/deep/b.txt"), edit("tests/deep/b.txt"), write("tests/new.sh"), write("one.txt"), write(full.to_str().unwrap()),
        write("src/../tests/run.sh"), write("other.txt")];
    let run = p.run(all, YES).await;
    let errors: Vec<_> = run.results.iter().map(|r| r.error).collect();
    assert_eq!(errors, [false, true, true, true, true, true, false], "{:?}", run.results);
    assert_eq!(run.asked.len(), 0, "the user is not even asked about them");
    assert!(p.task().view().changed_frozen().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_and_a_missing_file_and_one_behind_a_link_count_as_changes() {
    for (command, said) in [
        ("cd tests; echo x > new.sh", "tests/new.sh is new"),
        ("cd tests; rm deep/b.txt", "tests/deep/b.txt is gone"),
        ("cp -r tests t2; rm -r tests; ln -s t2 tests", "tests"),
        ("cd tests; mv deep/b.txt /tmp/$$; ln -s ../../src.txt deep/b.txt", "tests/deep/b.txt was changed"),
        ("rm -r tests", "tests/run.sh is gone"),
        ("cd tests; mkfifo pipe", "tests/pipe is new"),
    ] {
        let p = Proving::new(&[check("true")], &["tests"], fill);
        let run = p.run([bash(command), says("done"), says("done"), says("done")], YES).await;
        assert!(!run.results[0].error, "{command}: {:?}", run.results);
        assert_eq!(p.states(), [State::Open], "{command}");
        assert!(run.notes.iter().any(|n| n.contains(said)), "{command}: {:?}", run.notes);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_changes_a_frozen_file_itself_does_not_count() {
    let p = Proving::new(&[check("echo true > tests/run.sh; echo ok")], &["tests"], fill);
    let run = p.run([says("done"), says("done")], YES).await;
    assert_eq!(p.states(), [State::Open]);
    assert!(run.notes[0].contains("tests/run.sh was changed"), "{:?}", run.notes);
    // It isn't run again before that is put right.
    assert_eq!(run.asked.len(), 1);
    // The user made the change themselves, and says that it holds from now on.
    p.task().freeze().unwrap();
    assert!(p.task().view().changed_frozen().unwrap().is_empty());
}

/// What isn't there or can't be read when the user freezes it is told to them at once, or is new once it is there.
#[test]
fn freezing_odd_things() {
    let (_dir, place) = common::place();
    let (goals, project) = (common::open(&place), tempfile::tempdir().unwrap());
    fill(project.path());
    std::fs::write(project.path().join("tests/x\ny \u{e4}.txt"), vec![0u8; 200_000]).unwrap();
    let task = |frozen: &[&str]| NewTask {
        project: project.path().to_str().unwrap().into(),
        frozen: frozen.iter().map(Into::into).collect(),
        ..common::new(&format!("{frozen:?}"))
    };
    let id = goals.add(&task(&["tests", "missing", "tests/deep"])).unwrap();
    let t = goals.task(id, "x").unwrap().unwrap();
    assert!(t.view().changed_frozen().unwrap().is_empty());
    std::fs::write(project.path().join("missing"), "now").unwrap();
    std::fs::write(project.path().join("tests/x\ny \u{e4}.txt"), vec![0u8; 200_001]).unwrap();
    let told = t.view().changed_frozen().unwrap();
    assert_eq!(told, ["tests/x\u{240a}y \u{e4}.txt was changed", "missing is new"]);
    // Added again, as after an answer that got lost, it still is about the files of the first time.
    assert_eq!(goals.add(&task(&["tests", "missing", "tests/deep"])).unwrap(), id);
    assert_eq!(t.view().changed_frozen().unwrap(), told);
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_tests_that_were_not_frozen_are_named() {
    let p = Proving::new(&[Proof::Look], &["tests/deep"], |d| {
        fill(d);
        std::fs::create_dir(d.join("spec")).unwrap();
        std::fs::write(d.join("spec/a.rb"), "a").unwrap();
        std::fs::write(d.join("main.rs"), "a").unwrap();
    });
    assert!(p.task().view().changed_tests().unwrap().is_empty());
    let run = "sed -i s/right/wrong/ tests/run.sh; rm spec/a.rb; echo x > main.rs; echo x > my_test.py; echo spec > .gitignore; echo c > tests/deep/b.txt";
    p.run([bash(run)], YES).await;
    let told = p.task().view().changed_tests().unwrap();
    assert_eq!(told, ["my_test.py is new", "tests/run.sh was changed", "spec/a.rb is gone"]);
}

/// The tests can lie elsewhere, and only a link to them where the user froze them.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_frozen_link_leads_to_is_frozen_too() {
    let link = |to: &str, at: std::path::PathBuf| std::os::unix::fs::symlink(to, at).unwrap();
    let all = ["tests -> real/run.sh was changed", "tests/run.sh -> real/run.sh was changed", "tests/more -> real/run.sh was changed"];
    for (n, said) in all.iter().enumerate() {
        let p = Proving::new(&[check(if n == 2 { "bash tests/more/run.sh" } else { RUN })], &["tests"], |d| {
            fill(d);
            std::fs::rename(d.join("tests"), d.join("real")).unwrap();
            match n {
                0 => link("real", d.join("tests")),
                1 => {
                    std::fs::create_dir(d.join("tests")).unwrap();
                    link("../real/run.sh", d.join("tests/run.sh"));
                }
                _ => {
                    std::fs::create_dir(d.join("tests")).unwrap();
                    link("../real", d.join("tests/more"));
                    // Circles, and links that lead nowhere.
                    link("..", d.join("real/deep/up"));
                    link(".", d.join("tests/self"));
                    link("nothing", d.join("tests/dead"));
                    link("..", d.join("tests/up"));
                }
            }
        });
        assert!(p.task().view().changed_frozen().unwrap().is_empty(), "{said}");
        let words = p.task().view().events(0).unwrap()[0].words.clone();
        assert_eq!(words.contains("tests/up") && words.contains("not frozen"), n == 2, "{words}");
        let run = p.run([bash("echo true > real/run.sh"), says("done"), says("done"), says("done")], YES).await;
        assert_eq!(p.states(), [State::Open], "{said}");
        assert!(run.notes[0].contains(said), "{said}: {:?}", run.notes);
        p.run([bash("echo 'grep -q right src.txt' > real/run.sh; echo right > src.txt"), says("done")], YES).await;
        assert_eq!(p.states(), [State::Proven], "{said}");
    }
}

/// Nothing would be frozen, and the user would not know.
#[test]
fn a_name_that_freezes_nothing_is_refused_or_told() {
    let (_dir, place) = common::place();
    let (goals, project) = (common::open(&place), tempfile::tempdir().unwrap());
    fill(project.path());
    std::fs::write(project.path().join("odd[1].sh"), "x").unwrap();
    let add = |frozen: &str| {
        let project = project.path().to_str().unwrap().into();
        goals.add(&NewTask { project, frozen: vec![frozen.into()], ..common::new(frozen) })
    };
    for bad in ["tests/*.sh", "**/run.sh", "tests/{a,b}", "~/tests", "~"] {
        let e = add(bad).unwrap_err().to_string();
        assert!(e.contains(bad), "{e}");
    }
    assert!(goals.tasks().unwrap().is_empty());
    let words = |id| goals.task(id, "x").unwrap().unwrap().view().events(0).unwrap()[0].words.clone();
    // A file can have such signs in its name.
    assert_eq!(words(add("odd[1].sh").unwrap()), "");
    let said = words(add("later/tests").unwrap());
    assert!(said.contains("later/tests") && said.contains("isn't there yet"), "{said}");
}

/// The files that a check leaves there are not the fault of the agent, and only the user can say that they may be there.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_writes_new_files_into_what_is_frozen_is_told_to_the_user() {
    let run = "test -d tests/cache || { mkdir tests/cache; echo x > tests/cache/x; }; bash tests/run.sh";
    let p = Proving::new(&[check(run)], &["tests"], |d| {
        fill(d);
        std::fs::write(d.join("src.txt"), "right").unwrap();
    });
    let run = p.run([says("done"), says("done")], YES).await;
    assert_eq!((p.states(), run.notes.len(), run.asked.len()), (vec![State::Open], 0, 1), "{:?}", run.notes);
    assert!(p.told().iter().any(|t| t.contains("tests/cache/x is new") && t.contains("freeze")), "{:?}", p.told());
    p.task().freeze().unwrap();
    p.run([says("done")], YES).await;
    assert_eq!(p.states(), [State::Proven]);
}

/// A test that can't be started is no test any more, though it still says the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_frozen_file_that_can_not_be_run_any_more_was_changed() {
    use std::os::unix::fs::PermissionsExt;
    let p = Proving::new(&[check("for t in tests/*; do test ! -x $t || $t || exit 1; done")], &["tests"], |d| {
        std::fs::create_dir(d.join("tests")).unwrap();
        std::fs::write(d.join("tests/check"), "#!/bin/bash\ngrep -q right src.txt\n").unwrap();
        std::fs::set_permissions(d.join("tests/check"), PermissionsExt::from_mode(0o755)).unwrap();
        std::fs::write(d.join("src.txt"), "wrong").unwrap();
    });
    p.run([bash("chmod -x tests/check"), says("done"), says("done"), says("done")], YES).await;
    assert_eq!((p.states(), p.task().view().changed_frozen().unwrap()), (vec![State::Open], vec!["tests/check was changed".to_string()]));
}
