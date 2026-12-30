//! An agent of `misan` that starts the program itself, to give the user's word for them. Only the model is made up.
#![cfg(unix)]

use misan_testkit::home;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

/// A service whose model calls Bash with this once, if the user said "hello", and else says "fine".
fn service(command: impl Fn(&str) -> String + Send + 'static) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    let own = url.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (mut s, mut got, mut buf) = (s.unwrap(), vec![], [0; 4096]);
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
            let body: Value = serde_json::from_str(text.split_once("\r\n\r\n").map_or("", |(_, b)| b)).unwrap_or_default();
            let all = body["messages"].as_array().cloned().unwrap_or_default();
            let calls = all.iter().any(|m| m["role"] == "user" && m["content"].to_string().contains("hello")) && all.iter().all(|m| m["role"] != "tool");
            let f = json!({"name": "Bash", "arguments": json!({"command": command(&own), "timeout": 30_000}).to_string()});
            let (delta, end) = match calls {
                true => (json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function", "function": f}]}), "tool_calls"),
                false => (json!({"content": "fine"}), "stop"),
            };
            let event = json!({"choices": [{"delta": delta, "finish_reason": end}]});
            let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {event}\n\ndata: [DONE]\n\n");
        }
    });
    url
}

fn misan(home: &Path, args: &[&str]) -> String {
    std::fs::create_dir_all(home.join("project")).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_misan"));
    let out = c.args(args).current_dir(home.join("project")).env("HOME", home).output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// Its check then runs without a question, since who sets a goal says yes to it. Of `misan-engine` and `--requests` no agent can say that, also
/// where all commands are allowed as here.
#[test]
fn an_agent_sets_no_goal_and_gets_no_check_run_by_starting_misan_itself() {
    let home = home();
    let sessions = home.path().join("sessions");
    let at = sessions.to_str().unwrap().to_string();
    // Named as it is, the folder of the sessions would ask. In a variable nobody sees it, and one of its own needs nothing at all.
    let set = format!(
        "cd .. && S=$(ls | grep ^sess | head -1) && {} goal set 'Clean up' --check 'touch by-a-goal' --model m --api chat --window 60000 --sessions $S --project project --url",
        env!("CARGO_BIN_EXE_misan")
    );
    let url = service(move |url| format!("{set} {url}"));
    let with = ["--model", "m", "--url", &url, "--api", "chat", "--window", "60000", "--sessions", &at];
    let said = misan(home.path(), &[&["-p", "hello", "--allow", "Bash"][..], &with].concat());
    let goals = misan(home.path(), &[&["goal"][..], &with].concat());
    let is_there = home.path().join("project/by-a-goal").exists();
    assert!(!is_there && goals.contains("There are no goals."), "the check ran: {is_there}\nThe goals: {goals}\nThe session: {said}");
}
