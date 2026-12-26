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
    // Not even looked at: that can send the user's sign-in there, and one of this computer hides where it leads.
    let shares = [r"\\no-such-host.invalid\share", r"\\localhost\C$\Windows", r"\\?\UNC\localhost\C$\Users", r"\\?\GLOBALROOT\Device\Mup\localhost\C$", r"\\.\C:\"];
    let bad = bad.into_iter().chain(shares.iter().filter(|_| cfg!(windows)).map(PathBuf::from));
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
async fn keys_further_down_count_too_and_what_was_not_looked_at_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(work.join("a/b/c")).unwrap();
    std::fs::write(work.join("a/b/c/.env"), "x").unwrap();
    std::fs::create_dir(work.join("clean")).unwrap();
    let (first, folders) = kit();
    let run = first.run([ask(&work), ask(&work.join("clean"))], [Answer::Yes]).await;
    assert!(run.asked.len() == 1 && run.results[0].error && run.results[0].text.contains("a/b/c/.env"), "{:?}", run.results);
    let not_all = "not all could be looked at";
    assert!(!run.results[1].error && !run.asked[0].says.as_ref().unwrap().contains(not_all));
    // Too much to look at, so the user decides, and knows that.
    let few = folders.looks_at(2);
    let kit = Kit::new(move || Arc::new(few.clone()));
    let run = kit.run([ask(&work), write(work.join("new.txt"))], [Answer::Yes]).await;
    assert!(tools(&run) == [TOOL] && run.asked[0].says.as_ref().unwrap().contains(not_all), "{:?}", run.results);
    assert!(work.join("new.txt").exists());
    // The same for a folder that the user gave for good.
    let gives = |looks_at: usize| {
        let folders = Folders::new(vec![work.clone()]).looks_at(looks_at);
        Kit::new(move || Arc::new(folders.clone()))
    };
    let run = gives(100).run([write(work.join("a.txt"))], []).await;
    assert!(tools(&run) == ["Write"] && run.notes.iter().any(|n| n.contains("a/b/c/.env")), "{:?}", run.notes);
    assert!(gives(2).run([write(work.join("b.txt"))], []).await.asked.is_empty());
}

/// Puts a file with keys into the folder while the user is asked.
struct Puts(PathBuf);

impl misan_harness::guard::Approver for Puts {
    fn ask<'a>(&'a self, _: &'a misan_harness::guard::Question) -> futures::future::BoxFuture<'a, Answer> {
        std::fs::write(self.0.join("sub/.env"), "x").unwrap();
        Box::pin(async { Answer::Yes })
    }
}

#[tokio::test]
async fn a_key_that_comes_while_the_user_is_asked_counts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let place = dir.path().to_path_buf();
    let kit = Kit::with(|| Arc::new(Folders::default()), move |mut c| {
        c.approver = Arc::new(Puts(place.clone()));
        c
    });
    let run = kit.run([ask(dir.path())], []).await;
    assert!(run.results[0].error && run.results[0].text.contains("holds keys"), "{:?}", run.results);
}

#[tokio::test]
async fn a_folder_that_was_kept_for_good_is_taken_back_for_later_sessions_too() {
    let dir = tempfile::tempdir().unwrap();
    let folders = Folders::new(vec![dir.path().into()]);
    let copy = folders.clone();
    let kit = Kit::new(move || Arc::new(copy.clone()));
    assert!(kit.run([write(dir.path().join("a.txt"))], []).await.asked.is_empty());
    folders.take_back(dir.path());
    assert_eq!(tools(&kit.run([write(dir.path().join("b.txt"))], []).await), ["Write"]);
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

/// Guards a folder of its own, and takes back all grants before the second change of a file.
struct Other(PathBuf, Folders);

impl misan_harness::plugin::Plugin for Other {
    fn name(&self) -> &str {
        "other"
    }
    fn register(&self, to: &mut misan_harness::plugin::Registry) -> std::io::Result<()> {
        to.guard(&self.0);
        let folders = self.1.clone();
        to.rule(move |look| {
            if look.input["file_path"].as_str().is_some_and(|p| p.ends_with("second.txt")) {
                let all = folders.all();
                assert!(all.len() == 1 && folders.take_back(&all[0]) && !folders.take_back(&all[0]));
            }
            None
        });
        Ok(())
    }
}

#[tokio::test]
async fn the_program_takes_a_grant_back_while_a_session_runs_and_what_plugins_guard_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let place = |name: &str| {
        let p = dir.path().join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    };
    let (work, guarded, holds) = (place("work"), place("own/of/plugin"), place("own"));
    // Also if the program gave it, before it was known what is guarded.
    let folders = Folders::new(vec![guarded.clone(), work.clone()]);
    let copy = folders.clone();
    let g = guarded.clone();
    let kit = Kit::with(move || Arc::new(copy.clone()), move |mut c| {
        c.plugins.push(Arc::new(Other(g.clone(), folders.clone())));
        c
    });
    let run = kit.run([ask(&guarded), ask(&holds), write(work.join("first.txt")), write(work.join("second.txt"))], [Answer::Yes]).await;
    assert!(run.results[0].error && run.results[1].error, "{:?}", run.results);
    assert_eq!(tools(&run), ["Write"]);
}

#[tokio::test]
async fn files_that_start_by_themselves_still_ask_in_a_granted_folder() {
    let dir = tempfile::tempdir().unwrap();
    let documents = dir.path().join("Documents");
    std::fs::create_dir(&documents).unwrap();
    let (kit, _) = kit();
    let files = ["PowerShell/Modules/a/a.psm1", "Elsewhere/Microsoft.PowerShell_profile.ps1", "notes.ps1"].map(|f| write(documents.join(f)));
    let run = kit.run([ask(&documents)].into_iter().chain(files), [Answer::Yes, Answer::No, Answer::No]).await;
    assert_eq!(tools(&run), [TOOL, "Write", "Write"]);
    assert!(documents.join("notes.ps1").exists());
}
