//! Output that is too long, commands that take too long, keys, dangerous commands, loops, and hooks for the user's messages.

mod common;
use common::*;
use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Ended};
use misan_harness::effects::of_command;
use misan_harness::guard::Answer;
use misan_harness::loops::{self, Limits};
use misan_harness::model::*;
use misan_harness::plugin::{Hooks, Plugin, Registry, Then, Told, XEffect};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use serde_json::{json, Value};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

struct Set {
    dir: tempfile::TempDir,
    user: Arc<Script>,
    model: Arc<Fake>,
    agent: Agent,
}

const TOKEN: &str = "Qx7-very-unusual-41-value";

/// What the program that runs the harness has in its environment.
fn keys() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::env::set_var("CARE_TOKEN", TOKEN);
        std::env::set_var("CARE_PLAIN", "just a word");
        std::env::set_var("CARE_PASSED_TOKEN", "Lm3-another-unusual-value");
    });
}

async fn set(replies: Vec<Result<Reply, ModelError>>, change: impl FnOnce(&mut Config)) -> Set {
    keys();
    let dir = tempfile::tempdir().unwrap();
    let user = Arc::new(Script::default());
    let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
    let mut c = Config::new(model.clone(), Settings::new(dir.path()).unwrap().allow("Bash").unwrap(), user.clone());
    c.skills.clear();
    c.options = no_retries();
    change(&mut c);
    Set { agent: session::start(c).await.unwrap(), model, user, dir }
}

impl Set {
    async fn go(&mut self) -> Ended {
        self.agent.say("go", &mut |_| {}).await.unwrap()
    }
    fn sent(&self) -> Vec<Message> {
        self.model.sent.lock().unwrap().last().unwrap().clone()
    }
    fn result(&self) -> String {
        let last = self.sent();
        let results = last.iter().rev().find_map(|m| if let Message::Results(r) = m { Some(r) } else { None });
        results.unwrap().iter().map(|r| r.text.as_str()).collect::<Vec<_>>().join("\n")
    }
}

fn bash(c: &str) -> (&'static str, Value) {
    ("Bash", json!({ "command": c }))
}

fn file_in(text: &str) -> PathBuf {
    let from = text.find("misan-output").unwrap();
    let start = text[..from].rfind([' ', '\n']).unwrap() + 1;
    text[start..].split(". ").next().unwrap().trim_end_matches('.').into()
}

#[tokio::test]
async fn what_was_cut_is_in_a_file_that_the_agent_can_search() {
    let list = vec![calls(&[bash("seq 1 60000; echo NEEDLE; seq 1 60000")]), says("ok")];
    let mut s = set(list, |_| {}).await;
    s.go().await;
    let text = s.result();
    assert!(!text.contains("NEEDLE") && text.len() < 60_000, "{}", text.len());
    let file = file_in(&text);
    let grep = ("Grep", json!({"pattern": "NEEDLE", "path": file, "output_mode": "content"}));
    s.model.replies.lock().unwrap().extend([calls(&[grep]), says("ok")]);
    s.go().await;
    assert!(s.result().contains("NEEDLE"), "{}", s.result());
    assert_eq!(s.user.count(), 0);
    drop(s);
    assert!(!file.exists(), "a session that is not saved leaves nothing behind");
}

#[tokio::test]
async fn a_slow_command_goes_on_in_the_background_and_does_not_start_twice() {
    let slow = json!({"command": "echo start >> log; sleep 0.6; echo finished", "timeout": 200});
    let stops = json!({"command": "sleep 5; echo never", "timeout": 100, "stop_at_timeout": true});
    let mut s = set(vec![calls(&[("Bash", slow), ("Bash", stops)]), says("ok"), says("seen")], |_| {}).await;
    s.go().await;
    let text = s.result();
    assert!(text.contains("goes on in the background as task 1") && !text.contains("never"), "{text}");
    tokio::time::timeout(Duration::from_secs(9), s.agent.notice()).await.expect("no notice came");
    s.agent.go_on(&mut |_| {}).await.unwrap();
    let last = format!("{:?}", s.sent());
    assert!(last.contains("finished") || std::fs::read_to_string(file_in(&text)).unwrap().contains("finished"), "{last}");
    assert_eq!(std::fs::read_to_string(s.dir.path().join("log")).unwrap(), "start\n");
}

#[tokio::test]
async fn what_came_is_kept_when_a_stream_stays_open() {
    let mut s = set(vec![calls(&[bash("echo early; sleep 30 &")]), says("ok")], |_| {}).await;
    let start = std::time::Instant::now();
    s.go().await;
    assert!(s.result().contains("early") && s.result().contains("kept the output open"), "{}", s.result());
    assert!(start.elapsed() < Duration::from_secs(15));
}

#[tokio::test]
async fn commands_get_no_keys_and_no_one_sees_their_values() {
    let show = bash("echo \"[$CARE_TOKEN] [$CARE_PLAIN] [$CARE_PASSED_TOKEN]\"");
    let print = bash(&format!("printf '%s-very-unusual-41-value' Qx7; echo {}", "x".repeat(10)));
    let mut s = set(vec![calls(&[show, print]), says("ok")], |c| {
        c.settings = c.settings.clone().pass_env_to("echo", "CARE_PASSED_TOKEN");
    })
    .await;
    s.go().await;
    let text = s.result();
    assert!(text.contains("[] [just a word] [") && !text.contains("[] [just a word] []"), "{text}");
    assert!(!text.contains(TOKEN) && text.contains("hidden: CARE_TOKEN"), "{text}");
    assert!(s.agent.system().contains("CARE_TOKEN") && !s.agent.system().contains(TOKEN));
}

#[test]
fn commands_that_can_not_be_taken_back_are_recognised() {
    let has = |c: &str, e: XEffect| of_command(c).iter().any(|f| std::mem::discriminant(f) == std::mem::discriminant(&e));
    for c in ["cargo publish", "npm publish --access public", "gh pr merge 3", "twine upload dist/*", "docker push me/app:1"] {
        assert!(has(c, XEffect::PublishPublic), "{c}");
    }
    for c in ["gh pr comment 3 -b hi", "gh issue create -t x"] {
        assert!(has(c, XEffect::SendAsUser), "{c}");
    }
    for c in ["cat x > /dev/sda", "gh repo delete me/x", "npm unpublish x", "format d:", "vssadmin delete shadows /all"] {
        assert!(has(c, XEffect::PermanentDelete), "{c}");
    }
    for c in ["cargo publish --dry-run", "npm run format", "echo x > /dev/null", "gh pr view 3", "docker pull x", "grep publish a.txt"] {
        assert!(of_command(c).is_empty(), "{c}: {:?}", of_command(c));
    }
}

#[tokio::test]
async fn an_agent_in_circles_is_warned_and_then_stopped_and_one_that_gets_on_is_not() {
    let same = || calls(&[bash("cat gone")]);
    let mut s = set((0..9).map(|_| same()).collect(), |_| {}).await;
    let Ended::EndedBy { plugin, .. } = s.go().await else { panic!("it went on") };
    assert_eq!(plugin, loops::NAME);
    assert_eq!(s.model.sent.lock().unwrap().len(), 5);
    assert!(format!("{:?}", s.sent()).contains("3 times in a row"));

    // Two calls in turn are a circle too.
    let pair = |i: usize| calls(&[bash(if i.is_multiple_of(2) { "echo a" } else { "echo b" })]);
    let mut s = set((0..20).map(pair).collect(), |_| {}).await;
    assert!(matches!(s.go().await, Ended::EndedBy { .. }));

    // The same test after each change is none, and neither is waiting.
    let steps = |i: usize| match i % 2 {
        0 => calls(&[bash(&format!("echo {i} > f"))]),
        _ => calls(&[bash("echo 3 tests failed")]),
    };
    let waits = |_| calls(&[bash("sleep 0.01; echo busy")]);
    let mut s = set((0..14).map(steps).chain((0..8).map(waits)).chain([says("done")]).collect(), |_| {}).await;
    assert_eq!(s.go().await, Ended::Answer("done".into()));

    let mut s = set((0..9).map(|_| same()).chain([says("done")]).collect(), |c| c.loops = None).await;
    assert_eq!(s.go().await, Ended::Answer("done".into()));
    let mut s = set((0..9).map(|_| same()).collect(), |c| c.loops = Some(Limits { warn: 2, stop: 3 })).await;
    s.go().await;
    assert_eq!(s.model.sent.lock().unwrap().len(), 3);
}

/// Looks at what the user says, and has settings of its own.
struct Listens(PathBuf);
impl Plugin for Listens {
    fn name(&self) -> &str {
        "listens"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.guard(&self.0);
        to.hooks(Listens(self.0.clone()));
        Ok(())
    }
}
impl Hooks for Listens {
    fn user_message<'a>(&'a self, m: &'a Told<'a>) -> BoxFuture<'a, Then> {
        let then = match m.text {
            t if t.contains("password") => Then::EndTurn("it holds a password".into()),
            t if t.contains("ticket") => Then::Note("Ticket 7 is about doors.".into()),
            _ => Then::GoOn,
        };
        Box::pin(async { then })
    }
}

#[tokio::test]
async fn a_hook_can_add_to_a_message_of_the_user_or_keep_it_back() {
    let task = json!({"description": "d", "prompt": "the ticket"});
    let mut s = set(vec![calls(&[("Agent", task)]), says("sub"), says("ok"), says("later")], |c| c.plugins.push(Arc::new(Listens("x".into())))).await;
    s.agent.say("do the ticket", &mut |_| {}).await.unwrap();
    let sent = s.model.sent.lock().unwrap().clone();
    let [Message::User(_), Message::Note(n)] = &sent[0][..] else { panic!("{sent:?}") };
    assert!(n.contains("listens") && n.contains("about doors"), "{n}");
    assert_eq!(sent[1].len(), 1, "what an agent tells another is no message of the user");
    let end = s.agent.say("my password is x", &mut |_| {}).await.unwrap();
    assert_eq!(end, Ended::EndedBy { plugin: "listens".into(), why: "it holds a password".into() });
    assert_eq!(s.model.sent.lock().unwrap().len(), 3);
    s.agent.say("something else", &mut |_| {}).await.unwrap();
    assert!(!format!("{:?}", s.sent()).contains("my password"));
}

#[tokio::test]
async fn the_settings_of_hooks_are_not_changed_unasked() {
    let write = |p: PathBuf| ("Write", json!({"file_path": p, "content": "x"}));
    let dir = tempfile::tempdir().unwrap();
    let (hooks, other) = (dir.path().join("hooks.toml"), dir.path().join("other.toml"));
    let list = calls(&[write(hooks.clone()), write(other.clone()), bash(&format!("echo x > {}", hooks.display()))]);
    let mut s = set(vec![list, says("ok")], |c| {
        c.settings = Settings::new(dir.path()).unwrap().allow("Bash").unwrap().allow("Write").unwrap();
        c.plugins.push(Arc::new(Listens(hooks.clone())));
    })
    .await;
    s.user.will(Answer::No);
    s.go().await;
    assert_eq!(s.user.count(), 2, "{}", s.result());
    assert!(!hooks.exists() && other.exists());
}
