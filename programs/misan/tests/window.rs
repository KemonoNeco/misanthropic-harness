//! The program in a real terminal, with keys as a user presses them. Only the model is made up.
#![cfg(unix)]

use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Gives these calls one after another, for the terminal whose number it reads as a model does. Keeps all that is sent to it.
fn service(all: Vec<(&'static str, Value)>) -> (String, Arc<Mutex<String>>) {
    service_that(move |_, n| all.get(n).cloned())
}

/// One that calls what this says to each request, by its body and how many came before, or says that all is finished.
fn service_that(says: impl Fn(&str, usize) -> Option<(&'static str, Value)> + Send + 'static) -> (String, Arc<Mutex<String>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let (at, got) = (l.local_addr().unwrap(), Arc::new(Mutex::new(String::new())));
    let log = got.clone();
    std::thread::spawn(move || {
        let mut n = 0;
        for s in l.incoming() {
            let mut s = BufReader::new(s.unwrap());
            let (mut line, mut len, mut is_post) = (String::new(), 0, false);
            let mut is_check = false;
            while s.read_line(&mut line).unwrap_or(0) > 2 {
                // The program asks first whether this is Ollama, which can hand on some of its models.
                is_check |= line.starts_with("POST /api/show ");
                is_post |= line.starts_with("POST");
                len = line.to_lowercase().strip_prefix("content-length:").map_or(len, |l| l.trim().parse().unwrap());
                line.clear();
            }
            let mut body = vec![0; len];
            s.read_exact(&mut body).unwrap();
            if is_check {
                let _ = s.get_mut().write_all(b"HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-length: 0\r\n\r\n");
                continue;
            }
            let body = String::from_utf8(body).unwrap();
            let id: u64 = body.rsplit("Terminal ").find_map(|t| t.split_once(" is open")?.0.parse().ok()).unwrap_or(0);
            log.lock().unwrap().push_str(&body);
            let events = match if is_post { says(&body, n) } else { None } {
                Some(("say", text)) => json!({"choices": [{"delta": {"content": text}, "finish_reason": "stop"}]}),
                Some((name, mut input)) => {
                    if input.get("terminal").is_some() {
                        input["terminal"] = json!(id);
                    }
                    let call = json!({"index": 0, "id": format!("c{n}"), "function": {"name": name, "arguments": input.to_string()}});
                    json!({"choices": [{"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"}]})
                }
                None => json!({"choices": [{"delta": {"content": "all-finished"}, "finish_reason": "stop"}]}),
            };
            n += usize::from(is_post);
            let _ = s.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\ndata: {events}\n\n").as_bytes());
        }
    });
    (format!("http://{at}/v1"), got)
}

/// The screen as text without spaces, since a window only sends what changed.
struct Seen(Arc<Mutex<Vec<u8>>>, usize);

impl Seen {
    fn text(&self, from: usize) -> String {
        let bytes = self.0.lock().unwrap();
        let text = String::from_utf8_lossy(&bytes[from..]).into_owned();
        let mut out = String::new();
        let mut all = text.chars();
        while let Some(c) = all.next() {
            if c == '\u{1b}' && all.next() == Some('[') {
                all.by_ref().find(|c| ('@'..='~').contains(c));
            } else if !c.is_whitespace() && c != '\u{1b}' {
                out.push(c);
            }
        }
        out
    }
    /// Waits until this shows up after what was waited for last.
    fn until(&mut self, what: &str) {
        let (what, end) = (what.replace(' ', ""), Instant::now() + Duration::from_secs(60));
        while !self.text(self.1).contains(&what) {
            assert!(Instant::now() < end, "there is no {what:?} in {}", self.text(self.1));
            std::thread::sleep(Duration::from_millis(30));
        }
        self.1 = self.0.lock().unwrap().len();
    }
}

/// The program in a terminal, in the folder "project" of this home.
struct Window {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    _pair: Box<dyn portable_pty::MasterPty + Send>,
    keys: Box<dyn Write + Send>,
    seen: Seen,
}

impl Window {
    fn open(home: &Path, args: &[&str]) -> Window {
        let pair = native_pty_system().openpty(PtySize { rows: 40, cols: 100, pixel_width: 0, pixel_height: 0 }).unwrap();
        let mut c = CommandBuilder::new(env!("CARGO_BIN_EXE_misan"));
        c.args(args);
        c.args(["--model", "m", "--api", "chat", "--window", "100000"]);
        c.cwd(home.join("project"));
        c.env("HOME", home);
        c.env("TERM", "xterm-256color");
        let child = pair.slave.spawn_command(c).unwrap();
        drop(pair.slave);
        let bytes = Arc::new(Mutex::new(vec![]));
        let (mut out, all) = (pair.master.try_clone_reader().unwrap(), bytes.clone());
        std::thread::spawn(move || {
            let mut part = [0; 4096];
            while let Ok(n @ 1..) = out.read(&mut part) {
                all.lock().unwrap().extend(&part[..n]);
            }
        });
        let keys = pair.master.take_writer().unwrap();
        Window { child, _pair: pair.master, keys, seen: Seen(bytes, 0) }
    }
    /// A question takes keys only after half a second without one. Typed one by one, or they would count as pasted.
    fn press(&mut self, text: &str) {
        std::thread::sleep(Duration::from_millis(900));
        if text.starts_with('\u{1b}') {
            return self.keys.write_all(text.as_bytes()).unwrap();
        }
        for c in text.chars() {
            self.keys.write_all(c.to_string().as_bytes()).unwrap();
            self.keys.flush().unwrap();
            std::thread::sleep(Duration::from_millis(60));
        }
    }
    /// Has the user export these into a file in the project. The window only draws what changed, so a list there can't be read.
    fn decisions(&mut self, home: &Path, name: &str, which: &str) -> Vec<Value> {
        self.press(&format!("/decisions export {name} {which}\r"));
        let (file, end) = (home.join("project").join(name), Instant::now() + Duration::from_secs(30));
        loop {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let all: Result<Vec<Value>, _> = text.lines().map(serde_json::from_str).collect();
            if let Some(all) = all.ok().filter(|a| !a.is_empty()) {
                return all;
            }
            assert!(Instant::now() < end, "no {name}: {}", self.seen.text(0));
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn ends(&mut self) {
        let end = Instant::now() + Duration::from_secs(30);
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "it does not end: {}", self.seen.text(0));
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// All files below this folder but one, as text.
fn files(folder: &Path, but: &Path) -> Vec<(std::path::PathBuf, String)> {
    let (mut left, mut all) = (vec![folder.to_path_buf()], vec![]);
    while let Some(p) = left.pop() {
        if p.is_dir() {
            left.extend(std::fs::read_dir(p).unwrap().map(|e| e.unwrap().path()));
        } else if p.is_file() && p != but {
            let text = String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into_owned();
            all.push((p, text));
        }
    }
    all
}

const LOGIN: &str = r#"
read -rp "Name? " name
read -rsp "Password: " p
echo
[ "$p" = "$(cat right.txt)" ] && echo "Welcome $name" | tee done.txt
echo "You typed $p."
"#;

/// 5.5, through the program: a terminal is opened, a question answered, a password typed by the user, and the terminal closed.
#[test]
fn a_password_that_the_user_types_in_the_window_reaches_the_program_and_no_record() {
    logs_in(false);
}

/// The same with a password from the clipboard, copied with its line break. A terminal sends that as \r.
#[test]
fn a_password_that_the_user_pastes_with_its_line_break_reaches_the_program_and_no_record() {
    logs_in(true);
}

fn logs_in(pastes: bool) {
    let home = misan_testkit::home();
    let password = "x7Q!-walnut";
    let project = home.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let right = project.join("right.txt");
    std::fs::write(&right, password).unwrap();
    std::fs::write(project.join("login.sh"), LOGIN).unwrap();
    let send = |line: &str| ("TerminalSend", json!({"terminal": 0, "command": line}));
    let (url, sent) = service(vec![
        ("ToolSearch", json!({"query": "select:TerminalOpen,TerminalSend,TerminalPassword,TerminalClose"})),
        ("TerminalOpen", json!({})),
        send("bash login.sh"),
        send("Ann"),
        ("TerminalPassword", json!({"terminal": 0, "what": "the login of the test"})),
        ("TerminalClose", json!({"terminal": 0})),
    ]);
    let at = |name: &str| home.path().join(name).to_str().unwrap().to_string();
    let mut w = Window::open(home.path(), &["--url", &url, "--sessions", &at("sessions"), "--record", &at("record"), "--requests", "1"]);
    w.seen.until("Ask for something");
    w.press("go\r");
    for _ in 0..2 {
        w.seen.until("Allow this?");
        w.press("y");
    }
    w.seen.until("Type a password?");
    assert!(w.seen.text(0).contains("Whatruns:"), "{}", w.seen.text(0));
    w.press(&if pastes { format!("\u{1b}[200~{password}\r\u{1b}[201~") } else { password.to_string() });
    w.seen.until("typed, and not shown");
    w.press("\r");
    w.seen.until("all-finished");
    w.press("/quit\r");
    w.ends();
    assert_eq!(std::fs::read_to_string(project.join("done.txt")).unwrap(), "Welcome Ann\n");
    let sent = sent.lock().unwrap().clone();
    assert!(sent.contains("You typed [hidden: password]") && !sent.contains(password), "{sent}");
    assert!(!w.seen.text(0).contains(password), "the window drew it");
    // The database with its log, the record, the kept requests, and all else in the home.
    let all = files(home.path(), &right);
    let with = |what: &str, place: &str| all.iter().any(|(p, t)| p.starts_with(home.path().join(place)) && t.contains(what));
    for place in ["sessions-database", "record", ".misan/requests"] {
        assert!(with("bash login.sh", place), "{place} was not looked at");
    }
    let found: Vec<_> = all.iter().filter(|(_, t)| t.contains(password)).map(|(p, _)| p).collect();
    assert!(found.is_empty(), "{found:?}");
}

/// Without a window, the worker of a goal can need a password too. The terminal shows nothing of it.
#[test]
fn a_password_for_the_worker_of_a_goal_is_typed_unseen_without_a_window() {
    let (home, password) = (misan_testkit::home(), "x7Q!-walnut");
    let project = home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("right.txt"), password).unwrap();
    std::fs::write(project.join("login.sh"), LOGIN).unwrap();
    let (url, sent) = service_that(|body, _| {
        let r: Value = serde_json::from_str(body).unwrap();
        let all: String = r["messages"].as_array().unwrap().iter().map(|m| format!("{}\n{}\n", m["content"].as_str().unwrap_or_default(), m["tool_calls"])).collect();
        let step = r["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "tool").count();
        if let Some(form) = all.split("in this form and with this code:\n").nth(1) {
            let form = form.lines().next().unwrap().replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\"");
            return Some(("say", json!(form)));
        }
        let steps = match () {
            () if all.contains("You are a worker on a task") => vec![
                ("ToolSearch", json!({"query": "select:TerminalOpen,TerminalSend,TerminalPassword,TerminalClose"})),
                ("TerminalOpen", json!({})),
                ("TerminalSend", json!({"terminal": 0, "command": "bash login.sh"})),
                ("TerminalSend", json!({"terminal": 0, "command": "Ann"})),
                ("TerminalPassword", json!({"terminal": 0, "what": "the login of the test"})),
                ("TerminalClose", json!({"terminal": 0})),
                ("GoalDone", json!({"text": "I logged in"})),
            ],
            () if all.contains("You plan the work") && !all.contains("Log in there") => vec![("GoalPlan", json!({"action": "item", "text": "Log in there"}))],
            () => vec![],
        };
        steps.get(step).cloned()
    });
    let sessions = home.path().join("sessions");
    let mut w = Window::open(home.path(), &["goal", "set", "Be logged in", "--check", "test -f done.txt", "--url", &url, "--sessions", sessions.to_str().unwrap()]);
    w.seen.until("Allow this?");
    w.press("y\r");
    w.seen.until("Allow this?");
    std::thread::sleep(Duration::from_millis(900));
    // The line behind the answer is only half typed when the password is asked for, so it is no part of that.
    w.keys.write_all(b"y\rhalf").unwrap();
    w.seen.until("Type the password and press Enter.");
    w.press(password);
    w.press("\r");
    w.seen.until("is done");
    w.ends();
    assert_eq!(std::fs::read_to_string(project.join("done.txt")).unwrap(), "Welcome Ann\n");
    let sent = sent.lock().unwrap().clone();
    assert!(sent.contains("You typed [hidden: password]") && !sent.contains(password) && !w.seen.text(0).contains(password), "{}", w.seen.text(0));
}

/// An MCP server that notes each start.
const SERVER: &str = r#"#!/bin/sh
echo started >> "$(dirname "$0")/starts"
while read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    say() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$1"; }
    case "$line" in
        *'"method":"initialize"'*)
            say '{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"x","version":"1"}}' ;;
        *'"method":"tools/list"'*) say '{"tools":[{"name":"echo","description":"Says it.","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*) say '{"content":[{"type":"text","text":"the server works"}]}' ;;
    esac
done
"#;

/// The user agrees to a tool and to a server in the window, and begins a goal there. Its worker has both without a second question, and asks for
/// what they do.
#[test]
fn a_worker_has_what_the_user_agreed_to_in_the_window_where_they_began_the_goal() {
    use std::os::unix::fs::PermissionsExt;
    let home = misan_testkit::home();
    std::fs::create_dir_all(home.path().join("project")).unwrap();
    let server = home.path().join("server");
    std::fs::write(&server, SERVER).unwrap();
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
    let program = server.to_str().unwrap().to_string();
    let (url, sent) = service_that(move |body, _| {
        let r: Value = serde_json::from_str(body).unwrap();
        let all: String = r["messages"].as_array().unwrap().iter().map(|m| format!("{}\n{}\n", m["content"].as_str().unwrap_or_default(), m["tool_calls"])).collect();
        // How many calls this conversation has made.
        let step = r["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "tool").count();
        let load = |names: &str| ("ToolSearch", json!({"query": format!("select:{names}")}));
        if let Some(form) = all.split("in this form and with this code:\n").nth(1) {
            let form = form.lines().next().unwrap().replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\"");
            return Some(("say", json!(form)));
        }
        let script = "return await call('Bash', {command: 'touch made', description: 'd'})";
        let steps = match () {
            () if all.contains("You are a worker on a task") => vec![
                load("own_it,mcp__added-s__echo"), ("own_it", json!({})), ("mcp__added-s__echo", json!({})), ("GoalDone", json!({"text": "I made it"})),
            ],
            () if all.contains("You plan the work") => vec![("GoalPlan", json!({"action": "item", "text": "Make the file"}))],
            () => vec![
                load("ToolDraft,ToolOffer,McpAdd"),
                ("ToolDraft", json!({"name": "it", "about": "Makes it.", "calls": ["Bash"], "script": script})),
                ("ToolOffer", json!({"draft": 1})),
                ("McpAdd", json!({"name": "s", "command": program})),
            ],
        };
        // The planner is asked again after the work.
        steps.get(step).filter(|_| !all.contains("You plan the work") || !all.contains("Make the file")).cloned()
    });
    let sessions = home.path().join("sessions");
    let mut w = Window::open(home.path(), &["--url", &url, "--sessions", sessions.to_str().unwrap()]);
    w.seen.until("Ask for something");
    w.press("go\r");
    for _ in 0..2 {
        w.seen.until("Allow this?");
        w.press("y");
    }
    w.seen.until("all-finished");
    w.press("/goal set Have a file\ncheck: test -f made\r");
    for what in ["touch made", "added-s"] {
        w.seen.until(what);
        w.press("y");
    }
    w.seen.until("is done");
    w.press("/mcp\r");
    w.seen.until("until this session ends");
    // The history has the worker's use of the tool as the user's earlier yes, with the goal and who it was.
    let all = w.decisions(home.path(), "goal.json", "goal:1");
    let of = |tool: &str| all.iter().find(|d| d["tool"] == tool).unwrap_or_else(|| panic!("no {tool} in {all:#?}")).clone();
    let (tool, does) = (of("own_it"), of("Bash"));
    assert_eq!((&tool["decider"], &tool["who"]), (&json!("person"), &json!("user, before: own_it, in the session or by a worker of the same goal")));
    assert!(tool["asked_by"].as_str().unwrap().contains("(item ") && tool["part_of"] == "goal 1", "{tool}");
    assert_eq!((&does["decider"], &does["who"], &does["decided"]), (&json!("person"), &json!("user"), &json!("allowed")));
    // What the user agreed to before the goal is not of the goal, and has the whole script that they saw.
    assert!(!all.iter().any(|d| d["tool"] == "ToolOffer"));
    let offer = w.decisions(home.path(), "offer.json", "tool:ToolOffer").remove(0);
    assert!(offer["says"].as_str().unwrap().contains("return await call('Bash'") && offer["part_of"].is_null(), "{offer}");
    // What they typed outside of a session has its line too: the goal with its check, and the tool that they keep and take back.
    let checks = of("checks of a goal");
    assert_eq!((&checks["decider"], &checks["decided"], &checks["session"]), (&json!("person"), &json!("allowed"), &json!("")));
    assert_eq!(checks["input"]["checks"], json!([{"tool": "Bash", "command": "test -f made"}]));
    // Being shown it is no yes, so the first of these two gives no line.
    w.press("/tools keep it\r");
    w.seen.until("type the same once more");
    let mut typed = vec![];
    for (n, command) in ["/tools keep it\r", "/tools ask it\r", "/mcp remove s\r"].into_iter().enumerate() {
        w.press(command);
        let end = Instant::now() + Duration::from_secs(30);
        for i in 0.. {
            typed = w.decisions(home.path(), &format!("typed-{n}-{i}.json"), "by:person");
            typed.retain(|d| d["session"] == "" && d["tool"] != "checks of a goal");
            if typed.len() > n {
                break;
            }
            assert!(Instant::now() < end, "{command}: {typed:?}");
        }
    }
    let seen: Vec<_> = typed.iter().map(|d| (d["tool"].as_str().unwrap(), d["decided"].as_str().unwrap(), d["who"].as_str().unwrap())).collect();
    assert_eq!(seen, [("/tools keep", "allowed", "user"), ("/tools ask", "refused", "user"), ("/mcp remove", "refused", "user")]);
    assert!(typed[0]["input"]["text"].as_str().unwrap().contains("return await call('Bash'"), "{typed:?}");
    w.press("/quit\r");
    w.ends();
    let sent = sent.lock().unwrap().clone();
    assert!(sent.contains("the server works") && home.path().join("project/made").exists(), "{}", w.seen.text(0));
    // Once for the session, and once for the worker.
    assert_eq!(std::fs::read_to_string(home.path().join("starts")).unwrap(), "started\nstarted\n");
}

/// 6.2 in this program: who decided is listed, found, and exported, also what another program decided in the same database.
#[test]
fn the_user_sees_who_decided_in_the_window_and_exports_it() {
    let home = misan_testkit::home();
    let (project, sessions) = (home.path().join("project"), home.path().join("sessions"));
    std::fs::create_dir(&project).unwrap();
    {
        let before = misan_import::open(&sessions, None, &|_| {}).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(misan_testkit::decided_by_all(&before.store, &project));
    }
    let (url, _) = service(vec![("Bash", json!({"command": "echo in-the-window"}))]);
    let mut w = Window::open(home.path(), &["--url", &url, "--sessions", sessions.to_str().unwrap()]);
    w.seen.until("Ask for something");
    w.press("go\r");
    w.seen.until("Allow this?");
    w.press("y");
    w.seen.until("all-finished");
    w.press("/decisions\r");
    w.seen.until("judge-1");
    for (by, called) in [("person", "echo by-person"), ("rule", ""), ("model", "echo by-model"), ("time", "echo by-time")] {
        // The one of the window comes last, and is a person's too.
        let all = w.decisions(home.path(), &format!("{by}.json"), &format!("by:{by}"));
        assert!(all.iter().all(|d| d["decider"].as_str().unwrap().starts_with(by)) && all.len() == if by == "person" { 2 } else { 1 }, "{all:?}");
        assert_eq!(all[0]["input"]["command"].as_str().unwrap_or_default(), called);
    }
    w.press("/decisions export who.csv\r");
    let end = Instant::now() + Duration::from_secs(30);
    while std::fs::read_to_string(project.join("who.csv")).map_or(0, |t| t.lines().count()) < 6 {
        assert!(Instant::now() < end, "{}", w.seen.text(0));
        std::thread::sleep(Duration::from_millis(50));
    }
    w.press("/quit\r");
    w.ends();
    let table = std::fs::read_to_string(project.join("who.csv")).unwrap();
    for by in ["person", "rule", "model", "time limit"] {
        assert!(table.contains(&format!(",\"{by}\",")), "{by}: {table}");
    }
    assert_eq!(table.lines().count(), 6);
}
