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
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let (at, got) = (l.local_addr().unwrap(), Arc::new(Mutex::new(String::new())));
    let log = got.clone();
    std::thread::spawn(move || {
        let mut n = 0;
        for s in l.incoming() {
            let mut s = BufReader::new(s.unwrap());
            let (mut line, mut len, mut is_post) = (String::new(), 0, false);
            while s.read_line(&mut line).unwrap_or(0) > 2 {
                is_post |= line.starts_with("POST");
                len = line.to_lowercase().strip_prefix("content-length:").map_or(len, |l| l.trim().parse().unwrap());
                line.clear();
            }
            let mut body = vec![0; len];
            s.read_exact(&mut body).unwrap();
            let body = String::from_utf8(body).unwrap();
            let id: u64 = body.rsplit("Terminal ").find_map(|t| t.split_once(" is open")?.0.parse().ok()).unwrap_or(0);
            log.lock().unwrap().push_str(&body);
            let events = match all.get(n).cloned().filter(|_| is_post) {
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
    let pair = native_pty_system().openpty(PtySize { rows: 40, cols: 100, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut c = CommandBuilder::new(env!("CARGO_BIN_EXE_misan"));
    let at = |name: &str| home.path().join(name).to_str().unwrap().to_string();
    c.args(["--model", "m", "--url", &url, "--api", "chat", "--window", "100000", "--sessions", &at("sessions")]);
    c.args(["--record", &at("record"), "--requests", "1"]);
    c.cwd(&project);
    c.env("HOME", home.path());
    c.env("TERM", "xterm-256color");
    let mut child = pair.slave.spawn_command(c).unwrap();
    drop(pair.slave);
    let bytes = Arc::new(Mutex::new(vec![]));
    let (mut out, all) = (pair.master.try_clone_reader().unwrap(), bytes.clone());
    std::thread::spawn(move || {
        let mut part = [0; 4096];
        while let Ok(n @ 1..) = out.read(&mut part) {
            all.lock().unwrap().extend(&part[..n]);
        }
    });
    let mut keys = pair.master.take_writer().unwrap();
    let mut seen = Seen(bytes, 0);
    // A question takes keys only after half a second without one. Typed one by one, or they would count as pasted.
    let mut press = |text: &str| {
        std::thread::sleep(Duration::from_millis(900));
        if text.starts_with('\u{1b}') {
            return keys.write_all(text.as_bytes()).unwrap();
        }
        for c in text.chars() {
            keys.write_all(c.to_string().as_bytes()).unwrap();
            keys.flush().unwrap();
            std::thread::sleep(Duration::from_millis(60));
        }
    };
    seen.until("Ask for something");
    press("go\r");
    for _ in 0..2 {
        seen.until("Allow this?");
        press("y");
    }
    seen.until("Type a password?");
    assert!(seen.text(0).contains("Whatruns:"), "{}", seen.text(0));
    press(&if pastes { format!("\u{1b}[200~{password}\r\u{1b}[201~") } else { password.to_string() });
    seen.until("typed, and not shown");
    press("\r");
    seen.until("all-finished");
    press("/quit\r");
    let end = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < end, "it does not end: {}", seen.text(0));
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(std::fs::read_to_string(project.join("done.txt")).unwrap(), "Welcome Ann\n");
    let sent = sent.lock().unwrap().clone();
    assert!(sent.contains("You typed [hidden: password]") && !sent.contains(password), "{sent}");
    assert!(!seen.text(0).contains(password), "the window drew it");
    // The database with its log, the record, the kept requests, and all else in the home.
    let all = files(home.path(), &right);
    let with = |what: &str, place: &str| all.iter().any(|(p, t)| p.starts_with(home.path().join(place)) && t.contains(what));
    for place in ["sessions-database", "record", ".misan/requests"] {
        assert!(with("bash login.sh", place), "{place} was not looked at");
    }
    let found: Vec<_> = all.iter().filter(|(_, t)| t.contains(password)).map(|(p, _)| p).collect();
    assert!(found.is_empty(), "{found:?}");
}
