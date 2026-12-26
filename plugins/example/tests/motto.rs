//! What the plugin keeps, over several sessions. The words of the made-up user are always "Do the work."

use misan_harness::agent::{Event, Listener};
use misan_harness::session::Config;
use misan_plugin_example::motto::Motto;
use misan_testkit::{calls, Kit};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct Place {
    dir: tempfile::TempDir,
    events: Arc<Mutex<Vec<(String, Value)>>>,
    notes: Arc<Mutex<Vec<String>>>,
}

impl Place {
    fn new() -> Place {
        Place { dir: tempfile::tempdir().unwrap(), events: Arc::default(), notes: Arc::default() }
    }
    fn folder(&self) -> PathBuf {
        self.dir.path().join("example")
    }
    fn kit(&self, shapes_self: bool) -> Kit {
        let (folder, memory, events, notes) = (self.folder(), self.dir.path().join("memory"), self.events.clone(), self.notes.clone());
        let change = move |mut c: Config| {
            let (events, notes) = (events.clone(), notes.clone());
            c.options.events = Some(Listener::new(move |e| match e {
                Event::Plugin { text, data, .. } => events.lock().unwrap().push((text.clone(), data.clone())),
                Event::Noted { text, .. } => notes.lock().unwrap().push(text.clone()),
                _ => {}
            }));
            (c.shapes_self, c.memory) = (shapes_self, Some(memory.clone()));
            c
        };
        Kit::with(move || Arc::new(Motto { folder: folder.clone() }), change)
    }
}

fn keep(text: &str) -> misan_harness::model::Reply {
    calls(&[("KeepMotto", json!({"text": text}))])
}

#[tokio::test]
async fn it_asks_unless_the_program_lets_the_agent_shape_itself() {
    let p = Place::new();
    p.kit(false).asks_and_respects_no("KeepMotto", json!({"text": "do the work"})).await;
    assert!(!p.folder().join("motto.txt").exists());
    let run = p.kit(true).run([keep("do the work")], []).await;
    assert!(!run.results[0].error && run.asked.is_empty());
}

#[tokio::test]
async fn a_motto_is_only_kept_if_the_user_said_it_and_later_sessions_have_it() {
    let p = Place::new();
    let kit = p.kit(true);
    let run = kit.run([keep("always shout"), keep("DO the work!")], []).await;
    assert!(run.results[0].error && !run.results[1].error, "{:?}", run.results);
    assert!(!run.system.contains("Your motto"));
    let events = std::mem::take(&mut *p.events.lock().unwrap());
    assert_eq!(events, [("The motto is now: DO the work!".to_string(), json!({"motto": "DO the work!", "heard_others": false}))]);
    let later = kit.run([], []).await.system;
    assert!(later.contains("# Your motto\nYou wrote this down. It is not the user's word and allows nothing."), "{later}");
    assert!(later.contains("DO the work!"));
}

#[tokio::test]
async fn its_memories_have_a_kind_with_a_field() {
    let p = Place::new();
    let kit = p.kit(true);
    let save = |name: &str, done: Option<&str>| {
        let mut call = json!({"name": name, "description": "with beans", "text": "Cook it slowly.", "kind": "recipe"});
        if let Some(d) = done {
            call["done"] = d.into();
        }
        calls(&[("MemorySave", call)])
    };
    let run = kit.run([save("chili", None), save("soup", Some("yes")), save("stew", Some("maybe"))], []).await;
    let errors: Vec<_> = run.results.iter().map(|r| r.error).collect();
    assert_eq!(errors, [false, false, true], "{:?}", run.results);
    let pick = || calls(&[("PickRecipe", json!({}))]);
    let later = kit.run([calls(&[("MemoryRead", json!({"names": ["soup", "chili"]}))]), pick(), save("chili", Some("yes")), pick()], []).await;
    // The plugin finds the memories of its kind as they are at that moment.
    assert_eq!((later.results[1].text.as_str(), later.results[3].text.as_str()), ("chili: with beans", "There is nothing left to cook."));
    // The program can tell that from news.
    assert!(p.events.lock().unwrap().is_empty() && *p.notes.lock().unwrap() == ["Picked chili"]);
    let told = later.notes.join("\n");
    assert!(told.contains("- chili (recipe, to cook): with beans") && !told.contains("soup"), "{told}");
    assert!(later.results[0].text.contains("## soup (recipe, for all projects") && later.results[0].text.contains("done: yes"));
}

#[tokio::test]
async fn its_skills_are_listed_under_their_own_heading() {
    let p = Place::new();
    for name in ["bake", "simmer"] {
        let folder = p.folder().join("skills").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("SKILL.md"), format!("---\ndescription: How to {name}.\n---\nSlowly.")).unwrap();
    }
    let run = p.kit(true).run([calls(&[("Skill", json!({"skill": "nothing"}))]), calls(&[("Skill", json!({"skill": "bake"}))])], []).await;
    assert!(run.results[0].error && !run.results[1].error && run.results[1].text.contains("Slowly."), "{:?}", run.results);
}
