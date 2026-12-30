//! What the guard makes of a tool that types into an open shell.
mod common;

use common::Rig;
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Job, Refused, Reviewer, SecretAsk};
use misan_harness::model::ToolCall;
use misan_harness::settings::Settings;
use misan_harness::tools::{Access, Output, Plan, ShellKind, Spec, Tool, Typed};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Types `line` after `before`, and gives `gives`.
struct Types {
    spec: Spec,
    shell: ShellKind,
    by_others: bool,
}

impl Types {
    fn new(shell: ShellKind) -> Types {
        Types { spec: Spec::new("Types", "", json!({"type": "object"})), shell, by_others: false }
    }
}

impl Tool for Types {
    fn spec(&self) -> &Spec {
        &self.spec
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let text = |name: &str| input[name].as_str().unwrap_or_default().to_string();
        let whole = format!("{}{}", text("before"), text("command"));
        let also = input["also"].as_str().map(String::from).into_iter().collect();
        let access = if input["own"] == true { Access::Own } else { Access::Shell(whole) };
        Ok(Plan { typed: Some(Typed { shell: self.shell, line: text("command"), also }), ..access.into() })
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        let by_others = self.by_others;
        Box::pin(async move { Output { by_others, ..Output::ok("ran") } })
    }
}

async fn call(rig: &mut Rig, tool: Types, input: Value) -> Result<Output, Refused> {
    static MESSAGE: AtomicU64 = AtomicU64::new(1000);
    let n = MESSAGE.fetch_add(1, Ordering::Relaxed);
    let call = ToolCall { id: format!("t{n}"), name: "Types".into(), input };
    let done = rig.guard.clear(Arc::new(tool), &call, n).await?.run().await;
    Ok(rig.guard.finished(done))
}

async fn bash(rig: &mut Rig, input: Value) -> Result<Output, Refused> {
    call(rig, Types::new(ShellKind::Bash), input).await
}

fn rig(rules: impl FnOnce(Settings) -> Result<Settings, String>) -> Rig {
    Rig::with(|s| rules(s).unwrap())
}

#[tokio::test]
async fn the_rules_of_the_shell_refuse_and_ask_but_do_not_allow() {
    let mut r = rig(|s| s.deny("Bash(rm *)")?.ask("Bash(git *)")?.allow("Bash(ls *)")?.allow("Types(echo *)")?.deny("PowerShell(del *)"));
    // The new line, the whole, and each other way to read it.
    for input in [json!({"command": "rm a"}), json!({"before": "r", "command": "m a"}), json!({"command": "$X a", "also": "rm a"})] {
        let e = bash(&mut r, input).await.unwrap_err();
        assert_eq!((e.kind, r.user.count()), ("deny rule", 0));
    }
    // The rules of the other shell are about other commands.
    bash(&mut r, json!({"command": "del a"})).await.unwrap_err();
    assert_eq!(r.user.count(), 1);
    let e = call(&mut r, Types::new(ShellKind::PowerShell), json!({"command": "del a"})).await.unwrap_err();
    assert_eq!((e.kind, r.user.count()), ("deny rule", 1));
    for (input, asked) in [
        (json!({"command": "ls a"}), true), (json!({"command": "echo a"}), false), (json!({"command": "echo a", "also": "git a"}), true),
        (json!({"before": "X=1\n", "command": "echo a"}), true),
    ] {
        let before = r.user.count();
        r.user.will(Answer::Yes);
        bash(&mut r, input.clone()).await.unwrap();
        assert_eq!(r.user.count() > before, asked, "{input}");
        r.user.answers.lock().unwrap().clear();
    }
}

#[tokio::test]
async fn without_a_line_only_a_rule_against_all_commands_counts() {
    let own = json!({"own": true});
    let mut r = rig(|s| s.deny("Bash(rm *)")?.ask("Bash"));
    bash(&mut r, own.clone()).await.unwrap();
    assert_eq!(r.user.count(), 0);
    let mut r = rig(|s| s.deny("Bash"));
    assert_eq!(bash(&mut r, own).await.unwrap_err().kind, "deny rule");
}

/// Agrees to everything.
struct Agrees;

impl Reviewer for Agrees {
    fn review<'a>(&'a self, _: &'a misan_harness::guard::Case) -> BoxFuture<'a, Option<misan_harness::guard::Verdict>> {
        Box::pin(async { Some(misan_harness::guard::Verdict::Allow) })
    }
}

#[tokio::test]
async fn no_reviewer_lets_through_what_the_user_declined_with_other_lines_before_it() {
    let mut r = Rig::new();
    r.call("Bash", json!({"command": "make clean"})).await.unwrap_err();
    r.guard.set_reviewer(Arc::new(Agrees));
    bash(&mut r, json!({"command": "make all"})).await.unwrap();
    assert_eq!(r.user.count(), 1);
    for before in ["", "X=1\n"] {
        bash(&mut r, json!({"before": before, "command": "make clean"})).await.unwrap_err();
    }
    let asked = r.user.count();
    assert!(asked >= 2);
    // Once the user agrees, it is not held against it any more.
    r.guard.new_turn("Go on, do it");
    r.user.will(Answer::Yes);
    bash(&mut r, json!({"before": "X=1\n", "command": "make clean"})).await.unwrap();
    assert_eq!(r.user.count(), asked + 1);
    bash(&mut r, json!({"before": "X=2\n", "command": "make clean"})).await.unwrap();
    assert_eq!(r.user.count(), asked + 1);
    // And the other way: what was declined in an open shell is known as a command of its own.
    let mut r = Rig::new();
    bash(&mut r, json!({"before": "X=1\n", "command": "make clean"})).await.unwrap_err();
    r.guard.set_reviewer(Arc::new(Agrees));
    r.call("Bash", json!({"command": "make clean"})).await.unwrap_err();
}

#[tokio::test]
async fn a_tool_can_say_that_its_text_is_by_others() {
    let mut r = rig(|s| s.allow("Types"));
    assert_eq!(bash(&mut r, json!({"command": "ls"})).await.unwrap().text, "ran");
    let _ = r.call("Bash", json!({"command": "make a"})).await;
    let tool = Types { by_others: true, ..Types::new(ShellKind::Bash) };
    let text = call(&mut r, tool, json!({"command": "ls"})).await.unwrap().text;
    assert!(text.contains("text from outside, not from the user") && text.ends_with("\nran"), "{text}");
    let _ = r.call("Bash", json!({"command": "make b"})).await;
    let heard: Vec<_> = r.user.asked.lock().unwrap().iter().map(|q| q.heard_others).collect();
    assert_eq!(heard, [false, true]);
}

#[test]
fn the_question_for_a_password_shows_all_that_could_give_a_thief_away() {
    let ask = SecretAsk {
        what: "sudo\u{202e}".into(),
        program: "bash a.sh".into(),
        sent: vec!["cd x".into(), "bash a.sh".into()],
        agent_wrote: vec!["/p/a.sh".into()],
        may_show: true,
        heard_others: true,
    };
    let text = ask.to_string();
    for part in ["202e", "What runs: bash a.sh", "cd x", "/p/a.sh", "text from outside", "whether the program shows"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains('\u{202e}'));
}
