//! What a model server can use again from its cache: every request of a session begins like the one before it, to the byte. And
//! how much time the harness adds to a request. Both are seen where they count, on the wire.

mod common;
use common::*;
use futures::future::BoxFuture;
use misan_harness::agent::Agent;
use misan_harness::guard::Job;
use misan_harness::model::http::{Api, Http};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type Bodies = Arc<Mutex<Vec<String>>>;

/// A server that keeps what it was sent, and answers at once with what `reply` makes of it.
async fn server(reply: impl Fn(&Value) -> String + Send + Sync + 'static) -> (String, Bodies) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (url, bodies) = (format!("http://{}/v1", l.local_addr().unwrap()), Bodies::default());
    let (keep, reply) = (bodies.clone(), Arc::new(reply));
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            s.set_nodelay(true).unwrap();
            let (keep, reply) = (keep.clone(), reply.clone());
            tokio::spawn(async move {
                let (mut got, mut part) = (vec![], vec![0; 256 * 1024]);
                loop {
                    let head = got.windows(4).position(|w| w == b"\r\n\r\n").map(|at| (at + 4, String::from_utf8_lossy(&got[..at]).to_lowercase()));
                    let whole = head.map(|(at, h)| (at, at + h.lines().find_map(|l| l.strip_prefix("content-length: ")?.parse::<usize>().ok()).unwrap_or(0)));
                    if let Some((at, end)) = whole.filter(|(_, end)| got.len() >= *end) {
                        let body = String::from_utf8(got[at..end].to_vec()).unwrap();
                        got.drain(..end);
                        let text = reply(&serde_json::from_str(&body).unwrap());
                        keep.lock().unwrap().push(body);
                        let head = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n", text.len());
                        s.write_all((head + &text).as_bytes()).await.unwrap();
                        continue;
                    }
                    match s.read(&mut part).await {
                        Ok(n @ 1..) => got.extend_from_slice(&part[..n]),
                        _ => return,
                    }
                }
            });
        }
    });
    (url, bodies)
}

/// The fields of a JSON object with the bytes of their values, in order.
fn fields(body: &str) -> Vec<(&str, &str)> {
    let (mut all, mut deep, mut quoted, mut escaped, mut start) = (vec![], 0, false, false, 1);
    for (i, b) in body.bytes().enumerate() {
        match b {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b'{' | b'[' => deep += 1,
            b'}' | b']' | b',' if deep == 1 => {
                let (name, value) = body[start..i].split_once(':').unwrap();
                all.push((name.trim_matches('"'), value));
                start = i + 1;
            }
            b'}' | b']' => deep -= 1,
            _ => {}
        }
    }
    all
}

/// Where the second request does not go on from the first one, in words. The conversation may only get longer at its end.
fn first_difference(before: &str, after: &str) -> Option<String> {
    let (a, b) = (fields(before), fields(after));
    let names = |f: &[(&str, &str)]| f.iter().map(|(n, _)| n.to_string()).collect::<Vec<_>>();
    if names(&a) != names(&b) {
        return Some(format!("the fields are {:?} and then {:?}", names(&a), names(&b)));
    }
    a.iter().zip(&b).find_map(|((name, old), (_, new))| {
        let grows = ["messages", "input"].contains(name);
        let must = if grows { old.strip_suffix(']').unwrap() } else { old };
        if if grows { new.starts_with(must) } else { new == old } {
            return None;
        }
        let at = must.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
        let part = |t: &str| String::from_utf8_lossy(&t.as_bytes()[at.saturating_sub(30).min(t.len())..(at + 30).min(t.len())]).into_owned();
        Some(format!("{name} differs from byte {at}: {:?} and then {:?}", part(must), part(new)))
    })
}

fn chat(event: Value) -> String {
    format!("data: {event}\n\ndata: [DONE]\n\n")
}

/// Calls these tools one after another, one for each request, and then answers each message.
fn works(steps: Vec<(&'static str, Value)>, api: Api) -> impl Fn(&Value) -> String + Send + Sync {
    let left = Mutex::new(steps.into_iter());
    move |_| {
        let step = left.lock().unwrap().next();
        let id = format!("c{}", left.lock().unwrap().len());
        match (api, step) {
            (Api::ChatCompletions, Some((name, input))) => {
                let call = json!({"index": 0, "id": id, "function": {"name": name, "arguments": input.to_string()}});
                chat(json!({"choices": [{"index": 0, "delta": {"content": "Next.", "reasoning_content": "Hm.", "tool_calls": [call]}, "finish_reason": "tool_calls"}]}))
            }
            (Api::ChatCompletions, None) => chat(json!({"choices": [{"index": 0, "delta": {"content": "Done."}, "finish_reason": "stop"}]})),
            (Api::Responses, step) => {
                let item = match step {
                    Some((name, input)) => json!({"type": "function_call", "id": format!("f{id}"), "call_id": id, "name": name, "arguments": input.to_string()}),
                    None => json!({"type": "message", "id": "m", "role": "assistant", "content": [{"type": "output_text", "text": "Done.", "annotations": []}]}),
                };
                let response = json!({"status": "completed", "output": [item], "usage": {"input_tokens": 5, "output_tokens": 1}});
                format!("data: {}\n\n", json!({"type": "response.completed", "response": response}))
            }
        }
    }
}

/// A tool that the model has to load first.
struct Rare(Spec);

impl Tool for Rare {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn deferred(&self) -> bool {
        true
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        Box::pin(async { Output::ok("rare") })
    }
}

struct Rarely;

impl Plugin for Rarely {
    fn name(&self) -> &str {
        "rarely"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        to.tool(Rare(Spec::new("Rare", "Is hardly ever used.", json!({"type": "object"}))));
        Ok(())
    }
}

async fn agent(dir: &Path, url: &str, api: Api, plugins: Vec<Arc<dyn Plugin>>) -> Agent {
    let mut c = Config::new(Arc::new(Http::new(api, url, "m")), Settings::new(dir).unwrap(), Arc::new(Script::default()));
    c.skills.clear();
    c.plugins = plugins;
    session::start(c).await.unwrap()
}

/// What a session sends that uses its tools, in three turns.
async fn session(api: Api, more: Vec<(&'static str, Value)>, plugins: Vec<Arc<dyn Plugin>>) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one \"two\" \\ drei ß\n").unwrap();
    std::fs::write(dir.path().join("AGENTS.md"), "Be kind.\n").unwrap();
    let todo = json!({"todos": [{"content": "Look", "status": "in_progress", "activeForm": "Looking"}]});
    let mut steps = vec![("Read", json!({"file_path": "a.txt"})), ("TodoWrite", todo), ("Read", json!({"file_path": "missing.txt"})), ("Glob", json!({"pattern": "*.txt"}))];
    steps.extend(more);
    let (url, bodies) = server(works(steps, api)).await;
    let mut a = agent(dir.path(), &url, api, plugins).await;
    for text in ["Look at a.txt", "And now?", "Thanks"] {
        a.say(text, &mut |_| {}).await.unwrap();
        // The time and the files are other ones in the next turn.
        std::fs::write(dir.path().join("b.txt"), text).unwrap();
    }
    let sent = bodies.lock().unwrap().clone();
    assert!(sent.len() >= 7, "{}", sent.len());
    sent
}

/// Q26.
#[tokio::test]
async fn every_request_of_a_session_goes_on_from_the_one_before_to_the_byte() {
    for api in [Api::ChatCompletions, Api::Responses] {
        let sent = session(api, vec![], vec![]).await;
        for (i, pair) in sent.windows(2).enumerate() {
            assert_eq!(first_difference(&pair[0], &pair[1]), None, "{api:?}, request {}", i + 2);
        }
        // Without this, there would be nothing to see here.
        let has = |name: &str| fields(&sent[0]).iter().any(|(n, v)| *n == name && v.len() > 100);
        assert!(has("tools") && (has("messages") || has("instructions")), "{:?}", fields(&sent[0]).iter().map(|f| f.0).collect::<Vec<_>>());
    }
}

/// The one exception to Q26: the agent loaded a tool that was held back, since it is hardly ever used. Even then, all that was
/// there before stays as it was.
#[tokio::test]
async fn a_tool_that_was_loaded_comes_after_all_others() {
    let load = ("ToolSearch", json!({"query": "select:Rare"}));
    let sent = session(Api::ChatCompletions, vec![load, ("Rare", json!({}))], vec![Arc::new(Rarely)]).await;
    let differ: Vec<_> = sent.windows(2).filter_map(|p| Some((first_difference(&p[0], &p[1])?, p))).collect();
    let [(why, pair)] = &differ[..] else { panic!("{:?}", differ.iter().map(|d| &d.0).collect::<Vec<_>>()) };
    assert!(why.starts_with("tools differs from byte"), "{why}");
    let tools = |body: &str| fields(body).iter().find(|f| f.0 == "tools").unwrap().1.to_string();
    assert!(tools(&pair[1]).starts_with(tools(&pair[0]).strip_suffix(']').unwrap()));
}

#[test]
fn the_first_difference_is_named() {
    let body = |system: &str, more: &str| format!(r#"{{"model":"m","messages":[{{"role":"system","content":"{system}"}}{more}],"tools":[1,{{"a":"}},]"}}]}}"#);
    let one = body("It is 10:00.", "");
    assert_eq!(first_difference(&one, &body("It is 10:00.", r#",{"role":"user"}"#)), None);
    let why = first_difference(&one, &body("It is 10:01.", "")).unwrap();
    assert!(why.starts_with("messages differs from byte ") && why.contains("10:00") && why.contains("10:01"), "{why}");
    assert!(first_difference(&one, &one.replace("[1,", "[2,")).unwrap().starts_with("tools differs from byte 1"));
    assert!(first_difference(&one, &one.replace("\"model\":\"m\",", "")).unwrap().starts_with("the fields are"));
}

/// Q29: a whole turn with a long conversation, in which the server takes no time. So this holds all that the harness adds, with the
/// way to the server and back. A busy computer slows down some tries, but slow code all of them.
#[tokio::test(flavor = "multi_thread")]
async fn the_harness_adds_at_most_5_ms_to_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let (url, bodies) = server(works(vec![], Api::ChatCompletions)).await;
    let mut a = agent(dir.path(), &url, Api::ChatCompletions, vec![]).await;
    // About 25,000 tokens, which is less than what is summed up.
    for i in 0..50 {
        a.say(&format!("{i} {}", "some words of a long talk ".repeat(80)), &mut |_| {}).await.unwrap();
    }
    let mut medians = vec![];
    for _ in 0..5 {
        let mut took = vec![];
        for _ in 0..21 {
            let start = Instant::now();
            a.say("go on", &mut |_| {}).await.unwrap();
            took.push(start.elapsed());
        }
        took.sort();
        medians.push(took[took.len() / 2]);
        if medians.last().unwrap() <= &Duration::from_millis(5) {
            println!("{medians:?} for {} bytes", bodies.lock().unwrap().last().unwrap().len());
            return;
        }
    }
    panic!("the median of each try: {medians:?}");
}
