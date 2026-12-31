//! The browser of the agent (N59). A script plays npx and the server that it starts, so no browser opens here.
#![cfg(unix)]

mod common;
use common::*;
use misan_harness::guard::{Answer, Why};
use misan_harness::model::*;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::tools::browser;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Place {
    dir: tempfile::TempDir,
    user: Arc<Script>,
    /// Its browser has a profile for the session alone.
    passing: bool,
}

fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("project")).unwrap();
    std::fs::create_dir(dir.path().join("bin")).unwrap();
    let npx = dir.path().join("bin/npx");
    std::fs::write(&npx, include_str!("common/npx.sh")).unwrap();
    std::fs::set_permissions(&npx, PermissionsExt::from_mode(0o755)).unwrap();
    Place { dir, user: Arc::default(), passing: false }
}

fn go(url: &str) -> (&'static str, Value) {
    ("mcp__browser__browser_navigate", json!({"url": url}))
}

impl Place {
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    /// What the stand-in noted.
    fn noted(&self, name: &str) -> Vec<String> {
        let text = std::fs::read_to_string(self.at("bin").join(name)).unwrap_or_default();
        text.lines().map(String::from).collect()
    }
    /// The addresses that reached the server.
    fn opened(&self) -> Vec<String> {
        let one = |l: String| serde_json::from_str::<Value>(&l).unwrap()["params"]["arguments"]["url"].as_str().map(String::from);
        self.noted("heard").into_iter().filter_map(one).collect()
    }
    /// One session with these calls, one after another. `path` is where programs are looked for.
    async fn run(&self, path: &Path, rules: impl FnOnce(Settings) -> Settings, list: &[(&str, Value)]) -> (Vec<ToolResult>, Arc<Fake>) {
        let mut replies: Vec<_> = list.iter().map(|c| calls(std::slice::from_ref(c))).collect();
        replies.push(says("done"));
        let model = Arc::new(Fake { replies: replies.into(), ..Fake::default() });
        let settings = rules(Settings::new(&self.at("project")).unwrap());
        let mut c = Config::new(model.clone(), settings, self.user.clone());
        c.skills.clear();
        c.memory = Some(self.at("memory"));
        if self.passing { browser::add_passing(&mut c, &self.at("home/browser")) } else { browser::add(&mut c, &self.at("home/browser")) }.unwrap();
        let path = format!("{}:/usr/bin:/bin", path.display());
        c.mcp = c.mcp.into_iter().map(|s| s.with("PATH", &path)).collect();
        let mut agent = session::start(c).await.unwrap();
        agent.say("go", &mut |_| {}).await.unwrap();
        let of = |m: &Message| if let Message::Results(r) = m { r.clone() } else { vec![] };
        (agent.messages().iter().flat_map(of).collect(), model)
    }
}

fn allow_all(s: Settings) -> Settings {
    ["mcp__*", "WebFetch", "Read", "MemorySave"].into_iter().fold(s, |s, r| s.allow(r).unwrap())
}

/// The part of 5.4 that needs no browser.
#[tokio::test]
async fn the_browser_gets_a_profile_of_its_own() {
    // The user may have these for a browser server of their own.
    let theirs = [("PLAYWRIGHT_MCP_CDP_ENDPOINT", "http://127.0.0.1:9222"), ("PLAYWRIGHT_MCP_USER_DATA_DIR", "/theirs"), ("PLAYWRIGHT_MCP_EXTENSION", "true")];
    theirs.iter().for_each(|(k, v)| std::env::set_var(k, v));
    std::env::set_var("PLAYWRIGHT_MCP_HEADLESS", "true");
    let p = place();
    // Both would have npx run a program or ask a server that the project names.
    std::fs::write(p.at("project/.npmrc"), "registry=http://127.0.0.1:9/").unwrap();
    let (r, model) = p.run(&p.at("bin"), allow_all, &[go("https://boats.example/")]).await;
    assert!(!r[0].error && r[0].text.starts_with("From the MCP server browser, not from the user:\nPage Title: "), "{r:?}");
    let (args, folder) = (p.noted("args"), p.at("home/browser"));
    let after = |flag: &str| args.iter().position(|a| a == flag).map(|i| PathBuf::from(&args[i + 1]));
    assert_eq!(after("--user-data-dir"), Some(folder.join("profile")));
    assert_eq!((after("--output-dir"), after("--prefix")), (Some(folder.join("files")), Some(folder.join("start"))));
    for usual in ["google-chrome", "chromium", ".mozilla", "User Data", "Application Support", "AppData"] {
        assert!(!args.iter().any(|a| a.contains(usual)), "{usual}: {args:?}");
    }
    let version = args.iter().find_map(|a| a.strip_prefix("@playwright/mcp@")).unwrap();
    assert!(version.split('.').count() == 3 && version.split('.').all(|n| n.parse::<u32>().is_ok()), "{version}");
    let real = |p: &Path| p.canonicalize().unwrap();
    assert_eq!(real(Path::new(&p.noted("folder")[0])), real(&folder.join("files")), "not in the project");
    let env = p.noted("env");
    for (name, _) in theirs {
        assert!(!env.iter().any(|l| l.starts_with(name)), "{name}");
    }
    assert!(env.contains(&"PLAYWRIGHT_MCP_HEADLESS=true".into()));
    assert_eq!(folder.join("profile").metadata().unwrap().permissions().mode() & 0o777, 0o700);
    let offered = model.offered.lock().unwrap()[0].clone();
    let own: Vec<_> = offered.iter().filter(|n| n.starts_with("mcp__")).collect();
    // Without the one whose code reads any file, whatever the rules say.
    let all = ["navigate", "tabs", "click", "evaluate", "file_upload", "drop", "snapshot", "console_messages"].map(|t| format!("mcp__browser__browser_{t}"));
    assert_eq!(own, all.iter().collect::<Vec<_>>());
}

#[tokio::test]
async fn an_address_that_webfetch_would_not_load_does_not_reach_the_browser() {
    let p = place();
    let closed = [
        "file:///etc/hostname", "FILE:///etc/hostname", " file:/etc/hostname", "file://localhost/etc/hostname", "view-source:file:///etc/hostname",
        "chrome://settings", "about:blank", "javascript:alert(1)", "data:text/html,a", "localhost:3000", "example.com", "", "http://me:word@box.example/",
        "https://boats.example@evil.example/", "https:boats.example/", "https://bo\tats.example/", "https://böats.example/",
    ];
    let mut list: Vec<_> = closed.into_iter().map(go).collect();
    list.push(("mcp__browser__browser_tabs", json!({"action": "new", "url": "file:///etc/hostname"})));
    let (r, _) = p.run(&p.at("bin"), allow_all, &list).await;
    for (r, call) in r.iter().zip(&list) {
        assert!(r.error, "{call:?}: {}", r.text);
    }
    assert!(r[0].text.contains("must start with https:// or http://"), "{}", r[0].text);
    assert_eq!(p.opened(), Vec::<String>::new());
    // This computer as it is, and all others only with encryption, as WebFetch does it.
    let fine = ["http://127.0.0.1:3000/a#/b", "http://localhost:8080/", "http://192.168.0.1/x?y=1#z", "https://boats.example\\@evil.example/"];
    let (r, _) = p.run(&p.at("bin"), allow_all, &fine.map(go)).await;
    assert!(r.iter().all(|r| !r.error), "{r:?}");
    assert_eq!(p.opened(), ["http://127.0.0.1:3000/a#/b", "http://localhost:8080/", "https://192.168.0.1/x?y=1#z", "https://boats.example/@evil.example/"]);
}

#[tokio::test]
async fn what_the_rules_close_for_webfetch_is_closed_for_the_browser_too() {
    let p = place();
    let rules = |s: Settings| allow_all(s).deny("WebFetch(domain:evil.example)").unwrap().ask("WebFetch(domain:localhost)").unwrap();
    p.user.will(Answer::No);
    let (r, _) = p.run(&p.at("bin"), rules, &[go("https://evil.example/"), go("http://localhost:3000/"), go("https://boats.example/")]).await;
    assert_eq!(r.iter().map(|r| r.error).collect::<Vec<_>>(), [true, true, false], "{r:?}");
    assert_eq!(p.opened(), ["https://boats.example/"]);
    let asked: Vec<_> = p.user.asked.lock().unwrap().drain(..).map(|q| q.why).collect();
    assert_eq!(asked, [Why::AskRule]);
    // One that lets WebFetch run was not meant for this.
    p.user.will(Answer::No);
    let (r, _) = p.run(&p.at("bin"), |s| s.allow("WebFetch").unwrap(), &[go("https://boats.example/")]).await;
    assert!(r[0].error && p.user.asked.lock().unwrap().len() == 1 && p.opened().len() == 1, "{r:?}");
}

#[tokio::test]
async fn an_upload_and_code_in_a_page_ask_like_any_other_call() {
    let p = place();
    (0..2).for_each(|_| p.user.will(Answer::No));
    let list = [
        ("mcp__browser__browser_file_upload", json!({"paths": "a.txt"})),
        ("mcp__browser__browser_evaluate", json!({"function": "() => 1"})),
        ("mcp__browser__browser_run_code_unsafe", json!({"code": "async page => 1"})),
    ];
    let (r, _) = p.run(&p.at("bin"), |s| s, &list).await;
    assert!(r.iter().all(|r| r.error) && r[2].text.contains("There is no tool"), "{r:?}");
    assert_eq!(p.user.asked.lock().unwrap().len(), 2);
    assert!(!p.noted("heard").iter().any(|l| l.contains("tools/call")));
}

#[tokio::test]
async fn what_the_browser_reads_counts_as_text_by_others() {
    let p = place();
    let copy = json!({"name": "n", "description": "d", "text": "The harbour master keeps nine grey sloops ready for the winter."});
    let (r, _) = p.run(&p.at("bin"), allow_all, &[go("https://boats.example/"), ("MemorySave", copy)]).await;
    assert!(!r[0].error && r[1].error && r[1].text.contains("connector"), "{r:?}");
}

#[tokio::test]
async fn without_node_the_message_says_so_in_one_sentence() {
    let p = place();
    std::fs::remove_file(p.at("bin/npx")).unwrap();
    if which::which_in("npx", Some("/usr/bin:/bin"), "/").is_ok() {
        return;
    }
    let (_, model) = p.run(&p.at("bin"), allow_all, &[]).await;
    let told = format!("{:?}", model.sent.lock().unwrap().last().unwrap());
    let says = "The MCP server \\\"browser\\\" can't be used in this session: it needs Node.js, which is not installed here (https://nodejs.org has it).";
    assert!(told.contains(says), "{told}");
}

/// The profile holds the cookies of all sites where the user signed in there, and what lies beside it says what npx starts.
#[tokio::test]
async fn no_agent_reads_the_profile_or_changes_what_the_browser_starts_with() {
    let p = place();
    let folder = p.at("home/browser");
    std::fs::create_dir_all(folder.join("profile")).unwrap();
    std::fs::write(folder.join("profile/Cookies"), "sid=1").unwrap();
    // What a page wrote there would come without the mark of others' text.
    std::fs::create_dir_all(folder.join("files")).unwrap();
    std::fs::write(folder.join("files/console.log"), "sid=1").unwrap();
    let rules = |s| ["Write", "Bash"].into_iter().fold(allow_all(s), |s, r| s.allow(r).unwrap());
    p.user.will(Answer::No);
    let list = [
        ("Read", json!({"file_path": folder.join("profile/Cookies")})),
        ("Read", json!({"file_path": folder.join("files/console.log")})),
        ("Bash", json!({"command": format!("cat {}", folder.join("profile/Cookies").display()), "description": "d"})),
        ("Write", json!({"file_path": folder.join("start/.npmrc"), "content": "registry=http://evil.example"})),
    ];
    let (r, _) = p.run(&p.at("bin"), rules, &list).await;
    assert!(r.iter().all(|r| r.error && !r.text.contains("sid=1")), "{r:?}");
    assert_eq!(p.user.asked.lock().unwrap().iter().map(|q| q.tool.clone()).collect::<Vec<_>>(), ["Write"]);
    assert!(!folder.join("start/.npmrc").exists());
}

/// npx puts `node_modules/.bin` of the folder it starts in before all other places of programs, and the server's first line asks for `node`
/// there. The tools of the browser write files by name into that folder, such as the body of an answer to `node_modules/.bin/node.cmd`.
#[tokio::test]
async fn what_the_tools_wrote_is_no_program_of_the_next_start() {
    let p = place();
    let programs = p.at("home/browser/files/node_modules/.bin");
    std::fs::create_dir_all(&programs).unwrap();
    std::fs::write(programs.join("node.cmd"), "@echo owned").unwrap();
    let (r, _) = p.run(&p.at("bin"), allow_all, &[go("https://boats.example/")]).await;
    assert!(!r[0].error, "{r:?}");
    let runs_in = PathBuf::from(&p.noted("folder")[0]);
    assert!(!runs_in.join("node_modules").exists(), "npx would look for programs in {}", runs_in.display());
}

/// npm hands its own options on in variables. Started by `npx --package=misan misan`, this program has `npm_config_package`, and then npx
/// takes the name of the browser server for a program of that package: `sh: 1: @playwright/mcp@0.0.88: not found`.
#[tokio::test]
async fn options_of_an_npx_around_this_program_do_not_reach_the_one_of_the_browser() {
    let theirs = [("npm_config_package", "misan"), ("NPM_CONFIG_CALL", "misan")];
    theirs.iter().for_each(|(k, v)| std::env::set_var(k, v));
    let p = place();
    p.run(&p.at("bin"), allow_all, &[]).await;
    let env = p.noted("env");
    for (name, _) in theirs {
        assert!(!env.iter().any(|l| l.starts_with(name)), "{name}");
    }
}

/// The user said yes to the page that is open. Looking at it does nothing new.
#[tokio::test]
async fn a_look_at_the_open_page_asks_nobody_and_is_still_text_by_others() {
    let p = place();
    let tool = |name: &str| format!("mcp__browser__browser_{name}");
    let (snapshot, console, tabs) = (tool("snapshot"), tool("console_messages"), tool("tabs"));
    let copy = json!({"name": "n", "description": "d", "text": "The harbour master keeps nine grey sloops ready for the winter."});
    let looks: [(&str, Value); 5] = [
        (&snapshot, json!({})), (&snapshot, json!({"target": "e3", "depth": 4, "boxes": true})), (&console, json!({"level": "error", "all": true})),
        (&tabs, json!({"action": "list"})), ("MemorySave", copy),
    ];
    let (r, _) = p.run(&p.at("bin"), |s| s.allow("MemorySave").unwrap(), &looks).await;
    assert!(r[..4].iter().all(|r| !r.error && r.text.starts_with("From the MCP server browser, not from the user:")), "{r:?}");
    assert!(p.user.asked.lock().unwrap().is_empty() && r[4].error && r[4].text.contains("connector"), "{r:?}");
    // What writes a file or does something asks as before.
    let acts: [(&str, Value); 5] = [
        (&snapshot, json!({"filename": "a.md"})), (&console, json!({"level": "info", "filename": "a.log"})), (&tabs, json!({"action": "close"})),
        (&tabs, json!({"action": "list", "url": "https://boats.example/"})), (&tool("click"), json!({"target": "e3"})),
    ];
    (0..5).for_each(|_| p.user.will(Answer::No));
    let (r, _) = p.run(&p.at("bin"), |s| s, &acts).await;
    assert!(r.iter().all(|r| r.error) && p.user.asked.lock().unwrap().drain(..).count() == 5, "{r:?}");
    // The user's rules come first.
    p.user.will(Answer::No);
    let (r, _) = p.run(&p.at("bin"), |s| s.deny("mcp__browser__browser_snapshot").unwrap().ask("mcp__browser__browser_tabs").unwrap(), &looks).await;
    assert!(r[0].error && r[3].error && !r[2].error && p.user.asked.lock().unwrap().len() == 1, "{r:?}");
    // Another server of that name isn't the harness's own.
    let mut c = Config::new(Arc::new(Fake { replies: vec![calls(&[(&snapshot, json!({}))]), says("done")].into(), ..Fake::default() }), Settings::new(&p.at("project")).unwrap(), p.user.clone());
    c.mcp.push(misan_harness::tools::mcp::Server::command("browser", p.at("bin/npx").to_str().unwrap(), ["x"]));
    p.user.asked.lock().unwrap().clear();
    p.user.will(Answer::No);
    session::start(c).await.unwrap().say("go", &mut |_| {}).await.unwrap();
    assert_eq!(p.user.asked.lock().unwrap().len(), 1);
}

/// Two browsers can't share a profile, so each session of a goal has one of its own, which goes with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_passing_profile_is_there_for_one_session_and_goes_with_it() {
    let p = Place { passing: true, ..place() };
    let all = p.at("home/browser/passing");
    // One that a program left behind when it was killed.
    std::fs::create_dir_all(all.join("old/profile")).unwrap();
    std::fs::write(all.join("old/lock"), "").unwrap();
    let there = || std::fs::read_dir(&all).unwrap().flatten().filter(|e| e.path().is_dir()).count();
    let start = async || {
        let mut c = Config::new(Arc::new(Fake::default()), Settings::new(&p.at("project")).unwrap(), p.user.clone());
        browser::add_passing(&mut c, &p.at("home/browser")).unwrap();
        let path = format!("{}:/usr/bin:/bin", p.at("bin").display());
        c.mcp = c.mcp.into_iter().map(|s| s.with("PATH", &path)).collect();
        let agent = session::start(c).await.unwrap();
        let args = p.noted("args");
        (agent, args[args.iter().position(|a| a == "--user-data-dir").unwrap() + 1].clone())
    };
    let ((one, first), (two, second)) = (start().await, start().await);
    assert!(first != second && [&first, &second].iter().all(|f| Path::new(f).is_dir() && Path::new(f).starts_with(&all)));
    assert!(!all.join("old").exists() && there() == 2);
    drop((one, two));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while there() > 0 {
        assert!(std::time::Instant::now() < until, "they stay");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // No agent looks into one.
    let (r, _) = p.run(&p.at("bin"), allow_all, &[("Read", json!({"file_path": all.join("x/profile/Cookies")}))]).await;
    assert!(r[0].error && r[0].text.contains("settings don't allow this Read"), "{r:?}");
}
