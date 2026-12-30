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
fn a_file_where_a_folder_was_keeps_nothing_else_from_coming_back() {
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = dir.path().canonicalize().unwrap();
    let (a, b) = (root.join("a.txt"), root.join("notes/b.txt"));
    std::fs::create_dir(root.join("notes")).unwrap();
    std::fs::write(&a, "a").unwrap();
    std::fs::write(&b, "b").unwrap();
    let store = Store::open(kept.path()).unwrap();
    let watched = store.watch("x", std::slice::from_ref(&root), never).unwrap();
    std::fs::write(&a, "a2").unwrap();
    std::fs::write(&b, "b2").unwrap();
    let step: Step = watched.done().unwrap().unwrap();
    std::fs::remove_dir_all(root.join("notes")).unwrap();
    std::fs::write(root.join("notes"), "by the user").unwrap();
    let back = store.back(step.id, None, false).unwrap();
    assert!(back.done == [a.clone()] && back.left[0].0 == b, "{:?} {:?}", back.done, back.left);
    assert_eq!((std::fs::read_to_string(&a).unwrap().as_str(), std::fs::read_to_string(root.join("notes")).unwrap().as_str()), ("a", "by the user"));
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
    assert!(run.results.iter().all(|r| !r.text.contains("from outside")), "it is not by others: {:?}", run.results);
    assert!(run.asked[0].says.as_ref().unwrap().contains("a.txt"));
    assert_eq!(std::fs::read_to_string(kit.project().join("a.txt")).unwrap(), "one\n");
    assert!(!kit.project().join("new").exists());
    // Kept files are not for the agent, since their names don't show what they hold.
    let file = undo.store().folder().join(step.id.to_string()).join("0");
    let command = json!({"command": format!("cat '{}'", display(&file))});
    let run = kit.run([calls(&[("Read", json!({"file_path": display(&file)}))]), calls(&[("Bash", command)])], [Answer::Yes, Answer::Yes]).await;
    assert!(run.asked.is_empty() && run.results.iter().all(|r| r.error && r.text.contains("for the user alone")), "{:?}", run.results);
}

#[tokio::test]
async fn a_search_from_above_leaves_out_the_old_states() {
    let kit_place = tempfile::tempdir().unwrap();
    let above = kit_place.path().canonicalize().unwrap();
    std::fs::write(above.join("plain.txt"), "KEY=SECRET").unwrap();
    let undo = Undo::new(&above.join("undo")).unwrap();
    let copy = undo.clone();
    let kit = Kit::new(move || Arc::new(copy.clone()));
    let env = kit.project().join(".env");
    kit.file(".env", "KEY=SECRET");
    undo.store().before("s", &[env]).unwrap();
    let grep = json!({"pattern": "KEY=", "path": display(&above), "output_mode": "content"});
    let glob = json!({"pattern": "**/*", "path": display(&above)});
    let run = kit.run([calls(&[("Grep", grep), ("Glob", glob)])], [Answer::Yes, Answer::Yes]).await;
    assert_eq!(run.results.len(), 2);
    for r in &run.results {
        assert!(r.text.contains("plain.txt") && !r.text.contains("/undo/") && r.text.contains("left out"), "{}", r.text);
    }
}

struct Rig(#[allow(dead_code)] tempfile::TempDir, tempfile::TempDir, PathBuf, Store);

fn rig() -> Rig {
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (root, store) = (dir.path().canonicalize().unwrap(), Store::open(kept.path()).unwrap());
    Rig(dir, kept, root, store)
}

impl Rig {
    /// A script that does this. Gives its step.
    fn script(&self, does: impl FnOnce(&Path)) -> Step {
        let watched = self.3.watch("A script", std::slice::from_ref(&self.2), never).unwrap();
        does(&self.2);
        watched.done().unwrap().unwrap()
    }
}

#[test]
fn a_name_that_only_changed_between_small_and_capital_letters_loses_no_file() {
    let r = rig();
    std::fs::create_dir(r.2.join("photos")).unwrap();
    for name in ["Holiday.JPG", "photos/1.jpg", "photos/2.jpg"] {
        std::fs::write(r.2.join(name), name).unwrap();
    }
    let before = all(&r.2);
    let step = r.script(|root| {
        std::fs::rename(root.join("Holiday.JPG"), root.join("holiday.jpg")).unwrap();
        std::fs::rename(root.join("photos"), root.join("Photos")).unwrap();
    });
    let between = all(&r.2);
    let back = r.3.back(step.id, None, false).unwrap();
    assert!(back.left.is_empty() && all(&r.2) == before, "{back:?} {:?}", all(&r.2).keys());
    // And that again.
    let undone = r.3.steps().unwrap().remove(0);
    assert!(r.3.back(undone.id, None, false).unwrap().left.is_empty() && all(&r.2) == between, "{:?}", all(&r.2).keys());
}

#[test]
fn large_files_that_only_have_a_second_name_do_not_push_out_older_steps() {
    let r = rig();
    std::fs::write(r.2.join("small.txt"), "s").unwrap();
    r.script(|root| std::fs::remove_file(root.join("small.txt")).unwrap());
    std::fs::File::create(r.2.join("video.mp4")).unwrap().set_len(600_000_000).unwrap();
    r.script(|root| std::fs::rename(root.join("video.mp4"), root.join("film.mp4")).unwrap());
    assert_eq!(Store::open(r.1.path()).unwrap().steps().unwrap().len(), 2);
    // Once it is deleted it takes room. The newest step stays anyway, and the one before, which has the same file.
    let last = r.script(|root| std::fs::remove_file(root.join("film.mp4")).unwrap());
    let left = Store::open(r.1.path()).unwrap().steps().unwrap();
    assert!(left.len() == 2 && left[0].id == last.id && left.iter().all(|s| s.changed()[0].ends_with("film.mp4")), "{left:?}");
}

#[test]
fn a_script_that_was_cut_off_pushes_out_no_older_steps() {
    let r = rig();
    std::fs::write(r.2.join("small.txt"), "s").unwrap();
    let first = r.script(|root| std::fs::remove_file(root.join("small.txt")).unwrap());
    std::fs::File::create(r.2.join("video.mp4")).unwrap().set_len(600_000_000).unwrap();
    let watched = r.3.watch("A script", std::slice::from_ref(&r.2), never).unwrap();
    drop(watched);
    let left = Store::open(r.1.path()).unwrap().steps().unwrap();
    assert!(left.iter().any(|s| s.id == first.id), "{left:?}");
}

/// How the script left it is not known then, but the old file is only in the store.
#[test]
fn a_large_file_that_the_user_replaced_after_a_cut_takes_room() {
    let r = rig();
    let video = r.2.join("video.mp4");
    let steps = [600_000_000, 700_000_000].map(|size| {
        std::fs::File::create(&video).unwrap().set_len(size).unwrap();
        let id = r.3.watch("A script", std::slice::from_ref(&r.2), never).unwrap().id();
        std::fs::write(r.2.join("new"), size.to_string()).unwrap();
        let until = std::time::SystemTime::now();
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::remove_file(&video).unwrap();
        std::fs::write(&video, "by the user").unwrap();
        r.3.cut_off(id).unwrap().unwrap().done_by(Some(until)).unwrap().unwrap().id
    });
    let left: Vec<_> = Store::open(r.1.path()).unwrap().steps().unwrap().iter().map(|s| s.id).collect();
    assert_eq!(left, steps[1..]);
}

#[test]
fn the_oldest_steps_go_once_there_is_too_much() {
    let r = rig();
    std::fs::write(r.2.join("a"), "0").unwrap();
    let steps = [1, 2, 3].map(|i| r.script(|root| std::fs::write(root.join("a"), i.to_string()).unwrap()));
    // As if this copy were a large one.
    let list = r.3.folder().join(steps[1].id.to_string()).join("step.json");
    let text = std::fs::read_to_string(&list).unwrap();
    let large = text.replacen("\"size\":1", "\"size\":600000000", 1);
    assert_ne!(text, large);
    std::fs::write(&list, large).unwrap();
    let left: Vec<_> = Store::open(r.1.path()).unwrap().steps().unwrap().iter().map(|s| s.id).collect();
    assert_eq!(left, [steps[2].id, steps[0].id]);
    assert!(!r.3.folder().join(steps[1].id.to_string()).exists());
}

#[test]
fn an_old_step_that_can_not_be_removed_holds_up_nothing() {
    let r = rig();
    std::fs::write(r.2.join("a"), "a").unwrap();
    let step = r.script(|root| std::fs::write(root.join("a"), "b").unwrap());
    // By its name an old step, which can't be removed as one, since it is no folder.
    std::fs::write(r.3.folder().join("1"), "").unwrap();
    std::fs::create_dir(r.3.folder().join("2")).unwrap();
    let store = Store::open(r.1.path()).unwrap();
    assert_eq!(store.steps().unwrap()[0].id, step.id);
    assert!(!r.3.folder().join("2").exists(), "others are still removed");
}

/// One whose files are in use at one start goes on at the next.
#[test]
fn a_step_that_is_only_gone_in_part_is_none_and_the_rest_goes_later() {
    let r = rig();
    std::fs::write(r.2.join("a"), "a").unwrap();
    let step = r.script(|root| std::fs::write(root.join("a"), "b").unwrap());
    let place = r.3.folder().join(step.id.to_string());
    std::fs::rename(place.join("step.json"), place.join("dropped.json")).unwrap();
    assert!(r.3.steps().unwrap().is_empty());
    let left = Store::open(r.1.path()).unwrap();
    assert!(!place.exists() && left.steps().unwrap().is_empty());
}

#[test]
fn after_a_cut_the_work_of_the_user_does_not_count_as_that_of_the_script() {
    let r = rig();
    let at = |name: &str| r.2.join(name);
    let write = |name: &str, text: &str| std::fs::write(at(name), text).unwrap();
    for name in ["by script", "moved", "both", "edited", "replaced", "gone"] {
        write(name, name);
    }
    let elsewhere = tempfile::tempdir().unwrap();
    for name in ["old", "old too"] {
        std::fs::write(elsewhere.path().join(name), "from elsewhere").unwrap();
    }
    let wait = || std::thread::sleep(std::time::Duration::from_millis(50));
    // With the same content as files that are in the folder: one that stays, and one that the script removes.
    for (name, like) in [("twin", "by script too"), ("twin of gone", "gone")] {
        write(like, "");
        wait();
        std::fs::write(elsewhere.path().join(name), "").unwrap();
        wait();
    }
    let id = r.3.watch("A script", std::slice::from_ref(&r.2), never).unwrap().id();
    wait();
    write("by script", "changed");
    write("both", "changed");
    write("new", "new");
    std::fs::rename(at("moved"), at("moved to")).unwrap();
    std::fs::remove_file(at("gone")).unwrap();
    wait();
    let until = std::time::SystemTime::now();
    wait();
    // Now the user, before the next start.
    write("both", "and by the user");
    write("edited", "by the user");
    std::fs::create_dir(at("theirs")).unwrap();
    write("theirs/a", "by the user");
    write("their file", "by the user");
    let bring = |name: &str, to: &str| std::fs::rename(elsewhere.path().join(name), at(to)).unwrap();
    bring("old", "replaced");
    bring("old too", "brought");
    bring("twin", "their twin");
    bring("twin of gone", "their twin of gone");
    let step = r.3.cut_off(id).unwrap().unwrap().done_by(Some(until)).unwrap().unwrap();
    let names: Vec<_> = step.changed().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(!names.iter().any(|n| n == "theirs" || n == "a" || n == "their file"), "{names:?}");
    let back = r.3.back(id, None, false).unwrap();
    let left: Vec<_> = back.left.iter().map(|(p, _)| p.clone()).collect();
    assert_eq!(left, ["both", "brought", "edited", "replaced", "their twin", "their twin of gone"].map(at), "{back:?}");
    let read = |name: &str| std::fs::read_to_string(at(name)).unwrap_or_default();
    for (name, text) in [("both", "and by the user"), ("edited", "by the user"), ("theirs/a", "by the user"), ("their file", "by the user"),
        ("replaced", "from elsewhere"), ("brought", "from elsewhere"), ("by script", "by script"), ("moved", "moved"), ("gone", "")] {
        assert_eq!(read(name), text, "{name}");
    }
    assert!(!at("new").exists() && !at("moved to").exists() && at("gone").exists());
}

#[test]
fn what_is_written_into_a_large_file_later_does_not_pass_for_its_old_state() {
    let r = rig();
    let (a, b) = (r.2.join("data.csv"), r.2.join("sorted.csv"));
    std::fs::write(&a, vec![b'o'; 1_500_000]).unwrap();
    let step = r.script(|_| std::fs::rename(&a, &b).unwrap());
    // By a tool, which has it copied first.
    let noted = r.3.before("s", std::slice::from_ref(&b)).unwrap();
    std::fs::write(&b, "EDITED").unwrap();
    r.3.after("s", &noted).unwrap();
    assert_eq!(r.3.back(step.id, Some(&a), false).unwrap().done, [a.clone()]);
    assert_eq!(std::fs::read(&a).unwrap(), vec![b'o'; 1_500_000]);
    // By a program that nobody knows of.
    let step = r.script(|_| std::fs::rename(&a, r.2.join("other.csv")).unwrap());
    std::fs::write(r.2.join("other.csv"), "EDITED").unwrap();
    let back = r.3.back(step.id, Some(&a), true).unwrap();
    assert!(back.done.is_empty() && back.left[0].1.contains("old content is gone"), "{back:?}");
}

#[test]
fn agents_that_work_at_the_same_time_keep_the_undo_of_each_other() {
    let r = rig();
    let (a, b) = (r.2.join("a"), r.2.join("b"));
    std::fs::write(&a, "a").unwrap();
    std::fs::write(&b, "b").unwrap();
    let before = all(&r.2);
    r.3.next("s", "both");
    let (one, two) = (r.3.before("s", std::slice::from_ref(&a)).unwrap(), r.3.before("s", std::slice::from_ref(&b)).unwrap());
    std::fs::write(&a, "a2").unwrap();
    r.3.after("s", &one).unwrap();
    // The user writes while the second still works.
    r.3.next("s", "later");
    std::fs::write(&b, "b2").unwrap();
    r.3.after("s", &two).unwrap();
    let step = r.3.steps().unwrap().remove(0);
    assert_eq!((step.what.as_str(), step.changed().len()), ("both", 2));
    assert!(r.3.back(step.id, None, false).unwrap().left.is_empty() && all(&r.2) == before);
}

#[cfg(windows)]
#[test]
fn a_file_that_can_not_be_read_or_has_a_long_name_holds_up_nothing() {
    use std::os::windows::fs::OpenOptionsExt;
    let r = rig();
    let long = r.2.join("n".repeat(250));
    std::fs::write(&long, "long").unwrap();
    std::fs::write(r.2.join("a"), "a").unwrap();
    std::fs::write(r.2.join("same"), "same").unwrap();
    let mut held = vec![];
    let step = r.script(|root| {
        std::fs::remove_file(root.join("a")).unwrap();
        std::fs::remove_file(&long).unwrap();
        let mut alone = std::fs::OpenOptions::new();
        alone.read(true).share_mode(0);
        held.push(alone.open(root.join("same")).unwrap());
        held.push(alone.write(true).create_new(true).open(root.join("load.part")).unwrap());
    });
    assert_eq!(step.changed().len(), 3, "{:?}", step.changed());
    let back = r.3.back(step.id, None, false).unwrap();
    // The one that is in use stays until it is not.
    assert!(back.done.len() == 2 && back.left.len() == 1 && long.exists() && r.2.join("a").exists(), "{back:?}");
}

#[tokio::test]
async fn one_file_can_be_put_back_and_one_that_changed_since() {
    let kept = tempfile::tempdir().unwrap();
    let undo = Undo::new(kept.path()).unwrap();
    let copy = undo.clone();
    let kit = Kit::new(move || Arc::new(copy.clone()));
    let write = |name: &str| ("Write", json!({"file_path": name, "content": "new"}));
    kit.run([calls(&[write("a.txt"), write("b.txt")])], []).await;
    std::fs::write(kit.project().join("a.txt"), "mine").unwrap();
    let id = undo.store().steps().unwrap()[0].id;
    let back = |more: serde_json::Value| {
        let mut input = json!({"step": id});
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        calls(&[("PutBack", input)])
    };
    let run = kit.run([back(json!({"file": "a.txt"})), back(json!({"file": "a.txt", "also_changed": true})), back(json!({"file": "c.txt"}))], [Answer::Yes, Answer::Yes]).await;
    assert!(run.results[0].text.contains("changed since") && run.asked[1].says.as_ref().unwrap().contains("taken away"), "{:?}", run.results);
    assert!(run.results[2].text.contains("changed no file") && run.asked.len() == 2);
    assert!(!kit.project().join("a.txt").exists() && kit.project().join("b.txt").exists());
}

/// On Windows both names lead to the same file, so putting one back would replace the other.
#[cfg(windows)]
#[test]
fn work_under_a_name_that_differs_only_in_case_is_not_replaced() {
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = dir.path().canonicalize().unwrap();
    let store = Store::open(kept.path()).unwrap();
    let is = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
    for name in ["Notes.txt", "Report.txt"] {
        std::fs::write(root.join(name), "old").unwrap();
    }
    std::fs::create_dir(root.join("photos")).unwrap();
    for name in ["photos/a.txt", "photos/b.txt"] {
        std::fs::write(root.join(name), "old").unwrap();
    }
    let watched = store.watch("renaming", std::slice::from_ref(&root), never).unwrap();
    std::fs::rename(root.join("Notes.txt"), root.join("notes.txt")).unwrap();
    std::fs::rename(root.join("photos"), root.join("Photos")).unwrap();
    std::fs::remove_file(root.join("Report.txt")).unwrap();
    let step = watched.done().unwrap().unwrap();
    std::fs::write(root.join("notes.txt"), "my work").unwrap();
    std::fs::write(root.join("report.txt"), "my report").unwrap();
    std::fs::write(root.join("Photos/a.txt"), "my photo").unwrap();
    // Not even if what was changed since may go: nobody said which of the two names is meant.
    for force in [false, true] {
        let back = store.back(step.id, Some(&root.join("Report.txt")), force).unwrap();
        assert!(back.done.is_empty() && back.left[0].1.contains("upper and lower case") && is("report.txt") == "my report", "{back:?}");
    }
    let back = store.back(step.id, None, false).unwrap();
    assert_eq!((is("notes.txt"), is("report.txt"), is("Photos/a.txt")), ("my work".into(), "my report".into(), "my photo".into()), "{back:?}");
    assert!(back.done.contains(&root.join("photos/b.txt")) && is("photos/b.txt") == "old");
    assert!(!back.done.contains(&root.join("photos")) && !back.done.contains(&root.join("Notes.txt")), "{back:?}");
}

#[test]
fn what_someone_else_made_or_moved_is_not_taken_away_and_what_was_taken_is_kept() {
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("app")).unwrap();
    std::fs::write(root.join("app/.env"), "KEY=1").unwrap();
    let store = Store::open(kept.path()).unwrap();
    let stays = |p: &Path| p.file_name().is_some_and(|n| n == ".env" || n == ".git");
    let start = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    let watched = store.watch("a script", std::slice::from_ref(&root), stays).unwrap();
    std::fs::rename(root.join("app"), root.join("app2")).unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    let (taken, left) = watched.take(stays, Some(start));
    assert!(taken.is_empty() && left.len() == 2, "{taken:?} {left:?}");
    assert!(root.join("app2/.env").exists() && root.join(".git").exists());
    let (taken, left) = watched.take(stays, None);
    assert!(taken.len() == 1 && taken[0].0.ends_with(".git") && left.len() == 1, "{taken:?} {left:?}");
    // If the program ends there and goes on with it later, that replaces nothing.
    let first = taken[0].1.clone();
    std::fs::create_dir(root.join(".git")).unwrap();
    let again = store.cut_off(watched.id()).unwrap().unwrap().take(stays, None).0;
    assert!(first.exists() && again[0].1.exists() && again[0].1 != first, "{again:?}");
    // Long after that, only what was taken away is still there.
    let old = kept.path().join("1000");
    std::fs::create_dir_all(old.join("taken/0")).unwrap();
    std::fs::write(old.join("taken/0/.env"), "KEY=MINE").unwrap();
    std::fs::write(old.join("0"), "x").unwrap();
    Store::open(kept.path()).unwrap();
    assert!(old.join("taken/0/.env").exists() && !old.join("0").exists());
}

#[tokio::test]
async fn a_session_apart_knows_only_its_own_steps() {
    let kept = tempfile::tempdir().unwrap();
    let undo = Undo::new(kept.path()).unwrap();
    let file = kept.path().parent().unwrap().join(format!("misan-apart-{}", std::process::id()));
    std::fs::write(&file, "a").unwrap();
    let store = undo.store();
    store.next("other", "SECRETLINE Alice earns 9000");
    let noted = store.before("other", std::slice::from_ref(&file)).unwrap();
    std::fs::write(&file, "b").unwrap();
    store.after("other", &noted).unwrap();
    std::fs::remove_file(&file).unwrap();
    let id = store.steps().unwrap()[0].id;
    let ask = || [calls(&[("PutBack", json!({})), ("PutBack", json!({"step": id}))])];
    let all = { let u = undo.clone(); Kit::new(move || Arc::new(u.clone())) }.run(ask(), [Answer::No]).await;
    assert!(all.results[0].text.contains("SECRETLINE"), "{:?}", all.results[0].text);
    let own = Kit::new(move || Arc::new(undo.clone().apart())).run(ask(), []).await;
    assert!(own.results[0].text.contains("Nothing to put back") && own.results[1].text.contains("There is no step"), "{:?}", own.results[1].text);
}

/// Git in a folder. What it says, or nothing if it failed.
fn git(folder: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).current_dir(folder).env("GIT_CEILING_DIRECTORIES", folder.parent()?).output().unwrap();
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().into())
}

fn write(file: PathBuf, text: &str) -> misan_harness::model::Reply {
    calls(&[("Write", json!({"file_path": file, "content": text}))])
}

fn bash(command: String) -> misan_harness::model::Reply {
    calls(&[("Bash", json!({"command": command}))])
}

/// A kit with Git for new folders, where `own` is a place of the agent.
fn with_git(kept: &Path, own: Vec<PathBuf>, granted: Vec<PathBuf>) -> Kit {
    let undo = Undo::new(kept).unwrap().with_git(own);
    Kit::with(move || Arc::new(undo.clone()), move |c| {
        granted.iter().for_each(|g| c.settings.folders().add(g.canonicalize().unwrap()));
        c
    })
}

#[tokio::test]
async fn a_folder_that_the_agent_makes_gets_git_and_changes_there_can_be_undone() {
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kit = with_git(kept.path(), vec![], vec![]);
    let new = dir.path().join("new");
    let run = kit.run([write(new.join("src/a.txt"), "one\r\n"), write(new.join("b.txt"), "two")], vec![Answer::Yes; 2]).await;
    let told = run.notes.iter().filter(|n| n.contains("got Git with a first commit")).count();
    assert_eq!(told, 1, "{:?}", run.notes);
    assert_eq!(git(&new, &["log", "--format=%an"]).as_deref(), Some("misanthropic"));
    assert_eq!(git(&new, &["ls-files"]).as_deref(), Some("src/a.txt"));
    // Whatever changes it, the first state comes back to the byte.
    std::fs::write(new.join("src/a.txt"), "broken").unwrap();
    git(&new, &["checkout", "--", "."]).unwrap();
    assert_eq!(std::fs::read(new.join("src/a.txt")).unwrap(), b"one\r\n");
    // The files can still be put back in the other way.
    let step = kept_steps(kept.path()).remove(0);
    let run = kit.run([calls(&[("PutBack", json!({"step": step}))])], [Answer::Yes]).await;
    assert!(!run.results[0].error && !new.join("src/a.txt").exists() && !new.join("b.txt").exists(), "{:?}", run.results);
}

fn kept_steps(kept: &Path) -> Vec<u64> {
    Store::open(kept).unwrap().steps().unwrap().iter().map(|s| s.id).collect()
}

#[tokio::test]
async fn a_folder_from_a_command_gets_git_if_the_command_did_nothing_else() {
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(dir.path().join("mine.txt"), "x").unwrap();
    let kit = with_git(kept.path(), vec![], vec![]);
    let at = |name: &str| misan_harness::settings::display(&dir.path().join(name));
    let all = [bash(format!("mkdir \"{}\"", at("one"))), bash(format!("mkdir \"{}\" && mv \"{}\" \"{0}\"", at("two"), at("mine.txt")))];
    let run = kit.run(all, vec![Answer::Yes; 2]).await;
    assert!(dir.path().join("two/mine.txt").exists(), "{:?}", run.results);
    assert_eq!(git(&dir.path().join("one"), &["rev-list", "--count", "HEAD"]).as_deref(), Some("1"));
    assert!(!dir.path().join("two/.git").exists(), "files of the user are in it");
}

#[tokio::test]
async fn without_git_the_folder_is_made_all_the_same() {
    // Git is looked for in the path of the whole program, so this test runs itself again without one.
    const AGAIN: &str = "MISAN_TEST_WITHOUT_GIT";
    if std::env::var_os(AGAIN).is_none() {
        let name = "without_git_the_folder_is_made_all_the_same";
        let empty = tempfile::tempdir().unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", name]).env(AGAIN, "1").env("PATH", empty.path()).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        return;
    }
    assert!(std::process::Command::new("git").arg("--version").output().is_err(), "Git is still there");
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let new = dir.path().join("new");
    let run = with_git(kept.path(), vec![], vec![]).run([write(new.join("a.txt"), "one")], [Answer::Yes]).await;
    assert!(!run.results[0].error && new.join("a.txt").exists() && !new.join(".git").exists(), "{:?}", run.results);
    assert!(run.notes.iter().all(|n| !n.contains("got Git")), "{:?}", run.notes);
}

#[tokio::test]
async fn no_folder_of_the_user_gets_git() {
    let (dir, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let at = |name: &str| dir.path().join(name);
    for name in ["theirs", "granted", "repository", "own"] {
        std::fs::create_dir(at(name)).unwrap();
    }
    git(&at("repository"), &["init"]).unwrap();
    let kit = with_git(kept.path(), vec![at("own")], vec![at("granted")]);
    let made = [
        write(at("theirs/a.txt"), "a"),
        write(at("granted/sub/a.txt"), "a"),
        write(at("repository/sub/a.txt"), "a"),
        write(at(".hidden/a.txt"), "a"),
        write(at("own/new/a.txt"), "a"),
        calls(&[("Write", json!({"file_path": "src/a.txt", "content": "a"}))]),
    ];
    let run = kit.run(made, vec![Answer::Yes; 6]).await;
    assert!(run.results[..5].iter().all(|r| !r.error), "{:?}", run.results);
    for none in ["theirs", "granted", "granted/sub", "repository/sub", ".hidden", "own", ""] {
        assert!(!at(none).join(".git").exists(), "{none}");
    }
    assert!(at("own/new/.git").is_dir());
    assert!(!kit.project().join("src/.git").exists());
    // A no makes no folder, and without the switch there is no Git.
    kit.run([write(at("declined/a.txt"), "a")], [Answer::No]).await;
    assert!(!at("declined").exists());
    let undo = Undo::new(kept.path()).unwrap();
    Kit::new(move || Arc::new(undo.clone())).run([write(at("plain/a.txt"), "a")], [Answer::Yes]).await;
    assert!(at("plain/a.txt").exists() && !at("plain/.git").exists());
}
