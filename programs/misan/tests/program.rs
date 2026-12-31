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
    service_that(|_| "data: {\"choices\":[{\"delta\":{\"content\":\"fine\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into())
}

/// One that says this to the body of each request.
fn service_that(says: impl Fn(&str) -> String + Send + 'static) -> (String, Receiver<String>) {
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
            // The program asks first whether this is Ollama, which can hand on some of its models.
            if text.starts_with("POST /api/show ") {
                let _ = write!(s, "HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-length: 0\r\n\r\n");
                continue;
            }
            let body = if text.starts_with("POST") {
                let body = says(text.split_once("\r\n\r\n").map_or("", |(_, b)| b));
                let _ = to.send(text);
                body
            } else {
                "{\"data\":[]}".into()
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
    // Whoever runs the tests can have a proxy, and then no command is recorded.
    for name in ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"] {
        c.env_remove(name);
    }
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

/// What a model says to a request, as a piece of its stream: a call of a tool, or a text.
fn answer(body: &str) -> serde_json::Value {
    let r: serde_json::Value = serde_json::from_str(body).unwrap();
    let all: String = r["messages"].as_array().unwrap().iter().map(|m| format!("{}\n{}\n", m["content"].as_str().unwrap_or_default(), m["tool_calls"])).collect();
    let call = |name: &str, input: serde_json::Value| {
        let f = serde_json::json!({"name": name, "arguments": input.to_string()});
        serde_json::json!({"tool_calls": [{"index": 0, "id": format!("c{}", all.len()), "type": "function", "function": f}]})
    };
    let says = |t: &str| serde_json::json!({"content": t});
    if let Some(form) = all.split("in this form and with this code:\n").nth(1) {
        // Who judges fills in the form.
        let form = form.lines().next().unwrap().replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\"");
        return says(&form);
    }
    match () {
        () if all.contains("You are a worker on a task") && !all.contains("touch made") => call("Bash", serde_json::json!({"command": "touch made"})),
        () if all.contains("You are a worker on a task") && !all.contains("I made it") => call("GoalDone", serde_json::json!({"text": "I made it"})),
        () if all.contains("You plan the work") && !all.contains("Make the file") => call("GoalPlan", serde_json::json!({"action": "item", "text": "Make the file"})),
        () => says("fine"),
    }
}

/// Plays all agents of a goal.
#[cfg(unix)]
fn everybody(body: &str) -> String {
    let delta = answer(body);
    let end = if delta["tool_calls"].is_null() { "stop" } else { "tool_calls" };
    let usage = serde_json::json!({"prompt_tokens": 1_000, "completion_tokens": 100});
    let piece = serde_json::json!({"choices": [{"delta": delta, "finish_reason": end}], "usage": usage});
    format!("data: {piece}\n\ndata: [DONE]\n\n")
}

/// A model on another computer works on no goal before its price and a limit are named, and the user saw where all that goes. That it then does is
/// tested in the assistant.
#[test]
#[cfg(unix)]
fn a_model_that_costs_money_needs_a_price_a_limit_and_a_yes() {
    let home = home();
    // An address for documents, where nobody is. Nothing is sent there before the user said yes, so this needs no network.
    let url = "http://192.0.2.1:9/v1";
    let sessions = home.path().join("sessions");
    let run = |more: &[&str]| {
        let all = [more, &["--model", "m", "--url", url, "--api", "chat", "--window", "60000", "--allow", "Bash(touch made)", "--sessions", sessions.to_str().unwrap()][..]].concat();
        misan(home.path(), &all)
    };
    let set = ["goal", "set", "Have a file", "--check", "test -f made"];
    let (out, _, told) = run(&set);
    assert!(!out.status.success() && told.contains("costs money") && told.contains("--price"), "{told}");
    let (out, _, told) = run(&[&set[..], &["--price", "1,2"]].concat());
    assert!(!out.status.success() && told.contains("costs money") && told.contains("money: 5"), "{told}");
    // The service gets what the goal needs of the project, so that is shown first, and nobody is there to say yes.
    let (out, _, told) = run(&[&set[..], &["--price", "1,2", "--money", "0.50"]].concat());
    assert!(!out.status.success() && told.contains("at most $0.50") && told.contains("Nobody is there to say yes"), "{told}");
}

/// A goal from the command line to its end, with all agents, over the same service as any session. Nobody sits at the terminal.
#[test]
#[cfg(unix)]
fn a_goal_is_set_on_the_command_line_and_worked_on_until_it_is_reached() {
    let home = home();
    let (url, sent) = service_that(everybody);
    let sessions = home.path().join("sessions");
    let run = |more: &[&str]| {
        let all = [more, &["--model", "m", "--url", &url, "--api", "chat", "--window", "60000", "--sessions", sessions.to_str().unwrap()][..]].concat();
        misan(home.path(), &all)
    };
    let (out, said, told) = run(&["goal", "set", "Have a file", "--check", "test -f made", "--rounds", "9", "--allow", "Bash(touch made)"]);
    assert!(out.status.success(), "{said}\n{told}");
    assert!(said.contains("It begins now.") && said.contains("Goal 1, Have a file, is done.") && said.contains("9 rounds"), "{said}\n{told}");
    assert!(home.path().join("project/made").exists());
    let asked = sent.try_iter().count();
    let (out, said, told) = run(&["goal"]);
    assert!(out.status.success() && said.contains("1  is done: Have a file"), "{said} {told}");

    // To go on is a yes to its checks again, so it needs nobody at a terminal. What runs stands in the answer.
    let (out, said, told) = run(&["goal", "no", "1", "it is the wrong one"]);
    assert!(out.status.success() && said.contains("goes on with what you said.\nThese run in ") && said.contains(": test -f made"), "{said} {told}");
    assert!(sent.try_iter().count() > 0, "{said} {told}");
    let (out, _, told) = misan(home.path(), &["goal", "set", "More", "--model", "m", "--window", "9000", "--url", "https://api.example.com/v1", "--sessions", sessions.to_str().unwrap()]);
    assert!(!out.status.success() && told.contains("costs money"), "{told}");
    assert_eq!(sent.try_iter().count(), 0, "after {asked} requests nothing more was asked");
    let (out, said, _) = run(&["goal", "help"]);
    assert!(out.status.success() && said.contains("misan goal set TEXT") && said.contains("--freeze PATH"), "{said}");
}

/// A worker and a helper of it each ask the web by a command. The worker names the request of its helper as evidence, and the goal closes. That
/// request is there after the set time, and the other one is gone. With the goal, it goes too.
#[test]
#[cfg(unix)]
fn a_goal_rests_on_a_recorded_request_which_outlives_its_time() {
    use misan_harness::evidence::Evidence;
    use std::time::{Duration, SystemTime};
    let home = home();
    let (web, heard) = service_that(|body| format!("the web knows {body}"));
    std::fs::create_dir(home.path().join("project")).unwrap();
    std::fs::write(home.path().join("project/ask.sh"), format!("curl -sS -d from-$1 {web} >> made\necho asked from-$1")).unwrap();
    let ask = |who: &str| serde_json::json!({"command": format!("sh ask.sh {who}")});
    let (url, _sent) = service_that(move |body| {
        let r: serde_json::Value = serde_json::from_str(body).unwrap();
        let all: String = r["messages"].as_array().unwrap().iter().map(|m| format!("{}\n{}\n", m["content"].as_str().unwrap_or_default(), m["tool_calls"])).collect();
        let call = |name: &str, input: serde_json::Value| {
            let f = serde_json::json!({"name": name, "arguments": input.to_string()});
            serde_json::json!({"tool_calls": [{"index": 0, "id": format!("c{}", all.len()), "type": "function", "function": f}]})
        };
        // What stands behind the last of these words, up to a space or a colon.
        let after = |words: &str| all.rsplit_once(words).map(|(_, t)| t.split([' ', ':']).next().unwrap().to_string());
        let done = |calls: &[i64], brought: &[&str]| call("GoalDone", serde_json::json!({"text": "I made it", "calls": calls, "brought": brought}));
        let numbers = after("Your last calls are:\n").map(|n| n.parse().unwrap());
        let delta = match all.contains("You are a worker on a task") {
            true if !all.contains("asked from-worker") => call("Bash", ask("worker")),
            true if !all.contains("Ask the web as well") => call("Agent", serde_json::json!({"description": "Ask too", "prompt": "Ask the web as well."})),
            // It learns the numbers from what a wrong one gets, as a model does.
            true if numbers.is_none() => done(&[], &["request 0"]),
            true if !all.contains("The newest of yours are:") => done(&[numbers.unwrap()], &["request 0"]),
            true if !all.contains("is handed in") => done(&[numbers.unwrap()], &[&format!("request {}", &after("The newest of yours are:\nrequest ").unwrap()[..8])]),
            true => serde_json::json!({"content": "Handed in."}),
            false if all.contains("Ask the web as well") && !all.contains("asked from-helper") => call("Bash", ask("helper")),
            false if all.contains("Ask the web as well") => serde_json::json!({"content": "I asked."}),
            _ => answer(body),
        };
        let end = if delta["tool_calls"].is_null() { "stop" } else { "tool_calls" };
        format!("data: {}\n\ndata: [DONE]\n\n", serde_json::json!({"choices": [{"delta": delta, "finish_reason": end}]}))
    });
    let sessions = home.path().join("sessions");
    let (out, said, told) = misan(home.path(), &[
        "goal", "set", "Have a file", "--check", "grep -q from-helper made", "--rounds", "20", "--allow", "Bash(sh ask.sh *)",
        "--traffic", "1", "--model", "m", "--url", &url, "--api", "chat", "--window", "60000", "--sessions", sessions.to_str().unwrap(),
    ]);
    let asked: Vec<_> = heard.try_iter().collect();
    assert!(out.status.success() && said.contains("Goal 1, Have a file, is done."), "{said}\n{told}\n{asked:?}");
    assert!(asked.len() == 2 && asked[0].contains("from-worker") && asked[1].contains("from-helper"), "{asked:?}");

    let place = misan_import::open(&sessions, None, &|_| {}).unwrap().place.clone();
    let db = misan_database::Database::open(place.clone()).unwrap();
    let store = |later: Duration| {
        let limits = misan_plugin_traffic::Limits { keep: Duration::from_secs(24 * 60 * 60), ..Default::default() };
        misan_plugin_traffic::Store::with(&db, &home.path().join("sessions-traffic"), limits, move || SystemTime::now() + later).unwrap()
    };
    let now = store(Duration::ZERO);
    let of_goal = misan_database::testing::ask(&place, "SELECT DISTINCT session FROM misan.goal_calls WHERE task = 1");
    let found: Vec<_> = of_goal.iter().flat_map(|s| Evidence::newest(&now, s, 100).unwrap()).filter(|(_, line)| line.contains("  command: POST ")).collect();
    assert_eq!(found.len(), 2, "{found:?} in {of_goal:?}");
    // The one of the helper is the newest.
    let kept = now.of_goal("goal 1").unwrap();
    let all: Vec<_> = now.newest(None, 100).unwrap().iter().map(|k| format!("{} {:?} {} {}", k.id, k.session, k.by, k.what.address)).collect();
    assert!(kept.len() == 1 && kept[0].0 == found[0].0, "{kept:?} {found:?} {all:#?} {of_goal:?}");
    let id = &kept[0].0;
    drop(now);

    let later = store(Duration::from_secs(25 * 60 * 60));
    later.tidy().unwrap();
    assert_eq!(later.newest(None, 100).unwrap().iter().map(|k| &k.id).collect::<Vec<_>>(), [id]);
    // The user sees it with the goal, also from a program that records nothing.
    let (out, said, told) = misan(home.path(), &["goal", "show", "1", "--sessions", sessions.to_str().unwrap()]);
    assert!(out.status.success() && said.contains(&format!("request {id}")) && !said.contains("shows nothing"), "{said} {told}");

    let goals = misan_plugin_goals::Goals::open(&db).unwrap().brings(vec![std::sync::Arc::new(later.clone())]);
    let task = goals.tasks().unwrap()[0].id;
    goals.delete(task).unwrap();
    later.tidy().unwrap();
    assert!(later.newest(None, 100).unwrap().is_empty());
}
