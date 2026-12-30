//! Attacks on what the assistant says about services in `crew.json`, with the program itself. Each test that fails shows a fault. No model is asked.
#![cfg(unix)]

use serde_json::json;
use std::path::Path;
use std::process::{Command, Stdio};

fn assistant(user: &Path, words: &[&str]) -> (bool, String) {
    let done = Command::new(env!("CARGO_BIN_EXE_misan-assistant")).args(words).current_dir(user).env("HOME", user).stdin(Stdio::null()).output().unwrap();
    (done.status.success(), format!("{}\n--\n{}", String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr)))
}

/// A user whose assistant has a home of its own, with a paid service in the file.
fn user() -> (tempfile::TempDir, String) {
    let user = misan_testkit::home();
    let home = user.path().join("own-home");
    for home in [&home, &user.path().join(".misan-assistant")] {
        misan_database::testing::bring_programs(&home.join("sessions-database")).unwrap();
    }
    let strong = json!({"model": "b", "url": "https://strong.example/v1", "window": 9000, "dollars": {"input": 1, "output": 2}});
    std::fs::write(home.join("crew.json"), json!({"models": {"strong": strong}, "workers": ["strong"]}).to_string()).unwrap();
    let home = home.to_str().unwrap().to_string();
    (user, home)
}

const MODEL: [&str; 4] = ["--model", "m", "--url", "http://127.0.0.1:1/v1"];

/// The user has the home elsewhere, as --home says it. What the assistant tells them to type has to clear the folder there.
#[test]
fn what_it_says_to_type_clears_the_folder_also_in_another_home() {
    let (user, home) = user();
    let set = [&["goal", "set", "Have it", "--money", "2", "--home", &home][..], &MODEL].concat();
    let (_, said) = assistant(user.path(), &set);
    let line = said.split("This allows it: misan-assistant ").nth(1).unwrap_or_else(|| panic!("{said}")).lines().next().unwrap().to_string();
    let words: Vec<String> = line.split('"').enumerate().flat_map(|(i, p)| if i % 2 == 1 { vec![p.into()] } else { p.split_whitespace().map(String::from).collect::<Vec<_>>() }).collect();
    let (went, cleared) = assistant(user.path(), &words.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(went, "{cleared}");
    let (_, said) = assistant(user.path(), &set);
    assert!(!said.contains("may not see what is in"), "misan-assistant {line}\n{cleared}\nThen again: {said}");
}

/// Large and small letters are the same in the name of a service, as `misan clear` takes it.
#[test]
fn a_service_is_cleared_in_whatever_letters_it_is_typed() {
    let (user, home) = user();
    let project = user.path().join("own-home/workspace");
    std::fs::create_dir_all(&project).unwrap();
    let (went, cleared) = assistant(user.path(), &["clear", "Strong.Example", project.to_str().unwrap(), "--home", &home]);
    let (_, said) = assistant(user.path(), &[&["goal", "set", "Have it", "--money", "2", "--home", &home][..], &MODEL].concat());
    assert!(!went || !said.contains("may not see what is in"), "{cleared}\nThen: {said}");
}
