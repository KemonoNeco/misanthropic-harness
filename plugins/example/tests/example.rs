//! Runs the plugin in a real session, with a model that gives prepared replies.

use misan_plugin_example::Example;
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::sync::Arc;

fn kit() -> Kit {
    Kit::new(|| Arc::new(Example))
}

#[tokio::test]
async fn the_tool_counts_lines_and_the_prompt_mentions_it() {
    let kit = kit();
    kit.file("a.txt", "one\ntwo\nthree\n");
    let run = kit.run([calls(&[("CountLines", json!({"file_path": "a.txt"}))])], []).await;
    assert_eq!((run.results[0].text.as_str(), run.results[0].error), ("3", false));
    assert!(run.system.contains("CountLines"), "{}", run.system);
}

#[tokio::test]
async fn the_guard_asks_before_the_tool_opens_a_file_with_keys() {
    let kit = kit();
    kit.file(".env", "KEY=1\n");
    kit.asks_and_respects_no("CountLines", json!({"file_path": ".env"})).await;
}

#[tokio::test]
async fn lock_files_are_not_edited_by_hand_but_other_files_are() {
    let kit = kit();
    let write = |name: &str| ("Write", json!({"file_path": name, "content": "x"}));
    let run = kit.run([calls(&[write("Cargo.lock"), write("Cargo.LOCK"), write("a.txt")])], []).await;
    for refused in &run.results[..2] {
        assert!(refused.text.contains("The plugin example refused"), "{}", refused.text);
    }
    assert!(!run.results[2].error, "{}", run.results[2].text);
    assert!(!kit.project().join("Cargo.lock").exists() && !kit.project().join("Cargo.LOCK").exists());
}
