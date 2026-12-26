//! The parts together: a conversation, what is learned from it later, and the next conversation.

use futures::future::BoxFuture;
use misan_assistant::{Assistant, Choices, Part};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, Usage};
use misan_harness::session;
use misan_plugin_growth::Reviews;
use misan_testkit::{calls, says};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Answers a review with an observation, and everything else with a greeting.
#[derive(Default)]
struct Friend(Mutex<Vec<(String, Vec<Message>)>>);

impl Model for Friend {
    fn name(&self) -> &str {
        "friend"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.0.lock().unwrap().push((r.system.into(), r.messages.to_vec()));
        let is_review = matches!(r.messages, [.., Message::Note(t)] if t.contains("Go over the conversation"));
        let input = json!({"what": "together", "text": "We talked about boats.", "reason": "It was fun."});
        let mut reply = if is_review { calls(&[("SelfChange", input)]) } else { says("Ahoy!") };
        reply.usage = Usage { input: 500, cached: 0, output: 20 };
        Box::pin(async { Ok(reply) })
    }
}

/// On another computer, so that this doesn't depend on the graphics card.
fn choices(home: &Path) -> Choices {
    let own = home.join("workspace");
    std::fs::create_dir_all(&own).unwrap();
    Choices { url: Some("https://models.example/v1".into()), model: Some("friend".into()), cleared: vec![own.canonicalize().unwrap()], ..Choices::default() }
}

fn open(home: &Path, choices: Choices, model: &Arc<Friend>) -> Assistant {
    Assistant::open(home, choices, None, model.clone(), None, Reviews { rest: Duration::ZERO, ..Reviews::default() }).unwrap()
}

async fn say(a: &Assistant, resume: Option<&str>, text: &str) {
    let mut agent = session::start(a.conversation(resume).unwrap()).await.unwrap();
    agent.say(text, &mut |_| {}).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_is_gone_over_once_and_the_next_one_knows_of_it() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let a = open(home.path(), choices(home.path()), &model);
    say(&a, None, "I bought a boat!").await;
    let looked = a.upkeep().unwrap().run_due().await;
    assert!(looked.done.len() == 1 && looked.failed.is_empty() && looked.problems.is_empty(), "{looked:?}");
    assert!(a.upkeep().unwrap().run_due().await.done.is_empty(), "there is nothing new");
    say(&a, None, "Hi again").await;
    let sent = std::mem::take(&mut *model.0.lock().unwrap());
    let (system, messages) = sent.last().unwrap();
    let all = format!("{system}{messages:?}");
    assert!(all.contains("We talked about boats.") && system.contains("no character yet"), "{all}");
    // Both conversations are there, and nothing of the review.
    let list = a.store().list(&Default::default()).unwrap();
    assert_eq!(list.len(), 2);
    // Everything that it keeps lies in its home, each part in its place.
    for name in ["sessions", "record", "outcomes", "upkeep", "agents", "workspace"] {
        assert!(home.path().join(name).is_dir(), "{name}");
    }
    say(&a, Some(&list[1].id), "About the boat").await;
    assert_eq!(a.store().list(&Default::default()).unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_elsewhere_goes_over_nothing_that_was_not_cleared_and_all_can_be_off() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let a = open(home.path(), Choices { cleared: vec![], ..choices(home.path()) }, &model);
    assert!(a.conversation(None).is_err() && !a.learns(None) && a.upkeep().unwrap().run_due().await.done.is_empty());

    model.0.lock().unwrap().clear();
    let off = Choices { off: Part::ALL.iter().map(|(_, p)| *p).collect(), ..choices(home.path()) };
    let a = open(home.path(), off, &model);
    say(&a, None, "Hi").await;
    let system = model.0.lock().unwrap()[0].0.clone();
    assert!(a.upkeep().is_none() && !system.contains("How to talk") && !system.contains("no character"), "{system}");
}

#[tokio::test(flavor = "multi_thread")]
async fn it_tells_by_the_folder_of_a_conversation_whether_it_learns_from_it() {
    let (home, notes, model) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    // One of the folders is gone, which keeps nobody from talking.
    let gone = home.path().join("gone");
    let c = Choices { cleared: vec![notes.path().into(), gone], ..choices(home.path()) };
    let how = || Reviews { rest: Duration::ZERO, ..Reviews::default() };
    let there = Assistant::open(home.path(), c.clone(), None, model.clone(), Some(notes.path()), how()).unwrap();
    say(&there, None, "I bought a boat!").await;
    let id = there.store().list(&Default::default()).unwrap()[0].id.clone();
    let here = open(home.path(), c, &model);
    assert!(there.learns(None) && !here.learns(None) && here.learns(Some(&id)));
}

#[test]
fn what_was_chosen_is_there_again() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().join("new");
    assert_eq!(Choices::read(&home).unwrap(), Choices::default());
    let c = Choices { off: vec![Part::Skills], passed: true, window: Some(9), ..choices(&home) };
    c.save(&home).unwrap();
    assert_eq!(Choices::read(&home).unwrap(), c);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_hears_how_a_turn_ended() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let a = open(home.path(), choices(home.path()), &model);
    let mut c = a.conversation(None).unwrap();
    let beside = a.beside();
    c.approver = beside.user(c.approver);
    let mut agent = session::start(c).await.unwrap();
    // A model that is chosen later counts too.
    agent.set_model(beside.model(model.clone()));
    let how = agent.say("Fix the boat", &mut |_| {}).await.unwrap();
    beside.ended(&how);
    beside.ended(&misan_harness::agent::Ended::StepLimit);
    drop((agent, beside));
    // Another conversation has a log of its own.
    drop(a.conversation(None).unwrap());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let log = misan_plugin_outcomes::log::Log::open(&home.path().join("outcomes")).unwrap();
    let all = format!("{:?}", log.all().unwrap());
    assert!(all.contains("StepLimit") && all.contains("500"), "{all}");
}

/// Says what it was told, and tries to read the rules.
struct Tested(std::path::PathBuf, Mutex<Vec<String>>);

impl Model for Tested {
    fn name(&self) -> &str {
        "tested"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.1.lock().unwrap().push(format!("{} {:?}", r.system, r.messages));
        let write = json!({"file_path": "out.txt", "content": "done"});
        let reply = if r.messages.len() == 1 { calls(&[("Read", json!({"file_path": self.0})), ("Write", write)]) } else { says("I did it") };
        Box::pin(async { Ok(reply) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proof_can_be_run_with_the_text_of_each_version_and_without_the_rules() {
    use misan_plugin_outcomes::proof::{Proof, Try};
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| dir.path().join(n);
    let file = |n: &str, text: &str| {
        std::fs::create_dir_all(at(n).parent().unwrap()).unwrap();
        std::fs::write(at(n), text).unwrap();
    };
    for t in ["one", "two", "three"] {
        file(&format!("tasks/{t}/task.md"), &format!("Do {t}."));
        file(&format!("rules/{t}.md"), "GRADE BY THIS");
    }
    file("SKILL.md", "OLD WAY");
    let (tasks, rules, files, aside) = (at("tasks"), at("rules"), [at("SKILL.md")], ["three".to_string()]);
    let t = Try { what: "w", expects: "e", with: "m", tasks: &tasks, rules: &rules, files: &files, aside: &aside, times: 2 };
    let proof = Proof::fix(&at("proofs/p"), &t).unwrap();
    file("SKILL.md", "NEW WAY");
    proof.start().unwrap();
    let model = Arc::new(Tested(at("rules/one.md"), Mutex::default()));
    let mut runs = 0;
    while let Some(t) = misan_assistant::trial::next(&at("proofs/p"), model.clone(), None, vec![]).await.unwrap() {
        assert!(t.said == "I did it" && t.work.join("out.txt").is_file() && t.rules.is_some(), "{t:?}");
        proof.grade(&t.run, 5).unwrap();
        runs += 1;
    }
    let sent = model.1.lock().unwrap();
    let with = |word: &str| sent.iter().filter(|s| s.contains(word)).count();
    // Two requests for each run, and half of the runs with each version.
    assert!(runs == 12 && with("OLD WAY") == 12 && with("NEW WAY") == 12 && with("GRADE BY THIS") == 0, "{runs} {sent:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_sees_no_folder_that_was_not_cleared_and_not_what_was_learned_there() {
    let (home, project, model) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let how = || Reviews { rest: Duration::ZERO, ..Reviews::default() };
    let at = |c: &Choices, p: Option<&Path>| Assistant::open(home.path(), c.clone(), None, model.clone(), p, how()).unwrap();
    // Here, a conversation in a private folder that is gone over.
    let local = Choices { url: Some("http://127.0.0.1:1/v1".into()), cleared: vec![], ..choices(home.path()) };
    let a = at(&local, Some(project.path()));
    assert_eq!(a.missing(None).unwrap(), (None, vec![]));
    say(&a, None, "PRIVATE").await;
    // Elsewhere.
    let far = choices(home.path());
    let private = project.path().canonicalize().unwrap();
    let a = at(&far, Some(project.path()));
    assert_eq!(a.missing(None).unwrap().0, Some(private.clone()));
    let Err(e) = a.conversation(None) else { panic!("it began") };
    assert!(e.contains("models.example may not see"), "{e}");
    // In its own folder, which is cleared, it is what it learned.
    let a = at(&far, None);
    assert_eq!(a.missing(None).unwrap(), (None, vec![private.clone()]));
    assert!(a.conversation(None).is_err() && !a.learns(None));
    let a = a.apart();
    // The agent may have written there what it learned elsewhere.
    std::fs::write(home.path().join("agents/assistant/SOUL.md"), "PRIVATE").unwrap();
    model.0.lock().unwrap().clear();
    say(&a, None, "Hi").await;
    {
        let sent = model.0.lock().unwrap();
        assert!(!sent[0].0.contains("How to talk") && !format!("{sent:?}").contains("PRIVATE"));
    }
    a.clear(&[private.clone()]).unwrap();
    let a = at(&far, None);
    assert!(a.missing(None).unwrap().1.is_empty() && a.conversation(None).is_ok() && a.learns(None));
    // It is there again at the next start, and for no other service.
    let c = Choices { cleared: vec![], ..far };
    std::fs::write(home.path().join("choices.json"), serde_json::to_vec(&c).unwrap()).unwrap();
    assert!(Choices::read(home.path()).unwrap().cleared.contains(&private));
    let other = Choices { url: Some("https://other.example/v1".into()), ..c };
    assert!(other.cleared_before(home.path()).unwrap().is_empty());
}

/// The program itself, with options that need no model.
#[test]
fn a_folder_that_was_taken_back_from_a_service_stays_so_at_the_next_start() {
    let (home, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (at, dir) = (home.path().join("home"), folder.path().to_str().unwrap());
    let run = |words: &[&str]| {
        let done = std::process::Command::new(env!("CARGO_BIN_EXE_misan-assistant")).args(words).arg("--home").arg(&at).output().unwrap();
        assert!(done.status.success(), "{words:?}: {}", String::from_utf8_lossy(&done.stderr));
        String::from_utf8_lossy(&done.stdout).into_owned()
    };
    run(&["report", "--model", "m", "--url", "https://far.example/v1", "--clear", dir]);
    assert!(run(&["clear"]).contains("far.example may see"));
    run(&["clear", "other.example", dir]);
    assert!(!run(&["unclear", "far.example", dir]).contains("far.example"));
    run(&["report"]);
    let left = run(&["clear"]);
    assert!(!left.contains("far.example") && left.contains("other.example"), "{left}");
}

/// Says what it was told to call.
struct Calls(Mutex<Vec<Reply>>, Mutex<Vec<String>>);

impl Model for Calls {
    fn name(&self) -> &str {
        "calls"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.1.lock().unwrap().push(format!("{:?}", r.messages.last()));
        let reply = self.0.lock().unwrap().pop().unwrap_or_else(|| says("ok"));
        Box::pin(async { Ok(reply) })
    }
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn scripts_run_in_a_fence_and_what_they_did_can_be_taken_back() {
    let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(project.path().join("a.txt"), "a").unwrap();
    std::fs::write(project.path().join(".env"), "KEY=1").unwrap();
    let script = calls(&[("Script", json!({"language": "powershell", "folder": ".", "script": "Set-Content a.txt b\nSet-Content b.txt b"}))]);
    let draft = calls(&[("Script", json!({"language": "powershell", "script": "Set-Content b.txt b; 'drafted'"}))]);
    let env = calls(&[("Read", json!({"file_path": project.path().join(".env")}))]);
    let model = Arc::new(Calls(Mutex::new(vec![env, draft, script]), Mutex::default()));
    let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), off: vec![Part::Reviews], ..Choices::default() };
    let a = Assistant::open(home.path(), c, None, model.clone(), Some(project.path()), Reviews::default()).unwrap();
    assert_eq!(a.no_fence(), None);
    let mut agent = session::start(a.conversation(None).unwrap()).await.unwrap();
    agent.say("go", &mut |_| {}).await.unwrap();
    let heard = model.1.lock().unwrap().clone();
    assert!(heard[1].contains("Step ") && heard[2].contains("drafted") && heard[3].contains("settings refuse"), "{heard:?}");
    assert_eq!(std::fs::read_to_string(project.path().join("a.txt")).unwrap().trim(), "b");
    let undo = misan_plugin_undo::Undo::new(&home.path().join("undo")).unwrap();
    let step = undo.store().steps().unwrap().remove(0);
    assert_eq!(undo.store().back(step.id, None, false).unwrap().done.len(), 2);
    assert_eq!(std::fs::read_to_string(project.path().join("a.txt")).unwrap(), "a");
}

/// Agrees to the second question alone.
#[derive(Default)]
struct Second(Mutex<Vec<String>>);

impl Approver for Second {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        let mut asked = self.0.lock().unwrap();
        asked.push(q.to_string());
        let answer = if asked.len() == 2 { Answer::Yes } else { Answer::No };
        Box::pin(async { answer })
    }
}

/// G8. The fence can't start, since its folder can't be made. What it says then is the same for every reason.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_fence_commands_ask_as_before_and_the_user_is_told_why() {
    let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(home.path().join("fence"), "in the way").unwrap();
    let run = |name: &str| calls(&[("Bash", json!({"command": format!("echo x > {name}")}))]);
    // The last call comes first.
    let script = calls(&[("Script", json!({"language": "powershell", "folder": ".", "script": "Set-Content script.txt x"}))]);
    let model = Arc::new(Calls(Mutex::new(vec![script, run("yes.txt"), run("no.txt")]), Mutex::default()));
    let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), off: vec![Part::Reviews], ..Choices::default() };
    let a = Assistant::open(home.path(), c, None, model.clone(), Some(project.path()), Reviews::default()).unwrap();
    let why = a.no_fence().unwrap();
    assert!(!why.is_empty() && !why.contains("switched off"), "{why}");
    let user = Arc::new(Second::default());
    let mut c = a.conversation(None).unwrap();
    c.approver = user.clone();
    let mut agent = session::start(c).await.unwrap();
    agent.say("go", &mut |_| {}).await.unwrap();
    let asked = user.0.lock().unwrap().clone();
    assert!(asked.len() == 2 && asked[0].contains("no.txt") && asked[1].contains("yes.txt"), "{asked:?}");
    assert!(!project.path().join("no.txt").exists() && project.path().join("yes.txt").exists());
    // The tool that promises a fence is not there.
    let last = model.1.lock().unwrap().last().unwrap().clone();
    assert!(last.contains("There is no tool") && !project.path().join("script.txt").exists(), "{last}");
    drop(agent);

    // The program says so before the window opens, which it can't do here without a terminal.
    let program = std::process::Command::new(env!("CARGO_BIN_EXE_misan-assistant"))
        .args(["--model", "m", "--url", "http://127.0.0.1:1/v1", "--off", "reviews", "--home"])
        .arg(home.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&program.stdout);
    assert!(!program.status.success() && said.contains("Scripts can't run in a fence here, so commands ask as they always do: "), "{said}");
    assert!(said.contains(&why), "{said}");
}

/// The model here sends each message on to the one elsewhere. That one keeps what it was sent.
#[derive(Default)]
struct SendsOn(Mutex<Vec<String>>);

impl Model for SendsOn {
    fn name(&self) -> &str {
        "here"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let reply = match r.messages.last() {
            Some(Message::User(t)) => calls(&[("Agent", json!({"description": "a task", "prompt": format!("Do this: {t}"), "subagent_type": "cloud"}))]),
            m => {
                self.0.lock().unwrap().push(format!("{m:?}"));
                says("Passed on.")
            }
        };
        Box::pin(async { Ok(reply) })
    }
}

#[derive(Default)]
struct Far(Mutex<Vec<String>>);

impl Model for Far {
    fn name(&self) -> &str {
        "far"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.0.lock().unwrap().push(format!("{}{:?}", r.system, r.messages));
        let mut reply = says("Done far away.");
        reply.usage = Usage { input: 1_000, cached: 0, output: 10 };
        Box::pin(async { Ok(reply) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_goes_to_the_model_elsewhere_only_from_cleared_folders_and_its_cost_is_shown() {
    let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let set = json!({"model": "f", "url": "https://far.example/v1", "key_env": "FAR_KEY", "window": 100000, "dollars": {"input": 3, "output": 15}, "dollars_a_month": 1});
    let file = home.path().join("cloud.json");
    std::fs::write(&file, set.to_string()).unwrap();
    let (here, far) = (Arc::new(SendsOn::default()), Arc::new(Far::default()));
    let local = || {
        let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), off: vec![Part::Reviews], ..Choices::default() };
        Assistant::open(home.path(), c, None, here.clone(), Some(project.path()), Reviews::default()).unwrap()
    };
    let open = || {
        let cloud = misan_assistant::cloud::Cloud::read(home.path(), |_| Ok("a-key".into())).unwrap().unwrap();
        assert_eq!(cloud.key_env(), Some("FAR_KEY"));
        local().with_cloud(cloud.with(far.clone()))
    };
    let a = open();
    // The conversation itself stays here, so it needs nothing cleared.
    assert_eq!(a.missing(None).unwrap(), (None, vec![]));
    let (service, folders) = a.cloud_waits(None).unwrap().unwrap();
    assert!(service == "far.example" && folders.contains(&project.path().canonicalize().unwrap()), "{folders:?}");
    say(&a, None, "PRIVATE").await;
    assert!(far.0.lock().unwrap().is_empty());
    let told = here.0.lock().unwrap().pop().unwrap();
    assert!(told.contains("Nothing was sent") && told.contains("not cleared that for far.example"), "{told}");
    // The user clears what it asks for.
    let clearance = misan_plugin_clearance::Clearance::open(&home.path().join("clearance"), &[]).unwrap();
    folders.iter().for_each(|f| clearance.allow("far.example", f).unwrap());
    let a = open();
    assert_eq!(a.cloud_waits(None).unwrap(), None);
    say(&a, None, "Hello").await;
    assert!(here.0.lock().unwrap().pop().unwrap().contains("Done far away."));
    let sent = far.0.lock().unwrap().clone();
    assert!(sent.len() == 1 && sent[0].contains("Do this: Hello") && !sent[0].contains("PRIVATE"), "{sent:?}");
    // $3 and $15 for a million: 1,000 tokens and 10.
    let costs = misan_assistant::cloud::costs(home.path(), 0).unwrap();
    assert!(costs.contains("cloud (far.example): $0.01 for 1 requests"), "{costs}");
    // Without the file, nothing is left of it, and a conversation starts as before.
    std::fs::remove_file(&file).unwrap();
    say(&local(), None, "Hello").await;
    assert!(!home.path().join("agents/cloud").exists() && far.0.lock().unwrap().len() == 1);
    assert!(here.0.lock().unwrap().pop().unwrap().contains("no subagent_type"));
}

#[test]
fn an_agent_of_the_user_with_that_name_stays_as_it_is() {
    let home = tempfile::tempdir().unwrap();
    let theirs = home.path().join("agents/cloud/IDENTITY.md");
    std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
    std::fs::write(&theirs, "Watches the weather").unwrap();
    let local = || Assistant::open(home.path(), Choices { url: Some("http://127.0.0.1:1/v1".into()), ..Choices::default() }, None, Arc::new(Far::default()), None, Reviews::default()).unwrap();
    assert!(local().conversation(None).is_ok());
    std::fs::write(home.path().join("cloud.json"), r#"{"model": "f", "url": "https://far.example", "window": 9000, "dollars": {"input": 1, "output": 1}}"#).unwrap();
    let cloud = misan_assistant::cloud::Cloud::read(home.path(), |_| unreachable!()).unwrap().unwrap();
    assert!(local().with_cloud(cloud).conversation(None).err().unwrap().contains("already"));
    assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "Watches the weather");
}

#[test]
fn a_model_elsewhere_has_a_price_and_is_not_on_this_computer() {
    let home = tempfile::tempdir().unwrap();
    let read = || misan_assistant::cloud::Cloud::read(home.path(), |_| Err("no key".into())).map(|c| c.is_some());
    assert_eq!(read(), Ok(false));
    let one = |url: &str, more: &str| {
        std::fs::write(home.path().join("cloud.json"), format!(r#"{{"model": "a", "url": "{url}", "window": 9000{more}}}"#)).unwrap();
        read()
    };
    let far = "https://a.example";
    assert!(one(far, "").unwrap_err().contains("dollars"));
    assert!(one(far, r#", "dollars": {"input": -1, "output": 1}"#).unwrap_err().contains("no sense"));
    assert!(one(far, r#", "price": 1"#).unwrap_err().contains("unknown field"));
    assert!(one("http://localhost:1/v1", r#", "dollars": {"input": 1, "output": 1}"#).unwrap_err().contains("on this computer"));
    assert_eq!(one(far, r#", "dollars": {"input": 1, "output": 1}, "key_env": "A""#), Err("no key".into()));
    assert_eq!(one(far, r#", "dollars": {"input": 1, "output": 1}"#), Ok(true));
}

#[test]
fn whatever_state_the_agent_for_the_model_elsewhere_is_in_a_conversation_starts() {
    let home = tempfile::tempdir().unwrap();
    let (file, folder) = (home.path().join("cloud.json"), home.path().join("agents/cloud"));
    let (settings, about) = (folder.join("agent.toml"), folder.join("IDENTITY.md"));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    // `with` says whether the user has set the model.
    let starts = |with: bool, service: &str| {
        let set = format!(r#"{{"model": "f", "url": "https://{service}", "window": 9000, "dollars": {{"input": 1, "output": 1}}}}"#);
        if with { std::fs::write(&file, set).unwrap() } else { std::fs::remove_file(&file).unwrap() }
        let a = Assistant::open(home.path(), Choices { url: Some("http://127.0.0.1:1/v1".into()), ..Choices::default() }, None, Arc::new(Far::default()), None, Reviews::default()).unwrap();
        let a = match misan_assistant::cloud::Cloud::read(home.path(), |_| unreachable!()).unwrap() {
            Some(c) => a.with_cloud(c),
            None => a,
        };
        runtime.block_on(async { session::start(a.conversation(None).unwrap()).await.unwrap() });
    };
    let text = || std::fs::read_to_string(&about).unwrap();
    starts(true, "one.example");
    assert!(text().contains("at one.example") && text().contains("Do the task"));
    // What the user added stays, also with another service.
    std::fs::write(&about, format!("{}Write in German.\n", text())).unwrap();
    std::fs::write(&settings, format!("{}max_steps = 5\r\n", std::fs::read_to_string(&settings).unwrap())).unwrap();
    starts(true, "two.example");
    assert!(text().contains("at two.example") && !text().contains("one.example") && text().contains("Write in German."), "{}", text());
    assert!(std::fs::read_to_string(&settings).unwrap().contains("max_steps = 5"));
    // Without the model, nothing of it is left, also if it was changed or only half there.
    starts(false, "");
    assert!(!folder.exists());
    for gone in [&settings, &about] {
        starts(true, "one.example");
        std::fs::remove_file(gone).unwrap();
        starts(true, "one.example");
        assert!(settings.is_file() && about.is_file());
        std::fs::remove_file(gone).unwrap();
        starts(false, "");
        assert!(!folder.exists());
    }
    std::fs::create_dir_all(folder.join("skills")).unwrap();
    starts(true, "one.example");
    starts(false, "");
    assert!(folder.join("skills").is_dir());
}
