//! What a server gets to see when it is only asked about itself, and when it is not started at all. The program runs here as the
//! user would start it, with variables that a test can't set for itself.

#![cfg(unix)]

use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Notes where it is, its variables and its arguments, and says as much about itself as a plan needs.
const SERVER: &str = "#!/bin/sh
{ echo \"$@\"; pwd -P; env; echo end; } >> \"$(dirname \"$0\")/seen\"
echo 'version: 1.0 (build 1, commit abc)'
echo '-c,    --ctx-size N                     size of the prompt context'
";

/// Says that 20000 MB of its card are taken, by nobody who works now.
const DRIVER: &str = "#!/bin/sh
case \"$1\" in *memory.free*) echo '4576, 3' ;; *) echo 'Card, 24576, 1.0' ;; esac
";

struct World {
    dir: tempfile::TempDir,
}

impl World {
    fn new() -> World {
        let w = World { dir: tempfile::tempdir().unwrap() };
        for folder in ["project", "home", "server", "bin"] {
            std::fs::create_dir(w.path(folder)).unwrap();
        }
        w.program("server/llama-server", SERVER);
        std::fs::write(w.path("server/m.gguf"), [&b"GGUF\x03\0\0\0"[..], &[0; 16]].concat()).unwrap();
        let own = json!({"server": "llama.cpp", "program": w.path("server/llama-server"), "model": w.path("server/m.gguf"), "port": 1});
        std::fs::write(w.path("home/server.json"), own.to_string()).unwrap();
        w
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn program(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
        std::fs::set_permissions(self.path(name), std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn command(&self, word: &str) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_misan-engine"));
        c.arg(word).arg("--home").arg(self.path("home")).current_dir(self.path("project"));
        c
    }

    /// What the server noted, for each time that it ran.
    fn seen(&self) -> Vec<String> {
        let all = std::fs::read_to_string(self.path("server/seen")).unwrap_or_default();
        all.split_terminator("\nend\n").map(String::from).collect()
    }
}

/// Q25: neither the project where the user happens to be nor a key of theirs gets to a program that is asked for its options.
#[test]
fn a_server_that_is_asked_about_itself_sees_no_project_and_no_keys() {
    let w = World::new();
    let out = w.command("plan").env("OTHER_API_KEY", "abcdef-123456").env("LLAMA_ARG_THREADS", "1").env("COLOR_OF_IT", "blue").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let seen = w.seen();
    assert_eq!(seen.iter().map(|s| s.lines().next().unwrap()).collect::<Vec<_>>(), ["--version", "--help"]);
    for one in seen {
        assert_eq!(Path::new(one.lines().nth(1).unwrap()), w.path("server").canonicalize().unwrap());
        assert!(one.contains("COLOR_OF_IT=blue") && !one.contains("OTHER_API_KEY") && !one.contains("LLAMA_ARG_THREADS"), "{one}");
    }
}

/// What is said when a measurement is asked for with this driver of the cards. Nothing may start.
fn refused(driver: &str) -> String {
    let w = World::new();
    w.program("bin/nvidia-smi", driver);
    let paths = std::env::split_paths(&std::env::var_os("PATH").unwrap()).collect::<Vec<_>>();
    let path = std::env::join_paths(std::iter::once(w.path("bin")).chain(paths)).unwrap();
    let out = w.command("bench").env("PATH", path).output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    // It was only asked for its version and its options.
    assert_eq!(w.seen().len(), 2);
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Q11: with a card that something else fills, nothing starts, and the amount is said.
#[test]
fn nothing_starts_while_the_card_is_taken() {
    let said = refused(DRIVER);
    assert!(said.contains("too busy to measure: 20000 of the 24576 MB on the graphics card are taken"), "{said}");
}

/// Q11: the full one is less than a quarter of all memory here.
#[test]
fn nothing_starts_while_one_of_two_cards_is_taken() {
    let said = refused(&DRIVER.replace("'4576, 3'", "'24576, 0'; echo '1192, 3'").replace("1.0'", "1.0'; echo 'Small, 8192, 1.0'"));
    assert!(said.contains("too busy to measure: 7000 of the 8192 MB on graphics card 1 (Small) are taken"), "{said}");
}
