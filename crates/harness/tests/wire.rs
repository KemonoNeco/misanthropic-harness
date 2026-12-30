//! What the program hears of the web requests of a session, and what commands get into their environment.

mod common;

use common::*;
use misan_harness::guard::Answer;
use misan_harness::model::http::{Api, Http};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::tools::mcp::Server;
use misan_harness::wire::{Exchange, Part, Wire};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Default)]
struct Hears(Mutex<Vec<Exchange>>);

impl Wire for Hears {
    fn went(&self, exchange: Exchange) {
        self.0.lock().unwrap().push(exchange);
    }
}

impl Hears {
    fn all(&self) -> Vec<Exchange> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

/// Answers each request with these bytes, and then hangs up.
async fn server(answers: Vec<String>) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(async move {
        for a in answers {
            let (mut s, _) = l.accept().await.unwrap();
            // The whole request, or the end of the connection would take the answer with it.
            let (mut all, mut buf) = (vec![], [0; 4096]);
            loop {
                let n = s.read(&mut buf).await.unwrap();
                all.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&all).to_lowercase();
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let length = head.split("content-length: ").nth(1).and_then(|r| r.lines().next()?.parse().ok()).unwrap_or(0);
                if body.len() >= length {
                    break;
                }
            }
            s.write_all(a.as_bytes()).await.unwrap();
        }
    });
    format!("http://{at}")
}

fn project() -> (tempfile::TempDir, Settings) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings::new(dir.path()).unwrap();
    (dir, settings)
}

#[tokio::test]
async fn of_a_model_only_the_address_the_status_the_sizes_and_the_times_are_heard() {
    let events = "data: {\"choices\":[{\"delta\":{\"content\":\"an answer\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let url = server(vec![format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{events}"), "HTTP/1.1 401 No\r\nConnection: close\r\n\r\nwrong key".into()]).await;
    let (hears, (_dir, settings)) = (Arc::new(Hears::default()), project());
    let model = Http::new(Api::ChatCompletions, &format!("{}/v1?api-key=in-the-query-1", url.replace("//", "//me:secret-one@")), "m").key("secret-two");
    let mut c = Config::new(Arc::new(model), settings, Arc::new(Script::default()));
    c.wire = Some(hears.clone());
    c.options = no_retries();
    let mut a = session::start(c).await.unwrap();
    a.say("a question", &mut |_| {}).await.unwrap();
    assert!(a.say("another", &mut |_| {}).await.is_err());
    let all = hears.all();
    assert_eq!(all.iter().map(|e| (e.part, e.status)).collect::<Vec<_>>(), [(Part::Model, Some(200)), (Part::Model, Some(401))]);
    assert!(all[0].sent.size > 100 && all[0].got.size > 50 && all[1].got.size == 9, "{all:?}");
    assert!(all.iter().all(|e| e.session.is_some() && e.sent.body.is_none() && e.got.body.is_none()));
    assert!(all.iter().all(|e| e.sent.headers.is_empty() && e.got.headers.is_empty()));
    let text = format!("{all:?}");
    assert!(["secret-one", "secret-two", "in-the-query-1", "a question", "an answer"].iter().all(|t| !text.contains(t)), "{text}");
}

#[cfg(feature = "claude")]
#[tokio::test]
async fn a_request_to_claude_is_heard_too() {
    let api = anthropic::transport::mock::MockHttpClient::new();
    let ev = |v: serde_json::Value| (v["type"].as_str().unwrap().to_string(), v);
    api.push_events(vec![
        ev(json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "m",
            "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}}})),
        ev(json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
        ev(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "an answer"}})),
        ev(json!({"type": "content_block_stop", "index": 0})),
        ev(json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 2}})),
        ev(json!({"type": "message_stop"})),
    ]);
    let client = anthropic::Client::builder().api_key("a-key-for-this-test").http_client(api.clone()).build().unwrap();
    let (hears, (_dir, settings)) = (Arc::new(Hears::default()), project());
    let mut c = Config::new(Arc::new(misan_harness::model::claude::Claude::new(client, "m")), settings, Arc::new(Script::default()));
    c.wire = Some(hears.clone());
    let mut a = session::start(c).await.unwrap();
    a.say("a question", &mut |_| {}).await.unwrap();
    let all = hears.all();
    assert_eq!((all.len(), all[0].part, all[0].status, all[0].method.as_str()), (1, Part::Model, Some(200), "POST"));
    assert!(all[0].address.ends_with("/v1/messages") && all[0].sent.size > 100 && all[0].got.size > 100, "{all:?}");
    assert!(!format!("{all:?}").contains("a-key-for-this-test") && all[0].got.body.is_none());
}

#[tokio::test]
async fn a_page_is_heard_whole_and_a_call_to_an_mcp_server_as_a_call() {
    let url = server(vec!["HTTP/1.1 200 OK\r\nX-One: 1\r\nContent-Type: text/plain\r\nContent-Length: 6\r\n\r\na page".into()]).await;
    let (hears, (_dir, settings)) = (Arc::new(Hears::default()), project());
    let settings = settings.allow("WebFetch").unwrap().allow("mcp__s").unwrap();
    let mut mcp = Server::command("s", &example("mcp_server"), ["small"]);
    mcp.deferred = Some(false);
    let user = Arc::new(Script::default());
    user.will(Answer::Yes);
    user.will(Answer::Yes);
    let page = format!("{url}/x?a=1");
    let tool = "mcp__s__echo";
    let replies = vec![calls(&[("WebFetch", json!({"url": page, "prompt": "?"}))]), says("read"), calls(&[(tool, json!({"text": "hello"}))]), says("done")];
    let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
    let mut c = Config::new(model, settings, user);
    c.wire = Some(hears.clone());
    c.mcp.push(mcp);
    let mut a = session::start(c).await.unwrap();
    a.say("go", &mut |_| {}).await.unwrap();
    let all = hears.all();
    assert_eq!(all.iter().map(|e| e.part).collect::<Vec<_>>(), [Part::Page, Part::Mcp], "{all:#?}");
    let (p, m) = (&all[0], &all[1]);
    assert_eq!((p.address.as_str(), p.method.as_str(), p.status, p.got.body.as_deref(), p.got.whole), (page.as_str(), "GET", Some(200), Some(&b"a page"[..]), true));
    assert_eq!(p.got.headers["x-one"], "1");
    assert_eq!((m.address.as_str(), m.sent.body.as_deref()), ("mcp://s/echo", Some(&br#"{"text":"hello"}"#[..])));
    assert!(m.got.whole && String::from_utf8_lossy(m.got.body.as_ref().unwrap()).contains("hello"));
}

/// Gives commands a variable of its own, and one that the user has too.
struct Gives;

impl Plugin for Gives {
    fn name(&self) -> &str {
        "gives"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.command_env("MISAN_TEST_ONE", "plain");
        to.command_env("MISAN_TEST_PROXY", "http://me:a-password-1@127.0.0.1:1");
        to.command_env("SOME_KEY", "only-for-commands");
        to.command_env("PATH", &format!("{}:/given", std::env::var("PATH").unwrap()));
        Ok(())
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_plugin_can_give_commands_variables_and_a_password_in_them_is_hidden() {
    let (dir, settings) = project();
    let command = "echo $MISAN_TEST_ONE $MISAN_TEST_PROXY ${PATH##*:}; printenv MISAN_TEST_PROXY > real";
    let replies = vec![calls(&[("Bash", json!({"command": command})), ("mcp__s__bare", json!({}))]), says("done")];
    let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
    let mut c = Config::new(model, settings.allow("Bash").unwrap().allow("mcp__s").unwrap(), Arc::new(Script::default()));
    let mut mcp = Server::command("s", &example("mcp_server"), ["normal"]);
    mcp.deferred = Some(false);
    c.mcp.push(mcp);
    c.plugins.push(Arc::new(Gives));
    let mut a = session::start(c).await.unwrap();
    a.say("go", &mut |_| {}).await.unwrap();
    let said = format!("{:?}", a.messages());
    assert!(said.contains("plain http://me:[hidden: MISAN_TEST_PROXY]@127.0.0.1:1 /given"), "{said}");
    // Not for MCP servers. This one says what it has there, and its folder.
    assert!(said.contains("from the user:\\n|") && !said.contains("only-for-commands"), "{said}");
    assert_eq!(std::fs::read_to_string(dir.path().join("real")).unwrap().trim(), "http://me:a-password-1@127.0.0.1:1");
}
