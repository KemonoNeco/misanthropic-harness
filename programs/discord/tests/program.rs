//! The program itself, as far as it gets without Discord.

/// A user who only wants to look something up waits for no server, and nothing is fetched or made for it.
#[test]
fn what_saves_nothing_needs_no_database() {
    let home = tempfile::tempdir().unwrap();
    let mut program = std::process::Command::new(env!("CARGO_BIN_EXE_misan-discord"));
    program.env_remove("DISCORD_TOKEN").env("HOME", home.path()).env("USERPROFILE", home.path());
    let done = program.arg("--help").output().unwrap();
    assert!(done.status.success() && String::from_utf8_lossy(&done.stdout).contains("--database DIR"));
    let done = program.args(["--data"]).arg(home.path().join("data")).output().unwrap();
    assert!(done.status.success(), "help wins over all else");
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
}
