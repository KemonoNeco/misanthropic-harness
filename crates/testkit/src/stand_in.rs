//! Servers that play a service on this computer, for the tests of programs.

use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until this is so, for half a minute at most.
pub async fn until(what: &str, mut is: impl FnMut() -> bool) {
    for _ in 0..6_000 {
        if is() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("it never came to this: {what}");
}

/// Gives what `answer` makes of the first line and the body of each request, and keeps the requests with their heads. Each has a thread of
/// its own, so one that takes long holds up no other.
pub fn serves(at: IpAddr, answer: impl Fn(&str, &str) -> String + Send + Sync + 'static) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((at, 0)).unwrap();
    let (url, heard) = (format!("http://{}", listener.local_addr().unwrap()), Arc::new(Mutex::new(vec![])));
    let (all, answer) = (heard.clone(), Arc::new(answer));
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let (all, answer) = (all.clone(), answer.clone());
            std::thread::spawn(move || {
                let mut from = BufReader::new(c.try_clone().unwrap());
                let (mut head, mut length) = (String::new(), 0);
                while from.read_line(&mut head).is_ok_and(|n| n > 2) {
                    let last = head.lines().last().unwrap_or_default().to_lowercase();
                    length = last.strip_prefix("content-length:").map_or(length, |n| n.trim().parse().unwrap());
                }
                let mut body = vec![0; length];
                if from.read_exact(&mut body).is_err() {
                    return;
                }
                let body = String::from_utf8(body).unwrap();
                lock(&all).push(format!("{head}{body}"));
                let text = answer(head.lines().next().unwrap_or_default(), &body);
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            });
        }
    });
    (url, heard)
}

#[derive(Default)]
struct State {
    /// What it says next. After that, it says "done".
    replies: VecDeque<Value>,
    asked: Vec<Value>,
    /// Requests where the user said this last wait until they are let go.
    holds: Option<String>,
    may_go: usize,
    passes_on: bool,
}

/// Ollama with its own interface and one model, `m`, that can hold 40,960 tokens. It is loaded, and half of it is on the graphics card.
#[derive(Clone)]
pub struct Ollama {
    pub url: String,
    state: Arc<(Mutex<State>, Condvar)>,
}

/// The message of a model that makes these calls.
pub fn makes(calls: &[(&str, Value)]) -> Value {
    let calls: Vec<_> = calls.iter().map(|(name, input)| json!({"function": {"name": name, "arguments": input}})).collect();
    json!({"role": "assistant", "content": "", "tool_calls": calls})
}

/// What the user said last. A call that the model made can have the same words.
fn said(request: &Value) -> String {
    let mut all = request["messages"].as_array().into_iter().flatten().filter(|m| m["role"] == "user");
    all.next_back().map(|m| m["content"].to_string()).unwrap_or_default()
}

impl Ollama {
    pub fn new() -> Ollama {
        Ollama::at(Ipv4Addr::LOCALHOST.into())
    }

    pub fn at(ip: IpAddr) -> Ollama {
        let state: Arc<(Mutex<State>, Condvar)> = Arc::default();
        let own = state.clone();
        let (url, _) = serves(ip, move |line, body| {
            let path = line.split(' ').nth(1).unwrap_or_default();
            let loaded = json!({"name": "m:latest", "model": "m:latest", "context_length": 9_000, "size": 100, "size_vram": 50});
            match path {
                "/api/show" if lock(&own.0).passes_on => json!({"remote_host": "https://ollama.com", "remote_model": "big"}).to_string(),
                "/api/show" => json!({"model_info": {"general.architecture": "x", "x.context_length": 40_960}}).to_string(),
                "/api/ps" => json!({"models": [loaded]}).to_string(),
                "/api/tags" => json!({"models": [loaded]}).to_string(),
                "/api/chat" => Ollama::says(&own, serde_json::from_str(body).unwrap()),
                _ => "404 page not found".into(),
            }
        });
        Ollama { url, state }
    }

    fn says((state, freed): &(Mutex<State>, Condvar), body: Value) -> String {
        let mut s = lock(state);
        s.asked.push(body.clone());
        let is_held = |s: &State| s.may_go == 0 && s.holds.as_ref().is_some_and(|h| said(&body).contains(h));
        if is_held(&s) {
            s = freed.wait_while(s, |s| is_held(s)).unwrap_or_else(PoisonError::into_inner);
            s.may_go = s.may_go.saturating_sub(1);
        }
        let usual = || json!({"role": "assistant", "content": "done"});
        let is_test = body["tools"].as_array().is_some_and(|t| t.iter().any(|t| t["function"]["name"] == "connection_test"));
        let message = if is_test {
            let asked = body["messages"][0]["content"].as_str().unwrap_or_default();
            makes(&[("connection_test", json!({"word": asked.split('"').nth(1)}))])
        } else {
            s.replies.pop_front().unwrap_or_else(usual)
        };
        let part = json!({"model": "m", "message": message, "done": false});
        let end = json!({"model": "m", "message": {"role": "assistant", "content": ""}, "done": true, "done_reason": "stop", "prompt_eval_count": 500,
            "prompt_eval_duration": 1_000_000_000_u64, "eval_count": 20, "eval_duration": 1_000_000_000_u64});
        format!("{part}\n{end}\n")
    }

    pub fn replies(&self, all: impl IntoIterator<Item = Value>) {
        lock(&self.state.0).replies.extend(all);
    }

    /// From now on, it says that its model runs elsewhere, whatever it is called.
    pub fn passes_on(&self) {
        lock(&self.state.0).passes_on = true;
    }

    /// The requests to the model so far.
    pub fn asked(&self) -> Vec<Value> {
        lock(&self.state.0).asked.clone()
    }

    /// Which of these texts is in the last message by the user, for each request that has one of them.
    pub fn order(&self, texts: &[&str]) -> Vec<String> {
        let of = |r: &Value| texts.iter().find(|t| said(r).contains(**t)).map(|t| t.to_string());
        self.asked().iter().filter_map(of).collect()
    }

    /// From now on, requests where the user said this last get no reply before [`Ollama::lets_go`].
    pub fn holds(&self, text: &str) {
        lock(&self.state.0).holds = Some(text.into());
    }

    /// Lets one of them go, now or when it comes.
    pub fn lets_go(&self) {
        lock(&self.state.0).may_go += 1;
        self.state.1.notify_all();
    }

    /// All of them, also later.
    pub fn holds_nothing(&self) {
        lock(&self.state.0).holds = None;
        self.state.1.notify_all();
    }

    /// Criterion 2.7: the size of the context, the longest reply and how long the model stays loaded were in each request.
    pub fn check_settings(&self, context: u64) {
        let asked = self.asked();
        assert!(!asked.is_empty());
        for r in asked {
            assert_eq!(r["options"]["num_ctx"], context, "{r}");
            assert!(r["options"]["num_predict"].as_u64().is_some_and(|n| n > 0) && r["keep_alive"] == 1_800, "{r}");
        }
    }
}

impl Default for Ollama {
    fn default() -> Ollama {
        Ollama::new()
    }
}
