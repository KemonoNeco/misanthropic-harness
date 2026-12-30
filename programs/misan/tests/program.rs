//! The program `misan` as the user starts it. Only the model is made up.

use misan_testkit::home;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::mpsc::{channel, Receiver};

/// A session with a copy of it, as the last version that used SQLite saved them.
const OLD: &[u8] = include_bytes!("../../../crates/import/tests/old-sessions.db");

/// A service whose model always says "fine", and what was sent to it.
fn service() -> (String, Receiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    let (to, sent) = channel();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s: TcpStream = s.unwrap();
            let (mut got, mut buf) = (vec![], [0; 4096]);
            let text = loop {
                let n = s.read(&mut buf).unwrap_or(0);
                got.extend(&buf[..n]);
                let text = String::from_utf8_lossy(&got).into_owned();
                let head = text.to_lowercase();
                let length = head.split("content-length: ").nth(1).and_then(|t| t.lines().next()?.trim().parse().ok()).unwrap_or(0);
                if n == 0 || head.find("\r\n\r\n").is_some_and(|end| got.len() >= end + 4 + length) {
                    break text;
                }
            };
            let body = if text.starts_with("POST") {
                let _ = to.send(text);
                "data: {\"choices\":[{\"delta\":{\"content\":\"fine\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
            } else {
                "{\"data\":[]}"
            };
            let kind = if body.starts_with('{') { "application/json" } else { "text/event-stream" };
            let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    (url, sent)
}

/// The figures of what went to the model are there, and all goes only by what the user said.
#[test]
fn web_requests_are_recorded_if_the_user_says_so() {
    let (home, (url, _sent)) = (home(), service());
    let sessions = home.path().join("sessions");
    let traffic = home.path().join("sessions-traffic");
    let run = |more: &[&str]| {
        let all = [&["--model", "m", "--api", "chat", "--url", &url, "--sessions", sessions.to_str().unwrap(), "-p", "hello"], more].concat();
        let (out, said, told) = misan(home.path(), &all);
        assert!(out.status.success() && said.contains("fine"), "{said} {told}");
    };
    let shown = || {
        let opened = misan_import::open(&sessions, None, &|_| {}).unwrap();
        let db = misan_database::Database::open(opened.place.clone()).unwrap();
        misan_plugin_traffic::Recording::for_days(&db, &traffic, None).unwrap().command("", 0).unwrap_or_else(|e| e)
    };
    run(&[]);
    assert!(!traffic.exists() && shown().contains("not recorded"));
    run(&["--traffic", "2"]);
    let first = shown();
    assert!(first.contains(&format!("model: POST {url}/chat/completions -> 200")) && !first.contains("hello"), "{first}");
    // Off again, nothing new comes, and the old is still there for its time.
    run(&[]);
    assert_eq!(shown(), first);
}

/// Runs it in a home of its own. What it printed, and what it told beside that.
fn misan(home: &Path, args: &[&str]) -> (Output, String, String) {
    std::fs::create_dir_all(home.join("project")).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_misan"));
    let out = c.args(args).current_dir(home.join("project")).env("HOME", home).env("USERPROFILE", home).output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let (said, told) = (text(&out.stdout), text(&out.stderr));
    (out, said, told)
}

fn names(folder: &Path) -> Vec<String> {
    let mut all: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    all.sort();
    all
}

#[test]
fn what_saves_nothing_needs_no_database() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let (url, sent) = service();
    std::fs::create_dir(home.join("record")).unwrap();
    let ask = ["--model", "m", "--url", &url, "--api", "chat", "-p", "hello"];
    // Also what fails before anything could be saved.
    let sessions = home.join("sessions").to_str().unwrap().to_string();
    let wrong = ["--sessions", &sessions, "-p", "hello"];
    for (args, is_right) in [(&["--help"][..], true), (&["--stats", "../record"], true), (&ask, true), (&wrong, false)] {
        let (out, said, told) = misan(home, args);
        assert_eq!(out.status.success(), is_right, "{args:?}: {told}");
        assert!(!is_right || !said.is_empty() && told.is_empty(), "{args:?}: {told}");
    }
    assert!(sent.recv().unwrap().contains("hello"));
    assert_eq!(names(home), ["project", "record"]);
}

#[test]
fn sessions_are_saved_and_go_on_with_a_database_beside_them() {
    let home = home();
    let sessions = home.path().join("sessions");
    let (url, sent) = service();
    std::fs::create_dir(&sessions).unwrap();
    std::fs::write(sessions.join("sessions.db"), OLD).unwrap();
    let run = |more: &[&str]| {
        let all = [&["--model", "m", "--url", &url, "--api", "chat", "--sessions", sessions.to_str().unwrap()][..], more].concat();
        let (out, said, told) = misan(home.path(), &all);
        assert!(out.status.success() && said == "fine\n", "{said} {told}");
        told
    };
    let told = run(&["-p", "the first walnut"]);
    assert!(told.contains("Setting up the database") && told.contains("2 sessions were taken over."), "{told}");
    assert!(sent.recv().unwrap().contains("the first walnut"));
    assert_eq!(run(&["--continue", "-p", "and then"]), "", "only the first start has something to tell");
    assert!(sent.recv().unwrap().contains("the first walnut"), "it goes on with what was said");
    assert_eq!(std::fs::read(sessions.join("sessions.db")).unwrap(), OLD);
    let database = home.path().join("sessions-database");
    assert!(database.join("data").is_dir() && !database.join("data/postmaster.pid").exists(), "the server ended with it");
    // Named anew, it is another one.
    let there = home.path().join("other");
    misan_database::testing::bring_programs(&there).unwrap();
    let told = run(&["--database", there.to_str().unwrap(), "-p", "x"]);
    assert!(there.join("data").is_dir() && told.contains("sessions-database"), "{told}");
}

/// Before 30 MB are fetched into it, and a server is set up there.
#[test]
fn nothing_is_made_in_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
    for (sessions, database) in [("project/s", None), ("s", Some("project/db")), ("project/../project/new/s", None)] {
        let mut args = vec!["--model".to_string(), "m".into(), "--window".into(), "9000".into(), "--sessions".into(), at(sessions)];
        args.extend(database.iter().flat_map(|d| ["--database".to_string(), at(d)]));
        args.extend(["-p".into(), "hello".into()]);
        let (out, _, told) = misan(dir.path(), &args.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(!out.status.success() && told.contains("must not lie in the project"), "{told}");
        assert!(names(&dir.path().join("project")).is_empty() && names(dir.path()) == ["project"]);
    }
}

/// The text says to name another folder, so it also has to say how.
#[test]
fn a_database_that_can_not_be_started_says_how_to_name_another_folder() {
    let dir = tempfile::tempdir().unwrap();
    // PostgreSQL can't have this in the name of its folder.
    let sessions = dir.path().join(if cfg!(windows) { "a%b" } else { "a$b" });
    let (out, _, told) = misan(dir.path(), &["--model", "m", "--window", "9000", "--sessions", sessions.to_str().unwrap(), "-p", "hello"]);
    assert!(!out.status.success() && told.contains("Name another folder") && told.contains("--database"), "{told}");
    assert_eq!(names(dir.path()), ["project"]);
}

/// Then what the agent writes there would be in the project, and the program still has to work.
#[test]
fn it_works_in_the_folder_of_the_user_without_tools_by_agents() {
    let dir = tempfile::tempdir().unwrap();
    let (url, sent) = service();
    let project = dir.path().to_str().unwrap();
    let (out, said, told) = misan(dir.path(), &["--model", "m", "--url", &url, "--api", "chat", "--project", project, "-p", "hello"]);
    assert!(out.status.success() && said == "fine\n", "{told}");
    let there = sent.recv().unwrap();
    assert!(there.contains("ToolScript") && !there.contains("ToolDraft"));
    let (_, _, _) = misan(dir.path(), &["--model", "m", "--url", &url, "--api", "chat", "-p", "hello"]);
    assert!(sent.recv().unwrap().contains("ToolDraft"));
}
