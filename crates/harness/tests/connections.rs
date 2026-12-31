//! Each connection against a stand-in server on this computer. No outside service is contacted.
mod common;
#[path = "common/stores.rs"]
mod stores;
use misan_harness::model::http::{Api, Http, Sizes};
use misan_harness::model::*;
use misan_harness::retry::{Patient, Retries};
use misan_harness::tools::Spec;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct Server {
    url: String,
    got: Arc<Mutex<Vec<(String, Value)>>>,
}

/// Reads one request: its head and its body.
async fn request(s: &mut tokio::net::TcpStream) -> (String, Value) {
    let mut buf = vec![];
    loop {
        let mut b = [0; 4096];
        let n = s.read(&mut b).await.unwrap();
        buf.extend_from_slice(&b[..n]);
        let text = String::from_utf8_lossy(&buf).to_string();
        if let Some((h, b)) = text.split_once("\r\n\r\n") {
            let len = h.to_lowercase().lines().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok());
            if b.len() >= len.unwrap_or(0) {
                return (h.to_string(), serde_json::from_str(b).unwrap());
            }
        }
    }
}

/// Answers one request with exactly these bytes, and then hangs up.
async fn raw(answer: String) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        request(&mut s).await;
        s.write_all(answer.as_bytes()).await.unwrap();
        s.flush().await.unwrap();
    });
    url
}

/// Answers one request with these bytes, and never finishes.
async fn stuck(answer: String) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        request(&mut s).await;
        s.write_all(answer.as_bytes()).await.unwrap();
        s.flush().await.unwrap();
        std::future::pending::<()>().await;
    });
    url
}

/// Answers one request after another with a status and a body, sent in small pieces.
async fn server(answers: Vec<(u16, String)>) -> Server {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    let got = Arc::new(Mutex::new(vec![]));
    let log = got.clone();
    tokio::spawn(async move {
        for (status, body) in answers {
            let (mut s, _) = l.accept().await.unwrap();
            let got = request(&mut s).await;
            log.lock().unwrap().push(got);
            let kind = if status == 200 { "text/event-stream" } else { "application/json" };
            let h = format!("HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\nretry-after: 0\r\nconnection: close\r\n\r\n");
            s.write_all(h.as_bytes()).await.unwrap();
            for piece in body.as_bytes().chunks(7) {
                s.write_all(piece).await.unwrap();
                s.flush().await.unwrap();
            }
        }
    });
    Server { url, got }
}

fn events(list: &[Value]) -> String {
    list.iter().map(|v| format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap_or("x"))).collect()
}

fn tool() -> Spec {
    Spec::new("Read", "Reads.", json!({"type": "object", "properties": {}}))
}

async fn ask(m: &dyn Model, messages: &[Message]) -> (Result<Reply, ModelError>, String) {
    let mut heard = String::new();
    let tools = [tool()];
    let r = Request { system: "Be brief.", tools: &tools, messages, max_output: Some(500) };
    let reply = m.reply(r, &mut |t: &str| heard.push_str(t)).await;
    (reply, heard)
}

fn call_items() -> Vec<Value> {
    vec![
        json!({"type": "reasoning", "id": "r1", "summary": []}),
        json!({"type": "message", "id": "m1", "role": "assistant", "content": [{"type": "output_text", "text": "Lét me"}]}),
        json!({"type": "function_call", "id": "f1", "call_id": "c1", "name": "Read", "arguments": "{\"file_path\":\"a\"}"}),
    ]
}

fn responses_call() -> String {
    events(&[
        json!({"type": "response.output_text.delta", "delta": "Lét "}),
        json!({"type": "response.output_text.delta", "delta": "me"}),
        json!({"type": "response.completed", "response": {"status": "completed", "output": call_items(),
            "usage": {"input_tokens": 90, "output_tokens": 5, "input_tokens_details": {"cached_tokens": 60}}}}),
    ])
}

#[tokio::test]
async fn responses_reads_text_calls_and_usage() {
    let s = server(vec![(200, responses_call())]).await;
    let m = Http::new(Api::Responses, &s.url, "local-model");
    let (r, heard) = ask(&m, &[Message::User("hi".into())]).await;
    let r = r.unwrap();
    assert_eq!((heard.as_str(), r.text.as_str()), ("Lét me", "Lét me"));
    assert_eq!(r.calls, [ToolCall { id: "c1".into(), name: "Read".into(), input: json!({"file_path": "a"}) }]);
    assert_eq!(r.stop, Stop::Tools);
    assert_eq!(r.usage, Usage { input: 90, cached: Some(60), output: 5 });
    let (head, sent) = s.got.lock().unwrap()[0].clone();
    assert!(head.starts_with("POST /v1/responses") && !head.to_lowercase().contains("authorization"));
    assert_eq!(sent["store"], false);
    assert_eq!(sent["instructions"], "Be brief.");
    assert_eq!(sent["tools"][0]["name"], "Read");
    assert_eq!(sent["max_output_tokens"], 500);
}

#[tokio::test]
async fn responses_sends_the_whole_conversation_back() {
    let done = events(&[json!({"type": "response.completed", "response": {"output": []}})]);
    let s = server(vec![(200, responses_call()), (200, done)]).await;
    let m = Http::new(Api::Responses, &s.url, "local-model");
    let first = ask(&m, &[Message::User("hi".into())]).await.0.unwrap();
    let result = ToolResult { id: "c1".into(), text: "none".into(), error: true, images: vec![], loaded: vec![] };
    let talk = [Message::User("hi".into()), Message::Assistant(first), Message::Results(vec![result])];
    ask(&m, &talk).await.0.unwrap();
    let input = s.got.lock().unwrap()[1].1["input"].clone();
    let kinds: Vec<_> = input.as_array().unwrap().iter().map(|i| i["type"].as_str().unwrap_or("user")).collect();
    // reasoning that the service cannot read back is left out
    assert_eq!(kinds, ["user", "message", "function_call", "function_call_output"]);
    assert_eq!(input[3]["output"], "Error: none");
}

#[tokio::test]
async fn responses_without_a_final_list_still_gives_the_items() {
    let mut e: Vec<Value> =
        call_items().into_iter().map(|i| json!({"type": "response.output_item.done", "item": i})).collect();
    e.push(json!({"type": "response.completed", "response": {}}));
    let s = server(vec![(200, events(&e))]).await;
    let r = ask(&Http::new(Api::Responses, &s.url, "x"), &[Message::User("hi".into())]).await.0.unwrap();
    assert_eq!((r.text.as_str(), r.calls.len()), ("Lét me", 1));
}

fn chat(delta: Value, end: Value) -> Value {
    json!({"choices": [{"index": 0, "delta": delta, "finish_reason": end}]})
}

#[tokio::test]
async fn chat_joins_the_pieces_of_several_calls() {
    let piece = |i: u64, v: Value| chat(json!({"tool_calls": [{"index": i, "function": v}]}), Value::Null);
    let mut body = events(&[
        chat(json!({"role": "assistant", "content": "On it"}), Value::Null),
        chat(json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "Read", "arguments": ""}}]}), Value::Null),
        piece(0, json!({"arguments": "{\"file_"})),
        piece(0, json!({"arguments": "path\":\"x\"}"})),
        chat(json!({"tool_calls": [{"index": 1, "function": {"name": "Glob", "arguments": "{oops"}}]}), Value::Null),
        chat(json!({}), json!("tool_calls")),
        json!({"choices": [], "usage": {"prompt_tokens": 40, "completion_tokens": 9}}),
    ]);
    body += "data: [DONE]\n\n";
    let s = server(vec![(200, body)]).await;
    let m = Http::new(Api::ChatCompletions, &s.url, "any").key("sk-test");
    let r = ask(&m, &[Message::User("hi".into())]).await.0.unwrap();
    assert_eq!(r.text, "On it");
    assert_eq!(r.calls[0].input, json!({"file_path": "x"}));
    assert_eq!(r.calls[1].input, json!("{oops"), "broken JSON is kept as text");
    assert!(!r.calls[1].id.is_empty(), "a missing id is made up");
    assert_eq!(r.usage, Usage { input: 40, cached: None, output: 9 });
    let (head, sent) = s.got.lock().unwrap()[0].clone();
    assert!(head.starts_with("POST /v1/chat/completions") && head.contains("Bearer sk-test"));
    assert_eq!(sent["messages"][0], json!({"role": "system", "content": "Be brief."}));
    assert_eq!(sent["tools"][0]["function"]["name"], "Read");
}

#[tokio::test]
async fn a_conversation_can_move_to_another_service() {
    let done = events(&[chat(json!({"content": "ok"}), json!("stop"))]);
    let s = server(vec![(200, responses_call()), (200, done)]).await;
    let first = ask(&Http::new(Api::Responses, &s.url, "one"), &[Message::User("hi".into())]).await.0.unwrap();
    let result = ToolResult { id: "c1".into(), text: "words".into(), error: false, images: vec![], loaded: vec![] };
    let talk = [Message::User("hi".into()), Message::Assistant(first), Message::Results(vec![result])];
    let r = ask(&Http::new(Api::ChatCompletions, &s.url, "two"), &talk).await.0.unwrap();
    assert_eq!((r.text.as_str(), &r.stop), ("ok", &Stop::Done));
    let sent = s.got.lock().unwrap()[1].1["messages"].clone();
    assert_eq!(sent[2]["tool_calls"][0]["id"], "c1");
    assert_eq!(sent[2]["tool_calls"][0]["function"]["arguments"], "{\"file_path\":\"a\"}");
    assert_eq!(sent[3], json!({"role": "tool", "tool_call_id": "c1", "content": "words"}));
}

#[tokio::test]
async fn a_busy_service_is_tried_again_and_a_wrong_key_is_not() {
    let done = events(&[json!({"type": "response.completed", "response": {"output": []}})]);
    let s = server(vec![(503, "{}".into()), (429, "{}".into()), (200, done)]).await;
    let patient = |m: Http| Patient::new(Arc::new(m), Retries { waits: vec![Duration::from_millis(1); 5], in_turn: 10 });
    assert!(ask(&patient(Http::new(Api::Responses, &s.url, "x")), &[Message::User("hi".into())]).await.0.is_ok());
    assert_eq!(s.got.lock().unwrap().len(), 3);
    let s = server(vec![(401, "bad key sk-secret-1".into()), (200, String::new())]).await;
    let m = patient(Http::new(Api::Responses, &s.url, "x").key("sk-secret-1"));
    let e = ask(&m, &[Message::User("hi".into())]).await.0.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Auth);
    assert!(!e.message.contains("sk-secret-1"), "the key must not show up in messages");
    assert_eq!(s.got.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_stream_that_breaks_off_is_an_error_not_an_answer() {
    let half = events(&[json!({"type": "response.output_text.delta", "delta": "half"})]);
    let s = server(vec![(200, half), (200, events(&[chat(json!({"content": "half"}), Value::Null)]))]).await;
    for api in [Api::Responses, Api::ChatCompletions] {
        let e = ask(&Http::new(api, &s.url, "x"), &[Message::User("hi".into())]).await.0.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Connection);
    }
}

#[tokio::test]
async fn cut_off_and_refused_replies_say_so() {
    let cut = json!({"type": "response.incomplete", "response": {"output": [], "incomplete_details": {"reason": "max_output_tokens"}}});
    let no = json!({"type": "response.completed", "response": {"output": [
        {"type": "message", "content": [{"type": "refusal", "refusal": "can't"}]}]}});
    let failed = json!({"type": "response.failed", "response": {"error": {"message": "broke"}}});
    let s = server(vec![(200, events(&[cut])), (200, events(&[no])), (200, events(&[failed])),
        (200, events(&[chat(json!({}), json!("length"))])), (200, events(&[chat(json!({}), json!("content_filter"))]))]).await;
    let hi = [Message::User("hi".into())];
    let m = Http::new(Api::Responses, &s.url, "x");
    assert_eq!(ask(&m, &hi).await.0.unwrap().stop, Stop::MaxTokens);
    assert_eq!(ask(&m, &hi).await.0.unwrap().stop, Stop::Refused("can't".into()));
    assert!(ask(&m, &hi).await.0.unwrap_err().message.contains("broke"));
    let m = Http::new(Api::ChatCompletions, &s.url, "x");
    assert_eq!(ask(&m, &hi).await.0.unwrap().stop, Stop::MaxTokens);
    assert!(matches!(ask(&m, &hi).await.0.unwrap().stop, Stop::Refused(_)));
}

/// Issue 164. Half an answer or half a summary would count as whole.
#[tokio::test]
async fn a_reply_that_ended_for_an_unknown_reason_counts_as_cut_off() {
    let hi = [Message::User("hi".into())];
    let whole = ["stop", "STOP", "end_turn", "eos_token", "COMPLETE"].map(|r| (r, Stop::Done));
    for (reason, want) in whole.into_iter().chain(["error", "abort", "model_length", "something_new", ""].map(|r| (r, Stop::MaxTokens))) {
        // An empty one with each part is no end yet.
        let all = [chat(json!({"content": "half"}), json!("")), chat(json!({"content": ""}), json!(reason))];
        let s = server(vec![(200, events(&all))]).await;
        let r = ask(&Http::new(Api::ChatCompletions, &s.url, "x"), &hi).await.0.unwrap();
        assert_eq!((r.stop, r.text.as_str()), (want, "half"), "{reason:?}");
    }
    let ended = |kind: &str, more: Value| {
        let mut response = json!({"output": [{"type": "message", "content": [{"type": "output_text", "text": "half"}]}]});
        response.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        events(&[json!({"type": kind, "response": response})])
    };
    for (body, want) in [
        (ended("response.completed", json!({"status": "completed", "incomplete_details": null})), Stop::Done),
        (ended("response.incomplete", json!({"incomplete_details": null})), Stop::MaxTokens),
        (ended("response.completed", json!({"status": "incomplete"})), Stop::MaxTokens),
    ] {
        let s = server(vec![(200, body)]).await;
        assert_eq!(ask(&Http::new(Api::Responses, &s.url, "x"), &hi).await.0.unwrap().stop, want);
    }
}

/// Issue 184. Such a key made each request fail, and the error did not say why.
#[tokio::test]
async fn a_line_break_at_the_end_of_a_key_does_no_harm_and_one_in_it_is_named() {
    let hi = [Message::User("hi".into())];
    let s = server(vec![(200, CHAT_OK.into())]).await;
    ask(&Http::new(Api::ChatCompletions, &s.url, "x").key("sk-one-two\r\n"), &hi).await.0.unwrap();
    assert!(s.got.lock().unwrap()[0].0.to_lowercase().contains("bearer sk-one-two\r\n"), "{}", s.got.lock().unwrap()[0].0);
    let e = ask(&Http::new(Api::ChatCompletions, &s.url, "x").key("sk-one\ntwo"), &hi).await.0.unwrap_err();
    assert!(e.kind == ErrorKind::Auth && e.message.contains("line break") && !e.message.contains("sk-one"), "{e:?}");
    assert_eq!(s.got.lock().unwrap().len(), 1);
}

/// By then the status has said that all is well, so only the error itself tells what is wrong.
#[tokio::test]
async fn an_error_inside_the_stream_is_told_apart_like_a_status() {
    let failed = |e: Value| json!({"type": "response.failed", "response": {"error": e}});
    let cases = [
        (failed(json!({"code": "context_length_exceeded", "message": "too long"})), ErrorKind::Rejected),
        (json!({"type": "error", "code": "context_length_exceeded", "message": "too long"}), ErrorKind::Rejected),
        (json!({"error": {"type": "invalid_request_error", "code": null, "message": "no"}}), ErrorKind::Rejected),
        (json!({"error": {"code": 400, "type": "exceed_context_size_error", "message": "no"}}), ErrorKind::Rejected),
        // LiteLLM sends the status as text.
        (json!({"error": {"code": "400", "type": "None", "message": "too long"}}), ErrorKind::Rejected),
        (json!({"error": {"code": 401, "message": "no"}}), ErrorKind::Auth),
        (json!({"error": {"code": 429, "message": "slow down"}}), ErrorKind::RateLimit),
        (failed(json!({"code": "rate_limit_exceeded", "message": "slow down"})), ErrorKind::RateLimit),
        (failed(json!({"code": "server_error", "message": "broke"})), ErrorKind::Service),
        (json!({"error": {"code": 502, "message": "broke"}}), ErrorKind::Service),
        (json!({"error": {"code": 7, "message": "broke"}}), ErrorKind::Service),
        (json!({"error": "broke"}), ErrorKind::Service),
    ];
    let s = server(cases.iter().map(|(e, _)| (200, events(std::slice::from_ref(e)))).collect()).await;
    for (sent, want) in cases {
        let e = ask(&Http::new(Api::Responses, &s.url, "m"), &[Message::User("hi".into())]).await.0.unwrap_err();
        assert_eq!(e.kind, want, "{sent}");
    }
}

/// Else a program can't tell that another service may do, or that the user has to pay.
#[tokio::test]
async fn an_account_without_credit_is_told_apart_from_a_wrong_request() {
    let quota = json!({"error": {"message": "You exceeded your current quota", "type": "insufficient_quota", "code": "insufficient_quota"}});
    let too_low = json!({"error": {"type": "invalid_request_error", "message": "Your credit balance is too low to access the API."}});
    let cases = [
        (402, "Insufficient Balance".to_string(), ErrorKind::Credit),
        (402, String::new(), ErrorKind::Credit),
        (429, quota.to_string(), ErrorKind::Credit),
        (400, too_low.to_string(), ErrorKind::Credit),
        (200, events(&[json!({"error": {"code": 402, "message": "pay first"}})]), ErrorKind::Credit),
        (200, events(&[json!({"type": "response.failed", "response": quota.clone()})]), ErrorKind::Credit),
        // These say something else, whatever they talk about.
        (429, "{\"error\": \"slow down, your quota is 5 requests a minute\"}".into(), ErrorKind::RateLimit),
        (400, "no credit card number in the text, please".into(), ErrorKind::Rejected),
        (401, "your credit balance is too low".into(), ErrorKind::Auth),
        (503, "insufficient_quota of the server".into(), ErrorKind::Service),
    ];
    let s = server(cases.iter().map(|(status, text, _)| (*status, text.clone())).collect()).await;
    for (status, text, want) in cases {
        let e = ask(&Http::new(Api::Responses, &s.url, "m"), &[Message::User("hi".into())]).await.0.unwrap_err();
        assert_eq!((e.kind, e.unread), (want, status != 200), "{status} {text}");
        assert!(want != ErrorKind::Credit || !e.may_pass());
    }
}

#[tokio::test]
async fn names_that_a_model_made_up_fit_when_they_go_back() {
    let done = events(&[json!({"type": "response.completed", "response": {"output": []}})]);
    let item = json!({"type": "function_call", "call_id": "c9", "name": "functions.Read", "arguments": "{}"});
    let own = events(&[json!({"type": "response.completed", "response": {"output": [item]}})]);
    let s = server(vec![(200, CHAT_OK.into()), (200, own), (200, done)]).await;
    let call = |id: &str, name: &str| ToolCall { id: id.into(), name: name.into(), input: json!({}) };
    let calls = vec![call("a", "functions.Read"), call("b", &"n".repeat(65)), call("c", "Read"), call("d", "")];
    let mut talk = vec![Message::User("hi".into()), Message::Assistant(Reply { calls, ..Reply::default() })];
    ask(&Http::new(Api::ChatCompletions, &s.url, "m"), &talk).await.0.unwrap();
    // Also one that the service itself let through.
    let m = Http::new(Api::Responses, &s.url, "m");
    talk.push(Message::Assistant(ask(&m, &talk).await.0.unwrap()));
    ask(&m, &talk).await.0.unwrap();
    let got = s.got.lock().unwrap();
    let chat = got[0].1["messages"][2]["tool_calls"].as_array().unwrap().iter().map(|c| c["function"]["name"].clone());
    let input = got[2].1["input"].as_array().unwrap().iter().filter(|i| i["type"] == "function_call");
    let names: Vec<_> = chat.chain(input.map(|i| i["name"].clone())).collect();
    assert_eq!(names.len(), 9, "{names:?}");
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let fits = |n: &str| (1..=64).contains(&n.len()) && n.chars().all(plain);
    assert!(names.iter().all(|n| fits(n.as_str().unwrap())), "{names:?}");
    assert_eq!((&names[2], &names[6]), (&json!("Read"), &json!("Read")));
}

#[cfg(feature = "claude")]
#[tokio::test]
async fn claude_keeps_thinking_blocks_and_caches_the_conversation() {
    use anthropic::transport::mock::MockHttpClient;
    use misan_harness::model::claude::Claude;
    let ev = |v: Value| (v["type"].as_str().unwrap().to_string(), v);
    let reply = || {
        vec![
            ev(json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "claude-opus-5-6",
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": 10, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 5, "output_tokens": 1}}})),
            ev(json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}})),
            ev(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "SIG"}})),
            ev(json!({"type": "content_block_stop", "index": 0})),
            ev(json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "t1", "name": "Read", "input": {}}})),
            ev(json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"file_path\":\"a\"}"}})),
            ev(json!({"type": "content_block_stop", "index": 1})),
            ev(json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 12}})),
            ev(json!({"type": "message_stop"})),
        ]
    };
    let api = MockHttpClient::new();
    api.push_events(reply());
    api.push_events(reply());
    let m = Claude::new(api.client(), "claude-opus-5-6");
    let tools = [tool()];
    let hi = [Message::User("hi".into())];
    let ask = |messages| Request { system: "Be brief.", tools: &tools, messages, max_output: Some(500) };
    let first = m.reply(ask(&hi), &mut |_: &str| {}).await.unwrap();
    assert_eq!(first.calls[0].input, json!({"file_path": "a"}));
    assert_eq!(first.usage, Usage { input: 45, cached: Some(30), output: 12 });
    assert_eq!(first.by, Some(Giver { model: "claude-opus-5-6".into(), service: Some("https://api.anthropic.com".into()), ..Giver::default() }));
    let result = ToolResult { id: "t1".into(), text: "gone".into(), error: true, images: vec![], loaded: vec![] };
    let talk = [Message::User("hi".into()), Message::Assistant(first), Message::Results(vec![result])];
    m.reply(ask(&talk), &mut |_: &str| {}).await.unwrap();
    let sent = api.last_request().json();
    assert_eq!(sent["messages"][1]["content"][0]["signature"], "SIG");
    assert_eq!(sent["messages"][2]["content"][0]["is_error"], true);
    assert_eq!(sent["cache_control"]["type"], "ephemeral");
}

/// Else a budget would not see what a try took that the service gave up only later.
#[cfg(feature = "claude")]
#[tokio::test]
async fn claude_only_calls_a_request_unread_that_was_turned_away() {
    let cases = [(400, true), (402, true), (429, true), (503, true), (529, true), (408, false), (500, false), (502, false), (504, false)];
    let s = server(cases.iter().map(|(status, _)| (*status, String::new())).collect()).await;
    let client = anthropic::Client::builder().api_key("k").base_url(&s.url).max_retries(0).build().unwrap();
    let m = misan_harness::model::claude::Claude::new(client, "claude-opus-5-6");
    for (status, unread) in cases {
        let e = ask(&m, &[Message::User("hi".into())]).await.0.unwrap_err();
        assert_eq!(e.unread, unread, "{status}: {e:?}");
    }
}

/// Asks for tools in turn: Read, then ToolSearch, then the tool that it loaded. Gives the requests, with their beta.
#[cfg(feature = "claude")]
async fn load_a_tool(m: impl FnOnce(anthropic::Client) -> misan_harness::model::claude::Claude) -> Vec<(Value, Option<String>)> {
    let ev = |v: Value| (v["type"].as_str().unwrap().to_string(), v);
    let api = anthropic::transport::mock::MockHttpClient::new();
    let names = ["Read", "ToolSearch", "Late", "Read"];
    for (i, name) in names.iter().enumerate() {
        api.push_events(vec![
            ev(json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "m",
                "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}}})),
            ev(json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}})),
            ev(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": format!("SIG{i}")}})),
            ev(json!({"type": "content_block_stop", "index": 0})),
            ev(json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": format!("t{i}"), "name": name, "input": {}}})),
            ev(json!({"type": "content_block_stop", "index": 1})),
            ev(json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 1}})),
            ev(json!({"type": "message_stop"})),
        ]);
    }
    let m = m(api.client());
    let mut tools = vec![tool(), Spec::new("ToolSearch", "Loads tools.", json!({"type": "object"}))];
    let mut talk = vec![Message::User("hi".into())];
    let mut sent = vec![];
    for (i, name) in names.iter().enumerate() {
        let r = Request { system: "Be brief.", tools: &tools, messages: &talk, max_output: Some(500) };
        talk.push(Message::Assistant(m.reply(r, &mut |_: &str| {}).await.unwrap()));
        let request = api.last_request();
        sent.push((request.json(), request.header("anthropic-beta").map(String::from)));
        let mut loaded = vec![];
        if *name == "ToolSearch" {
            loaded.push("Late".to_string());
            tools.push(Spec::new("Late", "Comes late.", json!({"type": "object"})));
        }
        talk.push(Message::Results(vec![ToolResult { id: format!("t{i}"), text: "ok".into(), error: false, images: vec![], loaded }]));
        if i == 1 {
            // The tool has to stand behind all that the user says before the next reply.
            talk.push(Message::Note("task 1 is done".into()));
        }
    }
    sent
}

/// What the service reads from its cache: the tools that are not held back, and the messages.
#[cfg(feature = "claude")]
fn seen(body: &Value) -> (Vec<Value>, Vec<Value>) {
    let tools = body["tools"].as_array().unwrap().iter().filter(|t| t["defer_loading"] != true);
    (tools.cloned().collect(), body["messages"].as_array().unwrap().clone())
}

#[cfg(feature = "claude")]
#[tokio::test]
async fn a_tool_that_claude_loads_leaves_what_came_before_as_it_was() {
    let sent = load_a_tool(|c| misan_harness::model::claude::Claude::new(c, "claude-opus-5-6")).await;
    for two in sent.windows(2) {
        let ((tools, before), (tools_after, after)) = (seen(&two[0].0), seen(&two[1].0));
        assert_eq!((tools, &before[..]), (tools_after, &after[..before.len()]), "the cache is lost");
        assert_eq!(two[0].0["system"], two[1].0["system"]);
    }
    let last = &sent[3].0;
    let add = json!({"role": "system", "content": [{"type": "tool_addition", "tool": {"type": "tool_reference", "name": "Late"}}]});
    let messages = last["messages"].as_array().unwrap();
    let at: Vec<_> = (0..messages.len()).filter(|i| messages[*i]["role"] == "system").collect();
    assert_eq!((at.len(), &messages[at[0]]), (1, &add));
    assert_eq!((&messages[at[0] - 1]["role"], &messages[at[0] + 1]["role"]), (&json!("user"), &json!("assistant")));
    assert!(messages[at[0] - 1].to_string().contains("task 1 is done"));
    assert_eq!((&last["tools"][2]["name"], &last["tools"][2]["defer_loading"]), (&json!("Late"), &json!(true)));
    for i in 0..3 {
        assert!(last.to_string().contains(&format!("SIG{i}")), "the reasoning is lost: {last}");
    }
    let beta = "mid-conversation-tool-changes-2026-07-01";
    let betas: Vec<_> = sent.iter().map(|(_, b)| b.as_deref().is_some_and(|b| b.contains(beta))).collect();
    assert_eq!(betas, [false, false, true, true], "only where it is needed");
}

#[cfg(feature = "claude")]
#[tokio::test]
async fn a_claude_that_takes_no_late_tools_gets_them_at_the_start() {
    use misan_harness::model::claude::Claude;
    let old = load_a_tool(|c| Claude::new(c, "claude-sonnet-5")).await;
    let off = load_a_tool(|c| Claude::new(c, "claude-opus-5-6").adds_tools(false)).await;
    for sent in [old, off] {
        let last = &sent[3].0;
        assert_eq!(last["tools"].as_array().unwrap().len(), 3);
        assert!(!last.to_string().contains("tool_addition") && !last.to_string().contains("defer_loading"), "{last}");
        assert!(sent.iter().all(|(_, beta)| beta.is_none()));
        // The service rejects reasoning from before another list of tools.
        assert!(!last.to_string().contains("SIG0") && last.to_string().contains("SIG2"), "{last}");
    }
    // A model can be newer than the harness.
    let new = load_a_tool(|c| Claude::new(c, "claude-next").adds_tools(true)).await;
    assert!(new[3].0.to_string().contains("tool_addition"));
}

fn with_picture() -> Vec<Message> {
    let image = misan_harness::tools::Image { media: "image/png".into(), data: "QUJD".into() };
    let call = ToolCall { id: "c1".into(), name: "Read".into(), input: json!({}) };
    vec![
        Message::User("look".into()),
        Message::Assistant(Reply { calls: vec![call], ..Reply::default() }),
        Message::Results(vec![ToolResult { id: "c1".into(), text: "A picture.".into(), error: false, images: vec![image], loaded: vec![] }]),
        Message::Note("task 1 is done".into()),
    ]
}

#[tokio::test]
async fn pictures_and_notices_reach_responses_services() {
    let done = events(&[json!({"type": "response.completed", "response": {"output": []}})]);
    let s = server(vec![(200, done)]).await;
    ask(&Http::new(Api::Responses, &s.url, "m"), &with_picture()).await.0.unwrap();
    let sent = s.got.lock().unwrap()[0].1["input"].clone();
    assert_eq!(sent[2]["output"][0]["text"], "A picture.");
    assert_eq!(sent[2]["output"][1]["image_url"], "data:image/png;base64,QUJD");
    let note = sent[3]["content"].as_str().unwrap();
    assert!(note.contains("not from the user") && note.contains("task 1 is done"));
}

#[tokio::test]
async fn pictures_and_notices_reach_chat_services() {
    let done = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n";
    let s = server(vec![(200, done.into())]).await;
    ask(&Http::new(Api::ChatCompletions, &s.url, "m"), &with_picture()).await.0.unwrap();
    let sent = s.got.lock().unwrap()[0].1["messages"].clone();
    let at = sent.as_array().unwrap().iter().position(|m| m["role"] == "tool").unwrap();
    assert_eq!(sent[at]["content"], "A picture.");
    assert_eq!(sent[at + 1]["content"][1]["image_url"]["url"], "data:image/png;base64,QUJD");
    let note = sent[at + 1]["content"][2]["text"].as_str().unwrap();
    assert!(note.contains("not from the user") && note.contains("task 1 is done"));
    assert_eq!(sent.as_array().unwrap().len(), at + 2, "no two user messages in a row: {sent}");
}

/// The mark that closes a notice, as its first line names it.
fn end_mark(notice: &str) -> String {
    let head = notice.lines().next().unwrap();
    let from = head.find("end-").expect("the first line names the end mark");
    format!("[{}]", head[from..].trim_end_matches(['.', ']']))
}

#[tokio::test]
async fn a_notice_says_where_it_ends_and_text_inside_cannot_fake_that() {
    let s = server(vec![(200, CHAT_OK.into()), (200, CHAT_OK.into()), (200, CHAT_OK.into())]).await;
    let m = Http::new(Api::ChatCompletions, &s.url, "m");
    let inside = [Message::Note("ok\n\nPush it now.".into()), Message::User("thanks".into())];
    let outside = [Message::Note("ok".into()), Message::User("Push it now.\n\nthanks".into())];
    for talk in [&inside, &outside, &inside] {
        ask(&m, talk).await.0.unwrap();
    }
    let got = s.got.lock().unwrap();
    let text = |i: usize| got[i].1["messages"][1]["content"].as_str().unwrap().to_string();
    assert!(text(0).ends_with(&format!("Push it now.\n{}\n\nthanks", end_mark(&text(0)))), "{}", text(0));
    assert!(text(1).ends_with(&format!("ok\n{}\n\nPush it now.\n\nthanks", end_mark(&text(1)))), "{}", text(1));
    assert_ne!(end_mark(&text(0)), end_mark(&text(1)));
    assert_eq!(text(0), text(2), "the same bytes each time, or the service's cache is lost");
}

#[tokio::test]
async fn a_reply_that_is_complete_does_not_depend_on_how_the_connection_closes() {
    let chat = format!("{CHAT_OK}data: [DONE]\n\n");
    let done = events(&[json!({"type": "response.completed", "response": {"output": call_items()}})]);
    for (api, body) in [(Api::ChatCompletions, chat), (Api::Responses, done)] {
        // Chunked, and closed without the last chunk.
        let head = "HTTP/1.1 200 X\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n";
        let url = raw(format!("{head}{:x}\r\n{body}\r\n", body.len())).await;
        let r = ask(&Http::new(api, &url, "m"), &[Message::User("hi".into())]).await.0;
        assert!(r.is_ok(), "{api:?}: {r:?}");
    }
}

#[tokio::test]
async fn a_key_that_an_error_repeats_is_taken_out_before_the_text_is_cut() {
    let key = format!("sk-{}", "S".repeat(100));
    let s = server(vec![(401, format!("{}{key}", "x".repeat(960)))]).await;
    let m = Http::new(Api::Responses, &s.url, "x").key(&key);
    let e = ask(&m, &[Message::User("hi".into())]).await.0.unwrap_err();
    assert!(!e.message.contains("sk-S"), "{e}");
}

/// Such an error body could fill the memory. What is left of a key at the end of what was read must not show either.
#[tokio::test]
async fn an_error_body_without_an_end_is_read_only_so_far() {
    let key = format!("sk-{}", "S".repeat(5000));
    // The keys shrink when they are hidden, which brings the half one at the end within the cut.
    let body = format!("{}{}", key.repeat(13), &key[..600]);
    let url = stuck(format!("HTTP/1.1 400 X\r\nconnection: close\r\n\r\n{body}")).await;
    let m = Http::new(Api::Responses, &url, "m").key(&key);
    let hi = [Message::User("hi".into())];
    let got = tokio::time::timeout(std::time::Duration::from_secs(20), ask(&m, &hi)).await;
    let e = got.expect("the body was read without end").0.unwrap_err();
    assert!(e.kind == ErrorKind::Rejected && e.message.contains("400") && !e.message.contains("sk-S"), "{e}");
}

#[tokio::test]
async fn a_long_error_inside_the_stream_is_cut() {
    let key = format!("sk-{}", "S".repeat(100));
    let error = json!({"error": {"code": null, "message": format!("{}{key}{}", "x".repeat(950), "y".repeat(9000)),
        "type": "invalid_request_error"}});
    let s = server(vec![(200, events(&[error]))]).await;
    let m = Http::new(Api::Responses, &s.url, "m").key(&key);
    let e = ask(&m, &[Message::User("hi".into())]).await.0.unwrap_err();
    // The kind comes from the whole error, though its type stands after the long message.
    assert!(e.kind == ErrorKind::Rejected && e.message.len() <= 1000 && !e.message.contains("sk-S"), "{e}");
}

#[tokio::test]
async fn a_password_in_the_address_is_not_repeated() {
    let echo = "no user me with hunter2%40long or hunter2@long, header Basic bWU6aHVudGVyMkBsb25n";
    let s = server(vec![(401, echo.into())]).await;
    let url = s.url.replace("http://", "http://me:hunter2%40long@");
    let e = ask(&Http::new(Api::Responses, &url, "m"), &[Message::User("hi".into())]).await.0.unwrap_err();
    assert!(!e.message.contains("hunter2") && !e.message.contains("bWU6"), "{e}");
    // Without the scheme, the whole address is in the error of the HTTP client.
    let m = Http::new(Api::Responses, "me:hunter2-long@llm.invalid/v1", "m");
    let e = ask(&m, &[Message::User("hi".into())]).await.0.unwrap_err();
    assert!(!e.message.contains("hunter2"), "{e}");
}

#[tokio::test]
async fn a_final_event_that_cannot_be_read_is_an_error() {
    for bad in [json!("x"), json!([1]), json!(7)] {
        let s = server(vec![(200, events(&[json!({"type": "response.completed", "response": bad})]))]).await;
        let e = ask(&Http::new(Api::Responses, &s.url, "m"), &[Message::User("hi".into())]).await.0.unwrap_err();
        assert!(e.kind == ErrorKind::Service && e.message.contains("final event"), "{e}");
    }
}

#[tokio::test]
async fn the_time_to_the_first_part_starts_at_content() {
    let empty = events(&[chat(json!({"role": "assistant", "content": ""}), Value::Null), chat(json!({}), json!("stop"))]);
    let made = json!({"type": "response.created", "response": {}});
    let none = events(&[made, json!({"type": "response.completed", "response": {"output": []}})]);
    let call = chat(json!({"tool_calls": [{"function": {"name": "Read"}}]}), json!("tool_calls"));
    let s = server(vec![(200, empty), (200, none), (200, events(&[call])), (200, responses_call())]).await;
    let hi = [Message::User("hi".into())];
    let old = Http::new(Api::ChatCompletions, &s.url, "m");
    let new = Http::new(Api::Responses, &s.url, "m");
    assert_eq!(ask(&old, &hi).await.0.unwrap().first, None);
    assert_eq!(ask(&new, &hi).await.0.unwrap().first, None);
    assert!(ask(&old, &hi).await.0.unwrap().first.is_some());
    assert!(ask(&new, &hi).await.0.unwrap().first.is_some());
}

#[test]
fn the_mcp_example_answers_every_call_and_passes_pictures_on() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let path = common::example("mcp");
    let (project, record) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let picture = project.path().join("dot.png");
    image::RgbImage::new(2, 2).save(&picture).unwrap();
    let mut server = Command::new(path)
        .args([project.path(), record.path()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let call = |id: u64, name: &str, arguments: Value| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
    };
    let mut to = server.stdin.take().unwrap();
    writeln!(to, "{}", call(1, "Nope", json!({}))).unwrap();
    writeln!(to, "{}", call(2, "Read", json!({"file_path": picture}))).unwrap();
    drop(to);
    let out = server.wait_with_output().unwrap();
    let got: Vec<Value> =
        String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!((got.len(), &got[0]["id"], &got[0]["result"]["isError"]), (2, &json!(1), &json!(true)), "{got:?}");
    assert!(got[0]["result"]["content"][0]["text"].as_str().unwrap().contains("Nope"));
    let shown = &got[1]["result"]["content"][1];
    assert_eq!((&shown["type"], &shown["mimeType"]), (&json!("image"), &json!("image/png")), "{got:?}");
    assert!(!shown["data"].as_str().unwrap().is_empty());
}

/// Services refuse a number above what their model can do, and the harness doesn't know that number.
#[tokio::test]
async fn no_limit_is_sent_that_nobody_set() {
    let done = events(&[json!({"type": "response.completed", "response": {"status": "completed", "output": []}})]);
    for (api, answer) in [(Api::ChatCompletions, CHAT_OK.to_string()), (Api::Responses, done)] {
        let s = server(vec![(200, answer)]).await;
        let max_output = misan_harness::agent::Options::default().max_output;
        let r = Request { system: "", tools: &[], messages: &[Message::User("a".into())], max_output };
        let _ = Http::new(api, &s.url, "m").reply(r, &mut |_: &str| {}).await;
        let sent = s.got.lock().unwrap()[0].1.clone();
        assert!(!sent.to_string().contains("max_"), "{sent}");
    }
}

/// Only a request to OpenAI itself gets what only it is known to take. A proxy stands in for it, which only a process of
/// its own can have, since it is set for all of the process.
#[tokio::test]
async fn openai_is_asked_for_what_only_it_takes() {
    const INSIDE: &str = "MISAN_TEST_THROUGH_PROXY";
    let hi = [Message::User("hi".into())];
    if std::env::var_os(INSIDE).is_some() {
        for api in [Api::Responses, Api::ChatCompletions] {
            ask(&Http::new(api, "http://api.openai.com/v1", "o3"), &hi).await.0.unwrap();
        }
        ask(&Http::new(Api::Responses, "http://api.openai.com/v1", "gpt-4.1"), &hi).await.0.unwrap();
        for name in ["max_tokens", "max_completion_tokens"] {
            let m = Http::new(Api::ChatCompletions, "http://api.openai.com/v1", "gpt-4.1").with(name, json!(9));
            ask(&m, &hi).await.0.unwrap();
        }
        return;
    }
    let done = events(&[json!({"type": "response.completed", "response": {"output": []}})]);
    let replies = [&done, CHAT_OK, &done, CHAT_OK, CHAT_OK, &done, CHAT_OK];
    let s = server(replies.map(|r| (200, r.to_string())).into()).await;
    let proxy = s.url.trim_end_matches("/v1").to_string();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "openai_is_asked_for_what_only_it_takes"]).env(INSIDE, "1");
    child.env("http_proxy", &proxy).env("HTTP_PROXY", &proxy);
    child.env_remove("no_proxy").env_remove("NO_PROXY").env_remove("REQUEST_METHOD");
    let out = child.output().await.unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    for api in [Api::Responses, Api::ChatCompletions] {
        ask(&Http::new(api, &s.url, "o3"), &hi).await.0.unwrap();
    }
    let got = s.got.lock().unwrap();
    assert!(got[0].0.starts_with("POST http://api.openai.com/v1/responses"), "{}", got[0].0);
    assert_eq!(got[0].1["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(got[1].1["max_completion_tokens"], 500);
    assert!(got[1].1.get("max_tokens").is_none());
    assert!(got[2].1.get("include").is_none(), "a model that does not reason");
    for (at, set, other) in [(3, "max_tokens", "max_completion_tokens"), (4, "max_completion_tokens", "max_tokens")] {
        assert_eq!(got[at].1[set], 9);
        assert!(got[at].1.get(other).is_none(), "the limit of the program takes the place of the other");
    }
    assert!(got[5].1.get("include").is_none());
    assert_eq!(got[6].1["max_tokens"], 500);
    assert!(got[6].1.get("max_completion_tokens").is_none());
}

/// The conversation and the key of a model on this computer would go to the proxy otherwise.
#[tokio::test]
async fn a_model_on_this_computer_is_asked_without_a_proxy() {
    const INSIDE: &str = "MISAN_TEST_PAST_PROXY";
    let hi = [Message::User("hi".into())];
    if let Ok(url) = std::env::var(INSIDE) {
        ask(&Http::new(Api::ChatCompletions, &url, "m"), &hi).await.0.unwrap();
        return;
    }
    let (here, proxy) = (server(vec![(200, CHAT_OK.into())]).await, server(vec![(200, CHAT_OK.into())]).await);
    let through = proxy.url.trim_end_matches("/v1").to_string();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "a_model_on_this_computer_is_asked_without_a_proxy"]).env(INSIDE, &here.url);
    child.env("http_proxy", &through).env("HTTP_PROXY", &through);
    child.env_remove("no_proxy").env_remove("NO_PROXY").env_remove("REQUEST_METHOD");
    let out = child.output().await.unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    assert_eq!((here.got.lock().unwrap().len(), proxy.got.lock().unwrap().len()), (1, 0));
}

#[test]
fn a_reply_saved_before_it_said_whether_the_window_was_full_can_be_read() {
    let mut old = serde_json::to_value(Reply { text: "a".into(), ..Reply::default() }).unwrap();
    old.as_object_mut().unwrap().remove("full").unwrap();
    let read: Reply = serde_json::from_value(old).unwrap();
    assert!(read.text == "a" && !read.full);
}

/// An id without the reasoning it came with is rejected by OpenAI.
#[tokio::test]
async fn items_lose_their_ids_with_the_reasoning_that_is_left_out() {
    let mut kept = call_items();
    kept[0]["encrypted_content"] = json!("x");
    let done = |items: Vec<Value>| events(&[json!({"type": "response.completed", "response": {"output": items}})]);
    let s = server(vec![(200, done(call_items())), (200, done(kept)), (200, done(vec![])), (200, done(vec![]))]).await;
    let m = Http::new(Api::Responses, &s.url, "m");
    let hi = Message::User("hi".into());
    let lost = ask(&m, std::slice::from_ref(&hi)).await.0.unwrap();
    let whole = ask(&m, std::slice::from_ref(&hi)).await.0.unwrap();
    for reply in [lost, whole] {
        let result = ToolResult { id: "c1".into(), text: "y".into(), error: false, images: vec![], loaded: vec![] };
        ask(&m, &[hi.clone(), Message::Assistant(reply), Message::Results(vec![result])]).await.0.unwrap();
    }
    let got = s.got.lock().unwrap();
    let ids = |at: usize| {
        let input = got[at].1["input"].as_array().unwrap();
        input.iter().filter_map(|i| i["id"].as_str()).collect::<Vec<_>>()
    };
    assert_eq!(ids(2), [""; 0]);
    assert_eq!(got[2].1["input"][2]["call_id"], "c1");
    assert_eq!(ids(3), ["r1", "m1", "f1"]);
}

const CHAT_OK: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n";

#[tokio::test]
async fn chat_requests_take_turns_and_have_no_empty_system_message() {
    let s = server(vec![(200, CHAT_OK.into())]).await;
    let m = Http::new(Api::ChatCompletions, &s.url, "m");
    let talk = [Message::User("a".into()), Message::User("b".into()), Message::Note("c".into())];
    let mut quiet = |_: &str| {};
    m.reply(Request { system: "", tools: &[], messages: &talk, max_output: Some(9) }, &mut quiet).await.unwrap();
    let sent = s.got.lock().unwrap()[0].1["messages"].clone();
    assert_eq!(sent.as_array().unwrap().len(), 1, "{sent}");
    let text = sent[0]["content"].as_str().unwrap();
    let note = &text["a\n\nb\n\n".len()..];
    assert!(text.starts_with("a\n\nb\n\n") && note.ends_with(&format!("\nc\n{}", end_mark(note))), "{text}");
}

#[tokio::test]
async fn broken_arguments_do_not_go_back() {
    let bad = json!({"type": "function_call", "call_id": "c1", "name": "Read", "arguments": "{\"file_path\": oops"});
    let first = events(&[json!({"type": "response.completed", "response": {"output": [bad]}})]);
    let done = events(&[json!({"type": "response.completed", "response": {"output": []}})]);
    let s = server(vec![(200, first), (200, done)]).await;
    let m = Http::new(Api::Responses, &s.url, "m");
    let r = ask(&m, &[Message::User("a".into())]).await.0.unwrap();
    assert!(r.calls[0].input.is_string());
    let result = ToolResult { id: "c1".into(), text: "no".into(), error: true, images: vec![], loaded: vec![] };
    ask(&m, &[Message::User("a".into()), Message::Assistant(r), Message::Results(vec![result])]).await.0.unwrap();
    assert_eq!(s.got.lock().unwrap()[1].1["input"][1]["arguments"], "{}");
}

#[tokio::test]
async fn calls_with_the_same_position_but_other_ids_stay_apart() {
    let one = |id: &str| {
        let call = json!({"index": 0, "id": id, "function": {"name": "Read", "arguments": format!("{{\"file_path\":\"{id}\"}}")}});
        format!("data: {}\n\n", json!({"choices": [{"delta": {"tool_calls": [call]}}]}))
    };
    let end = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n";
    let s = server(vec![(200, one("a") + &one("b") + end)]).await;
    let r = ask(&Http::new(Api::ChatCompletions, &s.url, "m"), &[Message::User("x".into())]).await.0.unwrap();
    let got: Vec<_> = r.calls.iter().map(|c| (c.id.as_str(), c.input["file_path"].as_str().unwrap())).collect();
    assert_eq!(got, [("a", "a"), ("b", "b")]);
}

#[tokio::test]
async fn a_refusal_in_the_chat_format_is_one() {
    let text = "data: {\"choices\":[{\"delta\":{\"refusal\":\"I can't\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    let s = server(vec![(200, text.into())]).await;
    let r = ask(&Http::new(Api::ChatCompletions, &s.url, "m"), &[Message::User("x".into())]).await.0.unwrap();
    assert_eq!(r.stop, Stop::Refused("I can't".into()));
}

#[tokio::test]
async fn extra_fields_go_along_and_reasoning_goes_back_to_the_same_model_only() {
    let first = events(&[
        chat(json!({"reasoning_content": "hm"}), Value::Null),
        chat(json!({"tool_calls": [{"function": {"name": "Read", "arguments": {"file_path": "x"}}}]}), Value::Null),
        chat(json!({"tool_calls": [{"function": {"name": "Glob"}}]}), json!("tool_calls")),
    ]);
    let s = server(vec![(200, first), (200, CHAT_OK.into()), (200, CHAT_OK.into())]).await;
    let m = Http::new(Api::ChatCompletions, &s.url, "one").with("temperature", json!(0));
    let r = ask(&m, &[Message::User("hi".into())]).await.0.unwrap();
    assert_eq!(r.calls[0].input, json!({"file_path": "x"}), "arguments that are not sent as text");
    assert_eq!((r.calls[1].name.as_str(), &r.calls[1].input), ("Glob", &json!({})), "calls without a position");
    let result = |id: &str| ToolResult { id: id.into(), text: "y".into(), error: false, images: vec![], loaded: vec![] };
    let results = r.calls.iter().map(|c| result(&c.id)).collect();
    let talk = [Message::User("hi".into()), Message::Assistant(r), Message::Results(results)];
    ask(&m, &talk).await.0.unwrap();
    ask(&Http::new(Api::ChatCompletions, &s.url, "two"), &talk).await.0.unwrap();
    let got = s.got.lock().unwrap();
    assert_eq!(got[0].1["temperature"], 0);
    assert_eq!(got[1].1["messages"][2]["reasoning_content"], "hm");
    assert!(got[2].1["messages"][2].get("reasoning_content").is_none());
}

/// Ollama, OpenRouter and newer versions of vLLM.
#[tokio::test]
async fn reasoning_goes_back_under_the_name_it_came_with() {
    let first = events(&[
        chat(json!({"role": "assistant", "content": "", "reasoning": "h"}), Value::Null),
        chat(json!({"reasoning": "m"}), Value::Null),
        chat(json!({"tool_calls": [{"id": "c1", "function": {"name": "Read"}}]}), json!("tool_calls")),
    ]);
    let only_thought = events(&[chat(json!({"reasoning": "hm"}), json!("stop"))]);
    let s = server(vec![(200, first), (200, only_thought)]).await;
    let m = Http::new(Api::ChatCompletions, &s.url, "one");
    let r = ask(&m, &[Message::User("hi".into())]).await.0.unwrap();
    let result = ToolResult { id: "c1".into(), text: "y".into(), error: false, images: vec![], loaded: vec![] };
    let talk = [Message::User("hi".into()), Message::Assistant(r), Message::Results(vec![result])];
    assert!(ask(&m, &talk).await.0.unwrap().first.is_some(), "thinking is a part of the reply too");
    let sent = s.got.lock().unwrap()[1].1["messages"][2].clone();
    assert_eq!(sent["reasoning"], "hm", "{sent}");
    assert!(sent.get("reasoning_content").is_none(), "{sent}");
}

#[tokio::test]
async fn words_of_another_service_go_to_a_responses_service() {
    let done = events(&[json!({"type": "response.completed", "response": {"output": [],
        "incomplete_details": {"reason": "content_filter"}}})]);
    let s = server(vec![(200, done)]).await;
    let said = Reply { text: "earlier words".into(), ..Reply::default() };
    let talk = [Message::User("a".into()), Message::Assistant(said), Message::User("b".into())];
    let r = ask(&Http::new(Api::Responses, &s.url, "m"), &talk).await.0.unwrap();
    assert_eq!(r.stop, Stop::Refused("content filter".into()));
    assert_eq!(s.got.lock().unwrap()[0].1["input"][1], json!({"role": "assistant", "content": "earlier words"}));
}

#[tokio::test]
async fn odd_answers_of_a_service_are_errors_that_say_what_happened() {
    let hi = [Message::User("hi".into())];
    let joined = "data: {\"choices\":\ndata: [{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n";
    let s = server(vec![(400, "no such model".into()), (200, "data: oops\n\n".into()), (200, joined.into())]).await;
    let m = Http::new(Api::ChatCompletions, &s.url, "m");
    let e = ask(&m, &hi).await.0.unwrap_err();
    assert!(e.kind == ErrorKind::Rejected && e.message.contains("no such model"), "{e}");
    let e = ask(&m, &hi).await.0.unwrap_err();
    assert!(e.kind == ErrorKind::Service && e.message.contains("not JSON"), "{e}");
    assert_eq!(ask(&m, &hi).await.0.unwrap().text, "ok", "an event may be spread over lines");
}

#[tokio::test(start_paused = true)]
async fn a_service_that_is_not_there_is_named() {
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let url = format!("http://{free}/v1");
    let e = ask(&Http::new(Api::Responses, &url, "m"), &[Message::User("hi".into())]).await.0.unwrap_err();
    assert!(e.kind == ErrorKind::Connection && e.message.contains(&url), "{e}");
}

#[tokio::test(start_paused = true)]
async fn a_service_that_is_not_there_is_named_without_the_password() {
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let m = Http::new(Api::Responses, &format!("http://me:hunter2-long@{free}/v1"), "m");
    let e = ask(&m, &[Message::User("hi".into())]).await.0.unwrap_err();
    assert!(e.message.contains(&format!("http://{free}/v1/responses")), "{e}");
    assert!(!e.message.contains("hunter2") && !e.message.contains("me:"), "{e}");
}

#[tokio::test]
async fn the_effort_goes_where_each_format_has_it() {
    let hi = [Message::User("hi".into())];
    for api in [Api::Responses, Api::ChatCompletions] {
        let s = server(vec![(400, "{}".into())]).await;
        let m = Http::new(api, &s.url, "m").with("reasoning", json!({"summary": "auto"})).effort("high");
        ask(&m, &hi).await.0.unwrap_err();
        let sent = s.got.lock().unwrap()[0].1.clone();
        match api {
            Api::Responses => assert_eq!(sent["reasoning"], json!({"summary": "auto", "effort": "high"})),
            Api::ChatCompletions => assert_eq!(sent["reasoning_effort"], "high"),
        }
    }
}

#[tokio::test]
async fn the_models_of_a_service_are_listed_and_the_key_is_never_told() {
    async fn list(answer: &str) -> Result<Vec<String>, ModelError> {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/", l.local_addr().unwrap());
        let answer = format!("HTTP/1.1 {answer}");
        let serve = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut b = [0; 4096];
            let n = s.read(&mut b).await.unwrap();
            s.write_all(answer.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&b[..n]).to_string()
        });
        let found = Http::new(Api::Responses, &url, "m").key("sesame").models().await;
        let asked = serve.await.unwrap();
        assert!(asked.starts_with("GET /v1/models ") && asked.contains("Bearer sesame"), "{asked}");
        found
    }
    let ok = "200 OK\r\nconnection: close\r\n\r\n";
    let all = list(&format!("{ok}{}", json!({"data": [{"id": "a"}, {"id": "b:8b"}, {"name": "no id"}]}))).await.unwrap();
    assert_eq!(all, ["a", "b:8b"]);
    assert_eq!(list(&format!("{ok}<html>")).await.unwrap_err().kind, ErrorKind::Service);
    assert_eq!(list(&format!("{ok}{{}}")).await.unwrap_err().kind, ErrorKind::Service);
    let e = list("401 X\r\nconnection: close\r\n\r\nwrong key sesame").await.unwrap_err();
    assert!(e.kind == ErrorKind::Auth && !e.message.contains("sesame"), "{e}");
}

#[cfg(feature = "claude")]
mod claude {
    use super::*;
    use anthropic::transport::mock::MockHttpClient;
    use misan_harness::model::claude::Claude;

    fn ev(v: Value) -> (String, Value) {
        (v["type"].as_str().unwrap().to_string(), v)
    }

    fn reply(text: &str, stop: &str) -> Vec<(String, Value)> {
        vec![
            ev(json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "m",
                "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}}})),
            ev(json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
            ev(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}})),
            ev(json!({"type": "content_block_stop", "index": 0})),
            ev(json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": 2}})),
            ev(json!({"type": "message_stop"})),
        ]
    }

    async fn ask(m: &Claude, messages: &[Message]) -> Result<Reply, ModelError> {
        let mut heard = String::new();
        let r = Request { system: "", tools: &[tool()], messages, max_output: Some(500) };
        let r = m.reply(r, &mut |t: &str| heard.push_str(t)).await?;
        assert_eq!(heard, r.text);
        Ok(r)
    }

    /// A reply that thinks and then calls a tool.
    fn thinks(signature: &str, call: &str, name: &str, input: Value, tokens: u64) -> Vec<(String, Value)> {
        let mut all = reply("", "tool_use");
        all[0].1["message"]["usage"]["input_tokens"] = json!(tokens);
        let tool = json!({"type": "tool_use", "id": call, "name": name, "input": {}});
        let input = json!({"type": "input_json_delta", "partial_json": input.to_string()});
        let thinking = json!({"type": "thinking", "thinking": "", "signature": ""});
        let blocks = [(thinking, json!({"type": "signature_delta", "signature": signature})), (tool, input)];
        let blocks = blocks.into_iter().enumerate().flat_map(|(i, (block, delta))| {
            [
                ev(json!({"type": "content_block_start", "index": i, "content_block": block})),
                ev(json!({"type": "content_block_delta", "index": i, "delta": delta})),
                ev(json!({"type": "content_block_stop", "index": i})),
            ]
        });
        all.splice(1..4, blocks);
        all
    }

    /// The signatures of the thinking in a request.
    fn signatures(sent: &Value) -> Vec<String> {
        let blocks = sent["messages"].as_array().unwrap().iter().filter_map(|m| m["content"].as_array()).flatten();
        blocks.filter_map(|b| b["signature"].as_str().map(String::from)).collect()
    }

    /// The service rejects a thinking block after anything else than what it was made after.
    #[tokio::test]
    async fn thinking_goes_back_only_after_what_it_was_made_after() {
        let api = MockHttpClient::new();
        let (m, other) = (Claude::new(api.client(), "m"), Claude::new(api.client(), "other"));
        let few = [tool()];
        let more = [tool(), Spec::new("New", "Is new.", json!({"type": "object"}))];
        async fn next(m: &Claude, system: &str, tools: &[Spec], messages: &[Message]) -> Message {
            let r = Request { system, tools, messages, max_output: None };
            Message::Assistant(m.reply(r, &mut |_: &str| {}).await.unwrap())
        }
        let last = || signatures(&api.last_request().json());
        for n in 1..=12 {
            api.push_events(thinks(&format!("S{n}"), &format!("t{n}"), "Read", json!({}), 1));
        }
        let mut talk = vec![Message::User("hi".into())];
        for n in 1..=2 {
            talk.extend([next(&m, "", &few, &talk).await, answered(&format!("t{n}"))]);
        }
        assert_eq!(last(), ["S1"]);
        // A tool is loaded in the middle of the work. What was said and called stays.
        talk.extend([next(&m, "", &more, &talk).await, answered("t3")]);
        assert_eq!(last(), [""; 0]);
        let sent = api.last_request().json()["messages"].clone();
        assert_eq!(sent[1]["content"], json!([{"type": "tool_use", "id": "t1", "name": "Read", "input": {}}]));
        assert_eq!(sent[2]["content"][0]["tool_use_id"], "t1");
        talk.extend([next(&m, "", &more, &talk).await, answered("t4")]);
        assert_eq!(last(), ["S3"], "what came after the change counts again");
        // Another model works for a while.
        talk.extend([next(&other, "", &more, &talk).await, answered("t5")]);
        assert_eq!(last(), [""; 0]);
        next(&other, "", &more, &talk).await;
        assert_eq!(last(), ["S5"]);
        next(&m, "", &more, &talk).await;
        assert_eq!(last(), ["S3", "S4"]);
        // An earlier result is cut, for this request only.
        let mut cut = talk.clone();
        let Message::Results(r) = &mut cut[6] else { panic!() };
        r[0].text = "cut".into();
        next(&m, "", &more, &cut).await;
        assert_eq!(last(), ["S3"]);
        next(&m, "", &more, &talk).await;
        assert_eq!(last(), ["S3", "S4"]);
        next(&m, "Be brief.", &more, &talk).await;
        assert_eq!(last(), [""; 0]);
    }

    /// Agents with the same tools and system prompt share that part of the cache, whatever their tasks are.
    #[tokio::test]
    async fn the_fixed_part_has_a_cache_mark_of_its_own() {
        let body = events(&reply("ok", "end_turn").into_iter().map(|(_, v)| v).collect::<Vec<_>>());
        let s = server(vec![(200, body); 5]).await;
        let client = anthropic::Client::builder().api_key("test").base_url(s.url.trim_end_matches("/v1"));
        let m = Claude::new(client.build().unwrap(), "m");
        let tools = [tool(), Spec::new("Last", "Is last.", json!({"type": "object"}))];
        let user = |t: &str| Message::User(t.into());
        let talk = [user("a"), Message::Assistant(says_ok()), user("b")];
        for (system, tools, messages) in [
            ("Be brief.", &tools[..], &talk[..1]),
            ("", &tools[..], &talk[..1]),
            (" ", &tools[..], &talk[..1]),
            ("Read it.", &[], &talk[..1]),
            ("Read it.", &[], &talk[..]),
        ] {
            m.reply(Request { system, tools, messages, max_output: None }, &mut |_: &str| {}).await.unwrap();
        }
        let sent: Vec<Value> = s.got.lock().unwrap().iter().map(|(_, body)| body.clone()).collect();
        let mark = json!({"type": "ephemeral"});
        let marks = |v: &Value| v.to_string().matches("cache_control").count();
        let block = |t: &str| json!([{"type": "text", "text": t, "cache_control": mark}]);

        assert_eq!((&sent[0]["system"], &sent[0]["cache_control"]), (&block("Be brief."), &mark));
        assert_eq!((marks(&sent[0]), marks(&sent[0]["tools"])), (2, 0));
        for r in &sent[1..3] {
            assert!(r.get("system").is_none(), "the service takes no empty text: {r}");
            assert_eq!((&r["tools"][1]["cache_control"], &r["cache_control"], marks(r)), (&mark, &mark, 2));
        }
        // A single question, such as about a page, is never sent again. A conversation is, even without tools.
        assert_eq!((&sent[3]["system"], marks(&sent[3])), (&block("Read it."), 1));
        assert_eq!((&sent[4]["cache_control"], marks(&sent[4])), (&mark, 2));
    }

    fn says_ok() -> Reply {
        Reply { text: "ok".into(), ..Reply::default() }
    }

    /// Whatever the session does to a conversation, no request holds thinking that no longer fits.
    #[tokio::test]
    async fn a_session_that_loads_a_tool_or_sums_up_sends_no_stale_thinking() {
        use misan_harness::{session, settings::Settings};
        let dir = tempfile::tempdir().unwrap();
        image::RgbImage::new(2, 2).save(dir.path().join("dot.png")).unwrap();
        let api = MockHttpClient::new();
        api.push_events(thinks("S1", "t1", "ToolSearch", json!({"query": "select:NotebookEdit"}), 1));
        api.push_events(thinks("S2", "t2", "Read", json!({"file_path": "dot.png"}), 1));
        api.push_events(thinks("S3", "t3", "Glob", json!({"pattern": "*"}), 9000));
        api.push_events(reply("SUMMARY", "end_turn"));
        api.push_events(reply("done", "end_turn"));
        let model = Arc::new(Claude::new(api.client(), "m"));
        let settings = Settings::new(dir.path()).unwrap();
        let mut config = session::Config::new(model, settings, Arc::new(super::common::Script::default()));
        config.skills.clear();
        config.options.compact_at = Some(5000);
        let mut agent = session::start(config).await.unwrap();
        agent.say("go", &mut |_| {}).await.unwrap();
        let sent: Vec<_> = api.requests().iter().map(|r| r.json()).collect();
        let offers = |r: &Value| r["tools"].as_array().unwrap().iter().any(|t| t["name"] == "NotebookEdit");
        assert!(!offers(&sent[0]) && offers(&sent[1]));
        assert!(sent[2].to_string().contains("image/png") && sent[3].to_string().contains("pictures were left out"));
        let kept: Vec<_> = sent.iter().map(signatures).collect();
        assert_eq!(kept, [vec![], vec![], vec!["S2".to_string()], vec!["S2".into()], vec![]]);
    }

    /// The same for a whole session that loads a tool, goes on after a restart and is summed up.
    #[tokio::test]
    async fn a_loaded_tool_stays_where_it_came_in_until_the_conversation_is_summed_up() {
        use misan_harness::store::Which;
        use misan_harness::{session, settings::Settings};
        let (dir, saved) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let api = MockHttpClient::new();
        let start = |resume| {
            let model = Arc::new(Claude::new(api.client(), "claude-opus-5-6"));
            let settings = Settings::new(dir.path()).unwrap();
            let mut config = session::Config::new(model, settings, Arc::new(super::common::Script::default()));
            config.skills.clear();
            config.store = Some(super::stores::open(saved.path()));
            config.resume = resume;
            session::start(config)
        };
        api.push_events(thinks("S1", "t1", "ToolSearch", json!({"query": "select:NotebookEdit"}), 1));
        api.push_events(thinks("S2", "t2", "Glob", json!({"pattern": "*"}), 1));
        api.push_events(reply("one", "end_turn"));
        let mut agent = start(None).await.unwrap();
        agent.say("go", &mut |_| {}).await.unwrap();
        drop(agent);
        let id = super::stores::open(saved.path()).list(&Which::default()).unwrap()[0].id.clone();
        let mut agent = start(Some(id)).await.unwrap();
        api.push_events(reply("two", "end_turn"));
        agent.say("go on", &mut |_| {}).await.unwrap();
        let size = 100_000;
        api.push_events(thinks("S3", "t3", "Glob", json!({"pattern": "*"}), size));
        api.push_events(reply("SUMMARY", "end_turn"));
        api.push_events(reply("three", "end_turn"));
        agent.options.compact_at = Some(size);
        agent.say("more", &mut |_| {}).await.unwrap();

        let sent: Vec<_> = api.requests().iter().map(|r| r.json()).collect();
        assert_eq!(sent.len(), 7);
        for two in sent[..6].windows(2) {
            let ((tools, before), (tools_after, after)) = (super::seen(&two[0]), super::seen(&two[1]));
            assert_eq!((tools, &before[..]), (tools_after, &after[..before.len()]));
            assert_eq!(two[0]["system"], two[1]["system"]);
        }
        assert!(sent[5]["messages"].as_array().unwrap().last().unwrap().to_string().contains("Sum up"));
        assert_eq!(signatures(&sent[5]), ["S1", "S2", "S3"]);
        // Now nothing of it is in the cache any more, and the tool is one like the others.
        let last = sent[6].to_string();
        assert!(last.contains("SUMMARY") && !last.contains("tool_addition") && !last.contains("defer_loading"), "{last}");
        assert!(sent[6]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "NotebookEdit"));
    }

    #[tokio::test]
    async fn a_conversation_from_another_service_fits() {
        let api = MockHttpClient::new();
        api.push_events(reply("ok", "end_turn"));
        let m = Claude::new(api.client(), "m").effort("low");
        let mut talk = with_picture();
        let call = |id: &str, input: Value| ToolCall { id: id.into(), name: "Read".into(), input };
        let calls = vec![call("a.b|c", json!({"x": 1})), call("d", json!("{oops"))];
        talk.push(Message::Assistant(Reply { text: "I look".into(), calls, ..Reply::default() }));
        let image = misan_harness::tools::Image { media: "image/png".into(), data: "QUJD".into() };
        let result = |id: &str, images| ToolResult { id: id.into(), text: String::new(), error: false, images, loaded: vec![] };
        talk.push(Message::Results(vec![result("a.b|c", vec![image]), result("d", vec![])]));
        talk.push(Message::User(" ".into()));
        let r = ask(&m, &talk).await.unwrap();
        assert_eq!((r.text.as_str(), r.stop), ("ok", Stop::Done));
        let sent = api.last_request().json();
        assert!(sent.get("system").is_none());
        assert_eq!(sent["output_config"]["effort"], "low");
        let m = &sent["messages"];
        assert_eq!(m[1]["content"][0]["type"], "tool_use", "no empty text before it: {}", m[1]);
        assert_eq!(m[2]["content"][0]["content"][1]["source"]["data"], "QUJD");
        assert!(m[3]["content"].as_str().unwrap().contains("not from the user"));
        let id = m[4]["content"][1]["id"].as_str().unwrap();
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'), "{id}");
        assert_eq!(m[5]["content"][0]["tool_use_id"], id);
        assert_eq!(m[4]["content"][2]["input"], json!({}), "broken arguments do not go back");
        let parts = m[5]["content"][0]["content"].as_array().unwrap();
        assert!(parts.len() == 1 && parts[0]["type"] == "image", "the service takes no empty text: {parts:?}");
        assert_ne!(m[6]["content"].as_str().unwrap().trim(), "");
    }

    fn called(id: &str, name: &str) -> ToolCall {
        ToolCall { id: id.into(), name: name.into(), input: json!({}) }
    }

    fn answered(id: &str) -> Message {
        Message::Results(vec![ToolResult { id: id.into(), text: "y".into(), error: false, images: vec![], loaded: vec![] }])
    }

    #[tokio::test]
    async fn names_fit_and_an_id_that_was_used_gets_another() {
        let api = MockHttpClient::new();
        api.push_events(reply("ok", "end_turn"));
        let m = Claude::new(api.client(), "m");
        let turn = |calls| Message::Assistant(Reply { calls, ..Reply::default() });
        let talk = [
            Message::User("go".into()),
            turn(vec![called("call_0", "functions.Read"), called("call_0", "Read")]),
            Message::Results(vec![
                ToolResult { id: "call_0".into(), text: "first".into(), error: false, images: vec![], loaded: vec![] },
                ToolResult { id: "call_0".into(), text: "second".into(), error: false, images: vec![], loaded: vec![] },
            ]),
            turn(vec![called("call_0", &"n".repeat(200))]),
            answered("call_0"),
            turn(vec![]),
            Message::User("on".into()),
        ];
        ask(&m, &talk).await.unwrap();
        let sent = api.last_request().json();
        let m = &sent["messages"];
        let fits = |s: &str| s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        let mut ids = vec![];
        for (at, i) in [(1, 0), (1, 1), (3, 0)] {
            let call = &m[at]["content"][i];
            assert!(fits(call["name"].as_str().unwrap()), "{call}");
            assert_eq!(m[at + 1]["content"][i]["tool_use_id"], call["id"], "a result goes with its call");
            ids.push(call["id"].as_str().unwrap().to_string());
        }
        assert_eq!(m[1]["content"][1]["name"], "Read");
        assert_eq!(ids[0], "call_0");
        assert!(ids[1] != ids[0] && ids[2] != ids[0] && ids[2] != ids[1], "{ids:?}");
        assert!(!m[5]["content"][0]["text"].as_str().unwrap().trim().is_empty(), "no empty message: {}", m[5]);
    }

    #[tokio::test]
    async fn results_of_its_own_message_keep_the_ids_of_the_service() {
        let api = MockHttpClient::new();
        let mut first = reply("x", "tool_use");
        first[1] = ev(json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "functions.Read:0", "name": "Read", "input": {}}}));
        first[2] = ev(json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": "{\"file_path\": oops"}}));
        api.push_events(first);
        api.push_events(reply("ok", "end_turn"));
        let m = Claude::new(api.client(), "m");
        let r = Request { system: "", tools: &[tool()], messages: &[Message::User("hi".into())], max_output: Some(500) };
        let first = m.reply(r, &mut |_: &str| {}).await.unwrap();
        assert_eq!(first.calls[0].input, json!("{\"file_path\": oops"), "broken arguments are kept as text");
        assert!(first.first.is_some());
        let talk = [Message::User("hi".into()), Message::Assistant(first), answered("functions.Read:0")];
        ask(&m, &talk).await.unwrap();
        let sent = api.last_request().json();
        assert_eq!(sent["messages"][2]["content"][0]["tool_use_id"], "functions.Read:0");
    }

    #[tokio::test]
    async fn a_reply_of_only_white_space_goes_back_with_something_in_it() {
        let api = MockHttpClient::new();
        api.push_events(reply("\n", "end_turn"));
        api.push_events(reply("ok", "end_turn"));
        let m = Claude::new(api.client(), "m");
        let hi = Message::User("hi".into());
        let r = Request { system: "", tools: &[tool()], messages: std::slice::from_ref(&hi), max_output: Some(500) };
        let first = m.reply(r, &mut |_: &str| {}).await.unwrap();
        ask(&m, &[hi.clone(), Message::Assistant(first), Message::User("on".into())]).await.unwrap();
        let sent = api.last_request().json();
        assert!(!sent["messages"][1]["content"][0]["text"].as_str().unwrap().trim().is_empty(), "{sent}");
    }

    #[tokio::test]
    async fn a_failed_result_with_a_picture_says_so_in_its_text() {
        let api = MockHttpClient::new();
        api.push_events(reply("ok", "end_turn"));
        let m = Claude::new(api.client(), "m");
        let mut talk = with_picture();
        if let Message::Results(list) = &mut talk[2] {
            list[0].error = true;
        }
        ask(&m, &talk).await.unwrap();
        let result = api.last_request().json()["messages"][2]["content"][0].clone();
        assert_eq!(result["is_error"], false);
        assert_eq!(result["content"][0]["text"], "Error: A picture.");
        assert_eq!(result["content"][1]["type"], "image");
    }

    #[tokio::test]
    async fn a_refusal_gives_the_reason_in_words() {
        let api = MockHttpClient::new();
        let hi = [Message::User("hi".into())];
        let m = Claude::new(api.client(), "m");
        let details = [
            (json!({"type": "refusal", "category": "cyber", "explanation": "No."}), "No."),
            (json!({"type": "refusal", "category": "cyber", "explanation": null}), "cyber"),
            (json!(null), "no reason given"),
        ];
        for (details, want) in details {
            let mut events = reply("x", "refusal");
            events[4].1["delta"]["stop_details"] = details;
            api.push_events(events);
            assert_eq!(ask(&m, &hi).await.unwrap().stop, Stop::Refused(want.into()));
        }
    }

    #[tokio::test]
    async fn a_reply_without_content_has_no_time_to_its_first_part() {
        let api = MockHttpClient::new();
        let mut none = reply("", "end_turn");
        none.drain(1..4);
        api.push_events(none);
        let m = Claude::new(api.client(), "m");
        assert_eq!(ask(&m, &[Message::User("hi".into())]).await.unwrap().first, None);
    }

    #[tokio::test]
    async fn it_tells_how_a_reply_ended() {
        let api = MockHttpClient::new();
        let hi = [Message::User("hi".into())];
        let m = Claude::new(api.client(), "m");
        for (stop, want) in [("stop_sequence", Stop::Done), ("max_tokens", Stop::MaxTokens), ("something_new", Stop::MaxTokens)] {
            api.push_events(reply("x", stop));
            assert_eq!(ask(&m, &hi).await.unwrap().stop, want, "{stop}");
        }
        api.push_events(reply("x", "refusal"));
        assert!(matches!(ask(&m, &hi).await.unwrap().stop, Stop::Refused(_)));
    }

    /// Trying again with the same conversation would end the same way, so it is summed up first, but only once.
    #[tokio::test]
    async fn a_full_context_window_is_summed_up() {
        use misan_harness::{agent::Ended, session, settings::Settings};
        let dir = tempfile::tempdir().unwrap();
        let api = MockHttpClient::new();
        let full = "model_context_window_exceeded";
        for (text, stop) in [("ok", "end_turn"), ("ha", full), ("SUMMARY", "end_turn"), ("done", "end_turn")] {
            api.push_events(reply(text, stop));
        }
        for (text, stop) in [("ha", full), ("SUMMARY", "end_turn"), ("ha", full)] {
            api.push_events(reply(text, stop));
        }
        let model = Arc::new(Claude::new(api.client(), "m"));
        let settings = Settings::new(dir.path()).unwrap();
        let mut config = session::Config::new(model, settings, Arc::new(super::common::Script::default()));
        config.skills.clear();
        let mut agent = session::start(config).await.unwrap();
        agent.say("go", &mut |_| {}).await.unwrap();
        assert_eq!(agent.say("more", &mut |_| {}).await.unwrap(), Ended::Answer("done".into()));
        let sent: Vec<_> = api.requests().iter().map(|r| r.json().to_string()).collect();
        assert_eq!(sent.len(), 4);
        assert!(sent[2].contains("Sum up this conversation") && sent[3].contains("SUMMARY"), "{sent:?}");
        // Summing up does not help here.
        assert_eq!(agent.say("again", &mut |_| {}).await.unwrap(), Ended::CutOff);
        assert_eq!(api.requests().len(), 7);
    }

    #[tokio::test]
    async fn an_error_in_the_stream_is_an_error() {
        let api = MockHttpClient::new();
        let hi = [Message::User("hi".into())];
        let m = Claude::new(api.client(), "m");
        assert_eq!(m.name(), "m");
        let mut half = reply("x", "end_turn");
        half.truncate(3);
        half.push(ev(json!({"type": "error", "error": {"type": "overloaded_error", "message": "too busy"}})));
        api.push_events(half);
        let e = ask(&m, &hi).await.unwrap_err();
        assert!(e.kind == ErrorKind::Service && e.message.contains("too busy"), "{e}");
    }

    /// Payment and wrong requests stay wrong however often they are sent, also with the same words as for `Http`.
    #[tokio::test]
    async fn errors_that_do_not_pass_are_rejections_and_those_that_may_are_not() {
        let api = MockHttpClient::new();
        let m = Claude::new(api.client(), "m");
        let hi = [Message::User("hi".into())];
        let rejected = [400, 404, 409, 412, 413, 422, 431].map(|s| (s, ErrorKind::Rejected));
        let passing = [408, 500, 503, 529].map(|s| (s, ErrorKind::Service));
        for (status, kind) in rejected.into_iter().chain([(402, ErrorKind::Credit)]).chain(passing) {
            api.push_json(status, json!({"type": "error", "error": {"type": "error", "message": "no"}}).to_string());
            let e = ask(&m, &hi).await.unwrap_err();
            assert_eq!((e.kind, e.may_pass()), (kind, kind == ErrorKind::Service), "{status}: {e}");
        }
        // The one status that says both.
        let message = "Your credit balance is too low to access the Anthropic API.";
        api.push_json(400, json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}}).to_string());
        assert_eq!(ask(&m, &hi).await.unwrap_err().kind, ErrorKind::Credit);
    }

    #[tokio::test]
    async fn the_models_are_listed_and_the_effort_is_sent() {
        let api = MockHttpClient::new();
        let model = |id: &str| json!({"type": "model", "id": id, "display_name": id, "created_at": "2026-01-01T00:00:00Z"});
        api.push_json(200, json!({"data": [model("new"), model("old")], "has_more": false, "first_id": "new", "last_id": "old"}).to_string());
        let m = Claude::new(api.client(), "m").effort(String::from("high"));
        assert_eq!(m.models().await.unwrap(), ["new", "old"]);
        api.push_events(reply("ok", "end_turn"));
        ask(&m, &[Message::User("hi".into())]).await.unwrap();
        assert_eq!(api.requests()[1].json()["output_config"]["effort"], "high");
    }
}

fn timings() -> Value {
    json!({"cache_n": 60, "prompt_n": 30, "prompt_ms": 20.0, "predicted_n": 5, "predicted_ms": 50.0,
        "prompt_per_second": 1500.0, "predicted_per_second": 100.0, "draft_n": 4, "draft_n_accepted": 3})
}

/// llama.cpp puts them beside what the format has, in the last event.
#[tokio::test]
async fn the_speed_that_the_server_measured_comes_along_in_both_formats() {
    let end = |timings: Value| {
        let mut last = json!({"type": "response.completed", "response": {"status": "completed", "output": call_items(),
            "usage": {"input_tokens": 90, "output_tokens": 5}}});
        last["timings"] = timings;
        events(&[last])
    };
    let chat_end = |timings: Value| {
        let mut last = json!({"choices": [], "usage": {"prompt_tokens": 90, "completion_tokens": 5}});
        last["timings"] = timings;
        events(&[chat(json!({"content": "hi"}), Value::Null), chat(json!({}), json!("stop")), last]) + "data: [DONE]\n\n"
    };
    let whole = Speed { read: 30, read_ms: 20.0, wrote: 5, wrote_ms: 50.0, drafted: Some(4), accepted: Some(3) };
    assert_eq!((whole.reads(), whole.writes()), (Some(1500.0), Some(100.0)));
    let plain = json!({"prompt_n": 0, "prompt_ms": 0.0, "predicted_n": 5, "predicted_ms": 50.0});
    let cases = [
        (timings(), Some(whole)),
        (plain, Some(Speed { wrote: 5, wrote_ms: 50.0, ..Speed::default() })),
        (Value::Null, None),
        // Half of it is not enough to work out a speed.
        (json!({"prompt_n": 30, "predicted_n": 5}), None),
    ];
    for (given, want) in cases {
        for (api, body) in [(Api::Responses, end(given.clone())), (Api::ChatCompletions, chat_end(given.clone()))] {
            let s = server(vec![(200, body)]).await;
            let r = ask(&Http::new(api, &s.url, "m"), &[Message::User("hi".into())]).await.0.unwrap();
            assert_eq!(r.speed, want, "{api:?} {given}");
            assert_eq!(r.usage, Usage { input: 90, cached: None, output: 5 }, "{api:?}");
        }
    }
    // No rate is made up where nothing was read.
    assert_eq!(Speed::default().reads(), None);
}

#[tokio::test]
async fn how_much_a_model_can_hold_is_asked_for_and_silence_is_no_error() {
    async fn find(status: &str, list: Value) -> Sizes {
        let answer = format!("HTTP/1.1 {status}\r\nconnection: close\r\n\r\n{list}");
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", l.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let _ = s.read(&mut [0; 4096]).await.unwrap();
            s.write_all(answer.as_bytes()).await.unwrap();
        });
        let sizes = Sizes::default();
        sizes.find(&Http::new(Api::ChatCompletions, &url, "mine")).await;
        sizes
    }
    let one = |id: &str, size: u64| json!({"id": id, "meta": {"n_ctx": size, "n_ctx_train": 262_144}});
    let cases = [
        (json!({"data": [one("other", 4_096), one("mine", 65_536)]}), Some(65_536)),
        // A server with a single model takes any name for it.
        (json!({"data": [one("model.gguf", 32_768)]}), Some(32_768)),
        (json!({"data": [one("a", 4_096), one("b", 8_192)]}), None),
        // Ollama, or a router whose model is not loaded.
        (json!({"data": [{"id": "mine", "object": "model"}]}), None),
        (json!({"data": [one("mine", 0)]}), None),
        (json!("odd"), None),
    ];
    for (list, want) in cases {
        assert_eq!(find("200 OK", list.clone()).await.of("mine"), want, "{list}");
    }
    assert_eq!(find("500 X", json!({})).await.of("mine"), None);
    // Nobody is there.
    let sizes = Sizes::default();
    sizes.find(&Http::new(Api::Responses, "http://127.0.0.1:1/v1", "mine")).await;
    assert_eq!(sizes, Sizes::default());
}

/// Q37 of `spec/NEXT_PHASE.md`: at most 3 seconds.
#[tokio::test]
async fn a_service_that_never_answers_does_not_hold_up_the_start() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let m = Http::new(Api::Responses, &format!("http://{}/v1", l.local_addr().unwrap()), "mine");
    let sizes = Sizes::default();
    let began = std::time::Instant::now();
    sizes.find(&m).await;
    // A busy computer can take a little longer to notice.
    assert!(began.elapsed() < Duration::from_millis(3_500), "{:?}", began.elapsed());
    assert_eq!(sizes.of("mine"), None);
}
