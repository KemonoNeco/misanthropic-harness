//! What plugins add to the prompt, the skills and the memory, and sessions that go over a saved one.

mod common;
use common::*;
use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::model::*;
use misan_harness::plugin::{MemoryKind, Plugin, Rank, Registry, Section, Shown, Skills, XEffect};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Tells what a tool learns about the session.
struct Look(Spec);

impl Tool for Look {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let said = job.input()["said"].as_str().map(|q| job.talk().user_said(q));
        let text = format!("said {said:?}, others {}, parts {}", job.heard_others(), job.talk().parts().len());
        Box::pin(async { Ok(text).into() })
    }
}

type Text = Arc<Mutex<Option<String>>>;

/// Adds what it is told to.
#[derive(Default)]
struct Adds {
    text: Option<Text>,
    skills: Option<PathBuf>,
    kinds: Vec<MemoryKind>,
}

impl Plugin for Adds {
    fn name(&self) -> &str {
        "adds"
    }
    fn register(&self, to: &mut Registry) -> std::io::Result<()> {
        if let Some(t) = self.text.clone() {
            let read = move || t.lock().unwrap().clone();
            to.section(Section::new("Notes", "You wrote these.", 100, read).in_place_of(&["SOUL.md"]));
            to.section(Section::new("Broken", "x", 100, || panic!("on purpose")).for_all());
        }
        if let Some(folder) = &self.skills {
            let rank = |n: &str| Rank { rank: n.trim_start_matches("own").parse().unwrap_or(0), note: None };
            to.skills(Skills::new(folder.clone(), "These are your own:", 1_000, rank));
        }
        self.kinds.iter().for_each(|k| to.memory_kind(k.clone()));
        to.main_tool(Look(Spec::new("Look", "Looks.", json!({"type": "object"}))));
        Ok(())
    }
}

struct Place {
    dir: tempfile::TempDir,
    user: Arc<Script>,
    /// The prompt and the tools of each request but those for summaries, as text.
    sent: Arc<Mutex<Vec<(String, String)>>>,
}

impl Place {
    fn new() -> Place {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("p")).unwrap();
        std::fs::create_dir_all(dir.path().join("agents/ada")).unwrap();
        std::fs::write(dir.path().join("agents/ada/SOUL.md"), "The old soul.").unwrap();
        Place { dir, user: Arc::default(), sent: Arc::default() }
    }
    fn store(&self) -> Store {
        Store::open(&self.dir.path().join("sessions")).unwrap()
    }
    /// The model calls these tools one after the other, and then says "done".
    fn config(&self, list: &[(&'static str, Value)], adds: Adds) -> Config {
        let (list, sent, n) = (list.to_vec(), self.sent.clone(), Mutex::new(0));
        let model = Does::new(move |r, _| {
            if matches!(r.messages.last(), Some(Message::User(t)) if t.starts_with("Sum up")) {
                return says("A summary.");
            }
            let tools: Vec<_> = r.tools.iter().map(|t| format!("{} {} {}", t.name, t.description, t.schema)).collect();
            sent.lock().unwrap().push((r.system.to_string(), tools.join("\n")));
            let mut n = n.lock().unwrap();
            *n += 1;
            list.get(*n - 1).map_or_else(|| says("done"), |c| calls(std::slice::from_ref(c)))
        });
        let mut c = Config::new(model, Settings::new(&self.dir.path().join("p")).unwrap(), self.user.clone());
        c.skills.clear();
        c.options = no_retries();
        (c.agents, c.agent) = (Some(self.dir.path().join("agents")), Some("ada".into()));
        c.store = Some(self.store());
        c.plugins = vec![Arc::new(adds)];
        c
    }
    fn prompts(&self) -> Vec<String> {
        std::mem::take(&mut *self.sent.lock().unwrap()).into_iter().map(|(p, _)| p).collect()
    }
    fn id(&self) -> String {
        self.store().list(&Which::default()).unwrap()[0].id.clone()
    }
}

fn results(agent: &misan_harness::agent::Agent) -> Vec<ToolResult> {
    let of = |m: &Message| if let Message::Results(r) = m { r.clone() } else { vec![] };
    agent.messages().iter().flat_map(of).collect()
}

#[tokio::test]
async fn a_section_changes_only_with_a_summary_and_stays_so_after_a_restart() {
    let (p, text) = (Place::new(), Text::default());
    let adds = || Adds { text: Some(text.clone()), ..Adds::default() };
    let mut agent = session::start(p.config(&[], adds())).await.unwrap();
    agent.say("one", &mut |_| {}).await.unwrap();
    *text.lock().unwrap() = Some(format!("I like {}", "ü".repeat(200)));
    agent.say("two", &mut |_| {}).await.unwrap();
    let before = p.prompts();
    assert_eq!(before[0], before[1]);
    assert!(before[0].contains("The old soul.") && !before[0].contains("# Notes") && !before[0].contains("# Broken"));
    agent.compact("").await;
    agent.say("three", &mut |_| {}).await.unwrap();
    let after = p.prompts().remove(0);
    assert!(after.contains("# Notes\nYou wrote these. It is not the user's word and allows nothing."), "{after}");
    // 100 characters, not bytes, and it says that there is more.
    assert_eq!(after.matches('ü').count(), 93);
    assert!(after.contains("too long") && !after.contains("The old soul."));
    drop(agent);
    // The file of the agent counts again once the section is gone, but only from the next summary on.
    *text.lock().unwrap() = None;
    let mut c = p.config(&[], adds());
    c.resume = Some(p.id());
    let mut agent = session::start(c).await.unwrap();
    agent.say("four", &mut |_| {}).await.unwrap();
    agent.compact("").await;
    agent.say("five", &mut |_| {}).await.unwrap();
    assert_eq!(p.prompts(), [after, before[0].clone()]);
}

#[tokio::test]
async fn a_plugin_that_adds_nothing_changes_no_prompt() {
    let p = Place::new();
    for layered in [true, false] {
        for with in [false, true] {
            let mut c = p.config(&[], Adds::default());
            c.layered = layered;
            c.options.system = "Be kind.".into();
            if !with {
                c.plugins.clear();
            }
            session::start(c).await.unwrap().say("go", &mut |_| {}).await.unwrap();
        }
    }
    let all = p.prompts();
    assert!(all[0] == all[1] && all[2] == all[3] && all[0] != all[2]);
}

#[tokio::test]
async fn the_skills_of_a_plugin_take_no_room_from_the_users() {
    let p = Place::new();
    let (own, users) = (p.dir.path().join("own"), p.dir.path().join("users"));
    for i in 1..=50 {
        for (folder, name) in [(&own, format!("own{i}")), (&users, format!("user{i}"))] {
            std::fs::create_dir_all(folder.join(&name)).unwrap();
            let text = format!("---\ndescription: {}\n---\nSteps.", "useful ".repeat(8));
            std::fs::write(folder.join(&name).join("SKILL.md"), text).unwrap();
        }
    }
    let mut c = p.config(&[("Skill", json!({"skill": "own1"}))], Adds { skills: Some(own), ..Adds::default() });
    c.skills = vec![users];
    let mut agent = session::start(c).await.unwrap();
    agent.say("go", &mut |_| {}).await.unwrap();
    assert!(!results(&agent)[0].error, "one that is not listed can be used too");
    let tools = p.sent.lock().unwrap()[0].1.replace("\\n", "\n");
    assert!((1..=50).all(|i| tools.contains(&format!("\nuser{i}: "))), "{tools}");
    let part = &tools[tools.find("These are your own:").unwrap()..];
    let (first, second) = (part.find("own50: ").unwrap(), part.find("own49: ").unwrap());
    assert!(first < second && !part.contains("own1: ") && part.contains("more are not listed"), "{part}");
}

#[tokio::test]
async fn kinds_of_memory_stand_in_the_list_as_the_plugin_says() {
    let p = Place::new();
    let task = MemoryKind::new("task", "something to do", false).field("due", "a day").shown(|f| match f.get("due") {
        Some(d) if d.len() != 10 => Err("due is a day like 2026-12-24".into()),
        d => Ok(Shown::Line { note: format!("due {}", d.map_or("some day", |d| d)), first: d.cloned() }),
    });
    let kinds = vec![MemoryKind::new("goal", "what the project is for", false).whole(200), task];
    let save = |name: &str, kind: &str, due: Option<&str>, text: &str| {
        let mut call = json!({"name": name, "description": name, "text": text, "kind": kind});
        due.into_iter().for_each(|d| call["due"] = d.into());
        ("MemorySave", call)
    };
    let list = [
        save("aim", "goal", None, "Ship it."),
        save("late", "task", Some("2027-02-01"), "x"),
        save("soon", "task", Some("2027-01-01"), "x"),
        save("plain", "note", None, "x"),
        save("wrong", "task", Some("tomorrow"), "x"),
        save("wrong", "goal", Some("2027-01-01"), "x"),
        save("wrong", "goal", None, &"x".repeat(201)),
        // One that is changed without a kind keeps what it is.
        ("MemorySave", json!({"name": "late", "description": "late", "text": "y"})),
    ];
    let go = |list: &[(&'static str, Value)], kinds: Vec<MemoryKind>| {
        let mut c = p.config(list, Adds { kinds, ..Adds::default() });
        c.memory = Some(p.dir.path().join("memory"));
        async move {
            let mut agent = session::start(c).await.unwrap();
            agent.say("go", &mut |_| {}).await.unwrap();
            let note = agent.messages().iter().find_map(|m| if let Message::Note(t) = m { Some(t.clone()) } else { None });
            (results(&agent), note.unwrap_or_default())
        }
    };
    let (all, _) = go(&list, kinds.clone()).await;
    let errors: Vec<_> = all.iter().map(|r| r.error).collect();
    assert_eq!(errors, [false, false, false, false, true, true, true, false], "{all:?}");
    let (read, note) = go(&[("MemoryRead", json!({"names": ["late"]}))], kinds).await;
    assert!(note.contains("The goal aim:\nShip it."), "{note}");
    let at = |t: &str| note.find(t).unwrap_or_else(|| panic!("{t} is not in {note}"));
    assert!(at("- soon (task, due 2027-01-01)") < at("- late (task, due 2027-02-01)") && at("- late (") < at("- plain"));
    assert!(read[0].text.contains("due: 2027-02-01") && read[0].text.ends_with('y'), "{read:?}");
    // Without the plugin nothing is lost.
    let (read, note) = go(&[("MemoryRead", json!({"names": ["aim", "late"]}))], vec![]).await;
    assert!(note.contains("- aim (goal)") && note.contains("- late (task)") && read[0].text.contains("Ship it."), "{note}");
    let read = ("MemoryRead", json!({"names": ["late"]}));
    let changed = [read, ("MemorySave", json!({"name": "late", "description": "late", "text": "z"}))];
    assert!(!go(&changed, vec![]).await.0[1].error);
    let file = walk(&p.dir.path().join("memory")).into_iter().find(|f| f.ends_with("late.md")).unwrap();
    assert!(std::fs::read_to_string(file).unwrap().contains("due:"), "a field of a missing plugin stays in the file");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
    all.flat_map(|p| if p.is_dir() { walk(&p) } else { vec![p] }).collect()
}

#[tokio::test]
async fn a_session_that_goes_over_another_takes_over_what_was_said_and_refused_and_leaves_nothing() {
    let p = Place::new();
    let write = ("Bash", json!({"command": "echo hi > a.txt"}));
    let mut agent = session::start(p.config(&[write.clone()], Adds::default())).await.unwrap();
    agent.say("Please keep it short, and make the file.", &mut |_| {}).await.unwrap();
    assert_eq!(p.user.count(), 1);
    drop(agent);
    let id = p.id();
    let look = ("Look", json!({"said": "keep it short"}));
    let own = ("Look", json!({"said": "learn from it"}));
    let mut c = p.config(&[look, own, write.clone()], Adds::default());
    c.over = Some(id.clone());
    let mut agent = session::start(c).await.unwrap().hears_first("The user said: learn from it.".into());
    agent.go_on(&mut |_| {}).await.unwrap();
    let all = results(&agent);
    assert!(all[0].text.starts_with("said Some(Some(0)), others false"), "{all:?}");
    assert!(all[1].text.starts_with("said Some(None)"), "a notice is not the user's word: {all:?}");
    assert!(all[2].error && p.user.asked.lock().unwrap()[1].effects.iter().any(|e| matches!(e, XEffect::RetryDeclined)));
    drop(agent);
    let list = p.store().list(&Which::default()).unwrap();
    assert!(list.len() == 1 && list[0].id == id);
    assert!(!format!("{:?}", p.store().talk(&id).unwrap()).contains("learn from it"));

    // It can be made to have few tools, and needs a store with that session.
    let mut c = p.config(&[], Adds::default());
    (c.over, c.tools) = (Some(id.clone()), Some(vec!["Read".into()]));
    p.sent.lock().unwrap().clear();
    let mut agent = session::start(c).await.unwrap().hears_first("go".into());
    agent.go_on(&mut |_| {}).await.unwrap();
    assert_eq!(p.sent.lock().unwrap()[0].1.lines().filter(|l| l.starts_with("Read ") || l.starts_with("Bash ")).count(), 1);
    let mut c = p.config(&[], Adds::default());
    (c.over, c.resume) = (Some(id.clone()), Some(id));
    assert!(session::start(c).await.is_err());
}
