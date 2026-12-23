//! Replies that break off, and conversations that outgrow the model.

mod common;
use common::*;
use misan_harness::agent::{Agent, Ended, Event, Listener, Options, Summaries};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::*;
use misan_harness::plugin::{Hooks, Plugin, Registry, Who};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use serde_json::{json, Value};
use std::io;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct Set {
    dir: tempfile::TempDir,
    agent: Agent,
    events: Arc<Mutex<Vec<Event>>>,
}

async fn set(model: Arc<dyn Model>, change: impl FnOnce(&mut Config)) -> Set {
    let dir = tempfile::tempdir().unwrap();
    let events = Arc::new(Mutex::new(vec![]));
    let to = events.clone();
    let mut c = Config::new(model, Settings::new(dir.path()).unwrap(), Arc::new(Script::default()));
    c.skills.clear();
    c.options.events = Some(Listener::new(move |e: &Event| to.lock().unwrap().push(e.clone())));
    change(&mut c);
    Set { agent: session::start(c).await.unwrap(), events, dir }
}

impl Set {
    async fn say(&mut self, text: &str) -> Result<Ended, ModelError> {
        self.agent.say(text, &mut |_| {}).await
    }
    fn restarts(&self) -> Vec<u64> {
        let events = self.events.lock().unwrap();
        events.iter().filter_map(|e| if let Event::Restarted { wait, .. } = e { Some(wait.as_secs()) } else { None }).collect()
    }
}

fn lost(retry_after: Option<u64>) -> Result<Reply, ModelError> {
    Err(ModelError { retry_after: retry_after.map(Duration::from_secs), ..ModelError::new(ErrorKind::Connection, "line down") })
}

/// What a server does with one request.
#[derive(Clone)]
enum Act {
    /// Sends this and hangs up.
    Drop(String),
    /// Sends this and goes silent.
    Hang(String),
}

async fn server(acts: Vec<Act>) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move {
        let mut silent = vec![];
        for act in acts {
            let (mut s, _) = l.accept().await.unwrap();
            let (mut got, mut b) = (vec![], [0; 4096]);
            loop {
                let n = s.read(&mut b).await.unwrap();
                got.extend_from_slice(&b[..n]);
                let text = String::from_utf8_lossy(&got);
                let Some((h, body)) = text.split_once("\r\n\r\n") else { continue };
                let len = h.to_lowercase().lines().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok());
                if body.len() >= len.unwrap_or(0) {
                    break;
                }
            }
            let (Act::Drop(body) | Act::Hang(body)) = &act;
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            s.write_all(format!("{head}{body}").as_bytes()).await.unwrap();
            s.flush().await.unwrap();
            if let Act::Hang(_) = act {
                silent.push(s);
            }
        }
        std::future::pending::<()>().await;
    });
    url
}

fn chat(delta: Value, end: Option<&str>) -> String {
    format!("data: {}\n\n", json!({"choices": [{"index": 0, "delta": delta, "finish_reason": end}]}))
}

#[tokio::test]
async fn a_reply_that_breaks_off_or_stalls_leads_to_one_answer_and_no_call_runs_twice() {
    let write = |name: &str| {
        let args = json!({"file_path": name, "content": "x"}).to_string();
        chat(json!({"tool_calls": [{"index": 0, "id": "c", "function": {"name": "Write", "arguments": args}}]}), None)
    };
    let done = "data: [DONE]\n\n";
    let dir = tempfile::tempdir().unwrap();
    let path = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    let url = server(vec![
        // A call that never came to its end must not run.
        Act::Drop(chat(json!({"content": "Let me "}), None) + &write(&path("broken"))),
        Act::Drop(write(&path("whole")) + &chat(json!({}), Some("tool_calls")) + done),
        Act::Hang(chat(json!({"content": "The ans"}), None)),
        Act::Drop(chat(json!({"content": "The answer"}), Some("stop")) + done),
    ])
    .await;
    let model = Http::new(Api::ChatCompletions, &url, "m").stall(Duration::from_millis(200));
    let mut s = set(Arc::new(model), |c| {
        c.settings = Settings::new(dir.path()).unwrap();
        c.options.retries.waits = vec![Duration::from_millis(5); 5];
    })
    .await;
    let mut heard = String::new();
    let end = s.agent.say("go", &mut |t| heard.push_str(t)).await.unwrap();
    assert_eq!(end, Ended::Answer("The answer".into()));
    assert_eq!(s.restarts().len(), 2, "each is told, so that the text so far can be taken away: {heard}");
    assert!(dir.path().join("whole").exists() && !dir.path().join("broken").exists());
    let results = s.agent.messages().iter().filter(|m| matches!(m, Message::Results(_))).count();
    assert_eq!(results, 1);
}

#[tokio::test(start_paused = true)]
async fn waits_grow_keep_to_what_the_service_asks_and_have_an_end() {
    let model = Does::new(|_, _| lost(None));
    let mut s = set(model.clone(), |_| {}).await;
    assert_eq!(s.say("go").await.unwrap_err().kind, ErrorKind::Connection);
    assert_eq!((s.restarts(), model.count()), (vec![2, 4, 8, 16, 30], 6));

    let model = Does::new(|_, n| if n == 0 { lost(Some(77)) } else { says("ok") });
    let mut s = set(model, |_| {}).await;
    s.say("go").await.unwrap();
    assert_eq!(s.restarts(), [77]);

    let model = Does::new(|_, _| lost(Some(3_600)));
    let mut s = set(model.clone(), |_| {}).await;
    s.say("go").await.unwrap_err();
    assert_eq!((s.restarts().len(), model.count()), (0, 1), "nobody waits for an hour");

    let model = Does::new(|_, _| Err(ModelError::new(ErrorKind::Auth, "wrong key")));
    let mut s = set(model.clone(), |_| {}).await;
    s.say("go").await.unwrap_err();
    assert_eq!(model.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_wait_for_the_next_try() {
    let mut s = set(Does::new(|_, _| lost(Some(200))), |_| {}).await;
    let steer = s.agent.steer();
    let stop = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        steer.stop();
    };
    let start = tokio::time::Instant::now();
    let (end, ()) = tokio::join!(s.say("go"), stop);
    assert_eq!(end.unwrap(), Ended::Stopped);
    assert!(start.elapsed() < Duration::from_secs(2));
}

/// Has something that must not get lost.
struct Goal;
impl Plugin for Goal {
    fn name(&self) -> &str {
        "goal"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.hooks(Goal);
        Ok(())
    }
}
impl Hooks for Goal {
    fn carries(&self, _: &Who) -> Option<String> {
        Some("GOAL: 40 green tests".into())
    }
}

/// Ends each turn after a call with a long result, in which one line matters.
fn works(r: &Request, summary: Result<Reply, ModelError>) -> Result<Reply, ModelError> {
    let last = last_of(r);
    if last.starts_with("Sum up") {
        return summary;
    }
    match r.messages.last() {
        Some(Message::Results(_)) => says("done"),
        _ => calls(&[("Read", json!({"file_path": last.rsplit("read ").next().unwrap().lines().next().unwrap()}))]),
    }
}

async fn read_long_files(s: &mut Set, turns: usize) {
    for i in 0..turns {
        let text = format!("order ORD-{i}{i}{i}7 failed\n{}", "filler words here\n".repeat(700));
        let path = s.dir.path().join(format!("file{i}.txt"));
        std::fs::write(&path, text).unwrap();
        assert_eq!(s.say(&format!("turn {i}, read {}", path.display())).await.unwrap(), Ended::Answer("done".into()));
    }
}

#[tokio::test]
async fn nothing_important_is_lost_when_no_summary_ever_works() {
    let model = Does::new(|r, _| works(r, Err(ModelError::new(ErrorKind::Service, "no"))));
    let mut s = set(model.clone(), |c| {
        c.options = Options { compact_at: Some(4_500), events: c.options.events.take(), ..no_retries() };
        c.plugins.push(Arc::new(Goal));
    })
    .await;
    read_long_files(&mut s, 9).await;
    let notes = s.events.lock().unwrap().iter().filter(|e| **e == Event::Compacted { summary: false }).count();
    assert!(notes >= 3, "{notes}");
    let told = model.last();
    for i in 0..9 {
        assert!(told.contains(&format!("ORD-{i}{i}{i}7")) && told.contains(&format!("turn {i}, read")), "{i}: {told}");
    }
    assert!(told.contains("GOAL: 40 green tests") && told.contains("No summary could be made"), "{told}");
    let last = model.sent.lock().unwrap().last().unwrap().1.clone();
    check_order(&last);
}

#[tokio::test]
async fn a_summary_brings_exact_facts_the_users_words_and_what_plugins_carry() {
    let model = Does::new(|r, _| works(r, says("We read files.")));
    let mut s = set(model.clone(), |c| {
        c.options.compact_at = Some(4_500);
        c.plugins.push(Arc::new(Goal));
    })
    .await;
    read_long_files(&mut s, 6).await;
    let told = model.last();
    assert!(told.contains("We read files.") && told.contains("ORD-0007") && told.contains("GOAL") && told.contains("turn 0, read"), "{told}");
    assert!(told.find("GOAL").unwrap() < told.find("We read files.").unwrap());
}

#[tokio::test]
async fn a_small_model_gets_a_limit_that_fits_it() {
    let mut model = Does::new(|r, _| works(r, says("short")));
    // Holds 16,000 tokens.
    Arc::get_mut(&mut model).unwrap().window = Some(16_000);
    let mut s = set(model.clone(), |_| {}).await;
    read_long_files(&mut s, 8).await;
    let sizes = model.sent.lock().unwrap().iter().map(|(_, m)| format!("{m:?}").len()).max().unwrap();
    assert!(sizes < 16_000 * 3, "{sizes}");
    assert!(s.events.lock().unwrap().contains(&Event::Compacted { summary: true }));
}

#[tokio::test]
async fn a_service_that_finds_the_conversation_too_long_gets_a_shorter_one() {
    let model = Does::new(|r, _| {
        let long = format!("{:?}", r.messages).len() > 20_000;
        if long { Err(ModelError::new(ErrorKind::Rejected, "maximum context length exceeded")) } else { works(r, says("short")) }
    });
    let mut s = set(model.clone(), |c| c.options.compact_at = Some(u64::MAX)).await;
    // Small results, so that only the length can be the reason.
    for i in 0..30 {
        let path = s.dir.path().join("f.txt");
        std::fs::write(&path, "some words ".repeat(80)).unwrap();
        assert_eq!(s.say(&format!("turn {i}, read {}", path.display())).await.unwrap(), Ended::Answer("done".into()));
    }
    assert!(s.events.lock().unwrap().iter().any(|e| matches!(e, Event::Compacted { .. })));
}

#[tokio::test]
async fn a_model_for_summaries_is_used_and_no_other_sees_the_text_unless_the_user_lets_it() {
    for fall_back in [false, true] {
        let main = Does::new(|r, _| works(r, says("by the main model")));
        let asked = Arc::new(AtomicU32::new(0));
        let count = asked.clone();
        // It works once and then breaks.
        let helper = Does::new(move |r, _| {
            assert!(r.tools.is_empty() && r.messages.len() == 1);
            match count.fetch_add(1, Ordering::SeqCst) {
                0 => says("by the helper"),
                _ => Err(ModelError::new(ErrorKind::Service, "off")),
            }
        });
        let by = helper.clone();
        let mut s = set(main.clone(), |c| {
            c.options = Options { compact_at: Some(4_500), events: c.options.events.take(), ..no_retries() };
            c.summaries = Some(Summaries { model: by, fall_back });
        })
        .await;
        read_long_files(&mut s, 9).await;
        let all = format!("{:?}", main.sent.lock().unwrap());
        assert!(all.contains("by the helper"));
        assert_eq!(all.contains("Sum up this conversation"), fall_back);
        assert_eq!(all.contains("No summary could be made"), !fall_back);
        assert!(helper.last().contains("turn 0, read"));
    }
}

#[tokio::test]
async fn a_long_task_list_is_cut_at_its_end_so_that_open_tasks_go_first() {
    let make = |i: usize| ("TaskCreate", json!({"subject": format!("task {i:03} {}", "x".repeat(80)), "description": "d"}));
    let done = |i: usize| ("TaskUpdate", json!({"taskId": i.to_string(), "status": "completed"}));
    let steps = AtomicU32::new(0);
    let model = Does::new(move |r, _| {
        if last_of(r).starts_with("Sum up") {
            return says("summary");
        }
        // 160 tasks, of which the first half get done, then a long reply so that the conversation is summed up.
        match steps.fetch_add(1, Ordering::SeqCst) {
            0 => calls(&(1..=160).map(make).collect::<Vec<_>>()),
            1 => calls(&(1..=80).map(done).collect::<Vec<_>>()),
            2 => says(&"word ".repeat(9_000)),
            _ => says("ok"),
        }
    });
    let mut s = set(model, |c| (c.options.compact_at, c.loops) = (Some(9_000), None)).await;
    s.say("go").await.unwrap();
    s.say("more").await.unwrap();
    let Message::User(summed) = &s.agent.messages()[0] else { panic!() };
    let list = summed.split("The task list:\n").nth(1).unwrap().split("\n\n").next().unwrap();
    let (tasks, rest) = list.rsplit_once('\n').unwrap();
    let tasks: Vec<_> = tasks.lines().collect();
    for (i, line) in tasks.iter().enumerate() {
        assert_eq!(*line, format!("#{0} [pending] task {0:03} {1}", 81 + i, "x".repeat(80)));
    }
    assert!(tasks.len() > 60 && tasks.len() < 80, "{}", tasks.len());
    assert_eq!(rest, format!("[{} more tasks were left out here]", 160 - tasks.len()));
}
