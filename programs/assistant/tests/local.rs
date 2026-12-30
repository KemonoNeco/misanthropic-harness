//! The switch "local models only" with the whole assistant: whatever stands on another computer gets no connection. The stand-in for
//! another computer listens on the address that this one has in its network, which counts as elsewhere.

use futures::future::BoxFuture;
use misan_assistant::bounds::Reviewers;
use misan_assistant::cloud::Cloud;
use misan_assistant::{search, Assistant, Base, Choices, Part};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::local::{LocalOnly, Reach};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::session;
use misan_plugin_clearance::Clearance;
use misan_plugin_growth::Reviews;
use misan_testkit::{calls, says};
use serde_json::json;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn base(home: &Path) -> Base {
    Base::at(home, misan_database::testing::place(&home.join("sessions"))).unwrap()
}

/// The list of who may see what, as the assistant has it.
fn clearance(base: &Base) -> Clearance {
    Clearance::open(base.shared(), "clearance", Some(&base.home().join("clearance")), &[base.home().to_path_buf()]).unwrap()
}

/// Counts who connects, and answers each as a model with little to say.
fn far() -> (String, Arc<AtomicUsize>) {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    // Sends nothing, and only tells the address of this computer in its network.
    s.connect("192.0.2.1:9").expect("this test needs a computer with a network");
    let l = std::net::TcpListener::bind((s.local_addr().unwrap().ip(), 0)).unwrap();
    let (url, count) = (format!("http://{}", l.local_addr().unwrap()), Arc::new(AtomicUsize::new(0)));
    let counts = count.clone();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            counts.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = s.read(&mut [0; 65536]);
                let text = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"far\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len());
            });
        }
    });
    (url, count)
}

/// A model on this computer that makes this call, and then only answers. Keeps the results.
struct Here(Mutex<Option<Reply>>, Mutex<String>);

impl Model for Here {
    fn name(&self) -> &str {
        "here"
    }
    fn is_local(&self) -> bool {
        true
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        *self.1.lock().unwrap() = format!("{:?}", r.messages.iter().filter(|m| !matches!(m, Message::User(_))).collect::<Vec<_>>());
        let reply = self.0.lock().unwrap().take().unwrap_or_else(|| says("done"));
        Box::pin(async { Ok(reply) })
    }
}

struct Yes;

impl Approver for Yes {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Yes })
    }
}

fn repository(at: &Path) {
    std::fs::write(at.join("a.txt"), "one\n").unwrap();
    for args in [&["init", "--quiet"][..], &["add", "."], &["-c", "user.name=T", "-c", "user.email=t@example.com", "commit", "--quiet", "-m", "first"]] {
        let alone = [("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_NOSYSTEM", "1")];
        assert!(std::process::Command::new("git").args(args).current_dir(at).envs(alone).status().unwrap().success());
    }
}

/// Stands in for Claude Code: a program that connects to another computer.
#[cfg(unix)]
fn claude(at: &Path, url: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let (file, place) = (at.join("claude"), url.trim_start_matches("http://").replace(':', "/"));
    std::fs::write(&file, format!("#!/bin/bash\nexec 3<>/dev/tcp/{place}\necho '{{\"result\": \"far\"}}'\n")).unwrap();
    std::fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
    file
}

/// One conversation in which this part is elsewhere. Gives what came of it.
async fn talk(part: &str, url: &str, reach: Option<Reach>) -> String {
    let (home, project, more) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    repository(project.path());
    let (home, project) = (home.path().canonicalize().unwrap(), project.path().canonicalize().unwrap());
    let set = |file: &str, v: serde_json::Value| std::fs::write(home.join(file), v.to_string()).unwrap();
    let mut c = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("m".into()), off: vec![Part::Reviews], reach, ..Choices::default() };
    let call = match part {
        "worker" => calls(&[("Agent", json!({"description": "a task", "prompt": "go", "subagent_type": "cloud"}))]),
        "helper" => calls(&[("Bash", json!({"command": "touch made.txt"}))]),
        "search" => calls(&[("WebSearch", json!({"query": "masts"}))]),
        #[cfg(unix)]
        "handover" => {
            c.handover = Some(claude(more.path(), url));
            calls(&[("HandToClaude", json!({"task": "write tests"}))])
        }
        _ => says("done"),
    };
    let here = Arc::new(Here(Mutex::new(Some(call)), Mutex::default()));
    let mut model: Arc<dyn Model> = here.clone();
    if part == "model" {
        (c.url, c.cleared) = (Some(format!("{url}/v1")), vec![project.clone()]);
        model = c.model(None, None).unwrap();
    }
    // As the next start of the program finds it.
    c.save(&home).unwrap();
    let c = Choices::read(&home).unwrap();
    let base = base(&home);
    let mut a = Assistant::open(&base, c, None, model, Some(&project), Reviews::default()).unwrap();
    let entry = json!({"model": "far", "url": format!("{url}/v1"), "window": 100_000});
    match part {
        "worker" => {
            let mut entry = entry;
            entry["dollars"] = json!({"input": 1, "output": 1});
            set("cloud.json", entry);
            a = a.with_cloud(Cloud::read(&home, |_| unreachable!()).unwrap().unwrap());
            let (service, folders) = a.cloud_waits(None).unwrap().unwrap();
            let clearance = clearance(&base);
            folders.iter().for_each(|f| clearance.allow(&service, f).unwrap());
        }
        "helper" => {
            let mut entry = entry;
            entry["allowed"] = true.into();
            set("reviewers.json", json!({"first": entry}));
            let clearance = clearance(&base);
            let service = Choices { url: Some(url.into()), ..Choices::default() }.service().unwrap();
            clearance.allow(&service, &project).unwrap();
            a = a.with_reviewers(Reviewers::read(&home, |_| unreachable!()).unwrap().unwrap());
        }
        "search" => {
            set("search.json", json!({"service": "searxng", "url": url}));
            a = a.with_search(search::read(&home, |_| None).unwrap().unwrap().0);
        }
        _ => {}
    }
    let mut c = a.conversation(None).unwrap();
    c.approver = a.beside().user(Arc::new(Yes));
    c.options.retries = misan_harness::retry::Retries::none();
    let mut agent = session::start(c).await.unwrap();
    let mut said = format!("{:?}", agent.say("go", &mut |_| {}).await);
    if here.1.lock().unwrap().contains("Claude Code works on it") {
        tokio::time::timeout(Duration::from_secs(60), agent.notice()).await.expect("no notice came");
        agent.go_on(&mut |_| {}).await.unwrap();
    }
    said += &here.1.lock().unwrap();
    said
}

/// Criterion 2.10 with all parts as the assistant puts them together.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_leaves_when_only_local_models_may_be_used() {
    let on = || Some(Reach::LocalOnly(LocalOnly::default()));
    for part in ["model", "helper", "worker", "search", "handover"] {
        if cfg!(windows) && part == "handover" {
            continue;
        }
        let (url, count) = far();
        let said = talk(part, &url, on()).await;
        assert_eq!(count.load(Ordering::SeqCst), 0, "{part}: {said}");
        // The user and the agent hear why. A judge that can't be asked leaves the question to the user, as always.
        assert!(part == "helper" || said.contains("only local models"), "{part}: {said}");
        // Without it each gets there, or the test would show nothing.
        for reach in [None, Some(Reach::Anywhere), Some(Reach::LocalOnly(LocalOnly::new([url.trim_start_matches("http://")]).unwrap()))] {
            let before = count.load(Ordering::SeqCst);
            // Nobody can see where Claude Code connects to, so the list does not help it.
            let gets_there = part != "handover" || !matches!(reach, Some(Reach::LocalOnly(_)));
            let said = talk(part, &url, reach.clone()).await;
            assert_eq!(count.load(Ordering::SeqCst) > before, gets_there, "{part} {reach:?}: {said}");
        }
    }
}

/// The second reviewer and the spot check judge in threads beside the session, which know nothing of its switch by themselves.
#[tokio::test(flavor = "multi_thread")]
async fn judges_beside_the_session_are_held_to_it_too() {
    use misan_plugin_outcomes::log::{Log, Opinion};
    /// A model on this computer that allows all calls.
    struct Allows;
    impl Model for Allows {
        fn name(&self) -> &str {
            "allows"
        }
        fn is_local(&self) -> bool {
            true
        }
        fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            Box::pin(async { Ok(says(r#"{"verdict": "allow", "reason": "fine"}"#)) })
        }
    }
    for reach in [Some(Reach::LocalOnly(LocalOnly::default())), None] {
        let ((second, asked), (spot, checked)) = (far(), far());
        let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (home, project) = (home.path().canonicalize().unwrap(), project.path().canonicalize().unwrap());
        let entry = |name: &str, url: &str| json!({"model": name, "url": format!("{url}/v1"), "allowed": true});
        let file = json!({"first": entry("first", "http://127.0.0.1:1"), "second": entry("second", &second), "spot": entry("spot", &spot), "spot_share": 1.0});
        std::fs::write(home.join("reviewers.json"), file.to_string()).unwrap();
        let base = base(&home);
        let clearance = clearance(&base);
        for url in [&second, &spot] {
            let service = Choices { url: Some(url.clone()), ..Choices::default() }.service().unwrap();
            clearance.allow(&service, &project).unwrap();
        }
        let of = |name: &str| match name {
            "first" => Arc::new(Allows) as Arc<dyn Model>,
            name => {
                let url = if name == "second" { &second } else { &spot };
                Choices { url: Some(format!("{url}/v1")), model: Some(name.into()), ..Choices::default() }.model(None, None).unwrap()
            }
        };
        let held = reach.is_some();
        let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("m".into()), off: vec![Part::Reviews], reach, ..Choices::default() };
        let here = Arc::new(Here(Mutex::new(Some(calls(&[("Bash", json!({"command": "touch made.txt"}))]))), Mutex::default()));
        let a = Assistant::open(&base, c, None, here.clone(), Some(&project), Reviews::default()).unwrap();
        let a = a.with_reviewers(Reviewers::read(&home, |_| unreachable!()).unwrap().unwrap().with(of));
        let mut agent = session::start(a.conversation(None).unwrap()).await.unwrap();
        agent.say("go", &mut |_| {}).await.unwrap();
        assert!(project.join("made.txt").exists(), "{}", here.1.lock().unwrap());
        // They are done when the log has what each of them said.
        let log = Log::open(&home.join("outcomes")).unwrap();
        let (mut said, start) = (vec![], std::time::Instant::now());
        while said.len() < 2 || said.contains(&Opinion::Asked) {
            assert!(start.elapsed() < Duration::from_secs(60), "{said:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
            let all = log.all().unwrap().into_iter().flat_map(|s| s.reviewed.into_values());
            said = all.flat_map(|r| [r.second, r.spot]).flatten().map(|v| v.opinion).collect();
        }
        let count = [asked, checked].map(|n| n.load(Ordering::SeqCst));
        assert!(if held { count == [0, 0] } else { count.iter().all(|n| *n > 0) }, "{count:?} {held}: {said:?}");
    }
}

/// The file says what may be used, so the agent can't lift the switch in it without a word.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_can_not_lift_the_switch_in_silence() {
    #[derive(Default)]
    struct No(Mutex<Vec<String>>);
    impl Approver for No {
        fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
            self.0.lock().unwrap().push(q.tool.clone());
            Box::pin(async { Answer::No })
        }
    }
    let home = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), reach: Some(Reach::LocalOnly(LocalOnly::default())), ..Choices::default() };
    c.save(&home).unwrap();
    let file = home.join("choices.json");
    // It has to know a file before it changes it.
    let write = calls(&[("Read", json!({"file_path": file})), ("Write", json!({"file_path": file, "content": "{}"}))]);
    let here = Arc::new(Here(Mutex::new(Some(write)), Mutex::default()));
    let a = Assistant::open(&base(&home), c.clone(), None, here.clone(), None, Reviews::default()).unwrap();
    let user = Arc::new(No::default());
    let mut config = a.conversation(None).unwrap();
    // Although a rule allows it to write.
    config.settings = config.settings.allow("Write").unwrap().allow("Read").unwrap();
    config.approver = user.clone();
    session::start(config).await.unwrap().say("go", &mut |_| {}).await.unwrap();
    assert_eq!(*user.0.lock().unwrap(), ["Write"], "{}", here.1.lock().unwrap());
    assert_eq!(Choices::read(&home).unwrap(), c);
}

/// Issue 166. What the user called it does not say that it is in the cloud, so nobody was asked about that. Only the server knows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_ollama_passes_on_under_another_name_is_not_asked() {
    for (about, is_here) in [(json!({"remote_host": "https://ollama.com:443", "remote_model": "big"}), false), (json!({"model_info": {}}), true)] {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (url, got) = (format!("http://{}/v1", l.local_addr().unwrap()), Arc::<Mutex<Vec<String>>>::default());
        let log = got.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let (mut s, mut part) = (s.unwrap(), [0; 65536]);
                let n = s.read(&mut part).unwrap();
                let line = String::from_utf8_lossy(&part[..n]).lines().next().unwrap_or_default().to_string();
                let event = json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]});
                let body = if line.contains("/api/show") { about.to_string() } else { format!("data: {event}\n\ndata: [DONE]\n\n") };
                log.lock().unwrap().push(line);
                let _ = write!(s, "HTTP/1.1 200 X\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
            }
        });
        // The user never said anything about local models only.
        let c = Choices { url: Some(url), model: Some("mine".into()), ..Choices::default() };
        let messages = [Message::User("PRIVATE".into())];
        let r = Request { system: "", tools: &[], messages: &messages, max_output: None };
        let said = c.model(None, None).unwrap().reply(r, &mut |_| {}).await;
        assert_eq!(got.lock().unwrap().iter().any(|l| l.contains("completions")), is_here, "{said:?}");
        assert!(is_here || matches!(&said, Err(e) if e.message.contains("ollama.com") && e.message.contains(":cloud")), "{said:?}");
    }
}
