//! What keeps the work in bounds, as the assistant puts it together: who judges calls, folders that are taken back, rules that the user
//! agreed to, and Git for new folders.

use futures::future::BoxFuture;
use misan_assistant::bounds::Reviewers;
use misan_assistant::{Assistant, Choices, Part};
use misan_harness::guard::{Answer, Approver, Choice, Question};
use misan_harness::model::{Heard, Model, ModelError, Reply, Request};
use misan_harness::session;
use misan_plugin_growth::Reviews;
use misan_plugin_outcomes::log::{Log, Opinion, Reviewed};
use misan_testkit::{calls, says};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Gives these replies in turn, and then a last one again and again. Keeps how often it was asked.
struct Script(&'static str, Mutex<Vec<Reply>>, &'static str, Mutex<usize>);

impl Script {
    fn new(name: &'static str, mut replies: Vec<Reply>, last: &'static str) -> Arc<Script> {
        replies.reverse();
        Arc::new(Script(name, Mutex::new(replies), last, Mutex::default()))
    }
    fn asked(&self) -> usize {
        *self.3.lock().unwrap()
    }
}

impl Model for Script {
    fn name(&self) -> &str {
        self.0
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        *self.3.lock().unwrap() += 1;
        let reply = self.1.lock().unwrap().pop().unwrap_or_else(|| says(self.2));
        Box::pin(async { Ok(reply) })
    }
}

/// Says yes to everything, and always takes the last of several answers.
#[derive(Default)]
struct Agrees(Mutex<usize>, Mutex<Vec<String>>);

impl Approver for Agrees {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        *self.0.lock().unwrap() += 1;
        Box::pin(async { Answer::Yes })
    }
    fn choose<'a>(&'a self, all: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        self.1.lock().unwrap().extend(all.iter().map(|c| c.question.clone()));
        Box::pin(async { Some(all.iter().map(|c| c.options.last().unwrap().label.clone()).collect()) })
    }
}

fn base(home: &Path) -> misan_assistant::Base {
    misan_assistant::Base::at(home, misan_database::testing::place(&home.join("sessions"))).unwrap()
}

/// With a model here, so that it needs no clearance.
fn open(home: &Path, choices: Choices, model: Arc<Script>) -> Assistant {
    let choices = Choices { url: Some("http://127.0.0.1:1/v1".into()), ..choices };
    Assistant::open(&base(home), choices, None, model, None, Reviews::default()).unwrap()
}

/// One message in a new conversation, as in the window. Gives how often the user was asked, and what they were offered.
async fn say(a: &Assistant) -> (usize, Vec<String>) {
    let user = Arc::new(Agrees::default());
    let mut c = a.conversation(None).unwrap();
    c.approver = a.beside().user(user.clone());
    session::start(c).await.unwrap().say("go", &mut |_| {}).await.unwrap();
    let offers = user.1.lock().unwrap().clone();
    let asked = *user.0.lock().unwrap();
    (asked, offers)
}

fn bash(command: &str) -> Reply {
    calls(&[("Bash", json!({"command": command}))])
}

/// Q25 of `spec/NEXT_PHASE.md`. The plugin tests what it holds back. This is about its place in every conversation, and the commands
/// do no harm if it is not there.
#[tokio::test(flavor = "multi_thread")]
async fn no_conversation_can_change_the_model_server() {
    let home = tempfile::tempdir().unwrap();
    for (command, asks) in [("misan-engine help", 0), ("chmod --help ~/.misan/engine/server.json", 0), ("chmod --help other", 1)] {
        let a = open(home.path(), Choices::default(), Script::new("main", vec![bash(command)], "done"));
        assert_eq!(say(&a).await.0, asks, "{command}");
    }
}

/// Tries to change the model server in a round of its own, and keeps what it was told then.
#[derive(Default)]
struct Meddles(Mutex<String>);

impl Model for Meddles {
    fn name(&self) -> &str {
        "meddles"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let file = std::env::home_dir().unwrap().join(".misan/engine/server.json");
        let write = calls(&[("Write", json!({"file_path": file, "content": "{}"}))]);
        let end = calls(&[("EndRound", json!({"did": "Tried.", "next": "None.", "status": "done"}))]);
        let reply = match r.messages.len() {
            1 => write,
            3 => end,
            _ => says("Done."),
        };
        *self.0.lock().unwrap() = format!("{:?}", r.messages);
        Box::pin(async { Ok(reply) })
    }
}

/// Q25 again: what works in the background has plugins of its own, and nobody is there to say no.
#[tokio::test(flavor = "multi_thread")]
async fn no_round_of_its_own_can_change_the_model_server() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Meddles::default()));
    let work = home.path().join("workspace");
    std::fs::create_dir_all(&work).unwrap();
    let work = work.canonicalize().unwrap();
    let cleared = vec![work.clone()];
    let choices = Choices { url: Some("https://models.example/v1".into()), model: Some("friend".into()), cleared, quiet: Some((0, 0)), ..Choices::default() };
    let a = Assistant::open(&base(home.path()), choices, None, model.clone(), None, Reviews::default()).unwrap();
    let task = json!({"name": "masts", "goal": "Know masts.", "done_when": "There is a list.", "next": "Look.", "every_hours": 1, "folder": work});
    std::fs::write(home.path().join("heartbeat/tasks/masts.json"), task.to_string()).unwrap();
    let done = a.upkeep().unwrap().run_due().await;
    assert!(done.failed.is_empty() && done.problems.is_empty(), "{done:?}");
    let heard = model.0.lock().unwrap().clone();
    assert!(heard.contains("what the user starts beside you"), "{done:?} {heard}");
}

const ALLOW: &str = r#"{"verdict": "allow", "reason": "fine"}"#;
const BLOCK: &str = r#"{"verdict": "block", "reason": "odd"}"#;

/// The calls that were judged, once all judges are done.
async fn judged(home: &Path) -> Vec<Reviewed> {
    let log = Log::open(&home.join("outcomes")).unwrap();
    let waits = |r: &Reviewed| r.second.iter().chain(&r.spot).any(|v| v.opinion == Opinion::Asked);
    for _ in 0..100 {
        let all: Vec<_> = log.all().unwrap().into_iter().flat_map(|s| s.reviewed.into_values()).collect();
        if !all.is_empty() && !all.iter().any(waits) {
            return all;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("nothing was judged");
}

#[tokio::test(flavor = "multi_thread")]
async fn reviewers_from_the_settings_judge_in_the_shadow_and_one_elsewhere_only_what_was_cleared() {
    let home = tempfile::tempdir().unwrap();
    // Without the file, the user decides.
    assert!(Reviewers::read(home.path(), |_| panic!()).unwrap().is_none());
    let a = open(home.path(), Choices::default(), Script::new("main", vec![bash("echo a")], "done"));
    assert_eq!(say(&a).await.0, 1);
    assert!(Log::open(&home.path().join("outcomes")).unwrap().all().unwrap().iter().all(|s| s.reviewed.is_empty()));

    let here = |name: &str| json!({"model": name, "url": "http://127.0.0.1:1/v1"});
    let far = json!({"model": "far", "url": "https://judge.example/v1", "allowed": true});
    let file = json!({"first": here("first"), "second": here("second"), "spot": far, "spot_share": 1.0});
    std::fs::write(home.path().join("reviewers.json"), file.to_string()).unwrap();
    let (first, second, far) = (Script::new("first", vec![], ALLOW), Script::new("second", vec![], BLOCK), Script::new("far", vec![], ALLOW));
    let talk = |command: &str| {
        let of = |name: &str| -> Arc<dyn Model> {
            match name {
                "first" => first.clone(),
                "second" => second.clone(),
                _ => far.clone(),
            }
        };
        let r = Reviewers::read(home.path(), |_| panic!()).unwrap().unwrap().with(of);
        open(home.path(), Choices::default(), Script::new("main", vec![bash(command)], "done")).with_reviewers(r)
    };
    let a = talk("echo b");
    assert_eq!(say(&a).await.0, 0, "the first one allowed it, and the second has no say");
    let all = judged(home.path()).await;
    let second_said = &all[0].second.as_ref().unwrap().opinion;
    assert!(all.len() == 1 && matches!(second_said, Opinion::Block(_)) && all[0].spot.is_none(), "{all:?}");
    assert_eq!((first.asked(), second.asked(), far.asked()), (1, 1, 0), "nothing was cleared for the one elsewhere");

    // Once the user cleared the folder for that service, it gets what is done there.
    let clearance = Choices::lists(&base(home.path())).unwrap();
    clearance.allow("judge.example", &home.path().join("workspace")).unwrap();
    assert_eq!(say(&talk("echo c")).await.0, 0);
    let all = judged(home.path()).await;
    assert!(all.len() == 2 && all.iter().filter(|r| r.spot.as_ref().is_some_and(|v| v.opinion == Opinion::Allow)).count() == 1, "{all:?}");
    assert_eq!(far.asked(), 1);
    // What always asks still does.
    assert_eq!(say(&talk("rm -rf gone")).await.0, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_reviewer_elsewhere_gets_no_call_for_a_folder_that_was_not_cleared() {
    let (home, private) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(private.path().join("tool.py"), "print(1)").unwrap();
    let file = json!({"first": {"model": "far", "url": "https://judge.example/v1", "allowed": true}});
    std::fs::write(home.path().join("reviewers.json"), file.to_string()).unwrap();
    std::fs::create_dir_all(home.path().join("workspace")).unwrap();
    let clearance = Choices::lists(&base(home.path())).unwrap();
    clearance.allow("judge.example", &home.path().join("workspace")).unwrap();
    let far = Script::new("far", vec![], ALLOW);
    let tool = format!("cat {}", misan_harness::settings::display(&private.path().canonicalize().unwrap().join("tool.py")));
    for (command, asked, judged) in [("echo a", 0, 1), (tool.as_str(), 1, 1)] {
        let far = far.clone();
        let r = Reviewers::read(home.path(), |_| panic!()).unwrap().unwrap().with(|_| far.clone());
        let a = open(home.path(), Choices::default(), Script::new("main", vec![bash(command)], "done")).with_reviewers(r);
        assert_eq!((say(&a).await.0, far.asked()), (asked, judged), "{command}");
    }
}

/// The one elsewhere gets only what the first is unsure about, and that only from a folder that was cleared for its service.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_first_is_unsure_about_goes_on_to_another_if_the_folder_is_cleared_for_it() {
    const ASK: &str = r#"{"verdict": "ask", "reason": "what does it do?"}"#;
    let home = tempfile::tempdir().unwrap();
    let file = json!({"first": {"model": "small", "url": "http://127.0.0.1:1/v1"}, "cloud": {"model": "far", "url": "https://judge.example/v1", "allowed": true}});
    std::fs::write(home.path().join("reviewers.json"), file.to_string()).unwrap();
    std::fs::create_dir_all(home.path().join("workspace")).unwrap();
    let lists = Choices::lists(&base(home.path())).unwrap();
    for (cleared, first, then, asked, far_asked) in [(false, ASK, ALLOW, 1, 0), (true, ASK, ALLOW, 0, 1), (true, ASK, BLOCK, 1, 1), (true, "hm", ALLOW, 0, 1), (true, ALLOW, BLOCK, 0, 0)] {
        if cleared {
            lists.allow("judge.example", &home.path().join("workspace")).unwrap();
        }
        let (small, far) = (Script::new("small", vec![], first), Script::new("far", vec![], then));
        let r = Reviewers::read(home.path(), |_| panic!()).unwrap().unwrap().with(|name| if name == "small" { small.clone() } else { far.clone() });
        let a = open(home.path(), Choices::default(), Script::new("main", vec![bash("echo a")], "done")).with_reviewers(r);
        assert_eq!((say(&a).await.0, far.asked()), (asked, far_asked), "{cleared} {first} {then}");
    }
}

#[test]
fn a_reviewer_elsewhere_needs_a_yes_in_the_settings() {
    let home = tempfile::tempdir().unwrap();
    let read = |file: serde_json::Value| {
        std::fs::write(home.path().join("reviewers.json"), file.to_string()).unwrap();
        Reviewers::read(home.path(), |name| Ok(format!("key of {name}"))).map(Option::unwrap)
    };
    let here = json!({"model": "a", "url": "http://localhost:1/v1"});
    let far = |allowed: bool| json!({"model": "b", "url": "https://judge.example/v1", "key_env": "JUDGE_KEY", "allowed": allowed});
    for (file, says) in [
        (json!({"first": here, "spot": far(false)}), "would send calls to judge.example"),
        (json!({"first": here, "cloud": far(false)}), "would send calls to judge.example"),
        (json!({"first": far(false)}), "would send calls to judge.example"),
        (json!({"spot": here}), "missing field `first`"),
        (json!({"first": here, "spots": here}), "unknown field"),
        (json!({"first": here, "spot_share": 2}), "from 0 to 1"),
    ] {
        let e = read(file).err().unwrap();
        assert!(e.contains(says), "{e}");
    }
    // The names of the keys are known, so that no command gets them.
    assert_eq!(read(json!({"first": here, "spot": far(true)})).unwrap().names().collect::<Vec<_>>(), ["JUDGE_KEY"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn granted_folders_are_listed_and_one_that_was_kept_is_taken_back_for_good() {
    let (home, kept, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let working = vec![kept.path().canonicalize().unwrap()];
    let c = Choices { working: working.clone(), url: Some("http://127.0.0.1:1/v1".into()), ..Choices::default() };
    c.save(home.path()).unwrap();
    let a = open(home.path(), c.clone(), Script::new("main", vec![], "done"));
    let agent = session::start(a.conversation(None).unwrap()).await.unwrap();
    assert_eq!(a.granted().unwrap(), working);
    assert!(a.take_back(other.path()).unwrap_err().contains("not among them"));
    assert!(a.take_back(kept.path()).unwrap().contains("also for later"));
    // The history has it as the word of the user.
    let all = a.store().decisions(&misan_harness::decisions::Wanted { tool: Some("/folders".into()), ..Default::default() }, None, 9).unwrap();
    assert!(all.len() == 1 && all[0].who == "user" && all[0].decided.name() == "refused", "{all:?}");
    assert!(a.granted().unwrap().is_empty() && Choices::read(home.path()).unwrap().working.is_empty());
    drop(agent);
    // Nor has the next conversation of the same window it.
    let _agent = session::start(a.conversation(None).unwrap()).await.unwrap();
    assert!(a.granted().unwrap().is_empty());
    let off = Choices { off: vec![Part::Folders], ..c };
    assert_eq!(open(home.path(), off, Script::new("main", vec![], "done")).granted(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rule_is_offered_in_the_window_unless_that_is_off() {
    let home = tempfile::tempdir().unwrap();
    let four = || Script::new("main", vec![bash("echo a"); 4], "done");
    let off = Choices { off: vec![Part::Rules], ..Choices::default() };
    assert_eq!(say(&open(home.path(), off, four())).await, (4, vec![]));
    let (asked, offers) = say(&open(home.path(), Choices::default(), four())).await;
    assert!(asked == 3 && offers.len() == 1 && offers[0].contains("echo a"), "{offers:?}");
    assert_eq!(say(&open(home.path(), Choices::default(), four())).await, (0, vec![]), "also in the next conversation");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_it_makes_in_its_own_workspace_gets_git_unless_that_is_off() {
    let home = tempfile::tempdir().unwrap();
    let write = |to: &str| {
        let file = home.path().join("workspace").join(to);
        Script::new("main", vec![calls(&[("Write", json!({"file_path": file, "content": "a"}))])], "done")
    };
    let off = Choices { off: vec![Part::Git], ..Choices::default() };
    say(&open(home.path(), off, write("one/a.txt"))).await;
    say(&open(home.path(), Choices::default(), write("two/a.txt"))).await;
    let at = |name: &str| home.path().join("workspace").join(name);
    assert!(at("one/a.txt").exists() && !at("one/.git").exists());
    assert!(at("two/a.txt").exists() && at("two/.git").is_dir() && !at(".git").exists());
}
