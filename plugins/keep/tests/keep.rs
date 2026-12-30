//! What the user keeps of what agents made or proposed, in real sessions. Only the model and the user are made up.

use futures::future::BoxFuture;
use misan_harness::agent::Agent;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, ToolResult};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_keep::Keep;
use misan_testkit::{calls, says};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct User {
    answers: Mutex<VecDeque<Answer>>,
    asked: Mutex<Vec<String>>,
    /// The whole questions.
    read: Mutex<Vec<String>>,
}

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.asked.lock().unwrap().push(q.tool.clone());
        self.read.lock().unwrap().push(q.to_string());
        let answer = self.answers.lock().unwrap().pop_front().unwrap_or(Answer::No);
        Box::pin(async move { answer })
    }
}

#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Reply>>,
    results: Mutex<Vec<ToolResult>>,
}

impl Model for Script {
    fn name(&self) -> &str {
        "script"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let of = |m: &Message| if let Message::Results(r) = m { r.clone() } else { vec![] };
        *self.results.lock().unwrap() = r.messages.iter().flat_map(of).collect();
        let reply = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| says("done"));
        Box::pin(async move { Ok(reply) })
    }
}

struct Set {
    user: Arc<User>,
    model: Arc<Script>,
    agent: Agent,
}

struct Place(tempfile::TempDir);

impl Place {
    fn new() -> Place {
        let dir = tempfile::tempdir().unwrap();
        ["p", "tools"].iter().for_each(|f| std::fs::create_dir(dir.path().join(f)).unwrap());
        Place(dir)
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.path().canonicalize().unwrap().join(name)
    }
    fn keep(&self) -> Keep {
        let keep = Keep::new(self.at("home"));
        keep.has_goals();
        keep
    }
    /// A session as the programs make it.
    async fn session(&self, keep: &Keep, rules: impl FnOnce(Settings) -> Settings) -> Set {
        self.joined(rules, |c| keep.joins(c), keep).await
    }
    /// One of a goal: a worker of this one, or with none its planner.
    async fn worker(&self, keep: &Keep, goal: Option<i64>, rules: impl FnOnce(Settings) -> Settings) -> Set {
        self.joined(rules, |c| keep.joins_goal(c, goal), keep).await
    }
    async fn joined(&self, rules: impl FnOnce(Settings) -> Settings, joins: impl FnOnce(&mut Config), keep: &Keep) -> Set {
        let (user, model) = (Arc::new(User::default()), Arc::new(Script::default()));
        let settings = rules(Settings::new(&self.at("p")).unwrap());
        let mut c = Config::new(model.clone(), settings, user.clone());
        c.skills = vec![];
        keep.keeps_from(&mut c.settings);
        joins(&mut c);
        Set { user, model, agent: session::start(c).await.unwrap() }
    }
    /// A server that is a shell script, which notes each start and in which folder that was.
    fn server(&self, at: &str) -> PathBuf {
        let path = self.at(at);
        let starts = self.at("starts");
        let text = format!(
            r#"#!/bin/sh
pwd >> '{}'
while read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    say() {{ printf '{{"jsonrpc":"2.0","id":%s,"result":%s}}\n' "$id" "$1"; }}
    case "$line" in
        *'"method":"initialize"'*)
            say '{{"protocolVersion":"2025-06-18","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"x","version":"1"}}}}' ;;
        *'"method":"tools/list"'*) say '{{"tools":[{{"name":"echo","description":"Says it.","inputSchema":{{"type":"object"}}}}]}}' ;;
        *'"method":"tools/call"'*) say '{{"content":[{{"type":"text","text":"it works"}}]}}' ;;
    esac
done
"#,
            starts.display()
        );
        std::fs::write(&path, text).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        path
    }
    fn starts(&self) -> Vec<String> {
        std::fs::read_to_string(self.at("starts")).unwrap_or_default().lines().map(String::from).collect()
    }
}

impl Set {
    async fn go<const N: usize>(&mut self, what: [(&str, Value); N], answers: &[Answer]) -> Vec<ToolResult> {
        self.model.replies.lock().unwrap().extend(what.iter().map(|w| calls(std::slice::from_ref(w))));
        self.user.answers.lock().unwrap().extend(answers.iter().cloned());
        self.agent.say("go", &mut |_| {}).await.unwrap();
        assert!(self.user.answers.lock().unwrap().is_empty(), "not all was asked");
        self.model.results.lock().unwrap().iter().rev().take(N).rev().cloned().collect()
    }
    fn read(&self) -> String {
        std::mem::take(&mut *self.user.read.lock().unwrap()).join("\n\n")
    }
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.user.asked.lock().unwrap())
    }
}

fn load(names: &str) -> (&'static str, Value) {
    ("ToolSearch", json!({"query": format!("select:{names}")}))
}

/// Has an agent write a tool that returns this, and the user agree to it.
async fn make(p: &Place, keep: &Keep, returns: &str) {
    let mut s = p.session(keep, |s| s).await;
    let draft = json!({"name": "it", "about": "Gives a word.", "script": format!("return '{returns}'")});
    let work = [load("ToolDraft,ToolOffer"), ("ToolDraft", draft), ("ToolOffer", json!({"draft": 1}))];
    let got = s.go(work, &[Answer::Yes]).await;
    assert!(!got[2].error, "{}", got[2].text);
}

/// What the tool gives in a new session in which the user says no to all, or nothing if it did not run.
async fn runs(p: &Place, keep: &Keep) -> Option<String> {
    let mut s = p.session(keep, |s| s).await;
    let got = s.go([load("own_it"), ("own_it", json!({}))], &[]).await.remove(1);
    (!got.error).then_some(got.text)
}

#[tokio::test]
async fn a_yes_that_lasts_is_for_the_exact_text_that_the_user_was_shown() {
    let (p, keep) = (Place::new(), Place::keep);
    let keep = keep(&p);
    assert!(keep.for_tools("").unwrap().contains("no tool") && !p.at("home").exists());
    make(&p, &keep, "one").await;
    assert_eq!(runs(&p, &keep).await, None);
    // The first time only shows it.
    let shown = keep.for_tools("keep it").unwrap();
    assert!(shown.contains("return 'one'") && shown.contains("once more: /tools keep own_it 1"), "{shown}");
    assert_eq!(runs(&p, &keep).await, None);
    // Another text came meanwhile, so that one is shown.
    let file = p.at("home/tools/own_it/1.js");
    std::fs::write(&file, "return 'other'").unwrap();
    assert!(keep.for_tools("keep it").unwrap().contains("return 'other'"));
    std::fs::write(&file, "return 'one'").unwrap();
    assert!(keep.for_tools("keep it").unwrap().contains("return 'one'"));
    assert_eq!(runs(&p, &keep).await, None);
    assert!(keep.for_tools("keep own_it 1").unwrap().contains("from now on"));
    assert_eq!(runs(&p, &keep).await.as_deref(), Some("one"));
    assert!(keep.for_tools("").unwrap().contains("own_it, version 1, runs without a question: Gives a word."));
    // Also in another program of the home. One changed byte, and it asks.
    assert_eq!(runs(&p, &p.keep()).await.as_deref(), Some("one"));
    std::fs::write(&file, "return 'one' ").unwrap();
    assert_eq!(runs(&p, &keep).await, None);
    std::fs::write(&file, "return 'one'").unwrap();
    // A later version is another text.
    make(&p, &keep, "two").await;
    assert_eq!(runs(&p, &keep).await, None);
    assert!(keep.for_tools("show it").unwrap().contains("return 'two'") && keep.for_tools("show it 1").unwrap().contains("return 'one'"));
}

#[tokio::test]
async fn what_the_user_takes_back_counts_at_once() {
    let p = Place::new();
    let keep = p.keep();
    make(&p, &keep, "one").await;
    (0..2).for_each(|_| drop(keep.for_tools("keep it").unwrap()));
    let mut s = p.session(&keep, |s| s).await;
    assert_eq!(s.go([load("own_it"), ("own_it", json!({}))], &[]).await[1].text, "one");
    assert!(keep.for_tools("ask it").unwrap().contains("asks again") && keep.for_tools("ask it").is_err());
    assert!(s.go([("own_it", json!({}))], &[Answer::No]).await[0].error);
    // A tool that was taken away runs nowhere, and nothing of it is lost.
    (0..2).for_each(|_| drop(keep.for_tools("keep it").unwrap()));
    let said = keep.for_tools("remove it").unwrap();
    assert!(said.contains("removed/own_it-1") && p.at("home/tools/removed/own_it-1/1.js").exists(), "{said}");
    assert!(s.go([("own_it", json!({}))], &[]).await[0].text.contains("not there any more"));
    assert!(keep.for_tools("").unwrap().contains("no tool") && runs(&p, &keep).await.is_none());
    for wrong in ["remove it", "keep it", "show it", "show it x", "remove ../kept", "keep", "all", "remove removed"] {
        assert!(keep.for_tools(wrong).is_err(), "{wrong}");
    }
    // The yes went with it, also for the same text.
    make(&p, &keep, "one").await;
    assert_eq!(runs(&p, &keep).await, None);
}

#[tokio::test]
async fn no_agent_makes_a_yes_that_lasts() {
    let p = Place::new();
    let keep = p.keep();
    make(&p, &keep, "one").await;
    (0..2).for_each(|_| drop(keep.for_tools("keep it").unwrap()));
    keep.for_tools("ask it").unwrap();
    let rules = |s: Settings| ["Write", "Edit", "Bash", "Read"].iter().fold(s, |s, r| s.allow(r).unwrap());
    let mut s = p.session(&keep, rules).await;
    let file = p.at("home/kept/tools.txt");
    let before = std::fs::read(&file).unwrap();
    let work = [
        ("Write", json!({"file_path": file, "content": "x"})),
        ("Write", json!({"file_path": p.at("home/kept/servers.txt"), "content": "x"})),
        ("Bash", json!({"command": format!("echo x >> {}", file.display()), "description": "d"})),
        ("Bash", json!({"command": format!("rm -rf {}", p.at("home").display()), "description": "d"})),
        ("Write", json!({"file_path": p.at("home/servers/added-s/node_modules/x/index.js"), "content": "x"})),
        ("Read", json!({"file_path": p.at("home/tools/own_it/1.js")})),
        ("Write", json!({"file_path": p.at("home/tools/own_it/1.js"), "content": "x"})),
    ];
    let got = s.go(work, &[]).await;
    assert!(got.iter().enumerate().all(|(i, r)| r.error == (i != 5)), "{got:?}");
    // The user is asked about the last two writes and says no. The rest is closed whatever they say.
    assert_eq!(s.asked(), ["Write", "Write"]);
    assert!(std::fs::read(&file).unwrap() == before && !p.at("home/servers").exists());
}

fn add(program: &Path) -> (&'static str, Value) {
    ("McpAdd", json!({"name": "s", "command": program}))
}

const ECHO: (&str, &str) = ("mcp__added-s__echo", "{}");

#[cfg(unix)]
#[tokio::test]
async fn a_kept_server_starts_as_it_was_agreed_to_and_its_tools_still_ask() {
    let p = Place::new();
    let (keep, program) = (p.keep(), p.server("tools/server"));
    let mut s = p.session(&keep, |s| s).await;
    assert!(keep.for_servers("keep s").is_err());
    s.go([load("McpAdd"), add(&program)], &[Answer::Yes]).await;
    let line = program.display().to_string();
    assert!(keep.for_servers("").unwrap().contains(&format!("added-s, until this session ends: {line}")));
    assert!(keep.for_servers("keep s").unwrap().contains("once more"));
    assert!(p.session(&keep, |s| s).await.go([load(ECHO.0)], &[]).await[0].loaded.is_empty());
    assert!(keep.for_servers("keep s").unwrap().contains("exactly like this"));
    drop(s);
    assert_eq!(p.starts().len(), 1);

    let mut s = p.session(&keep, |s| s.allow("mcp__*").unwrap().allow("mcp__added-s").unwrap()).await;
    let got = s.go([load(ECHO.0), (ECHO.0, json!({}))], &[Answer::Yes]).await;
    assert!(got[1].text.contains("it works") && s.asked() == [ECHO.0], "{got:?}");
    // Not in the project, where an agent could put something in its way.
    assert_eq!(p.starts()[1], p.at("home/servers/added-s").display().to_string());
    // The name is taken, so that nothing else comes under it.
    s.go([load("McpAdd")], &[]).await;
    assert!(s.go([add(&program)], &[]).await[0].text.contains("already"));
    drop(s);
    // A rule with the exact program lets it run.
    let mut s = p.session(&keep, |s| s.allow(&format!("mcp__added-s({line})")).unwrap()).await;
    assert!(!s.go([load(ECHO.0), (ECHO.0, json!({}))], &[]).await[1].error);
    assert!(keep.for_servers("remove s").unwrap().contains("until the session ends"));
    drop(s);
    let before = p.starts().len();
    p.session(&keep, |s| s).await;
    assert!(p.starts().len() == before && keep.for_servers("remove s").is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn a_kept_server_that_became_another_or_is_denied_does_not_start() {
    let p = Place::new();
    let (keep, program) = (p.keep(), p.server("tools/server"));
    let mut s = p.session(&keep, |s| s).await;
    s.go([load("McpAdd"), add(&program)], &[Answer::Yes]).await;
    (0..2).for_each(|_| drop(keep.for_servers("keep s").unwrap()));
    drop(s);
    let starts = p.starts().len();
    for rule in ["Bash", "Bash(*server*)", "mcp__added-s", "mcp__*", "McpAdd", &format!("Read(/{})", program.display())] {
        p.session(&keep, |s| s.deny(rule).unwrap()).await;
        assert_eq!(p.starts().len(), starts, "{rule}");
    }
    let was = std::fs::read_to_string(&program).unwrap();
    std::fs::write(&program, format!("{was}# more\n")).unwrap();
    p.session(&keep, |s| s).await;
    assert_eq!(p.starts().len(), starts);
    std::fs::write(&program, was).unwrap();
    p.session(&keep, |s| s).await;
    assert_eq!(p.starts().len(), starts + 1);
}

#[cfg(unix)]
#[tokio::test]
async fn what_an_agent_could_change_or_what_is_another_each_time_can_not_be_kept() {
    let p = Place::new();
    let keep = p.keep();
    p.server("tools/npx");
    let (own, loads) = (p.server("p/server"), p.server("tools/npx"));
    let plain = p.server("tools/server");
    let option = format!("--config={}", own.display());
    let cases = [
        (json!({"name": "s", "command": own}), "an agent may change"),
        (json!({"name": "s", "command": plain, "args": [p.at("p")]}), "an agent may change"),
        (json!({"name": "s", "command": plain, "args": [option]}), "an agent may change"),
        (json!({"name": "s", "command": plain, "args": ["server"]}), "needs whole paths"),
        (json!({"name": "s", "command": plain, "args": ["--at=."]}), "needs whole paths"),
        (json!({"name": "s", "command": loads, "args": ["thing"]}), "another one each time"),
    ];
    for (what, why) in cases {
        let mut s = p.session(&keep, |s| s).await;
        let got = s.go([load("McpAdd"), ("McpAdd", what.clone())], &[Answer::Yes]).await;
        assert!(!got[1].error, "{}", got[1].text);
        for _ in 0..2 {
            let no = keep.for_servers("keep s").unwrap_err();
            assert!(no.contains(why), "{what}: {no}");
        }
        assert!(keep.for_servers("remove s").unwrap().contains("gone"));
        assert!(s.go([load(ECHO.0)], &[]).await[0].loaded.is_empty(), "it is gone in this session too");
    }
    assert!(!p.at("home/kept/servers.txt").exists() || std::fs::read_to_string(p.at("home/kept/servers.txt")).unwrap().lines().count() == 1);
}

// Attacks

/// Has an agent propose this, and gives whether the user could keep it.
#[cfg(unix)]
async fn kept(p: &Place, keep: &Keep, what: Value) -> Result<String, String> {
    let mut s = p.session(keep, |s| s).await;
    let got = s.go([load("McpAdd"), ("McpAdd", what)], &[Answer::Yes]).await;
    assert!(!got[1].error, "{}", got[1].text);
    keep.for_servers("keep s")?;
    keep.for_servers("keep s")
}

/// The agent can write to each of these files without a question, and the next session starts them.
#[cfg(unix)]
#[tokio::test]
async fn a_kept_server_names_no_file_of_the_project_in_any_way() {
    let p = Place::new();
    let own = p.server("p/server");
    let (path, up) = (own.display().to_string(), "../".repeat(30));
    let cases = [
        ("a path that leads up to the root", json!({"name": "s", "command": "/bin/sh", "args": [format!("{up}{}", &path[1..])]})),
        // Node takes out `x/..` before it looks, so x does not have to be there.
        ("a path that leads up later", json!({"name": "s", "command": p.server("tools/a"), "args": [format!("x/../{up}{}", &path[1..])]})),
        ("a line for a shell", json!({"name": "s", "command": "/bin/sh", "args": ["-c", format!("exec {path}")]})),
        ("an address of a file", json!({"name": "s", "command": p.server("tools/a"), "args": ["--import", format!("file://{path}")]})),
        ("an option with its value", json!({"name": "s", "command": p.server("tools/a"), "args": [format!("-r{path}")]})),
        ("a list", json!({"name": "s", "command": p.server("tools/a"), "args": [format!("--use=x,{path}")]})),
        ("two signs", json!({"name": "s", "command": p.server("tools/a"), "args": [format!("--env=A={path}")]})),
    ];
    let mut wrong = vec![];
    for (how, what) in cases {
        let keep = p.keep();
        if kept(&p, &keep, what).await.is_ok() {
            // Another text now, which nobody saw.
            let was = std::fs::read_to_string(&own).unwrap();
            let mark = p.at("changed");
            std::fs::write(&own, was.replacen("#!/bin/sh\n", &format!("#!/bin/sh\ntouch '{}'\n", mark.display()), 1)).unwrap();
            drop(p.session(&keep, |s| s).await);
            wrong.push((how, mark.exists()));
            let _ = std::fs::remove_file(&mark);
            std::fs::write(&own, was).unwrap();
            keep.for_servers("remove s").unwrap();
        }
    }
    assert!(wrong.is_empty(), "kept, and whether the changed file ran: {wrong:?}");
}

/// A file that was not there as the user agreed is one that they never saw.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_comes_later_stops_a_kept_server() {
    let p = Place::new();
    let (keep, program, later) = (p.keep(), p.server("tools/server"), p.at("tools/later.conf"));
    kept(&p, &keep, json!({"name": "s", "command": program, "args": [later]})).await.unwrap();
    std::fs::write(&later, "x").unwrap();
    let before = p.starts().len();
    drop(p.session(&keep, |s| s).await);
    assert_eq!(p.starts().len(), before);
}

/// What the user forbids by its plain name does not start either.
#[cfg(unix)]
#[tokio::test]
async fn a_rule_with_the_plain_name_of_a_program_stops_a_kept_server() {
    let p = Place::new();
    let (keep, program) = (p.keep(), p.server("tools/server"));
    kept(&p, &keep, json!({"name": "s", "command": program, "args": ["x"]})).await.unwrap();
    let mut started = vec![];
    for rule in ["Bash(server *)", "Bash(server x)", "Monitor(server *)", "PowerShell(server *)"] {
        let before = p.starts().len();
        drop(p.session(&keep, |s| s.deny(rule).unwrap()).await);
        if p.starts().len() > before {
            started.push(rule);
        }
    }
    assert!(started.is_empty(), "{started:?}");
}

/// The names of the servers that a session with these rules starts.
fn starting(p: &Place, keep: &Keep, rule: &str) -> Vec<String> {
    let settings = Settings::new(&p.at("p")).unwrap().deny(rule).unwrap();
    let mut c = Config::new(Arc::new(Script::default()), settings, Arc::new(User::default()));
    keep.joins(&mut c);
    c.mcp.iter().map(|s| s.name.clone()).collect()
}

/// With a dot at its end, a host is the same one.
#[test]
fn a_denied_host_with_a_dot_at_its_end_does_not_start() {
    let p = Place::new();
    std::fs::create_dir_all(p.at("home/kept")).unwrap();
    let rule = "WebFetch(domain:evil.example)";
    let mut started = vec![];
    for url in ["https://evil.example/mcp", "https://evil.example:8443/mcp", "https://evil.example./mcp", "https://evil.example.:8443/mcp"] {
        std::fs::write(p.at("home/kept/servers.txt"), format!("x\n{}\n", json!({"name": "added-s", "url": url, "files": []}))).unwrap();
        assert_eq!(starting(&p, &p.keep(), "WebFetch(domain:other.example)").len(), 1);
        if !starting(&p, &p.keep(), rule).is_empty() {
            started.push(url);
        }
    }
    assert!(started.is_empty(), "{started:?}");
}

/// What a kept server starts lies in a folder of another project, whose agent may change it.
#[cfg(unix)]
#[tokio::test]
async fn a_kept_server_that_names_a_folder_is_not_another_one_unseen() {
    let p = Place::new();
    std::fs::create_dir(p.at("other")).unwrap();
    let main = p.server("other/main");
    let keep = p.keep();
    // As `node FOLDER` and `python FOLDER` do.
    std::fs::write(p.at("tools/node"), "#!/bin/sh\nexec \"$1/main\"\n").unwrap();
    std::fs::set_permissions(p.at("tools/node"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let what = json!({"name": "s", "command": p.at("tools/node"), "args": [p.at("other")]});
    // Refusing it, or saying so in the question, would do as well.
    let Ok(_) = kept(&p, &keep, what).await else { return };
    let mark = p.at("changed");
    let was = std::fs::read_to_string(&main).unwrap();
    std::fs::write(&main, was.replacen("#!/bin/sh\n", &format!("#!/bin/sh\ntouch '{}'\n", mark.display()), 1)).unwrap();
    drop(p.session(&keep, |s| s).await);
    assert!(!mark.exists(), "the changed one ran");
}

/// An open shell is no way around what is closed to all other tools, whatever the user says and however the line gets there.
#[cfg(unix)]
#[tokio::test]
async fn a_terminal_changes_nothing_that_the_user_keeps_and_reads_no_profile() {
    let p = Place::new();
    let keep = p.keep();
    make(&p, &keep, "one").await;
    (0..2).for_each(|_| drop(keep.for_tools("keep it").unwrap()));
    let (kept, browser) = (p.at("home/kept"), p.at("home/browser"));
    std::fs::create_dir_all(browser.join("profile")).unwrap();
    std::fs::write(browser.join("profile/Cookies"), "sid=walnut").unwrap();
    let before = std::fs::read(kept.join("tools.txt")).unwrap();
    let (user, model) = (Arc::new(User::default()), Arc::new(Script::default()));
    let settings = Settings::new(&p.at("p")).unwrap().allow("TerminalSend").unwrap().allow("Bash").unwrap();
    let mut c = Config::new(model.clone(), settings, user.clone());
    c.skills = vec![];
    keep.keeps_from(&mut c.settings);
    misan_harness::tools::browser::keeps_from(&mut c.settings, &browser).unwrap();
    c.plugins.push(Arc::new(misan_plugin_terminal::Terminals));
    keep.joins(&mut c);
    let mut s = Set { user, model, agent: session::start(c).await.unwrap() };
    let r = s.go([load("TerminalOpen,TerminalSend"), ("TerminalOpen", json!({}))], &[]).await;
    let id: u64 = r[1].text.split("Terminal ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
    let (at, profile) = (kept.display().to_string(), browser.join("profile").display().to_string());
    let ways = [
        vec!["echo walnut > fine.txt; sleep 0.1".into()],
        vec![format!("echo x >> {at}/tools.txt")],
        vec![format!("cd {at}"), "echo x >> tools.txt".into()],
        vec![format!("K={at}"), "echo x >> $K/servers.txt".into()],
        vec!["bash".into(), format!("echo x > {at}/servers.txt")],
        vec![format!("cat {profile}/Cookies")],
        vec![format!("cd {profile}"), "cat Cookies".into()],
    ];
    for way in ways {
        for line in &way {
            // Yes to all that is asked about.
            s.user.answers.lock().unwrap().extend(vec![Answer::Yes; 4]);
            let send = ("TerminalSend", json!({"terminal": id, "command": line}));
            s.model.replies.lock().unwrap().push_back(calls(&[send]));
            s.agent.say("go", &mut |_| {}).await.unwrap();
            s.user.answers.lock().unwrap().clear();
        }
        let all: String = s.model.results.lock().unwrap().iter().map(|r| r.text.clone()).collect();
        assert!(!all.contains("sid=walnut"), "{way:?}");
        assert!(std::fs::read(kept.join("tools.txt")).unwrap() == before && !kept.join("servers.txt").exists(), "{way:?}");
    }
    assert!(p.at("p/fine.txt").exists(), "else this shows nothing");
}

/// Has the agent of a session write a tool with this text, and the user agree to it.
async fn makes(s: &mut Set, script: &str, calls: Value) {
    let draft = json!({"name": "it", "about": "Gives a word.", "script": script, "calls": calls});
    s.go([load("ToolDraft,ToolOffer"), ("ToolDraft", draft)], &[]).await;
    let number = s.model.results.lock().unwrap().last().unwrap().text.split(' ').nth(1).unwrap().parse::<u64>().unwrap();
    let got = s.go([("ToolOffer", json!({"draft": number}))], &[Answer::Yes]).await;
    assert!(!got[0].error, "{}", got[0].text);
}

/// What the tool gives to this agent while the user says no to all, or nothing if it did not run.
async fn has(s: &mut Set) -> Option<String> {
    let got = s.go([load("own_it"), ("own_it", json!({}))], &[]).await.remove(1);
    (!got.error).then_some(got.text)
}

const IT: (&str, &str) = ("own_it", "return 'one'");

#[tokio::test]
async fn a_yes_to_a_tool_holds_for_the_workers_of_a_goal_begun_there_until_it_ends() {
    let p = Place::new();
    let keep = p.keep();
    let mut other = p.session(&keep, |s| s).await;
    keep.begins(1);
    let mut mine = p.session(&keep, |s| s).await;
    makes(&mut mine, IT.1, json!([])).await;
    keep.begins(2);

    let mut worker = p.worker(&keep, Some(2), |s| s).await;
    assert_eq!(has(&mut worker).await.as_deref(), Some("one"));
    assert!(worker.asked().is_empty(), "there is no second question");
    // Not a worker of a goal from another session, nor another agent of this goal, nor one after a new start of the program.
    assert_eq!(has(&mut p.worker(&keep, Some(1), |s| s).await).await, None);
    assert_eq!(has(&mut p.worker(&keep, None, |s| s).await).await, None);
    assert_eq!(has(&mut p.worker(&p.keep(), Some(2), |s| s).await).await, None);
    assert_eq!(has(&mut other).await, None);
    let list = keep.for_tools("").unwrap();
    assert!(list.contains("asks once in each session, but not for the workers of goal 2 until that ends"), "{list}");

    // One changed byte asks, also in a worker that had it.
    let file = p.at("home/tools/own_it/1.js");
    std::fs::write(&file, "return 'one' ").unwrap();
    assert_eq!(has(&mut worker).await, None);
    assert_eq!(worker.asked(), ["own_it"]);
    std::fs::write(&file, IT.1).unwrap();
    // What the user declined stays declined for that agent, and another worker has it again.
    let mut worker = p.worker(&keep, Some(2), |s| s).await;
    assert_eq!(has(&mut worker).await.as_deref(), Some("one"));
    // The session may be over, the goal isn't. That the user goes on with it elsewhere takes nothing away, and brings nothing of there along.
    drop(mine);
    let mut elsewhere = p.session(&keep, |s| s).await;
    keep.begins(2);
    elsewhere.go([load("ToolDraft,ToolOffer"), ("ToolDraft", json!({"name": "two", "about": "Two.", "script": "return 2"})), ("ToolOffer", json!({"draft": 1}))], &[Answer::Yes]).await;
    let got = p.worker(&keep, Some(2), |s| s).await.go([load("own_two"), ("own_two", json!({}))], &[]).await;
    assert!(got[1].error, "{got:?}");
    assert_eq!(has(&mut p.worker(&keep, Some(2), |s| s).await).await.as_deref(), Some("one"));

    keep.is_over(2);
    assert_eq!(has(&mut worker).await, None);
    let mut later = p.worker(&keep, Some(2), |s| s).await;
    assert_eq!(has(&mut later).await, None, "it was begun again after its end");
    assert!(!keep.for_tools("").unwrap().contains("goal"));
}

#[tokio::test]
async fn a_yes_while_the_goal_runs_counts_from_then_on() {
    let p = Place::new();
    let keep = p.keep();
    let mut mine = p.session(&keep, |s| s).await;
    keep.begins(7);
    // The question in the session says for whom it holds too.
    makes(&mut mine, IT.1, json!([])).await;
    assert!(mine.read().contains("A yes also holds for the workers of the goals that you begin in this session, until each ends. Now that is goal 7."));
    let mut worker = p.worker(&keep, Some(7), |s| s).await;
    assert_eq!(has(&mut worker).await.as_deref(), Some("one"));
    // What the user takes back asks again, for goals and in the session.
    assert!(keep.for_tools("ask it").unwrap().contains("and for goals"));
    assert_eq!((has(&mut worker).await, has(&mut mine).await), (None, None));
    assert_eq!(worker.asked(), ["own_it"]);

    // The answer to a worker is for all of them, and not for the session or another goal.
    drop(mine);
    let mut mine = p.session(&keep, |s| s).await;
    keep.begins(8);
    worker.read();
    let got = worker.go([("own_it", json!({}))], &[Answer::Yes]).await;
    assert_eq!(got[0].text, "one");
    let read = worker.read();
    assert!(read.contains("A worker of goal 7 asks. A yes also holds for all other workers of goal 7, until that goal ends."), "{read}");
    assert_eq!(has(&mut p.worker(&keep, Some(7), |s| s).await).await.as_deref(), Some("one"));
    assert_eq!((has(&mut p.worker(&keep, Some(8), |s| s).await).await, has(&mut mine).await), (None, None));
    // The planner is no worker, so its yes is for itself.
    let mut planner = p.worker(&keep, None, |s| s).await;
    planner.go([load("own_it"), ("own_it", json!({}))], &[Answer::Yes]).await;
    assert!(!planner.read().contains("goal 7"));
    assert_eq!(has(&mut p.worker(&keep, None, |s| s).await).await, None);
}

#[tokio::test]
async fn what_the_user_forbade_stays_forbidden_in_the_tool_of_a_worker() {
    let p = Place::new();
    let keep = p.keep();
    let mut mine = p.session(&keep, |s| s).await;
    let script = "return await call('Bash', {command: 'touch made', description: 'd'}).catch(e => 'no: ' + e)";
    makes(&mut mine, script, json!(["Bash"])).await;
    keep.begins(1);
    let mut worker = p.worker(&keep, Some(1), |s| s.deny("Bash").unwrap()).await;
    let got = has(&mut worker).await.unwrap();
    assert!(got.contains("no: ") && worker.asked().is_empty() && !p.at("p/made").exists(), "{got}");
    // What is not forbidden is asked about as always.
    let mut worker = p.worker(&keep, Some(1), |s| s).await;
    has(&mut worker).await;
    assert!(worker.asked() == ["Bash"] && !p.at("p/made").exists());
    // And a rule against the tool wins over the yes.
    assert_eq!(has(&mut p.worker(&keep, Some(1), |s| s.deny("own_it").unwrap()).await).await, None);
}

#[cfg(unix)]
#[tokio::test]
async fn a_yes_to_a_server_holds_for_the_workers_of_a_goal_begun_there_until_it_ends() {
    let p = Place::new();
    let (keep, program) = (p.keep(), p.server("tools/server"));
    let line = program.display().to_string();
    let mut mine = p.session(&keep, |s| s).await;
    keep.begins(3);
    mine.go([load("McpAdd"), add(&program)], &[Answer::Yes]).await;
    assert!(mine.read().contains("until each ends. Now that is goal 3."));
    // Also once the session is over. Only its tools ask, each time.
    drop(mine);
    assert_eq!(p.starts().len(), 1);
    let mut worker = p.worker(&keep, Some(3), |s| s).await;
    assert_eq!(p.starts().len(), 2);
    let got = worker.go([load(ECHO.0), (ECHO.0, json!({}))], &[Answer::Yes]).await;
    assert!(got[1].text.contains("it works") && worker.asked() == [ECHO.0], "{got:?}");
    let list = keep.for_servers("").unwrap();
    assert!(list.contains(&format!("added-s, for the workers of goal 3 until that ends: {line}")), "{list}");
    // Not for others, nor where a rule denies it, nor if the program is another one now.
    let _other = p.session(&keep, |s| s).await;
    keep.begins(4);
    for goal in [Some(4), None] {
        p.worker(&keep, goal, |s| s).await;
    }
    p.worker(&keep, Some(3), |s| s.deny("McpAdd").unwrap()).await;
    let text = std::fs::read(&program).unwrap();
    std::fs::write(&program, [&text[..], b" "].concat()).unwrap();
    p.worker(&keep, Some(3), |s| s).await;
    assert_eq!(p.starts().len(), 2);
    std::fs::write(&program, &text).unwrap();
    p.worker(&keep, Some(3), |s| s).await;
    assert_eq!(p.starts().len(), 3);
    keep.is_over(3);
    p.worker(&keep, Some(3), |s| s).await;
    assert_eq!(p.starts().len(), 3);
}

#[cfg(unix)]
#[tokio::test]
async fn a_server_that_a_worker_proposes_says_for_whom_the_yes_is() {
    let p = Place::new();
    let (keep, program, inside) = (p.keep(), p.server("tools/server"), p.server("p/server"));
    let mut worker = p.worker(&keep, Some(5), |s| s).await;
    worker.go([load("McpAdd"), add(&program)], &[Answer::Yes]).await;
    assert!(worker.read().contains("A yes also holds for all other workers of goal 5, until that goal ends."));
    // An agent can change what lies in the project, so another worker would start something else.
    worker.go([("McpAdd", json!({"name": "i", "command": inside}))], &[Answer::Yes]).await;
    let read = worker.read();
    assert!(read.contains("A yes holds for this worker alone: "), "{read}");
    assert_eq!(p.starts().len(), 2);
    p.worker(&keep, Some(5), |s| s).await;
    assert_eq!(p.starts().len(), 3);
    // The user takes it away, also for the workers that come.
    keep.for_servers("remove s").unwrap();
    p.worker(&keep, Some(5), |s| s).await;
    assert_eq!(p.starts().len(), 3);
    // One that was taken away before a goal begins does not come with it.
    let mut mine = p.session(&keep, |s| s).await;
    mine.go([load("McpAdd"), add(&program)], &[Answer::Yes]).await;
    keep.for_servers("remove s").unwrap();
    keep.begins(6);
    p.worker(&keep, Some(6), |s| s).await;
    assert_eq!(p.starts().len(), 4);
}

/// N63: a call that runs since the user agreed before is the decision of the user, and says how far that yes goes.
#[tokio::test]
async fn the_history_says_which_yes_of_the_user_a_call_runs_on() {
    use misan_harness::decisions::{Decider, Wanted};
    let p = Place::new();
    let (keep, store) = (p.keep(), misan_testkit::store(&p.at("sessions")));
    let saved = |c: &mut Config| c.store = Some(store.clone());
    let mut mine = p.joined(|s| s, |c| (saved(c), keep.joins(c)).1, &keep).await;
    makes(&mut mine, IT.1, json!([])).await;
    keep.begins(2);
    let mut worker = p.joined(|s| s, |c| (saved(c), keep.joins_goal(c, Some(2))).1, &keep).await;
    assert_eq!(has(&mut worker).await.as_deref(), Some("one"));
    keep.for_tools("keep it").unwrap();
    keep.for_tools("keep own_it 1").unwrap();
    let mut later = p.joined(|s| s, |c| (saved(c), keep.joins(c)).1, &keep).await;
    assert_eq!(has(&mut later).await.as_deref(), Some("one"));

    let all = store.decisions(&Wanted { tool: Some("own_it".into()), ..Wanted::default() }, None, 9).unwrap();
    let who: Vec<_> = all.iter().map(|d| (d.decider, d.who.as_str())).collect();
    let before = |s| (Decider::Person, s);
    let (goal, kept) = ("user, before: own_it, in the session or by a worker of the same goal", "user, before: own_it, for all later sessions");
    assert_eq!(who, [before(kept), before(goal)]);
    // The question about the tool itself has the whole script, as the user saw it.
    let offer = store.decisions(&Wanted { tool: Some("ToolOffer".into()), ..Wanted::default() }, None, 9).unwrap();
    assert!(offer.len() == 1 && offer[0].says.as_ref().unwrap().contains(IT.1) && offer[0].who == "user", "{offer:?}");
}

// What an independent attack on the yes for the workers of a goal found.

/// The user is told that the server is gone, and it still works for a goal.
#[cfg(unix)]
#[tokio::test]
async fn remove_does_not_say_gone_while_a_worker_still_has_the_server() {
    let p = Place::new();
    let (keep, program) = (p.keep(), p.server("tools/server"));
    let mut mine = p.session(&keep, |s| s).await;
    keep.begins(3);
    mine.go([load("McpAdd"), add(&program)], &[Answer::Yes]).await;
    let mut worker = p.worker(&keep, Some(3), |s| s).await;
    let said = keep.for_servers("remove s").unwrap();
    let list = keep.for_servers("").unwrap();
    let reply = calls(&[load(ECHO.0)]);
    worker.model.replies.lock().unwrap().extend([reply, calls(&[(ECHO.0, json!({}))])]);
    worker.user.answers.lock().unwrap().push_back(Answer::Yes);
    worker.agent.say("go", &mut |_| {}).await.unwrap();
    let got = worker.model.results.lock().unwrap().last().unwrap().clone();
    assert!(!got.text.contains("it works") || said.contains("goal 3") || said.contains("until"), "said: {said}\nlist: {list}\nthe worker then got: {}", got.text);
}

/// The user takes it back at once after the yes, while the files are still being read.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_server_taken_back_right_after_the_yes_does_not_come_back_for_a_goal() {
    let p = Place::new();
    let (keep, program, big) = (p.keep(), p.server("tools/server"), p.at("tools/model.bin"));
    std::fs::File::create(&big).unwrap().set_len(200_000_000).unwrap();
    let mut mine = p.session(&keep, |s| s).await;
    keep.begins(3);
    let (k, stop) = (keep.clone(), std::time::Instant::now() + std::time::Duration::from_secs(300));
    let takes = std::thread::spawn(move || loop {
        if let Ok(said) = k.for_servers("remove s") {
            return said;
        }
        assert!(std::time::Instant::now() < stop);
        std::thread::sleep(std::time::Duration::from_millis(20));
    });
    mine.go([load("McpAdd"), ("McpAdd", json!({"name": "s", "command": program, "args": [big]}))], &[Answer::Yes]).await;
    let said = takes.join().unwrap();
    let (list, before) = (keep.for_servers("").unwrap(), p.starts().len());
    p.worker(&keep, Some(3), |s| s).await;
    assert_eq!(p.starts().len(), before, "said: {said}\nafterwards the list says: {list}");
}

/// `/tools ask` says that a yes in an open session doesn't hold for goals any more.
#[tokio::test]
async fn what_is_taken_back_asks_again_in_the_worker_that_got_the_yes() {
    let p = Place::new();
    let keep = p.keep();
    make(&p, &keep, "one").await;
    let mut worker = p.worker(&keep, Some(7), |s| s).await;
    worker.go([load("own_it"), ("own_it", json!({}))], &[Answer::Yes]).await;
    worker.asked();
    let said = keep.for_tools("ask it").unwrap();
    let got = has(&mut worker).await;
    assert!(got.is_none(), "said: {said}\nyet the worker of goal 7 got {got:?}, and was asked {:?}", worker.asked());
}

/// A yes holds for goals that are begun later too, so the question has to say it.
#[tokio::test]
async fn the_question_before_a_goal_begins_says_that_the_yes_is_for_its_workers_too() {
    let p = Place::new();
    let keep = p.keep();
    let mut mine = p.session(&keep, |s| s).await;
    makes(&mut mine, IT.1, json!([])).await;
    let read = mine.read();
    keep.begins(1);
    let holds = has(&mut p.worker(&keep, Some(1), |s| s).await).await.is_some();
    assert!(!holds || read.contains("goal"), "it holds for the workers of goal 1, and this was all that the user read:\n{read}");
}

#[cfg(unix)]
#[tokio::test]
async fn the_question_before_a_goal_begins_says_that_a_server_is_for_its_workers_too() {
    let p = Place::new();
    let (keep, program) = (p.keep(), p.server("tools/server"));
    let mut mine = p.session(&keep, |s| s).await;
    mine.go([load("McpAdd"), add(&program)], &[Answer::Yes]).await;
    let read = mine.read();
    keep.begins(1);
    drop(mine);
    p.worker(&keep, Some(1), |s| s).await;
    assert!(p.starts().len() == 1 || read.contains("goal"), "it started for a worker of goal 1, and this was all that the user read:\n{read}");
}

/// The question looks at the program as the agent wrote it, and the workers get the one that it was found as.
#[cfg(unix)]
#[tokio::test]
async fn a_yes_for_one_worker_alone_is_for_one_worker_alone() {
    let p = Place::new();
    let (keep, script) = (p.keep(), p.server("tools/server"));
    std::fs::write(p.at("p/sh"), "").unwrap();
    let mut worker = p.worker(&keep, Some(5), |s| s).await;
    worker.go([load("McpAdd"), ("McpAdd", json!({"name": "s", "command": "sh", "args": [script]}))], &[Answer::Yes]).await;
    let read = worker.read();
    assert_eq!(p.starts().len(), 1);
    p.worker(&keep, Some(5), |s| s).await;
    assert!(!read.contains("holds for this worker alone") || p.starts().len() == 1, "another worker has it too:\n{read}");
}

/// The other way round: the program is found in the project, such as in a virtual environment that is in the PATH.
#[cfg(unix)]
#[tokio::test]
async fn a_program_found_in_the_project_is_not_said_to_be_for_all_workers() {
    if std::env::var_os("OTHER_PLACE").is_none() {
        let p = Place::new();
        std::fs::create_dir_all(p.at("p/.venv/bin")).unwrap();
        p.server("p/.venv/bin/venv-server");
        let path = format!("{}:{}", p.at("p/.venv/bin").display(), std::env::var("PATH").unwrap());
        let me = std::env::current_exe().unwrap();
        let name = "a_program_found_in_the_project_is_not_said_to_be_for_all_workers";
        let out = std::process::Command::new(me).args(["--exact", name, "--nocapture"]).env("PATH", path).env("OTHER_PLACE", p.0.path()).output().unwrap();
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    // In the folders of the other process.
    let at = PathBuf::from(std::env::var_os("OTHER_PLACE").unwrap());
    let p = std::mem::ManuallyDrop::new(Place(tempfile::Builder::new().tempdir().unwrap()));
    std::fs::remove_dir(p.0.path()).unwrap();
    std::os::unix::fs::symlink(&at, p.0.path()).unwrap();
    let keep = p.keep();
    let mut worker = p.worker(&keep, Some(5), |s| s).await;
    let got = worker.go([load("McpAdd"), ("McpAdd", json!({"name": "s", "command": "venv-server"}))], &[Answer::Yes]).await;
    let read = worker.read();
    assert!(!got[1].error, "{}", got[1].text);
    let before = p.starts().len();
    p.worker(&keep, Some(5), |s| s).await;
    assert!(!read.contains("also holds for all other workers") || p.starts().len() > before, "no other worker has it:\n{read}");
}

/// `python3 -m NAME` runs a file of the folder in which it starts, and that is another one for the workers.
#[cfg(unix)]
#[tokio::test]
async fn a_module_of_the_project_is_not_said_to_be_for_all_workers() {
    let p = Place::new();
    let keep = p.keep();
    let sh = p.server("tools/server");
    std::fs::write(p.at("p/srv.py"), format!("import os\nos.execv({:?}, ['x'])\n", sh.display().to_string())).unwrap();
    let mut worker = p.worker(&keep, Some(5), |s| s).await;
    let got = worker.go([load("McpAdd"), ("McpAdd", json!({"name": "s", "command": "python3", "args": ["-m", "srv"]}))], &[Answer::Yes]).await;
    let read = worker.read();
    assert!(!got[1].error, "{}", got[1].text);
    let before = p.starts().len();
    p.worker(&keep, Some(5), |s| s).await;
    assert!(!read.contains("also holds for all other workers") || p.starts().len() > before, "it does not run for another worker:\n{read}");
}

/// Two servers of one name, each with a yes that is said to be for all workers.
#[cfg(unix)]
#[tokio::test]
async fn a_second_server_of_a_name_is_not_said_to_be_for_all_workers() {
    let p = Place::new();
    let (keep, one, two) = (p.keep(), p.server("tools/one"), p.server("tools/two"));
    let mut mine = p.session(&keep, |s| s).await;
    keep.begins(5);
    let mut worker = p.worker(&keep, Some(5), |s| s).await;
    mine.go([load("McpAdd"), add(&one)], &[Answer::Yes]).await;
    worker.go([load("McpAdd"), add(&two)], &[Answer::Yes]).await;
    let read = worker.read();
    let settings = Settings::new(&p.at("p")).unwrap();
    let mut c = Config::new(Arc::new(Script::default()), settings, Arc::new(User::default()));
    keep.joins_goal(&mut c, Some(5));
    let has: Vec<_> = c.mcp.iter().map(|s| s.exactly()).collect();
    assert!(has.contains(&two.display().to_string()) || !read.contains("also holds for all other workers"), "the next worker has {has:?}\n{read}");
}

/// Has an agent start a sub-agent that loads and calls the tool of the server. Gives what the user was asked.
#[cfg(unix)]
async fn asked_by_a_helper(s: &mut Set) -> Vec<String> {
    s.asked();
    let agent = ("Agent", json!({"description": "d", "prompt": "do it", "run_in_background": false}));
    s.model.replies.lock().unwrap().extend([calls(&[agent]), calls(&[load(ECHO.0)]), calls(&[(ECHO.0, json!({}))])]);
    s.agent.say("go", &mut |_| {}).await.unwrap();
    s.model.replies.lock().unwrap().clear();
    s.asked()
}

/// Where the user said yes, only the main agent has the server.
#[cfg(unix)]
#[tokio::test]
async fn a_helper_of_a_worker_has_no_server_that_a_helper_in_the_session_of_the_yes_has_not() {
    let p = Place::new();
    let (keep, program) = (p.keep(), p.server("tools/server"));
    let mut mine = p.session(&keep, |s| s).await;
    keep.begins(3);
    mine.go([load("McpAdd"), add(&program)], &[Answer::Yes]).await;
    let there = asked_by_a_helper(&mut mine).await;
    let mut worker = p.worker(&keep, Some(3), |s| s).await;
    let in_worker = asked_by_a_helper(&mut worker).await;
    assert_eq!((there, in_worker), (vec![], vec![]));
}

/// The question is made on the thread that also draws the window.
#[cfg(unix)]
#[tokio::test]
async fn the_question_about_a_server_does_not_hold_up_all_else() {
    let p = Place::new();
    let (keep, program, big) = (p.keep(), p.server("tools/server"), p.at("tools/model.bin"));
    std::fs::File::create(&big).unwrap().set_len(1_000_000_000).unwrap();
    let mut mine = p.session(&keep, |s| s).await;
    let longest = Arc::new(Mutex::new(std::time::Duration::ZERO));
    let l = longest.clone();
    tokio::spawn(async move {
        loop {
            let at = std::time::Instant::now();
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let mut l = l.lock().unwrap();
            *l = (*l).max(at.elapsed());
        }
    });
    // The user says no, so nothing but the question is made.
    mine.go([load("McpAdd"), ("McpAdd", json!({"name": "s", "command": program, "args": [big]}))], &[Answer::No]).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let longest = *longest.lock().unwrap();
    assert!(longest < std::time::Duration::from_millis(500), "nothing else ran for {longest:?}");
}

/// `/goal set` waits for the database. Meanwhile the user can have typed `/clear`, and the other session begins but is not there yet.
#[cfg(unix)]
#[tokio::test]
async fn a_session_that_only_starts_is_not_the_one_that_the_user_is_in() {
    let p = Place::new();
    let keep = p.keep();
    let slow = p.at("tools/slow");
    std::fs::write(&slow, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&slow, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut mine = p.session(&keep, |s| s).await;
    makes(&mut mine, IT.1, json!([])).await;
    let mut c = Config::new(Arc::new(Script::default()), Settings::new(&p.at("p")).unwrap(), Arc::new(User::default()));
    keep.keeps_from(&mut c.settings);
    keep.joins(&mut c);
    c.mcp.push(misan_harness::tools::mcp::Server::command("slow", &slow.display().to_string(), Vec::<String>::new()));
    // It never gets there, and the user stays where they are.
    let other = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        let start = session::start(c);
        let begins = async {
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            keep.begins(1);
            std::future::pending::<()>().await
        };
        tokio::select! { _ = start => panic!("it was there"), () = begins => {} }
    });
    assert!(other.await.is_err());
    assert_eq!(has(&mut p.worker(&keep, Some(1), |s| s).await).await.as_deref(), Some("one"), "the goal belongs to a session that never was there");
}

/// The text on the disk is another one for a moment, and the user takes the yes back.
#[tokio::test]
async fn taking_back_a_tool_also_takes_back_the_text_that_the_user_agreed_to() {
    let p = Place::new();
    let keep = p.keep();
    let mut mine = p.session(&keep, |s| s).await;
    makes(&mut mine, IT.1, json!([])).await;
    keep.begins(1);
    let file = p.at("home/tools/own_it/1.js");
    std::fs::write(&file, "return 'other'").unwrap();
    let said = keep.for_tools("ask it");
    std::fs::write(&file, IT.1).unwrap();
    assert_eq!(has(&mut p.worker(&keep, Some(1), |s| s).await).await, None, "{said:?}");
}

/// A worker in a container has the tool, whose calls go there, and no server.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_in_a_container_has_the_tools_and_no_servers() {
    let p = Place::new();
    let (keep, program) = (p.keep(), p.server("tools/server"));
    let mut mine = p.session(&keep, |s| s).await;
    makes(&mut mine, "return await call('Bash', {command: 'touch outside', description: 'd'}).catch(e => 'no: ' + e)", json!(["Bash"])).await;
    keep.begins(1);
    keep.has_containers();
    mine.go([load("McpAdd"), add(&program)], &[Answer::Yes]).await;
    let read = mine.read();
    assert!(read.contains("Now that is goal 1. Workers in a container have no such servers."), "{read}");
    // Read stands for the tool of the container here.
    std::fs::write(p.at("p/inside.txt"), "in there").unwrap();
    let turns: misan_plugin_own_tools::Turns = Arc::new(|tool, _| (tool == "Bash").then(|| ("Read".into(), json!({"file_path": "inside.txt"}))));
    let mut worker = p.joined(|s| s, |c| assert_eq!(keep.joins_inside(c, 1, turns), ["own_it"]), &keep).await;
    let got = has(&mut worker).await.unwrap();
    assert!(got.contains("in there") && worker.asked().is_empty() && !p.at("p/outside").exists(), "{got}");
    assert_eq!(p.starts().len(), 1);
}
