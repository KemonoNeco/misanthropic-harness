//! Several workers and a manager on the command line, as the user sets them with --crew. Only the models are made up.
#![cfg(unix)]

use misan_testkit::elsewhere;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// All that was sent to a service, each with its head.
type Sent = Arc<Mutex<Vec<String>>>;

/// A service whose model plans two items, does them, looks at results and judges.
fn service(at: IpAddr) -> (String, Sent) {
    let l = TcpListener::bind((at, 0)).unwrap();
    let (url, sent) = (format!("http://{}/v1", l.local_addr().unwrap()), Sent::default());
    let log = sent.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let log = log.clone();
            std::thread::spawn(move || serve(s.unwrap(), &log));
        }
    });
    (url, sent)
}

fn serve(mut s: TcpStream, log: &Mutex<Vec<String>>) {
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
    if !text.starts_with("POST /v1/chat/completions ") {
        let _ = write!(s, "HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-length: 0\r\n\r\n");
        return;
    }
    let (kind, body) = {
        log.lock().unwrap().push(text.clone());
        let delta = answer(text.split_once("\r\n\r\n").map_or("", |(_, b)| b));
        let end = if delta["tool_calls"].is_null() { "stop" } else { "tool_calls" };
        let piece = json!({"choices": [{"delta": delta, "finish_reason": end}], "usage": {"prompt_tokens": 1000, "completion_tokens": 100}});
        ("text/event-stream", format!("data: {piece}\n\ndata: [DONE]\n\n"))
    };
    let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
}

fn answer(body: &str) -> Value {
    let r: Value = serde_json::from_str(body).unwrap();
    let all: String = r["messages"].as_array().unwrap().iter().map(|m| format!("{}\n{}\n", m["content"].as_str().unwrap_or_default(), m["tool_calls"])).collect();
    let call = |name: &str, input: Value| {
        let f = json!({"name": name, "arguments": input.to_string()});
        json!({"tool_calls": [{"index": 0, "id": format!("c{}", all.len()), "type": "function", "function": f}]})
    };
    if let Some(form) = all.split("in this form and with this code:\n").nth(1) {
        let form = form.lines().next().unwrap().replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\"");
        return json!({"content": form});
    }
    let command = if all.contains("Make the file one") { "./one.sh" } else { "./two.sh" };
    match () {
        () if all.contains("You are a worker on a task") && !all.contains(command) => call("Bash", json!({"command": command})),
        () if all.contains("You are a worker on a task") && !all.contains("I made it") => call("GoalDone", json!({"text": "I made it"})),
        () if all.contains("You plan the work") && !all.contains("Make the file one") => call("GoalPlan", json!({"action": "item", "text": "Make the file one"})),
        () if all.contains("You plan the work") && !all.contains("Make the file two") => call("GoalPlan", json!({"action": "item", "text": "Make the file two"})),
        () => json!({"content": "fine"}),
    }
}

/// Runs it to its end, with this answer to each question before the start, and gives whether all went well and what it said.
fn misan(home: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
    let sessions = home.join("sessions").to_str().unwrap().to_string();
    let mut c = Command::new(env!("CARGO_BIN_EXE_misan"));
    c.args(args).args(["--sessions", &sessions]).envs(env.iter().copied()).env("NO_PROXY", "*").env("no_proxy", "*");
    let mut c = c.current_dir(home.join("project")).env("HOME", home).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    for _ in 0..1_800 {
        if c.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = c.kill();
    let out = c.wait_with_output().unwrap();
    (out.status.success(), format!("{}\n--\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn by(sent: &Sent, words: &str) -> Vec<String> {
    sent.lock().unwrap().iter().filter(|t| t.contains(words)).cloned().collect()
}

const WORKER: &str = "You are a worker on a task";
const PLANNER: &str = "You plan the work";
const ALLOW: [&str; 6] = ["--allow", "Bash(./one.sh)", "--allow", "Bash(./two.sh)", "--api", "chat"];

/// A home whose project has the commands of the workers.
fn home() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let home = misan_testkit::home();
    let project = home.path().join("project");
    std::fs::create_dir(&project).unwrap();
    for name in ["one", "two"] {
        let file = project.join(format!("{name}.sh"));
        std::fs::write(&file, format!("#!/bin/sh\nsleep 2\ntouch {name}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    home
}

/// Two models on this computer, each with an item at the same time. One of them also plans and looks at each result.
#[test]
fn two_models_work_side_by_side_under_a_manager() {
    let home = home();
    let ((own, to_own), (small, to_small)) = (service([127, 0, 0, 1].into()), service([127, 0, 0, 1].into()));
    let file = home.path().join("crew.json");
    let text = json!({
        "models": {"small": {"model": "tiny", "url": small, "window": 60000}},
        "workers": ["own", "small"], "manager": "small", "local_at_once": 2,
    });
    std::fs::write(&file, text.to_string()).unwrap();
    let args = ["goal", "set", "Have both files", "--check", "test -f one && test -f two", "--model", "m", "--url", &own, "--window", "60000", "--crew", file.to_str().unwrap()];
    let (went, said) = misan(home.path(), &[&args[..], &ALLOW].concat(), &[]);
    assert!(went, "{said}");
    assert!(!by(&to_own, WORKER).is_empty() && !by(&to_small, WORKER).is_empty(), "{} {}\n{said}", by(&to_own, WORKER).len(), by(&to_small, WORKER).len());
    assert!(by(&to_own, PLANNER).is_empty() && !by(&to_small, PLANNER).is_empty());
    // It looked at both results before they counted, and nobody else did.
    let looks = |sent: &Sent| sent.lock().unwrap().iter().filter(|t| !t.contains(WORKER) && !t.contains(PLANNER) && t.contains("with this code:")).count();
    assert!(looks(&to_small) >= 2 && looks(&to_own) == 0, "{} {}\n{said}", looks(&to_small), looks(&to_own));
}

/// A service that costs money gets nothing before the user cleared the project for it, named a price and set a limit, and saw where it all goes. Its
/// key reaches it, and no command.
#[test]
fn a_service_works_on_a_goal_once_it_is_cleared_and_its_money_is_limited() {
    let home = home();
    let (cloud, sent) = service(elsewhere());
    let file = home.path().join("crew.json");
    let write = |dollars: bool| {
        let mut strong = json!({"model": "big", "url": cloud, "window": 60000, "key_env": "BIG_KEY"});
        if dollars {
            strong["dollars"] = json!({"input": 1, "output": 2});
        }
        std::fs::write(&file, json!({"models": {"strong": strong}, "workers": ["strong", "strong"], "manager": "strong"}).to_string()).unwrap();
    };
    write(false);
    let key = [("BIG_KEY", "sesame-open")];
    let set = ["goal", "set", "Have both files", "--check", "test -f one && test -f two && test -z \"$BIG_KEY\"", "--crew", file.to_str().unwrap()];
    let run = |more: &[&str]| misan(home.path(), &[&set[..], &ALLOW, more].concat(), &key);

    let (went, said) = run(&["--money", "5"]);
    assert!(!went && said.contains("may not see what is in") && said.contains("misan clear "), "{said}");
    // Just what it said, as it stands there.
    let command = said.split("This allows it: misan ").nth(1).unwrap().lines().next().unwrap().replace('"', "");
    let words: Vec<_> = command.split_whitespace().take(3).collect();
    let (went, said) = misan(home.path(), &words, &[]);
    assert!(went && said.contains("may see what is in"), "{words:?} {said}");

    let (went, said) = run(&["--money", "5"]);
    assert!(!went && said.contains("strong") && said.contains("\"dollars\""), "{said}");
    write(true);
    let (went, said) = run(&[]);
    assert!(!went && said.contains("money: 5"), "{said}");
    // Nobody is there to say yes to where it goes.
    let (went, said) = run(&["--money", "5"]);
    assert!(!went && said.contains("Nobody is there to say yes") && said.contains("strong as the manager at "), "{said}");
    assert!(sent.lock().unwrap().is_empty());

    let service = words[1];
    let (went, said) = misan(home.path(), &["unclear", service, words[2]], &[]);
    assert!(went && said.contains("any more"), "{said}");
    assert!(run(&["--money", "5"]).1.contains("may not see what is in"));
    // Both are in the history as the word of the user.
    let store = misan_import::open(&home.path().join("sessions"), None, &|_| {}).unwrap().store;
    let mut all = store.decisions(&misan_harness::decisions::Wanted { words: "clear".into(), ..Default::default() }, None, 9).unwrap();
    all.reverse();
    let all: Vec<_> = all.iter().map(|d| (d.tool.as_str(), d.input["service"].as_str().unwrap(), d.decided.name(), d.who.as_str())).collect();
    assert_eq!(all, [("clear", service, "allowed", "user"), ("unclear", service, "refused", "user")]);
}

/// The user counts that computer as theirs, so it costs nothing. The project still has to be cleared for it.
#[test]
fn another_computer_of_the_user_works_without_money() {
    let home = home();
    let (box_, sent) = service(elsewhere());
    let host = box_.trim_start_matches("http://").trim_end_matches("/v1").to_string();
    let file = home.path().join("crew.json");
    std::fs::write(&file, json!({"models": {"box": {"model": "big", "url": box_, "window": 60000, "key_env": "BOX_KEY"}}, "workers": ["box", "box"], "planner": "box"}).to_string()).unwrap();
    let (went, said) = misan(home.path(), &["clear", &host, "."], &[]);
    assert!(went, "{said}");
    let args = ["goal", "set", "Have both files", "--check", "test -f one && test -f two && test -z \"$BOX_KEY\"", "--crew", file.to_str().unwrap(), "--local-only", &host];
    let sessions = home.path().join("sessions").to_str().unwrap().to_string();
    // With a terminal, so that somebody can say yes to where it goes.
    let line = args.iter().chain(&ALLOW).chain(&["--sessions", &sessions]).map(|a| format!("'{a}'")).collect::<Vec<_>>().join(" ");
    let program = env!("CARGO_BIN_EXE_misan");
    let mut c = Command::new("script").args(["-qec", &format!("'{program}' {line}"), "/dev/null"]).current_dir(home.path().join("project")).env("HOME", home.path())
        .env("BOX_KEY", "sesame-open").env("NO_PROXY", "*").env("no_proxy", "*").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let (mut to, mut out) = (c.stdin.take().unwrap(), c.stdout.take().unwrap());
    // Whatever happens, it ends.
    let pid = c.id().to_string();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(90));
        let _ = Command::new("kill").arg(pid).status();
    });
    let (mut said, mut buf) = (String::new(), [0; 4096]);
    while let Ok(n @ 1..) = out.read(&mut buf) {
        let is_asked = said.contains("Begin with that?");
        said += &String::from_utf8_lossy(&buf[..n]);
        if !is_asked && said.contains("Begin with that?") {
            to.write_all(b"y\n").unwrap();
        }
    }
    assert!(c.wait().unwrap().success() && said.contains("box as the planner at "), "{said}");
    let sent = sent.lock().unwrap();
    assert!(!sent.is_empty() && sent.iter().all(|t| t.to_lowercase().contains("authorization: bearer sesame-open") && !t.split_once("\r\n\r\n").unwrap().1.contains("sesame")), "{said}");
}
