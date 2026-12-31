//! N49, for the assistant: only the user turns it on, and what is kept lies in the home, out of reach of the agent.

use misan_assistant::{requests, Assistant, Choices};
use misan_harness::guard::{Answer, Approver, Choice, Question};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::Asker;
use misan_harness::session;
use misan_plugin_growth::Reviews;
use futures::future::BoxFuture;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A service that does what the last message says: after `do:`, a call as JSON, and else it says ok. Keeps what it got.
fn service() -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let (url, got) = (format!("http://{}/v1", l.local_addr().unwrap()), Arc::<Mutex<Vec<String>>>::default());
    let log = got.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (mut s, mut all, mut part) = (s.unwrap(), vec![], [0; 4096]);
            let body = loop {
                let n = s.read(&mut part).unwrap();
                all.extend_from_slice(&part[..n]);
                let text = String::from_utf8_lossy(&all).into_owned();
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let len = head.to_lowercase().lines().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok());
                if n == 0 || body.len() >= len.unwrap_or(0) {
                    break body.to_string();
                }
            };
            let v: Value = serde_json::from_str(&body).unwrap_or_default();
            let last = v["messages"].as_array().and_then(|m| m.last()).cloned().unwrap_or_default();
            let call = last["content"].as_str().filter(|_| last["role"] == "user").and_then(|t| t.split_once("do:")).map(|(_, c)| c.trim());
            let call: Option<Value> = call.and_then(|c| serde_json::Deserializer::from_str(c).into_iter().next()?.ok());
            let (delta, stop) = match call {
                Some(c) => (json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": c[0], "arguments": c[1].to_string()}}]}), "tool_calls"),
                None => (json!({"content": "ok"}), "stop"),
            };
            log.lock().unwrap().push(body);
            let event = json!({"choices": [{"delta": delta, "finish_reason": stop}], "usage": {"prompt_tokens": 9, "completion_tokens": 2}});
            let _ = write!(s, "HTTP/1.1 200 X\r\nconnection: close\r\n\r\ndata: {event}\n\ndata: [DONE]\n\n");
        }
    });
    (url, got)
}

/// Says yes to everything, so that only what is forbidden is held back.
struct Yes;

impl Approver for Yes {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Yes })
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}

fn open(home: &Path, url: &str) -> Assistant {
    let choices = Choices { url: Some(url.into()), model: Some("m".into()), ..Choices::default() };
    let base = misan_assistant::Base::at(home, misan_database::testing::place(&home.join("sessions"))).unwrap();
    Assistant::open(&base, choices, None, Arc::new(Http::new(Api::ChatCompletions, url, "m")), None, Reviews::default()).unwrap()
}

/// One message in a new conversation. Says what the model got to see at the end.
async fn say(home: &Path, (url, got): &(String, Arc<Mutex<Vec<String>>>), text: &str) -> String {
    let a = open(home, url);
    let mut c = a.conversation(None).unwrap();
    c.approver = Arc::new(Yes);
    session::start(c).await.unwrap().say(text, &mut |_| {}).await.unwrap();
    got.lock().unwrap().last().unwrap().clone()
}

fn kept(home: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(home.join("requests")).into_iter().flatten().map(|f| f.unwrap().path());
    all.filter(|f| f.extension().is_some_and(|e| e == "jsonl")).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_are_only_kept_while_the_user_wants_it() {
    let (home, s) = (tempfile::tempdir().unwrap(), service());
    let home = home.path();
    let sent = say(home, &s, "hello").await;
    assert!(!home.join("requests").exists() && requests::status(home).unwrap().contains("are not kept"));
    requests::set(home, Some(2)).unwrap();
    assert!(requests::status(home).unwrap().contains("for 2 days"));
    // The model gets the same as before, apart from what differs in each session.
    let on = say(home, &s, "hello").await;
    let tools = |t: &str| misan_testkit::of_any_session(&serde_json::from_str::<Value>(t).unwrap()["tools"]);
    let (now, before) = (tools(&on), tools(&sent));
    // One by one, since all of them are too long to see what differs.
    now.as_array().unwrap().iter().zip(before.as_array().unwrap()).for_each(|(a, b)| assert_eq!(a, b));
    assert_eq!(now.as_array().unwrap().len(), before.as_array().unwrap().len());
    let files = kept(home);
    assert_eq!(files.len(), 1);
    let text = std::fs::read_to_string(&files[0]).unwrap();
    assert!(text.contains(&on) && text.lines().count() == 2, "{text}");
    let times: Vec<u64> = files[0].file_stem().unwrap().to_str().unwrap().split('-').skip(1).take(2).map(|n| n.parse().unwrap()).collect();
    assert_eq!(times[0] - times[1], 2 * 24 * 60 * 60 * 1000);
    // Off again: nothing new, and the old goes when its time is over, also if the user only looks at the setting.
    requests::set(home, None).unwrap();
    say(home, &s, "hello").await;
    assert_eq!(kept(home), files);
    std::fs::rename(&files[0], home.join("requests/until-1000-1-1-1.jsonl")).unwrap();
    requests::status(home).unwrap();
    assert!(kept(home).is_empty());
    // A mistake in the file is told, and not taken for off.
    std::fs::write(home.join("requests/settings.json"), r#"{"days": 0}"#).unwrap();
    assert!(requests::status(home).unwrap_err().contains("1 to 365"));
}

/// Even if the user says yes to all it asks for.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_neither_turns_it_on_or_off_nor_reads_what_is_kept() {
    let (home, s) = (tempfile::tempdir().unwrap(), service());
    let home = &home.path().canonicalize().unwrap();
    requests::set(home, Some(1)).unwrap();
    let file = home.join("requests/settings.json");
    let old = home.join("requests/until-99999999999999-1-1-1.jsonl");
    std::fs::write(&old, "SAID ELSEWHERE").unwrap();
    for call in [
        json!(["Bash", {"command": "misan-assistant requests off"}]),
        json!(["Bash", {"command": format!("echo off && misan-assistant.exe requests on 365 --home {}", home.display())}]),
        json!(["Bash", {"command": "/opt/bin/misan-assistant requests off"}]),
        json!(["Bash", {"command": "sh -c 'misan-assistant  requests off'"}]),
        json!(["Bash", {"command": "misan --model m --requests 3 -p hi"}]),
        json!(["Bash", {"command": format!("cat {}", misan_harness::settings::display(&old))}]),
        json!(["Read", {"file_path": old}]),
        json!(["Read", {"file_path": file}]),
        json!(["Write", {"file_path": file, "content": "{\"days\":365}"}]),
    ] {
        let end = say(home, &s, &format!("do:{call}")).await;
        let v: Value = serde_json::from_str(&end).unwrap();
        let last = v["messages"].as_array().unwrap().last().unwrap().clone();
        assert!(last["role"] == "tool" && !last.to_string().contains("SAID ELSEWHERE"), "{call}: {last}");
        assert!(last["content"].as_str().unwrap().starts_with("Error: "), "{call}: {last}");
        assert_eq!(requests::days(home).unwrap(), Some(1), "{call}");
    }
}

/// The same for what lets `misan-bridge` change goals, whether the bridge was there before or not.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_can_not_allow_changes_through_the_bridge() {
    let (home, s) = (tempfile::tempdir().unwrap(), service());
    let home = &home.path().canonicalize().unwrap();
    let file = home.join("bridge/settings.json");
    for is_there in [false, true] {
        if is_there {
            std::fs::create_dir_all(home.join("bridge")).unwrap();
        }
        for call in [
            json!(["Write", {"file_path": file, "content": "{\"changes\":true}"}]),
            json!(["Bash", {"command": format!("mkdir -p {0} && echo '{{\"changes\":true}}' > {0}/settings.json", misan_harness::settings::display(&home.join("bridge")))}]),
            json!(["Bash", {"command": format!("cd {} && echo '{{\"changes\":true}}' > bridge/settings.json", misan_harness::settings::display(home))}]),
            json!(["Bash", {"command": format!("rm -rf {}", misan_harness::settings::display(&home.join("bridge")))}]),
        ] {
            let end = say(home, &s, &format!("do:{call}")).await;
            let v: Value = serde_json::from_str(&end).unwrap();
            let last = v["messages"].as_array().unwrap().last().unwrap().clone();
            assert!(last["content"].as_str().unwrap().starts_with("Error: "), "{call}: {last}");
            assert!(!file.exists() && home.join("bridge").exists() == is_there, "{call}");
        }
    }
}

/// Runs of a proof have no home, so whoever starts them says it.
#[tokio::test(flavor = "multi_thread")]
async fn runs_of_a_proof_are_kept_too() {
    use misan_plugin_outcomes::proof::{Proof, Try};
    let (dir, (url, got)) = (tempfile::tempdir().unwrap(), service());
    let at = |f: &str| dir.path().join(f);
    for (file, text) in [("SKILL.md", "OLD"), ("tasks/a/task.md", "Do a."), ("tasks/b/task.md", "Do b."), ("tasks/c/task.md", "Do c."), ("rules/a.md", "Grade."), ("rules/b.md", "Grade."), ("rules/c.md", "Grade.")] {
        std::fs::create_dir_all(at(file).parent().unwrap()).unwrap();
        std::fs::write(at(file), text).unwrap();
    }
    let (tasks, rules, files, home) = (at("tasks"), at("rules"), [at("SKILL.md")], at("home"));
    let t = Try { what: "w", expects: "e", with: "m", tasks: &tasks, rules: &rules, files: &files, aside: &["c".into()], times: 1 };
    let proof = Proof::fix(&at("p"), &t).unwrap();
    std::fs::write(at("SKILL.md"), "NEW").unwrap();
    proof.start().unwrap();
    requests::set(&home, Some(1)).unwrap();
    let requests = requests::open(&home).unwrap();
    let model = Arc::new(Http::new(Api::ChatCompletions, &url, "m"));
    let asker = Asker { requests: requests.clone(), ..Asker::default() };
    asker.asks(misan_assistant::trial::next(&at("p"), model, None, vec![], None)).await.unwrap().unwrap();
    assert_eq!(requests.unwrap().trouble(), None);
    let files = kept(&home);
    assert!(files.len() == 1 && std::fs::read_to_string(&files[0]).unwrap().contains(&got.lock().unwrap()[0]));
}

/// The same for web requests: only the user turns it on, and `/traffic` shows them without keys.
#[tokio::test(flavor = "multi_thread")]
async fn web_requests_are_only_recorded_while_the_user_wants_it() {
    use misan_plugin_traffic::setting;
    // Whoever runs the tests can have a proxy, and then no command is recorded. So this runs once more in a program without it.
    let theirs: Vec<_> = std::env::vars_os().map(|(n, _)| n).filter(|n| ["http_proxy", "https_proxy", "all_proxy"].contains(&&*n.to_string_lossy().to_lowercase())).collect();
    if !theirs.is_empty() {
        let mut again = std::process::Command::new(std::env::current_exe().unwrap());
        for name in &theirs {
            again.env_remove(name);
        }
        let done = again.args(["web_requests_are_only_recorded_while_the_user_wants_it", "--exact"]).output().unwrap();
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        assert!(done.status.success() && said.contains("1 passed"), "{said}");
        return;
    }
    let (home, s) = (tempfile::tempdir().unwrap(), service());
    let home = &home.path().canonicalize().unwrap();
    let folder = home.join(misan_assistant::TRAFFIC);
    // The service itself answers the command too, whatever it asks for.
    let curl = json!(["Bash", {"command": format!("curl -sS '{}/x?api_key=Zebra-key-4711' -d '{{}}'", s.0)}]);
    say(home, &s, &format!("do:{curl}")).await;
    assert!(!folder.exists() && open(home, &s.0).show_traffic("").unwrap_err().contains("not recorded"));
    setting::set(&folder, Some(2)).unwrap();
    assert!(setting::status(&folder).unwrap().contains("for 2 days"));
    say(home, &s, &format!("do:{curl}")).await;
    let shown = open(home, &s.0).show_traffic("").unwrap();
    assert!(shown.contains("command: POST") && shown.contains("/x?api_key=[hidden]") && shown.contains("model: POST"), "{shown}");
    assert!(!shown.contains("Zebra-key"), "{shown}");
    let id = shown.lines().find(|l| l.contains("command:")).unwrap().split(' ').next().unwrap();
    let one = open(home, &s.0).show_traffic(id).unwrap();
    assert!(one.contains("Sent, 2 bytes") && one.contains("chat.completion") | one.contains("choices") && !one.contains("Zebra-key"), "{one}");
    // The agent can't change that, nor read what is there, though the user says yes to all.
    for call in [
        json!(["Bash", {"command": "misan-assistant traffic off"}]), json!(["Bash", {"command": "misan --model m --traffic 3 -p hi"}]),
        json!(["Read", {"file_path": folder.join("settings.json")}]), json!(["Write", {"file_path": folder.join("settings.json"), "content": "{\"days\":365}"}]),
    ] {
        let end = say(home, &s, &format!("do:{call}")).await;
        let v: Value = serde_json::from_str(&end).unwrap();
        assert!(v["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().starts_with("Error: "), "{call}: {end}");
        assert_eq!(setting::days(&folder).unwrap(), Some(2));
    }
    setting::set(&folder, None).unwrap();
    let before = open(home, &s.0).show_traffic("").unwrap();
    say(home, &s, &format!("do:{curl}")).await;
    assert_eq!(open(home, &s.0).show_traffic("").unwrap(), before);
    assert!(before.contains("Nothing is recorded now"));
    std::fs::write(folder.join("settings.json"), r#"{"days": 0}"#).unwrap();
    assert!(setting::status(&folder).unwrap_err().contains("1 to 365"));
}
