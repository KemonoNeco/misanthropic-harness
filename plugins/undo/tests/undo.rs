use misan_harness::guard::Answer;
use misan_harness::settings::display;
use misan_plugin_undo::{Kept, Step, Store, Undo};
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Every file and folder, with its content and time.
fn all(folder: &Path) -> BTreeMap<PathBuf, Option<(Vec<u8>, std::time::SystemTime)>> {
    let (mut found, mut left) = (BTreeMap::new(), vec![folder.to_path_buf()]);
    while let Some(dir) = left.pop() {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                left.push(p.clone());
                found.insert(p, None);
            } else {
                let content = (std::fs::read(&p).unwrap(), p.metadata().unwrap().modified().unwrap());
                found.insert(p, Some(content));
            }
        }
    }
    found
}

fn never(_: &Path) -> bool {
    false
}

#[test]
fn a_hundred_moves_changes_and_deletions_are_undone_to_the_byte_and_again() {
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = dir.path().canonicalize().unwrap();
    for i in 0..120 {
        let folder = root.join(format!("f{}", i % 7));
        std::fs::create_dir_all(folder.join("empty")).unwrap();
        // Each tenth is too large to copy.
        std::fs::write(folder.join(format!("{i}.bin")), vec![i as u8; if i % 10 == 0 { 1_500_000 } else { 10 + i }]).unwrap();
    }
    let before = all(&root);
    let store = Store::open(kept.path()).unwrap();
    let watched = store.watch("sorting", std::slice::from_ref(&root), never).unwrap();
    assert_eq!(watched.files().filter(|f| f.1 == Kept::Linked).count(), 12);
    for i in 0..100 {
        let file = root.join(format!("f{}/{i}.bin", i % 7));
        match i % 4 {
            0 => {
                let to = root.join(format!("sorted/{}", i % 3));
                std::fs::create_dir_all(&to).unwrap();
                std::fs::rename(&file, to.join(format!("{i}.bin"))).unwrap();
            }
            1 if i % 10 != 0 => std::fs::write(&file, "changed").unwrap(),
            2 => std::fs::remove_file(&file).unwrap(),
            _ => std::fs::rename(&file, file.with_extension("old")).unwrap(),
        }
    }
    std::fs::remove_dir(root.join("f1/empty")).unwrap();
    // A folder in the place of a file, and the other way round.
    std::fs::remove_file(root.join("f3/101.bin")).unwrap();
    std::fs::create_dir(root.join("f3/101.bin")).unwrap();
    std::fs::write(root.join("f3/101.bin/x"), "x").unwrap();
    std::fs::remove_dir(root.join("f2/empty")).unwrap();
    std::fs::write(root.join("f2/empty"), "x").unwrap();
    let after = all(&root);
    let step = watched.done().unwrap().unwrap();
    let back = store.back(step.id, None, false).unwrap();
    assert!(back.left.is_empty(), "{:?}", back.left);
    assert!(all(&root) == before, "not as before");
    // The undo is a step too.
    let undo = store.steps().unwrap().remove(0);
    assert!(undo.what.starts_with("Undo") && store.back(undo.id, None, false).unwrap().left.is_empty());
    let content = |all: BTreeMap<PathBuf, Option<(Vec<u8>, _)>>| all.into_iter().map(|(p, c)| (p, c.map(|c| c.0))).collect::<Vec<_>>();
    assert!(content(all(&root)) == content(after), "the undo was not undone");
}

#[test]
fn what_was_changed_since_stays_unless_the_user_wants_it() {
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = dir.path().canonicalize().unwrap();
    let (a, b) = (root.join("a.txt"), root.join("b.txt"));
    std::fs::write(&a, "a").unwrap();
    std::fs::write(&b, "b").unwrap();
    let store = Store::open(kept.path()).unwrap();
    let watched = store.watch("x", std::slice::from_ref(&root), never).unwrap();
    std::fs::write(&a, "a2").unwrap();
    std::fs::write(&b, "b2").unwrap();
    let step: Step = watched.done().unwrap().unwrap();
    std::fs::write(&b, "by the user").unwrap();
    let back = store.back(step.id, None, false).unwrap();
    assert!(back.done == [a.clone()] && back.left[0].0 == b && back.left[0].1.contains("changed since"));
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "by the user");
    // One file alone, although it was changed.
    assert_eq!(store.back(step.id, Some(&b), true).unwrap().done, [b.clone()]);
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "b");
}

#[test]
fn nothing_is_kept_of_a_script_that_changed_nothing_or_of_a_folder_that_is_too_large() {
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("a"), "a").unwrap();
    let store = Store::open(kept.path()).unwrap();
    assert!(store.watch("x", std::slice::from_ref(&root), never).unwrap().done().unwrap().is_none());
    for i in 0..210 {
        // Up to this size each is copied, and together it is too much.
        std::fs::File::create(root.join(i.to_string())).unwrap().set_len(1_000_000).unwrap();
    }
    let Err(e) = store.watch("x", &[root], never) else { panic!("it was kept") };
    assert!(e.to_string().contains("smaller folder"));
    assert_eq!(std::fs::read_dir(store.folder()).unwrap().count(), 0);
}

#[tokio::test]
async fn all_that_was_changed_after_one_message_comes_back_when_the_user_says_so() {
    let kept = tempfile::tempdir().unwrap();
    let undo = Undo::new(&kept.path().join("undo")).unwrap();
    let copy = undo.clone();
    let kit = Kit::new(move || Arc::new(copy.clone()));
    kit.file("a.txt", "one\n");
    let a = kit.project().join("a.txt");
    let made = kit.project().join("new/deep/b.txt");
    let edit = calls(&[("Edit", json!({"file_path": a, "old_string": "one", "new_string": "two"}))]);
    let write = calls(&[("Write", json!({"file_path": made, "content": "b"}))]);
    let read = || calls(&[("Read", json!({"file_path": kit.project().join("a.txt")}))]);
    let run = kit.run([read(), edit, write], []).await;
    assert!(run.results.iter().all(|r| !r.error), "{:?}", run.results);
    assert!(made.exists());
    let step = undo.store().steps().unwrap().remove(0);
    assert_eq!(step.changed().len(), 4, "two files and two folders");
    let put = json!({"step": step.id});
    kit.asks_and_respects_no("PutBack", put.clone()).await;
    let run = kit.run([calls(&[("PutBack", json!({}))]), calls(&[("PutBack", put)])], [Answer::Yes]).await;
    assert!(run.results[0].text.contains(&step.id.to_string()) && run.results[1].text.contains("Put back: 4"), "{:?}", run.results);
    assert!(run.asked[0].says.as_ref().unwrap().contains("a.txt"));
    assert_eq!(std::fs::read_to_string(kit.project().join("a.txt")).unwrap(), "one\n");
    assert!(!kit.project().join("new").exists());
    // Kept files are not for the agent, since their names don't show what they hold.
    let file = undo.store().folder().join(step.id.to_string()).join("0");
    let command = json!({"command": format!("cat '{}'", display(&file))});
    let run = kit.run([calls(&[("Read", json!({"file_path": display(&file)}))]), calls(&[("Bash", command)])], [Answer::Yes, Answer::Yes]).await;
    assert!(run.asked.is_empty() && run.results.iter().all(|r| r.error && r.text.contains("for the user alone")), "{:?}", run.results);
}
