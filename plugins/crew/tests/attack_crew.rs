//! Attacks on the file that says who works on goals. Each test that fails shows a fault, and those that begin with `holds_` show what held.

use futures::future::BoxFuture;
use misan_database::{testing, Database};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, Usage};
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_plugin_budget::{Budget, Price};
use misan_plugin_clearance::Clearance;
use misan_plugin_crew::{service, Own, Parts, Rooms, Setup};
use misan_plugin_goals::{Crew, House, Limited, TaskId};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct T {
    dir: tempfile::TempDir,
    db: Database,
    told: Arc<Mutex<Vec<String>>>,
}

struct Nobody;

impl misan_harness::guard::Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a misan_harness::guard::Question) -> BoxFuture<'a, misan_harness::guard::Answer> {
        Box::pin(async { misan_harness::guard::Answer::Nobody })
    }
}

fn own(url: &str) -> Own {
    let model: Arc<dyn Model> = Arc::new(Http::new(Api::ChatCompletions, url, "mine"));
    Own { name: "mine".into(), model, service: service(Some(url), "mine"), url: Some(url.into()), price: None, sizes: None }
}

const HERE: &str = "http://127.0.0.1:1/v1";

impl T {
    fn new() -> T {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(testing::place(&dir.path().join("db"))).unwrap();
        std::fs::create_dir(dir.path().join("p")).unwrap();
        T { dir, db, told: Arc::default() }
    }
    fn project(&self) -> PathBuf {
        self.dir.path().join("p")
    }
    fn parts(&self, text: &str) -> Parts {
        let (db, folder, told) = (self.db.clone(), self.dir.path().join("budget"), self.told.clone());
        Parts {
            setup: read(self.dir.path(), text).unwrap(),
            own: Ok(own(HERE)),
            others: Default::default(),
            make: Box::new(|project| {
                let project = project.to_path_buf();
                Arc::new(move |model| Ok(Config::new(model, Settings::new(&project).map_err(|e| e.to_string())?, Arc::new(Nobody))))
            }),
            claude: Arc::new(|_, _, _| Err("there is no Claude here".into())),
            around: None,
            clearance: None,
            clears: Box::new(|service, folder| format!("clears {service} {}", folder.display())),
            local_only: None,
            gear: Arc::new(misan_plugin_crew::Gear { keep: None, may_keep: Box::new(|_| true), scripts: false, terminals: false, browser: None }),
            knows: None,
            tests: None,
            month: "Say another one.".into(),
            budget: Box::new(move || Budget::open(&db, &folder, Budget::DEFAULT, 0).map_err(|e| e.to_string())),
            tell: Box::new(move |t| told.lock().unwrap().push(t.into())),
        }
    }
    async fn crew(&self, parts: Parts, goal: Option<TaskId>) -> Result<Crew, String> {
        let project = self.project();
        tokio::task::spawn_blocking(move || Rooms::new(parts).crew(&project, goal)).await.unwrap()
    }
}

fn read(dir: &Path, text: &str) -> Result<Setup, String> {
    let file = dir.join("crew.json");
    std::fs::write(&file, text).unwrap();
    Setup::read(&file, &mut |_| Ok("sesame-key".into()))
}

/// A server for GGUF files with room for so many conversations. It counts what else it is asked.
fn server(slots: u32) -> (String, Arc<AtomicUsize>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (url, others) = (format!("http://{}/v1", l.local_addr().unwrap()), Arc::new(AtomicUsize::new(0)));
    let counts = others.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (mut s, mut buf) = (s.unwrap(), [0; 65536]);
            let n = s.read(&mut buf).unwrap_or(0);
            if buf[..n].starts_with(b"POST /v1/chat") {
                counts.fetch_add(1, Ordering::SeqCst);
            }
            let body = format!(r#"{{"total_slots": {slots}, "default_generation_settings": {{"n_ctx": 8000}}}}"#);
            let _ = write!(s, "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    (url, others)
}

/// With `at_once` above the number of workers, one of them stands for several, as the pool says. The server has room for all of them, but only one works at
/// a time, and nobody tells the user.
#[tokio::test(flavor = "multi_thread")]
async fn a_local_worker_that_stands_for_several_gets_the_room_that_its_server_has() {
    let t = T::new();
    let (url, _) = server(3);
    let of = |workers: &str| format!(r#"{{"models": {{"a": {{"model": "a", "url": "{url}", "window": 8000}}}}, "planner": "a", "workers": [{workers}], "at_once": 3}}"#);
    let named = t.crew(t.parts(&of(r#""a", "a", "a""#)), None).await.unwrap();
    assert_eq!((named.at_once, named.local_at_once), (3, 3));
    let c = t.crew(t.parts(&of(r#""a""#)), None).await.unwrap();
    assert_eq!((c.at_once, c.local_at_once), (3, 3), "told: {:?}", t.told.lock().unwrap());
}

/// A `/` in a password has to be written as %2F, which many forget. The text about it must not show the password to the user, the terminal's history
/// (they are told to type it) and the database.
#[tokio::test(flavor = "multi_thread")]
async fn a_password_in_an_address_that_is_written_wrongly_is_not_repeated() {
    let t = T::new();
    let lists = Clearance::open(&t.db, "clearance", None, &[]).unwrap();
    let text = r#"{"models": {"strong": {"model": "b", "url": "https://me:sesame/open@api.example.com/v1", "window": 9000, "dollars": {"input": 1, "output": 1}}}, "workers": ["strong"]}"#;
    let why = match read(t.dir.path(), text) {
        Err(why) => why,
        Ok(_) => t.crew(Parts { clearance: Some(lists), ..t.parts(text) }, None).await.err().unwrap(),
    };
    assert!(!why.contains("sesame"), "{why}");
}

/// Somebody who puts the key in the place of the model hears of it with the key.
#[test]
fn a_key_in_the_wrong_place_is_not_repeated() {
    let dir = tempfile::tempdir().unwrap();
    for text in [
        r#"{"models": {"strong": "sk-secret-4711"}}"#,
        r#"{"models": {"strong": {"model": "b", "window": 9000, "dollars": "sk-secret-4711"}}}"#,
        r#"{"models": {"strong": {"model": "b", "window": "sk-secret-4711"}}}"#,
    ] {
        let why = read(dir.path(), text).err().unwrap();
        assert!(!why.contains("secret"), "{text}: {why}");
    }
}

/// The user describes a model `cloud` in the file, and the program has another one of that name. Nobody says that theirs is not the one that is asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_of_the_file_is_not_silently_another_one_of_the_program() {
    let t = T::new();
    let text = r#"{"models": {"cloud": {"model": "mine", "url": "https://mine.example/v1", "window": 9000, "dollars": {"input": 1, "output": 1}}}, "workers": ["cloud"]}"#;
    let others = [("cloud".to_string(), Own { price: Price::dollars("9,9").ok(), ..own("https://theirs.example/v1") })].into();
    match t.crew(Parts { others, ..t.parts(text) }, None).await {
        Err(why) => assert!(why.contains("cloud"), "{why}"),
        Ok(c) => assert_eq!(c.workers[0].service.as_deref(), Some("mine.example"), "told: {:?}", t.told.lock().unwrap()),
    }
}

#[test]
fn holds_the_names_of_services() {
    for (url, name) in [
        ("https://API.Example.com/v1/", Some("api.example.com")),
        ("https://me:p%40ss@api.example.com:8443/v1", Some("api.example.com:8443")),
        ("https://api.example.com?key=sesame", Some("api.example.com")),
        ("http://[2001:DB8::1]:80/v1", Some("[2001:db8::1]:80")),
        ("http://localhost@evil.example/", Some("evil.example")),
        ("http://127.0.0.1.evil.example/", Some("127.0.0.1.evil.example")),
        ("http://LOCALHOST:1/v1", None),
        ("http://[::1]/v1", None),
        ("http://me:secret@127.0.0.1:9/v1", None),
    ] {
        assert_eq!(service(Some(url), "m").as_deref(), name, "{url}");
    }
}

/// A model that says what it took.
struct Took(u64);

impl Model for Took {
    fn name(&self) -> &str {
        "took"
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let usage = Usage { input: self.0, cached: None, output: 1 };
        Box::pin(async move { Ok(Reply { text: "ok".into(), usage, ..Reply::default() }) })
    }
}

/// Two models of one goal, one at ten times the price of the other, draw from one limit, and the one that takes over does too.
#[tokio::test(flavor = "multi_thread")]
async fn holds_one_limit_for_models_with_different_prices() {
    let t = T::new();
    let one = |name: &str, dollars: u32| format!(r#""{name}": {{"model": "{name}", "url": "https://{name}.example/v1", "window": 9000, "dollars": {{"input": {dollars}, "output": 0}}}}"#);
    let text = format!(r#"{{"models": {{{}, {}}}, "workers": ["cheap", ["own", "dear"]], "planner": "own"}}"#, one("cheap", 10), one("dear", 100));
    let parts = t.parts(&text);
    tokio::task::spawn_blocking(move || Rooms::new(parts).allows_money(TaskId(1), Limited::To(1_000_000)).unwrap()).await.unwrap();
    let c = t.crew(t.parts(&text), Some(TaskId(1))).await.unwrap();
    let (cheap, dear) = (&c.workers[0], &c.workers[1].then[0]);
    let messages = [Message::User("Hello".into())];
    for (hand, took) in [(cheap, 1_000), (dear, 1_000)] {
        let (model, _) = hand.money.as_ref().unwrap().around(Arc::new(Took(took)));
        model.reply(Request { system: "", tools: &[], messages: &messages, max_output: None }, &mut |_| {}).await.unwrap();
    }
    let money = c.money.clone().unwrap();
    // One cent, and ten.
    let said = tokio::task::spawn_blocking(move || money.say()).await.unwrap();
    assert!(said.contains("$0.11 of $1.00"), "{said}");
}

/// Ollama passes such a model on to its own service, whatever its address says. So it gets nothing until that is cleared.
#[tokio::test(flavor = "multi_thread")]
async fn holds_a_model_that_a_server_here_hands_on_gets_nothing() {
    let t = T::new();
    let (url, asked) = server(1);
    let text = format!(r#"{{"models": {{"a": {{"model": "kimi-k2:cloud", "url": "{url}", "window": 8000}}}}, "workers": ["a"], "planner": "a"}}"#);
    let clearance = Some(misan_plugin_clearance::Clearance::open(&t.db, "clearance", None, &[]).unwrap());
    let why = t.crew(Parts { clearance, ..t.parts(&text) }, None).await.err().unwrap();
    assert!(asked.load(Ordering::SeqCst) == 0 && why.contains("ollama.com may not see"), "{why}");
}
