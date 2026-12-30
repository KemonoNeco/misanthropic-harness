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

/// Without a token, an owner or a database. The switch for local models only holds here too, also when it was said before.
#[test]
fn the_connection_to_ollama_is_tested() {
    use misan_testkit::stand_in::Ollama;
    let (home, model, far) = (tempfile::tempdir().unwrap(), Ollama::new(), Ollama::at(misan_testkit::elsewhere()));
    let check = |url: &str, more: &[&str]| {
        let mut program = std::process::Command::new(env!("CARGO_BIN_EXE_misan-discord"));
        program.env_remove("DISCORD_TOKEN").args(["--check", "--model", "m", "--api", "ollama", "--window", "9000", "--url", url, "--data"]);
        let done = program.arg(home.path().join("data")).args(more).output().unwrap();
        (done.status.success(), format!("{}{}", String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr)))
    };
    let (did, told) = check(&model.url, &["--local-only", "on"]);
    for says in ["Context: 9000 tokens, asked for 9000, the model can have 40960", "it called one as asked", "writes 20 tokens", "50% of the model"] {
        assert!(did && told.contains(says), "{says}: {told}");
    }
    model.check_settings(9_000);
    let (did, why) = check(&far.url, &[]);
    assert!(!did && why.contains("only local models") && far.asked().is_empty(), "{why}");
    assert!(check(&far.url, &["--local-only", "off"]).0 && far.asked().len() == 1, "else this shows nothing");
    // One here that is passed on is refused in every conversation.
    let hidden = Ollama::new();
    hidden.passes_on();
    let (did, why) = check(&hidden.url, &[]);
    assert!(!did && why.contains("does not run m itself") && hidden.asked().is_empty(), "{why}");
    let (did, why) = check(&model.url, &["--api", "chat"]);
    assert!(!did && why.contains("--check needs --api ollama"), "{why}");
}
