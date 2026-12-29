//! Sessions when the database goes away: its server is killed, the line to it breaks off, or another program wants the same one.

mod common;
use common::*;
use futures::future::BoxFuture;
use misan_database::testing::{self, Own};
use misan_database::Place;
use misan_harness::agent::{Ended, Event, Listener};
use misan_harness::guard::Job;
use misan_harness::model::*;
use misan_harness::plugin::{Called, Hooks, Look, Plugin, Registry, Then};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde_json::{json, Value};
use std::io::{self, BufRead, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn config(root: &Path, store: Store, model: Arc<dyn Model>, resume: Option<&str>) -> Config {
    let mut c = Config::new(model, Settings::new(root).unwrap().allow("Write").unwrap(), Arc::new(Script::default()));
    c.skills.clear();
    c.options = no_retries();
    c.store = Some(store);
    c.resume = resume.map(String::from);
    c
}

fn project(dir: &tempfile::TempDir) -> PathBuf {
    let root = dir.path().join("p");
    std::fs::create_dir(&root).unwrap();
    root
}

/// Kills the server at each step, and keeps its files as they were then.
struct Kills {
    own: Arc<Own>,
    copies: Arc<Mutex<Vec<(&'static str, Own)>>>,
}

impl Kills {
    fn again(&self) -> Kills {
        Kills { own: self.own.clone(), copies: self.copies.clone() }
    }
    fn kill(&self, when: &'static str) {
        let mut copies = self.copies.lock().unwrap();
        let copy = self.own.kill_and_copy(&format!("copy{}", copies.len()));
        copies.push((when, copy));
    }
}

impl Hooks for Kills {
    fn before_run<'a>(&'a self, _: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        self.kill("before a call runs");
        Box::pin(async { Ok(()) })
    }
    fn after_call<'a>(&'a self, _: &'a Called<'a>) -> BoxFuture<'a, Then> {
        self.kill("after a call");
        Box::pin(async { Then::GoOn })
    }
    fn turn_ending<'a>(&'a self, _: &'a misan_harness::plugin::Ending<'a>) -> BoxFuture<'a, Option<String>> {
        self.kill("at the end");
        Box::pin(async { None })
    }
}

/// A tool during which the server is killed.
struct Click(Spec, Kills);

impl Tool for Click {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        let kills = self.1.again();
        Box::pin(async move {
            kills.kill("while a call runs");
            Output::ok("clicked")
        })
    }
}

impl Plugin for Kills {
    fn name(&self) -> &str {
        "kills"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.hooks(self.again());
        to.tool(Click(Spec::new("Click", "Clicks.", json!({"type": "object"})), self.again()));
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_goes_on_though_the_server_is_killed_at_any_step_and_nothing_is_lost_or_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let (root, folder) = (project(&dir), dir.path().join("store"));
    let kills = Kills { own: Arc::new(Own::new("at-any-step")), copies: Arc::default() };
    let store = Store::in_database(&folder, kills.own.place()).unwrap();
    let write = |n: &str| ("Write", json!({"file_path": root.join(n), "content": "x"}));
    let model = Arc::new(Fake::default());
    *model.replies.lock().unwrap() =
        vec![calls(&[write("a"), write("b")]), calls(&[write("c"), ("Click", json!({}))]), says("all done")];
    let mut c = config(&root, store.clone(), model, None);
    c.plugins.push(Arc::new(kills.again()));
    let mut a = session::start(c).await.unwrap();
    assert_eq!(a.say("write them", &mut |_| {}).await.unwrap(), Ended::Answer("all done".into()));
    assert_eq!(a.is_saved(), Some(true));
    let now = format!("{:?}", a.messages());
    drop(a);
    let id = store.list(&Which::default()).unwrap().remove(0).id;
    let resumed = session::start(config(&root, store.clone(), Arc::new(Fake::default()), Some(&id))).await.unwrap();
    assert_eq!(format!("{:?}", resumed.messages()), now, "each once");
    drop((resumed, store));

    let copies = std::mem::take(&mut *kills.copies.lock().unwrap());
    assert!(copies.len() >= 8, "{:?}", copies.iter().map(|c| c.0).collect::<Vec<_>>());
    let files = std::fs::read_dir(&root).unwrap().count();
    // Side by side, since each needs a server of its own.
    let all = copies.into_iter().enumerate().map(|(i, (when, mut copy))| {
        let (root, folder, id) = (root.clone(), dir.path().join(format!("store{i}")), id.clone());
        tokio::spawn(async move {
            copy.start();
            let model = Arc::new(Fake { replies: Mutex::new(vec![says("on it")]), ..Fake::default() });
            let store = Store::in_database(&folder, copy.place()).unwrap();
            let mut a = session::start(config(&root, store, model.clone(), Some(&id))).await.unwrap();
            assert_eq!(a.say("go on", &mut |_| {}).await.unwrap(), Ended::Answer("on it".into()), "{when}");
            let sent = model.sent.lock().unwrap().pop().unwrap();
            check_order(&sent);
            let told = format!("{sent:?}");
            assert_eq!(told.matches("User(\"write them\")").count(), 1, "{told}");
            assert!(told.contains("This session goes on"), "{told}");
            assert_eq!(when == "while a call runs", told.contains("Check what it did"), "{when}: {told}");
        })
    });
    for done in all.collect::<Vec<_>>() {
        done.await.unwrap();
    }
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), files, "nothing runs by itself");
}

/// A line to the server that can be cut.
struct Wire {
    port: u16,
    state: Arc<Mutex<(bool, Vec<TcpStream>)>>,
}

impl Wire {
    fn to(server: u16) -> Wire {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new((true, vec![])));
        let theirs = state.clone();
        std::thread::spawn(move || {
            for near in listener.incoming().map_while(Result::ok) {
                let mut state = theirs.lock().unwrap();
                if !state.0 {
                    continue;
                }
                let far = TcpStream::connect(("127.0.0.1", server)).unwrap();
                for (from, to) in [(&near, &far), (&far, &near)] {
                    let (mut from, mut to) = (from.try_clone().unwrap(), to.try_clone().unwrap());
                    std::thread::spawn(move || {
                        let mut bytes = [0; 8192];
                        while let Ok(n @ 1..) = from.read(&mut bytes) {
                            if to.write_all(&bytes[..n]).is_err() {
                                break;
                            }
                        }
                        let _ = to.shutdown(Shutdown::Both);
                    });
                }
                state.1.extend([near, far]);
            }
        });
        Wire { port, state }
    }
    fn cut(&self) {
        let mut state = self.state.lock().unwrap();
        state.0 = false;
        for s in state.1.drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
    fn mend(&self) {
        self.state.lock().unwrap().0 = true;
    }
}

/// Cuts the line before one of its replies, and counts the requests.
struct Cuts {
    model: Arc<Fake>,
    wire: Arc<Wire>,
    at: usize,
}

impl Model for Cuts {
    fn name(&self) -> &str {
        "cuts"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        if self.model.sent.lock().unwrap().len() + 1 == self.at {
            self.wire.cut();
        }
        self.model.reply(r, heard)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_paid_request_without_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(&dir);
    let own = Own::new("no-line");
    let wire = Arc::new(Wire::to(own.port()));
    let store = Store::in_database(&dir.path().join("store"), Place::named(&own.address(wire.port)).unwrap()).unwrap();
    let write = ("Write", json!({"file_path": root.join("a"), "content": "x"}));
    let replies = vec![says("1"), says("2"), calls(&[write]), says("3")];
    let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
    let events = Arc::new(Mutex::new(vec![]));
    let to = events.clone();
    let mut c = config(&root, store.clone(), Arc::new(Cuts { model: model.clone(), wire: wire.clone(), at: 3 }), None);
    c.options.events = Some(Listener::new(move |e: &Event| to.lock().unwrap().push(e.clone())));
    let mut a = session::start(c).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    let sent = || model.sent.lock().unwrap().len();
    assert_eq!((sent(), a.is_saved()), (1, Some(true)));

    // Cut before the user says something.
    wire.cut();
    let late = |ms: u64| {
        let (wire, model, file) = (wire.clone(), model.clone(), root.join("a"));
        async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            let was = (model.sent.lock().unwrap().len(), file.exists());
            wire.mend();
            was
        }
    };
    let mut hear = |_: &str| {};
    let (ended, was) = tokio::join!(a.say("two", &mut hear), late(1_500));
    assert_eq!((was, ended.unwrap()), ((1, false), Ended::Answer("2".into())), "0 requests while the line was cut");
    assert_eq!(a.is_saved(), Some(true));
    let told = |n: usize| {
        let events = events.lock().unwrap();
        let all: Vec<_> = events.iter().filter_map(|e| if let Event::NotSaved { why } = e { Some(why.clone()) } else { None }).collect();
        assert!(all.len() == n && all.iter().all(|w| w.contains("can't be reached") && w.contains("once it is back")), "{all:?}");
    };
    told(1);

    // Cut while the model replies. What it wants done waits.
    let (ended, was) = tokio::join!(a.say("three", &mut hear), late(1_500));
    assert_eq!((was, ended.unwrap()), ((3, false), Ended::Answer("3".into())), "no call runs while the line is cut");
    assert!(root.join("a").exists() && a.is_saved() == Some(true));
    told(2);
    let now = format!("{:?}", a.messages());
    drop(a);
    let id = store.list(&Which::default()).unwrap().remove(0).id;
    let resumed = session::start(config(&root, store, Arc::new(Fake::default()), Some(&id))).await.unwrap();
    assert_eq!(format!("{:?}", resumed.messages()), now);
}

/// The store of a folder that a test and the programs it starts share.
fn shared(folder: &Path) -> Store {
    Store::in_database(folder, testing::place(folder)).unwrap()
}

#[tokio::test]
async fn two_programs_can_not_open_one_session() {
    let dir = tempfile::tempdir().unwrap();
    let (root, folder) = (project(&dir), dir.path().join("store"));
    let store = shared(&folder);
    let model = Arc::new(Fake { replies: Mutex::new(vec![says("ok")]), ..Fake::default() });
    let mut a = session::start(config(&root, store.clone(), model, None)).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    drop(a);
    let id = store.list(&Which::default()).unwrap().remove(0).id;
    let start = |_| {
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "a_child_that_opens_a_session", "--ignored", "--nocapture"]);
        c.env("MISAN_TEST_SESSION", &id).env("MISAN_TEST_FOLDER", dir.path());
        c.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().unwrap()
    };
    let mut children: Vec<_> = (0..20).map(start).collect();
    let said = |c: &mut std::process::Child| {
        let lines = io::BufReader::new(c.stdout.take().unwrap()).lines().map_while(Result::ok);
        lines.filter_map(|l| l.split_once("SAYS ").map(|(_, t)| t.to_string())).next().unwrap_or_default()
    };
    let all: Vec<_> = children.iter_mut().map(said).collect();
    let count = |t: &str| all.iter().filter(|s| *s == t).count();
    assert_eq!((count("mine"), count("open somewhere else")), (1, 19), "{all:?}");
    let owner = all.iter().position(|s| s == "mine").unwrap();
    let open = || session::start(config(&root, store.clone(), Arc::new(Fake::default()), Some(&id)));
    assert_eq!(open().await.err().unwrap().kind(), io::ErrorKind::WouldBlock);
    children[owner].kill().unwrap();
    let start = Instant::now();
    while let Err(e) = open().await {
        assert!(e.kind() == io::ErrorKind::WouldBlock && start.elapsed() < Duration::from_secs(5), "{e}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    children.iter_mut().for_each(|c| drop(c.wait()));
}

#[tokio::test]
#[ignore = "started by two_programs_can_not_open_one_session"]
async fn a_child_that_opens_a_session() {
    let Some(dir) = std::env::var_os("MISAN_TEST_FOLDER").map(PathBuf::from) else { return };
    let id = std::env::var("MISAN_TEST_SESSION").unwrap();
    let c = config(&dir.join("p"), shared(&dir.join("store")), Arc::new(Fake::default()), Some(&id));
    match session::start(c).await {
        Ok(_agent) => {
            println!("SAYS mine");
            std::thread::sleep(Duration::from_secs(60));
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => println!("SAYS open somewhere else"),
        Err(e) => println!("SAYS {e}"),
    }
}
