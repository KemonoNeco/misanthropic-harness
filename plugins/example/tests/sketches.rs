use misan_plugin_example::sketches::Sketches;
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn drafts_need_no_question_and_other_folders_still_do() {
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let folder = dir.path().to_path_buf();
    let kit = Kit::new(move || Arc::new(Sketches(folder.clone())));
    let write = |p: &std::path::Path| calls(&[("Write", json!({"file_path": p.join("a.txt"), "content": "x"}))]);
    let run = kit.run([write(dir.path()), write(other.path())], []).await;
    let last = calls(&[("Write", json!({"file_path": dir.path().join("final.txt"), "content": "x"}))]);
    let asked = kit.run([last], []).await.asked;
    assert!(asked[0].says.as_ref().unwrap().contains("marked as final"));
    assert!(dir.path().join("a.txt").exists() && !other.path().join("a.txt").exists() && run.asked.len() == 1);
}

#[tokio::test]
#[should_panic(expected = "may hold keys or passwords")]
async fn a_folder_with_keys_further_down_is_none_for_drafts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
    std::fs::write(dir.path().join("a/b/.env"), "x").unwrap();
    let folder = dir.path().to_path_buf();
    Kit::new(move || Arc::new(Sketches(folder.clone()))).run([], []).await;
}
