//! Ollama through its own interface, the line in which requests wait for it, and the header that OpenCode's gateway wants. All
//! against stand-in servers on this computer: they answer as Ollama's documents and source say, but they are not Ollama.
use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Compacting, Ended};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::http::{Api, Http, Sizes};
use misan_harness::model::ollama::Ollama;
use misan_harness::model::*;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::Store;
use misan_harness::tools::{Image, Spec};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

/// One request: its first line, the rest of its head in lower case, and its body.
#[derive(Clone, Debug)]
struct Got {
    line: String,
    head: String,
    body: Value,
}

impl Got {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(": "))
    }
}

/// What the stand-in says to a request: a status, and a text that goes out as it is.
type Says = dyn Fn(&Got) -> (u16, String) + Send + Sync;

#[derive(Clone)]
struct Server {
    url: String,
    got: Arc<Mutex<Vec<Got>>>,
    /// Each chat takes one of these before it is answered, if there is this limit.
    may: Option<Arc<Semaphore>>,
}

impl Server {
    async fn new(may: Option<Arc<Semaphore>>, says: impl Fn(&Got) -> (u16, String) + Send + Sync + 'static) -> Server {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s = Server { url: format!("http://{}", l.local_addr().unwrap()), got: Arc::default(), may };
        let (mine, says) = (s.clone(), Arc::new(says) as Arc<Says>);
        tokio::spawn(async move {
            while let Ok((stream, _)) = l.accept().await {
                tokio::spawn(mine.clone().answer(stream, says.clone()));
            }
        });
        s
    }

    async fn answer(self, mut s: TcpStream, says: Arc<Says>) {
        let (mut buf, mut part) = (vec![], [0; 4096]);
        let got = loop {
            let Ok(n @ 1..) = s.read(&mut part).await else { return };
            buf.extend_from_slice(&part[..n]);
            let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
            let text = String::from_utf8_lossy(&buf[..at]).into_owned();
            let (line, head) = text.split_once("\r\n").unwrap();
            let head = head.to_lowercase();
            let long = head.lines().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok()).unwrap_or(0);
            if buf.len() >= at + 4 + long {
                let body = serde_json::from_slice(&buf[at + 4..]).unwrap_or(Value::Null);
                break Got { line: line.into(), head, body };
            }
        };
        self.got.lock().unwrap().push(got.clone());
        if let Some(may) = self.may.filter(|_| got.line.contains("/chat")) {
            may.acquire().await.unwrap().forget();
        }
        let (status, text) = says(&got);
        let head = format!("HTTP/1.1 {status} X\r\ncontent-type: application/x-ndjson\r\nconnection: close\r\n\r\n");
        let _ = s.write_all(head.as_bytes()).await;
        for piece in text.as_bytes().chunks(700) {
            let _ = s.write_all(piece).await;
            let _ = s.flush().await;
        }
    }

    fn all(&self) -> Vec<Got> {
        self.got.lock().unwrap().clone()
    }

    /// What the requests for a reply asked last, in the order in which they came.
    fn asked(&self) -> Vec<String> {
        let last = |g: &Got| g.body["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
        self.all().iter().filter(|g| g.line.contains("/chat")).map(last).collect()
    }

    async fn has(&self, n: usize) {
        until(|| self.all().len() >= n).await;
    }
}

async fn until(is: impl Fn() -> bool) {
    for _ in 0..2_000 {
        if is() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("it never came to that");
}

fn lines(all: &[Value]) -> String {
    all.iter().map(|v| format!("{v}\n")).collect()
}

fn part(message: Value) -> Value {
    json!({"model": "m", "created_at": "2026-12-29T08:52:19.385406455Z", "message": message, "done": false})
}

fn end(reason: &str, wrote: u64) -> Value {
    json!({"model": "m", "message": {"role": "assistant", "content": ""}, "done_reason": reason, "done": true,
        "total_duration": 9_000_000_000u64, "load_duration": 1_334_875, "prompt_eval_count": 1_000, "prompt_eval_cached_count": 900,
        "prompt_eval_duration": 200_000_000, "eval_count": wrote, "eval_duration": 500_000_000})
}

fn text(t: &str) -> String {
    lines(&[part(json!({"role": "assistant", "content": t})), end("stop", 25)])
}

async fn says(t: &'static str) -> Server {
    Server::new(None, move |_| (200, text(t))).await
}

fn user(t: &str) -> Vec<Message> {
    vec![Message::User(t.into())]
}

fn read() -> Spec {
    Spec::new("Read", "Reads.", json!({"type": "object", "properties": {"file_path": {"type": "string"}}}))
}

async fn ask(m: &dyn Model, messages: &[Message], max_output: Option<u32>) -> (Result<Reply, ModelError>, String) {
    let mut heard = String::new();
    let r = Request { system: "Be brief.", tools: &[read()], messages, max_output };
    let reply = m.reply(r, &mut |t: &str| heard.push_str(t)).await;
    (reply, heard)
}

struct No;

impl Approver for No {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}

async fn session(model: Arc<dyn Model>, project: &Path, change: impl FnOnce(&mut Config)) -> Agent {
    let mut c = Config::new(model, Settings::new(project).unwrap(), Arc::new(No));
    c.skills = vec![];
    change(&mut c);
    session::start(c).await.unwrap()
}

/// Criterion 2.7, the first half: also in a session, for its helpers, and after a restart.
#[tokio::test]
async fn every_request_has_the_context_size_the_longest_reply_and_the_keep_alive() {
    let s = says("Hi.").await;
    let m = Ollama::new(&s.url, "m").context(24_576).longest(3_000).keep_loaded(Some(Duration::from_secs(1_200)));
    assert_eq!(m.window(), Some(24_576));
    ask(&m, &user("a"), None).await.0.unwrap();
    ask(&m, &user("b"), Some(500)).await.0.unwrap();
    ask(&m, &user("c"), Some(9_000)).await.0.unwrap();
    let folders = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let mut agent = session(Arc::new(m), folders[0].path(), |c| c.store = Some(Store::in_database(folders[1].path(), misan_database::testing::place(folders[1].path())).unwrap())).await;
    assert_eq!(agent.say("d", &mut |_| {}).await.unwrap(), Ended::Answer("Hi.".into()));
    let id = agent.address().session().to_string();
    drop(agent);
    // Nobody chose anything: the harness does, and says it each time too.
    let plain = Arc::new(Ollama::new(&s.url, "m"));
    let mut agent = session(plain.clone(), folders[0].path(), |c| {
        c.store = Some(Store::in_database(folders[1].path(), misan_database::testing::place(folders[1].path())).unwrap());
        c.resume = Some(id);
    }).await;
    agent.say("e", &mut |_| {}).await.unwrap();

    let set = |g: &Got| (g.body["options"]["num_ctx"].as_u64().unwrap(), g.body["options"]["num_predict"].as_u64().unwrap(), g.body["keep_alive"].clone());
    let all = s.all();
    assert!(all.iter().all(|g| g.line.starts_with("POST /api/chat ")), "{all:?}");
    let usual = (24_576, 3_000, json!(1_200));
    let own = (plain.window().unwrap(), 16_384, json!(1_800));
    assert_eq!(all.iter().map(set).collect::<Vec<_>>(), [usual.clone(), (24_576, 500, json!(1_200)), usual.clone(), usual, own]);
    // Else Ollama leaves out the start of a conversation that is too long, and tells nobody.
    assert!(all.iter().all(|g| g.body["truncate"] == false && g.body["shift"] == false && g.body["stream"] == true));
    // How long it stays: for good, not at all, and never less than was asked.
    for (keep, sent) in [(None, json!(-1)), (Some(Duration::MAX), json!(-1)), (Some(Duration::ZERO), json!(0)), (Some(Duration::from_millis(300)), json!(1))] {
        ask(&Ollama::new(&s.url, "m").keep_loaded(keep), &user("x"), None).await.0.unwrap();
        assert_eq!(s.all().last().unwrap().body["keep_alive"], sent);
    }
}

/// Criterion 2.7, the second half.
#[tokio::test]
async fn an_urgent_request_that_comes_third_is_served_second() {
    let may = Arc::new(Semaphore::new(0));
    let s = Server::new(Some(may.clone()), |_| (200, text("ok"))).await;
    let send = |what: &'static str, urgent, m: Ollama| {
        let asker = Asker { urgent, ..Asker::default() };
        tokio::spawn(asker.asks(async move { ask(&m, &user(what), None).await.0.unwrap() }))
    };
    // Each with a connection of its own, by another name of the same server, and even for another model.
    let other_name = s.url.replace("127.0.0.1", "localhost") + "/";
    let first = send("first", false, Ollama::new(&s.url, "m"));
    s.has(1).await;
    let second = send("second", false, Ollama::new(&other_name, "other"));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let third = send("third", true, Ollama::new(&s.url, "m"));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(s.asked(), ["first"], "one at a time");
    may.add_permits(1);
    s.has(2).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(s.asked(), ["first", "third"]);
    may.add_permits(2);
    for one in [first, second, third] {
        one.await.unwrap();
    }
    assert_eq!(s.asked(), ["first", "third", "second"]);
}

/// The same with real sessions: one that nobody waits for, as at night, and one with the user.
#[tokio::test]
async fn the_users_own_turn_goes_before_work_that_nobody_waits_for() {
    let may = Arc::new(Semaphore::new(0));
    let s = Server::new(Some(may.clone()), |_| (200, text("ok"))).await;
    let folder = tempfile::tempdir().unwrap();
    let mut alone = vec![];
    for n in 0..2 {
        let agent = session(Arc::new(Ollama::new(&s.url, "m")), folder.path(), |c| c.layered = false).await;
        let mut agent = agent.hears_first(format!("round {n}"));
        alone.push(tokio::spawn(async move { agent.go_on(&mut |_| {}).await.unwrap() }));
        if n == 0 {
            s.has(1).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut agent = session(Arc::new(Ollama::new(&s.url, "m")), folder.path(), |c| c.layered = false).await;
    let turn = tokio::spawn(async move { agent.say("hello", &mut |_| {}).await.unwrap() });
    tokio::time::sleep(Duration::from_millis(50)).await;
    may.add_permits(3);
    turn.await.unwrap();
    for one in alone {
        one.await.unwrap();
    }
    let asked = s.asked();
    let places: Vec<_> = ["round 0", "hello", "round 1"].iter().map(|w| asked.iter().position(|a| a.contains(w)).unwrap()).collect();
    assert_eq!(places, [0, 1, 2], "{asked:?}");
}

/// A busy Ollama that answers one chat after the other, each only once the next requests had time to come.
struct Busy {
    s: Server,
    may: Arc<Semaphore>,
    folder: tempfile::TempDir,
}

type Turn = tokio::task::JoinHandle<Agent>;

impl Busy {
    async fn new(says: impl Fn(&Got) -> (u16, String) + Send + Sync + 'static) -> Busy {
        let may = Arc::new(Semaphore::new(0));
        Busy { s: Server::new(Some(may.clone()), says).await, may, folder: tempfile::tempdir().unwrap() }
    }

    async fn session(&self) -> Agent {
        session(Arc::new(Ollama::new(&self.s.url, "m")), self.folder.path(), |c| {
            c.layered = false;
            c.settings = Settings::new(self.folder.path()).unwrap().allow("WebFetch").unwrap();
            c.options.retries = misan_harness::retry::Retries::none();
        }).await
    }

    /// Sessions that nobody waits for, the first of which is being served.
    async fn nights(&self, n: usize) -> Vec<Turn> {
        let mut all = vec![];
        for n in 0..n {
            all.push(self.goes_on(self.session().await.hears_first(format!("night {n}"))).await);
            self.s.has(1).await;
        }
        all
    }

    async fn goes_on(&self, mut agent: Agent) -> Turn {
        let turn = tokio::spawn(async move {
            let _ = agent.go_on(&mut |_| {}).await;
            agent
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        turn
    }

    async fn says(&self, mut agent: Agent, text: &'static str) -> Turn {
        let turn = tokio::spawn(async move {
            let _ = agent.say(text, &mut |_| {}).await;
            agent
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        turn
    }

    /// Lets this many more through, and says which came to the server in all.
    async fn serves(&self, n: usize) -> Vec<String> {
        for _ in 0..n {
            let before = self.s.asked().len();
            self.may.add_permits(1);
            // The last one is followed by none.
            for _ in 0..40 {
                tokio::time::sleep(Duration::from_millis(5)).await;
                if self.s.asked().len() > before {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.s.asked()
    }
}

/// Where the first request stands that asked something with these words.
fn place(asked: &[String], words: &str) -> usize {
    asked.iter().position(|a| a.contains(words)).unwrap_or_else(|| panic!("{words} is missing: {asked:?}"))
}

fn calls(name: &str, input: Value) -> String {
    lines(&[part(json!({"content": "", "tool_calls": [{"function": {"name": name, "arguments": input}}]})), end("stop", 25)])
}

/// The user waits for them as for the turn itself. Between two requests of a turn, the server takes one that waits.
#[tokio::test]
async fn what_a_turn_waits_for_is_as_urgent_as_the_turn() {
    let page = Server::new(None, |_| (200, "words of the page".into())).await;
    let url = page.url.clone();
    let b = Busy::new(move |g| {
        let asked = g.body["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
        let has = |w: &str| asked.contains(w);
        (200, if has("start one") {
            calls("Agent", json!({"description": "a part", "prompt": "sub work"}))
        } else if has("start hidden") {
            calls("Agent", json!({"description": "a part", "prompt": "hidden work", "run_in_background": true}))
        } else if has("read it") {
            calls("WebFetch", json!({"url": url, "prompt": "What is it?"}))
        } else {
            text("ok")
        })
    }).await;
    // One that it waits for, and a page.
    for (task, own) in [("start one", "sub work"), ("read it", "What is it?")] {
        let before = b.s.asked().len();
        let nights = b.nights(4).await;
        let turn = b.says(b.session().await, task).await;
        let asked = b.serves(7).await.split_off(before);
        assert!(place(&asked, task) == 1 && place(&asked, own) < place(&asked, "night 2"), "{asked:?}");
        for one in nights.into_iter().chain([turn]) {
            one.await.unwrap();
        }
    }
    // One in the background is nobody's hurry, though the user's turn started it.
    let before = b.s.asked().len();
    let nights = b.nights(5).await;
    let turn = b.says(b.session().await, "start hidden").await;
    let asked = b.serves(8).await.split_off(before);
    assert!(place(&asked, "works in the background") < place(&asked, "night 2"), "{asked:?}");
    assert!(place(&asked, "hidden work") > place(&asked, "night 4"), "{asked:?}");
    for one in nights.into_iter().chain([turn]) {
        one.await.unwrap();
    }
    // A sub-agent of a turn that nobody waits for is in no hurry either.
    let before = b.s.asked().len();
    let nights = b.nights(4).await;
    let alone = b.goes_on(b.session().await.hears_first("start one".into())).await;
    let asked = b.serves(5).await.split_off(before);
    let user = b.says(b.session().await, "the user waits").await;
    let all = b.serves(3).await.split_off(before);
    assert!(place(&asked, "sub work") > place(&asked, "night 3"), "{asked:?}");
    assert!(place(&all, "the user waits") < place(&all, "Report of agent"), "{all:?}");
    for one in nights.into_iter().chain([alone, user]) {
        one.await.unwrap();
    }
}

/// What the user said in earlier turns makes no later one urgent.
#[tokio::test]
async fn only_a_turn_of_the_user_is_urgent_and_not_all_that_come_after_one() {
    let b = Busy::new(|g| {
        let asked = g.body["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
        if asked.contains("fails") { (400, "{\"error\":\"no\"}".into()) } else { (200, text("ok")) }
    }).await;
    let turn = b.says(b.session().await, "hi").await;
    b.serves(1).await;
    let spoken = turn.await.unwrap();

    let before = b.s.asked().len();
    let nights = b.nights(2).await;
    let task = b.goes_on(spoken.hears_first("scheduled work".into())).await;
    let user = b.says(b.session().await, "the user waits").await;
    let asked = b.serves(4).await.split_off(before);
    let order = ["night 0", "the user waits", "night 1", "scheduled work"];
    assert_eq!(order.map(|w| place(&asked, w)), [0, 1, 2, 3], "{asked:?}");
    for one in nights.into_iter().chain([user]) {
        one.await.unwrap();
    }

    // A message that comes while such a turn runs makes it the user's.
    let before = b.s.asked().len();
    let agent = task.await.unwrap();
    let steer = agent.steer();
    let task = b.goes_on(agent.hears_first("more work".into())).await;
    let nights = {
        let mut all = vec![];
        for n in 0..3 {
            all.push(b.goes_on(b.session().await.hears_first(format!("night {n}"))).await);
        }
        all
    };
    steer.say(misan_harness::steer::When::Now, "do this too");
    let asked = b.serves(5).await.split_off(before);
    assert!(place(&asked, "do this too") <= 2, "{asked:?}");
    for one in nights {
        one.await.unwrap();
    }

    // The user's turn that broke off is still theirs when it goes on, and the summary that they ask for too.
    let before = b.s.asked().len();
    let turn = b.says(task.await.unwrap(), "it fails").await;
    b.serves(1).await;
    let broken = turn.await.unwrap();
    let nights = b.nights(3).await;
    let again = b.goes_on(broken).await;
    let asked = b.serves(4).await.split_off(before + 1);
    assert_eq!(place(&asked, "it fails"), 1, "{asked:?}");
    for one in nights {
        one.await.unwrap();
    }
    let mut agent = again.await.unwrap();
    agent.take_back();
    // With the message gone, nobody waits any more.
    let before = b.s.asked().len();
    let nights = b.nights(2).await;
    let task = b.goes_on(agent.hears_first("later work".into())).await;
    let user = b.says(b.session().await, "the user waits").await;
    let asked = b.serves(4).await.split_off(before);
    assert!(place(&asked, "the user waits") == 1 && place(&asked, "later work") == 3, "{asked:?}");
    for one in nights.into_iter().chain([user]) {
        one.await.unwrap();
    }
    let mut agent = task.await.unwrap();
    let before = b.s.asked().len();
    let nights = b.nights(3).await;
    let short = tokio::spawn(async move { agent.compact("").await });
    tokio::time::sleep(Duration::from_millis(60)).await;
    let asked = b.serves(4).await.split_off(before);
    assert_eq!(short.await.unwrap(), Compacting::Done);
    assert!(!asked[1].contains("night"), "{asked:?}");
    for one in nights {
        one.await.unwrap();
    }
}

/// A turn that is stopped while it waits or while it is served must not hold up the others.
#[tokio::test]
async fn a_dropped_request_leaves_the_line() {
    let may = Arc::new(Semaphore::new(0));
    let s = Server::new(Some(may.clone()), |_| (200, text("ok"))).await;
    let send = |what: &'static str, parallel| {
        let m = Ollama::new(&s.url, "m").parallel(parallel);
        tokio::spawn(async move { ask(&m, &user(what), None).await.0.unwrap() })
    };
    let served = send("served", 1);
    s.has(1).await;
    let waits = send("waits", 1);
    tokio::time::sleep(Duration::from_millis(30)).await;
    let last = send("last", 1);
    tokio::time::sleep(Duration::from_millis(30)).await;
    waits.abort();
    assert!(waits.await.unwrap_err().is_cancelled());
    assert_eq!(s.asked(), ["served"], "one that left the line does not let the next one in");
    served.abort();
    s.has(2).await;
    assert_eq!(s.asked(), ["served", "last"]);
    // A server that was set up for several gets several.
    let more = [send("two", 3), send("three", 3)];
    s.has(4).await;
    may.add_permits(9);
    last.await.unwrap();
    for one in more {
        one.await.unwrap();
    }
}

/// Criterion 2.13.
#[tokio::test]
async fn opencodes_gateway_gets_one_id_for_each_session_and_no_other_service_gets_any() {
    const ID: &str = "x-opencode-session";
    // As the gateway does, it turns down what has no ID.
    let gateway = Server::new(None, |g| {
        let end = json!({"choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": "stop"}]});
        if g.header(ID).is_none() { (400, "{\"error\":\"MissingSessionID\"}".into()) } else { (200, format!("data: {end}\n\ndata: [DONE]\n\n")) }
    }).await;
    let other = Server::new(None, |_| (200, format!("data: {}\n\n", json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]})))).await;
    let ollama = says("ok").await;
    // One connection for all sessions, as programs have it, and another model for summaries in between.
    let model = |s: &Server| Http::new(Api::ChatCompletions, &format!("{}/v1", s.url), "m");
    let shared: Arc<dyn Model> = Arc::new(model(&gateway).session_header(ID));
    let folders = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let (mut ids, mut saved) = (vec![], vec![]);
    let mut resume = None;
    for (n, go_on) in [(0, false), (1, true), (2, false), (3, false)] {
        let before = gateway.all().len();
        let mut agent = session(shared.clone(), folders[0].path(), |c| {
            c.store = (n < 3).then(|| Store::in_database(folders[1].path(), misan_database::testing::place(folders[1].path())).unwrap());
            c.resume = resume.take().filter(|_| go_on);
        }).await;
        agent.say("one", &mut |_| {}).await.unwrap();
        agent.set_model(Arc::new(model(&gateway).session_header(ID)));
        agent.say("two", &mut |_| {}).await.unwrap();
        assert_eq!(agent.compact("").await, Compacting::Done, "a summary is a request too");
        let id = agent.address().session().to_string();
        let own: Vec<String> = gateway.all()[before..].iter().map(|g| g.header(ID).unwrap().into()).collect();
        assert!(own.len() >= 3 && own.iter().all(|i| *i == own[0]), "{own:?}");
        assert!(!id.contains(&own[0]) && !own[0].contains(&id) && own[0].len() >= 16, "the gateway does not learn the id on this computer");
        ids.push(own[0].clone());
        saved.push(id.clone());
        resume = Some(id);
    }
    assert_eq!(ids[0], ids[1], "a saved session that goes on is the same one");
    assert_eq!(ids.iter().collect::<std::collections::BTreeSet<_>>().len(), 3, "{ids:?}");

    // One that goes over an earlier session, as those that learn from it do, is no part of that.
    let agent = session(shared, folders[0].path(), |c| {
        c.store = Some(Store::in_database(folders[1].path(), misan_database::testing::place(folders[1].path())).unwrap());
        c.over = saved.first().cloned();
    }).await;
    agent.hears_first("What was there to learn?".into()).go_on(&mut |_| {}).await.unwrap();
    let last = gateway.all().last().unwrap().header(ID).unwrap().to_string();
    assert!(!ids.contains(&last) && last.starts_with("ses_"), "{last}");

    for m in [Arc::new(model(&other)) as Arc<dyn Model>, Arc::new(Ollama::new(&ollama.url, "m"))] {
        session(m, folders[0].path(), |_| {}).await.say("one", &mut |_| {}).await.unwrap();
    }
    for g in other.all().iter().chain(&ollama.all()) {
        assert!(!g.head.contains("opencode") && !g.head.contains("session"), "{}", g.head);
    }
    assert!(!other.all().is_empty() && !ollama.all().is_empty());
}

#[tokio::test]
async fn text_thoughts_calls_and_measurements_are_read() {
    let call = |id: Value, name: &str, args: Value| json!({"id": id, "function": {"index": 0, "name": name, "arguments": args}});
    let s = Server::new(None, move |_| (200, lines(&[
        part(json!({"role": "assistant", "content": "", "thinking": "Hm, "})),
        part(json!({"role": "assistant", "content": "", "thinking": "a file."})),
        part(json!({"role": "assistant", "content": "Lét "})),
        part(json!({"role": "assistant", "content": "me"})),
        part(json!({"role": "assistant", "content": "", "tool_calls": [call(json!("call_1"), "Read", json!({"file_path": "a"}))]})),
        part(json!({"role": "assistant", "content": "", "tool_calls": [call(Value::Null, "Read", json!("{oops")), call(Value::Null, "Read", Value::Null)]})),
        end("stop", 25),
    ]))).await;
    let m = Ollama::new(&s.url, "m").key("sk-1").effort("minimal").option("temperature", json!(0));
    let (r, heard) = ask(&m, &user("hi"), None).await;
    let first = r.unwrap();
    assert_eq!((heard.as_str(), first.text.as_str(), &first.stop), ("Lét me", "Lét me", &Stop::Tools));
    assert_eq!(first.calls[0], ToolCall { id: "call_1".into(), name: "Read".into(), input: json!({"file_path": "a"}) });
    assert_eq!((&first.calls[1].input, &first.calls[2].input), (&json!("{oops"), &json!({})));
    assert!(!first.calls[1].id.is_empty() && first.calls[1].id != first.calls[2].id);
    assert_eq!(first.usage, Usage { input: 1_000, cached: Some(900), output: 25 });
    let speed = first.speed.unwrap();
    assert_eq!((speed.reads(), speed.writes()), (Some(500.0), Some(50.0)));
    assert!(first.first.is_some() && !first.full);

    // All of it goes back, as Ollama has it.
    let result = |id: &str, text: &str, images| ToolResult { id: id.into(), text: text.into(), error: false, images, loaded: vec![] };
    let png = Image { media: "image/png".into(), data: "AAAA".into() };
    let ids: Vec<_> = first.calls.iter().map(|c| c.id.clone()).collect();
    let failed = ToolResult { error: true, ..result(&ids[1], "no", vec![]) };
    let talk = [Message::User("hi".into()), Message::Assistant(first.clone()), Message::Results(vec![result(&ids[0], "words", vec![png]), failed]), Message::User("go on".into())];
    ask(&m, &talk, None).await.0.unwrap();
    let g = s.all().remove(1);
    assert_eq!(g.header("authorization"), Some("bearer sk-1"));
    assert_eq!((&g.body["think"], &g.body["options"]["temperature"]), (&json!("low"), &json!(0)));
    assert_eq!(g.body["tools"][0]["function"]["name"], "Read");
    let sent = g.body["messages"].as_array().unwrap();
    assert_eq!(sent[0], json!({"role": "system", "content": "Be brief."}));
    assert_eq!((&sent[2]["thinking"], &sent[2]["content"]), (&json!("Hm, a file."), &json!("Lét me")));
    assert_eq!(sent[2]["tool_calls"][0], json!({"id": "call_1", "function": {"index": 0, "name": "Read", "arguments": {"file_path": "a"}}}));
    assert_eq!(sent[2]["tool_calls"][1]["function"]["arguments"], json!({}), "it only takes an object");
    assert_eq!(sent[3], json!({"role": "tool", "content": "words", "tool_name": "Read", "tool_call_id": "call_1"}));
    assert_eq!(sent[4]["content"], "Error: no");
    // The picture and what the user said are one message, since some models only take turns.
    assert_eq!((sent.len(), &sent[5]["role"], &sent[5]["images"]), (6, &json!("user"), &json!(["AAAA"])));
    assert!(sent[5]["content"].as_str().unwrap().ends_with("go on"));

    // Another model gets the text and the calls, but not the thoughts.
    ask(&Ollama::new(&s.url, "other"), &talk, None).await.0.unwrap();
    assert!(s.all()[2].body["messages"][1].get("thinking").is_none());
}

#[tokio::test]
async fn what_goes_wrong_is_said_and_only_what_may_pass_is_asked_again() {
    let good = part(json!({"role": "assistant", "content": "half"}));
    let cases = [
        (404, "{\"error\":\"model 'm' not found\"}".to_string(), ErrorKind::Rejected, "not found"),
        (400, "{\"error\":\"the prompt is longer than the context length currently available to the model\"}".into(), ErrorKind::Rejected, "context length"),
        (401, "{\"error\":\"bad key sk-secret-1\"}".into(), ErrorKind::Auth, "[key]"),
        (503, "{\"error\":\"server busy, please try again. maximum pending requests exceeded\"}".into(), ErrorKind::Service, "busy"),
        (200, lines(&[good.clone(), json!({"error": "an error was encountered while running the model, sk-secret-1"})]), ErrorKind::Service, "[key]"),
        (200, lines(&[json!({"error": "this model is missing data required for image input"})]), ErrorKind::Rejected, "image input"),
        // It ends without `done`, in the middle of a line, or right away.
        (200, lines(std::slice::from_ref(&good)), ErrorKind::Connection, "before it was complete"),
        (200, good.to_string()[..30].to_string(), ErrorKind::Connection, "before it was complete"),
        (200, String::new(), ErrorKind::Connection, "before it was complete"),
        (200, "<html>\nA proxy says hello.\n</html>\n".into(), ErrorKind::Service, "not JSON"),
    ];
    for (status, body, kind, words) in cases {
        let say = body.clone();
        let s = Server::new(None, move |_| (status, say.clone())).await;
        let e = ask(&Ollama::new(&s.url, "m").key("sk-secret-1"), &user("a"), None).await.0.unwrap_err();
        assert!(e.kind == kind && e.message.contains(words) && !e.message.contains("sk-secret"), "{body}: {e}");
    }
    let gone = Ollama::new("http://user:hunter2@127.0.0.1:1", "m");
    let e = ask(&gone, &user("a"), None).await.0.unwrap_err();
    assert!(e.kind == ErrorKind::Connection && e.message.contains("127.0.0.1:1") && !e.message.contains("hunter2"), "{e}");
    // Odd fields are no reason to fail.
    let odd = lines(&[json!({"message": null, "done": false}), json!({"message": {"content": 5, "tool_calls": "x"}}), json!([1]), json!({"done": true, "eval_count": -4})]);
    let s = Server::new(None, move |_| (200, odd.clone())).await;
    let r = ask(&Ollama::new(&s.url, "m"), &user("a"), None).await.0.unwrap();
    assert_eq!((r.text.as_str(), r.stop, r.calls.len(), r.usage), ("", Stop::Done, 0, Usage::default()));
}

#[tokio::test]
async fn a_long_reply_arrives_whole_and_a_silent_one_ends() {
    let word = "wörd ".repeat(20_000);
    let parts: Vec<_> = (0..40).map(|_| part(json!({"role": "assistant", "content": word}))).chain([end("stop", 9)]).collect();
    let long = lines(&parts);
    let s = Server::new(None, move |_| (200, long.clone())).await;
    let (r, heard) = ask(&Ollama::new(&s.url, "m"), &user("a"), None).await;
    assert!(r.unwrap().text == heard && heard.len() == 40 * word.len());

    // Begun, and then nothing but the open line.
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        let mut open = vec![];
        while let Ok((mut s, _)) = l.accept().await {
            let _ = s.read(&mut [0; 65_536]).await;
            let begun = format!("HTTP/1.1 200 OK\r\n\r\n{}\n", part(json!({"content": "half"})));
            let _ = s.write_all(begun.as_bytes()).await;
            open.push(s);
        }
    });
    let m = Ollama::new(&url, "m").stall(Duration::from_millis(200));
    for _ in 0..2 {
        // The second one shows that the first gave its place back.
        let e = tokio::time::timeout(Duration::from_secs(20), ask(&m, &user("a"), None)).await.unwrap().0.unwrap_err();
        assert!(e.kind == ErrorKind::Connection && e.message.contains("stopped coming"), "{e}");
    }
}

/// A server that waits this long before each of these texts. The time is made up, see `start_paused`.
async fn slow(parts: Vec<(Duration, String)>) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let parts = parts.clone();
            tokio::spawn(async move {
                let _ = s.read(&mut [0; 65_536]).await;
                for (i, (wait, text)) in parts.into_iter().enumerate() {
                    tokio::time::sleep(wait).await;
                    // As with Ollama, the head only comes with the first part.
                    let head = if i == 0 { "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n" } else { "" };
                    let _ = s.write_all(format!("{head}{text}").as_bytes()).await;
                }
            });
        }
    });
    url
}

fn minutes(n: u64) -> Duration {
    Duration::from_secs(n * 60)
}

/// Ollama is silent while the model writes a call, however long that takes.
#[tokio::test(start_paused = true)]
async fn a_long_silence_is_borne_as_long_as_it_was_asked_for() {
    let begun = || lines(&[part(json!({"content": "half"}))]);
    let whole = || calls("Read", json!({"file_path": "a"}));
    let hi = user("a");
    let url = slow(vec![(minutes(1), begun()), (minutes(29), whole())]).await;
    let r = ask(&Ollama::new(&url, "m").stall(minutes(30)), &hi, None).await.0.unwrap();
    assert_eq!((r.calls.len(), r.text.as_str()), (1, "half"));
    let e = ask(&Ollama::new(&url, "m").stall(minutes(20)), &hi, None).await.0.unwrap_err();
    assert!(e.kind == ErrorKind::Connection && e.message.contains("stopped coming for 1200 seconds"), "{e}");

    // By itself it bears the longest reply at 3 tokens a second, also if nothing comes before the call.
    let long = Duration::from_secs(16_384 / 3);
    for parts in [vec![(long, whole())], vec![(minutes(1), begun()), (long, whole())]] {
        let r = ask(&Ollama::new(&slow(parts).await, "m"), &hi, None).await.0.unwrap();
        assert_eq!(r.calls.len(), 1);
    }
    // A short one is not worth that long, and a server that says nothing has an end too.
    let since = tokio::time::Instant::now();
    let e = ask(&Ollama::new(&slow(vec![(long * 9, whole())]).await, "m"), &hi, Some(100)).await.0.unwrap_err();
    assert!(e.kind == ErrorKind::Connection && since.elapsed() < long, "{e} {:?}", since.elapsed());
    // The time before a reply is for loading and reading, so a short stall says nothing about it.
    let url = slow(vec![(minutes(9), text("ok"))]).await;
    ask(&Ollama::new(&url, "m").stall(Duration::from_secs(5)), &hi, None).await.0.unwrap();
}

/// The other services: what they do by themselves stays, and a longer time that a program sets holds.
#[tokio::test(start_paused = true)]
async fn a_longer_stall_holds_for_other_services_too() {
    let said = |v: Value| format!("data: {}\n\n", json!({"choices": [v]}));
    let begun = said(json!({"delta": {"content": "half"}}));
    let whole = said(json!({"delta": {"content": "ok"}, "finish_reason": "stop"})) + "data: [DONE]\n\n";
    let hi = user("a");
    let http = |url: &str| Http::new(Api::ChatCompletions, url, "m");
    for parts in [vec![(minutes(1), begun.clone()), (minutes(11), whole.clone())], vec![(minutes(11), whole.clone())]] {
        let url = slow(parts.clone()).await;
        ask(&http(&url).stall(minutes(30)), &hi, None).await.0.unwrap();
        // Two minutes once it has begun, and ten before.
        let since = tokio::time::Instant::now();
        let e = ask(&http(&url), &hi, None).await.0.unwrap_err();
        let limit = if parts.len() == 2 { minutes(3) } else { minutes(10) };
        assert_eq!((e.kind, since.elapsed().as_secs() / 5), (ErrorKind::Connection, limit.as_secs() / 5), "{e}");
    }
}

#[tokio::test]
async fn a_cut_reply_says_whether_the_window_was_full() {
    let s = Server::new(None, |g| (200, lines(&[part(json!({"content": "and"})), end("length", if g.body["options"]["num_predict"] == 100 { 100 } else { 40 })]))).await;
    let m = Ollama::new(&s.url, "m");
    let cut = ask(&m, &user("a"), Some(100)).await.0.unwrap();
    let full = ask(&m, &user("a"), Some(200)).await.0.unwrap();
    assert_eq!((cut.stop, cut.full, full.stop, full.full), (Stop::MaxTokens, false, Stop::MaxTokens, true));
}

/// Issue 164, for the interface that is Ollama's own.
#[tokio::test]
async fn a_reply_that_ended_for_an_unknown_reason_counts_as_cut_off() {
    for (reason, want) in [("stop", Stop::Done), ("something_new", Stop::MaxTokens)] {
        let s = Server::new(None, move |_| (200, lines(&[part(json!({"content": "half"})), end(reason, 9)]))).await;
        let r = ask(&Ollama::new(&s.url, "m"), &user("a"), Some(100)).await.0.unwrap();
        assert_eq!((r.stop, r.full), (want, false), "{reason}");
    }
}

/// What a real Ollama would say to these questions, for a model of which it put a part on the card.
fn about(g: &Got, tools: bool) -> (u16, String) {
    let line = g.line.as_str();
    if line.starts_with("POST /api/show ") {
        return match g.body["model"].as_str() {
            Some("gone") => (404, "{\"error\":\"model 'gone' not found\"}".into()),
            _ => (200, json!({"model_info": {"general.architecture": "qwen3", "qwen3.context_length": 8_192, "qwen3.block_count": 36}, "capabilities": ["completion"]}).to_string()),
        };
    }
    if line.starts_with("GET /api/ps ") {
        let one = |name: &str, card: u64, n: u64| json!({"name": name, "model": name, "size": 8_000, "size_vram": card, "context_length": n});
        return (200, json!({"models": [one("other:latest", 8_000, 1), one("m:latest", 6_000, 4_096)]}).to_string());
    }
    if line.starts_with("GET /api/tags ") {
        return (200, json!({"models": [{"name": "m:latest", "model": "m:latest"}, {"name": "b:7b"}]}).to_string());
    }
    let with = g.body["tools"].as_array().filter(|t| !t.is_empty());
    match with {
        None => (200, text("ok")),
        Some(_) if !tools => (400, "{\"error\":\"registry.ollama.ai/library/m:latest does not support tools\"}".into()),
        Some(all) => {
            let tool = &all[0]["function"];
            let Some(name) = tool["parameters"]["required"][0].as_str() else { return (200, text("ok")) };
            let asked = g.body["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap();
            let word = asked.split('"').nth(1).unwrap();
            let call = json!({"function": {"name": tool["name"], "arguments": {name: word}}});
            (200, lines(&[part(json!({"content": "", "tool_calls": [call]})), end("stop", 25)]))
        }
    }
}

/// The connection test, as far as a stand-in can show it. Criterion 2.8 needs a real Ollama.
#[tokio::test]
async fn the_connection_test_shows_what_ollama_really_does() {
    let s = Server::new(None, |g| about(g, true)).await;
    // The address of its OpenAI-style interface is what most people have at hand.
    let m = Ollama::new(&format!("{}/v1/", s.url), "m").context(100_000);
    let c = m.check().await.unwrap();
    assert_eq!((c.asked, c.most, c.context), (8_192, Some(8_192), Some(4_096)));
    assert_eq!((c.calls_tools, c.on_card), (true, Some(0.75)));
    assert_eq!(c.speed.and_then(|s| s.writes()), Some(50.0));
    let shown = c.to_string();
    for words in ["4096", "8192", "75%", "50"] {
        assert!(shown.contains(words), "{words} is missing: {shown}");
    }
    // Now it knows how much the model can hold, and never asks for more.
    assert_eq!(m.window(), Some(8_192));
    ask(&m, &user("a"), None).await.0.unwrap();
    assert_eq!(s.all().last().unwrap().body["options"]["num_ctx"], 8_192);
    assert_eq!(m.models().await.unwrap(), ["m:latest", "b:7b"]);

    let e = Ollama::new(&s.url, "gone").check().await.unwrap_err();
    assert!(e.message.contains("not found"), "{e}");

    // A model without tools still gets its speed measured.
    let s = Server::new(None, |g| about(g, false)).await;
    let c = Ollama::new(&s.url, "m").check().await.unwrap();
    assert!(!c.calls_tools && c.speed.is_some() && c.to_string().contains("no tool"), "{c}");

    // A server that says little: what is not known is not made up.
    let s = Server::new(None, |g| if g.line.contains("/api/chat") { (200, text("ok")) } else { (200, "{}".into()) }).await;
    let c = Ollama::new(&s.url, "m").check().await.unwrap();
    assert_eq!((c.context, c.most, c.on_card, c.calls_tools), (None, None, None, false));
    assert!(c.to_string().contains("not known"), "{c}");
}

/// A model can have parts for sound or pictures, each with a size of its own.
#[tokio::test]
async fn the_size_is_that_of_the_part_that_writes() {
    let own = json!({"general.architecture": "omni", "omni.audio.context_length": 1_500, "omni.context_length": 16_384, "a.context_length": 7});
    let unnamed = json!({"omni.audio.context_length": 1_500, "omni.context_length": 16_384});
    let lacks = json!({"general.architecture": "omni", "omni.audio.context_length": 1_500});
    for (info, size) in [(own, 16_384), (unnamed, 16_384), (lacks, 32_768)] {
        let about = json!({"model_info": info}).to_string();
        let s = Server::new(None, move |_| (200, about.clone())).await;
        let m = Ollama::new(&s.url, "m");
        m.find_size().await;
        assert_eq!(m.window(), Some(size));
    }
}

/// Copies of the sizes share what one connection found, as with the other services.
#[tokio::test]
async fn a_size_that_is_found_holds_for_all_connections_to_the_model() {
    let s = Server::new(None, |g| about(g, true)).await;
    let sizes = Sizes::default();
    let m = Ollama::new(&s.url, "m").sizes(&sizes);
    let before = m.window().unwrap();
    assert!(before > 8_192);
    Ollama::new(&s.url, "m").sizes(&sizes).find_size().await;
    assert_eq!(m.window(), Some(8_192));
    // One that can't be asked is no error, and changes nothing.
    let gone = Ollama::new("http://127.0.0.1:1", "m");
    gone.find_size().await;
    assert_eq!(gone.window(), Some(before));
}
