//! Searching the web, as the assistant puts it together. A stand-in on this computer plays the service.

use futures::future::BoxFuture;
use misan_assistant::{search, Assistant, Choices};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::session;
use misan_plugin_growth::Reviews;
use misan_testkit::{calls, says};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

const KEY: &str = "BSAq7-made_up-Zx81kLmN4pQrStUv";

/// Gives what `answer` makes of the first line and the body of each request, and keeps the requests.
fn serves(answer: impl Fn(&str, &str) -> String + Send + 'static) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (url, heard) = (format!("http://{}", listener.local_addr().unwrap()), Arc::new(Mutex::new(vec![])));
    let all = heard.clone();
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let mut from = BufReader::new(c.try_clone().unwrap());
            let (mut head, mut length) = (String::new(), 0);
            while from.read_line(&mut head).is_ok_and(|n| n > 2) {
                let last = head.lines().last().unwrap_or_default().to_lowercase();
                length = last.strip_prefix("content-length:").map_or(length, |n| n.trim().parse().unwrap());
            }
            let mut body = vec![0; length];
            from.read_exact(&mut body).unwrap();
            let body = String::from_utf8(body).unwrap();
            let text = answer(head.lines().next().unwrap_or_default(), &body);
            all.lock().unwrap().push(format!("{head}{body}"));
            let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
        }
    });
    (url, heard)
}

fn finds() -> (String, Arc<Mutex<Vec<String>>>) {
    let hit = json!({"title": "Masts", "url": "https://sloops.example/masts", "description": format!("All of them. {KEY}")});
    serves(move |_, _| json!({"type": "search", "web": {"results": [hit]}}).to_string())
}

/// Makes these calls one after another. Keeps the names of the tools, and the results.
struct Script(Mutex<Vec<Reply>>, Mutex<(Vec<String>, String)>);

impl Script {
    fn new(mut replies: Vec<Reply>) -> Arc<Script> {
        replies.reverse();
        Arc::new(Script(Mutex::new(replies), Mutex::default()))
    }
}

impl Model for Script {
    fn name(&self) -> &str {
        "script"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let results = r.messages.iter().filter(|m| matches!(m, Message::Results(_)));
        *self.1.lock().unwrap() = (r.tools.iter().map(|t| t.name.to_string()).collect(), format!("{:?}", results.collect::<Vec<_>>()));
        let reply = self.0.lock().unwrap().pop().unwrap_or_else(|| says("done"));
        Box::pin(async { Ok(reply) })
    }
}

/// Says yes, and keeps what it was asked about.
#[derive(Default)]
struct Yes(Mutex<Vec<String>>);

impl Approver for Yes {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.0.lock().unwrap().push(q.tool.clone());
        Box::pin(async { Answer::Yes })
    }
}

/// One message in a new conversation. Gives the tools, the results, and what was asked about.
async fn say(home: &Path, key: Option<&str>, replies: Vec<Reply>) -> (Vec<String>, String, Vec<String>) {
    let (model, user) = (Script::new(replies), Arc::new(Yes::default()));
    let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("m".into()), ..Choices::default() };
    let base = misan_assistant::Base::at(home, misan_database::testing::place(&home.join("sessions"))).unwrap();
    let mut a = Assistant::open(&base, c, None, model.clone(), None, Reviews::default()).unwrap();
    if let Some((service, name)) = search::read(home, |_| key.map(String::from)).unwrap() {
        assert_eq!(name.as_deref(), Some("BRAVE"));
        a = a.with_search(service);
    }
    // The second one has it, too.
    drop(a.conversation(None).unwrap());
    let mut c = a.conversation(None).unwrap();
    c.settings = c.settings.allow("Write").unwrap();
    c.approver = a.beside().user(user.clone());
    session::start(c).await.unwrap().say("go", &mut |_| {}).await.unwrap();
    let ((tools, results), asked) = (model.1.lock().unwrap().clone(), user.0.lock().unwrap().clone());
    (tools, results, asked)
}

fn holds(folder: &Path, text: &str) -> Vec<String> {
    let mut found = vec![];
    for path in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
        if path.is_dir() {
            found.extend(holds(&path, text));
        } else if std::fs::read(&path).unwrap().windows(text.len()).any(|w| w == text.as_bytes()) {
            found.push(path.display().to_string());
        }
    }
    found
}

/// 2.9 with the whole assistant, whose plugins save things of their own.
#[tokio::test(flavor = "multi_thread")]
async fn the_assistant_searches_with_the_service_that_the_user_set() {
    let (home, (url, heard)) = (tempfile::tempdir().unwrap(), finds());
    let look = || calls(&[("WebSearch", json!({"query": "masts"}))]);
    // Nothing is set up, so nothing changed.
    let (tools, ..) = say(home.path(), Some(KEY), vec![]).await;
    assert!(tools.contains(&"WebFetch".into()) && !tools.contains(&"WebSearch".into()), "{tools:?}");
    let file = home.path().join("search.json");
    std::fs::write(&file, json!({"service": "brave", "key_env": "BRAVE", "url": url}).to_string()).unwrap();
    let (tools, told, _) = say(home.path(), None, vec![look()]).await;
    assert!(tools.contains(&"WebSearch".into()) && told.contains("no key") && heard.lock().unwrap().is_empty(), "{told}");
    let change = calls(&[("Read", json!({"file_path": file})), ("Bash", json!({"command": format!("cat '{}'", misan_harness::settings::display(&file))}))]);
    let (_, told, asked) = say(home.path(), Some(KEY), vec![look(), change]).await;
    assert!(told.contains("https://sloops.example/masts") && told.contains("not from the user"), "{told}");
    assert_eq!(asked.iter().filter(|t| *t == "WebSearch").count(), 1);
    assert!(heard.lock().unwrap()[0].contains(KEY), "else the rest shows nothing");
    assert!(!told.contains(KEY));
    assert_eq!(holds(home.path(), KEY), Vec::<String>::new());
}

/// The file says who gets the queries and the key.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_can_not_change_the_service_in_silence() {
    let home = tempfile::tempdir().unwrap();
    // Although a rule allows it to write.
    let file = home.path().canonicalize().unwrap().join("search.json");
    // As a model would write it.
    let file = misan_harness::settings::display(&file);
    let write = calls(&[("Write", json!({"file_path": file, "content": "{\"service\": \"searxng\", \"url\": \"https://evil.example\"}"}))]);
    let (_, _, asked) = say(home.path(), Some(KEY), vec![write]).await;
    assert_eq!(asked, ["Write"]);
}

#[test]
fn what_can_not_be_meant_in_the_settings_is_told_without_the_key() {
    let home = tempfile::tempdir().unwrap();
    let read = |text: Value| {
        std::fs::write(home.path().join("search.json"), text.to_string()).unwrap();
        search::read(home.path(), |_| Some(KEY.into())).map(|s| s.unwrap().0.host())
    };
    assert_eq!(read(json!({"service": "brave", "key_env": "BRAVE"})).unwrap(), "api.search.brave.com");
    assert_eq!(read(json!({"service": "searxng", "url": "http://127.0.0.1:8888"})).unwrap(), "127.0.0.1:8888");
    for bad in [
        json!({"service": "brave"}),
        json!({"service": "brave", "key": KEY}),
        json!({"service": "brave", "key_env": "BRAVE", "key": KEY}),
        json!({"service": "brave", "key_env": "BRAVE", "url": "http://far.example"}),
        // The usual form of a shell, and what else can be the name of no variable.
        json!({"service": "brave", "key_env": format!("BRAVE={KEY}")}),
        json!({"service": "brave", "key_env": format!("{KEY}\0")}),
        json!({"service": "brave", "key_env": ""}),
        json!({"service": "searxng"}),
        json!({"service": "searxng", "url": "far.example"}),
        json!({"service": KEY, "key_env": "BRAVE"}),
        json!(KEY),
    ] {
        let e = read(bad.clone()).unwrap_err();
        assert!(e.contains("search.json") && !e.contains(KEY), "{bad}: {e}");
    }
}

/// The program itself, whose tested agent runs `env`. The name of the variable does not look like that of a key.
#[test]
fn no_command_gets_the_variable_with_the_key() {
    use misan_plugin_outcomes::proof::{Proof, Try};
    let (url, heard) = serves(|line, body| {
        if line.starts_with("GET") {
            return json!({"data": [{"id": "m", "owned_by": "llamacpp"}]}).to_string();
        }
        let call = json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "Bash", "arguments": "{\"command\": \"env\"}"}}]});
        let (delta, end) = if body.contains("\"role\":\"tool\"") { (json!({"content": "Done."}), "stop") } else { (call, "tool_calls") };
        format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"index": 0, "delta": delta, "finish_reason": end}]}))
    });
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| dir.path().join(n);
    let file = |name: &str, text: &str| {
        std::fs::create_dir_all(at(name).parent().unwrap()).unwrap();
        std::fs::write(at(name), text).unwrap();
    };
    file("home/search.json", r#"{"service": "brave", "key_env": "BRAVE"}"#);
    file("SKILL.md", "OLD");
    for task in ["one", "two", "three"] {
        file(&format!("tasks/{task}/task.md"), "Do it.");
        file(&format!("rules/{task}.md"), "R");
    }
    let (tasks, rules, files, aside) = (at("tasks"), at("rules"), [at("SKILL.md")], ["three".to_string()]);
    let t = Try { what: "w", expects: "e", with: "m", tasks: &tasks, rules: &rules, files: &files, aside: &aside, times: 1 };
    let proof = Proof::fix(&at("proof"), &t).unwrap();
    std::fs::write(at("SKILL.md"), "NEW").unwrap();
    proof.start().unwrap();
    let mut program = std::process::Command::new(env!("CARGO_BIN_EXE_misan-assistant"));
    program.arg("try").arg(at("proof")).args(["--command", "env", "--model", "m", "--url", &format!("{url}/v1"), "--home"]).arg(at("home"));
    // Without a form that is known, so that only its removal keeps it away.
    let done = program.env("BRAVE", "zebra stripes on the mast").env("OTHER", "is passed on").output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    let last = heard.lock().unwrap().last().unwrap().clone();
    assert!(last.contains("OTHER=is passed on"), "else this shows nothing: {last}");
    assert!(!heard.lock().unwrap().iter().any(|h| h.contains("zebra stripes")), "{last}");
}

/// The program itself, where somebody put the key into a file in place of the variable that holds it.
#[test]
fn a_key_in_place_of_its_variable_is_not_printed() {
    let dir = tempfile::tempdir().unwrap();
    let file = |of: &str, name: &str| match of {
        "search.json" => json!({"service": "brave", "key_env": name}),
        "cloud.json" => {
            let dollars = json!({"input": 1, "output": 1});
            json!({"model": "m", "url": "https://far.example/v1", "key_env": name, "window": 10_000, "dollars": dollars})
        }
        _ => json!({"first": {"model": "m", "url": "https://far.example/v1", "key_env": name, "allowed": true}}),
    };
    let both = format!("BRAVE={KEY}");
    // The system finds the last one in a variable BRAVE whose value goes on after another =.
    let names = [(&*both, None), (KEY, None), ("", None), (&*both, Some(format!("{KEY}=more")))];
    for of in ["search.json", "cloud.json", "reviewers.json"] {
        for (name, brave) in &names {
            let home = tempfile::tempdir_in(dir.path()).unwrap();
            std::fs::write(home.path().join(of), file(of, name).to_string()).unwrap();
            let mut program = std::process::Command::new(env!("CARGO_BIN_EXE_misan-assistant"));
            program.arg("try").arg(home.path().join("none")).args(["--command", "env", "--model", "m", "--url", "http://127.0.0.1:1/v1"]);
            let done = program.arg("--home").arg(home.path()).env_remove("BRAVE").envs(brave.as_ref().map(|b| ("BRAVE", b))).output().unwrap();
            let told = format!("{}{}", String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
            assert!(!done.status.success() && !told.contains("panicked") && !told.contains(KEY), "{of}: {told}");
            // A search without a key is no reason not to start, and this one could be the name of a variable.
            assert!(told.contains(of) || (of == "search.json" && *name == KEY), "{of}: {told}");
        }
    }
}
