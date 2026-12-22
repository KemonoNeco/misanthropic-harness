//! Lets Claude Code use this harness's tools, to check that they work with a real Claude model on the user's own
//! sign-in. Every call goes through the guard. Nobody is there to answer, so whatever would ask is refused.
//!
//! It speaks the Model Context Protocol on standard input and output: one JSON message per line.
//! Usage: mcp <project folder> <record folder> [allow rule]...

use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Guard, Question};
use misan_harness::model::ToolCall;
use misan_harness::record::{ms, Entry, Recorder};
use misan_harness::settings::Settings;
use misan_harness::tools;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::Arc;

struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let mut settings = Settings::new(Path::new(&args[1]))?;
    let record = Recorder::to(Path::new(&args[2]))?;
    for rule in &args[3..] {
        settings = settings.allow(rule)?;
    }
    let mut guard = Guard::new(settings, Arc::new(Nobody));
    guard.new_turn("");
    let tools = tools::base();
    let mut n = 0;
    for line in std::io::stdin().lock().lines() {
        let m: Value = serde_json::from_str(&line?)?;
        let Some(id) = m.get("id") else { continue };
        let result = match m["method"].as_str().unwrap_or("") {
            "initialize" => json!({
                "protocolVersion": m["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "misan", "version": "0.1.0"}
            }),
            "tools/list" => {
                let one = |t: &Arc<dyn tools::Tool>| {
                    let s = t.spec();
                    json!({"name": s.name, "description": s.description, "inputSchema": s.schema})
                };
                json!({ "tools": tools.iter().map(one).collect::<Vec<_>>() })
            }
            "tools/call" => {
                n += 1;
                let name = m["params"]["name"].as_str().unwrap_or("").to_string();
                let input = m["params"]["arguments"].clone();
                let call = ToolCall { id: n.to_string(), name: name.clone(), input: input.clone() };
                let (text, error, images) = match tools.iter().find(|t| t.spec().name == name) {
                    // Every request gets an answer, or the client waits for one.
                    None => (format!("There is no tool called {name}."), true, Vec::new()),
                    Some(tool) => match guard.clear(tool.clone(), &call, n).await {
                        Ok(c) => {
                            let done = c.run().await;
                            let took_ms = ms(done.took);
                            let o = guard.finished(done);
                            let (output, error) = (o.text.clone(), o.error);
                            record.write(|| Entry::Tool { name, input, output, error, took_ms });
                            (o.text, o.error, o.images)
                        }
                        Err(e) => {
                            let (why, message) = (e.kind.into(), e.message.clone());
                            record.write(|| Entry::Refusal { name, input, why, message });
                            (e.message, true, Vec::new())
                        }
                    },
                };
                let picture = |i: &tools::Image| json!({"type": "image", "data": *i.data, "mimeType": i.media});
                let text = json!({"type": "text", "text": text});
                let content: Vec<_> = std::iter::once(text).chain(images.iter().map(picture)).collect();
                json!({"content": content, "isError": error})
            }
            _ => json!({}),
        };
        let mut out = std::io::stdout().lock();
        writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": id, "result": result}))?;
        out.flush()?;
    }
    Ok(())
}
