//! Goals on the command line, as a user or a script runs them. Only the model is made up.
#![cfg(unix)]

use misan_testkit::home;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A service whose model plans one item, does it with this command, and judges that all is there.
fn service(command: &'static str) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming() {
            std::thread::spawn(move || serve(s.unwrap(), command));
        }
    });
    url
}

fn serve(mut s: TcpStream, command: &str) {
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
    // The program asks first whether this is Ollama, which can hand on some of its models.
    if text.starts_with("POST /api/") {
        let _ = write!(s, "HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-length: 0\r\n\r\n");
        return;
    }
    let (kind, body) = if text.starts_with("POST") {
        let delta = answer(text.split_once("\r\n\r\n").map_or("", |(_, b)| b), command);
        let end = if delta["tool_calls"].is_null() { "stop" } else { "tool_calls" };
        let piece = serde_json::json!({"choices": [{"delta": delta, "finish_reason": end}]});
        ("text/event-stream", format!("data: {piece}\n\ndata: [DONE]\n\n"))
    } else {
        ("application/json", "{\"data\":[]}".into())
    };
    let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
}

fn answer(body: &str, command: &str) -> serde_json::Value {
    let r: serde_json::Value = serde_json::from_str(body).unwrap();
    let all: String = r["messages"].as_array().unwrap().iter().map(|m| format!("{}\n{}\n", m["content"].as_str().unwrap_or_default(), m["tool_calls"])).collect();
    let call = |name: &str, input: serde_json::Value| {
        let f = serde_json::json!({"name": name, "arguments": input.to_string()});
        serde_json::json!({"tool_calls": [{"index": 0, "id": format!("c{}", all.len()), "type": "function", "function": f}]})
    };
    if let Some(form) = all.split("in this form and with this code:\n").nth(1) {
        let form = form.lines().next().unwrap().replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\"");
        return serde_json::json!({"content": form});
    }
    match () {
        () if all.contains("You are a worker on a task") && !all.contains(command) => call("Bash", serde_json::json!({"command": command})),
        () if all.contains("You are a worker on a task") && !all.contains("I made it") => call("GoalDone", serde_json::json!({"text": "I made it"})),
        () if all.contains("You plan the work") && !all.contains("Make the file") => call("GoalPlan", serde_json::json!({"action": "item", "text": "Make the file"})),
        () => serde_json::json!({"content": "fine"}),
    }
}

/// A command for the worker that takes this long.
fn slow(home: &Path, seconds: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(home.join("project")).unwrap();
    let file = home.join("project/slow.sh");
    std::fs::write(&file, format!("#!/bin/sh\nsleep {seconds}\ntouch made\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn start(home: &Path, url: &str, args: &[&str]) -> Child {
    std::fs::create_dir_all(home.join("project")).unwrap();
    let sessions = home.join("sessions").to_str().unwrap().to_string();
    let mut c = Command::new(env!("CARGO_BIN_EXE_misan"));
    c.args(args).args(["--model", "m", "--url", url, "--api", "chat", "--window", "60000", "--sessions", &sessions]);
    c.current_dir(home.join("project")).env("HOME", home).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}

/// Its exit code, or nothing if it is still there after that long. Then it is ended.
fn ends(c: &mut Child, most: u64) -> Option<i32> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(most) {
        if let Some(s) = c.try_wait().unwrap() {
            return Some(s.code().unwrap_or(-1));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    c.kill().unwrap();
    c.wait().unwrap();
    None
}

fn all_of(c: Child) -> (Option<i32>, String) {
    let out = c.wait_with_output().unwrap();
    (out.status.code(), format!("{}\n--\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// The help of the program names it, so it has to work as it stands there.
#[test]
fn the_help_about_goals_is_shown_as_the_help_of_the_program_says() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| Command::new(env!("CARGO_BIN_EXE_misan")).args(args).current_dir(dir.path()).env("HOME", dir.path()).output().unwrap();
    let help = String::from_utf8(run(&["--help"]).stdout).unwrap();
    assert!(help.contains("misan goal help shows what there is"));
    for args in [&["goal", "help"][..], &["goal", "--help"]] {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

/// Such as `misan goal set ... | head -1`. The goal may end or be paused, but the program must not stay for ever with nobody at work.
#[test]
fn a_reader_that_goes_away_leaves_no_program_that_hangs() {
    let home = home();
    let url = service("./slow.sh");
    slow(home.path(), 1);
    let mut c = start(home.path(), &url, &["goal", "set", "Have a file", "--check", "test -f made", "--allow", "Bash(./slow.sh)"]);
    let mut out = BufReader::new(c.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("It begins now.") {
        line.clear();
        assert!(out.read_line(&mut line).unwrap() > 0);
    }
    drop(out);
    let code = ends(&mut c, 60);
    let mut told = String::new();
    let _ = c.stderr.take().unwrap().read_to_string(&mut told);
    assert!(code.is_some(), "it still runs after a minute: {told}");
}

/// The program was killed while a worker was at an item. There is no other program, so the next goal begins, and none is named.
#[test]
fn after_a_kill_another_goal_begins_and_no_other_program_is_named() {
    let home = home();
    let url = service("./slow.sh");
    slow(home.path(), 30);
    let allow = ["--allow", "Bash(./slow.sh)"];
    let mut c = start(home.path(), &url, &[&["goal", "set", "First"][..], &allow].concat());
    let mut out = BufReader::new(c.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("It begins now.") {
        line.clear();
        assert!(out.read_line(&mut line).unwrap() > 0);
    }
    std::thread::sleep(Duration::from_secs(4));
    c.kill().unwrap();
    c.wait().unwrap();
    slow(home.path(), 0);
    let start_ = Instant::now();
    let (code, told) = all_of(start(home.path(), &url, &[&["goal", "set", "Second"][..], &allow].concat()));
    assert!(code == Some(0) && !told.contains("Another program works"), "after {:?}, {code:?}: {told}", start_.elapsed());
}
