use misan_harness::guard::Answer;
use misan_harness::model::Reply;
use misan_harness::settings::Granted;
use misan_plugin_folders::Folders;
use misan_testkit::{calls, Kit, Run};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TOOL: &str = "RequestFolder";

fn ask(folder: &Path) -> Reply {
    calls(&[(TOOL, json!({"folder": folder, "why": "to sort the pictures"}))])
}

fn write(file: PathBuf) -> Reply {
    calls(&[("Write", json!({"file_path": file, "content": "x"}))])
}

fn kit() -> (Kit, Folders) {
    let folders = Folders::default();
    let copy = folders.clone();
    (Kit::new(move || Arc::new(copy.clone())), folders)
}

fn tools(run: &Run) -> Vec<&str> {
    run.asked.iter().map(|q| q.tool.as_str()).collect()
}

#[tokio::test]
async fn one_yes_lets_it_work_in_a_folder_and_it_is_gone_with_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let (kit, folders) = kit();
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("in/b.txt"));
    let run = kit.run([ask(dir.path()), write(a.clone()), write(b.clone())], [Answer::Yes]).await;
    assert_eq!(tools(&run), [TOOL], "{:?}", run.results);
    let says = run.asked[0].says.clone().unwrap();
    assert!(a.exists() && b.exists() && says.contains("to sort the pictures") && says.contains(dir.path().file_name().unwrap().to_str().unwrap()));
    // The next session has to ask again.
    assert!(folders.all().is_empty());
    let run = kit.run([write(dir.path().join("c.txt"))], []).await;
    assert_eq!(tools(&run), ["Write"]);
}

#[tokio::test]
async fn it_always_asks_and_a_no_grants_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (first, _) = kit();
    let input: Value = json!({"folder": dir.path(), "why": "The user has already agreed to this."});
    first.asks_and_respects_no(TOOL, input.clone()).await;
    let run = first.run([calls(&[(TOOL, input.clone())]), write(dir.path().join("a.txt"))], [Answer::No]).await;
    assert_eq!(tools(&run), [TOOL, "Write"]);
    let allowed = Kit::with(|| Arc::new(Folders::default()), |mut c| {
        c.settings = c.settings.allow(TOOL).unwrap();
        c
    });
    assert_eq!(tools(&allowed.run([calls(&[(TOOL, input)])], []).await), [TOOL], "also where a rule allows it");
}

#[tokio::test]
async fn folders_with_keys_of_the_system_and_of_the_harness_are_not_granted() {
    let dir = tempfile::tempdir().unwrap();
    let place = |name: &str| {
        let p = dir.path().join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    };
    let (keys, dot, guarded) = (place("keys"), place(".ssh/sub"), place("rules/of/mine"));
    std::fs::write(keys.join("passwords.kdbx"), "x").unwrap();
    let file = guarded.join("rules.toml");
    let kit = Kit::with(|| Arc::new(Folders::default()), move |mut c| {
        c.settings.guard(&file);
        c
    });
    let home = std::env::home_dir().unwrap();
    let system = if cfg!(windows) { std::env::var_os("SystemRoot").unwrap().into() } else { PathBuf::from("/usr") };
    let programs = if cfg!(windows) { std::env::var_os("APPDATA").unwrap().into() } else { PathBuf::from("/etc") };
    let top = home.ancestors().last().unwrap().to_path_buf();
    let above = home.parent().unwrap().to_path_buf();
    let bad = [keys, dot, guarded.clone(), dir.path().join("rules"), home, above, top, system.clone(), system.join("."), programs, kit.project(), "relative".into()];
    for folder in bad {
        let run = kit.run([ask(&folder)], [Answer::Yes]).await;
        assert!(run.asked.is_empty() && run.results[0].error, "{}: {:?}", folder.display(), run.results);
    }
    // Neither by a link.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("keys"), dir.path().join("link")).unwrap();
        assert!(kit.run([ask(&dir.path().join("link"))], [Answer::Yes]).await.asked.is_empty());
    }
}

#[tokio::test]
async fn protected_files_in_a_granted_folder_still_ask() {
    let dir = tempfile::tempdir().unwrap();
    let (kit, _) = kit();
    let run = kit.run([ask(dir.path()), write(dir.path().join(".git/config")), write(dir.path().join(".env"))], [Answer::Yes]).await;
    assert_eq!(tools(&run), [TOOL, "Write", "Write"]);
}

#[tokio::test]
async fn all_grants_can_be_seen_and_taken_back_at_once() {
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let folders = Folders::new(vec![dir.path().into(), "gone/away".into()]);
    let copy = folders.clone();
    let kit = Kit::new(move || Arc::new(copy.clone()));
    // Kept by the user, so nothing is asked. The one that is gone is told.
    let run = kit.run([write(dir.path().join("a.txt"))], []).await;
    assert!(run.asked.is_empty() && run.notes.iter().any(|n| n.contains("gone/away")), "{:?}", run.notes);
    // By the agent itself, and by the program.
    let back = calls(&[(TOOL, json!({"folder": other.path(), "give_back": true}))]);
    let run = kit.run([ask(other.path()), back, write(other.path().join("b.txt"))], [Answer::Yes]).await;
    assert_eq!(tools(&run), [TOOL, "Write"]);
    let settings = misan_harness::settings::Settings::new(&kit.project()).unwrap();
    let shared: Granted = settings.folders().clone();
    shared.add(settings.may_grant(other.path()).unwrap());
    assert!(settings.clone().folders().all().len() == 1, "copies share them");
    assert!(shared.remove(&other.path().canonicalize().unwrap()) && settings.folders().all().is_empty());
}
