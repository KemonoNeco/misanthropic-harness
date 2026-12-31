//! For several test programs of the assistant.

use serde_json::json;
use std::sync::{Arc, Mutex};

/// A server for models on this computer, as `llama-server` is one. It says that its model is loaded, so nobody asks about the graphics card. In
/// a review, the model calls one tool, and a round on a task it ends at once.
pub fn serves() -> (String, Arc<Mutex<Vec<String>>>) {
    serves_after(std::time::Duration::ZERO)
}

/// The same with a model that takes so long for each reply.
pub fn serves_after(time: std::time::Duration) -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (url, heard) = (format!("http://{}/v1", listener.local_addr().unwrap()), Arc::new(Mutex::new(vec![])));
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
            let (code, answer) = if head.starts_with("GET /v1/models ") {
                ("200 OK", json!({"data": [{"id": "m", "owned_by": "llamacpp"}]}).to_string())
            } else if head.starts_with("POST /v1/chat/completions ") {
                let input = json!({"what": "together", "text": "We talked about boats.", "reason": "It was fun."}).to_string();
                let call = json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "SelfChange", "arguments": input}}]});
                let input = json!({"did": "Looked.", "next": "Write.", "status": "done"}).to_string();
                let ends = json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "EndRound", "arguments": input}}]});
                let call = if body.contains("\"name\":\"EndRound\"") { ends } else { call };
                let (delta, end) = if body.contains("\"role\":\"tool\"") { (json!({"content": "Done."}), "stop") } else { (call, "tool_calls") };
                let piece = json!({"choices": [{"index": 0, "delta": delta, "finish_reason": end}], "usage": {"prompt_tokens": 500, "completion_tokens": 20}});
                ("200 OK", format!("data: {piece}\n\ndata: [DONE]\n\n"))
            } else {
                ("404 Not Found", "{}".to_string())
            };
            all.lock().unwrap().push(format!("{} {body}", head.lines().next().unwrap_or_default()));
            if head.starts_with("POST") {
                std::thread::sleep(time);
            }
            let _ = write!(c, "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len());
        }
    });
    (url, heard)
}
