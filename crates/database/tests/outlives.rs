//! On Windows the server goes on when the program that started it is killed. It must not keep a file open that the output of
//! that program went to, or whoever starts it again can't move that file.
#![cfg(windows)]

use misan_database::testing::{self, Own};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

const FOLDER: &str = "MISAN_TEST_SERVES_IN";

/// Tests nothing. The test below starts it as a program that has a server until it is killed.
#[test]
fn has_a_server_for_another_test() {
    let Some(folder) = std::env::var_os(FOLDER).map(PathBuf::from) else { return };
    let _server = testing::start_in(&folder, &testing::folder()).unwrap();
    println!("\nserves {}", std::process::id());
    std::thread::sleep(Duration::from_secs(300));
}

#[test]
fn the_output_of_a_killed_program_can_be_moved_while_its_server_goes_on() {
    let mut own = Own::empty("outlives");
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    // As a supervisor does it: the shell sends the output to the file, so the program has it open as what it inherited.
    let mut shell = Command::new("cmd");
    shell.raw_arg(format!(
        "/d /s /c \"\"{}\" --exact has_a_server_for_another_test --nocapture > \"{}\" 2>&1\"",
        std::env::current_exe().unwrap().display(),
        log.display()
    ));
    let mut shell = shell.env(FOLDER, &own.folder).spawn().unwrap();
    let start = Instant::now();
    let program = loop {
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        if let Some(number) = said.lines().find_map(|l| l.strip_prefix("serves ")) {
            break number.parse().unwrap();
        }
        assert!(shell.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(120), "no server: {said}");
        std::thread::sleep(Duration::from_millis(50));
    };
    testing::kill(program);
    shell.wait().unwrap();
    let server = own.pid();
    let moved = std::fs::rename(&log, dir.path().join("log.old")).and_then(|()| std::fs::write(&log, "again"));
    // Joins the server that is left, so that it stops with this test, however that ends.
    own.start();
    assert_eq!(own.pid(), server, "the server of the killed program was gone");
    moved.unwrap();
}
