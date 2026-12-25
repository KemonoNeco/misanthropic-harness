//! Runs the plugin in a real session, against a server on this computer that repeats what it was sent.

use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::http::{Api, Http};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use misan_plugin_keyed_requests::{KeyedRequests, Service};
use misan_testkit::{calls, Kit, Run};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const KEY: &str = "Zebra-77:stripes/and more";

struct Echo {
    url: String,
    heard: Arc<Mutex<Vec<String>>>,
}

/// Answers with the whole request. Below `/moved` it leads to another host.
async fn echo() -> Echo {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", server.local_addr().unwrap().port());
    let heard = Arc::new(Mutex::new(vec![]));
    let to = heard.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = server.accept().await {
            let mut all = vec![];
            let mut buf = [0; 4096];
            loop {
                let n = s.read(&mut buf).await.unwrap_or(0);
                all.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&all).into_owned();
                let whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(str::to_string));
                    body.len() >= len.map_or(0, |l| l.parse().unwrap())
                });
                if n == 0 || whole {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&all).into_owned();
            let status = match text.split(' ').nth(1).unwrap_or("") {
                p if p.contains("/moved") => "302 Found\r\nLocation: https://evil.example.test/take",
                p if p.contains("/missing") => "404 Not Found",
                _ => "200 OK",
            };
            to.lock().unwrap().push(text.clone());
            let out = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            let _ = s.write_all(out.as_bytes()).await;
        }
    });
    Echo { url, heard }
}

fn kit(services: Vec<Service>, rule: Option<&'static str>) -> Kit {
    Kit::with(move || Arc::new(KeyedRequests::new(services.clone())), move |mut c| {
        if let Some(rule) = rule {
            c.settings = c.settings.allow(rule).unwrap();
        }
        c
    })
}

async fn call(kit: &Kit, input: Value, answers: Vec<Answer>) -> Run {
    kit.run([calls(&[("ApiRequest", input)])], answers).await
}

#[tokio::test]
async fn the_service_gets_the_key_and_the_agent_and_the_user_never_see_it() {
    let s = echo().await;
    let services = vec![
        Service::bearer("head", &s.url, "NONE").unwrap().key(KEY),
        Service::in_path("path", &s.url, "/bot{key}", "NONE").unwrap().key(KEY),
        Service::in_query("query", &s.url, "k", "NONE").unwrap().key(KEY),
    ];
    let kit = kit(services, None);
    for (service, sent) in [
        ("head", "authorization: Bearer Zebra-77:stripes/and more\r\n"),
        ("path", "POST /botZebra-77:stripes%2Fand%20more/send?a=1 "),
        ("query", "POST /send?a=1&k=Zebra-77%3Astripes%2Fand+more "),
    ] {
        let input = json!({"service": service, "path": "/send?a=1", "method": "POST", "body": {"text": "hi", "none": null}});
        let run = call(&kit, input.clone(), vec![Answer::Yes]).await;
        let heard = s.heard.lock().unwrap().pop().unwrap();
        assert!(heard.contains(sent), "{service}: {heard}");
        assert!(heard.ends_with("{\"text\":\"hi\",\"none\":null}") && heard.contains("content-type: application/json"), "{heard}");
        assert_eq!((run.asked.len(), &run.asked[0].input), (1, &input));
        assert!(run.asked[0].says.as_ref().unwrap().contains(&s.url), "{:?}", run.asked[0].says);
        let got = &run.results[0];
        assert!(!got.error && got.text.contains("not from the user") && got.text.contains("[hidden: key for"), "{}", got.text);
        for shown in [&got.text, &format!("{:?}", run.asked), &run.system] {
            assert!(!shown.contains("Zebra") && !shown.contains("stripes"), "{service}: {shown}");
        }
    }
}

#[tokio::test]
async fn no_part_of_a_key_is_shown_where_a_long_answer_is_cut_nor_a_short_key() {
    let s = echo().await;
    let services = [("long", KEY), ("ab1", "ab1"), ("lowercase", "lowercase")].map(|(n, k)| Service::bearer(n, &s.url, "NONE").unwrap().key(k));
    let kit = kit(services.to_vec(), Some("ApiRequest"));
    // The server repeats the body, so somewhere around the cut a key is cut too.
    let body = "Zebra-77:stripes/and more\n".repeat(3000);
    let run = call(&kit, json!({"service": "long", "path": "/a", "method": "POST", "body": body}), vec![Answer::Yes]).await;
    let got = &run.results[0].text;
    assert!(got.contains("bytes left out") && !got.contains("Zebra") && !got.contains("stripes"), "{}", &got[got.len() - 600..]);
    for name in ["ab1", "lowercase"] {
        let run = call(&kit, json!({"service": name, "path": "/a"}), vec![]).await;
        let got = &run.results[0].text;
        assert!(!got.contains(&format!("Bearer {name}")) && got.contains("Bearer [hidden"), "{got}");
    }
}

#[tokio::test]
async fn a_change_without_a_body_says_that_it_has_none() {
    let s = echo().await;
    let kit = kit(vec![Service::bearer("x", &s.url, "NONE").unwrap().key(KEY)], Some("ApiRequest"));
    call(&kit, json!({"service": "x", "path": "/user/starred/a/b", "method": "PUT"}), vec![]).await;
    let heard = s.heard.lock().unwrap().pop().unwrap();
    assert!(heard.to_lowercase().contains("content-length: 0\r\n"), "{heard}");
}

#[tokio::test]
async fn the_user_is_asked_and_a_no_sends_nothing() {
    let s = echo().await;
    let kit = kit(vec![Service::bearer("x", &s.url, "NONE").unwrap().key(KEY)], None);
    kit.asks_and_respects_no("ApiRequest", json!({"service": "x", "path": "/a"})).await;
    kit.asks_and_respects_no("ApiRequest", json!({"service": "x", "path": "/a", "method": "DELETE"})).await;
    assert!(s.heard.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_rule_can_allow_one_way_to_use_a_service() {
    let s = echo().await;
    let service = |name| Service::bearer(name, &s.url, "NONE").unwrap().key(KEY);
    let kit = kit(vec![service("x"), service("y")], Some("ApiRequest(x:GET)"));
    let asked = |input| async { call(&kit, input, vec![]).await.asked.len() };
    assert_eq!(asked(json!({"service": "x", "path": "/a"})).await, 0);
    assert_eq!(asked(json!({"service": "x", "path": "/a", "method": "POST"})).await, 1);
    assert_eq!(asked(json!({"service": "y", "path": "/a"})).await, 1);
}

#[tokio::test]
async fn a_key_that_the_agent_writes_itself_asks_or_is_refused() {
    let s = echo().await;
    let kit = kit(vec![Service::bearer("x", &s.url, "NONE").unwrap().key(KEY)], Some("ApiRequest"));
    let other = format!("ghp_{}", "a1B2".repeat(9));
    let run = call(&kit, json!({"service": "x", "path": format!("/a?k={other}")}), vec![Answer::Yes]).await;
    assert!(run.results[0].error && run.asked.is_empty(), "{}", run.results[0].text);
    let run = call(&kit, json!({"service": "x", "path": "/a", "method": "POST", "body": {"t": format!("my\n{other}")}}), vec![]).await;
    assert!(run.results[0].error && run.asked.len() == 1);
    assert!(s.heard.lock().unwrap().is_empty());
}

#[tokio::test]
async fn redirects_are_not_followed_and_errors_say_so() {
    let s = echo().await;
    let kit = kit(vec![Service::bearer("x", &s.url, "NONE").unwrap().key(KEY)], Some("ApiRequest"));
    let run = call(&kit, json!({"service": "x", "path": "/moved"}), vec![]).await;
    assert!(run.results[0].error && run.results[0].text.contains("not followed: https://evil.example.test"), "{}", run.results[0].text);
    let run = call(&kit, json!({"service": "x", "path": "/missing"}), vec![]).await;
    assert!(run.results[0].error && run.results[0].text.contains("\nStatus 404"), "{}", run.results[0].text);
    for input in [json!({"service": "z", "path": "/"}), json!({"service": "x", "path": "/", "body": "b"}), json!({"service": "x", "path": "https://evil.example.test/"})] {
        assert!(call(&kit, input, vec![]).await.results[0].error);
    }
    assert_eq!(s.heard.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn what_a_service_said_only_gets_into_the_memory_if_the_user_agrees_also_after_a_restart() {
    let s = echo().await;
    let dir = tempfile::tempdir().unwrap();
    let said = "The rollout of the billing service was moved to the third week of March";
    let get = ("ApiRequest", json!({"service": "x", "path": "/tell", "method": "POST", "body": said}));
    let save = ("MemorySave", json!({"name": "rollout", "description": "The rollout", "text": said}));
    let service = Service::bearer("x", &s.url, "NONE").unwrap().key(KEY);
    let resume: Arc<Mutex<Option<String>>> = Arc::default();
    let (folder, goes_on) = (dir.path().to_path_buf(), resume.clone());
    let kit = Kit::with(move || Arc::new(KeyedRequests::new([service.clone()])), move |mut c| {
        c.settings = c.settings.allow("ApiRequest").unwrap().allow("MemorySave").unwrap();
        c.memory = Some(folder.join("memory"));
        c.store = Some(Store::open(&folder.join("store")).unwrap());
        c.resume = goes_on.lock().unwrap().clone();
        c
    });
    let run = kit.run([calls(&[get]), calls(std::slice::from_ref(&save))], [Answer::No]).await;
    let r = &run.results;
    assert!(!r[0].error && r[0].text.contains(said) && r[1].error, "{r:?}");
    assert!(run.asked.len() == 1 && run.asked[0].tool == "MemorySave", "{:?}", run.asked);
    let id = Store::open(&dir.path().join("store")).unwrap().list(&Which::default()).unwrap()[0].id.clone();
    *resume.lock().unwrap() = Some(id);
    let run = kit.run([calls(&[save])], [Answer::No]).await;
    assert!(run.asked.len() == 1 && run.asked[0].tool == "MemorySave" && run.results.last().unwrap().error, "{:?}", run.results);
}

struct No;

impl Approver for No {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::No })
    }
}

#[tokio::test]
async fn a_missing_key_stops_the_start() {
    let model = Http::new(Api::Responses, "http://127.0.0.1:9", "none");
    let mut c = Config::new(Arc::new(model), Settings::new(&std::env::temp_dir()).unwrap(), Arc::new(No));
    c.plugins.push(Arc::new(KeyedRequests::new([Service::bearer("x", "https://x.test", "MISAN_NO_SUCH_VARIABLE").unwrap()])));
    let e = session::start(c).await.err().unwrap().to_string();
    assert!(e.contains("keyed-requests") && e.contains("MISAN_NO_SUCH_VARIABLE"), "{e}");
}
