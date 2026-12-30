//! The switch "local models only": what stands on another computer gets no connection, whichever part of the harness wants it. The
//! stand-in for another computer listens on the address that this one has in its network, which counts as elsewhere.
mod common;
#[path = "common/stores.rs"]
mod stores;
use common::*;
use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Ended};
use misan_harness::guard::Answer;
use misan_harness::local::{Clients, LocalOnly, Reach};
use misan_harness::model::http::{Api, Http, Sizes};
use misan_harness::model::ollama::Ollama;
use misan_harness::model::*;
use misan_harness::plugin::{Ending, Hooks, Plugin, Registry};
use misan_harness::review::Review;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::Store;
use misan_harness::tools::mcp::Server;
use misan_harness::tools::web::{Hit, Search};
use serde_json::{json, Value};
use std::io;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// An address that counts as another computer: the one of this computer in its network, or without one the one that means all.
fn elsewhere() -> IpAddr {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    // Sends nothing.
    let ip = s.connect("192.0.2.1:9").and_then(|()| s.local_addr()).map(|a| a.ip()).ok();
    ip.filter(|ip| !ip.is_loopback()).unwrap_or(std::net::Ipv4Addr::UNSPECIFIED.into())
}

const REPLY: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"far\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

/// Counts who connects, and answers each request with this: a status, more of the head, and a body.
async fn server(at: IpAddr, says: (u16, String, &'static str)) -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind((at, 0)).await.unwrap();
    let (url, count) = (format!("http://{}", l.local_addr().unwrap()), Arc::new(AtomicUsize::new(0)));
    let counts = count.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            counts.fetch_add(1, Ordering::SeqCst);
            let (status, head, body) = says.clone();
            tokio::spawn(async move {
                let _ = s.read(&mut [0; 65536]).await;
                let all = format!("HTTP/1.1 {status} X\r\n{head}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(all.as_bytes()).await;
            });
        }
    });
    (url, count)
}

async fn far() -> (String, Arc<AtomicUsize>) {
    server(elsewhere(), (200, String::new(), REPLY)).await
}

fn on() -> Option<Reach> {
    Some(Reach::LocalOnly(LocalOnly::default()))
}

fn listed(url: &str) -> Option<Reach> {
    Some(Reach::LocalOnly(LocalOnly::new([url.trim_start_matches("http://")]).unwrap()))
}

fn at(url: &str) -> Arc<dyn Model> {
    Arc::new(Http::new(Api::ChatCompletions, &format!("{url}/v1"), "far"))
}

/// The scripted model, as one on this computer.
struct Here(Arc<Does>);

impl Model for Here {
    fn name(&self) -> &str {
        "here"
    }
    fn is_local(&self) -> bool {
        true
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.0.reply(r, heard)
    }
}

/// Makes this one call, and then only answers.
fn makes(tool: &'static str, input: Value) -> Arc<dyn Model> {
    Arc::new(Here(Does::new(move |_, n| if n == 0 { calls(&[(tool, input.clone())]) } else { says("done") })))
}

/// A service as a plugin has it.
struct Finds(String, Clients);

impl Finds {
    fn at(url: &str) -> Arc<Finds> {
        Arc::new(Finds(url.into(), Clients::new(reqwest::Client::builder).unwrap()))
    }
}

impl Search for Finds {
    fn address(&self) -> Option<String> {
        Some(self.0.clone())
    }
    fn search<'a>(&'a self, _: &'a str, _: &'a [String], _: &'a [String]) -> BoxFuture<'a, Result<Vec<Hit>, String>> {
        Box::pin(async {
            let r = self.1.to(&self.0)?.get(&self.0).send().await.map_err(|e| e.to_string())?;
            if r.status() == 200 { Ok(vec![]) } else { Err(format!("status {}", r.status())) }
        })
    }
}

/// One that says nothing about where it searches.
struct Quiet(Arc<AtomicUsize>);

impl Search for Quiet {
    fn search<'a>(&'a self, _: &'a str, _: &'a [String], _: &'a [String]) -> BoxFuture<'a, Result<Vec<Hit>, String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(vec![]) })
    }
}

/// Has the judge look at the end of each turn, as a plugin for goals does.
struct Judges;
struct Looks(Arc<dyn Model>);

impl Plugin for Judges {
    fn name(&self) -> &str {
        "judges"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.hooks(Looks(to.judge()));
        Ok(())
    }
}

impl Hooks for Looks {
    fn turn_ending<'a>(&'a self, _: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async {
            let messages = [Message::User("Is it done?".into())];
            let _ = self.0.reply(Request { system: "", tools: &[], messages: &messages, max_output: None }, &mut |_| {}).await;
            None
        })
    }
}

struct Place {
    dir: tempfile::TempDir,
    root: PathBuf,
    user: Arc<Script>,
}

impl Place {
    fn new() -> Place {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("p");
        std::fs::create_dir(&root).unwrap();
        Place { root, dir, user: Arc::default() }
    }
    fn config(&self, model: Arc<dyn Model>, reach: Option<Reach>) -> Config {
        let mut c = Config::new(model, Settings::new(&self.root).unwrap(), self.user.clone());
        c.skills.clear();
        c.options = no_retries();
        c.reach = reach;
        c
    }
    fn store(&self) -> Store {
        stores::open(&self.dir.path().join("s"))
    }
}

/// All that the model got in its last request, and how the turn ended.
async fn say(agent: &mut Agent) -> String {
    match agent.say("go", &mut |_| {}).await {
        Ok(Ended::Answer(t)) => format!("{t} {:?}", agent.messages()),
        Ok(other) => format!("{other:?}"),
        Err(e) => e.to_string(),
    }
}

const WAYS: [&str; 12] = [
    "model", "ollama", "/model", "summaries", "reviewer", "page reader", "judge", "worker", "worker in the background", "worker in a workflow", "search", "mcp",
];

/// A session in which this part stands elsewhere. Gives what came of it.
async fn tries(way: &str, url: &str, reach: Option<Reach>) -> String {
    let p = Place::new();
    p.user.will(Answer::Yes);
    let agents = p.dir.path().join("agents");
    std::fs::create_dir_all(agents.join("cloud")).unwrap();
    std::fs::write(agents.join("cloud/IDENTITY.md"), "Works elsewhere").unwrap();
    std::fs::write(agents.join("cloud/agent.toml"), "model = 'far'\n").unwrap();
    let work = |more: Value| {
        let mut all = json!({"description": "work", "prompt": "Do it", "subagent_type": "cloud"});
        all.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        makes("Agent", all)
    };
    let nothing: Arc<dyn Model> = Arc::new(Here(Does::new(|_, _| says("done"))));
    let (page, _) = server([127, 0, 0, 1].into(), (200, "content-type: text/plain\r\n".into(), "A page.")).await;
    let model = match way {
        "model" => at(url),
        "ollama" => Arc::new(Ollama::new(url, "far")),
        "reviewer" => makes("Bash", json!({"command": "touch made.txt"})),
        "page reader" => makes("WebFetch", json!({"url": page, "prompt": "What is it?"})),
        "worker" => work(json!({})),
        "worker in the background" => work(json!({"run_in_background": true})),
        "worker in a workflow" => {
            let script = "export const meta = {name: 'w', description: 'one agent'}\nreturn await agent('Do it', {agentType: 'cloud'})";
            Arc::new(Here(Does::new(move |_, n| match n {
                0 => calls(&[("Skill", json!({"skill": "workflow-authoring"}))]),
                1 => calls(&[("Workflow", json!({ "script": script }))]),
                _ => says("done"),
            })))
        }
        "search" => makes("WebSearch", json!({"query": "masts"})),
        _ => nothing,
    };
    let mut c = p.config(model, reach);
    c.hold_back.clear();
    (c.agents, c.settings) = (Some(agents), c.settings.allow("WebFetch").unwrap().allow("WebSearch").unwrap());
    c.models.insert("far".into(), at(url));
    match way {
        "summaries" => c.summaries = Some(misan_harness::agent::Summaries { model: at(url), fall_back: false }),
        "reviewer" => c.review = Some(Review::By(at(url))),
        "page reader" => c.page_reader = Some(at(url)),
        "judge" => {
            c.judge = Some(at(url));
            c.plugins = vec![Arc::new(Judges)];
        }
        "search" => c.search = Some(Finds::at(url)),
        "mcp" => c.mcp = vec![Server::url("far", &format!("{url}/mcp"))],
        _ => {}
    }
    let mut agent = session::start(c).await.unwrap();
    if way == "/model" {
        agent.set_model(at(url));
    }
    let mut said = say(&mut agent).await;
    if way == "summaries" {
        for _ in 0..3 {
            say(&mut agent).await;
        }
        agent.compact("").await;
    }
    if way.contains("background") || way.contains("workflow") {
        // The news can also have come while the turn still ran.
        while !agent.messages().iter().any(|m| matches!(m, Message::Note(_))) {
            let came = tokio::time::timeout(std::time::Duration::from_secs(60), agent.notice()).await;
            assert!(came.is_ok(), "{way}: {:?}", agent.messages());
            agent.go_on(&mut |_| {}).await.unwrap();
        }
        said = format!("{:?}", agent.messages());
    }
    said
}

#[tokio::test]
async fn nothing_leaves_when_only_local_models_may_be_used() {
    for way in WAYS {
        let (url, count) = far().await;
        let said = tries(way, &url, on()).await;
        assert_eq!(count.load(Ordering::SeqCst), 0, "{way}: {said}");
        // The user hears why. A summary and a judge fail as they do for any other reason.
        if !matches!(way, "summaries" | "judge" | "reviewer") {
            assert!(said.contains("only local models"), "{way}: {said}");
        }
        // Each does get there without the switch, and with that computer on the user's list. Else the test would say nothing.
        for reach in [None, Some(Reach::Anywhere), listed(&url)] {
            let before = count.load(Ordering::SeqCst);
            let said = tries(way, &url, reach.clone()).await;
            assert!(count.load(Ordering::SeqCst) > before, "{way} {reach:?}: {said}");
        }
    }
}

#[tokio::test]
async fn a_redirect_from_this_computer_leads_nowhere_else() {
    for way in WAYS {
        let (url, count) = far().await;
        for status in [301, 302, 303, 307, 308] {
            let (here, asked) = server([127, 0, 0, 1].into(), (status, format!("location: {url}/v1\r\n"), "")).await;
            let said = tries(way, &here, on()).await;
            assert!(asked.load(Ordering::SeqCst) > 0, "{way} {status}: {said}");
            assert_eq!(count.load(Ordering::SeqCst), 0, "{way} {status}: {said}");
        }
    }
}

/// A proxy is read from the environment when a connection is made, so this runs in a process of its own.
#[test]
fn a_proxy_from_the_environment_gets_nothing() {
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    for name in ["NO_PROXY", "no_proxy", "HTTP_PROXY", "HTTPS_PROXY", "https_proxy", "all_proxy"] {
        c.env_remove(name);
    }
    let l = std::net::TcpListener::bind((elsewhere(), 0)).unwrap();
    let proxy = format!("http://{}", l.local_addr().unwrap());
    let out = c.args(["--ignored", "--exact", "with_a_proxy"]).env("http_proxy", &proxy).env("ALL_PROXY", &proxy).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
}

/// Only for the test above.
#[tokio::test]
#[ignore = "needs a proxy in the environment, which another test gives it"]
async fn with_a_proxy() {
    let proxy = std::env::var("http_proxy").unwrap();
    // The one that made the variable only holds the port and never answers.
    assert!(tokio::net::TcpStream::connect(proxy.trim_start_matches("http://")).await.is_ok(), "the proxy is there");
    let (here, asked) = server([127, 0, 0, 1].into(), (200, String::new(), REPLY)).await;
    let messages = [Message::User("Hello".into())];
    let r = Request { system: "", tools: &[], messages: &messages, max_output: None };
    let model = at(&here);
    let finds = Finds::at(&here);
    // A model on this computer is never asked through a proxy. Without the switch, a search service here is, and a model on another
    // computer. The proxy does not answer.
    let wait = std::time::Duration::from_secs(1);
    assert_eq!(model.reply(r, &mut |_| {}).await.unwrap().text, "far");
    assert!(tokio::time::timeout(wait, finds.search("x", &[], &[])).await.is_err());
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    let (there, asked_there) = server(elsewhere(), (200, String::new(), REPLY)).await;
    let other = at(&there);
    // Without any network, the address that stands for another computer is one of this one, which needs no proxy.
    if !elsewhere().is_unspecified() {
        assert!(tokio::time::timeout(wait, other.reply(r, &mut |_| {})).await.is_err());
        assert_eq!(asked_there.load(Ordering::SeqCst), 0);
    }
    // With it, all of it comes straight here, and to a computer on the list.
    let held = LocalOnly::default();
    assert_eq!(held.hold(model.reply(r, &mut |_| {})).await.unwrap().text, "far");
    let list = LocalOnly::new([&here, &there].map(|url| url.trim_start_matches("http://"))).unwrap();
    assert_eq!(list.model(model.clone()).reply(r, &mut |_| {}).await.unwrap().text, "far");
    held.hold(finds.search("x", &[], &[])).await.unwrap();
    assert_eq!(list.model(other).reply(r, &mut |_| {}).await.unwrap().text, "far");
    // One at each place is the question whether the model is passed on.
    assert_eq!((asked.load(Ordering::SeqCst), asked_there.load(Ordering::SeqCst)), (5, 2));
    // An MCP server on this computer is asked directly, too.
    let p = Place::new();
    let mut c = p.config(Arc::new(Here(Does::new(|_, _| says("done")))), on());
    c.mcp = vec![Server::url("here", &format!("{here}/mcp"))];
    session::start(c).await.unwrap();
    assert!(asked.load(Ordering::SeqCst) > 5);
}

#[tokio::test]
async fn the_switch_holds_after_a_restart_until_the_user_lifts_it() {
    let (url, count) = far().await;
    let p = Place::new();
    let here = || Arc::new(Here(Does::new(|_, _| says("done")))) as Arc<dyn Model>;
    let start = |model, reach, resume: Option<&str>| {
        let mut c = p.config(model, reach);
        (c.store, c.resume) = (Some(p.store()), resume.map(String::from));
        session::start(c)
    };
    let first = |reach| async {
        let mut a = start(here(), reach, None).await.unwrap();
        say(&mut a).await;
        a.address().session().to_string()
    };
    let id = first(on()).await;
    let held = |id: &str| LocalOnly::of(&p.store(), id).unwrap();
    assert_eq!(held(&id), Some(LocalOnly::default()));
    // Nobody says anything about it, and the model is another one now.
    for _ in 0..2 {
        let mut a = start(at(&url), None, Some(&id)).await.unwrap();
        assert_eq!(a.local_only(), Some(&LocalOnly::default()));
        let said = say(&mut a).await;
        assert!(said.contains("only local models"), "{said}");
    }
    // Nor does a copy of it, or a session that goes over it, get around that.
    let copy = p.store().branch(&id).unwrap();
    say(&mut start(at(&url), None, Some(&copy)).await.unwrap()).await;
    let mut c = p.config(at(&url), None);
    (c.store, c.over) = (Some(p.store()), Some(id.clone()));
    say(&mut session::start(c).await.unwrap()).await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    // Another list counts from now on, also if the program ends before anything is said.
    drop(start(here(), listed(&url), Some(&id)).await.unwrap());
    assert_eq!(held(&id).unwrap().also(), [url.trim_start_matches("http://")]);
    // The user lifts it, which stays so.
    drop(start(here(), Some(Reach::Anywhere), Some(&id)).await.unwrap());
    assert_eq!(held(&id), None);
    assert!(say(&mut start(at(&url), None, Some(&id)).await.unwrap()).await.contains("far"));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    // One that never had it has nothing of it, and gets it when the user turns it on.
    let other = first(None).await;
    assert_eq!(held(&other), None);
    drop(start(here(), on(), Some(&other)).await.unwrap());
    say(&mut start(at(&url), None, Some(&other)).await.unwrap()).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_search_service_that_does_not_say_where_it_is_is_not_asked() {
    let p = Place::new();
    let asked = Arc::new(AtomicUsize::new(0));
    for (reach, times) in [(on(), 0), (None, 1)] {
        p.user.will(Answer::Yes);
        let before = p.user.count();
        // The tool is there as before, so that the start of each request stays the same.
        let model = Does::new(|r, n| {
            assert!(r.tools.iter().any(|t| t.name == "WebSearch"));
            if n == 0 { calls(&[("WebSearch", json!({"query": "masts"}))]) } else { says("done") }
        });
        let mut c = p.config(Arc::new(Here(model)), reach);
        c.hold_back.clear();
        c.search = Some(Arc::new(Quiet(asked.clone())));
        let mut a = session::start(c).await.unwrap();
        say(&mut a).await;
        assert_eq!(asked.load(Ordering::SeqCst), times);
        // Nobody is asked about what can't happen anyway.
        assert_eq!(p.user.count() - before, times);
    }
}

#[tokio::test]
async fn lists_of_models_and_their_sizes_are_held_to_it_too() {
    let (url, count) = far().await;
    let (http, ollama) = (Http::new(Api::Responses, &format!("{url}/v1"), "m"), Ollama::new(&url, "m"));
    let held = LocalOnly::default();
    held.hold(async {
        Sizes::default().find(&http).await;
        ollama.find_size().await;
        for e in [http.models().await.unwrap_err(), ollama.models().await.unwrap_err(), ollama.check().await.unwrap_err()] {
            assert_eq!(e.kind, ErrorKind::NotAllowed, "{e}");
        }
    })
    .await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(http.models().await.is_err() && count.load(Ordering::SeqCst) == 1);
}

/// Ollama passes some models on to its maker's computers. The connection itself then only shows an address of this computer.
#[tokio::test]
async fn a_model_that_ollama_passes_on_does_not_count_as_local() {
    let messages = [Message::User("Hello".into())];
    let r = Request { system: "", tools: &[], messages: &messages, max_output: None };
    let (off, maker) = (LocalOnly::default(), LocalOnly::new(["ollama.com"]).unwrap());
    let refused = |m: Result<Reply, ModelError>| m.is_err_and(|e| e.kind == ErrorKind::NotAllowed && e.message.contains("ollama.com"));
    // Its name says it, so nothing at all is asked, by whichever interface.
    let (url, asked) = server([127, 0, 0, 1].into(), (200, String::new(), REPLY)).await;
    for name in ["gpt-oss:120b-cloud", "kimi-k2:cloud", "me/Glm:CLOUD"] {
        let model = Http::new(Api::ChatCompletions, &format!("{url}/v1"), name);
        assert!(refused(off.hold(model.reply(r, &mut |_| {})).await), "{name}");
        let ollama = Ollama::new(&url, name);
        assert!(refused(off.hold(ollama.reply(r, &mut |_| {})).await), "{name}");
        off.hold(ollama.find_size()).await;
        assert_eq!(asked.load(Ordering::SeqCst), 0, "{name}");
        // Not without the switch, or if the user trusts that place.
        model.reply(r, &mut |_| {}).await.unwrap();
        maker.hold(model.reply(r, &mut |_| {})).await.unwrap();
        assert_eq!(asked.swap(0, Ordering::SeqCst), 2);
    }
    for name in ["cloud", "cloud/m:7b", "host:80/cloud", "m:cloudy", "m:7b"] {
        off.hold(Http::new(Api::ChatCompletions, &format!("{url}/v1"), name).reply(r, &mut |_| {})).await.unwrap();
    }
    // A copy can have any name, but Ollama says what it is. It gets one question about that, and never the conversation.
    for about in [r#"{"remote_model":"gpt-oss:120b","remote_host":"https://ollama.com:443"}"#, r#"{"remote_model":"gpt-oss:120b"}"#] {
        let (url, asked) = server([127, 0, 0, 1].into(), (200, String::new(), about)).await;
        let ollama = Ollama::new(&url, "mine");
        for n in 1..3 {
            assert!(refused(off.hold(ollama.reply(r, &mut |_| {})).await), "{about}");
            assert_eq!(asked.load(Ordering::SeqCst), n, "{about}");
        }
        // The user trusts that place, so the conversation goes there too.
        let _ = maker.hold(ollama.reply(r, &mut |_| {})).await;
        assert_eq!(asked.load(Ordering::SeqCst), 4, "{about}");
    }
    // If it does not say, nobody knows.
    let (url, asked) = server([127, 0, 0, 1].into(), (500, String::new(), "{}")).await;
    assert!(off.hold(Ollama::new(&url, "mine").reply(r, &mut |_| {})).await.is_err());
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

/// Answers with this if it is asked about a model, and else as a model with little to say. Keeps what it was asked.
async fn tells(status: u16, about: &'static str) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (url, all) = (format!("http://{}", l.local_addr().unwrap()), Arc::new(std::sync::Mutex::new(vec![])));
    let keeps = all.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let (mut got, mut part) = (String::new(), [0; 65536]);
            // The head and the body can come apart.
            while !got.contains("\r\n\r\n{") {
                match s.read(&mut part).await {
                    Ok(n) if n > 0 => got += &String::from_utf8_lossy(&part[..n]),
                    _ => break,
                }
            }
            let (status, body) = if got.starts_with("POST /api/show ") { (status, about) } else { (200, REPLY) };
            keeps.lock().unwrap().push(got);
            let _ = s.write_all(format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
        }
    });
    (url, all)
}

/// The interface that all services share does not say whether Ollama is behind it, so that is asked first.
#[tokio::test]
async fn a_renamed_cloud_model_does_not_get_around_it_by_the_other_interface() {
    let messages = [Message::User("PRIVATE".into())];
    let r = Request { system: "", tools: &[], messages: &messages, max_output: None };
    let (off, maker) = (LocalOnly::default(), LocalOnly::new(["ollama.com"]).unwrap());
    let sent = |all: &Arc<std::sync::Mutex<Vec<String>>>| {
        let all = std::mem::take(&mut *all.lock().unwrap());
        (all.len(), all.iter().filter(|t| t.contains("PRIVATE")).count())
    };
    for about in [r#"{"remote_model":"gpt-oss:120b","remote_host":"https://ollama.com:443"}"#, r#"{"remote_model":"gpt-oss:120b"}"#] {
        let (url, all) = tells(200, about).await;
        let model = Http::new(Api::ChatCompletions, &format!("{url}/v1/"), "mine");
        let e = off.hold(model.reply(r, &mut |_| {})).await.unwrap_err();
        assert!(e.kind == ErrorKind::NotAllowed && e.message.contains("ollama.com"), "{e}");
        assert!(all.lock().unwrap()[0].contains(r#"{"model":"mine"}"#), "{all:?}");
        assert_eq!(sent(&all), (1, 0), "{about}");
        // The user trusts that place, or there is no switch, which also asks nothing.
        maker.hold(model.reply(r, &mut |_| {})).await.unwrap();
        assert_eq!(sent(&all), (2, 1), "{about}");
        model.reply(r, &mut |_| {}).await.unwrap();
        assert_eq!(sent(&all), (1, 1), "{about}");
    }
    // Ollama runs this one itself, and the others are no Ollama. It is asked once.
    for (status, about) in [(200, r#"{"remote_host":"","model_info":{}}"#), (200, "<html>"), (200, r#"{"error":"Unexpected endpoint"}"#), (404, "no"), (405, "no")] {
        let (url, all) = tells(status, about).await;
        let model = Http::new(Api::ChatCompletions, &format!("{url}/v1"), "mine");
        for _ in 0..2 {
            off.hold(model.reply(r, &mut |_| {})).await.unwrap();
        }
        assert_eq!(sent(&all), (3, 2), "{status} {about}");
    }
    // One that fails says nothing about it yet, so it gets nothing, and is asked again.
    let (url, all) = tells(503, "loading").await;
    let model = Http::new(Api::ChatCompletions, &format!("{url}/v1"), "mine");
    for _ in 0..2 {
        let e = off.hold(model.reply(r, &mut |_| {})).await.unwrap_err();
        assert!(e.kind == ErrorKind::Service && e.message.contains("loading"), "{e}");
        assert_eq!(sent(&all), (1, 0));
    }
}

/// Its library connects by itself, so nothing here could hold it to the switch, not even with a list.
#[cfg(feature = "claude")]
#[tokio::test]
async fn claude_through_its_own_api_is_never_local() {
    let (url, count) = far().await;
    let client = anthropic::Client::builder().api_key("k").base_url(&url).max_retries(0).build().unwrap();
    let model = misan_harness::model::claude::Claude::new(client, "m");
    let messages = [Message::User("Hello".into())];
    let r = Request { system: "", tools: &[], messages: &messages, max_output: None };
    let listed = LocalOnly::new([url.trim_start_matches("http://")]).unwrap();
    for held in [LocalOnly::default(), listed] {
        assert_eq!(held.hold(model.reply(r, &mut |_| {})).await.unwrap_err().kind, ErrorKind::NotAllowed);
        assert_eq!(held.hold(model.models()).await.unwrap_err().kind, ErrorKind::NotAllowed);
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let _ = model.reply(r, &mut |_| {}).await;
    assert!(count.load(Ordering::SeqCst) > 0, "else this shows nothing");
}
