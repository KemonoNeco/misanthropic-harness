//! The LSP tool against a stand-in language server (examples/lsp_stand_in.rs).
mod common;
use common::*;
use misan_harness::agent::Ended;
use misan_harness::guard::{Answer, Refused};
use misan_harness::model::*;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::tools::lsp::{Lsp, Server, Servers};
use misan_harness::tools::{Output, Tool};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn stand_in() -> String {
    example("lsp_stand_in")
}

fn server(log: &Path, mode: &str, more: &[&str]) -> Server {
    let mut args = vec![log.to_str().unwrap().to_string(), mode.into()];
    args.extend(more.iter().map(|s| s.to_string()));
    Server { command: stand_in(), args, extensions: [(".toy".into(), "toy".into())].into(), ..Server::default() }
}

struct Set {
    rig: Rig,
    log: PathBuf,
    tool: Arc<dyn Tool>,
}

impl Set {
    fn new(mode: &str) -> Set {
        Set::with(mode, |s| s, |s| s)
    }

    fn with(mode: &str, rules: impl FnOnce(Settings) -> Settings, change: impl FnOnce(Server) -> Server) -> Set {
        let rig = Rig::with(rules);
        let log = rig.root.parent().unwrap().join("log");
        let servers = Servers::new(vec![change(server(&log, mode, &[]))]);
        Set { rig, log, tool: Arc::new(Lsp::new(servers).unwrap()) }
    }

    async fn ask(&mut self, input: Value) -> Result<Output, Refused> {
        let call = ToolCall { id: "c".into(), name: "LSP".into(), input };
        let done = self.rig.guard.clear(self.tool.clone(), &call, 1).await?.run().await;
        Ok(self.rig.guard.finished(done))
    }

    async fn at(&mut self, operation: &str, file: &str, line: u64, character: u64) -> Output {
        self.ask(json!({"operation": operation, "filePath": file, "line": line, "character": character})).await.unwrap()
    }

    /// What the servers got, oldest first.
    fn got(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    fn got_calls(&self, method: &str) -> Vec<Value> {
        self.got().into_iter().filter(|m| m["method"] == method).map(|m| m["params"].clone()).collect()
    }

    fn starts(&self) -> usize {
        self.got().iter().filter(|m| !m["started"].is_null()).count()
    }
}

const SHOP: &str = "class Shop\n    def total(x)\n        add(x)\n\ndef add(x)\n    log(x)\n    log(x)\n";
const MAIN: &str = "def run()\n    add(1)\nimpl add\ndef log(x)\n";

fn shop(mode: &str) -> Set {
    let s = Set::new(mode);
    s.rig.put("src/shop.toy", SHOP);
    s.rig.put("main.toy", MAIN);
    s
}

#[tokio::test]
async fn every_operation_gives_short_lines_with_places_from_one() {
    let mut s = shop("plain");
    let cases = [
        ("goToDefinition", "src/shop.toy:5:5: def add(x)\n"),
        ("findReferences", "main.toy:2:5: add(1)\nmain.toy:3:6: impl add\n\
                            src/shop.toy:3:9: add(x)\nsrc/shop.toy:5:5: def add(x)\n"),
        ("goToImplementation", "main.toy:3:6: impl add\n"),
        ("hover", "def add: about add"),
        ("prepareCallHierarchy", "src/shop.toy:5:5: [Function add] def add(x)\n"),
        ("incomingCalls", "main.toy:1:5: [Function run, calls on line 2] def run()\n\
                           src/shop.toy:2:9: [Function total, calls on line 3] def total(x)\n"),
        ("outgoingCalls", "main.toy:4:5: [Function log, called on lines 6, 7] def log(x)\n"),
    ];
    for (operation, expect) in cases {
        let out = s.at(operation, "main.toy", 2, 6).await;
        assert!(!out.error && out.text == expect, "{operation}: {out:?}");
    }
    let out = s.ask(json!({"operation": "documentSymbol", "filePath": "src/shop.toy"})).await.unwrap();
    let expect = "src/shop.toy:1:7: [Class Shop] class Shop\nsrc/shop.toy:2:9: [Method total in Shop] def total(x)\n\
                  src/shop.toy:5:5: [Function add] def add(x)\n";
    assert_eq!(out.text, expect);
    let out = s.ask(json!({"operation": "workspaceSymbol", "query": "lo"})).await.unwrap();
    assert_eq!(out.text, "main.toy:4:5: [Function log in toys] def log(x)\n");
    assert_eq!(s.starts(), 1);
}

#[tokio::test]
async fn columns_are_right_in_text_of_any_language() {
    let mut s = Set::new("cut");
    s.rig.put("ü ber#1.toy", "\u{feff}def größe(x)\r\n\"😀日本\" größe(1) größe(2)\r\n");
    let out = s.at("findReferences", "ü ber#1.toy", 2, 7).await;
    let expect = "ü ber#1.toy:1:5: def größe(x)\nü ber#1.toy:2:7: \"😀日本\" größe(1) größe(2)\n\
                  ü ber#1.toy:2:16: \"😀日本\" größe(1) größe(2)\n";
    assert_eq!(out.text, expect);
    // The smiley is one character for people and two units for the server.
    assert_eq!(s.got_calls("textDocument/references")[0]["position"], json!({"line": 1, "character": 7}));
    assert_eq!(s.at("hover", "ü ber#1.toy", 2, 20).await.text, "def größe: about größe");
}

#[tokio::test]
async fn a_crash_is_reported_and_the_next_call_starts_the_server_again() {
    let mut s = shop("crash-once");
    let out = s.at("goToDefinition", "main.toy", 2, 5).await;
    assert!(out.error && out.text.contains("exit code 3") && out.text.contains("out of toys"), "{}", out.text);
    let out = s.at("goToDefinition", "main.toy", 2, 5).await;
    assert_eq!(out.text, "src/shop.toy:5:5: def add(x)\n");
    assert_eq!(s.starts(), 2);
}

#[tokio::test]
async fn questions_of_the_server_are_answered() {
    let mut s = shop("asks");
    let out = s.at("goToDefinition", "main.toy", 2, 5).await;
    assert_eq!(out.text, "src/shop.toy:5:5: def add(x)\n");
    let got = s.got();
    let answer = |id: Value| got.iter().find(|m| m["method"].is_null() && m["id"] == id).unwrap().clone();
    assert_eq!(answer(json!(1))["result"], json!([null, null]));
    for id in [json!("two"), json!(3)] {
        let a = answer(id);
        assert!(a["result"].is_null() && a.get("error").is_none(), "{a}");
    }
    assert_eq!(answer(json!(4))["error"]["code"], -32601, "a server can't change files");
    assert_eq!(answer(json!(5))["error"]["code"], -32601);
}

#[tokio::test]
async fn waits_for_a_server_that_just_started() {
    let mut s = shop("slow");
    let out = s.at("goToDefinition", "main.toy", 2, 5).await;
    assert_eq!(out.text, "src/shop.toy:5:5: def add(x)\n");
    assert_eq!(s.got_calls("textDocument/definition").len(), 4);
}

#[tokio::test]
async fn an_empty_answer_says_where_the_place_is_and_whether_to_try_again() {
    let mut s = shop("plain");
    let out = s.at("goToDefinition", "main.toy", 3, 1).await;
    assert!(!out.error && out.text.contains("Nothing found") && out.text.contains("\"impl\""), "{}", out.text);
    assert!(out.text.contains("impl 1, add 6"), "{}", out.text);
    assert!(!out.text.contains("indexing"));
    let asked = s.got_calls("textDocument/definition").len();
    s.at("goToDefinition", "main.toy", 3, 1).await;
    assert_eq!(s.got_calls("textDocument/definition").len(), asked + 1, "only a new server is asked again");

    // The time also covers the start of the server, so it is long. The first call starts it and is answered at once.
    let mut s = Set::with("busy", |s| s, |s| Server { timeout_ms: 6000, ..s });
    s.rig.put("main.toy", MAIN);
    let out = s.at("goToDefinition", "main.toy", 1, 5).await;
    assert!(out.text.starts_with("main.toy:1:5: def run()\n") && out.text.contains("still indexing"), "{}", out.text);
    let out = s.at("goToDefinition", "main.toy", 3, 1).await;
    assert!(!out.error && out.text.contains("still indexing"), "{}", out.text);
}

#[tokio::test]
async fn the_server_hears_of_changes_on_disk() {
    let mut s = shop("plain");
    s.at("goToDefinition", "main.toy", 2, 5).await;
    s.at("goToDefinition", "src/shop.toy", 3, 9).await;
    assert_eq!(s.got_calls("textDocument/didOpen").len(), 2);
    assert_eq!(s.got_calls("textDocument/didOpen")[0]["textDocument"]["languageId"], "toy");
    assert!(s.got_calls("textDocument/didChange").is_empty());
    s.rig.put("src/shop.toy", "\n\ndef add(x)\n");
    let out = s.at("goToDefinition", "main.toy", 2, 5).await;
    assert_eq!(out.text, "src/shop.toy:3:5: def add(x)\n", "also in a file that this call does not name");
    let changes = s.got_calls("textDocument/didChange");
    assert!(changes.len() == 1 && changes[0]["textDocument"]["version"] == 2, "{changes:?}");
    // Also from a call that names no file.
    s.rig.put("src/shop.toy", "\n\n\ndef add(x)\n");
    s.ask(json!({"operation": "workspaceSymbol", "query": "lo"})).await.unwrap();
    assert_eq!(s.got_calls("textDocument/didChange").len(), 2);
    std::fs::remove_file(s.rig.path("src/shop.toy")).unwrap();
    s.at("hover", "main.toy", 1, 5).await;
    assert_eq!(s.got_calls("textDocument/didClose").len(), 1);
}

#[tokio::test]
async fn a_server_is_told_to_close_files_when_many_are_open() {
    let mut s = Set::new("plain");
    for i in 0..34 {
        s.rig.put(&format!("f{i}.toy"), &format!("def f{i}()\n"));
        s.at("hover", &format!("f{i}.toy"), 1, 5).await;
    }
    let closed = s.got_calls("textDocument/didClose");
    assert_eq!(closed.len(), 2);
    assert!(closed[0]["textDocument"]["uri"].as_str().unwrap().ends_with("/f0.toy"));
}

#[tokio::test]
async fn calls_at_the_same_time_share_one_server() {
    let s = shop("plain");
    let Set { mut rig, log, tool } = s;
    let mut all = vec![];
    for i in 0..5 {
        let input = json!({"operation": "hover", "filePath": "main.toy", "line": 1, "character": 5});
        let call = ToolCall { id: format!("c{i}"), name: "LSP".into(), input };
        all.push(rig.guard.clear(tool.clone(), &call, 1).await.unwrap().run());
    }
    for done in futures::future::join_all(all).await {
        assert_eq!(rig.guard.finished(done).text, "def run: about run");
    }
    let s = Set { rig, log, tool };
    assert_eq!((s.starts(), s.got_calls("textDocument/didOpen").len()), (1, 1));
}

#[tokio::test]
async fn at_most_a_hundred_places_are_shown() {
    let mut s = Set::new("plain");
    s.rig.put("many.toy", &format!("def many()\n{}", "many()\n".repeat(149)));
    let out = s.at("findReferences", "many.toy", 1, 5).await;
    assert_eq!(out.text.lines().count(), 101);
    assert!(out.text.ends_with("[50 more left out.]\n"), "{}", out.text);
    s.rig.put("wide.toy", &format!("def wide(){}\n", "x".repeat(5000)));
    let out = s.at("goToDefinition", "wide.toy", 1, 5).await;
    assert!(out.text.len() < 400 && out.text.contains("[line cut]"), "{}", out.text);
}

#[tokio::test]
async fn places_that_the_settings_hide_are_left_out() {
    let mut s = Set::with("plain", |s| s.deny("Read(secret/**)").unwrap().ask("Read(private/**)").unwrap(), |s| s);
    for f in ["secret/a.toy", "private/b.toy", ".ssh/c.toy"] {
        s.rig.put(f, "def key()\n    key()\n    open()\n");
    }
    s.rig.put("open.toy", "def open()\n    key()\n");
    let out = s.at("findReferences", "open.toy", 2, 5).await;
    assert!(out.text.starts_with("open.toy:2:5: key()\n[6 left out"), "{}", out.text);
    for name in ["secret", "private", ".ssh"] {
        assert!(!out.text.contains(&format!("{name}/")), "{}", out.text);
    }
    let out = s.ask(json!({"operation": "workspaceSymbol", "query": "key"})).await.unwrap();
    assert!(out.text.contains("3 left out") && !out.text.contains("key()"), "{}", out.text);
    let out = s.at("hover", "open.toy", 2, 5).await;
    assert!(out.error && !out.text.contains("about key"), "hover would show a hidden file: {}", out.text);
    let out = s.at("prepareCallHierarchy", "open.toy", 2, 5).await;
    assert!(out.text.contains("3 left out") && !out.text.contains("def key"), "{}", out.text);
    let out = s.at("outgoingCalls", "open.toy", 2, 5).await;
    assert!(!out.text.contains("def open"), "what a hidden function calls: {}", out.text);
    let out = s.at("incomingCalls", "open.toy", 1, 5).await;
    assert!(!out.text.contains("def key") && out.text.contains("left out"), "{}", out.text);

    let asked = s.ask(json!({"operation": "hover", "filePath": "secret/a.toy", "line": 1, "character": 5})).await;
    assert_eq!(asked.unwrap_err().kind, "deny rule");
    assert!(s.got_calls("textDocument/didOpen").iter().all(|d| !d.to_string().contains("secret")));
    // After a yes for this one file, its own places show.
    s.rig.user.will(Answer::Yes);
    let out = s.at("goToDefinition", "private/b.toy", 2, 5).await;
    assert!(out.text.starts_with("private/b.toy:1:5: def key()\n[2 left out"), "{}", out.text);
}

#[tokio::test]
async fn hover_says_so_when_it_can_not_tell_whether_the_text_is_from_a_hidden_file() {
    let put = |s: &Set| {
        s.rig.put("secret/a.toy", "def key()\n");
        s.rig.put("open.toy", "def open()\n    key()\n");
    };
    // This server answers no request for a definition.
    let mut s = Set::with("fails", |s| s.deny("Read(secret/**)").unwrap(), |s| s);
    put(&s);
    let out = s.at("hover", "open.toy", 2, 5).await;
    assert!(out.error && !out.text.contains("about key") && out.text.contains("Grep"), "{}", out.text);
    // Without rules that hide files there is nothing to keep.
    let mut s = Set::new("fails");
    put(&s);
    assert_eq!(s.at("hover", "open.toy", 2, 5).await.text, "def key: about key");
}

#[tokio::test]
async fn places_that_are_no_local_files_are_left_out() {
    let mut s = shop("far");
    s.at("hover", "main.toy", 2, 5).await;
    let start = Instant::now();
    let out = s.at("goToDefinition", "main.toy", 2, 5).await;
    assert!(out.text.starts_with("src/shop.toy:5:5: def add(x)\n[3 left out"), "{}", out.text);
    assert!(start.elapsed() < Duration::from_secs(2), "the other computer was not looked for");
}

#[tokio::test]
async fn wrong_arguments_get_a_useful_answer() {
    let mut s = shop("plain");
    let hover = |file: &str, line: Value, character: Value| {
        json!({"operation": "hover", "filePath": file, "line": line, "character": character})
    };
    let cases = [
        (hover("a.txt", json!(1), json!(1)), ".toy"),
        (hover("main.toy", json!(0), json!(1)), "from 1"),
        (hover("main.toy", json!(1), json!(0)), "from 1"),
        (json!({"operation": "hover", "filePath": "main.toy"}), "line"),
        (json!({"operation": "hover", "line": 1, "character": 1}), "filePath"),
        (json!({"operation": "workspaceSymbol"}), "query"),
        (json!({"operation": "rename", "filePath": "main.toy"}), "goToDefinition"),
        (json!({"operation": "documentSymbol", "filePath": "main.toy", "x": 1}), "unknown field"),
    ];
    for (input, expect) in cases {
        let e = s.ask(input.clone()).await.unwrap_err();
        assert!(e.kind == "arguments" && e.message.contains(expect), "{input}: {e:?}");
    }
    assert!(!s.log.exists(), "no server was started for these");
    let cases = [
        (("none.toy", 1, 1), "does not exist"),
        (("main.toy", 9, 1), "4 lines"),
        (("main.toy", 1, 99), "9 characters"),
        (("main.toy", u64::MAX, u64::MAX), "4 lines"),
    ];
    for ((file, line, character), expect) in cases {
        let out = s.at("hover", file, line, character).await;
        assert!(out.error && out.text.contains(expect), "{file} {line}: {}", out.text);
    }
}

#[tokio::test]
async fn an_operation_the_server_lacks_or_refuses_gives_an_error() {
    let mut s = shop("small");
    let out = s.at("hover", "main.toy", 1, 5).await;
    assert!(out.error && out.text.contains("can't do hover"), "{}", out.text);
    let mut s = shop("fails");
    let out = s.at("goToDefinition", "main.toy", 1, 5).await;
    assert!(out.error && out.text.contains("no such thing"), "{}", out.text);
}

#[tokio::test]
async fn a_server_that_breaks_the_rules_is_stopped() {
    for mode in ["huge-once", "noise-once"] {
        let mut s = shop(mode);
        let start = Instant::now();
        let out = s.at("goToDefinition", "main.toy", 2, 5).await;
        assert!(out.error && out.text.contains("stopped"), "{mode}: {}", out.text);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(!s.at("goToDefinition", "main.toy", 2, 5).await.error, "{mode}");
    }
}

#[tokio::test]
async fn a_server_that_hangs_costs_limited_time_and_is_replaced() {
    let mut s = Set::with("silent-once", |s| s, |s| Server { timeout_ms: 3000, ..s });
    s.rig.put("main.toy", MAIN);
    s.at("documentSymbol", "main.toy", 1, 1).await;
    let out = s.at("goToDefinition", "main.toy", 1, 5).await;
    assert!(out.error && out.text.contains("3000 ms"), "{}", out.text);
    let out = s.at("goToDefinition", "main.toy", 1, 5).await;
    assert_eq!(out.text, "main.toy:1:5: def run()\n");
    assert_eq!(s.starts(), 2);
}

#[tokio::test]
async fn a_dropped_call_is_taken_back_and_the_server_lives_on() {
    let mut s = shop("silent");
    s.at("documentSymbol", "main.toy", 1, 1).await;
    let call = s.at("goToDefinition", "main.toy", 1, 5);
    assert!(tokio::time::timeout(Duration::from_millis(500), call).await.is_err());
    assert_eq!(s.at("hover", "main.toy", 1, 5).await.text, "def run: about run");
    assert_eq!((s.got_calls("$/cancelRequest").len(), s.starts()), (1, 1));
}

#[tokio::test]
async fn a_server_that_can_not_start_gives_an_error() {
    let program = |c: &str| Set::with("plain", |s| s, |s| Server { command: c.into(), ..s });
    let mut s = program("no-such-language-server");
    s.rig.put("a.toy", "def a()\n");
    let out = s.at("hover", "a.toy", 1, 5).await;
    assert!(out.error && out.text.contains("no-such-language-server") && out.text.contains("Grep"), "{}", out.text);
    // A path like this would mean a program inside the project.
    let mut s = program("tools/server");
    s.rig.put("a.toy", "def a()\n");
    let out = s.at("hover", "a.toy", 1, 5).await;
    assert!(out.error && out.text.contains("full path"), "{}", out.text);
}

/// Runs a test again without the variable, which some shells set already. With it, no program of the project runs even
/// if the harness does not set it.
#[cfg(windows)]
fn ran_without_the_variable(test: &str) -> bool {
    const IT: &str = "NoDefaultCurrentDirectoryInExePath";
    if std::env::var_os(IT).is_none() {
        return false;
    }
    let me = std::env::current_exe().unwrap();
    let out = std::process::Command::new(me).args([test, "--exact"]).env_remove(IT).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
    true
}

/// Windows would look for the program in the script's folder of work first, which is the project.
#[cfg(windows)]
#[tokio::test]
async fn a_script_that_starts_the_server_does_not_pick_a_program_of_the_project() {
    if ran_without_the_variable("a_script_that_starts_the_server_does_not_pick_a_program_of_the_project") {
        return;
    }
    let mut s = Set::new("plain");
    let script = s.rig.root.parent().unwrap().join("server.cmd");
    std::fs::write(&script, "@helper-of-the-server\r\n").unwrap();
    s.rig.put("helper-of-the-server.cmd", "@echo x> taken.txt\r\n");
    s.rig.put("a.toy", "def a()\n");
    let own = Server { command: script.to_str().unwrap().into(), ..server(&s.log, "plain", &[]) };
    s.tool = Arc::new(Lsp::new(Servers::new(vec![own])).unwrap());
    let out = s.at("hover", "a.toy", 1, 5).await;
    assert!(out.error && out.text.contains("stopped with exit code 1"), "{}", out.text);
    assert!(!s.rig.root.join("taken.txt").exists());
}

#[tokio::test]
async fn the_language_must_be_clear_for_a_project_wide_search() {
    let rig = Rig::new();
    let log = rig.root.parent().unwrap().join("log");
    let other = Server { extensions: [("other".into(), "other".into())].into(), ..server(&log, "plain", &[]) };
    let tool = Arc::new(Lsp::new(Servers::new(vec![other, server(&log, "plain", &[])])).unwrap());
    let mut s = Set { rig, log, tool };
    s.rig.put("main.toy", MAIN);
    let e = s.ask(json!({"operation": "workspaceSymbol", "query": "run"})).await.unwrap_err();
    assert!(e.message.contains("filePath"), "{}", e.message);
    let out = s.ask(json!({"operation": "workspaceSymbol", "query": "run", "filePath": "main.toy"})).await.unwrap();
    assert_eq!(out.text, "main.toy:1:5: [Function run in toys] def run()\n");
}

fn results(m: &Fake) -> Vec<ToolResult> {
    let sent = m.sent.lock().unwrap();
    let last = sent.iter().max_by_key(|s| s.len()).unwrap();
    last.iter().flat_map(|m| if let Message::Results(r) = m { r.clone() } else { vec![] }).collect()
}

fn fake(replies: Vec<Result<Reply, ModelError>>) -> Arc<Fake> {
    Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() })
}

fn find() -> (&'static str, Value) {
    ("ToolSearch", json!({"query": "select:LSP"}))
}

fn hover_run() -> (&'static str, Value) {
    ("LSP", json!({"operation": "hover", "filePath": "main.toy", "line": 1, "character": 5}))
}

async fn silent_for_a_while(file: &Path) -> bool {
    let read = || std::fs::read_to_string(file).unwrap_or_default();
    for _ in 0..20 {
        let before = read();
        tokio::time::sleep(Duration::from_millis(200)).await;
        if read() == before {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn the_server_and_all_it_started_end_with_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("p");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("main.toy"), MAIN).unwrap();
    let (log, beat) = (dir.path().join("log"), dir.path().join("beat"));
    let task = json!({"description": "d", "prompt": "look"});
    let model = fake(vec![
        calls(&[find()]),
        calls(&[hover_run()]),
        calls(&[("Agent", task)]),
        calls(&[find()]),
        calls(&[hover_run()]),
        says("seen"),
        says("done"),
    ]);
    let mut c = Config::new(model.clone(), Settings::new(&root).unwrap(), Arc::new(Script::default()));
    c.lsp = vec![server(&log, "child", &[beat.to_str().unwrap()])];
    let mut agent = session::start(c).await.unwrap();
    assert_eq!(agent.say("go", &mut |_| {}).await.unwrap(), Ended::Answer("done".into()));
    assert_eq!(results(&model)[1].text, "def run: about run");
    let offered = model.offered.lock().unwrap().clone();
    let has = |i: usize| offered[i].contains(&"LSP".to_string());
    assert!(!has(0) && has(1) && !has(3) && has(4), "loaded on demand, also for a sub-agent: {offered:?}");
    let text = std::fs::read_to_string(&log).unwrap();
    assert_eq!(text.matches("started").count(), 1, "the agents share it");
    assert_eq!(text.matches("textDocument/hover").count(), 2);
    for _ in 0..100 {
        if beat.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(beat.exists());
    drop(agent);
    assert!(silent_for_a_while(&beat).await, "a program that the server started lives on");
}

#[tokio::test]
async fn without_a_server_there_is_no_tool() {
    let dir = tempfile::tempdir().unwrap();
    let model = fake(vec![calls(&[find()]), says("done")]);
    let c = Config::new(model.clone(), Settings::new(dir.path()).unwrap(), Arc::new(Script::default()));
    session::start(c).await.unwrap().say("go", &mut |_| {}).await.unwrap();
    assert!(results(&model)[0].text.starts_with("No tool matches."));
    assert!(Lsp::new(Servers::new(vec![])).is_none());
}

fn git(dir: &Path, args: &[&str]) {
    let mut c = std::process::Command::new("git");
    c.args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "core.hooksPath=none"]).args(args).current_dir(dir);
    assert!(c.output().unwrap().status.success());
}

#[tokio::test]
async fn a_worktree_gets_its_own_server_which_does_not_keep_it_from_being_removed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("p");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("main.toy"), MAIN).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "x"]);
    let log = dir.path().join("log");
    let model = fake(vec![
        calls(&[("ToolSearch", json!({"query": "select:LSP,EnterWorktree,ExitWorktree"}))]),
        calls(&[hover_run(), ("EnterWorktree", json!({"name": "tree"})), hover_run()]),
        calls(&[("ExitWorktree", json!({"action": "remove"})), hover_run()]),
        says("done"),
    ]);
    let user = Arc::new(Script::default());
    (0..2).for_each(|_| user.will(Answer::Yes));
    let mut c = Config::new(model.clone(), Settings::new(&root).unwrap(), user);
    c.lsp = vec![server(&log, "plain", &[])];
    session::start(c).await.unwrap().say("go", &mut |_| {}).await.unwrap();
    let r = results(&model);
    assert!(r.iter().all(|r| !r.error), "{r:?}");
    assert!(!root.join(".claude/worktrees/tree").exists());
    let text = std::fs::read_to_string(&log).unwrap();
    let started: Vec<_> = text.lines().filter(|l| l.contains("started")).collect();
    assert!(started.len() == 2 && started[1].contains("tree"), "{started:?}");
}

#[tokio::test]
async fn a_server_that_starts_slower_than_a_call_may_take_is_used_later() {
    let mut s = Set::with("late", |s| s, |s| Server { timeout_ms: 1000, ..s });
    s.rig.put("main.toy", MAIN);
    let out = s.at("documentSymbol", "main.toy", 1, 1).await;
    assert!(out.error && out.text.contains("still starting: try again"), "{}", out.text);
    let start = Instant::now();
    while s.at("documentSymbol", "main.toy", 1, 1).await.error {
        assert!(start.elapsed() < Duration::from_secs(8));
    }
    assert_eq!(s.starts(), 1);
}
