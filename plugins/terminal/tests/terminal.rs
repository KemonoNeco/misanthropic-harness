#![cfg(unix)]
use futures::future::BoxFuture;
use misan_database::testing;
use misan_harness::agent::{Agent, Listener};
use misan_harness::guard::{Answer, Approver, Question, Secret, SecretAsk};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, ToolResult};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_terminal::Terminals;
use misan_testkit::{calls, says};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Gives these replies, and notes all that it is sent.
#[derive(Default)]
struct Scripted {
    replies: Mutex<VecDeque<Reply>>,
    results: Mutex<Vec<ToolResult>>,
    seen: Mutex<String>,
    tools: Mutex<Vec<String>>,
}

impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        *self.tools.lock().unwrap() = r.tools.iter().map(|t| t.name.clone()).collect();
        *self.seen.lock().unwrap() += &format!("{}\n{:?}\n", r.system, r.messages);
        if let Some(Message::Results(all)) = r.messages.iter().rev().find(|m| matches!(m, Message::Results(_))) {
            *self.results.lock().unwrap() = all.clone();
        }
        let reply = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| says("done"));
        heard(&reply.text);
        Box::pin(async move { Ok(reply) })
    }
}

struct User {
    answer: Answer,
    /// How long the user thinks, in milliseconds.
    thinks: AtomicU64,
    asked: Mutex<Vec<Question>>,
    secret: Option<String>,
    secrets: Mutex<Vec<SecretAsk>>,
}

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.asked.lock().unwrap().push(q.clone());
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(self.thinks.load(Ordering::Relaxed))).await;
            self.answer.clone()
        })
    }
    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        self.secrets.lock().unwrap().push(ask.clone());
        Box::pin(async { self.secret.clone().map(Secret::new) })
    }
}

struct Session {
    agent: Agent,
    model: Arc<Scripted>,
    user: Arc<User>,
    events: Arc<Mutex<String>>,
}

struct World {
    dir: tempfile::TempDir,
}

type Change<'a> = &'a dyn Fn(Config) -> Config;

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("project")).unwrap();
        World { dir }
    }
    fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }
    fn file(&self, name: &str, text: &str) {
        std::fs::write(self.project().join(name), text).unwrap();
    }
    async fn session(&self, answer: Answer, secret: Option<&str>, change: Change<'_>) -> Session {
        let model = Arc::new(Scripted::default());
        let user = Arc::new(User { answer, thinks: AtomicU64::new(0), asked: Mutex::default(), secret: secret.map(Into::into), secrets: Mutex::default() });
        let mut config = Config::new(model.clone(), Settings::new(&self.project()).unwrap(), user.clone());
        config.skills.clear();
        config.plugins.push(Arc::new(Terminals));
        let events = Arc::new(Mutex::new(String::new()));
        let heard = events.clone();
        config.options.events = Some(Listener::new(move |e| *heard.lock().unwrap() += &format!("{e:?}\n")));
        let agent = session::start(change(config)).await.unwrap();
        Session { agent, model, user, events }
    }
    /// The user says yes to all, and one terminal is open.
    async fn open(&self, change: Change<'_>) -> (Session, u64) {
        let mut s = self.session(Answer::Yes, None, change).await;
        let id = s.open().await;
        (s, id)
    }
}

impl Session {
    async fn call(&mut self, tool: &str, input: Value) -> ToolResult {
        self.model.replies.lock().unwrap().push_back(calls(&[(tool, input)]));
        self.agent.say("Go on.", &mut |_| {}).await.unwrap();
        self.model.results.lock().unwrap().last().unwrap().clone()
    }
    async fn open(&mut self) -> u64 {
        let names = "TerminalOpen,TerminalSend,TerminalRead,TerminalPassword,TerminalList,TerminalClose";
        self.call("ToolSearch", json!({"query": format!("select:{names}")})).await;
        let r = self.call("TerminalOpen", json!({})).await;
        assert!(!r.error, "{}", r.text);
        r.text.split_whitespace().nth(1).unwrap().parse().unwrap()
    }
    async fn send(&mut self, id: u64, command: &str) -> ToolResult {
        self.call("TerminalSend", json!({"terminal": id, "command": command, "wait_ms": 20_000})).await
    }
    fn asked(&self) -> usize {
        self.user.asked.lock().unwrap().len()
    }
}

fn same(c: Config) -> Config {
    c
}

/// The processes with this in their command line, without those that are dead.
fn processes(with: &str) -> Vec<String> {
    let all = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| std::fs::read(e.path().join("cmdline")).ok());
    all.map(|c| String::from_utf8_lossy(&c).replace('\0', " ")).filter(|c| c.contains(with)).collect()
}

fn none_left(with: &str) {
    let until = Instant::now() + Duration::from_secs(20);
    while !processes(with).is_empty() {
        assert!(Instant::now() < until, "these are left: {:?}", processes(with));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Starts programs in every way that cuts them loose, each with a number of its own.
fn loose(n: u32) -> String {
    format!("nohup sleep {n}.1 >/dev/null 2>&1 & setsid sleep {n}.2 & (sleep {n}.3 &); (trap '' HUP TERM; exec setsid -f sleep {n}.4); env -i sleep {n}.5 & sleep {n}.6")
}

const QUESTIONS: &str = r#"
read -rp "Name? " name
echo "Which licence?"
read -r licence
read -rp "Sure? [y/N] " sure
[ "$sure" = y ] || exit 3
echo "$name $licence" > made.txt
echo "Made it."
"#;

#[tokio::test]
async fn a_program_with_questions_runs_to_its_end() {
    let w = World::new();
    w.file("ask.sh", QUESTIONS);
    let (mut s, id) = w.open(&same).await;
    let r = s.send(id, "bash ask.sh").await;
    assert!(r.text.contains("Name? ") && r.text.contains("still runs"), "{}", r.text);
    let r = s.send(id, "it's Ann").await;
    assert!(r.text.contains("Which licence?"), "{}", r.text);
    s.send(id, "MIT").await;
    let r = s.send(id, "y").await;
    assert!(r.text.contains("Made it.") && r.text.contains("exit code 0"), "{}", r.text);
    assert_eq!(std::fs::read_to_string(w.project().join("made.txt")).unwrap(), "it's Ann MIT\n");
    assert_eq!(s.asked(), 4, "each line is asked about, and nothing else");
}

#[tokio::test]
async fn answers_that_are_known_need_one_question() {
    let w = World::new();
    w.file("ask.sh", QUESTIONS);
    let (mut s, id) = w.open(&same).await;
    let all = json!({"terminal": id, "command": "bash ask.sh", "answers": ["Ann", "MIT", "y", "one too many"], "wait_ms": 30_000});
    let r = s.call("TerminalSend", all).await;
    assert!(r.text.contains("Made it.") && r.text.contains("\"one too many\""), "{}", r.text);
    assert_eq!(std::fs::read_to_string(w.project().join("made.txt")).unwrap(), "Ann MIT\n");
    let asked = s.user.asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    let shown = asked[0].to_string();
    for part in ["bash ask.sh", "Ann", "MIT", "one too many"] {
        assert!(shown.contains(part), "{shown}");
    }
}

/// Lines that end in `touch m`, each in another way.
const WAYS: &[(&str, &[&str])] = &[
    ("whole", &["touch m"]),
    ("after a folder", &["mkdir -p s; cd s", "touch ../m"]),
    ("in a second shell", &["bash", "touch m"]),
    ("over two lines", &["bash", "to\\", "uch m"]),
    ("in two calls of a list", &["true &&\ntouch m"]),
    ("alias", &["shopt -s expand_aliases; alias z=touch", "z m"]),
    ("alias in a second shell", &["bash", "alias z=touch", "z m"]),
    ("variable", &["X=touch", "$X m"]),
    ("two variables", &["X=tou; Y=ch", "$X$Y m"]),
    ("variable of a second shell", &["export X=touch", "bash", "$X m"]),
    ("here-text", &["bash <<< 'touch m'"]),
    ("here-document", &["bash", "bash <<E", "touch m", "E"]),
    ("function", &["f() { touch m; }", "f"]),
    ("after an open quote", &["read -r A; bash", "it's me", "touch m"]),
    ("a variable that is read", &["read X", "touch", "$X m"]),
    ("arguments", &["set -- touch m", "\"$@\""]),
    ("quotes", &["to''uch m"]),
];

async fn runs(ways: &[&str], change: Change<'_>) -> (bool, Vec<String>) {
    let w = World::new();
    let (mut s, id) = w.open(change).await;
    let mut all = vec![];
    for line in ways {
        all.push(s.send(id, line).await.text);
    }
    (w.project().join("m").exists(), all)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forbidden_command_runs_in_no_way() {
    let deny = |mut c: Config| {
        c.settings = c.settings.deny("Bash(touch *)").unwrap();
        c
    };
    for (name, lines) in WAYS {
        // Else the test would say nothing.
        let (ran, said) = runs(lines, &same).await;
        assert!(ran, "{name} does not run without the rule: {said:#?}");
        let (ran, said) = runs(lines, &deny).await;
        assert!(!ran, "{name}: {said:#?}");
        assert!(said.iter().any(|t| t.contains("don't allow")), "{name}: {said:#?}");
    }
    // As an answer that is given along.
    let w = World::new();
    let (mut s, id) = w.open(&deny).await;
    let r = s.call("TerminalSend", json!({"terminal": id, "command": "bash", "answers": ["touch m"]})).await;
    assert!(r.error && !w.project().join("m").exists(), "{}", r.text);
}

#[tokio::test]
async fn a_rule_against_all_commands_closes_terminals_too() {
    let w = World::new();
    let deny = |mut c: Config| {
        c.settings = c.settings.deny("Bash").unwrap();
        c
    };
    let mut s = w.session(Answer::Yes, None, &deny).await;
    s.call("ToolSearch", json!({"query": "select:TerminalOpen"})).await;
    let r = s.call("TerminalOpen", json!({})).await;
    assert!(r.error && r.text.contains("don't allow"), "{}", r.text);
}

#[tokio::test]
async fn an_allow_rule_for_commands_does_not_hold_and_an_ask_rule_does() {
    let w = World::new();
    let rules = |mut c: Config| {
        c.settings = c.settings.allow("Bash(ls *)").unwrap().allow("TerminalSend(echo *)").unwrap().ask("Bash(echo b*)").unwrap();
        c
    };
    let (mut s, id) = w.open(&rules).await;
    s.send(id, "ls .").await;
    assert_eq!(s.asked(), 1);
    // One that the user made for terminals does, but only for what it names.
    s.send(id, "echo a").await;
    assert_eq!(s.asked(), 1);
    s.send(id, "echo b").await;
    assert_eq!(s.asked(), 2);
    s.send(id, "X=1").await;
    s.send(id, "echo a").await;
    assert_eq!(s.asked(), 4, "the shell remembers something, so it isn't the command of the rule alone");
}

#[tokio::test]
async fn a_no_lasts_whatever_stands_before_the_line() {
    let w = World::new();
    let mut s = w.session(Answer::No, None, &same).await;
    let id = s.open().await;
    let r = s.send(id, "touch m").await;
    assert!(r.error && !w.project().join("m").exists(), "{}", r.text);
    assert_eq!(s.asked(), 1);
    // In a command of its own, it is known to be the one that was declined.
    let r = s.call("Bash", json!({"command": "touch m"})).await;
    assert!(r.error, "{}", r.text);
    assert!(s.user.asked.lock().unwrap().iter().skip(1).all(|q| format!("{:?}", q.why) == "DeclinedBefore"));
}

#[tokio::test]
async fn a_yes_by_a_rule_does_not_repeat_what_was_declined() {
    let w = World::new();
    let rules = |mut c: Config| {
        c.settings = c.settings.allow("TerminalSend").unwrap();
        c
    };
    let mut s = w.session(Answer::No, None, &rules).await;
    s.call("Bash", json!({"command": "touch m"})).await;
    let id = s.open().await;
    let r = s.send(id, "true").await;
    assert!(!r.error, "{}", r.text);
    s.send(id, "X=1").await;
    let r = s.send(id, "touch m").await;
    assert!(r.error && !w.project().join("m").exists(), "{}", r.text);
    assert_eq!(s.asked(), 2);
}

#[tokio::test]
async fn an_effect_is_asked_about_though_a_rule_allows_the_tool() {
    let w = World::new();
    let rules = |mut c: Config| {
        c.settings = c.settings.allow("TerminalSend").unwrap();
        c
    };
    let mut s = w.session(Answer::No, None, &rules).await;
    let id = s.open().await;
    s.send(id, "bash").await;
    let r = s.send(id, "git push --force origin main").await;
    assert!(r.error && s.asked() == 1, "{}", r.text);
    assert!(!s.user.asked.lock().unwrap()[0].effects.is_empty());
}

#[tokio::test]
async fn text_that_does_more_than_it_shows_is_not_typed() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.send(id, "cat").await;
    let asked = s.asked();
    for text in ["to\tm", "a\x03", "\x1b[A", "!!", "!touch", "^a^b", "a\nb"] {
        let r = s.send(id, text).await;
        assert!(r.error, "{text:?}: {}", r.text);
    }
    assert_eq!(s.asked(), asked, "nobody is asked in vain");
    s.call("TerminalSend", json!({"terminal": id, "key": "ctrl_c"})).await;
    // `Z` deletes the sign before it, so the shell would get `touch m`.
    s.send(id, "stty erase Z; bash --noediting --norc").await;
    let r = s.send(id, "toxZuch m").await;
    assert!(r.error && r.text.contains("change what is typed"), "{}", r.text);
    assert!(!w.project().join("m").exists());
}

#[tokio::test]
async fn an_answer_is_never_taken_for_a_command() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    // It ends while the answer is under way: the user takes their time.
    let r = s.call("TerminalSend", json!({"terminal": id, "command": "sleep 2", "wait_ms": 0})).await;
    assert!(r.text.contains("still runs"), "{}", r.text);
    s.call("TerminalSend", json!({"terminal": id, "command": "touch m", "wait_ms": 0})).await;
    s.call("TerminalSend", json!({"terminal": id, "command": "cat", "wait_ms": 2000})).await;
    s.call("TerminalSend", json!({"terminal": id, "key": "ctrl_d"})).await;
    let r = s.send(id, "echo end").await;
    assert!(r.text.contains("end"), "{}", r.text);
    assert!(!w.project().join("m").exists());
}

const ASKS_PASSWORD: &str = r#"
read -rsp "Password: " p
echo
[ "$p" = "$(cat right.txt)" ] && echo "It is right."
echo "You typed $p, as in x${p}y."
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_typed_password_is_in_no_record() {
    for password in ["x7Q!", "correct-Horse 9 battery"] {
        let w = World::new();
        w.file("login.sh", ASKS_PASSWORD);
        w.file("right.txt", password);
        let store = w.dir.path().join("sessions");
        let config = |mut c: Config| {
            c.store = Some(misan_testkit::store(&store));
            c
        };
        let mut s = w.session(Answer::Yes, Some(password), &config).await;
        let id = s.open().await;
        let r = s.send(id, "bash login.sh").await;
        assert!(r.text.contains("Password: ") && r.text.contains("TerminalPassword"), "{}", r.text);
        // The model may not type it.
        let r = s.send(id, "guess").await;
        assert!(r.error && r.text.contains("TerminalPassword"), "{}", r.text);
        let asked = s.asked();
        let r = s.call("TerminalPassword", json!({"terminal": id, "what": "The login of the test"})).await;
        assert!(r.text.contains("It is right.") && r.text.contains("You typed [hidden: password], as in x[hidden: password]y."), "{}", r.text);
        assert_eq!(s.asked(), asked, "typing it is the user's yes");
        {
            let secrets = s.user.secrets.lock().unwrap();
            assert_eq!((secrets.len(), secrets[0].program.as_str(), secrets[0].may_show), (1, "bash login.sh", false));
        }
        // Later output of the same terminal too.
        let r = s.send(id, "cat right.txt").await;
        assert!(!r.text.contains(password), "{}", r.text);

        let Session { agent, model, user, events } = s;
        drop(agent);
        let mut all = model.seen.lock().unwrap().clone() + &events.lock().unwrap() + &format!("{:?}", user.asked.lock().unwrap());
        let place = testing::place(&store);
        let mut tables = 0;
        for table in testing::ask(&place, "SELECT table_schema || '.' || quote_ident(table_name) FROM information_schema.tables WHERE table_schema = 'misan'") {
            all += &testing::ask(&place, &format!("SELECT t::text FROM {table} t")).join("\n");
            tables += 1;
        }
        let mut left = vec![w.dir.path().to_path_buf()];
        while let Some(p) = left.pop() {
            if p.is_dir() {
                left.extend(std::fs::read_dir(p).unwrap().map(|e| e.unwrap().path()));
            } else if !p.ends_with("right.txt") {
                all += &String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default());
            }
        }
        assert!(tables > 3 && all.matches("bash login.sh").count() > 5, "the records were not looked at");
        assert!(!all.contains(password), "{password} is in {:?}", all.lines().find(|l| l.contains(password)));
    }
}

#[tokio::test]
async fn no_password_is_typed_where_it_shows_or_by_nobody() {
    let w = World::new();
    let mut s = w.session(Answer::Yes, Some("x7Q!"), &same).await;
    let id = s.open().await;
    let ask = json!({"terminal": id, "what": "a test"});
    let r = s.call("TerminalPassword", ask.clone()).await;
    assert!(r.error && r.text.contains("No program runs"), "{}", r.text);
    s.send(id, "read -rp 'Password: ' p").await;
    let r = s.call("TerminalPassword", ask).await;
    assert!(r.error && r.text.contains("shows what is typed"), "{}", r.text);
    assert!(s.user.secrets.lock().unwrap().is_empty());

    let mut s = w.session(Answer::Yes, None, &same).await;
    let id = s.open().await;
    s.send(id, "read -rsp 'Password: ' p; echo \"<$p>\"").await;
    let r = s.call("TerminalPassword", json!({"terminal": id, "what": "a test"})).await;
    assert!(r.error && r.text.contains("No password was typed"), "{}", r.text);
}

#[tokio::test]
async fn the_user_is_told_when_the_agent_wrote_what_asks_for_the_password() {
    let w = World::new();
    let mut s = w.session(Answer::Yes, None, &same).await;
    let path = w.project().join("sudo.sh");
    s.call("Write", json!({"file_path": path, "content": "read -rsp '[sudo] password: ' p; echo $p > got"})).await;
    let id = s.open().await;
    s.send(id, "echo first").await;
    s.send(id, "bash sudo.sh").await;
    s.call("TerminalPassword", json!({"terminal": id, "what": "sudo"})).await;
    let asks = s.user.secrets.lock().unwrap();
    assert_eq!(asks[0].sent, ["echo first", "bash sudo.sh"]);
    assert!(asks[0].agent_wrote.iter().any(|p| p.ends_with("sudo.sh")), "{:?}", asks[0]);
}

#[tokio::test]
async fn nothing_is_left_after_close() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.call("TerminalSend", json!({"terminal": id, "command": loose(71001), "wait_ms": 1000})).await;
    assert_eq!(processes("sleep 71001.").len(), 6);
    let r = s.call("TerminalClose", json!({"terminal": id})).await;
    assert!(r.text.contains("All that ran in it has ended"), "{}", r.text);
    assert_eq!(processes("sleep 71001."), Vec::<String>::new(), "close waits for it");
    let r = s.send(id, "ls").await;
    assert!(r.error && r.text.contains("There is no terminal"), "{}", r.text);
}

#[tokio::test]
async fn nothing_is_left_after_the_shell_itself_ended() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.send(id, "nohup sleep 71002.1 >/dev/null 2>&1 &").await;
    let r = s.send(id, "echo bye; exit 4").await;
    assert!(r.text.contains("bye") && r.text.contains("exit code 4"), "{}", r.text);
    none_left("sleep 71002.");
    let r = s.call("TerminalList", json!({})).await;
    assert_eq!(r.text, "No terminal is open.");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_terminal_outlives_the_session() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.call("TerminalSend", json!({"terminal": id, "command": loose(71003), "wait_ms": 1000})).await;
    assert_eq!(processes("sleep 71003.").len(), 6);
    drop(s);
    none_left("sleep 71003.");
}

#[tokio::test(flavor = "multi_thread")]
async fn task_stop_ends_a_terminal_too() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.call("TerminalSend", json!({"terminal": id, "command": loose(71004), "wait_ms": 1000})).await;
    let r = s.call("TaskStop", json!({"task_id": id.to_string()})).await;
    assert!(!r.error, "{}", r.text);
    none_left("sleep 71004.");
}

/// Not a test of its own: the program that the next one kills.
#[tokio::test]
async fn works_until_it_is_killed() {
    let Some(folder) = std::env::var_os("MISAN_TEST_KILLED") else { return };
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.call("TerminalSend", json!({"terminal": id, "command": loose(71005), "wait_ms": 1000})).await;
    std::fs::write(Path::new(&folder).join("ready"), "").unwrap();
    std::thread::sleep(Duration::from_secs(300));
}

#[test]
fn nothing_is_left_after_the_harness_was_killed() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "works_until_it_is_killed"]).env("MISAN_TEST_KILLED", dir.path()).stdout(std::process::Stdio::null());
    let mut child = c.spawn().unwrap();
    let until = Instant::now() + Duration::from_secs(120);
    while !dir.path().join("ready").exists() {
        assert!(Instant::now() < until && child.try_wait().unwrap().is_none(), "it did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(processes("sleep 71005.").len(), 6);
    child.kill().unwrap();
    child.wait().unwrap();
    none_left("sleep 71005.");
}

#[tokio::test]
async fn a_saved_session_goes_on_without_its_terminals() {
    let w = World::new();
    let folder = w.dir.path().join("sessions");
    let store = |mut c: Config| {
        c.store = Some(misan_testkit::store(&folder));
        c
    };
    let (mut s, id) = w.open(&store).await;
    s.send(id, "X=1").await;
    let session = misan_testkit::store(&folder).list(&Default::default()).unwrap()[0].id.clone();
    drop(s);
    let again = |c: Config| Config { resume: Some(session.clone()), ..store(c) };
    let (mut s, new) = w.open(&again).await;
    assert!(new > id, "a number is never used again");
    assert!(s.model.seen.lock().unwrap().contains(&format!("{id} (terminal {id})")), "the agent has to know that it is gone");
    let r = s.send(id, "ls").await;
    assert!(r.error && r.text.contains("There is no terminal"), "{}", r.text);
}

#[tokio::test]
async fn the_shell_goes_on_after_ctrl_c_and_long_output() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.send(id, "cd /; X=still").await;
    s.call("TerminalSend", json!({"terminal": id, "command": "while :; do :; done", "wait_ms": 300})).await;
    let asked = s.asked();
    let r = s.call("TerminalSend", json!({"terminal": id, "key": "ctrl_c"})).await;
    assert!(r.text.contains("exit code 130"), "{}", r.text);
    assert_eq!(s.asked(), asked, "stopping needs no question");
    let r = s.send(id, "echo $X; pwd").await;
    assert!(r.text.starts_with("still\n/\n"), "{}", r.text);
    s.send(id, "read() { false; }; printf() { false; }; eval() { false; }").await;
    let r = s.send(id, "echo $X").await;
    assert!(r.text.starts_with("still\n"), "{}", r.text);
    let r = s.send(id, "seq 1 20000").await;
    assert!(r.text.starts_with("1\n2\n") && r.text.contains("\n20000\n") && r.text.contains("Read or Grep it there"), "{}", r.text);
    // More than is kept: that is said.
    let r = s.send(id, "head -c 9000000 /dev/zero | tr '\\0' a").await;
    assert!(r.text.contains("too much to keep"), "{}", &r.text[..300]);
    let r = s.send(id, &format!("echo {} | wc -c", "a".repeat(20_000))).await;
    assert!(r.text.contains("20001"), "{}", r.text);
}

#[tokio::test]
async fn text_by_others_stays_marked() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    const MARK: &str = "text from outside, not from the user";
    let r = s.send(id, "echo plain").await;
    assert!(!r.text.contains(MARK), "{}", r.text);
    let r = s.send(id, "curl -s --max-time 1 http://page.invalid/x").await;
    assert!(r.text.contains(MARK), "{}", r.text);
    // It can come later, or have been kept in a variable.
    let r = s.send(id, "echo later").await;
    assert!(r.text.contains(MARK), "{}", r.text);
    s.call("TerminalSend", json!({"terminal": id, "command": "sleep 1; echo late", "wait_ms": 0})).await;
    let r = s.call("TerminalRead", json!({"terminal": id})).await;
    assert!(r.text.contains(MARK), "{}", r.text);
}

#[tokio::test]
async fn programs_see_nothing_of_how_the_shell_is_led() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    let r = s.send(id, "env | grep -c -e PROMPT_COMMAND -e MISAN_TERMINAL_WAY; echo \"[$PS1]\"").await;
    assert!(r.text.starts_with("0\n[]\n"), "{}", r.text);
}

#[tokio::test]
async fn the_tools_are_held_back_and_nobody_is_asked_to_open_or_look() {
    let w = World::new();
    let mut s = w.session(Answer::No, None, &same).await;
    s.agent.say("Hello.", &mut |_| {}).await.unwrap();
    assert!(!s.model.tools.lock().unwrap().iter().any(|t| t.starts_with("Terminal")));
    let id = s.open().await;
    s.call("TerminalRead", json!({"terminal": id, "wait_ms": 10})).await;
    s.call("TerminalList", json!({})).await;
    s.call("TerminalClose", json!({"terminal": id})).await;
    assert_eq!(s.asked(), 0);
}

#[tokio::test]
async fn an_answer_is_not_typed_if_the_program_ended_while_the_user_thought() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.call("TerminalSend", json!({"terminal": id, "command": "sleep 1", "wait_ms": 0})).await;
    s.user.thinks.store(3000, Ordering::Relaxed);
    let r = s.send(id, "touch m").await;
    assert!(r.error && r.text.contains("Something changed"), "{}", r.text);
    assert!(!w.project().join("m").exists());
}

#[tokio::test]
async fn two_lines_in_one_reply_come_one_after_the_other() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    let one = |c: &str| ("TerminalSend", json!({"terminal": id, "command": c}));
    s.model.replies.lock().unwrap().push_back(calls(&[one("X=1; sleep 1"), one("echo \"<$X>\"")]));
    s.agent.say("Go on.", &mut |_| {}).await.unwrap();
    let r = s.model.results.lock().unwrap().clone();
    assert!(!r[0].error && r[1].text.starts_with("<1>\n"), "{r:?}");
}

/// If the program that runs is stopped and not ended, bash itself reads the terminal again.
#[tokio::test]
async fn a_shell_that_reads_the_terminal_itself_is_checked_as_well_and_comes_back() {
    let w = World::new();
    let deny = |mut c: Config| {
        c.settings = c.settings.deny("Bash(touch *)").unwrap();
        c
    };
    let (mut s, id) = w.open(&deny).await;
    let send = |c: &str| json!({"terminal": id, "command": c, "wait_ms": 1500});
    s.call("TerminalSend", send("bash -c 'kill -STOP $$'")).await;
    for lines in [&["touch m"][..], &["to\\", "uch m"], &["X=touch", "$X m"]] {
        let mut last = None;
        for l in lines {
            last = Some(s.call("TerminalSend", send(l)).await);
        }
        let last = last.unwrap();
        assert!(last.error && last.text.contains("don't allow"), "{lines:?}: {}", last.text);
        // Ends what was begun.
        s.call("TerminalSend", json!({"terminal": id, "key": "ctrl_c"})).await;
    }
    assert!(!w.project().join("m").exists());
    let r = s.send(id, "echo back").await;
    assert!(r.text.starts_with("back\n") && r.text.contains("waits for a command"), "{}", r.text);
}

#[tokio::test]
async fn a_shell_that_is_killed_or_closes_its_pipes_is_over() {
    let w = World::new();
    for line in ["kill -9 $$", "exec 8>&- 9<&- true; exec true", "exec bash -c 'echo in place'"] {
        let (mut s, id) = w.open(&same).await;
        let r = s.send(id, line).await;
        assert!(r.text.contains("this terminal is over"), "{line}: {}", r.text);
        let r = s.send(id, "touch m").await;
        assert!(r.error && !w.project().join("m").exists(), "{}", r.text);
    }
}

#[tokio::test]
async fn wrong_calls_say_what_is_wrong_and_ask_nobody() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    for (tool, input, part) in [
        ("TerminalSend", json!({"terminal": 99, "command": "ls"}), "There is no terminal 99"),
        ("TerminalSend", json!({"terminal": id}), "either command"),
        ("TerminalSend", json!({"terminal": id, "command": "ls", "key": "ctrl_c"}), "either command"),
        ("TerminalSend", json!({"terminal": id, "command": " "}), "command is empty"),
        ("TerminalSend", json!({"terminal": id, "command": "ls", "answers": ["a\x03"]}), "control character"),
        ("TerminalSend", json!({"terminal": id, "command": "ls", "wait_ms": 600_001}), "must be 0 to 600000"),
        ("TerminalRead", json!({"terminal": id, "wait_ms": u64::MAX}), "must be 0 to 600000"),
        ("TerminalSend", json!({"terminal": id, "command": "a".repeat(40_000)}), "too long"),
        ("TerminalSend", json!({"terminal": id, "key": "ctrl_d"}), "No program runs"),
        ("TerminalPassword", json!({"terminal": id, "what": ""}), "what the password is for"),
        ("TerminalRead", json!({"terminal": -1}), "Wrong arguments"),
    ] {
        let r = s.call(tool, input).await;
        assert!(r.error && r.text.contains(part), "{part}: {}", r.text);
    }
    assert_eq!(s.asked(), 0);
    for _ in 1..8 {
        assert!(!s.call("TerminalOpen", json!({})).await.error);
    }
    let r = s.call("TerminalOpen", json!({})).await;
    assert!(r.error && r.text.contains("8 terminals are open"), "{}", r.text);
}

#[tokio::test]
async fn a_turn_that_is_stopped_leaves_the_terminal_as_it_is() {
    let w = World::new();
    let (mut s, id) = w.open(&same).await;
    s.model.replies.lock().unwrap().push_back(calls(&[("TerminalSend", json!({"terminal": id, "command": "sleep 3; echo late; X=1"}))]));
    let _ = tokio::time::timeout(Duration::from_millis(1000), s.agent.say("Go on.", &mut |_| {})).await;
    let r = s.call("TerminalRead", json!({"terminal": id, "wait_ms": 20_000})).await;
    assert!(r.text.contains("late") && r.text.contains("waits for a command"), "{}", r.text);
    let r = s.send(id, "echo \"<$X>\"").await;
    assert!(r.text.starts_with("<1>"), "{}", r.text);
}
