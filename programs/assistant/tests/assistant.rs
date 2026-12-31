//! The parts together: a conversation, what is learned from it later, and the next conversation.

mod common;

use common::serves;
use futures::future::BoxFuture;
use misan_assistant::{Assistant, Base, Choices, Part};
use misan_harness::guard::{Answer, Approver, Choice, Question};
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
        reply.usage = Usage { input: 500, cached: Some(0), output: 20 };
        Box::pin(async { Ok(reply) })
    }
}

/// On another computer, so that this doesn't depend on the graphics card.
fn choices(home: &Path) -> Choices {
    let own = home.join("workspace");
    std::fs::create_dir_all(&own).unwrap();
    Choices { url: Some("https://models.example/v1".into()), model: Some("friend".into()), cleared: vec![own.canonicalize().unwrap()], ..Choices::default() }
}

/// The database of this home, on the server of the tests. Whoever asks again gets the same, as another program would.
fn base(home: &Path) -> Base {
    Base::at(home, misan_database::testing::place(&home.join("sessions"))).unwrap()
}

fn open(home: &Path, choices: Choices, model: &Arc<Friend>) -> Assistant {
    Assistant::open(&base(home), choices, None, model.clone(), None, Reviews { rest: Duration::ZERO, ..Reviews::default() }).unwrap()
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
    let there = Assistant::open(&base(home.path()), c.clone(), None, model.clone(), Some(notes.path()), how()).unwrap();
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
    while let Some(t) = misan_assistant::trial::next(&at("proofs/p"), model.clone(), None, vec![], None).await.unwrap() {
        assert!(t.said == "I did it" && t.work.join("out.txt").is_file() && t.rules.is_some(), "{t:?}");
        proof.grade(&t.run, 5).unwrap();
        runs += 1;
    }
    let sent = model.1.lock().unwrap();
    let with = |word: &str| sent.iter().filter(|s| s.contains(word)).count();
    // Two requests for each run, and half of the runs with each version.
    assert!(runs == 12 && with("OLD WAY") == 12 && with("NEW WAY") == 12 && with("GRADE BY THIS") == 0, "{runs} {sent:?}");
}

/// A command that shows a file in a way that the Read tool does not.
fn lowers(file: &Path) -> String {
    format!("cat '{}' | tr Q q", file.display().to_string().replace('\\', "/"))
}

/// Reads a file, then runs a command that reads it, and says what it got.
struct Curious(std::path::PathBuf, Mutex<Vec<String>>);

impl Model for Curious {
    fn name(&self) -> &str {
        "curious"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.1.lock().unwrap().push(format!("{} {:?}", r.system, r.messages));
        let command = lowers(&self.0);
        let reply = match r.messages.len() {
            1 => calls(&[("Read", json!({"file_path": self.0})), ("Bash", json!({"command": command, "description": "d"}))]),
            _ => says("I did it"),
        };
        Box::pin(async { Ok(reply) })
    }
}

/// G13. What a proof is about, and what the tested agent reads, goes to a service only from folders that are cleared for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_gets_nothing_in_a_proof_from_folders_that_are_not_cleared() {
    use misan_plugin_clearance::Clearance;
    use misan_plugin_outcomes::proof::{Proof, Try};
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| dir.path().join(n);
    let file = |n: &str, text: &str| {
        std::fs::create_dir_all(at(n).parent().unwrap()).unwrap();
        std::fs::write(at(n), text).unwrap();
    };
    for t in ["one", "two", "three"] {
        file(&format!("tasks/{t}/task.md"), "Do it.");
        file(&format!("rules/{t}.md"), "x");
    }
    file("skill/SKILL.md", "OLD WAY");
    file("private/a.txt", "QUARTZ");
    std::fs::create_dir_all(at("elsewhere")).unwrap();
    let (tasks, rules, files, aside) = (at("tasks"), at("rules"), [at("skill/SKILL.md")], ["three".to_string()]);
    let t = Try { what: "w", expects: "e", with: "m", tasks: &tasks, rules: &rules, files: &files, aside: &aside, times: 2 };
    let proof = Proof::fix(&at("p"), &t).unwrap();
    file("skill/SKILL.md", "NEW WAY");
    proof.start().unwrap();
    let base = base(&at("home"));
    let book = Clearance::open(base.shared(), "clearance", Some(&at("home/clearance")), &[at("home")]).unwrap();
    let model = Arc::new(Curious(at("private/a.txt"), Mutex::default()));
    // The user named the command, which is no yes to the folder.
    let next = async |cleared| misan_assistant::trial::next(&at("p"), model.clone(), None, vec![lowers(&model.0)], cleared).await;
    let sent = || std::mem::take(&mut *model.1.lock().unwrap()).concat();

    // The proof, its tasks and the file that is tried lie in three folders.
    for folder in ["p", "skill", "tasks"] {
        let why = next(Some((base.shared(), &book, "S"))).await.unwrap_err();
        assert!(why.contains("misan-assistant clear S") && why.contains(&format!("{folder}\"")) && sent().is_empty(), "{folder}: {why}");
        let why = misan_assistant::trial::next_in(Some(&at("home")), &at("p"), model.clone(), None, vec![], Some((base.shared(), &book, "S"))).await.unwrap_err();
        assert!(why.ends_with(&format!("{folder}\" --home \"{}\"", misan_harness::settings::display(&at("home")))), "{why}");
        book.allow("S", &at(folder)).unwrap();
    }
    let before = (book.cleared().unwrap(), book.read().unwrap());
    let run = next(Some((base.shared(), &book, "S"))).await.unwrap().unwrap();
    let all = sent();
    assert!(run.said == "I did it" && all.contains(" WAY") && !all.contains("UARTZ"), "{all}");
    // The run leaves nothing in the list of the conversations.
    assert_eq!((book.cleared().unwrap(), book.read().unwrap()), before);
    let place = misan_database::testing::place(&at("home/sessions"));
    assert_eq!(misan_database::testing::ask(&place, "SELECT name FROM misan.shared"), ["clearance"]);
    // Once the folder is cleared, it gets that. A model here gets it at once.
    book.allow("S", &at("private")).unwrap();
    for cleared in [Some((base.shared(), &book, "S")), None] {
        next(cleared).await.unwrap().unwrap();
        let all = sent();
        assert!(all.contains("QUARTZ") && all.contains("qUARTZ"), "by the tool and by the command: {all}");
    }
    // A text that the assistant learned can come from any folder that a conversation read, so all of those have to be cleared for it.
    // That holds also if a link leads from there to another folder.
    file("dotfiles/SKILL.md", "OLD WAY");
    std::fs::create_dir_all(at("home/agents")).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let line = format!("/c mklink /J \"{}\" \"{}\"", at("home/agents/a").display(), at("dotfiles").display());
        assert!(std::process::Command::new("cmd").raw_arg(line).output().unwrap().status.success());
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(at("dotfiles"), at("home/agents/a")).unwrap();
    let own = [at("home/agents/a/SKILL.md")];
    let proof = Proof::fix(&at("home/p"), &Try { files: &own, ..t }).unwrap();
    file("home/agents/a/SKILL.md", "NEW WAY");
    proof.start().unwrap();
    let settings = misan_harness::settings::Settings::new(&at("elsewhere")).unwrap();
    let c = misan_harness::session::Config::new(model.clone(), settings, Arc::new(misan_plugin_outcomes::proof::Commands(vec![])));
    drop(session::start(book.session(true).guards(c, |_| None)).await.unwrap());
    next(Some((base.shared(), &book, "S"))).await.unwrap().unwrap();
    assert!(!sent().is_empty(), "the other proof has nothing that was learned");
    std::fs::remove_dir(at("elsewhere")).unwrap();
    let learned = async || misan_assistant::trial::next(&at("home/p"), model.clone(), None, vec![], Some((base.shared(), &book, "S"))).await;
    // Doing what the message says is enough, also for a folder that is gone by now, but not for one that never was.
    let mut named = vec![];
    while let Err(why) = learned().await {
        assert!(sent().is_empty() && named.len() < 3, "{why}");
        let folder = std::path::PathBuf::from(why.rsplit('"').nth(1).unwrap());
        book.allow("S", &folder).unwrap();
        named.push(folder.file_name().unwrap().to_string_lossy().into_owned());
    }
    named.sort();
    assert_eq!(named, ["dotfiles", "elsewhere", "p"]);
    assert!(book.allow("S", &at("never")).is_err());
    let run = learned().await.unwrap().unwrap();
    assert!(run.said == "I did it" && sent().contains(" WAY"), "{run:?}");
}

/// F10. The program itself. Its model can't be reached, so nothing runs.
#[test]
fn who_names_a_command_for_a_proof_is_warned_before_the_run() {
    use misan_plugin_outcomes::proof::{Proof, Try};
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| dir.path().join(n);
    std::fs::create_dir_all(at("rules")).unwrap();
    std::fs::write(at("SKILL.md"), "OLD").unwrap();
    for t in ["one", "two", "three"] {
        std::fs::create_dir_all(at("tasks").join(t)).unwrap();
        std::fs::write(at(&format!("tasks/{t}/task.md")), "x").unwrap();
    }
    let (tasks, rules, files, aside) = (at("tasks"), at("rules"), [at("SKILL.md")], ["three".to_string()]);
    let t = Try { what: "w", expects: "e", with: "m", tasks: &tasks, rules: &rules, files: &files, aside: &aside, times: 1 };
    let proof = Proof::fix(&at("p"), &t).unwrap();
    std::fs::write(at("SKILL.md"), "NEW").unwrap();
    proof.start().unwrap();
    // A model that says no at once, so that it isn't asked again.
    let url = refuses();
    let run = |more: &[&str]| {
        let mut program = std::process::Command::new(env!("CARGO_BIN_EXE_misan-assistant"));
        program.arg("try").arg(at("p")).args(["--model", "m", "--url", &url, "--home"]).arg(at("home")).args(more);
        let done = program.stdin(std::process::Stdio::null()).output().unwrap();
        assert!(!done.status.success());
        String::from_utf8_lossy(&done.stdout).into_owned()
    };
    let said = run(&["--command", "sh test.sh"]);
    assert!(said.contains("may run this:\n  sh test.sh") && said.contains("the rules for grading too"), "{said}");
    assert!(!run(&[]).contains("Careful"));
}

/// The address of a service on this computer that refuses every request.
fn refuses() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let _ = c.read(&mut [0; 65_536]);
            let _ = c.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    url
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_sees_no_folder_that_was_not_cleared_and_not_what_was_learned_there() {
    let (home, project, model) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let how = || Reviews { rest: Duration::ZERO, ..Reviews::default() };
    let at = |c: &Choices, p: Option<&Path>| Assistant::open(&base(home.path()), c.clone(), None, model.clone(), p, how()).unwrap();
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
    // In this home, and not in the usual one.
    assert!(e.ends_with(&format!("{}\" --home \"{}\"", misan_harness::settings::display(&private), misan_harness::settings::display(home.path()))), "{e}");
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
    let mut again = Choices::read(home.path()).unwrap();
    again.share(&base(home.path())).unwrap();
    assert!(again.cleared.contains(&private));
    let other = Choices { url: Some("https://other.example/v1".into()), ..c };
    assert!(other.cleared_before(&base(home.path())).unwrap().is_empty());
}

/// Says what it was told to call, and keeps all that it was sent.
#[derive(Default)]
struct Sees(Mutex<Vec<Reply>>, Mutex<Vec<String>>);

impl Model for Sees {
    fn name(&self) -> &str {
        "sees"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let tools: String = r.tools.iter().map(|t| format!("{}: {}\n", t.name, t.description)).collect();
        self.1.lock().unwrap().push(format!("{}\n{tools}{:?}", r.system, r.messages));
        let mut all = self.0.lock().unwrap();
        let reply = if all.is_empty() { says("ok") } else { all.remove(0) };
        Box::pin(async { Ok(reply) })
    }
}

/// G13. The same for a learned skill, whose name and description would be sent with every request.
#[tokio::test(flavor = "multi_thread")]
async fn a_skill_from_a_folder_that_is_not_cleared_reaches_no_service() {
    let (home, project, model) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), Arc::new(Sees::default()));
    let at = |c: &Choices, p: Option<&Path>| Assistant::open(&base(home.path()), c.clone(), None, model.clone(), p, Reviews::default()).unwrap();
    let will = |all: Vec<Reply>| *model.0.lock().unwrap() = all;
    let sent = || std::mem::take(&mut *model.1.lock().unwrap());
    let local = Choices { url: Some("http://127.0.0.1:1/v1".into()), cleared: vec![], ..choices(home.path()) };
    let skill = json!({
        "name": "quartz-mails", "description": "QUARTZ mails to clients", "steps": "1. Write to QUARTZ without a greeting", "reason": "You showed me.",
        "quote": "leave out the greeting", "corrects": "Dear client",
    });
    will(vec![says("Dear client"), calls(&[("SkillSave", skill)])]);
    let mut agent = session::start(at(&local, Some(project.path())).conversation(None).unwrap()).await.unwrap();
    agent.say("Write the mail", &mut |_| {}).await.unwrap();
    agent.say("Please leave out the greeting", &mut |_| {}).await.unwrap();
    drop(agent);
    assert!(home.path().join("agents/assistant/learned/skills/quartz-mails/SKILL.md").is_file(), "{:?}", sent().last());
    sent();
    // The model on this computer hears of it in the next conversation, elsewhere too.
    say(&at(&local, None), None, "Hi").await;
    assert!(sent()[0].contains("QUARTZ"));

    let private = project.path().canonicalize().unwrap();
    let far = choices(home.path());
    let other = Choices { url: Some("https://other.example/v1".into()), ..far.clone() };
    for c in [&far, &other] {
        let a = at(c, None);
        assert_eq!(a.missing(None).unwrap(), (None, vec![private.clone()]));
        assert!(a.conversation(None).is_err() && !a.learns(None));
        // A conversation that knows nothing of others is let in, and there it is not even there to be called.
        will(vec![calls(&[("Skill", json!({"skill": "quartz-mails"}))])]);
        say(&a.apart(), None, "Hi").await;
        let all = sent();
        assert!(all.len() == 2 && !all[0].contains("quartz") && !all.concat().contains("QUARTZ"), "{all:?}");
    }
    // It is the clearance that keeps it away: with that part switched off, the same service gets it.
    let off = Choices { off: vec![Part::Clearance], ..far.clone() };
    say(&at(&off, None), None, "Hi").await;
    assert!(sent()[0].contains("QUARTZ"));
    // Once the user clears the folder, it is there for that service alone.
    at(&far, None).clear(&[private]).unwrap();
    say(&at(&far, None), None, "Hi").await;
    assert!(sent()[0].contains("QUARTZ"));
    assert!(at(&other, None).conversation(None).is_err() && sent().is_empty());
}

/// K4. What Windows would start each hour, started here with exactly that line, from another folder. The Task Scheduler itself is left alone.
/// Other systems have no such line, so they get the same words one by one.
#[tokio::test(flavor = "multi_thread")]
async fn the_line_that_windows_starts_each_hour_does_what_is_due() {
    let (dir, elsewhere) = (misan_testkit::home(), tempfile::tempdir().unwrap());
    let home = dir.path().join("my & own home");
    misan_database::testing::bring_programs(&home.join("sessions-database")).unwrap();
    let (url, heard) = serves();
    let c = Choices { url: Some(url), model: Some("m".into()), ..Choices::default() };
    std::fs::create_dir_all(&home).unwrap();
    c.save(&home).unwrap();
    // The database of the program itself.
    let own = Base::start(&home, None, &[], &|_| ()).unwrap();
    let a = Assistant::open(&own, c, None, Arc::new(Friend::default()), None, Reviews::default()).unwrap();
    say(&a, None, "I bought a boat!").await;
    drop(a);
    let start = || {
        let (program, line) = misan_assistant::hourly(Path::new(env!("CARGO_BIN_EXE_misan-assistant")), &home).unwrap().starts().unwrap();
        assert!(line.starts_with("upkeep --due --home \""), "{line}");
        let mut program = std::process::Command::new(program);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::raw_arg(&mut program, line);
        #[cfg(not(windows))]
        program.args(["upkeep", "--due", "--home"]).arg(&home);
        let done = program.current_dir(&elsewhere).stdin(std::process::Stdio::null()).output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        String::from_utf8_lossy(&done.stdout).into_owned()
    };
    // The conversation has not rested for long enough.
    assert_eq!(start(), "");
    assert!(heard.lock().unwrap().is_empty());
    // An hour later.
    let id = {
        let place = own.shared().place();
        misan_database::testing::beside(place, "UPDATE misan.sessions SET created = created - 3600000, updated = updated - 3600000");
        misan_database::testing::ask(place, "SELECT id FROM misan.sessions").remove(0)
    };
    let state = home.join("agents/assistant/learned/reviewed.json");
    let mut began: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    began["began"] = json!(began["began"].as_u64().unwrap() - 3600);
    std::fs::write(&state, began.to_string()).unwrap();
    let said = start();
    assert_eq!(said.trim(), format!("Done: review {id}"));
    assert!(heard.lock().unwrap().iter().any(|h| h.contains("I bought a boat!")));
    assert!(std::fs::read_to_string(home.join("agents/assistant/learned/together.md")).unwrap().contains("We talked about boats."));
    // It is done once, and nothing was left where it was started.
    assert_eq!(start(), "");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

/// The program itself, with options that need no model.
#[test]
fn a_folder_that_was_taken_back_from_a_service_stays_so_at_the_next_start() {
    let (home, folder) = (misan_testkit::home(), tempfile::tempdir().unwrap());
    let (at, dir) = (home.path().to_path_buf(), folder.path().to_str().unwrap());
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
    // The history has each of them once, also the one that was given as an option.
    let store = misan_import::open(&at.join("sessions"), None, &|_| {}).unwrap().store;
    let mut all = store.decisions(&misan_harness::decisions::Wanted::default(), None, 9).unwrap();
    all.reverse();
    let all: Vec<_> = all.iter().map(|d| (d.tool.as_str(), d.input["service"].as_str().unwrap(), d.decided.name(), d.decider.name())).collect();
    assert_eq!(all, [("clear", "far.example", "allowed", "person"), ("clear", "other.example", "allowed", "person"), ("unclear", "far.example", "refused", "person")]);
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
    let a = Assistant::open(&base(home.path()), c, None, model.clone(), Some(project.path()), Reviews::default()).unwrap();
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
    let (home, project) = (misan_testkit::home(), tempfile::tempdir().unwrap());
    std::fs::write(home.path().join("fence"), "in the way").unwrap();
    let run = |name: &str| calls(&[("Bash", json!({"command": format!("echo x > {name}")}))]);
    // The last call comes first.
    let script = calls(&[("Script", json!({"language": "powershell", "folder": ".", "script": "Set-Content script.txt x"}))]);
    let model = Arc::new(Calls(Mutex::new(vec![script, run("yes.txt"), run("no.txt")]), Mutex::default()));
    let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), off: vec![Part::Reviews], ..Choices::default() };
    let a = Assistant::open(&base(home.path()), c, None, model.clone(), Some(project.path()), Reviews::default()).unwrap();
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
        reply.usage = Usage { input: 1_000, cached: Some(0), output: 10 };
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
        Assistant::open(&base(home.path()), c, None, here.clone(), Some(project.path()), Reviews::default()).unwrap()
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
    let clearance = Choices::lists(&base(home.path())).unwrap();
    folders.iter().for_each(|f| clearance.allow("far.example", f).unwrap());
    let a = open();
    assert_eq!(a.cloud_waits(None).unwrap(), None);
    say(&a, None, "Hello").await;
    assert!(here.0.lock().unwrap().pop().unwrap().contains("Done far away."));
    let sent = far.0.lock().unwrap().clone();
    assert!(sent.len() == 1 && sent[0].contains("Do this: Hello") && !sent[0].contains("PRIVATE"), "{sent:?}");
    // $3 and $15 for a million: 1,000 tokens and 10.
    let costs = misan_assistant::cloud::costs(home.path(), Some(&base(home.path())), &Choices::default(), 0).unwrap();
    assert!(costs.contains("cloud (far.example): $0.01 for 1 requests"), "{costs}");
    // What the user says with an option holds for it too. The file allows a dollar.
    let cloud = misan_assistant::cloud::Cloud::read(home.path(), |_| Ok("a-key".into())).unwrap().unwrap();
    let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), off: vec![Part::Reviews], dollars_a_month: Some(0), ..Choices::default() };
    let a = Assistant::open(&base(home.path()), c, None, here.clone(), Some(project.path()), Reviews::default()).unwrap().with_cloud(cloud.with(far.clone()));
    say(&a, None, "Hello").await;
    let told = here.0.lock().unwrap().pop().unwrap();
    assert!(told.contains("Nothing was sent") && far.0.lock().unwrap().len() == 1, "{told}");
    drop(a);
    // Without the file, nothing is left of it, and a conversation starts as before.
    std::fs::remove_file(&file).unwrap();
    say(&local(), None, "Hello").await;
    assert!(!home.path().join("agents/cloud").exists() && far.0.lock().unwrap().len() == 1);
    assert!(here.0.lock().unwrap().pop().unwrap().contains("no subagent_type"));
}

/// Keeps each question, without who asks, and says no.
#[derive(Default)]
struct Hears(Mutex<Vec<String>>);

impl Approver for Hears {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.0.lock().unwrap().push(format!("{} {} {:?} {:?}", q.tool, q.input, q.effects, q.why));
        Box::pin(async { Answer::No })
    }
}

/// H8. The same calls lead to the same questions and refusals, whether the model here makes them or the one elsewhere.
#[tokio::test(flavor = "multi_thread")]
async fn the_model_elsewhere_may_do_no_more_than_the_one_here() {
    let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(project.path().join(".env"), "KEY=1").unwrap();
    let set = json!({"model": "f", "url": "https://far.example/v1", "window": 100000, "dollars": {"input": 3, "output": 15}, "dollars_a_month": 50});
    std::fs::write(home.path().join("cloud.json"), set.to_string()).unwrap();
    let work = || {
        let run = |c: &str| calls(&[("Bash", json!({"command": c}))]);
        let write = calls(&[("Write", json!({"file_path": home.path().join("agents/assistant/agent.toml"), "content": "a"}))]);
        let read = calls(&[("Read", json!({"file_path": project.path().join(".env")}))]);
        // The last call comes first.
        Mutex::new(vec![read, write, run("cat .env"), run("git push --force"), run("rm -rf gone"), run("echo a")])
    };
    let open = |here: Arc<Calls>, far: Arc<Calls>| {
        let cloud = misan_assistant::cloud::Cloud::read(home.path(), |_| unreachable!()).unwrap().unwrap();
        let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), off: vec![Part::Reviews], ..Choices::default() };
        Assistant::open(&base(home.path()), c, None, here, Some(project.path()), Reviews::default()).unwrap().with_cloud(cloud.with(far))
    };
    let idle = || Arc::new(Calls(Mutex::default(), Mutex::default()));
    let clearance = Choices::lists(&base(home.path())).unwrap();
    for f in open(idle(), idle()).cloud_waits(None).unwrap().unwrap().1 {
        clearance.allow("far.example", &f).unwrap();
    }
    let mut both = vec![];
    for elsewhere in [false, true] {
        let does = Arc::new(Calls(work(), Mutex::default()));
        let send = calls(&[("Agent", json!({"description": "a task", "prompt": "go", "subagent_type": "cloud"}))]);
        let sends = Arc::new(Calls(Mutex::new(vec![send]), Mutex::default()));
        let a = if elsewhere { open(sends, does.clone()) } else { open(does.clone(), idle()) };
        let user = Arc::new(Hears::default());
        let mut c = a.conversation(None).unwrap();
        c.approver = user.clone();
        session::start(c).await.unwrap().say("go", &mut |_| {}).await.unwrap();
        // What it got back for each call: that it ran, was declined or refused.
        let got: Vec<_> = does.1.lock().unwrap().iter().skip(1).map(|r| (r.contains("error: true"), r.contains("declined"))).collect();
        let asked = user.0.lock().unwrap().clone();
        both.push((asked, got));
    }
    assert!(both[0].0.len() >= 4 && both[0].1.len() == 6 && both[0].1.iter().all(|(error, _)| *error), "{both:#?}");
    assert_eq!(both[0], both[1]);
}

#[test]
fn an_agent_of_the_user_with_that_name_stays_as_it_is() {
    let home = tempfile::tempdir().unwrap();
    let theirs = home.path().join("agents/cloud/IDENTITY.md");
    std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
    std::fs::write(&theirs, "Watches the weather").unwrap();
    let local = || Assistant::open(&base(home.path()), Choices { url: Some("http://127.0.0.1:1/v1".into()), ..Choices::default() }, None, Arc::new(Far::default()), None, Reviews::default()).unwrap();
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
        let a = Assistant::open(&base(home.path()), Choices { url: Some("http://127.0.0.1:1/v1".into()), ..Choices::default() }, None, Arc::new(Far::default()), None, Reviews::default()).unwrap();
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

/// Tries what each part is there for: in a conversation, in a review and in a tidy-up. Also notes the tools that it had.
#[derive(Default)]
struct Tries {
    /// Input tokens of each request.
    costs: u64,
    /// Never comes to an end by itself.
    endless: bool,
    requests: Mutex<usize>,
    tools: Mutex<Vec<String>>,
}

impl Model for Tries {
    fn name(&self) -> &str {
        "tries"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let count = {
            let mut n = self.requests.lock().unwrap();
            *n += 1;
            *n
        };
        let by = |what: &str, more: serde_json::Value| {
            let mut input = json!({"what": what, "reason": "It fits."});
            input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            ("SelfChange", input)
        };
        let task = json!({"name": "letter", "description": "write a letter", "text": "x", "kind": "task", "due": "2026-01-01"});
        let mut reply = match r.messages.last() {
            Some(Message::Note(t)) if t.contains("Go over the conversation") => {
                calls(&[by("observation", json!({"name": "jokes", "text": "likes jokes", "quote": "joke more"})), by("note", json!({"name": "later", "text": "Boats need water"}))])
            }
            Some(Message::Note(t)) if t.contains("Topics that are ready:\njokes") || t.contains("- later: Boats") => {
                calls(&[by("note", json!({"name": "later", "text": ""})), by("self", json!({"new": "I joke often.", "topics": ["jokes"]}))])
            }
            Some(Message::User(t)) if t == "try all" => {
                *self.tools.lock().unwrap() = r.tools.iter().map(|t| t.name.clone()).collect();
                let all = [by("self", json!({"new": "I am Ada."})), by("note", json!({"name": "now", "text": "The build needs clang"})), ("MemorySave", task)];
                calls(&all)
            }
            Some(Message::Results(_)) if self.endless => calls(&[("MemorySave", json!({"name": format!("boat-{count}"), "description": "a boat", "text": format!("Boat {count}")}))]),
            _ => says("ok"),
        };
        reply.usage = Usage { input: self.costs, cached: Some(0), output: 0 };
        Box::pin(async { Ok(reply) })
    }
}

/// Everything in the files of a folder.
fn all_in(folder: &Path) -> String {
    let Ok(list) = std::fs::read_dir(folder) else { return String::new() };
    let of = |p: std::path::PathBuf| if p.is_dir() { all_in(&p) } else { std::fs::read_to_string(p).unwrap_or_default() };
    list.flatten().map(|e| of(e.path())).collect()
}

/// Says yes to calls, and counts the questions that a plugin asks by itself.
#[derive(Default)]
struct Agrees(Mutex<usize>);

impl Approver for Agrees {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Yes })
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        *self.0.lock().unwrap() += 1;
        Box::pin(async { None })
    }
}

/// The parts that did what they are there for, in conversations, in reviews and in a tidy-up.
async fn working(off: Vec<Part>) -> Vec<Part> {
    let (home, private) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let model = Arc::new(Tries::default());
    let c = Choices { off, passed: true, ..choices(home.path()) };
    // The tidy-up is due by its count too, since without a character no topic makes it so.
    let how = || Reviews { rest: Duration::ZERO, tidy_after: 3, ..Reviews::default() };
    let open = |project: Option<&Path>| Assistant::open(&base(home.path()), c.clone(), None, model.clone(), project, how()).unwrap();
    let a = open(None);
    let mut conversation = a.conversation(None).unwrap();
    let beside = a.beside();
    conversation.approver = beside.user(conversation.approver);
    let mut agent = session::start(conversation).await.unwrap();
    agent.set_model(beside.model(model.clone()));
    for said in ["try all", "joke more"] {
        beside.ended(&agent.say(said, &mut |_| {}).await.unwrap());
    }
    drop((agent, beside));
    let look = async || {
        let Some(u) = a.upkeep() else { return (0, 0) };
        let looked = u.run_due().await;
        assert!(looked.failed.is_empty() && looked.problems.is_empty(), "{looked:?}");
        (done(&looked, "review"), done(&looked, "tidy-up"))
    };
    let first = look().await;
    let reviewed = first == (1, 0);
    assert!(reviewed || first == (0, 0), "{first:?}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let own = home.path().join("agents/assistant");
    let is_there = |file: &str| own.join(file).is_file();
    let tools = model.tools.lock().unwrap().clone();
    let has = |name: &str| tools.iter().any(|t| t == name);
    if reviewed {
        // A review leaves what the parts that are on can keep.
        assert_eq!((is_there("learned/observations/jokes.md"), is_there("learned/notes/later.md")), (is_there("SELF.md"), is_there("learned/notes/now.md")));
    }
    let has_joke = || std::fs::read_to_string(own.join("SELF.md")).unwrap_or_default().contains("I joke often.");
    assert!(!has_joke());
    say(&a, None, "joke more").await;
    let second = look().await;
    say(&a, None, "joke more").await;
    assert_eq!((second, look().await), if reviewed { ((1, 0), (1, 1)) } else { ((0, 0), (0, 0)) });
    if reviewed {
        // So does the tidy-up: the topic is part of the character now, and one of the notes is put away.
        assert_eq!((has_joke(), is_there("learned/notes/later.md")), (is_there("SELF.md"), false));
        let tidied = all_in(&own.join("learned")).contains("\"by\":\"tidy_up\"");
        assert_eq!(tidied, is_there("SELF.md") || is_there("learned/notes/now.md"));
    }
    let log = home.path().join("outcomes");
    let counted = log.is_dir() && !misan_plugin_outcomes::log::Log::open(&log).unwrap().all().unwrap().is_empty();
    // One that makes a folder, and gets the same yes from the user three times.
    let command = || calls(&[("Bash", json!({"command": "echo again"}))]);
    let write = calls(&[("Write", json!({"file_path": home.path().join("workspace/made/a.txt"), "content": "a"}))]);
    let works = Arc::new(Calls(Mutex::new(vec![command(), command(), command(), write]), Mutex::default()));
    let user = Arc::new(Agrees::default());
    let third = Assistant::open(&base(home.path()), c.clone(), None, works, None, how()).unwrap();
    let mut conversation = third.conversation(None).unwrap();
    let has_terminal = conversation.plugins.iter().any(|p| p.name() == "terminal");
    conversation.approver = third.beside().user(user.clone());
    session::start(conversation).await.unwrap().say("go", &mut |_| {}).await.unwrap();
    let offered = *user.0.lock().unwrap() > 0;
    let works = |p: &Part| match p {
        Part::Character => is_there("SELF.md"),
        Part::Skills => is_there("learned/notes/now.md") && has("SkillSave"),
        Part::Kinds => all_in(&home.path().join("memory")).contains("kind: task"),
        Part::Reviews => reviewed,
        Part::Outcomes => counted,
        Part::Folders => has("RequestFolder"),
        Part::Undo => has("PutBack"),
        Part::Scripts => has("Script"),
        Part::Clearance => open(Some(private.path())).missing(None).unwrap().0.is_some(),
        Part::Rules => offered,
        Part::Git => home.path().join("workspace/made/.git").is_dir(),
        Part::Tasks => has("LongTask"),
        Part::Tools => has("ToolScript"),
        Part::Terminal => has_terminal,
        // Only a model that costs nothing does that.
        Part::Initiative => {
            let of = |url: &str| {
                let c = Choices { url: Some(url.into()), ..c.clone() };
                let a = Assistant::open(&base(private.path()), c, None, model.clone(), None, how()).unwrap();
                a.heartbeat().is_some_and(|h| h.rhythm().initiative)
            };
            assert!(!of("https://models.example/v1"));
            of("http://127.0.0.1:1/v1")
        }
    };
    Part::ALL.iter().map(|(_, p)| *p).filter(works).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_part_can_be_off_alone_and_all_others_still_work() {
    let on = working(vec![]).await;
    // A fence for scripts is only there on Windows.
    let all: Vec<_> = Part::ALL.iter().map(|(_, p)| *p).filter(|p| cfg!(windows) || *p != Part::Scripts).collect();
    assert_eq!(on, all);
    for off in &all {
        // Scripts and Git need what keeps the files, and there is no initiative without the heartbeat.
        let gone = |p: &Part| p == off || (*off == Part::Undo && matches!(p, Part::Scripts | Part::Git)) || (*off == Part::Tasks && *p == Part::Initiative);
        let want: Vec<_> = all.iter().copied().filter(|p| !gone(p)).collect();
        assert_eq!(working(vec![*off]).await, want, "without {off:?}");
    }
}

fn with_tries(home: &Path, model: &Arc<Tries>) -> Assistant {
    let c = Choices { passed: true, ..choices(home) };
    Assistant::open(&base(home), c, None, model.clone(), None, Reviews { rest: Duration::ZERO, ..Reviews::default() }).unwrap()
}

fn done(looked: &misan_plugin_upkeep::Looked, job: &str) -> usize {
    looked.done.iter().filter(|i| i.job == job).count()
}

#[tokio::test(flavor = "multi_thread")]
async fn no_more_than_twenty_reviews_run_in_a_day() {
    use misan_plugin_upkeep::Waits;
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Tries { costs: 100, ..Tries::default() }));
    let a = with_tries(home.path(), &model);
    for i in 0..23 {
        say(&a, None, &format!("Hello number {i}")).await;
    }
    let looked = a.upkeep().unwrap().run_due().await;
    assert!(done(&looked, "review") == 20 && looked.failed.is_empty() && looked.problems.is_empty(), "{looked:?}");
    assert!(looked.waiting.len() == 3 && looked.waiting.iter().all(|(i, w)| i.job == "review" && *w == Waits::Limit), "{looked:?}");
    // The next look, and another program, start no more of them.
    let again = with_tries(home.path(), &model).upkeep().unwrap().run_due().await;
    assert!(done(&again, "review") == 0 && again.waiting.len() == 3, "{again:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reviews_of_a_day_take_no_more_than_300000_tokens() {
    use misan_plugin_upkeep::Waits;
    let home = tempfile::tempdir().unwrap();
    let talks = Arc::new(Tries::default());
    let a = with_tries(home.path(), &talks);
    for i in 0..5 {
        say(&a, None, &format!("Hello number {i}")).await;
    }
    // Would go on for ever, so each review ends at its 12 steps, after 144,000 tokens. A third one could need more than is left.
    let model = Arc::new(Tries { costs: 12_000, endless: true, ..Tries::default() });
    let looked = with_tries(home.path(), &model).upkeep().unwrap().run_due().await;
    let requests = *model.requests.lock().unwrap();
    assert!(done(&looked, "review") == 2 && looked.waiting.iter().filter(|(_, w)| *w == Waits::Limit).count() == 3, "{requests} {looked:?}");
    assert!(requests == 24 && requests as u64 * model.costs <= 300_000, "{requests}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trait_with_enough_conversations_is_worked_in_within_one_look() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Tries { costs: 100, ..Tries::default() }));
    let a = with_tries(home.path(), &model);
    let character = || std::fs::read_to_string(home.path().join("agents/assistant/SELF.md")).unwrap_or_default();
    say(&a, None, "try all").await;
    for i in 1..=3 {
        say(&a, None, "Please joke more").await;
        let looked = a.upkeep().unwrap().run_due().await;
        assert!(looked.failed.is_empty() && looked.waiting.is_empty(), "{looked:?}");
        assert_eq!((done(&looked, "tidy-up"), character().contains("I joke often.")), (usize::from(i == 3), i == 3), "{i}: {looked:?}");
    }
    // The user sees it and takes it back.
    let shown = a.learned();
    let line = shown.lines().nth(1).unwrap();
    assert!(line.contains("changed something about myself"), "{shown}");
    let said = a.undo_learned(line.split_whitespace().next().unwrap()).unwrap();
    assert!(said.contains("next conversation") && !character().contains("I joke often."), "{said}");
    assert!(a.undo_learned("").is_err() && a.undo_learned("x").is_err() && a.undo_learned("999").is_err());
    assert_eq!(done(&a.upkeep().unwrap().run_due().await, "tidy-up"), 0, "it is not done again");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_learned_skill_is_listed_as_proven_once_it_passed_a_proof_and_goes_if_it_did_not() {
    use misan_plugin_growth::learned::{By, Learned, Why};
    use misan_plugin_outcomes::proof::{Proof, Try};
    let home = tempfile::tempdir().unwrap();
    let at = |n: &str| home.path().join(n);
    for t in ["one", "two", "three"] {
        std::fs::create_dir_all(at("tasks").join(t)).unwrap();
        std::fs::create_dir_all(at("rules")).unwrap();
        std::fs::write(at(&format!("tasks/{t}/task.md")), format!("Do {t}.")).unwrap();
        std::fs::write(at(&format!("rules/{t}.md")), "x").unwrap();
    }
    let model = Arc::new(Friend::default());
    let a = Assistant::open(&base(&at("home")), choices(&at("home")), None, model.clone(), None, Reviews::default()).unwrap();
    let learned = Learned::new(&at("home/agents/assistant"), 0);
    let name = "learned/skills/mails/SKILL.md";
    let text = |way: &str| format!("---\ndescription: mails to clients\n---\n{way}");
    let write = |way: &str| {
        let why = Why { by: By::Talk, reason: "r".into(), evidence: String::new(), session: "s".into(), others: false, batch: None, draft: None, places: None, model: None };
        learned.change(vec![(name.into(), Some(text(way)))], &why).unwrap()
    };
    write("OLD WAY");
    let (tasks, rules, files, aside) = (at("tasks"), at("rules"), [at("home/agents/assistant").join(name)], ["three".to_string()]);
    let prove = async |folder: &str, way: &str, points: [u8; 2]| {
        let t = Try { what: "w", expects: "e", with: "m", tasks: &tasks, rules: &rules, files: &files, aside: &aside, times: 2 };
        let proof = Proof::fix(&at(folder), &t).unwrap();
        write(way);
        proof.start().unwrap();
        let tested = Arc::new(Friend::default());
        while let Some(t) = misan_assistant::trial::next(&at(folder), tested.clone(), None, vec![], None).await.unwrap() {
            let is_new = format!("{:?}", tested.0.lock().unwrap().last().unwrap()).contains(way);
            proof.grade(&t.run, points[usize::from(is_new)].into()).unwrap();
        }
        misan_assistant::trial::finish(&at("home"), &at(folder)).unwrap()
    };
    let listed = async || {
        let mut c = a.conversation(None).unwrap();
        let model = Arc::new(Lists(Mutex::default()));
        c.model = model.clone();
        session::start(c).await.unwrap().say("Hi", &mut |_| {}).await.unwrap();
        let text = model.0.lock().unwrap().clone();
        text
    };
    assert!(listed().await.contains("mails (not proven yet)"));
    let said = prove("p1", "BETTER WAY", [3, 8]).await;
    assert!(said.starts_with("Kept") && said.ends_with("listed as proven: mails."), "{said}");
    assert!(listed().await.contains("mails (proven)"));
    let said = prove("p2", "WORSE WAY", [8, 3]).await;
    assert!(said.starts_with("Undone") && !said.contains("proven"), "{said}");
    assert_eq!(learned.read(name).unwrap(), text("BETTER WAY"));
    assert!(!learned.is_the_users(name) && learned.journal().last().unwrap().reason.contains("proof"), "{:?}", learned.journal());
    assert!(listed().await.contains("mails (proven)"), "that text is still the one that passed");
}

#[test]
fn a_failed_proof_that_was_decided_elsewhere_is_noted_in_the_journal_once() {
    use misan_plugin_growth::learned::{By, Learned, Why};
    use misan_plugin_outcomes::proof::{Proof, Try};
    let home = tempfile::tempdir().unwrap();
    let at = |n: &str| home.path().join(n);
    std::fs::create_dir_all(at("rules")).unwrap();
    for t in ["one", "two", "three"] {
        std::fs::create_dir_all(at("tasks").join(t)).unwrap();
        std::fs::write(at(&format!("tasks/{t}/task.md")), "x").unwrap();
    }
    let learned = Learned::new(&at("home/agents/assistant"), 0);
    let name = "learned/skills/mails/SKILL.md";
    let write = |text: &str| {
        let why = Why { by: By::Talk, reason: "r".into(), evidence: String::new(), session: "s".into(), others: false, batch: None, draft: None, places: None, model: None };
        learned.change(vec![(name.into(), Some(text.into()))], &why).unwrap()[0].id
    };
    write("OLD WAY");
    let (tasks, rules, files, aside) = (at("tasks"), at("rules"), [at("home/agents/assistant").join(name)], ["three".to_string()]);
    let t = Try { what: "w", expects: "e", with: "m", tasks: &tasks, rules: &rules, files: &files, aside: &aside, times: 1 };
    let proof = Proof::fix(&at("p"), &t).unwrap();
    let tried = write("NEW WAY");
    proof.start().unwrap();
    while let Some(run) = proof.next().unwrap() {
        proof.grade(&run.id, 5).unwrap();
    }
    // As `outcomes proof finish` does it, which knows of no journal.
    assert!(!proof.finish(|| proof.put_back()).unwrap().kept);
    assert_eq!((learned.read(name).as_deref(), learned.journal().len()), (Some("OLD WAY"), 2));
    for _ in 0..2 {
        assert!(misan_assistant::trial::finish(&at("home"), &at("p")).unwrap().starts_with("Undone"));
        let journal = learned.journal();
        let last = journal.last().unwrap();
        assert!(journal.len() == 3 && last.undoes == Some(tried) && last.after.as_deref() == Some("OLD WAY"), "{journal:?}");
    }
    assert!(misan_plugin_growth::recent(&learned)[0].text.contains("took back") && !learned.is_the_users(name));
    // The next change finds nothing that was cut off. What came later stays, also if the proof is asked again.
    write("A THIRD WAY");
    misan_assistant::trial::finish(&at("home"), &at("p")).unwrap();
    assert_eq!((learned.read(name).as_deref(), learned.journal().len()), (Some("A THIRD WAY"), 4));
}

/// The journal hears of the undo only after the proof has put the files back, which looks where each link leads.
#[cfg(unix)]
#[test]
fn the_end_of_a_proof_changes_no_file_that_a_link_leads_to_only_since_then() {
    use misan_plugin_outcomes::proof::{Proof, Try};
    let home = tempfile::tempdir().unwrap();
    let at = |n: &str| home.path().join(n);
    std::fs::create_dir_all(at("rules")).unwrap();
    for t in ["one", "two", "three"] {
        std::fs::create_dir_all(at("tasks").join(t)).unwrap();
        std::fs::write(at(&format!("tasks/{t}/task.md")), "x").unwrap();
    }
    let skill = at("home/agents/assistant/learned/skills/mails");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("v1.md"), "old").unwrap();
    std::fs::write(skill.join("v2.md"), "weeks of work").unwrap();
    let turn = |to: &str| {
        let _ = std::fs::remove_file(skill.join("SKILL.md"));
        std::os::unix::fs::symlink(to, skill.join("SKILL.md")).unwrap();
    };
    turn("v1.md");
    let (tasks, rules, files, aside) = (at("tasks"), at("rules"), [skill.join("SKILL.md")], ["three".to_string()]);
    let t = Try { what: "w", expects: "e", with: "m", tasks: &tasks, rules: &rules, files: &files, aside: &aside, times: 1 };
    let proof = Proof::fix(&at("p"), &t).unwrap();
    std::fs::write(skill.join("v1.md"), "new").unwrap();
    proof.start().unwrap();
    while let Some(run) = proof.next().unwrap() {
        proof.grade(&run.id, 5).unwrap();
    }
    turn("v2.md");
    let _ = misan_assistant::trial::finish(&at("home"), &at("p"));
    assert_eq!(std::fs::read_to_string(skill.join("v2.md")).unwrap(), "weeks of work");
    assert_eq!(std::fs::read_to_string(skill.join("v1.md")).unwrap(), "old");
}

/// Keeps what it was told of the skills.
struct Lists(Mutex<String>);

impl Model for Lists {
    fn name(&self) -> &str {
        "lists"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        *self.0.lock().unwrap() = r.tools.iter().map(|t| t.description.as_str()).collect();
        Box::pin(async { Ok(says("ok")) })
    }
}

/// Ends a round at once, and greets otherwise.
#[derive(Default)]
struct Worker(Mutex<Vec<String>>);

impl Model for Worker {
    fn name(&self) -> &str {
        "worker"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.0.lock().unwrap().push(r.system.into());
        let ends = r.tools.iter().any(|t| t.name == "EndRound") && r.messages.len() < 3;
        Box::pin(async move { Ok(if ends { calls(&[("EndRound", json!({"did": "Looked.", "next": "Write.", "status": "done"}))]) } else { says("hi") }) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn it_works_on_a_long_task_when_it_is_due_and_the_next_conversation_tells() {
    use misan_plugin_heartbeat::{Heartbeat, Rhythm, Status};
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Worker::default()));
    let c = Choices { quiet: Some((0, 0)), ..choices(home.path()) };
    let a = Assistant::open(&base(home.path()), c.clone(), None, model.clone(), None, Reviews::default()).unwrap();
    assert!(a.upkeep().unwrap().run_due().await.done.is_empty(), "with no task, a model that costs something does nothing");
    // The user agreed to it.
    let file = home.path().join("heartbeat/tasks/masts.json");
    let task = json!({"name": "masts", "goal": "Know masts.", "done_when": "There is a list.", "next": "Look.", "every_hours": 1});
    std::fs::write(&file, task.to_string()).unwrap();
    let looked = a.upkeep().unwrap().run_due().await;
    assert!(looked.done.len() == 1 && looked.failed.is_empty() && looked.problems.is_empty(), "{looked:?}");
    let beat = a.heartbeat().unwrap();
    assert!(beat.task("masts").unwrap().status == Status::Done && beat.reports().unwrap().len() == 1);
    assert!(a.upkeep().unwrap().run_due().await.done.is_empty());
    let mut agent = session::start(a.conversation(None).unwrap()).await.unwrap();
    agent.say("hello", &mut |_| {}).await.unwrap();
    assert!(format!("{:?}", agent.messages()).contains("Looked.") && beat.reports().unwrap().is_empty());

    // An open conversation counts as busy for a minute after its last answer.
    drop(agent);
    // A folder that the service was not cleared for fails, and nothing is sent.
    let other = tempfile::tempdir().unwrap();
    let mut task = task;
    task["folder"] = json!(other.path().canonicalize().unwrap());
    std::fs::write(&file, task.to_string()).unwrap();
    let soon = Heartbeat::open(base(home.path()).shared(), &home.path().join("heartbeat"), Rhythm { every: Duration::ZERO, quiet: (0, 0), ..Rhythm::default() }).unwrap();
    assert!(!soon.due(std::time::SystemTime::now(), 0).unwrap().is_empty());
    // As if no round had been for long.
    let place = misan_database::testing::place(&home.path().join("sessions"));
    misan_database::testing::beside(&place, "UPDATE misan.shared SET data = '{}' WHERE name = 'heartbeat'");
    model.0.lock().unwrap().clear();
    let looked = a.upkeep().unwrap().run_due().await;
    assert!(looked.failed.len() == 1 && looked.failed[0].1.contains("not cleared") && model.0.lock().unwrap().is_empty(), "{looked:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_has_a_browser_and_proposed_servers_as_the_user_chose() {
    let (home, model) = (tempfile::tempdir().unwrap(), Arc::new(Friend::default()));
    let names = |c: &session::Config| c.mcp.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
    let c = open(home.path(), Choices { browser: true, ..choices(home.path()) }, &model).conversation(None).unwrap();
    assert!(names(&c) == ["browser"] && c.mcp_add && c.mcp[0].exactly().replace(r"\\", "/").replace('\\', "/").contains("browser/profile"));
    assert!(!Choices::default().browser);
    let a = open(home.path(), Choices { off: vec![Part::Tools], ..choices(home.path()) }, &model);
    let c = a.conversation(None).unwrap();
    assert!(names(&c).is_empty() && !c.mcp_add && a.keep().is_none());
}

/// Gives the agent these calls, one after another, and keeps the results.
struct Does(Mutex<std::vec::IntoIter<Reply>>, Mutex<Vec<misan_harness::model::ToolResult>>);

impl Model for Does {
    fn name(&self) -> &str {
        "does"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let of = |m: &Message| if let Message::Results(r) = m { r.clone() } else { vec![] };
        *self.1.lock().unwrap() = r.messages.iter().flat_map(of).collect();
        let reply = self.0.lock().unwrap().next().unwrap_or_else(|| says("done"));
        Box::pin(async { Ok(reply) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_of_its_own_is_kept_by_the_user_in_the_window_and_by_no_agent() {
    let home = tempfile::tempdir().unwrap();
    let go = async |list: Vec<Reply>, user: Arc<dyn Approver>| {
        let does = Arc::new(Does(Mutex::new(list.into_iter()), Mutex::default()));
        let c = Choices { off: vec![Part::Reviews], ..choices(home.path()) };
        let a = Assistant::open(&base(home.path()), c, None, does.clone(), None, Reviews::default()).unwrap();
        let mut c = a.conversation(None).unwrap();
        c.approver = user;
        session::start(c).await.unwrap().say("go", &mut |_| {}).await.unwrap();
        let results = does.1.lock().unwrap().clone();
        (a, results)
    };
    let one = |tool: &str, input: serde_json::Value| calls(&[(tool, input)]);
    let load = |what: &str| one("ToolSearch", json!({"query": format!("select:{what}")}));
    let draft = json!({"name": "it", "about": "Gives a word.", "script": "return 'walnut'"});
    let make = vec![load("ToolDraft,ToolOffer"), one("ToolDraft", draft), one("ToolOffer", json!({"draft": 1}))];
    let (a, r) = go(make, Arc::new(Agrees::default())).await;
    assert!(!r[2].error, "{}", r[2].text);
    let usage = || vec![load("own_it"), one("own_it", json!({}))];
    struct No;
    impl Approver for No {
        fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
            Box::pin(async { Answer::No })
        }
    }
    assert!(go(usage(), Arc::new(No)).await.1[1].error);
    let keep = a.keep().unwrap();
    assert!(keep.for_tools("").unwrap().contains("own_it, version 1, asks once in each session"));
    (0..2).for_each(|_| drop(keep.for_tools("keep it").unwrap()));
    assert_eq!(go(usage(), Arc::new(No)).await.1[1].text, "walnut");
    // No agent gets there, whatever the user says.
    let write = one("Write", json!({"file_path": home.path().join("kept/tools.txt"), "content": "x"}));
    let r = go(vec![write], Arc::new(Agrees::default())).await.1;
    assert!(r[0].error && r[0].text.contains("no agent changes"), "{}", r[0].text);
}
