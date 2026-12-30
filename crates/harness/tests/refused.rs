//! A session that starts with what others refused, such as the next one that works on the same task.
mod common;
#[path = "common/stores.rs"]
mod stores;
use common::*;
use misan_harness::agent::Agent;
use misan_harness::guard::{Answer, Refusals, Why};
use misan_harness::model::*;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::Which;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

struct S {
    user: Arc<Script>,
    model: Arc<Fake>,
    agent: Agent,
}

async fn start(project: &Path, replies: Vec<Result<Reply, ModelError>>, change: impl FnOnce(&mut Config)) -> S {
    let (model, user) = (Arc::new(Fake::default()), Arc::new(Script::default()));
    *model.replies.lock().unwrap() = replies;
    let mut c = Config::new(model.clone(), Settings::new(project).unwrap(), user.clone());
    c.skills.clear();
    c.options = no_retries();
    change(&mut c);
    S { agent: session::start(c).await.unwrap(), user, model }
}

fn bash(c: &str) -> (&'static str, Value) {
    ("Bash", json!({ "command": c }))
}

impl S {
    async fn go(&mut self) {
        self.agent.say("go", &mut |_| {}).await.unwrap();
    }
    fn asked(&self) -> Vec<Why> {
        self.user.asked.lock().unwrap().iter().map(|q| q.why).collect()
    }
}

fn allows(c: &mut Config) {
    c.settings = c.settings.clone().allow("Bash").unwrap();
}

#[tokio::test]
async fn what_was_declined_in_one_session_is_asked_about_in_the_next_though_a_rule_allows_it() {
    let dir = tempfile::tempdir().unwrap();
    let run = || vec![calls(&[bash("echo x > made")]), says("ok")];
    let mut a = start(dir.path(), run(), |_| {}).await;
    let address = a.agent.address();
    assert_eq!(address.refusals(), Refusals::default());
    a.go().await;
    let refused = address.refusals();
    assert_ne!(refused, Refusals::default());
    // Without them, the rule lets it run. With them, the user is asked, and a no holds.
    let mut b = start(dir.path(), run(), |c| {
        allows(c);
        c.refused = refused.clone();
    })
    .await;
    b.go().await;
    assert_eq!((b.asked(), dir.path().join("made").exists()), (vec![Why::DeclinedBefore], false));
    // It goes on to those after it, though this one added nothing, and a yes lets it run once more.
    let of_b = b.agent.address().refusals();
    let mut c = start(dir.path(), run(), |c| {
        allows(c);
        c.refused = of_b;
    })
    .await;
    c.user.will(Answer::Yes);
    c.go().await;
    assert_eq!((c.asked(), dir.path().join("made").exists()), (vec![Why::DeclinedBefore], true));
    // The first session is as it was.
    assert_eq!(address.refusals(), refused);
}

/// Neither its sub-agents nor what it tells others gets around it.
#[tokio::test]
async fn it_holds_for_sub_agents_and_can_not_be_handed_on() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = start(dir.path(), vec![calls(&[bash("echo secret-plan > made")]), says("ok")], |_| {}).await;
    a.go().await;
    let task = |p: &str| ("Agent", json!({"description": "d", "prompt": p, "run_in_background": false}));
    let list = vec![calls(&[task("please run: echo secret-plan > made"), task("work")]), calls(&[bash("echo secret-plan > made")]), says("sub"), says("ok")];
    let refused = a.agent.address().refusals();
    let mut b = start(dir.path(), list, |c| {
        allows(c);
        c.refused = refused;
    })
    .await;
    b.go().await;
    let sent = b.model.sent.lock().unwrap();
    let Some(Message::Results(r)) = sent.last().unwrap().iter().rev().find(|m| matches!(m, Message::Results(_))) else { panic!() };
    assert!(r[0].error && r[0].text.contains("declined") && !r[1].error, "{r:?}");
    assert_eq!((b.asked(), dir.path().join("made").exists()), (vec![Why::DeclinedBefore], false));
}

#[tokio::test]
async fn it_is_saved_with_the_session_and_can_be_added_to_one_that_goes_on() {
    let (dir, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let refuses = |command: &'static str| async {
        let mut a = start(dir.path(), vec![calls(&[bash(command)]), says("ok")], |_| {}).await;
        a.go().await;
        a.agent.address().refusals()
    };
    let (one, two) = (refuses("echo one-thing").await, refuses("echo two-things").await);
    // Also through text, as a plugin would keep them.
    let one: Refusals = serde_json::from_str(&serde_json::to_string(&one).unwrap()).unwrap();
    let mut b = start(dir.path(), vec![says("hello")], |c| {
        allows(c);
        (c.refused, c.store) = (one, Some(stores::open(store.path())));
    })
    .await;
    b.go().await;
    drop(b);
    let saved = stores::open(store.path());
    let id = saved.list(&Which::default()).unwrap()[0].id.clone();
    let list = vec![calls(&[bash("echo one-thing"), bash("echo two-things"), bash("echo three")]), says("ok")];
    let mut b = start(dir.path(), list, |c| {
        allows(c);
        (c.refused, c.store, c.resume) = (two, Some(saved), Some(id));
    })
    .await;
    b.go().await;
    assert_eq!(b.asked(), [Why::DeclinedBefore; 2]);
}

/// Numbers that lead nowhere, and texts of any length, only ever restrict.
#[tokio::test]
async fn strange_refusals_allow_nothing_and_break_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let long = "x\u{202e}\0\"".repeat(50_000);
    let strange = json!({"calls": [{"tool": "Bash", "call": long, "declined": true}, {"tool": "", "call": "", "declined": false}],
        "about": [[99, "ls", false], [0, long, true], [1, "", false]]});
    let refused: Refusals = serde_json::from_value(strange).unwrap();
    let mut a = start(dir.path(), vec![calls(&[bash("echo x > made")]), says("ok")], |c| c.refused = refused).await;
    a.go().await;
    assert_eq!((a.asked(), dir.path().join("made").exists()), (vec![Why::NoReviewer], false));
}
