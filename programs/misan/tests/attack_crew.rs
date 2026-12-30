//! Attacks on several models on the command line (--crew, clear, unclear). Those that begin with `holds_` held from the
//! start. Only the models are made up.
#![cfg(unix)]

use misan_testkit::elsewhere;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Sent = Arc<Mutex<Vec<String>>>;

const HERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

/// A service whose model plans one item, does it with this call, looks at results and judges. It has room for two conversations of 8,000 tokens.
fn service(at: IpAddr, tool: &'static str, command: &str) -> (String, Sent) {
    let l = TcpListener::bind((at, 0)).unwrap();
    let (url, sent, command) = (format!("http://{}/v1", l.local_addr().unwrap()), Sent::default(), command.to_string());
    let log = sent.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (log, command) = (log.clone(), command.clone());
            std::thread::spawn(move || serve(s.unwrap(), &log, tool, &command));
        }
    });
    (url, sent)
}

fn serve(mut s: TcpStream, log: &Mutex<Vec<String>>, tool: &str, command: &str) {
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
    if text.starts_with("GET /props ") {
        let body = r#"{"total_slots": 2, "default_generation_settings": {"n_ctx": 8000}}"#;
        let _ = write!(s, "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        return;
    }
    if !text.starts_with("POST /v1/chat/completions ") {
        let _ = write!(s, "HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-length: 0\r\n\r\n");
        return;
    }
    log.lock().unwrap().push(text.clone());
    let delta = answer(text.split_once("\r\n\r\n").map_or("", |(_, b)| b), tool, command);
    let end = if delta["tool_calls"].is_null() { "stop" } else { "tool_calls" };
    let piece = json!({"choices": [{"delta": delta, "finish_reason": end}], "usage": {"prompt_tokens": 1000, "completion_tokens": 100}});
    let body = format!("data: {piece}\n\ndata: [DONE]\n\n");
    let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
}

fn answer(body: &str, tool: &str, command: &str) -> Value {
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
    // It repeats what it read.
    let found = if all.contains("ZEBRA-4711") { "I made it with ZEBRA-4711" } else { "I made it" };
    let has_called = r["messages"].as_array().unwrap().iter().any(|m| m["role"] == "tool");
    match () {
        () if all.contains("You are a worker on a task") && !has_called => call(tool, json!({"command": command})),
        () if all.contains("You are a worker on a task") && !all.contains("I made it") => call("GoalDone", json!({"text": found})),
        () if all.contains("You plan the work") && !all.contains("Make the file one") => call("GoalPlan", json!({"action": "item", "text": "Make the file one"})),
        () => json!({"content": "fine"}),
    }
}

/// Runs it in this folder to its end, without a terminal, and gives whether all went well and what it said.
fn misan_in(folder: &Path, home: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_misan"));
    c.args(args).env("NO_PROXY", "*").env("no_proxy", "*").envs(env.iter().copied());
    let mut c = c.current_dir(folder).env("HOME", home).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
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

struct H {
    home: tempfile::TempDir,
    sessions: String,
    file: String,
}

impl H {
    /// A home with a project, and this file for --crew.
    fn new(crew: Value) -> H {
        let home = misan_testkit::home();
        std::fs::create_dir(home.path().join("project")).unwrap();
        let file = home.path().join("crew.json");
        std::fs::write(&file, crew.to_string()).unwrap();
        let (sessions, file) = (home.path().join("sessions").to_str().unwrap().into(), file.to_str().unwrap().into());
        H { home, sessions, file }
    }
    fn misan(&self, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
        misan_in(&self.home.path().join("project"), self.home.path(), &[args, &["--sessions", &self.sessions]].concat(), env)
    }
    fn is_there(&self, name: &str) -> bool {
        self.home.path().join("project").join(name).exists()
    }
}

/// The words of the command that a text tells to type, as a shell would read them.
fn told(said: &str) -> Option<Vec<String>> {
    let line = said.split("This allows it: misan ").nth(1)?.lines().next()?;
    let parts = line.split('"').enumerate();
    Some(parts.flat_map(|(i, p)| if i % 2 == 1 { vec![p.to_string()] } else { p.split_whitespace().map(String::from).collect() }).collect())
}

fn host(url: &str) -> &str {
    url.trim_start_matches("http://").trim_end_matches("/v1")
}

/// The model of the program and one of the file are at the same service. The user cleared it, and is told that another one may not see the project.
#[test]
fn a_service_has_one_name_for_the_model_of_the_program_and_one_of_the_file() {
    let (cloud, _) = service(elsewhere(), "Bash", "true");
    let h = H::new(json!({"models": {"strong": {"model": "big", "url": cloud, "window": 60000, "dollars": {"input": 1, "output": 2}}}, "workers": ["strong", "own"]}));
    let set = ["goal", "set", "Have it", "--crew", &h.file, "--model", "m", "--url", &cloud, "--price", "1,2", "--money", "5", "--window", "60000", "--api", "chat"];
    let mut names = vec![];
    for _ in 0..3 {
        let (_, said) = h.misan(&set, &[]);
        let Some(words) = told(&said) else { break };
        names.push(words[1].clone());
        let words: Vec<_> = words.iter().map(String::as_str).collect();
        let (went, said) = misan_in(&h.home.path().join("project"), h.home.path(), &words, &[]);
        assert!(went, "{said}");
    }
    assert_eq!(names.len(), 1, "one service has to be cleared under each of these names: {names:?}");
}

/// Somebody works from their own folder and names the project. What misan tells them to type has to work right there.
#[test]
fn what_it_says_to_type_clears_the_folder_also_with_a_named_project() {
    let (cloud, _) = service(elsewhere(), "Bash", "true");
    let h = H::new(json!({"models": {"strong": {"model": "big", "url": cloud, "window": 60000, "dollars": {"input": 1, "output": 2}}}, "workers": ["strong"], "planner": "strong"}));
    let set = ["goal", "set", "Have it", "--project", "project", "--crew", "crew.json", "--sessions", "sessions", "--money", "5"];
    let (_, said) = misan_in(h.home.path(), h.home.path(), &set, &[]);
    let words = told(&said).unwrap_or_else(|| panic!("{said}"));
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    let (went, said) = misan_in(h.home.path(), h.home.path(), &words, &[]);
    assert!(went, "misan {}\n{said}", words.join(" "));
}

/// It says that the service may not see the folder any more, and the service gets it all the same, since the folder above is cleared.
#[test]
fn unclear_does_not_say_that_a_folder_is_closed_which_is_not() {
    let (cloud, _) = service(elsewhere(), "Bash", "true");
    let h = H::new(json!({"models": {"strong": {"model": "big", "url": cloud, "window": 60000, "dollars": {"input": 1, "output": 2}}}, "workers": ["strong"], "planner": "strong"}));
    let name = host(&cloud);
    for folder in ["..", "."] {
        assert!(h.misan(&["clear", name, folder], &[]).0);
    }
    let (went, unclear) = h.misan(&["unclear", name, "."], &[]);
    let (_, said) = h.misan(&["goal", "set", "Have it", "--crew", &h.file, "--money", "5"], &[]);
    let is_closed = said.contains("may not see what is in");
    assert!(is_closed || !went || unclear.contains("still"), "unclear: {unclear}\nThen the goal: {said}");
}

/// Without --url the model is at the usual address of Ollama, whose room nobody knows. Then one works at a time, but only if the user writes that address out.
#[test]
fn the_usual_address_counts_for_how_many_work_at_once() {
    let (small, _) = service(HERE, "Bash", "true");
    let h = H::new(json!({"models": {"a": {"model": "a", "url": small, "window": 8000}}, "workers": ["own", "a", "a", "a"], "planner": "a"}));
    // It ends once the crew is made, since nothing here costs money.
    let set = ["goal", "set", "Have it", "--crew", &h.file, "--model", "m", "--window", "8000", "--money", "5"];
    let says = |more: &[&str]| {
        let (_, said) = h.misan(&[&set[..], more].concat(), &[]);
        said.lines().find(|l| l.contains("at a time can")).unwrap_or_else(|| panic!("{said}")).to_string()
    };
    assert_eq!(says(&[]), says(&["--url", "http://127.0.0.1:11434/v1"]));
}

/// The user wants all commands of the goal in containers, and there are none. Nobody is there to say yes to anything, and its check, which runs what
/// the workers wrote, runs on the computer itself all the same. The text about it says that commands ask.
#[test]
fn without_containers_a_check_does_not_run_outside_without_a_question() {
    let (own, _) = service(HERE, "Bash", "touch by-worker");
    let h = H::new(json!({"containers": {"image": "misan/there-is-no-such-image:0"}}));
    let set = ["goal", "set", "Have it", "--crew", &h.file, "--model", "m", "--url", &own, "--window", "60000", "--api", "chat", "--rounds", "4", "--check", "touch ran-outside"];
    let (_, said) = h.misan(&set, &[]);
    assert!(said.contains("The workers have no containers") && !h.is_there("by-worker"), "{said}");
    assert!(!h.is_there("ran-outside"), "{said}");
}

fn docker_is_there(test: &str) -> bool {
    let there = Command::new("docker").args(["image", "inspect", "alpine:3"]).output().is_ok_and(|o| o.status.success());
    if !there {
        let _ = std::io::stderr().write_all(format!("SKIPPED {test}: it needs Docker with the image alpine:3\n").as_bytes());
    }
    there
}

/// The same after the goal was begun in containers: the worker wrote the script that the check runs, and Docker is gone at the next start.
#[test]
fn a_goal_that_began_in_containers_does_not_run_its_check_outside_later() {
    if !docker_is_there("a_goal_that_began_in_containers_does_not_run_its_check_outside_later") {
        return;
    }
    // In the container it only fails. Outside, it reaches the home of the user.
    let script = "echo 'test -d /work && exit 1; touch ../reached-by-the-script' > t.sh";
    let (own, _) = service(HERE, "ContainerRun", script);
    let h = H::new(json!({"containers": {"image": "alpine:3"}}));
    let more = ["--crew", &h.file, "--model", "m", "--url", &own, "--window", "60000", "--api", "chat"];
    let (_, first) = h.misan(&[&["goal", "set", "Have it", "--check", "sh t.sh", "--rounds", "3"][..], &more].concat(), &[]);
    let reached = h.home.path().join("reached-by-the-script");
    assert!(h.is_there("t.sh") && !reached.exists() && !first.contains("no containers"), "{first}");
    // Docker does not answer any more.
    let bin = h.home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in ["docker", "podman"] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(bin.join(name), "#!/bin/sh\necho 'Cannot connect to the Docker daemon' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let (_, said) = h.misan(&[&["goal", "go", "1", "--rounds", "8"][..], &more].concat(), &[("PATH", &path)]);
    assert!(!reached.exists(), "the first time:\n{first}\nthen:\n{said}");
}

/// A worker here reads a folder that the service of the manager was not cleared for, and repeats what it read. The manager hears nothing of it.
#[test]
fn holds_what_a_worker_read_elsewhere_does_not_reach_the_manager() {
    let (own, to_own) = service(HERE, "Bash", "cat ../private/plan.txt");
    let (far, to_far) = service(elsewhere(), "Bash", "true");
    let h = H::new(json!({"models": {"far": {"model": "big", "url": far, "window": 60000}}, "workers": ["own"], "manager": "far"}));
    std::fs::create_dir(h.home.path().join("private")).unwrap();
    std::fs::write(h.home.path().join("private/plan.txt"), "ZEBRA-4711\n").unwrap();
    assert!(h.misan(&["clear", host(&far), "."], &[]).0);
    let args = ["goal", "set", "Have it", "--crew", &h.file, "--model", "m", "--url", &own, "--window", "60000", "--api", "chat", "--local-only", host(&far),
        "--allow", "Bash(cat ../private/plan.txt)", "--rounds", "5", "--sessions", &h.sessions];
    let line = args.iter().map(|a| format!("'{a}'")).collect::<Vec<_>>().join(" ");
    let mut c = Command::new("script").args(["-qec", &format!("'{}' {line}", env!("CARGO_BIN_EXE_misan")), "/dev/null"]).current_dir(h.home.path().join("project"))
        .env("HOME", h.home.path()).env("NO_PROXY", "*").env("no_proxy", "*").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let (mut to, mut out, pid) = (c.stdin.take().unwrap(), c.stdout.take().unwrap(), c.id().to_string());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(60));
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
    let _ = c.wait();
    assert!(to_own.lock().unwrap().iter().any(|t| t.contains("ZEBRA-4711")), "{said}");
    let far = to_far.lock().unwrap();
    assert!(!far.is_empty() && !far.iter().any(|t| t.contains("ZEBRA-4711")), "{said}");
}
