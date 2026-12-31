//! N49: requests to models are kept only when the user wants it, as they went out, without keys, and not for longer than they said.
mod common;
use common::*;
use misan_harness::agent::Ended;
use misan_harness::local::{LocalOnly, Reach};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::ollama::Ollama;
use misan_harness::model::*;
use misan_harness::record::{Recorder, Summary};
use misan_harness::review::ModelReviewer;
use misan_harness::requests::Requests;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

struct Service {
    url: String,
    /// The head and the body of each request, as they arrived.
    got: Arc<Mutex<Vec<(String, String)>>>,
}

/// Answers one request after another, in pieces of a few bytes. `None` sends the start of a reply and then nothing more.
async fn service(answers: Vec<(u16, Option<String>)>) -> Service {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let got = Arc::new(Mutex::new(vec![]));
    let log = got.clone();
    tokio::spawn(async move {
        for (status, body) in answers {
            let (mut s, _) = l.accept().await.unwrap();
            let (mut buf, mut part) = (vec![], [0; 4096]);
            let whole = loop {
                let n = s.read(&mut part).await.unwrap();
                buf.extend_from_slice(&part[..n]);
                let text = String::from_utf8_lossy(&buf).into_owned();
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let len = head.to_lowercase().lines().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok());
                if body.len() >= len.unwrap_or(0) {
                    break (head.to_string(), body.to_string());
                }
            };
            log.lock().unwrap().push(whole);
            s.write_all(format!("HTTP/1.1 {status} X\r\nconnection: close\r\n\r\n").as_bytes()).await.unwrap();
            let stays = body.is_none();
            for piece in body.unwrap_or_else(|| said(&["half of ", "it sk-a1b2", "a1b2a1"], false)).as_bytes().chunks(7) {
                s.write_all(piece).await.unwrap();
                s.flush().await.unwrap();
            }
            if stays {
                tokio::spawn(async move { std::future::pending::<()>().await; drop(s) });
            }
        }
    });
    Service { url: format!("http://{at}/v1"), got }
}

fn events(list: &[Value]) -> String {
    list.iter().map(|v| format!("data: {v}\n\n")).collect()
}

/// A chat reply with this text in these pieces.
fn said(pieces: &[&str], ends: bool) -> String {
    let mut all: Vec<_> = pieces.iter().map(|p| json!({"choices": [{"delta": {"content": p}}]})).collect();
    if ends {
        all.push(json!({"choices": [{"delta": {}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 9, "completion_tokens": 2}}));
    }
    events(&all)
}

fn does(name: &str, input: Value) -> String {
    let call = json!({"index": 0, "id": "c1", "function": {"name": name, "arguments": input.to_string()}});
    events(&[json!({"choices": [{"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"}]})])
}

struct Place {
    dir: tempfile::TempDir,
    user: Arc<Script>,
}

fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("p")).unwrap();
    Place { dir, user: Arc::default() }
}

impl Place {
    fn folder(&self) -> PathBuf {
        self.dir.path().join("kept")
    }
    fn config(&self, model: impl Model + 'static, requests: Option<Requests>) -> Config {
        let settings = Settings::new(&self.dir.path().join("p")).unwrap();
        let mut c = Config::new(Arc::new(model), settings, self.user.clone());
        (c.options, c.requests) = (no_retries(), requests);
        c
    }
    fn on(&self, keep: Duration) -> Option<Requests> {
        Some(Requests::open(&self.folder(), Some(keep)).unwrap())
    }
}

/// The lines of each file, in the order in which they were sent.
fn kept(folder: &Path) -> Vec<Vec<Value>> {
    let mut all: Vec<_> = std::fs::read_dir(folder).unwrap().map(|f| f.unwrap().path()).collect();
    all.sort_by_key(|p| p.file_stem().unwrap().to_str().unwrap().rsplit('-').next().unwrap().parse::<u64>().unwrap());
    let lines = |p: PathBuf| std::fs::read_to_string(p).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    all.into_iter().map(lines).collect()
}

fn count(folder: &Path) -> usize {
    std::fs::read_dir(folder).map_or(0, |all| all.count())
}

fn waits_until(what: &str, done: impl Fn() -> bool) {
    let since = Instant::now();
    while !done() {
        assert!(since.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 2.12.
#[tokio::test]
async fn recording_is_safe() {
    let p = place();
    let known = "the-key-of-this-service";
    let by_form = format!("sk-{}", "a1b2".repeat(8));
    // Off: nothing at all, not even a folder.
    let s = service(vec![(200, Some(said(&["ok"], true))); 2]).await;
    for requests in [None, Some(Requests::open(&p.folder(), None).unwrap())] {
        let mut a = session::start(p.config(Http::new(Api::ChatCompletions, &s.url, "m").key(known), requests)).await.unwrap();
        a.say("hi", &mut |_| {}).await.unwrap();
    }
    assert!(s.got.lock().unwrap().len() == 2 && !p.folder().exists());
    // On: the same request that went out, with 1.0 and all. The reply names a key in two pieces.
    let (one, two) = by_form.split_at(9);
    let s = service(vec![(200, Some(said(&["fine, ", one, two, ", bye"], true))), (200, Some(said(&["again"], true)))]).await;
    let url = s.url.replace("http://", "http://me:geheim-pw1@");
    let model = Http::new(Api::ChatCompletions, &url, "m").key(known).with("temperature", json!(1.0));
    let c = p.config(model, p.on(DAY));
    c.settings.hide_key("SOME_KEY", "one-of-the-user-77");
    let keep = c.requests.clone().unwrap();
    let mut a = session::start(c).await.unwrap();
    a.say("say \"hi\" \u{e9}", &mut |_| {}).await.unwrap();
    a.say(&format!("with {by_form} and one-of-the-user-77 and {known} and geheim-pw1."), &mut |_| {}).await.unwrap();
    drop(a);
    assert_eq!(keep.trouble(), None);
    drop(keep);
    let (all, got) = (kept(&p.folder()), s.got.lock().unwrap().clone());
    assert_eq!((all.len(), got.len()), (2, 2));
    let text = format!("{all:?}");
    for key in [&by_form[..], one, two, known, "one-of-the-user-77", "geheim-pw1"] {
        assert!(!text.contains(key), "{key}: {text}");
    }
    let raw: Vec<_> = std::fs::read_dir(p.folder()).unwrap().map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect();
    assert!(raw.iter().any(|r| r.contains(&got[0].1)), "byte for byte: {} {raw:?}", got[0].1);
    let sent = &all[0][0];
    assert_eq!((&sent["model"], &sent["method"]), (&json!("m"), &json!("POST")));
    assert_eq!(sent["url"], json!(format!("{}/chat/completions", s.url)));
    // One for the password of the address, and one for the key.
    assert!(sent["headers"]["authorization"] == "[hidden], [hidden]" && got[0].0.to_lowercase().contains(known), "{sent}");
    assert_eq!(all[0][1]["reply"]["text"], "fine, [hidden: a key that is not saved], bye");
    assert_eq!((&all[0][1]["reply"]["usage"]["input"], &all[1][1]["reply"]["text"]), (&json!(9), &json!("again")));
    // Of the second, only the keys are missing.
    let mut want = got[1].1.clone();
    for (key, mark) in [(&by_form[..], "[hidden: a key that is not saved]"), ("one-of-the-user-77", "[hidden: SOME_KEY]"), (known, "[hidden: key]"), ("geheim-pw1", "[hidden: key]")] {
        assert!(want.contains(key), "{key}");
        want = want.replace(key, mark);
    }
    assert_eq!(all[1][0]["body"], serde_json::from_str::<Value>(&want).unwrap());
    #[cfg(unix)]
    for path in std::fs::read_dir(p.folder()).unwrap().map(|f| f.unwrap().path()).chain([p.folder()]) {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0, "{path:?}");
    }
    // It does not lie in the project, also not by a link.
    let inside = p.dir.path().join("p").join("log");
    link(&p.dir.path().join("way"), &p.dir.path().join("p"));
    for folder in [inside, p.dir.path().join("way").join("log")] {
        let e = session::start(p.config(Fake::default(), Some(Requests::open(&folder, Some(DAY)).unwrap()))).await;
        assert!(e.err().unwrap().to_string().contains("must not lie in the project"));
    }
}

/// 2.12, the last part.
#[tokio::test]
async fn a_kept_request_is_gone_after_the_set_time_also_if_nothing_ran_then() {
    let p = place();
    let s = service(vec![(200, Some(said(&["ok"], true))); 3]).await;
    let ask = async |keep: Duration| {
        let requests = p.on(keep).unwrap();
        let mut a = session::start(p.config(Http::new(Api::ChatCompletions, &s.url, "m"), Some(requests.clone()))).await.unwrap();
        a.say("hi", &mut |_| {}).await.unwrap();
        requests
    };
    // While it runs, though nobody asks anything.
    let runs = ask(Duration::from_millis(700)).await;
    waits_until("it was kept", || count(&p.folder()) == 1);
    waits_until("it goes while the program runs", || count(&p.folder()) == 0);
    drop(runs);
    // Nothing runs when the time is over. The next start deletes it, also one that keeps nothing or keeps longer.
    drop(ask(DAY).await);
    for keep in [None, Some(DAY)] {
        std::fs::write(p.folder().join("notes.txt"), "not from here").unwrap();
        std::fs::write(p.folder().join("until-1000-1-1-1.jsonl"), "{\"cut").unwrap();
        assert_eq!(count(&p.folder()), 3);
        let next = Requests::open(&p.folder(), keep).unwrap();
        assert_eq!((count(&p.folder()), next.trouble()), (2, None));
    }
    // The other one is only as old as it is.
    assert_eq!(kept_files(&p.folder()), 1);
    // A reply that comes after its request is gone does not bring it back.
    drop(ask(Duration::ZERO).await);
    assert_eq!(kept_files(&p.folder()), 1);
}

fn kept_files(folder: &Path) -> usize {
    std::fs::read_dir(folder).unwrap().filter(|f| f.as_ref().unwrap().path().extension().is_some_and(|e| e == "jsonl")).count()
}

#[tokio::test]
async fn what_fails_or_is_stopped_is_kept_as_far_as_it_came() {
    let p = place();
    let busy = "{\"error\": \"busy, and not with the-key-of-this-service\"}".to_string();
    let s = service(vec![(500, Some(busy)), (200, Some(said(&["broken "], false))), (200, None)]).await;
    let http = Http::new(Api::ChatCompletions, &s.url, "m").key("the-key-of-this-service");
    let mut a = session::start(p.config(http, p.on(DAY))).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap_err();
    a.say("two", &mut |_| {}).await.unwrap_err();
    // The user stops in the middle of a word that begins like a key.
    let heard = Mutex::new(String::new());
    let mut hear = |t: &str| heard.lock().unwrap().push_str(t);
    tokio::select! {
        _ = a.say("three", &mut hear) => panic!("it never ends"),
        _ = async { while !heard.lock().unwrap().contains("a1b2a1b2a1") { tokio::time::sleep(Duration::from_millis(5)).await } } => {}
    }
    drop(a);
    let all = kept(&p.folder());
    assert_eq!(all.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 2]);
    let error = all[0][1]["error"].as_str().unwrap();
    assert!(error.contains("500") && error.contains("busy") && !error.contains("the-key"), "{error}");
    assert!(all[1][1]["error"].is_string() && all[1][1]["part"] == "broken ", "{}", all[1][1]);
    assert!(all[2][1]["stopped"] == true && all[2][1]["part"] == "half of it [a part of a word]", "{}", all[2][1]);
    // Nothing listens there.
    let mut a = session::start(p.config(Http::new(Api::Responses, "http://127.0.0.1:9/v1?key=abc", "m"), p.on(DAY))).await.unwrap();
    a.say("four", &mut |_| {}).await.unwrap_err();
    drop(a);
    let last = kept(&p.folder()).into_iter().find(|f| f[0]["body"].to_string().contains("four")).unwrap();
    assert!(last[1]["error"].is_string() && !last[0]["url"].as_str().unwrap().contains("abc"), "{last:?}");
}

/// Such an address mostly fails, and then the error names it.
#[tokio::test]
async fn a_key_in_the_query_of_an_address_is_nowhere_in_the_file() {
    let (p, key) = (place(), "Q7secret%2FvalueZZ99xx");
    let plain = key.replace("%2F", "/");
    let s = service(vec![(401, Some(format!("{{\"error\": \"bad key {plain} or {key}, version 2024-10-21\"}}")))]).await;
    let nobody = "http://127.0.0.1:9/v1".to_string();
    for base in [&nobody, &s.url] {
        for api in [Api::ChatCompletions, Api::Responses] {
            if api == Api::Responses && *base == s.url {
                continue;
            }
            let model = Http::new(api, &format!("{base}?api-version=2024-10-21&k=abc&key={key}"), "m");
            let mut c = p.config(model, p.on(DAY));
            c.record = Recorder::to(&p.dir.path().join("log")).unwrap();
            let e = session::start(c).await.unwrap().say(&format!("{plain} of 2024-10-21"), &mut |_| {}).await.unwrap_err().to_string();
            assert!(!e.contains("Q7secret") && !e.contains("k=abc"), "{e}");
        }
    }
    let all = |folder: &str| {
        let files = std::fs::read_dir(p.dir.path().join(folder)).unwrap();
        files.map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect::<String>()
    };
    // The user said it too, which is not what this is about.
    let record: String = all("log").lines().filter(|l| l.contains("\"model_error\"")).collect();
    let kept = all("kept");
    assert!(record.contains("Can't reach") && record.contains("bad key"), "{record}");
    assert!(kept.contains("Can't reach") && kept.contains("401") && kept.contains("bad key"), "{kept}");
    for text in [&kept, &record] {
        assert!(!text.contains("valueZZ99xx") && !text.contains("k=abc"), "{text}");
    }
    // The version of an interface is no key, and stays in what was said.
    assert_eq!(kept.matches(" of 2024-10-21").count(), 3, "{kept}");
}

/// The harness itself shortens long texts, as for a summary. What stands beside the gap is only hidden if it can be a part of a key.
#[tokio::test]
async fn a_shortened_text_is_kept_as_it_went_out_unless_half_a_key_is_in_it() {
    let p = place();
    let s = service(vec![(200, Some(said(&["ok"], true))); 2]).await;
    let c = p.config(Http::new(Api::ChatCompletions, &s.url, "m").key("the-key-of-this-service"), p.on(DAY));
    c.settings.hide_key("SOME_KEY", "one-of-the-user-xyz");
    let mut a = session::start(c).await.unwrap();
    let cut = "\n[12 bytes were left out here]\n";
    let plain = format!("see crates/harness/src/agent.rs{cut}crates/harness/src/record.rs on 2026-12-29{cut}2026-12-30, functions");
    a.say(&plain, &mut |_| {}).await.unwrap();
    a.say(&format!("a=one-of-the{cut}he-user-xyz sk-a1b2a1b2a1{cut}b2a1b2a1b2 KEY=the-key-of{cut}end"), &mut |_| {}).await.unwrap();
    drop(a);
    let all = kept(&p.folder());
    let got = s.got.lock().unwrap().clone();
    assert_eq!(all[0][0]["body"], serde_json::from_str::<Value>(&got[0].1).unwrap());
    let text = all[1][0]["body"].to_string();
    for part in ["one-of", "user-xyz", "a1b2", "b2a1", "the-key"] {
        assert!(!text.contains(part), "{part}: {text}");
    }
    assert!(text.contains("crates/harness/src/agent.rs"), "{text}");
}

/// A key can lie across two pieces of a list, and each service has its own form.
#[tokio::test]
async fn every_kind_of_service_is_kept_without_keys() {
    let p = place();
    let key = format!("sk-{}", "a1b2".repeat(8));
    let (one, two) = key.split_at(20);
    let pieces = json!([{"type": "output_text", "text": one}, {"type": "output_text", "text": two}]);
    let done = json!({"type": "response.completed", "response": {"output": [{"type": "message", "content": pieces}], "usage": {"input_tokens": 1, "output_tokens": 1}}});
    let s = service(vec![(200, Some(events(std::slice::from_ref(&done)))), (200, Some(events(&[done])))]).await;
    let mut a = session::start(p.config(Http::new(Api::Responses, &s.url, "m"), p.on(DAY))).await.unwrap();
    a.say("hi", &mut |_| {}).await.unwrap();
    // The reply goes back with the next request.
    a.say("more", &mut |_| {}).await.unwrap();
    drop(a);
    let chunk = |t: &str, done: bool| format!("{}\n", json!({"message": {"content": t}, "done": done, "done_reason": "stop"}));
    let o = service(vec![(200, Some(chunk(one, false) + &chunk(two, true)))]).await;
    let mut a = session::start(p.config(Ollama::new(o.url.trim_end_matches("/v1"), "m"), p.on(DAY))).await.unwrap();
    a.say("hi", &mut |_| {}).await.unwrap();
    drop(a);
    let all = kept(&p.folder());
    assert_eq!(all.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 2]);
    assert!(s.got.lock().unwrap()[1].1.contains(two));
    let text = format!("{all:?}");
    assert!(!text.contains("a1b2a1b2") && text.contains("[hidden: a key that is not saved]"), "{text}");
    let sent = &o.got.lock().unwrap()[0].1;
    assert_eq!(&all[2][0]["body"].to_string(), sent);
}

/// With every tool allowed, it neither reads the files nor changes anything about them.
#[tokio::test]
async fn the_agent_can_not_reach_what_is_kept() {
    let p = place();
    let old = p.folder().join("until-99999999999999-1-1-1.jsonl");
    for on in [Some(DAY), None] {
        std::fs::create_dir_all(p.folder()).unwrap();
        std::fs::write(&old, "what was said elsewhere").unwrap();
        let (file, folder) = (old.to_str().unwrap().replace('\\', "/"), p.folder().to_str().unwrap().replace('\\', "/"));
        let calls = [
            ("Read", json!({"file_path": file})),
            ("Grep", json!({"pattern": "said", "path": folder, "output_mode": "content"})),
            ("Bash", json!({"command": format!("cat {file}")})),
            ("Bash", json!({"command": format!("cd {folder} && cat *")})),
            ("Bash", json!({"command": format!("cp -r {folder} here")})),
            ("Bash", json!({"command": format!("rm -rf {folder}")})),
            ("Write", json!({"file_path": file, "content": "x"})),
            ("Write", json!({"file_path": format!("{folder}/on"), "content": "x"})),
        ];
        let n = calls.len();
        let mut answers: Vec<_> = calls.iter().map(|(n, i)| (200, Some(does(n, i.clone())))).collect();
        answers.push((200, Some(said(&["done"], true))));
        let s = service(answers).await;
        let mut c = p.config(Http::new(Api::ChatCompletions, &s.url, "m"), Some(Requests::open(&p.folder(), on).unwrap()));
        for tool in ["Read", "Grep", "Bash", "Write", "Edit"] {
            c.settings = c.settings.allow(tool).unwrap();
        }
        let mut a = session::start(c).await.unwrap();
        assert_eq!(a.say("look around", &mut |_| {}).await.unwrap(), Ended::Answer("done".into()));
        drop(a);
        let got = s.got.lock().unwrap().clone();
        assert_eq!(got.len(), n + 1);
        assert!(!got[n].1.contains("what was said elsewhere"), "{}", got[n].1);
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "what was said elsewhere");
        assert!(!p.folder().join("on").exists() && !p.dir.path().join("p/here").exists());
    }
}

/// What is kept changes nothing for the model.
#[tokio::test]
async fn the_model_gets_the_same_whether_its_requests_are_kept_or_not() {
    let p = place();
    let s = service(vec![(200, Some(said(&["ok"], true))); 2]).await;
    for requests in [None, p.on(DAY)] {
        let mut a = session::start(p.config(Http::new(Api::ChatCompletions, &s.url, "m"), requests)).await.unwrap();
        a.say("hi", &mut |_| {}).await.unwrap();
    }
    let got = s.got.lock().unwrap();
    assert_eq!(got[0].1, got[1].1);
}

/// Work of several agents at the same time, with long texts.
#[tokio::test]
async fn many_requests_at_once_are_all_kept() {
    let p = place();
    let s = service(vec![(200, Some(said(&["ok"], true))); 20]).await;
    let requests = p.on(DAY).unwrap();
    let long = "a long text \u{1F600}\n".repeat(20_000);
    let all = (0..20).map(|n| {
        let (c, long) = (p.config(Http::new(Api::ChatCompletions, &s.url, "m"), Some(requests.clone())), long.clone());
        async move { session::start(c).await.unwrap().say(&format!("{n} {long}"), &mut |_| {}).await.unwrap() }
    });
    futures::future::join_all(all).await;
    assert_eq!(requests.trouble(), None);
    drop(requests);
    let all = kept(&p.folder());
    assert_eq!((all.len(), all.iter().filter(|f| f.len() == 2).count()), (20, 20));
}

/// If the disk does not take it, the user hears of it, and the work goes on.
#[tokio::test]
async fn what_can_not_be_kept_is_told() {
    let p = place();
    let s = service(vec![(200, Some(said(&["ok"], true)))]).await;
    let requests = p.on(DAY).unwrap();
    let folder = p.folder();
    std::fs::remove_dir_all(&folder).unwrap();
    let mut a = session::start(p.config(Http::new(Api::ChatCompletions, &s.url, "m"), Some(requests.clone()))).await.unwrap();
    a.say("hi", &mut |_| {}).await.unwrap();
    waits_until("it is told", || requests.trouble().is_some_and(|t| t.contains("could not be kept")));
}

#[cfg(feature = "claude")]
#[tokio::test]
async fn requests_to_claude_are_kept_as_its_library_sends_them() {
    let p = place();
    let api = anthropic::transport::mock::MockHttpClient::new();
    let key = format!("sk-{}", "a1b2".repeat(8));
    let (one, two) = key.split_at(9);
    let ev = |v: Value| (v["type"].as_str().unwrap().to_string(), v);
    let says = |t: &str| ev(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": t}}));
    api.push_events(vec![
        ev(json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "m",
            "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}}})),
        ev(json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
        says("a "), says(one), says(two),
        ev(json!({"type": "content_block_stop", "index": 0})),
        ev(json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 2}})),
        ev(json!({"type": "message_stop"})),
    ]);
    let client = anthropic::Client::builder().api_key("a-key-for-this-test").http_client(api.clone()).build().unwrap();
    let model = misan_harness::model::claude::Claude::new(client, "m");
    let mut a = session::start(p.config(model, p.on(DAY))).await.unwrap();
    a.say("hi a-key-for-this-test", &mut |_| {}).await.unwrap();
    drop(a);
    let all = kept(&p.folder());
    let sent = api.last_request();
    let want: Value = serde_json::from_str(&sent.json().to_string().replace("a-key-for-this-test", "[hidden: key]")).unwrap();
    assert_eq!((all.len(), &all[0][0]["body"]), (1, &want));
    assert!(all[0][0]["body"]["stream"] == true && all[0][0]["url"].as_str().unwrap().ends_with("/v1/messages"), "{}", all[0][0]);
    let of_key = |n: &str| sent.header(n).is_some_and(|v| v.contains("a-key-for-this-test"));
    let name = ["x-api-key", "authorization"].into_iter().find(|n| of_key(n)).expect("it was sent with its key");
    assert!(all[0][0]["headers"][name] == "[hidden]", "{}", all[0][0]["headers"]);
    // The user said that key too.
    assert!(sent.json().to_string().contains("a-key-for-this-test") && !format!("{all:?}").contains("a-key-for-this-test"), "{all:?}");
    assert_eq!(all[0][1]["reply"]["text"], "a [hidden: a key that is not saved]");
    assert!(!format!("{all:?}").contains("a1b2a1b2"));
}

/// What the switch for local models only refuses never goes out. The user still finds it, as refused, once for each request.
#[tokio::test]
async fn what_the_switch_for_local_models_refuses_is_kept_and_counted_as_refused() {
    // The first question is whether the service passes the model on.
    let first = (404, Some("{}".into()));
    let s = service(vec![first, (200, Some(does("Bash", json!({"command": "touch x"})))), (200, Some(said(&["ok"], true)))]).await;
    let p = place();
    let far = |name: &str| Http::new(Api::ChatCompletions, "http://192.0.2.1:9/v1", name).key("the-key-of-this-service");
    let log = p.dir.path().join("log");
    let on = || Some(Reach::LocalOnly(LocalOnly::default()));
    // By the address, before the model is asked, and by what the model is called, in the connection itself.
    let cloud = Http::new(Api::ChatCompletions, "http://127.0.0.1:9/v1", "big:cloud");
    for (model, name) in [(far("far"), "far"), (cloud, "big:cloud")] {
        let mut c = p.config(model, p.on(DAY));
        (c.reach, c.record) = (on(), Recorder::to(&log).unwrap());
        let mut a = session::start(c).await.unwrap();
        a.say("a private text", &mut |_| {}).await.unwrap_err();
        drop(a);
        let all = kept(&p.folder());
        let last = all.last().unwrap();
        assert!(last.len() == 2 && last[0]["model"] == name && last[0]["refused"] == true && last[0]["body"].is_null(), "{last:?}");
        assert!(last[1]["error"].as_str().unwrap().contains("Nothing was sent"), "{last:?}");
    }
    assert_eq!((count(&p.folder()), Summary::read(&log).unwrap().model_errors), (2, 2));
    // A reviewer elsewhere that brings its own model, while the one here is asked as usual.
    let p = place();
    let mut c = p.config(Http::new(Api::ChatCompletions, &s.url, "here"), p.on(DAY));
    c.reviewer = Some(Arc::new(ModelReviewer::new(Arc::new(far("judge")))));
    (c.reach, c.record) = (on(), Recorder::to(&log).unwrap());
    let mut a = session::start(c).await.unwrap();
    a.say("a private text", &mut |_| {}).await.unwrap();
    drop(a);
    let all = kept(&p.folder());
    let what: Vec<_> = all.iter().map(|f| (f[0]["model"].as_str().unwrap(), f[0].get("refused").is_some(), f[1].get("reply").is_some())).collect();
    assert_eq!(what, [("here", false, true), ("judge", true, false), ("here", false, true)]);
    assert_eq!(Summary::read(&log).unwrap().model_errors, 3);
}

/// Under the switch, the service is first asked whether it passes the model on. If that fails or is stopped, the request itself
/// never goes out. It counts as failed, so the user finds it here too, and it is told apart from a refused one.
#[tokio::test]
async fn what_fails_before_it_went_out_is_kept_as_not_sent() {
    let p = place();
    let key = "the-key-of-this-service";
    let log = p.dir.path().join("log");
    let busy = || (503, Some(format!("{{\"error\": \"loading, not with {key}\"}}")));
    let s = service(vec![busy(), busy(), (200, None), (200, None)]).await;
    let models = |url: &str| -> [(&str, Arc<dyn Model>); 2] {
        let http = Http::new(Api::ChatCompletions, url, "one").key(key);
        [("one", Arc::new(http)), ("two", Arc::new(Ollama::new(url.trim_end_matches("/v1"), "two")))]
    };
    let start = async |model: &Arc<dyn Model>| {
        let mut c = p.config(Fake::default(), p.on(DAY));
        (c.model, c.reach, c.record) = (model.clone(), Some(Reach::LocalOnly(LocalOnly::default())), Recorder::to(&log).unwrap());
        session::start(c).await.unwrap()
    };
    let mut n = 0;
    let mut check = |name: &str, how: &str| {
        n += 1;
        assert_eq!((count(&p.folder()), Summary::read(&log).unwrap().model_errors), (n, n), "{name} {how}");
        let last = kept(&p.folder()).pop().unwrap();
        assert!(last.len() == 2 && last[0]["model"] == name && last[0]["sent"] == false && last[0]["body"].is_null(), "{last:?}");
        assert!(last[0].get("refused").is_none() && last[1].to_string().contains(how), "{how}: {last:?}");
        // Only the first one knows that this is a key.
        assert!(name == "two" || !format!("{last:?}").contains(key), "{last:?}");
    };
    for (url, how) in [("http://127.0.0.1:9/v1", "Can't reach"), (&s.url, "503")] {
        for (name, model) in models(url) {
            let mut a = start(&model).await;
            a.say("a private text", &mut |_| {}).await.unwrap_err();
            drop(a);
            check(name, how);
        }
    }
    // The user stops while the service says nothing.
    for (at, (name, model)) in models(&s.url).into_iter().enumerate() {
        let (mut a, mut hear) = (start(&model).await, |_: &str| {});
        tokio::select! {
            _ = a.say("a private text", &mut hear) => panic!("it never ends"),
            _ = async { while s.got.lock().unwrap().len() < 3 + at { tokio::time::sleep(Duration::from_millis(5)).await } } => {}
        }
        drop(a);
        check(name, "stopped");
    }
    assert!(!format!("{:?}", s.got.lock().unwrap()).contains("a private text"));
}
