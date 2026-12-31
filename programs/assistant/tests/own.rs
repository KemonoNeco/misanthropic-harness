//! What the user sets up besides the model: a database server of their own, and Ollama's own interface. The programs are the real ones.

use futures::future::BoxFuture;
use misan_assistant::bounds::Reviewers;
use misan_assistant::connect::Kind;
use misan_assistant::{Assistant, Base, Choices};
use misan_database::testing::{self, Own};
use misan_database::Address;
use misan_harness::agent::Agent;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::session;
use misan_plugin_growth::Reviews;
use misan_testkit::stand_in::{makes, until, Ollama};
use misan_testkit::{elsewhere, holds, home};
use serde_json::json;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

const OLD: &[u8] = include_bytes!("../../../crates/import/tests/old-sessions.db");
/// Without a form that is known, so that only what is done about it keeps it away.
const PASSWORD: &str = "Zebra-7-stripes";

struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}

/// Runs it with the password in the environment. Whether it worked, and all that it said.
fn program(home: &Path, words: &[&str], password: Option<&str>) -> (bool, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_misan-assistant"));
    c.args(words).arg("--home").arg(home).stdin(Stdio::null()).env("OTHER", "is passed on").env_remove("WALNUT");
    let out = c.envs(password.map(|p| ("WALNUT", p))).output().unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// A conversation in this home, in which the user says this.
async fn talks(base: &Base, choices: &Choices, project: &Path, resume: Option<&str>, text: &str) -> String {
    let a = Assistant::open(base, choices.clone(), None, choices.model(None, None).unwrap(), Some(project), Reviews::default()).unwrap();
    let mut agent = session::start(a.conversation(resume).unwrap()).await.unwrap();
    agent.say(text, &mut |_| {}).await.unwrap();
    agent.address().session().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_own_server_can_be_named() {
    let (home, folder, own, model) = (home(), tempfile::tempdir().unwrap(), Own::new("assistant-own"), Ollama::new());
    let (home, dir) = (home.path(), folder.path().canonicalize().unwrap());
    let (address, other) = (own.of_user("ann", PASSWORD), own.of_user("bob", PASSWORD));
    let place = |a: &str| Address::read(a).unwrap().place(Some(PASSWORD)).unwrap();
    let mut said = String::new();
    let mut run = |home: &Path, words: &[&str]| {
        let (did, told) = program(home, words, Some(PASSWORD));
        said += &told;
        assert!(did, "{words:?}: {told}");
        told
    };
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::write(home.join("sessions/sessions.db"), OLD).unwrap();
    let named = ["--database", &*address, "--database-password-env", "WALNUT"];
    let name = &*misan_harness::settings::display(&dir);
    let told = run(home, &[&["clear", "far.example", name], &named[..]].concat());
    assert!(told.contains(name) && told.contains("2 sessions were taken over."), "{told}");
    // Said once, it holds.
    assert!(run(home, &["clear"]).contains(name));
    assert!(!home.join("sessions-database/data").exists(), "no server of its own is set up");

    // A conversation goes on, and the program finds it.
    std::env::set_var("WALNUT", PASSWORD);
    let wanted = Base::wanted(home, None, None).unwrap();
    assert!(std::env::var_os("WALNUT").is_none() && wanted.secret() == Some(("WALNUT", PASSWORD)));
    assert!(!format!("{wanted:?}").contains(PASSWORD));
    let c = Choices { api: Some(Kind::Ollama), url: Some(model.url.clone()), model: Some("m".into()), ..Choices::default() };
    c.save(home).unwrap();
    let start = || Base::begin(home, &wanted, &[], false, &|t| panic!("{t}")).unwrap();
    let base = start();
    model.replies([makes(&[("Bash", json!({"command": format!("echo {PASSWORD}")}))])]);
    let id = talks(&base, &c, &dir, None, "I bought a boat!").await;
    drop(base);
    let base = start();
    talks(&base, &c, &dir, Some(&id), "and a mast").await;
    let last = model.asked().pop().unwrap().to_string();
    assert!(last.contains("I bought a boat!") && last.contains("and a mast"), "{last}");
    drop(base);

    // Another database of the same server, an empty one, nothing was made in it. Then with the consent of the user.
    let to = ["--database", &*other, "--database-password-env", "WALNUT"];
    let (did, why) = program(home, &[&["clear"], &to[..]].concat(), Some(PASSWORD));
    assert!(!did && why.contains("--accept-database") && why.contains(&address) && !place(&other).is_set_up().unwrap(), "{why}");
    assert!(run(home, &["clear"]).contains(name), "the one before is still the right one");
    let told = run(home, &[&["--accept-database"], &to[..]].concat());
    assert!(told.contains("No folder is cleared"), "{told}");
    assert!(!run(home, &["clear"]).contains(name));
    // Emptied, it says what to do, and that alone is enough.
    testing::beside(&place(&other), "DROP SCHEMA misan CASCADE");
    let (did, why) = program(home, &["clear"], Some(PASSWORD));
    assert!(!did && why.contains("--accept-database") && !place(&other).is_set_up().unwrap(), "{why}");
    let told = run(home, &["--accept-database"]);
    assert!(told.contains("No folder is cleared"), "{told}");
    run(home, &["clear"]);
    // And back, which is an exchange too.
    assert!(!program(home, &[&["clear"], &named[..]].concat(), Some(PASSWORD)).0);
    // Another home does not get that of this one, nor what a program without ids saved.
    let third = misan_testkit::home();
    for taken in [&named, &to] {
        let (did, why) = program(third.path(), &[&["clear", "far.example", name], &taken[..]].concat(), Some(PASSWORD));
        assert!(!did && why.contains("--accept-database"), "{why}");
    }
    let (free, project) = (own.of_user("cat", PASSWORD), dir.join("p"));
    let store = misan_harness::store::Store::in_database(&dir.join("s"), place(&free)).unwrap();
    std::fs::create_dir(&project).unwrap();
    let mut other = misan_harness::session::Config::new(c.model(None, None).unwrap(), misan_harness::settings::Settings::new(&project).unwrap(), Arc::new(Nobody));
    other.store = Some(store);
    session::start(other).await.unwrap().say("a secret of misan", &mut |_| {}).await.unwrap();
    let (did, why) = program(third.path(), &["clear", "far.example", name, "--database", &free, "--database-password-env", "WALNUT"], Some(PASSWORD));
    assert!(!did && why.contains("--accept-database"), "{why}");

    // What is wrong is told without the password.
    let with = address.replace("ann@", &format!("ann:{PASSWORD}@"));
    for (wrong, says) in [(&*with, "has a password in it"), ("postgresql://ann@192.168.0.7/misan", "has to be on this computer")] {
        let (did, why) = program(home, &["clear", "--database", wrong], Some(PASSWORD));
        assert!(!did && why.contains(says), "{wrong}: {why}");
        said += &why;
    }
    let (did, why) = program(home, &["clear"], None);
    assert!(!did && why.contains("--database-password-env"), "{why}");
    let (did, why) = program(home, &["stats"], None);
    assert!(did, "what needs no database needs no password: {why}");
    // The agent itself named it in a call, which is hidden too.
    let tables = [&address, &to[1].to_string()].map(|a| testing::whole(&place(a))).concat();
    assert!(tables.contains("I bought a boat!") && tables.contains("[hidden: WALNUT]"));
    assert!(!format!("{tables}{said}").contains(PASSWORD));
    assert_eq!(holds(home, PASSWORD), Vec::<String>::new());
}

/// The program itself, whose tested agent runs `env`.
#[test]
fn no_command_gets_the_variable_with_the_password() {
    use misan_plugin_outcomes::proof::{Proof, Try};
    let (home, own, model) = (home(), Own::new("assistant-env"), Ollama::new());
    let home = home.path();
    let address = own.of_user("ann", PASSWORD);
    let (did, told) = program(home, &["clear", "far.example", home.to_str().unwrap(), "--database", &address, "--database-password-env", "WALNUT"], Some(PASSWORD));
    assert!(did, "{told}");
    let at = |n: &str| home.join("proofs").join(n);
    let file = |name: &str, text: &str| {
        std::fs::create_dir_all(at(name).parent().unwrap()).unwrap();
        std::fs::write(at(name), text).unwrap();
    };
    file("SKILL.md", "OLD");
    for task in ["one", "two", "three"] {
        file(&format!("tasks/{task}/task.md"), "Do it.");
        file(&format!("rules/{task}.md"), "R");
    }
    let (tasks, rules, files, aside) = (at("tasks"), at("rules"), [at("SKILL.md")], ["three".to_string()]);
    let t = Try { what: "w", expects: "e", with: "m", tasks: &tasks, rules: &rules, files: &files, aside: &aside, times: 1 };
    let proof = Proof::fix(&at("proof"), &t).unwrap();
    std::fs::write(at("SKILL.md"), "NEW").unwrap();
    proof.start().unwrap();
    model.replies([makes(&[("Bash", json!({"command": "env"}))])]);
    let words = ["try", at("proof").to_str().unwrap(), "--command", "env", "--model", "m", "--api", "ollama", "--url", &model.url].map(String::from);
    let (did, told) = program(home, &words.each_ref().map(String::as_str), Some(PASSWORD));
    let last = json!(model.asked()).to_string();
    assert!(did && last.contains("OTHER=is passed on"), "else this shows nothing: {told} {last}");
    assert!(!last.contains(PASSWORD), "{last}");
}

/// Criterion 2.7, and that the choice is remembered like the others.
#[test]
fn ollamas_own_interface_is_chosen_once_and_tested() {
    let (dir, model) = (tempfile::tempdir().unwrap(), Ollama::new());
    let home = dir.path();
    let (did, told) = program(home, &["check", "--model", "m", "--api", "ollama", "--url", &model.url, "--window", "9000"], None);
    for says in ["Context: 9000 tokens, asked for 9000, the model can have 40960", "it called one as asked", "writes 20 tokens", "50% of the model"] {
        assert!(did && told.contains(says), "{says}: {told}");
    }
    assert!(program(home, &["check"], None).0);
    assert_eq!(model.asked().len(), 2);
    model.check_settings(9_000);
    let c = Choices::read(home).unwrap();
    assert_eq!((c.api, c.model(None, None).unwrap().window()), (Some(Kind::Ollama), Some(9_000)));
    // Another service has another interface, and there is no such test with it.
    let (did, why) = program(home, &["check", "--url", "http://127.0.0.1:1/v1"], None);
    assert!(!did && why.contains("--api ollama"), "{why}");
    assert_eq!(Choices::read(home).unwrap().api, None);
    // The usual address, without its name.
    assert!(program(home, &["stats", "--claude"], None).0 && program(home, &["stats", "--api", "ollama"], None).0);
    assert_eq!(Choices::read(home).unwrap().url.as_deref(), Some("http://127.0.0.1:11434"));
    assert!(program(home, &["stats", "--api", "smoke"], None).1.contains("chat or ollama"));
}

#[test]
fn the_test_of_the_connection_is_held_to_local_models_only() {
    let (dir, model) = (tempfile::tempdir().unwrap(), Ollama::at(elsewhere()));
    let check = ["check", "--model", "m", "--api", "ollama", "--url", &model.url];
    let (did, why) = program(dir.path(), &[&check[..], &["--local-only", "on"]].concat(), None);
    assert!(!did && why.contains("only local models") && model.asked().is_empty(), "{why}");
    assert!(program(dir.path(), &["check", "--local-only", "off"], None).0 && model.asked().len() == 1);
    // One here that is passed on is refused in every conversation, so the test must not say that all is well.
    let here = Ollama::new();
    here.passes_on();
    let (did, why) = program(dir.path(), &["check", "--url", &here.url, "--api", "ollama"], None);
    assert!(!did && why.contains("does not run m itself") && here.asked().is_empty(), "{why}");
}

fn with_ollama(home: &Path, model: &Ollama) -> (Base, Choices) {
    let url = model.url.replace("127.0.0.1", "localhost") + "/v1";
    let c = Choices { api: Some(Kind::Ollama), url: Some(url), model: Some("m".into()), window: Some(9_000), quiet: Some((0, 0)), ..Choices::default() };
    (Base::at(home, testing::place(&home.join("sessions"))).unwrap(), c)
}

async fn new(a: &Assistant) -> Agent {
    session::start(a.conversation(None).unwrap()).await.unwrap()
}

/// Criterion 2.7. The others are agents that the assistant started in the background.
#[tokio::test(flavor = "multi_thread")]
async fn an_urgent_request_that_comes_third_is_served_second() {
    let (home, model) = (tempfile::tempdir().unwrap(), Ollama::new());
    let (base, c) = with_ollama(home.path(), &model);
    let a = Assistant::open(&base, c.clone(), None, c.model(None, None).unwrap(), None, Reviews::default()).unwrap();
    let helper = |n: u8| ("Agent", json!({"description": "a part", "prompt": format!("hidden work {n}"), "run_in_background": true}));
    model.replies([makes(&[helper(1), helper(2), helper(3), helper(4)])]);
    model.holds("hidden work ");
    let mut first = new(&a).await;
    let task = tokio::spawn(async move {
        first.say("start them", &mut |_| {}).await.unwrap();
        first
    });
    let texts = ["hidden work ", "the user waits"];
    until("one is served", || !model.order(&texts).is_empty()).await;
    // The turn that started them can still have to say something, and comes after the first of them then.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let before = if task.is_finished() { 1 } else { 2 };
    if before == 2 {
        model.lets_go();
    }
    let _first = task.await.unwrap();
    until("the next is served", || model.order(&texts).len() == before).await;
    let mut second = new(&a).await;
    let waits = tokio::spawn(async move { second.say("the user waits", &mut |_| {}).await.unwrap() });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(model.order(&texts).len(), before, "one at a time, by whatever name");
    model.lets_go();
    until("two more", || model.order(&texts).len() >= before + 2).await;
    assert_eq!(model.order(&texts)[before..before + 2], ["the user waits", "hidden work "]);
    model.holds_nothing();
    waits.await.unwrap();
    model.check_settings(9_000);
}

/// What goes over conversations gives way at once, although its request is being served.
#[tokio::test(flavor = "multi_thread")]
async fn work_by_itself_does_not_hold_up_a_user_who_writes() {
    let (home, model) = (tempfile::tempdir().unwrap(), Ollama::new());
    let (base, c) = with_ollama(home.path(), &model);
    let a = Assistant::open(&base, c.clone(), None, c.model(None, None).unwrap(), None, Reviews::default()).unwrap();
    let task = json!({"name": "masts", "goal": "Know masts.", "done_when": "There is a list.", "next": "Look.", "every_hours": 1});
    std::fs::write(home.path().join("heartbeat/tasks/masts.json"), task.to_string()).unwrap();
    model.holds("Know masts.");
    let upkeep = a.upkeep().unwrap().clone();
    let alone = tokio::spawn(async move { upkeep.run_due().await.stopped });
    until("the round has begun", || model.order(&["Know masts."]).len() == 1).await;
    let mut agent = new(&a).await;
    tokio::time::timeout(Duration::from_secs(20), agent.say("the user waits", &mut |_| {})).await.expect("it was held up").unwrap();
    assert!(alone.await.unwrap());
    model.holds_nothing();
}

/// Else its requests would stand in no line, and Ollama would load the model anew for another size.
#[tokio::test]
async fn a_judge_at_the_same_ollama_waits_in_the_same_line() {
    let (home, model) = (tempfile::tempdir().unwrap(), Ollama::new());
    let (base, c) = with_ollama(home.path(), &model);
    // By another name, without saying how it is asked or how much it is to hold.
    let file = json!({"first": {"model": "m", "url": format!("{}/v1", model.url)}});
    std::fs::write(home.path().join("reviewers.json"), file.to_string()).unwrap();
    let judges = Reviewers::beside(home.path(), &c, |_| Err("none".into())).unwrap().unwrap();
    let a = Assistant::open(&base, c.clone(), None, c.model(None, None).unwrap(), None, Reviews::default()).unwrap().with_reviewers(judges);
    model.replies([makes(&[("Bash", json!({"command": "touch here"}))]), json!({"role": "assistant", "content": "{\"verdict\": \"block\", \"reason\": \"no\"}"})]);
    new(&a).await.say("make the file", &mut |_| {}).await.unwrap();
    let asked = model.asked();
    assert!(asked.len() == 3 && asked[1]["messages"].to_string().contains("touch here") && asked[1]["messages"][0] != asked[0]["messages"][0], "{asked:?}");
    model.check_settings(9_000);
}
