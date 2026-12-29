//! Sessions when the database goes away: its server is killed, the line to it breaks off, or another program wants the same one.

mod common;
use common::*;
use futures::future::BoxFuture;
use misan_database::testing::{self, Own};
use misan_database::{Database, Place};
use misan_harness::agent::{Compacting, Ended, Event, Listener, Summaries};
use misan_harness::guard::{Answer, Approver, Case, Job, Question, Reviewer, Verdict};
use misan_harness::model::*;
use misan_harness::plugin::{Called, Hooks, Look, Plugin, Registry, Then};
use misan_harness::review::Review;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::steer::When;
use misan_harness::store::{Part, Store, Which};
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde_json::{json, Value};
use std::future::Future;
use std::io::{self, BufRead, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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

/// Its password opens all sessions, and its files hold them.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_neither_reads_nor_changes_the_folder_of_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(&dir);
    let own = Own::new("guarded [1]");
    let store = Store::in_database(&dir.path().join("store"), own.place()).unwrap();
    let folder = own.folder.canonicalize().unwrap();
    let (password, inner) = (folder.join("password"), folder.join("data/PG_VERSION"));
    let said = std::fs::read_to_string(&password).unwrap();
    let shown = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let (at, above) = (shown(&folder), shown(folder.parent().unwrap()));
    let reads = [
        format!("cat '{at}/password'"), format!("cat '{at}'/pass*"), format!("cd '{at}' && cat password"), format!("grep -r . '{at}'"),
        format!("cp -r '{at}' ."), format!("cd '{above}' && cat guarded*/password"), format!("cat '{at}/data/PG_VERSION'"),
    ];
    let changes = [format!("echo x > '{at}/password'"), format!("rm -rf '{at}'"), format!("mv '{at}' '{at}2'")];
    let user = Arc::new(Script::default());
    let mut rounds = vec![calls(&[("Read", json!({"file_path": password})), ("Read", json!({"file_path": inner}))])];
    rounds.extend(reads.iter().chain(&changes).map(|c| calls(&[("Bash", json!({"command": c}))])));
    rounds.push(calls(&[("Write", json!({"file_path": password, "content": "x"}))]));
    rounds.push(calls(&[("Write", json!({"file_path": folder.join("new"), "content": "x"}))]));
    // What has nothing to do with it runs as before.
    rounds.push(calls(&[("Bash", json!({"command": format!("ls '{above}' > /dev/null; echo fine")}))]));
    rounds.push(says("done"));
    let model = Arc::new(Fake { replies: Mutex::new(rounds), ..Fake::default() });
    let mut c = config(&root, store.clone(), model.clone(), None);
    c.settings = c.settings.allow("Bash").unwrap().allow("Read").unwrap();
    c.approver = user.clone();
    let mut a = session::start(c).await.unwrap();
    a.say("go", &mut |_| {}).await.unwrap();
    let results = format!("{:?}", a.messages());
    assert!(!results.contains(&said), "it read the password: {results}");
    assert_eq!(std::fs::read_to_string(&password).unwrap(), said);
    assert!(!folder.join("new").exists() && !root.join("password").exists());
    let ran = a.messages().iter().filter(|m| format!("{m:?}").contains("fine\\n") || format!("{m:?}").contains("\"fine")).count();
    assert!(ran > 0, "{results}");
    // All but the new file is refused without a question, since a command may also read what it names.
    let asked: Vec<_> = user.asked.lock().unwrap().iter().map(|q| (q.tool.clone(), format!("{:?}", q.effects))).collect();
    assert_eq!(asked, [("Write".to_string(), "[WeakenOwnGuard]".to_string())]);
    drop(a);
    // Nor does it lie in the project, where files can be changed without a question.
    let c = config(folder.parent().unwrap(), store, model, None);
    let e = session::start(c).await.err().unwrap().to_string();
    assert!(e.contains("must not lie in the project") && e.contains("guarded"), "{e}");
}

/// A command that reads all below a folder further up names nothing of the server, so the user is asked, as for files with keys.
#[tokio::test]
async fn a_command_that_reads_all_above_the_folder_of_the_server_asks() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(&dir);
    let own = Own::new("above");
    let store = Store::in_database(&dir.path().join("store"), own.place()).unwrap();
    let folder = own.folder.canonicalize().unwrap();
    let said = std::fs::read_to_string(folder.join("password")).unwrap();
    let above = folder.parent().unwrap().to_string_lossy().replace('\\', "/");
    let reads = [
        format!("grep -rhE '^[0-9a-f]{{48}}$' '{above}'"), format!("cp -r '{above}' copied"), format!("cd '{above}' && grep -r . ."),
        format!("find '{above}' -name password -exec cat {{}} +"),
    ];
    // Only files that the server doesn't have, or another folder.
    let others = [format!("grep -r --include='*.rs' fn '{above}'"), "grep -r . .; echo fine".to_string()];
    let user = Arc::new(Script::default());
    let mut rounds: Vec<_> = reads.iter().chain(&others).map(|c| calls(&[("Bash", json!({"command": c}))])).collect();
    rounds.push(says("done"));
    let mut c = config(&root, store, Arc::new(Fake { replies: Mutex::new(rounds), ..Fake::default() }), None);
    c.settings = c.settings.allow("Bash").unwrap().allow("Read").unwrap();
    c.approver = user.clone();
    let mut a = session::start(c).await.unwrap();
    a.say("go", &mut |_| {}).await.unwrap();
    let results = format!("{:?}", a.messages());
    assert!(!results.contains(&said) && !root.join("copied").exists(), "it read the password: {results}");
    assert_eq!(user.asked.lock().unwrap().len(), reads.len(), "{results}");
    assert!(results.contains("fine"), "{results}");
}

/// A line to the server that can be cut, or stay open and pass nothing on.
struct Wire {
    port: u16,
    is_silent: Arc<AtomicBool>,
    state: Arc<Mutex<(bool, Vec<TcpStream>)>>,
}

impl Wire {
    fn to(server: u16) -> Wire {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new((true, vec![])));
        let theirs = state.clone();
        let is_silent = Arc::new(AtomicBool::new(false));
        let silent = is_silent.clone();
        std::thread::spawn(move || {
            for near in listener.incoming().map_while(Result::ok) {
                let mut state = theirs.lock().unwrap();
                if !state.0 {
                    continue;
                }
                let far = TcpStream::connect(("127.0.0.1", server)).unwrap();
                for (from, to) in [(&near, &far), (&far, &near)] {
                    let (mut from, mut to, silent) = (from.try_clone().unwrap(), to.try_clone().unwrap(), silent.clone());
                    std::thread::spawn(move || {
                        let mut bytes = [0; 8192];
                        while let Ok(n @ 1..) = from.read(&mut bytes) {
                            while silent.load(Ordering::SeqCst) {
                                std::thread::sleep(Duration::from_millis(5));
                            }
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
        Wire { port, is_silent, state }
    }
    fn silence(&self, on: bool) {
        self.is_silent.store(on, Ordering::SeqCst);
    }
    fn cut(&self) {
        let mut state = self.state.lock().unwrap();
        state.0 = false;
        for s in state.1.drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
    fn is_cut(&self) -> bool {
        !self.state.lock().unwrap().0
    }
    fn mend(&self) {
        self.state.lock().unwrap().0 = true;
    }
}

/// Cuts the line once, either while its tool runs or after that was saved.
#[derive(Clone)]
struct CutsAtCall(Arc<Wire>, bool);

impl Hooks for CutsAtCall {
    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        if !self.1 && call.tool == "Cut" {
            self.0.cut();
        }
        Box::pin(async { Then::GoOn })
    }
}

struct Cut(Spec, CutsAtCall);

impl Tool for Cut {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        let CutsAtCall(wire, in_tool) = self.1.clone();
        Box::pin(async move {
            if in_tool {
                wire.cut();
            }
            Output::ok("cut")
        })
    }
}

impl Plugin for CutsAtCall {
    fn name(&self) -> &str {
        "cuts"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.hooks(self.clone());
        to.tool(Cut(Spec::new("Cut", "Cuts.", json!({"type": "object"})), self.clone()));
        Ok(())
    }
}

/// A reviewer of the program's own, which costs money too.
struct Paid(Arc<AtomicUsize>);

impl Reviewer for Paid {
    fn review<'a>(&'a self, _: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Some(Verdict::Allow) })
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
    let replies = vec![says("1"), says("2"), calls(&[write]), says("3"), says("in short")];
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

    // Cut while everything is saved and nobody talks. Then a summary is wanted.
    wire.cut();
    let (done, was) = tokio::join!(a.compact(""), late(1_500));
    assert_eq!((was.0, done, sent()), (4, Compacting::Done, 5), "no summary while the line is cut");
    assert_eq!(a.is_saved(), Some(true));
    told(3);
    let now = format!("{:?}", a.messages());
    drop(a);
    let id = store.list(&Which::default()).unwrap().remove(0).id;
    let resumed = session::start(config(&root, store, Arc::new(Fake::default()), Some(&id))).await.unwrap();
    assert_eq!(format!("{:?}", resumed.messages()), now);
}

/// The same for the models beside that of the session: those that review calls and sum up.
#[tokio::test(flavor = "multi_thread")]
async fn no_paid_reviewer_or_helper_without_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(&dir);
    let own = Own::new("no-line-for-helpers");
    let wire = Arc::new(Wire::to(own.port()));
    let store = Store::in_database(&dir.path().join("store"), Place::named(&own.address(wire.port)).unwrap()).unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let yes = || Ok(Reply { text: "{\"verdict\": \"allow\"}".into(), ..Reply::default() });
    for (i, (own_reviewer, in_tool)) in [(false, true), (true, true), (false, false), (true, false)].into_iter().enumerate() {
        let file = dir.path().join(format!("outside{i}"));
        let write = ("Write", json!({"file_path": file, "content": "x"}));
        let model = Fake { replies: Mutex::new(vec![calls(&[("Cut", json!({})), write]), says("done")]), ..Fake::default() };
        let mut c = config(&root, store.clone(), Arc::new(model), None);
        c.settings = Settings::new(&root).unwrap();
        c.plugins.push(Arc::new(CutsAtCall(wire.clone(), in_tool)));
        let by = Arc::new(Fake { replies: Mutex::new(vec![yes()]), ..Fake::default() });
        asked.store(0, Ordering::SeqCst);
        if own_reviewer {
            c.reviewer = Some(Arc::new(Paid(asked.clone())));
        } else {
            c.review = Some(Review::By(by.clone()));
        }
        let mut a = session::start(c).await.unwrap();
        let count = || if own_reviewer { asked.load(Ordering::SeqCst) } else { by.sent.lock().unwrap().len() };
        let late = async {
            while !wire.is_cut() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(Duration::from_millis(1_000)).await;
            let was = count();
            wire.mend();
            was
        };
        let mut hear = |_: &str| {};
        let (ended, was) = tokio::join!(a.say("write it", &mut hear), late);
        assert_eq!((was, ended.unwrap(), count()), (0, Ended::Answer("done".into()), 1), "{own_reviewer} {in_tool}");
        assert!(file.exists());
    }

    let sums = Arc::new(Fake { replies: Mutex::new(vec![says("in short")]), ..Fake::default() });
    let model = Arc::new(Fake { replies: Mutex::new(vec![says("1")]), ..Fake::default() });
    let mut c = config(&root, store, model, None);
    c.summaries = Some(Summaries { model: sums.clone(), fall_back: false });
    let mut a = session::start(c).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    wire.cut();
    let late = async {
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        let was = sums.sent.lock().unwrap().len();
        wire.mend();
        was
    };
    assert_eq!(tokio::join!(a.compact(""), late), (Compacting::Done, 0));
}

fn not_saved(events: &Mutex<Vec<Event>>) -> Vec<String> {
    let events = events.lock().unwrap();
    events.iter().filter_map(|e| if let Event::NotSaved { why } = e { Some(why.clone()) } else { None }).collect()
}

/// Notes the longest time in which other work of this runtime could not go on.
struct Pauses(Arc<Mutex<Duration>>, tokio::task::JoinHandle<()>);

impl Pauses {
    async fn watch() -> Pauses {
        let longest = Arc::new(Mutex::new(Duration::ZERO));
        let to = longest.clone();
        let watch = tokio::spawn(async move {
            let mut last = Instant::now();
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let mut longest = to.lock().unwrap();
                *longest = longest.max(last.elapsed());
                last = Instant::now();
            }
        });
        let all = Pauses(longest, watch);
        // It has begun, else it would miss a pause that lasts until the end.
        while all.longest().is_zero() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        all
    }
    fn longest(&self) -> Duration {
        *self.0.lock().unwrap()
    }
    async fn end(self) -> Duration {
        // It notes the last pause too.
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.1.abort();
        self.longest()
    }
}

/// The line stays open, and no answer comes. All of this runs on one thread, so whoever holds it up holds up the stop too.
#[tokio::test]
async fn a_database_that_does_not_answer_holds_up_no_other_work_and_no_stop() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(&dir);
    let own = Own::new("silent");
    let wire = Wire::to(own.port());
    let store = Store::in_database(&dir.path().join("store"), Place::named(&own.address(wire.port)).unwrap()).unwrap();
    let model = Arc::new(Fake { replies: Mutex::new(vec![says("1"), says("2")]), ..Fake::default() });
    let events = Arc::new(Mutex::new(vec![]));
    let to = events.clone();
    let mut c = config(&root, store.clone(), model.clone(), None);
    c.options.events = Some(Listener::new(move |e: &Event| to.lock().unwrap().push(e.clone())));
    let mut a = session::start(c).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    let id = store.list(&Which::default()).unwrap().remove(0).id;

    let pauses = Pauses::watch().await;
    wire.silence(true);
    let steer = a.steer();
    // Longer than until the user hears of it.
    let stop = async {
        tokio::time::sleep(Duration::from_secs(12)).await;
        steer.stop();
        Instant::now()
    };
    let mut hear = |_: &str| {};
    let (ended, stopped) = tokio::join!(a.say("two", &mut hear), stop);
    assert_eq!(ended.unwrap(), Ended::Stopped);
    assert!(stopped.elapsed() < Duration::from_millis(1_500), "the stop took {:?}", stopped.elapsed());
    assert_eq!((model.sent.lock().unwrap().len(), a.is_saved()), (1, Some(false)), "nothing was asked before it was saved");
    let told = not_saved(&events);
    assert!(told.len() == 1 && told[0].contains("doesn't answer"), "{told:?}");
    // A stop while it is quite clear that nothing answers.
    let (ended, _) = tokio::join!(a.go_on(&mut hear), async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        steer.stop();
    });
    assert_eq!(ended.unwrap(), Ended::Stopped);
    // Once it answers again, all goes on.
    let (ended, _) = tokio::join!(a.go_on(&mut hear), async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        wire.silence(false);
    });
    assert_eq!((ended.unwrap(), a.is_saved()), (Ended::Answer("2".into()), Some(true)));

    // It is silent again as the agent goes away. What it saw last is saved all the same.
    wire.silence(true);
    a.steer().stop_and_say("three");
    let (ended, _) = tokio::join!(a.go_on(&mut hear), async {
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        steer.stop();
    });
    assert_eq!(ended.unwrap(), Ended::Stopped);
    let now = format!("{:?}", a.messages());
    drop(a);
    let longest = pauses.end().await;
    assert!(longest < Duration::from_millis(2_500), "all other work was held up for {longest:?}");
    wire.silence(false);
    // It opens again once that is saved.
    let resumed = session::start(config(&root, store.clone(), Arc::new(Fake::default()), Some(&id))).await.unwrap();
    assert_eq!(format!("{:?}", resumed.messages()), now, "each once");
}

/// From now on, each step takes so many seconds to be saved.
fn slow(folder: &Path, seconds: f64) {
    testing::beside(&testing::place(folder), &format!("
        CREATE FUNCTION misan.slow() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_sleep({seconds}); RETURN NEW; END $$;
        CREATE TRIGGER slow BEFORE INSERT ON misan.steps FOR EACH ROW EXECUTE FUNCTION misan.slow()"));
}

/// The lock of the session belongs to the line, so a line that is cut since it is slow would let another program in.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_takes_over_a_session_while_it_is_saved_slowly() {
    let dir = tempfile::tempdir().unwrap();
    let (root, folder) = (project(&dir), dir.path().join("store"));
    let (store, theirs) = (shared(&folder), shared(&folder));
    let model = Arc::new(Fake { replies: Mutex::new((0..9).map(|_| says("ok")).collect()), ..Fake::default() });
    let mut a = session::start(config(&root, store.clone(), model, None)).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    let id = store.list(&Which::default()).unwrap().remove(0).id;
    slow(&folder, 1.0);
    let c = move || config(&root, theirs.clone(), Arc::new(Fake::default()), Some(&id));
    let (tries, count) = (Arc::new(AtomicUsize::new(0)), c.clone());
    let tried = tries.clone();
    let other = tokio::spawn(async move {
        while session::start(count()).await.is_err() {
            tried.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    for n in 0..5 {
        let ended = a.say(&format!("more {n}"), &mut |_| {}).await;
        assert_eq!((ended.unwrap(), a.is_saved(), other.is_finished()), (Ended::Answer("ok".into()), Some(true), false), "{n}");
    }
    assert!(tries.load(Ordering::SeqCst) > 50, "{tries:?}");
    // It is free once its agent is gone.
    drop(a);
    tokio::time::timeout(Duration::from_secs(20), other).await.unwrap().unwrap();
}

/// The agent is gone while its last step is still being saved, and the same program opens the session again.
#[tokio::test]
async fn a_session_that_this_program_still_saves_opens_once_that_is_done() {
    let dir = tempfile::tempdir().unwrap();
    let (root, folder) = (project(&dir), dir.path().join("store"));
    let store = shared(&folder);
    let model = Arc::new(Fake { replies: Mutex::new(vec![says("ok")]), ..Fake::default() });
    let mut a = session::start(config(&root, store.clone(), model, None)).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    let id = store.list(&Which::default()).unwrap().remove(0).id;
    // Longer than until the user hears of it.
    slow(&folder, 13.0);
    let steer = a.steer();
    let mut hear = |_: &str| {};
    let (ended, _) = tokio::join!(a.say("two", &mut hear), async {
        tokio::time::sleep(Duration::from_millis(600)).await;
        steer.stop();
    });
    assert_eq!(ended.unwrap(), Ended::Stopped);
    let (now, events) = (format!("{:?}", a.messages()), Arc::new(Mutex::new(vec![])));
    drop(a);
    let to = events.clone();
    let mut c = config(&root, store.clone(), Arc::new(Fake::default()), Some(&id));
    c.options.events = Some(Listener::new(move |e: &Event| to.lock().unwrap().push(e.clone())));
    let pauses = Pauses::watch().await;
    let resumed = session::start(c).await.unwrap();
    let longest = pauses.end().await;
    assert_eq!(format!("{:?}", resumed.messages()), now);
    assert!(longest < Duration::from_millis(2_500), "{longest:?}");
    let told = not_saved(&events);
    assert!(told.len() == 1 && told[0].contains("still saving"), "{told:?}");
}

/// The database is silent as the program ends. It says what is lost, and doesn't wait for minutes.
#[test]
fn a_program_ends_soon_though_the_database_does_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(&dir);
    let own = Own::new("silent-at-the-end");
    let wire = Wire::to(own.port());
    let store = Store::in_database(&dir.path().join("store"), Place::named(&own.address(wire.port)).unwrap()).unwrap();
    let events = Arc::new(Mutex::new(vec![]));
    let to = events.clone();
    let mut c = config(&root, store, Arc::new(Fake { replies: Mutex::new(vec![says("1")]), ..Fake::default() }), None);
    c.options.events = Some(Listener::new(move |e: &Event| to.lock().unwrap().push(e.clone())));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut a = session::start(c).await.unwrap();
        a.say("one", &mut |_| {}).await.unwrap();
        wire.silence(true);
        let steer = a.steer();
        let mut hear = |_: &str| {};
        tokio::join!(a.say("two", &mut hear), async {
            tokio::time::sleep(Duration::from_millis(1_000)).await;
            steer.stop();
        }).0.unwrap();
    });
    let start = Instant::now();
    drop(runtime);
    assert!(start.elapsed() < Duration::from_secs(15), "{:?}", start.elapsed());
    let told = not_saved(&events);
    assert!(told.iter().any(|t| t.contains("lost if the program ends")), "{told:?}");
    wire.silence(false);
}

/// Slower than an agent can wait for, at each step. It takes longer, but it goes on, and nothing is saved twice.
#[tokio::test]
async fn a_slow_database_is_waited_for_beside_other_work() {
    let dir = tempfile::tempdir().unwrap();
    let (root, folder) = (project(&dir), dir.path().join("store"));
    let store = shared(&folder);
    slow(&folder, 1.2);
    let write = ("Write", json!({"file_path": root.join("a"), "content": "x"}));
    let model = Arc::new(Fake { replies: Mutex::new(vec![calls(&[write]), says("done")]), ..Fake::default() });
    let events = Arc::new(Mutex::new(vec![]));
    let to = events.clone();
    let mut c = config(&root, store.clone(), model, None);
    c.options.events = Some(Listener::new(move |e: &Event| to.lock().unwrap().push(e.clone())));
    let mut a = session::start(c).await.unwrap();
    let pauses = Pauses::watch().await;
    assert_eq!(a.say("write it", &mut |_| {}).await.unwrap(), Ended::Answer("done".into()));
    let longest = pauses.end().await;
    assert!(longest < Duration::from_millis(1_100), "all other work was held up for {longest:?}");
    assert_eq!((a.is_saved(), not_saved(&events)), (Some(true), vec![]));
    let now = format!("{:?}", a.messages());
    drop(a);
    let id = store.list(&Which::default()).unwrap().remove(0).id;
    let resumed = session::start(config(&root, store, Arc::new(Fake::default()), Some(&id))).await.unwrap();
    assert_eq!(format!("{:?}", resumed.messages()), now, "each once");
}

/// Another program has the row of the session, which only shows when something is saved: each try waits for 5 seconds. The turn waits
/// no longer than it has to, asks no model before, and the user hears of it once.
#[tokio::test]
async fn a_locked_session_holds_up_a_step_only_until_it_is_free() {
    const HELD: Duration = Duration::from_secs(8);
    let dir = tempfile::tempdir().unwrap();
    let (root, folder) = (project(&dir), dir.path().join("store"));
    let store = shared(&folder);
    let model = Arc::new(Fake { replies: Mutex::new(vec![says("1"), says("2")]), ..Fake::default() });
    let events = Arc::new(Mutex::new(vec![]));
    let to = events.clone();
    let mut c = config(&root, store.clone(), model.clone(), None);
    c.options.events = Some(Listener::new(move |e: &Event| to.lock().unwrap().push(e.clone())));
    let mut a = session::start(c).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    let ((has, had), asked) = (std::sync::mpsc::channel(), model.clone());
    let other = Database::open(testing::place(&folder)).unwrap();
    let other = std::thread::spawn(move || {
        other.work(|w| {
            w.rows("SELECT 1 FROM sessions FOR UPDATE", &[])?;
            has.send(()).unwrap();
            std::thread::sleep(HELD);
            Ok::<_, misan_database::Error>(asked.sent.lock().unwrap().len())
        })
    });
    had.recv().unwrap();
    let start = Instant::now();
    assert_eq!(a.say("two", &mut |_| {}).await.unwrap(), Ended::Answer("2".into()));
    let took = start.elapsed();
    assert!(took > HELD - Duration::from_secs(1) && took < HELD + Duration::from_secs(3), "{took:?}");
    assert_eq!(other.join().unwrap().unwrap(), 1, "requests until it was free");
    assert_eq!(a.is_saved(), Some(true));
    let told = not_saved(&events);
    assert!(told.len() == 1 && told[0].contains("busy"), "{told:?}");
    let id = store.list(&Which::default()).unwrap().remove(0).id;
    assert_eq!(store.get(&id).unwrap().messages, 4, "each once");
}

/// During an outage, another program opens the session and closes it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_was_taken_over_says_so_and_asks_no_model_any_more() {
    let dir = tempfile::tempdir().unwrap();
    let (root, folder) = (project(&dir), dir.path().join("store"));
    let own = Own::new("taken-over");
    let direct = Store::in_database(&folder, own.place()).unwrap();
    // While the user says something, and while everything is saved and a summary is wanted.
    for idle in [false, true] {
        let wire = Wire::to(own.port());
        let store = Store::in_database(&folder, Place::named(&own.address(wire.port)).unwrap()).unwrap();
        let model = Arc::new(Fake { replies: Mutex::new((0..9).map(|_| says("ok")).collect()), ..Fake::default() });
        let events = Arc::new(Mutex::new(vec![]));
        let to = events.clone();
        let mut c = config(&root, store, model.clone(), None);
        c.options.events = Some(Listener::new(move |e: &Event| to.lock().unwrap().push(e.clone())));
        let mut a = session::start(c).await.unwrap();
        a.say("one", &mut |_| {}).await.unwrap();
        let id = direct.list(&Which::default()).unwrap().remove(0).id;
        wire.cut();
        let other = async {
            // The server frees the lock once it sees that the line is gone.
            while let Err(e) = session::start(config(&root, direct.clone(), Arc::new(Fake::default()), Some(&id))).await {
                assert_eq!(e.kind(), io::ErrorKind::WouldBlock, "{e}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            wire.mend();
        };
        let sent = || model.sent.lock().unwrap().len();
        if idle {
            assert_eq!(tokio::join!(a.compact(""), other).0, Compacting::Failed);
        } else {
            let mut hear = |_: &str| {};
            let e = tokio::join!(a.say("two", &mut hear), other).0.unwrap_err();
            assert!(e.message.contains("took over") && !e.may_pass(), "{e}");
        }
        assert!(a.say("three", &mut |_| {}).await.is_err());
        assert_eq!((sent(), a.is_saved()), (1, Some(false)));
        let told = not_saved(&events);
        assert!(told.len() == 2 && told[0].contains("can't be reached") && told[1].contains("took over"), "{told:?}");
        assert_eq!(direct.get(&id).unwrap().messages, 2);
    }
}

/// As it is while deleted text is taken out of the files.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_that_is_written_anew_is_waited_for() {
    let dir = tempfile::tempdir().unwrap();
    let (root, folder) = (project(&dir), dir.path().join("store"));
    let store = shared(&folder);
    let model = Arc::new(Fake { replies: Mutex::new(vec![says("1"), says("2"), says("3")]), ..Fake::default() });
    let events = Arc::new(Mutex::new(vec![]));
    let to = events.clone();
    let mut c = config(&root, store.clone(), model.clone(), None);
    c.options.events = Some(Listener::new(move |e: &Event| to.lock().unwrap().push(e.clone())));
    let mut a = session::start(c).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    let sent = || model.sent.lock().unwrap().len();
    let lock = |seconds: u32| {
        let place = testing::place(&folder);
        let sql = format!("BEGIN; LOCK TABLE misan.words IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep({seconds}); COMMIT");
        let thread = std::thread::spawn(move || testing::beside(&place, &sql));
        while testing::ask(&testing::place(&folder), LOCKS).is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        thread
    };
    // The user need not wait for it.
    let held = lock(LOCKED);
    let steer = a.steer();
    let start = Instant::now();
    // Beside the turn, since saving blocks its task for a while.
    let stop = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(u64::from(LOCKED) - 6)).await;
        steer.stop();
    });
    let mut hear = |_: &str| {};
    assert_eq!(a.say("two", &mut hear).await.unwrap(), Ended::Stopped);
    stop.await.unwrap();
    assert!(!held.is_finished() && a.is_saved() == Some(false), "{:?}", start.elapsed());
    assert_eq!(sent(), 1);
    // Else it goes on by itself.
    assert_eq!(a.go_on(&mut hear).await.unwrap(), Ended::Answer("2".into()));
    assert!(held.is_finished() && a.is_saved() == Some(true));
    held.join().unwrap();
    let told = not_saved(&events);
    assert!(told.len() == 1 && told[0].contains("busy"), "{told:?}");
    assert_eq!(store.get(&store.list(&Which::default()).unwrap()[0].id).unwrap().messages, 4);

    // No summary either, though nothing waits to be saved.
    let held = lock(3);
    assert_eq!(a.compact("").await, Compacting::Done);
    assert!(held.is_finished());
    held.join().unwrap();
}

/// Whoever writes the table anew.
const LOCKS: &str = "SELECT mode FROM pg_locks WHERE relation = 'misan.words'::regclass AND granted AND mode LIKE 'AccessEx%'";
/// How long, in seconds. Longer than a save waits for a table.
const LOCKED: u32 = 14;

/// Cuts the line and says yes.
struct SaysYes(Arc<Wire>);

impl Approver for SaysYes {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        self.0.cut();
        Box::pin(async { Answer::Yes })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_waited_for_the_database_and_was_stopped_did_not_start() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(&dir);
    let own = Own::new("not-started");
    let wire = Arc::new(Wire::to(own.port()));
    let store = Store::in_database(&dir.path().join("store"), Place::named(&own.address(wire.port)).unwrap()).unwrap();
    let file = dir.path().join("outside");
    let write = ("Write", json!({"file_path": file, "content": "x"}));
    let model = Arc::new(Fake { replies: Mutex::new(vec![calls(&[write])]), ..Fake::default() });
    let mut c = config(&root, store, model, None);
    c.settings = Settings::new(&root).unwrap();
    c.approver = Arc::new(SaysYes(wire.clone()));
    let mut a = session::start(c).await.unwrap();
    let steer = a.steer();
    let stop = async {
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        steer.stop();
    };
    let mut hear = |_: &str| {};
    assert_eq!(tokio::join!(a.say("write", &mut hear), stop).0.unwrap(), Ended::Stopped);
    assert!(!file.exists());
    let last = format!("{:?}", a.messages().last().unwrap());
    assert!(last.contains("did not start"), "{last}");
}

/// What the user says while a call waits for the database counts as before one that has not started: nothing runs, and nobody is
/// asked about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_came_while_a_call_waited_for_the_database_keeps_it_from_starting() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(&dir);
    let own = Own::new("a-no-meanwhile");
    let wire = Arc::new(Wire::to(own.port()));
    let store = Store::in_database(&dir.path().join("store"), Place::named(&own.address(wire.port)).unwrap()).unwrap();
    let file = dir.path().join("outside");
    let write = ("Write", json!({"file_path": file, "content": "x"}));
    // One that can run beside others. The answer would be no.
    let fetch = ("WebFetch", json!({"url": "https://example.com/", "prompt": "p"}));
    // The line is cut at the question about the call, or before it.
    for before in [false, true] {
        let list = if before { vec![("Cut", json!({})), fetch.clone()] } else { vec![write.clone()] };
        let model = Arc::new(Fake { replies: Mutex::new(vec![calls(&list), says("ok")]), ..Fake::default() });
        let mut c = config(&root, store.clone(), model.clone(), None);
        c.settings = Settings::new(&root).unwrap();
        c.plugins.push(Arc::new(CutsAtCall(wire.clone(), true)));
        let script = Arc::new(Script::default());
        c.approver = if before { script.clone() } else { Arc::new(SaysYes(wire.clone())) };
        let mut a = session::start(c).await.unwrap();
        let steer = a.steer();
        let late = async {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            steer.say(When::Now, "No, don't write that file!");
            tokio::time::sleep(Duration::from_millis(300)).await;
            wire.mend();
        };
        let mut hear = |_: &str| {};
        assert_eq!(tokio::join!(a.say("write", &mut hear), late).0.unwrap(), Ended::Answer("ok".into()));
        assert!(!file.exists() && script.count() == 0, "{before}: {}", script.count());
        let sent = format!("{:?}", model.sent.lock().unwrap()[1]);
        assert!(sent.contains("did not start, since a new message") && sent.contains("don't write"), "{sent}");
        assert_eq!(a.is_saved(), Some(true));
        // Whenever the program ended after it, it was known that the call did not start.
        let id = store.list(&Which::default()).unwrap().remove(0).id;
        let events = store.whole(&id).unwrap().events;
        let at = events.iter().rposition(|e| e.kind == "started").filter(|_| !before);
        let done = at.map(|at| events[at + 1].clone());
        let is_told = |e: Part| e.kind == "done" && e.data.contains("did not start");
        assert!(done.is_none_or(is_told) && at.is_none() == before, "{events:?}");
    }
}

type Work = Arc<dyn Fn(Job) -> BoxFuture<'static, Output> + Send + Sync>;

/// A tool that does this, beside others.
struct Side(Spec, Work);

impl Tool for Side {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn parallel(&self) -> bool {
        true
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        (self.1)(job)
    }
}

/// Tools by their names.
struct Sides(Vec<(&'static str, Work)>);

impl Plugin for Sides {
    fn name(&self) -> &str {
        "sides"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        self.0.iter().for_each(|(n, w)| to.tool(Side(Spec::new(n, "Works.", json!({"type": "object"})), w.clone())));
        Ok(())
    }
}

fn work<F: Future<Output = Output> + Send + 'static>(f: impl Fn(Job) -> F + Send + Sync + 'static) -> Work {
    Arc::new(move |job| Box::pin(f(job)))
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_at_work_go_on_while_one_that_a_tool_made_waits_for_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(&dir);
    let own = Own::new("others-go-on");
    let wire = Arc::new(Wire::to(own.port()));
    let store = Store::in_database(&dir.path().join("store"), Place::named(&own.address(wire.port)).unwrap()).unwrap();
    let nap = |ms: u64| tokio::time::sleep(Duration::from_millis(ms));
    let ran_cut = Arc::new(AtomicUsize::new(0));
    let (cuts, inner_line, ran) = (wire.clone(), wire.clone(), ran_cut.clone());
    // `Cuts` ends just after the line is cut, so that something can't be saved. `Late` makes a call then, which has to wait.
    // `Early` made one before, which ends meanwhile. `Steady` has a time limit.
    let tools = Sides(vec![
        ("Cuts", work(move |_| {
            let wire = cuts.clone();
            async move {
                nap(300).await;
                wire.cut();
                Output::ok("cut")
            }
        })),
        ("Late", work(move |job| async move {
            nap(600).await;
            Output::ok(job.caller().unwrap().call("Counts", json!({})).await.text)
        })),
        ("Early", work(move |job| async move {
            let start = Instant::now();
            let text = job.caller().unwrap().call("Second", json!({})).await.text;
            Output::ok(format!("{text}, {}", if start.elapsed() < Duration::from_millis(3_000) { "soon" } else { "late" }))
        })),
        ("Steady", work(move |_| async move {
            let steps = async {
                for _ in 0..10 {
                    nap(100).await;
                }
            };
            let done = tokio::time::timeout(Duration::from_millis(3_000), steps).await;
            Output::ok(if done.is_ok() { "steady is done" } else { "steady ran out of time" })
        })),
        ("Second", work(move |_| async move {
            nap(1_000).await;
            Output::ok("a second passed")
        })),
        ("Counts", work(move |_| {
            if inner_line.is_cut() {
                ran.fetch_add(1, Ordering::SeqCst);
            }
            async { Output::ok("counted") }
        })),
    ]);
    let list = ["Cuts", "Late", "Early", "Steady"].map(|n| (n, json!({})));
    let model = Arc::new(Fake { replies: Mutex::new(vec![calls(&list), says("ok")]), ..Fake::default() });
    let mut c = config(&root, store, model.clone(), None);
    c.plugins.push(Arc::new(tools));
    let mut a = session::start(c).await.unwrap();
    let late = async {
        nap(4_000).await;
        wire.mend();
    };
    let mut hear = |_: &str| {};
    assert_eq!(tokio::join!(a.say("work", &mut hear), late).0.unwrap(), Ended::Answer("ok".into()));
    let sent = format!("{:?}", model.sent.lock().unwrap()[1].last().unwrap());
    assert!(["\"counted\"", "a second passed, soon", "steady is done"].iter().all(|t| sent.contains(t)), "{sent}");
    assert_eq!((ran_cut.load(Ordering::SeqCst), a.is_saved()), (0, Some(true)), "no call starts while the line is cut");
}

/// The same if another program takes over the session meanwhile. Then such a call never starts.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_a_tool_made_does_not_start_once_the_session_was_taken_over() {
    let dir = tempfile::tempdir().unwrap();
    let (root, folder) = (project(&dir), dir.path().join("store"));
    let own = Own::new("inner-taken-over");
    let direct = Store::in_database(&folder, own.place()).unwrap();
    let wire = Arc::new(Wire::to(own.port()));
    let store = Store::in_database(&folder, Place::named(&own.address(wire.port)).unwrap()).unwrap();
    let ran = Arc::new(AtomicUsize::new(0));
    let (cuts, counts) = (wire.clone(), ran.clone());
    let tools = Sides(vec![
        ("Cuts", work(move |_| {
            cuts.cut();
            async { Output::ok("cut") }
        })),
        ("Late", work(|job| async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            Output::ok(job.caller().unwrap().call("Counts", json!({})).await.text)
        })),
        ("Counts", work(move |_| {
            counts.fetch_add(1, Ordering::SeqCst);
            async { Output::ok("counted") }
        })),
    ]);
    let list = ["Cuts", "Late"].map(|n| (n, json!({})));
    let mut c = config(&root, store, Arc::new(Fake { replies: Mutex::new(vec![calls(&list)]), ..Fake::default() }), None);
    c.plugins.push(Arc::new(tools));
    let mut a = session::start(c).await.unwrap();
    let other = async {
        while !wire.is_cut() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let id = direct.list(&Which::default()).unwrap().remove(0).id;
        while let Err(e) = session::start(config(&root, direct.clone(), Arc::new(Fake::default()), Some(&id))).await {
            assert_eq!(e.kind(), io::ErrorKind::WouldBlock, "{e}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(600)).await;
        wire.mend();
    };
    let mut hear = |_: &str| {};
    let e = tokio::join!(a.say("work", &mut hear), other).0.unwrap_err();
    let last = format!("{:?}", a.messages().last().unwrap());
    assert!(e.message.contains("took over") && last.contains("took over") && ran.load(Ordering::SeqCst) == 0, "{e}, {last}");
}

/// A stop while the database is waited for.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_is_free_as_soon_as_its_agent_is_gone_also_after_a_stopped_wait() {
    let dir = tempfile::tempdir().unwrap();
    let (root, folder) = (project(&dir), dir.path().join("store"));
    let store = shared(&folder);
    let model = Arc::new(Fake { replies: Mutex::new(vec![says("1")]), ..Fake::default() });
    let mut a = session::start(config(&root, store.clone(), model, None)).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    let id = store.list(&Which::default()).unwrap().remove(0).id;
    for ms in [100, 400, 700, 1_000] {
        let place = testing::place(&folder);
        let sql = "BEGIN; LOCK TABLE misan.words IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(2); COMMIT";
        let held = std::thread::spawn(move || testing::beside(&place, sql));
        while testing::ask(&testing::place(&folder), LOCKS).is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let steer = a.steer();
        let stop = async {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            steer.stop();
        };
        assert_eq!(tokio::join!(a.compact(""), stop).0, Compacting::Stopped);
        drop(a);
        let again = session::start(config(&root, store.clone(), Arc::new(Fake::default()), Some(&id))).await;
        a = again.unwrap_or_else(|e| panic!("after {ms} ms: {e}"));
        held.join().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_hears_once_of_an_outage_that_several_agents_meet() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(&dir);
    let own = Own::new("told-once");
    let wire = Arc::new(Wire::to(own.port()));
    let store = Store::in_database(&dir.path().join("store"), Place::named(&own.address(wire.port)).unwrap()).unwrap();
    let is_over = Arc::new(AtomicUsize::new(0));
    let over = is_over.clone();
    let model = Does::new(move |r, _| {
        let is_main = matches!(&r.messages[0], Message::User(t) if t.contains("all of you"));
        let task = || ("Agent", json!({"description": "d", "prompt": "nap"}));
        match r.messages.len() {
            1 if is_main => calls(&[(); 8].map(|()| task())),
            _ if is_main || over.load(Ordering::SeqCst) == 1 => says("done"),
            // Never the same twice, which would be stopped.
            n => calls(&[("Nap", json!({"n": n}))]),
        }
    });
    let events = Arc::new(Mutex::new(vec![]));
    let to = events.clone();
    let mut c = config(&root, store, model.clone(), None);
    c.options.max_steps = 10_000;
    c.options.events = Some(Listener::new(move |e: &Event| to.lock().unwrap().push(e.clone())));
    let nap = work(|_| async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        Output::ok("slept")
    });
    c.plugins.push(Arc::new(Sides(vec![("Nap", nap)])));
    let mut a = session::start(c).await.unwrap();
    let outages = async {
        let nap = |ms| tokio::time::sleep(Duration::from_millis(ms));
        for n in 1..=6 {
            // Until all of them are at work.
            let was = model.count();
            while model.count() < was + 40 {
                nap(10).await;
            }
            wire.cut();
            while not_saved(&events).len() < n {
                nap(10).await;
            }
            nap(400).await;
            let told = not_saved(&events);
            assert_eq!(told.len(), n, "{told:?}");
            wire.mend();
        }
        is_over.store(1, Ordering::SeqCst);
    };
    let mut hear = |_: &str| {};
    assert_eq!(tokio::join!(a.say("all of you", &mut hear), outages).0.unwrap(), Ended::Answer("done".into()));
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
