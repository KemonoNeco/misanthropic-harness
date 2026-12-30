//! Who works on goals, as the user set it up. No model is asked here: whole goals are in the tests of the programs.

use misan_database::{testing, Database};
use misan_harness::local::LocalOnly;
use misan_harness::model::http::{Api, Http};
use misan_harness::model::Model;
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_plugin_budget::{Budget, Price};
use misan_plugin_clearance::Clearance;
use misan_plugin_crew::{Gear, Own, Parts, Rooms, Setup};
use misan_plugin_goals::{Crew, Hand, House, Limited, Prepared, TaskId};
use misan_plugin_keep::Keep;
use misan_testkit::{calls, says};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

struct T {
    dir: tempfile::TempDir,
    db: Database,
    told: Arc<Mutex<Vec<String>>>,
}

struct Nobody;

impl misan_harness::guard::Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a misan_harness::guard::Question) -> futures::future::BoxFuture<'a, misan_harness::guard::Answer> {
        Box::pin(async { misan_harness::guard::Answer::Nobody })
    }
}

fn own(url: &str, price: Option<Price>) -> Own {
    let model: Arc<dyn Model> = Arc::new(Http::new(Api::ChatCompletions, url, "mine"));
    Own { name: "mine".into(), model, service: misan_plugin_crew::service(Some(url), "mine"), url: Some(url.into()), price, sizes: None }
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
    fn setup(&self, text: &str) -> Result<Setup, String> {
        read(self.dir.path(), text)
    }
    fn parts(&self, text: &str) -> Parts {
        let (db, folder, told) = (self.db.clone(), self.dir.path().join("budget"), self.told.clone());
        Parts {
            setup: self.setup(text).unwrap(),
            own: Ok(own(HERE, None)),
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
            gear: Arc::new(Gear { keep: Some(Keep::new(self.dir.path().join("home"))), may_keep: Box::new(|_| true), scripts: true, terminals: true, browser: None }),
            knows: None,
            tests: None,
            budget: Box::new(move || Budget::open(&db, &folder, Budget::DEFAULT, 0).map_err(|e| e.to_string())),
            month: "Say another one.".into(),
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
    Setup::read(&file, &mut |name| match name {
        "THE_KEY" => Ok("sesame".into()),
        _ => Err("a variable that key_env names is not set".into()),
    })
}

fn names(crew: &Crew) -> Vec<String> {
    let one = |h: &misan_plugin_goals::Hand| [h].into_iter().chain(&h.then).map(|h| h.name.clone()).collect::<Vec<_>>().join(" > ");
    [&crew.planner].into_iter().chain(&crew.workers).chain(&crew.judge).map(one).collect()
}

const TWO: &str = r#""models": {
    "small": {"model": "s", "url": "http://127.0.0.1:2/v1", "window": 32000},
    "strong": {"model": "b", "url": "https://api.example.com/v1", "key_env": "THE_KEY", "window": 200000, "dollars": {"input": 3, "output": 15}}
}"#;

/// Without the file, or with nothing in it, the model of the program does all, one item at a time.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_word_of_the_user_the_model_of_the_program_does_all() {
    let t = T::new();
    for parts in [Parts { setup: Setup::default(), ..t.parts("{}") }, t.parts("{}")] {
        let c = t.crew(parts, None).await.unwrap();
        assert_eq!(names(&c), ["mine as the planner", "mine as the worker"]);
        assert!(!c.manager && c.inside.is_none() && c.at_once == 1 && c.local_at_once == 1 && c.planner.local && !c.planner.paid);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_part_of_the_file_reaches_the_crew() {
    let t = T::new();
    let text = format!(r#"{{{TWO}, "workers": ["own", "small", ["strong", "small"]], "manager": "strong", "judge": "small", "at_once": 2, "local_at_once": 5}}"#);
    let parts = t.parts(&text);
    assert_eq!(parts.setup.keys().iter().collect::<Vec<_>>(), [(&"THE_KEY".to_string(), &"sesame".to_string())]);
    let c = t.crew(parts, None).await.unwrap();
    assert_eq!(names(&c), ["strong as the manager", "mine as the worker", "small as the worker", "strong as the worker > small as the worker", "small as the judge"]);
    assert!(c.manager && c.at_once == 2 && c.local_at_once == 5);
    assert_eq!(c.workers.iter().map(|h| (h.local, h.paid, h.service.as_deref())).collect::<Vec<_>>(), [(true, false, None), (true, false, None), (false, true, Some("api.example.com"))]);
    // One that only plans.
    let c = t.crew(t.parts(&format!(r#"{{{TWO}, "planner": "small"}}"#)), None).await.unwrap();
    assert!(!c.manager && names(&c) == ["small as the planner", "mine as the worker"]);
}

/// Whoever mistypes something hears of it, and a key that somebody put in the wrong place is not repeated.
#[test]
fn a_file_that_makes_no_sense_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let one = |more: &str| format!(r#"{{"models": {{"a": {{"model": "m", "url": "http://x/v1", "window": 9000{more}}}}}}}"#);
    for (text, says) in [
        ("{", "can't be used"),
        (r#"{"worker": []}"#, "unknown field"),
        (r#"{"workers": [[]]}"#, "at least one"),
        (r#"{"planner": "own", "manager": "own"}"#, "the manager is the one who plans"),
        (r#"{"at_once": 0}"#, "at_once must be"),
        (r#"{"local_at_once": 1000}"#, "local_at_once must be"),
        (r#"{"models": {"own": {"model": "m", "window": 9000}}}"#, "can't be the name"),
        (&one(r#", "dollars": {"input": -1, "output": 1}"#), "makes no sense"),
        (&one(r#", "max_output": 9001"#), "max_output"),
        (&one(r#", "key_env": "sk=secret""#), "only the name of the variable"),
        (&one(r#", "key_env": "sk-secret""#), "is not set"),
    ] {
        let Err(why) = read(dir.path(), text) else { panic!("{text} was taken") };
        assert!(why.contains(says) && why.contains("crew.json") && !why.contains("secret"), "{text}: {why}");
    }
    assert!(Setup::read(&dir.path().join("none.json"), &mut |_| Ok(String::new())).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_nobody_has_is_told_with_those_that_there_are() {
    let t = T::new();
    let why = t.crew(t.parts(&format!(r#"{{{TWO}, "workers": ["smal"]}}"#)), None).await.err().unwrap();
    assert!(why.contains("no model called smal") && why.contains("own, small, strong"), "{why}");
}

/// Money: a price and a limit of the goal come first, and all models of a goal share that one limit.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_elsewhere_needs_a_price_and_the_goal_a_limit() {
    let t = T::new();
    let free = r#"{"models": {"strong": {"model": "b", "url": "https://api.example.com/v1", "window": 200000}}, "workers": ["strong"]}"#;
    let pays = |text: &str| {
        let parts = t.parts(text);
        tokio::task::spawn_blocking(move || Rooms::new(parts).may_pay())
    };
    let why = pays(free).await.unwrap().unwrap_err();
    assert!(why.contains("strong") && why.contains("dollars"), "{why}");
    let why = t.crew(t.parts(free), Some(TaskId(1))).await.err().unwrap();
    assert!(why.contains("strong costs money") && why.contains("dollars"), "{why}");

    let text = format!(r#"{{{TWO}, "workers": ["strong"], "manager": "strong"}}"#);
    assert_eq!(pays(&text).await.unwrap(), Ok(()));
    let c = t.crew(t.parts(&text), Some(TaskId(1))).await.unwrap();
    assert!(c.money.is_none() && c.pays().is_some());
    let parts = t.parts(&text);
    tokio::task::spawn_blocking(move || Rooms::new(parts).allows_money(TaskId(1), Limited::To(2_000_000)).unwrap()).await.unwrap();
    let c = t.crew(t.parts(&text), Some(TaskId(1))).await.unwrap();
    assert!(c.money.is_some() && c.planner.money.is_some() && c.workers[0].money.as_ref().unwrap().say().contains("of $2.00"));
    // The limit is that of this goal alone.
    assert!(t.crew(t.parts(&text), Some(TaskId(2))).await.unwrap().money.is_none());
}

/// A computer that the user counts as theirs costs nothing. It still is another one.
#[tokio::test(flavor = "multi_thread")]
async fn a_computer_on_the_list_of_the_user_costs_nothing() {
    let t = T::new();
    let text = r#"{"models": {"box": {"model": "b", "url": "http://box:80/v1", "window": 9000}}, "workers": ["box"]}"#;
    let local: LocalOnly = serde_json::from_str(r#"["box:80"]"#).unwrap();
    let c = t.crew(Parts { local_only: Some(local), ..t.parts(text) }, None).await.unwrap();
    assert!(!c.workers[0].paid && !c.workers[0].local && c.workers[0].service.as_deref() == Some("box:80"));
    assert!(t.crew(Parts { local_only: Some(LocalOnly::default()), ..t.parts(text) }, None).await.unwrap().workers[0].paid);
}

/// The project has to be cleared for each service that can be asked, also for one that only takes over.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_that_may_not_see_the_project_gets_nothing() {
    let t = T::new();
    let lists = Clearance::open(&t.db, "clearance", None, &[]).unwrap();
    let text = format!(r#"{{{TWO}, "workers": [["small", "strong"]]}}"#);
    let parts = || Parts { clearance: Some(lists.clone()), ..t.parts(&text) };
    let why = t.crew(parts(), None).await.err().unwrap();
    assert!(why.contains("api.example.com may not see") && why.contains("clears api.example.com "), "{why}");
    lists.allow("api.example.com", &t.project()).unwrap();
    let c = t.crew(parts(), None).await.unwrap();
    // A worker learns from others what they read elsewhere. What isn't cleared is not shown to it.
    let config = (c.make)(c.workers[0].model.clone()).unwrap();
    let strong = &c.workers[0].then[0];
    let got = (strong.prepare)(config, &[]).unwrap();
    let shows = got.shows.unwrap();
    assert!(shows(&[t.project()]).is_ok() && shows(&[t.dir.path().join("p"), t.dir.path().to_path_buf()]).is_err());
    let may_see = got.others.unwrap().may_see;
    assert!(!may_see("api.other.com"));
}

/// What was learned in conversations goes to those who work on a goal only if all of their services may see all that it is from.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_learned_only_goes_where_all_of_it_may_be_seen() {
    let t = T::new();
    let (lists, private) = (Clearance::open(&t.db, "clearance", None, &[]).unwrap(), t.dir.path().join("private"));
    std::fs::create_dir(&private).unwrap();
    // A conversation that read there, and could have noted what stands there.
    lists.session(true).counts(&[private.clone()]).unwrap();
    lists.allow("api.example.com", &t.project()).unwrap();
    let text = format!(r#"{{{TWO}, "workers": ["small", "strong"], "judge": "small"}}"#);
    let knows: misan_plugin_crew::Joins = Arc::new(|c| {
        c.hold_back.push("learned".into());
        Ok(())
    });
    let parts = |lists: &Clearance| Parts { clearance: Some(lists.clone()), knows: Some(knows.clone()), ..t.parts(&text) };
    let got = |c: &Crew, h: &Hand| (h.prepare)((c.make)(h.model.clone()).unwrap(), &[]).unwrap();
    let has = |p: &Prepared| p.config.hold_back.contains(&"learned".to_string());
    // Also the one on this computer goes without, since the other one reads what it writes.
    let c = t.crew(parts(&lists), None).await.unwrap();
    assert!(c.workers.iter().chain([&c.planner]).all(|h| !has(&got(&c, h)) && got(&c, h).knows.is_empty()));

    lists.allow("api.example.com", &private).unwrap();
    let c = t.crew(parts(&lists), None).await.unwrap();
    for h in c.workers.iter().chain([&c.planner]) {
        let p = got(&c, h);
        assert!(has(&p) && p.knows.contains(&private.canonicalize().unwrap()), "{} {:?}", h.name, p.knows);
    }
    assert!(!has(&got(&c, c.judge.as_ref().unwrap())), "who judges only goes by the work");

    // A conversation read elsewhere while they work. The next session of the one at the service goes without.
    lists.session(true).counts(&[t.dir.path().join("budget").parent().unwrap().to_path_buf()]).unwrap();
    assert_eq!(c.workers.iter().map(|h| has(&got(&c, h))).collect::<Vec<_>>(), [true, false]);
}

/// A server for GGUF files, which says how many conversations it keeps room for.
fn server(slots: u32, each: u32) -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (mut s, mut buf) = (s.unwrap(), [0; 4096]);
            let n = s.read(&mut buf).unwrap();
            assert!(buf[..n].starts_with(b"GET /props "));
            let body = format!(r#"{{"total_slots": {slots}, "default_generation_settings": {{"n_ctx": {each}}}}}"#);
            let _ = write!(s, "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    url
}

/// What the graphics card holds is not known here, but the server of the model set that memory aside already.
#[tokio::test(flavor = "multi_thread")]
async fn so_many_local_workers_run_at_once_as_their_server_has_room_for() {
    let t = T::new();
    let of = |url: &str, more: &str| format!(r#"{{"models": {{"a": {{"model": "a", "url": "{url}", "window": 8000}}}}, "planner": "a", "workers": ["a", "a", "a"]{more}}}"#);
    let url = server(2, 8_000);
    let c = t.crew(t.parts(&of(&url, "")), None).await.unwrap();
    assert_eq!((c.at_once, c.local_at_once), (3, 2));
    let told = std::mem::take(&mut *t.told.lock().unwrap());
    assert!(told.len() == 1 && told[0].contains("3 workers") && told[0].contains("local_at_once"), "{told:?}");
    // The user knows better.
    let c = t.crew(t.parts(&of(&url, r#", "local_at_once": 3"#)), None).await.unwrap();
    assert!(c.local_at_once == 3 && t.told.lock().unwrap().is_empty());
    // Nobody answers, so one at a time.
    assert_eq!(t.crew(t.parts(&of(HERE, "")), None).await.unwrap().local_at_once, 1);
}

/// Without Docker or its image, the work goes on as without containers, and the user hears that once.
#[tokio::test(flavor = "multi_thread")]
async fn without_containers_the_user_is_told_and_commands_ask_as_ever() {
    let t = T::new();
    let parts = t.parts(r#"{"containers": {"image": "misan/there-is-no-such-image:0"}}"#);
    let (project, rooms) = (t.project(), Arc::new(Rooms::new(parts)));
    for _ in 0..2 {
        let (project, rooms) = (project.clone(), rooms.clone());
        assert!(tokio::task::spawn_blocking(move || rooms.crew(&project, None)).await.unwrap().unwrap().inside.is_none());
    }
    let told = t.told.lock().unwrap().clone();
    assert!(told.len() == 1 && told[0].contains("have no containers") && told[0].contains("prove a goal"), "{told:?}");
}

/// A server here that passes a model on is no computer of the user. Its name can say so, and then its service has to be cleared and paid.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_ollama_passes_on_is_not_free() {
    let t = T::new();
    let text = r#"{"models": {"big": {"model": "big:cloud", "url": "http://127.0.0.1:2/v1", "window": 32000}}, "workers": ["big"]}"#;
    let c = t.crew(t.parts(text), None).await.unwrap();
    let hand = &c.workers[0];
    assert!(!hand.local && hand.paid && hand.service.as_deref() == Some("ollama.com"));
    let parts = Parts { clearance: Some(Clearance::open(&t.db, "clearance", None, &[]).unwrap()), ..t.parts(text) };
    let why = t.crew(parts, None).await.err().unwrap();
    assert!(why.contains("ollama.com may not see"), "{why}");
}

/// The same under a name that says nothing. It counts as here, so it is held to that, and what it is asked never leaves.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_is_passed_on_in_secret_gets_nothing() {
    use misan_harness::model::{Message, Request};
    for passes_on in [false, true] {
        let (t, server) = (T::new(), misan_testkit::stand_in::Ollama::new());
        if passes_on {
            server.passes_on();
        }
        let url = format!("{}/v1", server.url);
        let text = format!(r#"{{"models": {{"tiny": {{"model": "m", "url": "{url}", "window": 32000}}}}, "workers": ["tiny"]}}"#);
        let c = t.crew(Parts { own: Ok(own(&url, None)), ..t.parts(&text) }, None).await.unwrap();
        for model in [&c.planner.model, &c.workers[0].model] {
            let messages = [Message::User("ZEBRA".into())];
            let said = model.reply(Request { system: "", tools: &[], messages: &messages, max_output: None }, &mut |_: &str| {}).await;
            assert_eq!(said.is_err_and(|e| e.message.contains("Nothing was sent") && e.message.contains(":cloud")), passes_on);
        }
    }
}

/// What a suggestion costs is held under a name of its own, and counts for the goal that comes of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_suggestion_has_a_limit_before_there_is_a_goal() {
    let t = T::new();
    let parts = t.parts(&format!(r#"{{{TWO}, "manager": "strong", "workers": ["small"]}}"#));
    let project = t.project();
    tokio::task::spawn_blocking(move || {
        let rooms = Rooms::new(parts);
        let (one, two) = (rooms.holds_money(&project, Limited::To(2_000_000)).unwrap(), rooms.holds_money(&project, Limited::To(1_000_000)).unwrap());
        assert!(one.0 != two.0 && one.1.say().contains("of $2.00") && two.1.say().contains("of $1.00"), "{} {}", one.1.say(), two.1.say());
        // The goal gets its limit in the same step.
        rooms.moves_money(&one.0, TaskId(1), Limited::To(2_000_000)).unwrap();
        assert!(one.1.say().contains("of $0.00") && rooms.out_of_month(TaskId(1)).is_none());
    })
    .await
    .unwrap();
}

/// Stands for the tool of a container, and gives back what it was asked for.
struct Box1;

impl misan_harness::plugin::Plugin for Box1 {
    fn name(&self) -> &str {
        "box"
    }
    fn register(&self, to: &mut misan_harness::plugin::Registry) -> std::io::Result<()> {
        to.tool(Runs(misan_harness::tools::Spec::new("ContainerRun", "Runs it inside.", json!({"type": "object"}))));
        Ok(())
    }
}

struct Runs(misan_harness::tools::Spec);

impl misan_harness::tools::Tool for Runs {
    fn spec(&self) -> &misan_harness::tools::Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<misan_harness::tools::Plan, String> {
        Ok(misan_harness::tools::Access::Own.into())
    }
    fn run(&self, job: misan_harness::guard::Job) -> futures::future::BoxFuture<'static, misan_harness::tools::Output> {
        let text = format!("inside: {}", job.input()["command"]);
        Box::pin(async { misan_harness::tools::Output::ok(text) })
    }
}

/// Says yes, and counts.
#[derive(Default)]
struct Yes(Mutex<usize>);

impl misan_harness::guard::Approver for Yes {
    fn ask<'a>(&'a self, _: &'a misan_harness::guard::Question) -> futures::future::BoxFuture<'a, misan_harness::guard::Answer> {
        *self.0.lock().unwrap() += 1;
        Box::pin(async { misan_harness::guard::Answer::Yes })
    }
}

/// Gives these replies, and keeps the results and the names of the tools.
struct Steps(Mutex<std::vec::IntoIter<misan_harness::model::Reply>>, Mutex<Vec<String>>, Mutex<Vec<String>>);

impl Model for Steps {
    fn name(&self) -> &str {
        "steps"
    }
    fn reply<'a>(&'a self, r: misan_harness::model::Request<'a>, _: &'a mut misan_harness::model::Heard<'a>)
        -> futures::future::BoxFuture<'a, Result<misan_harness::model::Reply, misan_harness::model::ModelError>> {
        if let Some(misan_harness::model::Message::Results(all)) = r.messages.last() {
            self.1.lock().unwrap().extend(all.iter().map(|r| r.text.clone()));
        }
        *self.2.lock().unwrap() = r.tools.iter().map(|t| t.name.clone()).collect();
        let reply = self.0.lock().unwrap().next().unwrap_or_else(|| says("done"));
        Box::pin(async { Ok(reply) })
    }
}

/// The user agreed to a tool in their session. A worker in a container has it too, and what it runs, runs inside. On the computer itself, it has the usual
/// ones, and servers and terminals beside them.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_in_a_container_has_the_tools_of_agents_and_their_calls_run_inside() {
    let t = T::new();
    let parts = t.parts("{}");
    let keep = parts.gear.keep.clone().unwrap();
    let project = t.project();
    let session = async |list: Vec<misan_harness::model::Reply>, change: Box<dyn FnOnce(&mut Config) + Send>| {
        let (model, user) = (Arc::new(Steps(Mutex::new(list.into_iter()), Mutex::default(), Mutex::default())), Arc::new(Yes::default()));
        let mut c = Config::new(model.clone(), Settings::new(&project).unwrap(), user.clone());
        change(&mut c);
        let mut agent = misan_harness::session::start(c).await.unwrap();
        agent.say("go", &mut |_| {}).await.unwrap();
        (agent, model, user)
    };
    let one = |tool: &str, input: Value| calls(&[(tool, input)]);
    let load = |names: &str| calls(&[("ToolSearch", json!({"query": format!("select:{names}")}))]);
    let script = "return await call('Bash', {command: 'touch made', description: 'd'})";
    let draft = json!({"name": "it", "about": "Makes it.", "calls": ["Bash"], "script": script});
    let k = keep.clone();
    let made = vec![load("ToolDraft,ToolOffer"), one("ToolDraft", draft), one("ToolOffer", json!({"draft": 1}))];
    let (_mine, _, user) = session(made, Box::new(move |c| k.joins(c))).await;
    assert_eq!(*user.0.lock().unwrap(), 1);

    let (rooms, at) = (Arc::new(Rooms::new(parts)), project.clone());
    rooms.begins(TaskId(1));
    let crew = tokio::task::spawn_blocking(move || rooms.crew(&at, Some(TaskId(1)))).await.unwrap().unwrap();
    let equips = crew.equips.clone().unwrap();
    let work = vec![one("ToolScript", json!({"script": "return 'a script'"})), load("own_it"), one("own_it", json!({}))];
    let (_agent, model, user) = session(work, Box::new(move |c| {
        let names = equips(c, true).unwrap();
        assert_eq!(names, ["ToolScript", "own_it"]);
        assert!(c.mcp_agreed.is_empty() && c.mcp.is_empty() && !c.mcp_add);
        c.tools = Some(names.into_iter().chain(["ContainerRun".into(), "ToolSearch".into()]).collect());
        c.plugins.push(Arc::new(Box1));
    })).await;
    let results = model.1.lock().unwrap().join("\n");
    assert!(results.contains("a script") && results.contains("inside: \"touch made\""), "{results}");
    assert!(*user.0.lock().unwrap() == 0 && !project.join("made").exists());
    let has = model.2.lock().unwrap().clone();
    assert!(!has.iter().any(|n| n.starts_with("Terminal") || n.starts_with("ToolDraft") || n == "Bash" || n == "McpAdd"), "{has:?}");

    // On the computer itself.
    let equips = crew.equips.clone().unwrap();
    let (_agent, model, user) = session(vec![load("own_it,TerminalOpen,McpAdd"), one("own_it", json!({}))], Box::new(move |c| {
        assert_eq!(equips(c, false).unwrap(), Vec::<String>::new());
    })).await;
    let has = model.2.lock().unwrap().clone();
    assert!(["own_it", "TerminalOpen", "McpAdd"].iter().all(|n| has.iter().any(|h| h == n)), "{has:?}");
    // Only for the command.
    assert!(*user.0.lock().unwrap() == 1 && project.join("made").exists());
}

/// A goal that is a security test, also one from before a restart, gets the rules of a test around all else, for each who works on it. Without them,
/// no session of it starts, and its workers get none of what other workers do.
#[tokio::test(flavor = "multi_thread")]
async fn a_security_test_works_only_by_the_rules_of_one() {
    use misan_plugin_goals::{Goals, Hand, NewTask, Proof};
    use misan_plugin_security::{Targets, Tests};
    let t = T::new();
    let goals = Goals::open(&t.db).unwrap();
    let new = |title: &str| NewTask {
        by: title.into(), project: t.project().display().to_string(), title: title.into(), goals: vec![(title.into(), Proof::Judged)], criteria: vec![],
        frozen: vec![], budget: Default::default(), reads: vec![], alone: false, outside: false, network: false,
    };
    let (plain, test) = (goals.add(&new("Make it")).unwrap(), goals.add(&new("Security test: my shop")).unwrap());
    let tests = Tests::new(Targets::in_home(t.dir.path()), t.db.clone(), goals, Arc::new(Nobody), |_| ());
    let text = format!(r#"{{{TWO}, "manager": "small", "judge": "small", "workers": ["own", ["own", "small"]]}}"#);
    let parts = Parts { tests: Some(Arc::new(tests)), ..t.parts(&text) };
    let (rooms, project) = (Rooms::new(parts), t.project());
    tokio::task::spawn_blocking(move || {
        for (goal, is_test) in [(plain, false), (test, true)] {
            let c = rooms.crew(&project, Some(goal)).unwrap();
            let all: Vec<&Hand> = c.models().collect();
            assert!(all.len() >= 5, "{}", all.len());
            for hand in all {
                let ready = (hand.prepare)((c.make)(hand.model.clone()).unwrap(), &[]).map(drop);
                assert_eq!(ready.is_err_and(|why| why.contains("security test, and those are off")), is_test, "{}", hand.name);
            }
            assert_eq!(c.equips.is_none(), is_test);
        }
    })
    .await
    .unwrap();
}
