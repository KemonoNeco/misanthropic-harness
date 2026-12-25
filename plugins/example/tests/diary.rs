//! What an agent with a folder keeps there.

use misan_harness::session::Config;
use misan_plugin_example::diary::Diary;
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn a_diary_takes_the_place_of_the_soul_and_a_plan_comes_whole() {
    let dir = tempfile::tempdir().unwrap();
    let (agents, memory) = (dir.path().join("agents"), dir.path().join("memory"));
    std::fs::create_dir_all(agents.join("ada")).unwrap();
    std::fs::write(agents.join("ada/SOUL.md"), "You are calm.").unwrap();
    let change = move |mut c: Config| {
        (c.agents, c.agent) = (Some(agents.clone()), Some("ada".into()));
        (c.memory, c.shapes_self, c.utc_offset) = (Some(memory.clone()), true, Some(60));
        c
    };
    let kit = Kit::with(|| Arc::new(Diary), change);
    let plan = json!({"name": "aim", "description": "the aim", "text": "Ship the boat.", "kind": "plan"});
    let run = kit.run([calls(&[("WriteDiary", json!({"text": "We built a boat."})), ("MemorySave", plan)])], []).await;
    assert!(run.results.iter().all(|r| !r.error) && run.system.contains("You are calm."), "{:?}", run.results);
    let later = kit.run([], []).await;
    assert!(later.system.contains("# Your diary") && later.system.contains("We built a boat.") && !later.system.contains("You are calm."));
    assert!(later.notes.join("\n").contains("The plan aim:\nShip the boat."), "{:?}", later.notes);
}

#[tokio::test]
async fn without_a_folder_there_is_no_diary() {
    let run = Kit::new(|| Arc::new(Diary)).run([calls(&[("WriteDiary", json!({"text": "x"}))])], []).await;
    assert!(run.results[0].error);
}
