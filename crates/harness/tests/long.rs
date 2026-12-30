//! Replies that break off, and conversations that outgrow the model.

mod common;
#[path = "common/stores.rs"]
mod stores;
use common::*;
use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Compacting, Ended, Event, Listener, Options, Summaries};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::*;
use misan_harness::plugin::{Hooks, Plugin, Registry, Who};
use misan_harness::retry::Retries;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::Which;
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

/// Takes only so many bytes of messages, and says nothing about that but in its error.
fn tiny(most: usize, sums_up: bool) -> Arc<Does> {
    Does::new(move |r, _| {
        let all: usize = r.messages.iter().map(|m| if let Message::User(t) | Message::Note(t) = m { t.len() } else { format!("{m:?}").len() }).sum();
        match all > most {
            true => Err(ModelError::new(ErrorKind::Rejected, "maximum context length exceeded")),
            false if last_of(r).starts_with("Sum up") && !sums_up => Err(ModelError::new(ErrorKind::Service, "no")),
            false if last_of(r).starts_with("Sum up") => says(&"summary ".repeat(1_500)),
            false => says(&format!("ANSWER {}", "word ".repeat(300))),
        }
    })
}

/// Issue 175. The block was made for 256,000 tokens, and nothing was accepted after it any more.
#[tokio::test]
async fn a_small_model_that_nobody_knows_the_size_of_gets_a_block_that_fits() {
    for sums_up in [true, false] {
        for most in [24_000, 12_000, 6_000] {
            let model = tiny(most, sums_up);
            let mut s = set(model.clone(), |c| c.options.retries = no_retries().retries).await;
            for i in 0..40 {
                let end = s.say(&format!("turn {i} {}", "asks a lot ".repeat(100))).await;
                assert!(matches!(&end, Ok(Ended::Answer(_))), "{most} {sums_up} {i}: {end:?}");
            }
            // The newest of what the user said is still there.
            assert!(s.agent.is_summed_up() && model.last().contains("turn 39"), "{most} {sums_up}");
        }
    }
}

/// The same for a session that an earlier version left in that state, or a model that holds less than the last one.
#[tokio::test]
async fn a_block_that_nothing_answered_gets_smaller_also_after_a_restart() {
    for again in [false, true] {
        let store = tempfile::tempdir().unwrap();
        let large = tiny(usize::MAX, true);
        let mut s = set(large, |c| c.store = Some(stores::open(store.path()))).await;
        for i in 0..20 {
            s.say(&format!("turn {i} {}", "asks a lot ".repeat(100))).await.unwrap();
        }
        assert_eq!(s.agent.compact("").await, Compacting::Done);
        let small = tiny(8_000, true);
        let Set { mut agent, dir, .. } = s;
        if again {
            drop(agent);
            let saved = stores::open(store.path());
            let mut c = Config::new(small.clone(), Settings::new(dir.path()).unwrap(), Arc::new(Script::default()));
            c.skills.clear();
            c.resume = Some(saved.list(&Which::default()).unwrap()[0].id.clone());
            c.store = Some(saved);
            agent = session::start(c).await.unwrap();
        } else {
            agent.set_model(small.clone());
        }
        // A message that no smaller block makes room for changes nothing.
        let before = format!("{:?}", agent.messages()[0]);
        agent.say(&"a whole book ".repeat(1_000), &mut |_| {}).await.unwrap_err();
        agent.take_back().unwrap();
        // Beside the notice that the program was started anew.
        assert_eq!(format!("{:?}", agent.messages()[0]), before);
        assert!(!format!("{:?}", agent.messages()).contains("whole book"));
        assert!(matches!(agent.say("go on", &mut |_| {}).await, Ok(Ended::Answer(_))), "{again}");
        let sent = small.last();
        assert!(sent.contains("go on") && sent.contains("Your summary") && sent.contains("turn 19") && sent.contains("The whole conversation is saved"), "{sent}");
    }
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
async fn a_rejection_that_a_shorter_conversation_does_not_cure_changes_nothing_also_with_a_model_for_summaries() {
    let store = tempfile::tempdir().unwrap();
    let main = Does::new(|r, n| match n {
        0 => calls(&[("Read", json!({"file_path": last_of(r).rsplit("read ").next().unwrap()}))]),
        1 | 2 => Err(ModelError::new(ErrorKind::Rejected, "402 Payment Required: Insufficient Balance")),
        _ => says("paid"),
    });
    let helper = Does::new(|_, _| says("short"));
    let by = helper.clone();
    let mut s = set(main.clone(), |c| {
        c.summaries = Some(Summaries { model: by, fall_back: false });
        c.store = Some(stores::open(store.path()));
    })
    .await;
    let path = s.dir.path().join("a.txt");
    std::fs::write(&path, "PRECIOUS words on a line\n".repeat(300)).unwrap();
    let e = s.say(&format!("read {}", path.display())).await.unwrap_err();
    assert!(e.message.contains("402"), "{e}");
    assert_eq!((main.count(), helper.count()), (3, 1), "one more try with a shorter one");
    let before = format!("{:?}", s.agent.messages());
    assert!(before.matches("PRECIOUS").count() >= 300 && !before.contains("summed up"), "{before}");
    assert!(!s.events.lock().unwrap().iter().any(|e| matches!(e, Event::Compacted { .. })));

    // Nor was it saved that way.
    let Set { agent, dir, .. } = s;
    drop(agent);
    let saved = stores::open(store.path());
    let mut c = Config::new(main.clone(), Settings::new(dir.path()).unwrap(), Arc::new(Script::default()));
    c.skills.clear();
    c.resume = Some(saved.list(&Which::default()).unwrap()[0].id.clone());
    c.store = Some(saved);
    let mut agent = session::start(c).await.unwrap();
    assert_eq!(format!("{:?}", agent.messages()), before);
    agent.go_on(&mut |_| {}).await.unwrap();
    assert!(main.last().matches("PRECIOUS").count() >= 300);
}

/// Where the service says that it is about the money, a shorter conversation is not even tried.
#[tokio::test]
async fn an_account_without_credit_sums_nothing_up() {
    let model = Does::new(|r, n| match n {
        0 => calls(&[("Read", json!({"file_path": last_of(r).rsplit("read ").next().unwrap()}))]),
        _ => Err(ModelError::new(ErrorKind::Credit, "402: the context window costs more tokens than you have, the maximum is too long")),
    });
    let mut s = set(model.clone(), |_| {}).await;
    let path = s.dir.path().join("a.txt");
    std::fs::write(&path, "PRECIOUS words on a line\n".repeat(300)).unwrap();
    let e = s.say(&format!("read {}", path.display())).await.unwrap_err();
    assert_eq!((e.kind, model.count()), (ErrorKind::Credit, 2));
    assert!(!s.events.lock().unwrap().iter().any(|e| matches!(e, Event::Compacted { .. })));
    assert!(format!("{:?}", s.agent.messages()).matches("PRECIOUS").count() >= 300);
}

#[tokio::test]
async fn an_earlier_summary_outlives_summaries_that_fail_and_a_restart() {
    let store = tempfile::tempdir().unwrap();
    let asked = AtomicU32::new(0);
    let filler = "filler text. ".repeat(60);
    let summary = format!("{filler}\nDECIDED: use sqlite, never postgres\n{filler}");
    let model = Does::new(move |r, _| match last_of(r) {
        t if t.starts_with("Sum up") => match asked.fetch_add(1, Ordering::SeqCst) {
            0 => says(&summary),
            _ => Err(ModelError::new(ErrorKind::Service, "busy")),
        },
        _ => says(&"long ".repeat(1_500)),
    });
    let mut s = set(model.clone(), |c| {
        c.options = Options { compact_at: Some(4_000), events: c.options.events.take(), ..no_retries() };
        c.store = Some(stores::open(store.path()));
    })
    .await;
    let holds_it = |sent: &str| {
        assert!(sent.contains("never postgres") && sent.contains("earlier summary"), "{sent}");
        assert_eq!(sent.matches("was summed up").count(), 1, "nothing is nested: {sent}");
    };
    for i in 0..9 {
        s.say(&format!("turn {i}")).await.unwrap();
        if model.last().contains("No summary could be made") {
            holds_it(&model.last());
        }
    }
    let notes = s.events.lock().unwrap().iter().filter(|e| **e == Event::Compacted { summary: false }).count();
    assert!(notes >= 2, "{notes}");
    holds_it(&model.last());

    let Set { agent, dir, .. } = s;
    drop(agent);
    let saved = stores::open(store.path());
    let mut c = Config::new(model.clone(), Settings::new(dir.path()).unwrap(), Arc::new(Script::default()));
    c.skills.clear();
    c.options = Options { compact_at: Some(4_000), ..no_retries() };
    c.resume = Some(saved.list(&Which::default()).unwrap()[0].id.clone());
    c.store = Some(saved);
    let mut agent = session::start(c).await.unwrap();
    for i in 9..13 {
        agent.say(&format!("turn {i}"), &mut |_| {}).await.unwrap();
        holds_it(&model.last());
    }
}

#[tokio::test]
async fn an_earlier_summary_that_is_carried_along_is_cut_for_a_small_model() {
    let asked = AtomicU32::new(0);
    let summary = format!("START of the summary\n{}", "filler text. ".repeat(3_000));
    let model = Does::new(move |r, _| match last_of(r) {
        t if t.starts_with("Sum up") => match asked.fetch_add(1, Ordering::SeqCst) {
            0 => says(&summary),
            _ => Err(ModelError::new(ErrorKind::Service, "busy")),
        },
        _ => says(&"long ".repeat(1_500)),
    });
    let mut s = set(model.clone(), |c| {
        c.options = Options { compact_at: Some(4_000), events: c.options.events.take(), ..no_retries() };
    })
    .await;
    for i in 0..7 {
        s.say(&format!("turn {i}")).await.unwrap();
    }
    let sent = model.last();
    assert!(sent.contains("No summary could be made") && sent.contains("START of the summary"), "{sent}");
    assert!(sent.len() < 25_000, "{}", sent.len());
}

/// Answers one request with these events, one after each `gap`, and then only says that it is still there.
async fn pings(parts: Vec<String>, gap: Duration) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let _ = s.read(&mut [0; 65536]).await;
        s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n").await.unwrap();
        for part in parts {
            tokio::time::sleep(gap).await;
            s.write_all(part.as_bytes()).await.unwrap();
        }
        // Until the other side goes away.
        while s.write_all(b": keep-alive\n\ndata: {\"choices\": []}\n\n").await.is_ok() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    url
}

async fn reply_of(url: String, stall: Duration) -> Result<Reply, ModelError> {
    reply_by(Api::ChatCompletions, url, stall).await
}

async fn reply_by(api: Api, url: String, stall: Duration) -> Result<Reply, ModelError> {
    let model = Http::new(api, &url, "m").stall(stall);
    let messages = [Message::User("hi".into())];
    let request = Request { system: "", tools: &[], messages: &messages, max_output: None };
    let reply = tokio::time::timeout(Duration::from_secs(20), model.reply(request, &mut |_: &str| {})).await;
    reply.expect("signs of life keep nothing waiting for ever")
}

#[tokio::test]
async fn signs_of_life_without_a_part_of_the_reply_do_not_keep_a_stalled_one_alive() {
    let url = pings(vec![chat(json!({"content": "The ans"}), None)], Duration::ZERO).await;
    let e = reply_of(url, Duration::from_millis(200)).await.unwrap_err();
    assert!(e.kind == ErrorKind::Connection && e.message.contains("stopped coming"), "{e}");
}

#[tokio::test]
async fn a_reply_that_goes_on_thinking_or_calling_is_not_stalled_and_one_that_is_complete_does_not_fail() {
    let think = chat(json!({"reasoning": "hm "}), None);
    let call = |args: &str| chat(json!({"tool_calls": [{"index": 0, "function": {"arguments": args}}]}), None);
    let start = chat(json!({"tool_calls": [{"index": 0, "id": "c", "function": {"name": "Write", "arguments": "{"}}]}), None);
    // Together they take much longer than the limit, and after the end nothing but pings comes.
    let mut parts = vec![think; 15];
    parts.push(start);
    parts.extend(vec![call(" "); 15]);
    parts.push(call("}") + &chat(json!({}), Some("tool_calls")));
    let url = pings(parts, Duration::from_millis(100)).await;
    let reply = reply_of(url, Duration::from_secs(1)).await.unwrap();
    assert_eq!((reply.calls.len(), reply.stop), (1, Stop::Tools));
}

/// Says part of an answer, and then finds the conversation too long: with a reply that is full, or with a rejection.
struct Overflows {
    rejects: bool,
    n: AtomicU32,
}

impl Model for Overflows {
    fn name(&self) -> &str {
        "overflows"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let reply = match self.n.fetch_add(1, Ordering::SeqCst) {
            0 => says(&"long ".repeat(1_000)),
            1 => {
                heard("The answer is");
                match self.rejects {
                    true => Err(ModelError::new(ErrorKind::Rejected, "context length exceeded")),
                    false => Ok(Reply { text: "The answer is".into(), stop: Stop::MaxTokens, full: true, ..Reply::default() }),
                }
            }
            _ if last_of(&r).starts_with("Sum up") => says("SUMMARY"),
            _ => {
                heard("The answer is 42");
                says("The answer is 42")
            }
        };
        Box::pin(async move { reply })
    }
}

#[tokio::test]
async fn text_that_was_heard_before_summing_up_is_declared_void() {
    for rejects in [false, true] {
        let heard = Arc::new(Mutex::new(String::new()));
        let shown = heard.clone();
        let mut s = set(Arc::new(Overflows { rejects, n: AtomicU32::new(0) }), |c| {
            c.options.events = Some(Listener::new(move |e: &Event| {
                if let Event::Restarted { wait, .. } = e {
                    assert_eq!(*wait, Duration::ZERO);
                    shown.lock().unwrap().clear();
                }
            }));
        })
        .await;
        s.say("one").await.unwrap();
        let to = heard.clone();
        let end = s.agent.say("two", &mut |t| to.lock().unwrap().push_str(t)).await.unwrap();
        assert_eq!(end, Ended::Answer("The answer is 42".into()));
        assert_eq!(*heard.lock().unwrap(), "The answer is 42", "rejects {rejects}");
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

/// A model that can't see pictures, as llama-server says it.
fn blind(r: &Request) -> Result<Reply, ModelError> {
    let pictures = r.messages.iter().any(|m| matches!(m, Message::Results(all) if all.iter().any(|r| !r.images.is_empty())));
    match r.messages.last() {
        _ if pictures => Err(ModelError::new(ErrorKind::Service, "500: image input is not supported - hint: provide the mmproj")),
        Some(Message::User(t)) if t.starts_with("read ") => calls(&[("Read", json!({ "file_path": &t[5..] }))]),
        _ => says("fine"),
    }
}

#[tokio::test]
async fn a_model_without_vision_goes_on_after_a_picture() {
    let model = Does::new(|r, _| blind(r));
    let mut s = set(model.clone(), |c| c.options = Options { events: c.options.events.take(), ..no_retries() }).await;
    let path = s.dir.path().join("dot.png");
    image::RgbImage::new(4, 4).save(&path).unwrap();
    assert_eq!(s.say(&format!("read {}", path.display())).await.unwrap(), Ended::Answer("fine".into()));
    assert!(model.last().contains("can't see pictures"), "{}", model.last());
    let before = model.sent.lock().unwrap().len();
    assert_eq!(s.say("what is 2+2?").await.unwrap(), Ended::Answer("fine".into()));
    // Once it is known, no request with a picture is tried again.
    assert_eq!(model.sent.lock().unwrap().len(), before + 1);
}

#[tokio::test]
async fn a_service_that_says_it_can_not_see_is_not_asked_the_same_again() {
    let error = "data: {\"error\":{\"code\":500,\"message\":\"image input is not supported\"}}\n\n";
    let url = server(vec![Act::Drop(error.into())]).await;
    let mut s = set(Arc::new(Http::new(Api::ChatCompletions, &url, "m")), |_| {}).await;
    assert_eq!(s.say("hello").await.unwrap_err().kind, ErrorKind::Rejected);
    assert!(s.restarts().is_empty());
}

#[tokio::test]
async fn a_summary_gets_whole_what_the_model_has_not_read() {
    let model = Does::new(|r, _| works(r, says("short")));
    let mut s = set(model.clone(), |c| c.options.compact_at = Some(10_000)).await;
    for (i, word) in ["otter", "heron"].into_iter().enumerate() {
        let filler = "filler words here\n".repeat(420);
        let path = s.dir.path().join(format!("file{i}.txt"));
        std::fs::write(&path, format!("{filler}the animal is the {word}\n{filler}")).unwrap();
        s.say(&format!("turn {i}, read {}", path.display())).await.unwrap();
    }
    // The second file made the conversation too long by far before the model had seen it.
    let sent = model.sent.lock().unwrap();
    let summed = sent.iter().find(|(_, m)| matches!(m.last(), Some(Message::User(t)) if t.starts_with("Sum up"))).unwrap();
    let all = format!("{:?}", summed.1);
    assert!(all.contains("the animal is the heron"), "cut from what was not read");
    assert!(!all.contains("the animal is the otter"), "what was read can be cut");
}

/// A file of about 18,000 bytes.
fn long_file(dir: &tempfile::TempDir) -> String {
    let path = dir.path().join("long.txt");
    std::fs::write(&path, "filler words here\n".repeat(840)).unwrap();
    path.display().to_string()
}

#[tokio::test]
async fn a_rejected_request_marks_what_was_cut_unread() {
    let model = Arc::new(Fake::default());
    let mut s = set(model.clone(), |c| c.options = Options { events: c.options.events.take(), ..no_retries() }).await;
    let read = calls(&[("Read", json!({ "file_path": long_file(&s.dir) }))]);
    let no = Err(ModelError::new(ErrorKind::Rejected, "maximum context length exceeded"));
    model.replies.lock().unwrap().extend([read, no, says("short"), says("done")]);
    s.say("read it").await.unwrap();
    let asked = format!("{:?}", model.sent.lock().unwrap()[2]);
    assert!(asked.contains("cut before the agent read it"), "{asked}");
}

#[tokio::test]
async fn unread_results_leave_room_for_what_came_before_them() {
    let model = Arc::new(Fake::default());
    let mut s = set(model.clone(), |c| c.options.compact_at = Some(10_000)).await;
    let read = calls(&[("Read", json!({ "file_path": long_file(&s.dir) }))]);
    let much = says(&"a long answer ".repeat(1_700));
    model.replies.lock().unwrap().extend([much, read, says("short"), says("done")]);
    s.say("talk").await.unwrap();
    s.say("read it").await.unwrap();
    let asked = format!("{:?}", model.sent.lock().unwrap()[2]);
    assert!(asked.contains("Sum up") && asked.len() < 30_000, "{}", asked.len());
}

#[tokio::test]
async fn a_reply_is_not_stalled_while_the_model_reasons_out_of_sight() {
    let event = |v: Value| format!("data: {v}\n\n");
    let text = json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "First."}]});
    let begun = event(json!({"type": "response.output_text.delta", "delta": "First."}))
        + &event(json!({"type": "response.output_item.done", "item": text}));
    let thinks = event(json!({"type": "response.output_item.added", "item": {"type": "reasoning", "summary": []}}));
    let thought = event(json!({"type": "response.output_item.done", "item": {"type": "reasoning", "summary": []}}));
    let end = event(json!({"type": "response.completed", "response": {"status": "completed"}}));
    // For much longer than the limit, only signs of life come.
    let mut parts = vec![begun.clone() + &thinks];
    parts.extend(vec![": keep-alive\n\n".to_string(); 15]);
    parts.push(thought.clone() + &end);
    let url = pings(parts, Duration::from_millis(100)).await;
    assert_eq!(reply_by(Api::Responses, url, Duration::from_millis(700)).await.unwrap().text, "First.");
    // Once that is over, they count for nothing again.
    let url = pings(vec![begun + &thinks + &thought], Duration::ZERO).await;
    let e = reply_by(Api::Responses, url, Duration::from_millis(200)).await.unwrap_err();
    assert!(e.message.contains("stopped coming"), "{e}");
}

#[tokio::test]
async fn a_summary_that_the_user_asks_for_keeps_what_they_name_and_changes_nothing_if_it_fails() {
    let works = Arc::new(AtomicU32::new(0));
    let on = works.clone();
    let model = Does::new(move |r, _| match last_of(r).starts_with("Sum up") {
        true if on.load(Ordering::Relaxed) == 0 => Err(ModelError::new(ErrorKind::Auth, "no")),
        true => says("GIST"),
        false => says("Hello."),
    });
    let mut s = set(model.clone(), |c| c.options.retries = Retries::none()).await;
    assert_eq!(s.agent.compact("").await, Compacting::Nothing);
    s.say("hi there").await.unwrap();
    // However often it fails, nothing is cut.
    for _ in 0..3 {
        assert_eq!(s.agent.compact("").await, Compacting::Failed);
    }
    assert!(s.agent.messages().len() == 2 && s.events.lock().unwrap().is_empty() && !s.agent.is_summed_up());
    works.store(1, Ordering::Relaxed);
    assert_eq!(s.agent.compact("the names").await, Compacting::Done);
    assert!(model.last().contains("keep this above all: the names"));
    assert!(s.agent.is_summed_up() && *s.events.lock().unwrap() == [Event::Compacted { summary: true }]);
    // Nothing came after the summary.
    assert_eq!(s.agent.compact("").await, Compacting::Nothing);
    s.say("go on").await.unwrap();
    assert!(model.last().contains("GIST") && model.last().contains("hi there"));
}

/// Answers, but never sums up.
struct NeverSums;

impl Model for NeverSums {
    fn name(&self) -> &str {
        "never"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let sums = last_of(&r).starts_with("Sum up");
        Box::pin(async move { if sums { std::future::pending().await } else { says("Hello.") } })
    }
}

#[tokio::test]
async fn a_summary_that_the_user_asked_for_can_be_stopped() {
    let mut s = set(Arc::new(NeverSums), |_| {}).await;
    s.say("hi there").await.unwrap();
    let steer = s.agent.steer();
    let stop = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        steer.stop();
    };
    let (how, ()) = futures::join!(s.agent.compact(""), stop);
    assert!(how == Compacting::Stopped && s.agent.messages().len() == 2);
    assert_eq!(s.say("more").await.unwrap(), Ended::Answer("Hello.".into()));
}

/// Issue 175: a server that is only full says so once, so the block has to fit at the first try.
#[tokio::test]
async fn a_full_model_gets_a_block_for_its_size() {
    for sums_up in [true, false] {
        let model = Does::new(move |r, _| {
            let size = |m: &Message| if let Message::User(t) | Message::Note(t) = m { t.len() } else { format!("{m:?}").len() };
            let all: usize = r.messages.iter().map(size).sum();
            let usage = Usage { input: (all / 3) as u64, output: 100, ..Usage::default() };
            if last_of(r).starts_with("Sum up") {
                let none = || Err(ModelError::new(ErrorKind::Service, "no"));
                return if sums_up { says(&"summary ".repeat(1_500)) } else { none() };
            }
            Ok(match all > 24_000 {
                true => Reply { text: "The answer is".into(), stop: Stop::MaxTokens, full: true, usage, ..Reply::default() },
                false => Reply { text: format!("ANSWER {}", "word ".repeat(300)), usage, ..Reply::default() },
            })
        });
        let mut s = set(model.clone(), |c| c.options.retries = no_retries().retries).await;
        for i in 0..40 {
            let end = s.say(&format!("turn {i} {}", "asks a lot ".repeat(100))).await;
            assert!(matches!(&end, Ok(Ended::Answer(_))), "{sums_up} {i}: {end:?}");
        }
    }
}
