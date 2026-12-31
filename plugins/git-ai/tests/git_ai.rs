//! What git-ai hears of the work of an agent, by a stand-in that writes down what it was told, and once by the real one where it is installed.

use misan_harness::guard::Answer;
use misan_harness::model::Reply;
use misan_plugin_git_ai::GitAi;
use misan_testkit::{calls, Kit};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

fn git(at: &Path, args: &[&str]) -> String {
    let own = ["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgSign=false"];
    let out = Command::new("git").args(own).args(args).current_dir(at).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().into()
}

fn bash(command: &str) -> Reply {
    calls(&[("Bash", json!({"command": command}))])
}

fn write(file: &str, text: &str) -> Reply {
    calls(&[("Write", json!({"file_path": file, "content": text}))])
}

#[cfg(unix)]
mod stand_in {
    use super::*;
    use std::path::PathBuf;

    /// A program that writes down each line that it is told, and then does this.
    fn program(dir: &Path, then: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let file = dir.join("git-ai");
        let log = dir.join("told");
        std::fs::write(&file, format!("#!/bin/sh\necho \"$@\" >> '{0}'\ncat >> '{0}'\necho >> '{0}'\n{then}\n", log.display())).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    /// What it was told: who, the files by their names, and the whole.
    fn told(dir: &Path) -> Vec<(String, Vec<String>, Value)> {
        let text = std::fs::read_to_string(dir.join("told")).unwrap_or_default();
        let _ = std::fs::remove_file(dir.join("told"));
        let lines: Vec<_> = text.lines().filter(|l| !l.is_empty()).collect();
        let one = |l: &[&str]| {
            assert_eq!(l[0], "checkpoint agent-v1 --hook-input stdin");
            let v: Value = serde_json::from_str(l[1]).unwrap();
            let files = v.get("edited_filepaths").or(v.get("will_edit_filepaths")).unwrap().as_array().unwrap();
            let names = files.iter().map(|f| Path::new(f.as_str().unwrap()).file_name().unwrap().to_str().unwrap().to_string());
            (v["type"].as_str().unwrap().to_string(), names.collect(), v.clone())
        };
        lines.chunks(2).map(one).collect()
    }

    fn short(all: &[(String, Vec<String>, Value)]) -> Vec<String> {
        all.iter().map(|(who, files, _)| format!("{who}: {}", files.join(" "))).collect()
    }

    fn kit(program: PathBuf) -> Kit {
        let plugin = GitAi::at(program);
        let kit = Kit::new(move || Arc::new(plugin.clone()));
        git(&kit.project(), &["init", "-q"]);
        kit
    }

    #[tokio::test]
    async fn each_change_names_its_model_and_what_the_user_changed_stays_theirs() {
        let dir = tempfile::tempdir().unwrap();
        let k = kit(program(dir.path(), ""));
        k.file(".gitignore", "ignored\n");
        git(&k.project(), &["add", "."]);
        git(&k.project(), &["commit", "-qm", "a"]);
        k.file("mine.txt", "by the user\n");

        k.run([write("new.txt", "by the model\n"), bash("echo more >> mine.txt; echo x > other.txt; echo x > ignored; exit 3"), bash("ls")], [Answer::Yes, Answer::Yes, Answer::Yes]).await;
        let all = told(dir.path());
        // The file that Write makes is new, so there was nothing of the user's in it. `ls` changed nothing. That the command failed changes nothing.
        assert_eq!(short(&all), ["ai_agent: new.txt", "human: mine.txt", "ai_agent: mine.txt other.txt"]);
        let (first, last) = (&all[0].2, &all[2].2);
        assert_eq!((&first["model"], &first["agent_name"]), (&json!("scripted"), &json!("misanthropic-harness")));
        assert!(first["conversation_id"].as_str().is_some_and(|s| s.len() > 8) && first["conversation_id"] == last["conversation_id"], "{first}");
        // Nothing of what was said goes along.
        assert_eq!(first["transcript"], json!({"messages": []}));
        assert!(!all.iter().any(|(_, _, v)| v.to_string().contains("by the")), "{all:?}");

        // The next session knows what the last one did, and takes none of it for the user's.
        k.run([bash("echo again >> new.txt")], [Answer::Yes]).await;
        assert_eq!(short(&told(dir.path())), ["ai_agent: new.txt"]);
        k.file("new.txt", "the user wrote all of it anew\n");
        k.run([bash("echo and the model again >> new.txt")], [Answer::Yes]).await;
        assert_eq!(short(&told(dir.path())), ["human: new.txt", "ai_agent: new.txt"]);
    }

    #[tokio::test]
    async fn what_did_not_run_or_lies_in_no_repository_is_not_told() {
        let dir = tempfile::tempdir().unwrap();
        let k = kit(program(dir.path(), ""));
        k.run([bash("echo x > a.txt")], [Answer::No]).await;
        assert_eq!(short(&told(dir.path())), Vec::<String>::new());

        let plugin = GitAi::at(dir.path().join("git-ai"));
        let bare = Kit::new(move || Arc::new(plugin.clone()));
        bare.run([bash("echo x > a.txt"), write("b.txt", "x")], [Answer::Yes, Answer::Yes]).await;
        assert!(bare.project().join("b.txt").exists());
        assert_eq!(short(&told(dir.path())), Vec::<String>::new());
    }

    /// A program that fails takes nothing from the work, and is left alone after a while.
    #[tokio::test]
    async fn a_failure_stops_no_work_and_the_model_does_not_hear_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let k = kit(program(dir.path(), "echo broken >&2; exit 1"));
        let all = (0..6).map(|i| bash(&format!("echo x > {i}.txt")));
        let run = k.run(all, vec![Answer::Yes; 6]).await;
        assert!(run.results.iter().all(|r| !r.error) && k.project().join("5.txt").exists(), "{:?}", run.results);
        assert!(!run.notes.iter().any(|n| n.contains("git-ai")), "{:?}", run.notes);
        assert_eq!(told(dir.path()).len(), 3);
    }
}

/// The real program notes the model with the commit. Only this shows that it understands what it is told.
#[tokio::test]
async fn the_real_git_ai_notes_the_model_with_the_commit() {
    let is_there = Command::new("git-ai").arg("--version").output().is_ok_and(|o| o.status.success());
    if !is_there {
        println!("SKIPPED the_real_git_ai_notes_the_model_with_the_commit: it needs git-ai");
        return;
    }
    let plugin = GitAi::new();
    let k = Kit::new(move || Arc::new(plugin.clone()));
    let at = k.project();
    git(&at, &["init", "-q"]);
    k.file("a.txt", "one\n");
    git(&at, &["add", "."]);
    git(&at, &["commit", "-qm", "a"]);
    k.run([write("new.txt", "by the model\n"), bash("echo two >> a.txt")], [Answer::Yes, Answer::Yes]).await;
    git(&at, &["add", "."]);
    git(&at, &["commit", "-qm", "b"]);
    // It may write its note a moment later.
    let mut note = String::new();
    for _ in 0..50 {
        let out = Command::new("git").args(["notes", "--ref=ai", "show", "HEAD"]).current_dir(&at).output().unwrap();
        note = String::from_utf8_lossy(&out.stdout).into();
        if note.contains("scripted") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(note.contains("scripted") && note.contains("new.txt") && note.contains("a.txt"), "{note}");
}
