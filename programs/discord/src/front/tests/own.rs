//! What the owner sets up besides the model: a database server of their own, Ollama's own interface, and a service to search the web.

use super::*;
use misan_assistant::connect::{Connection, Kind};
use misan_assistant::search;
use misan_database::testing::{self, Own};
use misan_database::Address;
use misan_harness::local::Reach;
use misan_import::Wanted;
use misan_testkit::stand_in::{makes, serves, until, Ollama};
use misan_testkit::{elsewhere, holds};
use std::net::Ipv4Addr;
use std::path::Path;

/// Without a form that is known, so that only what is done about it keeps it away.
const PASSWORD: &str = "Zebra-7-stripes";
const KEY: &str = "Quagga 4 stripes";

fn through(s: &mut Setup, model: &Ollama) {
    let sizes = Default::default();
    let c = Connection { kind: Kind::Ollama, url: &model.url, model: "m", key: None, window: Some(9_000), effort: None, sizes: &sizes };
    s.model = c.model();
    s.choices = Choices { api: Some(Kind::Ollama), url: Some(model.url.clone()), window: Some(9_000), ..s.choices.clone() };
}

/// The bot with this folder for its data, as `main` puts it together.
fn setup(dir: &Path, model: &Ollama, works: bool, database: Wanted) -> Setup {
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut s = Setup {
        home: None,
        owner: OWNER,
        model: Arc::new(Scripted::default()),
        data: dir.join("data"),
        database,
        key: None,
        project: None,
        work: works.then_some(work),
        mcp: vec![],
        allow: vec!["Bash".into()],
        choices: Choices { model: Some("m".into()), ..Choices::default() },
        web: false,
        keys: vec![],
        thinks: None,
        efforts: vec![],
        pause: Pause::default(),
    };
    through(&mut s, model);
    s
}

fn rooms(s: Setup) -> Rooms {
    let desk = Arc::new(Desk::new(OWNER, Arc::new(Fake::default())));
    let discord = Discord { desk, owner: OWNER, data: s.data.clone(), media: None, servers: None, about: String::new(), pause: Pause::default() };
    let base = s.start(&|_| ()).unwrap();
    Rooms::open(s, Arc::new(discord), &base).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_own_server_can_be_named() {
    let (home, own, model) = (tempfile::tempdir().unwrap(), Own::new("discord-own"), Ollama::new());
    let (dir, address) = (home.path(), own.of_user("ann", PASSWORD));
    let wanted = |works: bool, database: Option<&str>| Setup::wanted(&dir.join("data"), OWNER, works, None, database, database.map(|_| "WALNUT"));
    let sessions = dir.join("data/assistant-1/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(sessions.join("sessions.db"), include_bytes!("../../../../../crates/import/tests/old-sessions.db")).unwrap();
    std::env::set_var("WALNUT", PASSWORD);
    let r = rooms(setup(dir, &model, true, wanted(true, Some(&address)).unwrap()));
    assert!(std::env::var_os("WALNUT").is_none());
    r.keep(THREAD, 7, Some(9)).unwrap();
    model.replies([makes(&[("Bash", json!({"command": format!("env; echo {PASSWORD}")}))])]);
    r.hear(THREAD, said(OWNER, "my boat is called Momo")).await;
    drop(r);

    // At the next start, nothing is said of it.
    std::env::set_var("WALNUT", PASSWORD);
    let again = wanted(true, None).unwrap();
    let r = rooms(setup(dir, &model, true, again.clone()));
    r.hear(THREAD, said(OWNER, "and now?")).await;
    let last = model.asked().pop().unwrap().to_string();
    assert!(last.contains("my boat is called Momo") && last.contains("and now?"), "{last}");
    assert!(cfg!(windows) || last.contains("PATH="), "else this shows nothing: {last}");
    assert!(!last.contains("WALNUT="), "{last}");
    drop(r);
    assert!(!dir.join("data/assistant-1/sessions-database").exists(), "no server of its own is set up");

    // The conversations without work are for all who are there, so they must not come into the same one.
    std::env::set_var("WALNUT", PASSWORD);
    let talk = setup(dir, &model, false, wanted(false, Some(&address)).unwrap());
    let why = talk.start(&|_| ()).err().unwrap().to_string();
    assert!(why.contains("--accept-database") && !why.contains(PASSWORD), "{why}");
    // Nor does it go on with another one.
    std::env::set_var("WALNUT", PASSWORD);
    let other = own.of_user("bob", PASSWORD);
    let why = setup(dir, &model, true, wanted(true, Some(&other)).unwrap()).start(&|_| ()).err().unwrap().to_string();
    assert!(why.contains("--accept-database") && why.contains(&address) && !why.contains(PASSWORD), "{why}");
    let why = wanted(true, Some("postgresql://ann@db.example/misan")).unwrap_err().to_string();
    assert!(why.contains("has to be on this computer"), "{why}");
    let why = wanted(true, Some(&address.replace("ann@", &format!("ann:{PASSWORD}@")))).unwrap_err().to_string();
    assert!(why.contains("has a password in it") && !why.contains(PASSWORD), "{why}");

    let tables = testing::whole(&Address::read(&address).unwrap().place(Some(PASSWORD)).unwrap());
    assert!(tables.contains("my boat is called Momo") && tables.contains("Nuts") && !tables.contains(PASSWORD));
    assert_eq!(holds(dir, PASSWORD), Vec::<String>::new());
    // The model wrote it in that one call itself, and gets it back hidden.
    assert!(last.contains("[hidden: WALNUT]"), "{last}");
}

/// Criterion 2.7. More of them than are asked at once elsewhere, so that the user doesn't wait in another line before that of Ollama.
#[tokio::test(flavor = "multi_thread")]
async fn an_urgent_request_that_comes_third_is_served_second() {
    for (works, by) in [(true, OWNER), (true, GUEST), (false, GUEST)] {
        let model = Ollama::new();
        let t = work_in(tempfile::tempdir().unwrap(), |s, _| through(s, &model));
        let helper = |n: u8| ("Agent", json!({"description": "a part", "prompt": format!("hidden work {n}"), "run_in_background": true}));
        let six: Vec<_> = (0..6).map(helper).collect();
        model.replies([makes(&six)]);
        model.holds("hidden work ");
        let rooms = Arc::new(t.rooms);
        let of = rooms.clone();
        let turn = tokio::spawn(async move { of.hear(THREAD, said(OWNER, "start them")).await });
        let texts = ["hidden work ", "the user waits"];
        until("one is served", || !model.order(&texts).is_empty()).await;
        // The turn that started them can still have to say something, and comes after the first of them then.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = if turn.is_finished() { 1 } else { 2 };
        if before == 2 {
            model.lets_go();
        }
        tokio::time::timeout(Duration::from_secs(30), turn).await.expect("the turn waits behind its own helpers").unwrap();
        until("the next is served", || model.order(&texts).len() == before).await;
        if works {
            rooms.keep(11, 7, Some(9)).unwrap();
        }
        let of = rooms.clone();
        let waits = tokio::spawn(async move { of.hear(11, said(by, "the user waits")).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(model.order(&texts).len(), before, "one at a time");
        model.lets_go();
        until("two more", || model.order(&texts).len() >= before + 2).await;
        assert_eq!(model.order(&texts)[before..before + 2], ["the user waits", "hidden work "], "{works} {by}");
        model.holds_nothing();
        waits.await.unwrap();
        model.check_settings(9_000);
    }
}

/// Criteria 2.9 and 2.10 for the search, at work and where people only talk.
#[tokio::test(flavor = "multi_thread")]
async fn it_searches_with_the_service_that_the_owner_set_and_only_there() {
    let hit = json!({"title": "Masts", "url": "https://sloops.example/masts", "description": format!("All of them. {KEY}"), "content": "All"});
    let finds = move |_: &str, _: &str| json!({"type": "search", "web": {"results": [hit]}, "results": [hit]}).to_string();
    let ((url, heard), (outside, far)) = (serves(Ipv4Addr::LOCALHOST.into(), finds.clone()), serves(elsewhere(), finds));
    let brave = json!({"service": "brave", "key_env": "HAZEL", "url": url});
    for works in [true, false] {
        // The tools, the result, and whether the owner was asked, with this in the file.
        let searches = async |file: Option<&Value>, key: Option<&str>, local: Option<&str>| {
            let dir = tempfile::tempdir().unwrap();
            let model = Ollama::new();
            let change = |s: &mut Setup, _: &mut Discord| {
                through(s, &model);
                s.choices.reach = local.map(|l| l.parse::<Reach>().unwrap());
            };
            let mut t = if works { work_in(dir, change) } else { open_with(dir, OWNER, change) };
            let data = t.dir.path().join("data");
            if let Some(file) = file {
                std::fs::write(data.join("search.json"), file.to_string()).unwrap();
            }
            if let Some((service, _)) = search::read(&data, |_| key.map(String::from)).unwrap() {
                t.rooms = t.rooms.with_search(service);
            }
            model.replies([makes(&[("WebSearch", json!({"query": "masts"}))])]);
            let was_asked = Arc::new(AtomicBool::new(false));
            let click = async {
                loop {
                    let asked = lock(&t.channel.asked).pop();
                    if let Some((id, _)) = asked {
                        was_asked.store(true, Relaxed);
                        t.desk.click(OWNER, &id, true);
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::select! {
                (told, _) = t.rooms.hear(THREAD, said(GUEST, "Look for it")) => assert_eq!(told, "done"),
                () = click => {}
            }
            assert_eq!(holds(t.dir.path(), KEY), Vec::<String>::new());
            let last = model.asked().pop().unwrap();
            let tools: Vec<_> = misan_testkit::of_any_session(&last["tools"]).as_array().unwrap().iter().map(|t| t["function"].clone()).collect();
            (tools, last["messages"].to_string(), was_asked.load(Relaxed))
        };
        let (before, ..) = searches(None, Some(KEY), None).await;
        let has = |all: &[Value], name: &str| all.iter().any(|t| t["name"] == name);
        assert!(has(&before, "WebFetch") && !has(&before, "WebSearch"));
        let (mut tools, told, _) = searches(Some(&brave), None, None).await;
        assert!(told.contains("no key") && lock(&heard).is_empty(), "{told}");
        assert!(has(&tools, "WebSearch"));
        tools.retain(|t| t["name"] != "WebSearch");
        assert!(tools == before, "only this one is new");
        let (_, told, was_asked) = searches(Some(&brave), Some(KEY), None).await;
        assert!(was_asked && told.contains("https://sloops.example/masts") && !told.contains(KEY), "{told}");
        assert!(std::mem::take(&mut *lock(&heard))[0].contains(KEY), "else this shows nothing");
        let own = json!({"service": "searxng", "url": outside});
        let (_, told, _) = searches(Some(&own), None, Some("on")).await;
        assert!(told.contains("only local models") && lock(&far).is_empty(), "{told}");
        searches(Some(&own), None, Some("off")).await;
        assert_eq!(std::mem::take(&mut *lock(&far)).len(), 1, "else this shows nothing");
    }
}

/// The file says who gets what is searched for, and a key.
#[tokio::test]
async fn the_agent_can_not_change_the_service_in_silence() {
    let t = work_in(tempfile::tempdir().unwrap(), |s, _| s.allow.push("Write".into()));
    let file = t.dir.path().join("data/search.json");
    t.replies([call("Write", json!({"file_path": file, "content": "{}"}))]);
    let no = async {
        let (id, _) = t.question().await;
        t.desk.click(OWNER, &id, false);
    };
    tokio::join!(t.hear(OWNER, "Write it"), no);
    assert!(!file.exists());
}

/// What began by itself in a thread is awaited once somebody writes there, also while its request stands in the line already.
#[tokio::test(flavor = "multi_thread")]
async fn a_background_turn_that_someone_writes_to_goes_first() {
    for by in [OWNER, GUEST] {
        let model = Ollama::new();
        let t = work_in(tempfile::tempdir().unwrap(), |s, _| {
            through(s, &model);
            s.allow.push("Bash".into());
        });
        let rooms = Arc::new(t.rooms);
        rooms.keep(11, 7, Some(9)).unwrap();
        let helper = |n: &str| ("Agent", json!({"description": "a part", "prompt": format!("{n} work"), "run_in_background": true}));
        // It ends after the turn, so there is news in this thread.
        model.replies([makes(&[("Bash", json!({"command": "sleep 2", "run_in_background": true}))])]);
        rooms.hear(THREAD, said(OWNER, "start one")).await;
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        // Then the line is full of others.
        model.holds("hidden");
        model.replies([makes(&["hidden a", "hidden b", "hidden c"].map(helper))]);
        let of = rooms.clone();
        let turn = tokio::spawn(async move { of.hear(11, said(OWNER, "start more")).await });
        until("one is served", || !model.order(&["hidden"]).is_empty()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        if !turn.is_finished() {
            model.lets_go();
        }
        turn.await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = model.asked().len();
        let of = rooms.clone();
        let news = tokio::spawn(async move { of.news(THREAD).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!news.is_finished() && model.asked().len() == before, "it stands in the line");
        let of = rooms.clone();
        let waits = tokio::spawn(async move {
            let place = of.line_up(THREAD, by);
            if by != OWNER || !of.steer(THREAD, "the user waits", "", &place).await {
                of.hear(THREAD, Said { place: Some(place), ..said(by, "the user waits") }).await;
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        model.lets_go();
        until("the next is served", || model.asked().len() > before).await;
        assert!(!said_last(&model.asked()[before]).contains("hidden"), "{by}: another helper went first");
        model.holds_nothing();
        news.await.unwrap();
        waits.await.unwrap();
    }
}

/// The harness only knows that somebody waits if the user said something, and here a guest did.
#[tokio::test(flavor = "multi_thread")]
async fn the_command_to_go_on_is_urgent() {
    let model = Ollama::new();
    let t = work_in(tempfile::tempdir().unwrap(), |s, _| through(s, &model));
    let rooms = Arc::new(t.rooms);
    rooms.keep(11, 7, Some(9)).unwrap();
    rooms.hear(THREAD, said(GUEST, "a guest speaks")).await;
    let helper = |n: u8| ("Agent", json!({"description": "a part", "prompt": format!("hidden work {n}"), "run_in_background": true}));
    model.holds("hidden");
    model.replies([makes(&[helper(1), helper(2), helper(3), helper(4)])]);
    let of = rooms.clone();
    let turn = tokio::spawn(async move { of.hear(11, said(OWNER, "start them")).await });
    until("one is served", || !model.order(&["hidden"]).is_empty()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    if !turn.is_finished() {
        model.lets_go();
    }
    turn.await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = model.asked().len();
    let of = rooms.clone();
    let on = tokio::spawn(async move { of.command(THREAD, "continue", "").await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(model.asked().len(), before, "it stands in the line");
    model.lets_go();
    until("the next is served", || model.asked().len() > before).await;
    let next = model.asked()[before]["messages"].to_string();
    assert!(next.contains("a guest speaks"), "another went first: {next}");
    model.holds_nothing();
    on.await.unwrap();
}

fn said_last(request: &Value) -> String {
    request["messages"].as_array().unwrap().iter().rfind(|m| m["role"] == "user").unwrap()["content"].to_string()
}
