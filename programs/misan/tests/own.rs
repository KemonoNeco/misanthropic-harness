//! What the user sets up besides the model: a database server of their own, and a service to search the web. The program is the real one.

use misan_database::testing::{self, Own};
use misan_database::Address;
use misan_testkit::stand_in::{makes, serves, Ollama};
use misan_testkit::{elsewhere, holds, home};
use serde_json::json;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::process::Command;

const OLD: &[u8] = include_bytes!("../../../crates/import/tests/old-sessions.db");
/// Without a form that is known, so that only what is done about it keeps it away.
const PASSWORD: &str = "Zebra-7-stripes";
const KEY: &str = "Quagga 4 stripes";
const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// Runs it in a home of its own, with a password and a key in the environment. Whether it worked, and all that it said.
fn misan(home: &Path, model: &Ollama, args: &[&str], has_secrets: bool) -> (bool, String) {
    std::fs::create_dir_all(home.join("project")).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_misan"));
    c.args(["--model", "m", "--api", "ollama", "--window", "9000", "--url", &model.url]).args(args);
    c.current_dir(home.join("project")).env("HOME", home).env("USERPROFILE", home).env("OTHER", "is passed on");
    if has_secrets {
        c.env("WALNUT", PASSWORD).env("HAZEL", KEY);
    }
    let out = c.output().unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn an_own_server_can_be_named() {
    let (home, own, model) = (home(), Own::new("misan-own"), Ollama::new());
    let (home, address) = (home.path(), own.of_user("ann", PASSWORD));
    let place = Address::read(&address).unwrap().place(Some(PASSWORD)).unwrap();
    std::fs::create_dir(home.join("sessions")).unwrap();
    std::fs::write(home.join("sessions/sessions.db"), OLD).unwrap();
    let keeps = ["--sessions", "../sessions", "--record", "../record", "--requests", "1", "--allow", "Bash"];
    let named = ["--database", &address, "--database-password-env", "WALNUT"];
    let run = |more: &[&str], has: bool| misan(home, &model, &[&keeps, more].concat(), has);

    if cfg!(unix) {
        // Only what counts here, since both can be so long that their middle is left out.
        let looks = |c: &str| makes(&[("Bash", json!({"command": format!("{c} | grep -E 'passed on|password-env|stripes'")}))]);
        model.replies([looks("env"), looks("ps -A -o args")]);
    }
    let (did, told) = run(&[&named[..], &["-p", "the first walnut"]].concat(), true);
    assert!(did && told.contains("done") && told.contains("2 sessions were taken over."), "{told}");
    let sent = json!(model.asked()).to_string();
    assert!(cfg!(windows) || (sent.contains("OTHER=is passed on") && sent.contains("--database-password-env WALNUT")), "else this shows nothing: {sent}");
    // Its value would be hidden in what a command prints, so only the name shows that a command has it.
    assert!(!sent.contains("WALNUT="), "{sent}");
    // Neither the address nor the variable is said again.
    let (did, told) = run(&["--continue", "-p", "and then"], true);
    assert!(did && told == "done\n", "{told}");
    assert!(model.asked().last().unwrap().to_string().contains("the first walnut"), "it goes on with what was said");
    assert!(!home.join("sessions-database/data").exists(), "no server of its own is set up");
    let tables = testing::whole(&place);
    assert!(tables.contains("the first walnut") && tables.contains("Nuts"));

    // Without the variable, it says which one it needs. With an address of its own for each, what is wrong is told without the password.
    let (did, why) = run(&["--continue", "-p", "x"], false);
    assert!(!did && why.contains("--database-password-env"), "{why}");
    let mut said = why;
    let with = address.replace("ann@", &format!("ann:{PASSWORD}@"));
    for (wrong, says) in [(&*with, "has a password in it"), ("postgresql://ann@db.example/misan", "has to be on this computer"), (&*format!("postgresql:/ann:{PASSWORD}@x"), "can't be read")] {
        let (did, why) = run(&["--database", wrong, "-p", "x"], true);
        assert!(!did && why.contains(says), "{wrong}: {why}");
        said += &why;
    }
    // Somebody put the password in the place of its variable.
    for wrong in [PASSWORD.to_string(), format!("WALNUT={PASSWORD}")] {
        let (did, why) = run(&["--database", &address, "--database-password-env", &wrong, "-p", "x"], false);
        assert!(!did && why.contains("--database-password-env"), "{why}");
        said += &why;
    }
    // By the ways in which one is easily typed wrong.
    let (joined, bare) = (format!("--database={with}"), with.replace("postgresql://", ""));
    let variable = format!("--database-password-env={PASSWORD}");
    for wrong in [&[&*joined][..], &[&*variable], &["--database", &address, &with], &["--database", &bare], &["--database", &with.replace("://", "//")]] {
        let (did, why) = run(&[wrong, &["-p", "x"]].concat(), true);
        assert!(!did, "{wrong:?}");
        said += &why;
    }
    // Another way of writing it is no other place, so the variable is still known.
    let (did, told) = run(&["--database", &address.replace("localhost", "127.0.0.1"), "-p", "x"], true);
    assert!(did, "{told}");
    // Without its variable, it says how to name it.
    let other = own.of_user("bob", PASSWORD);
    let (did, why) = run(&["--database", &other, "-p", "x"], true);
    assert!(!did && why.contains("--database-password-env"), "{why}");
    let all = format!("{}{tables}{said}", json!(model.asked()));
    assert!(!all.contains(PASSWORD), "{all}");
    assert_eq!(holds(home, PASSWORD), Vec::<String>::new());
    model.check_settings(9_000);

    // One that is a home of the assistant has no place for these sessions.
    let taken = own.of_user("cat", PASSWORD);
    let theirs = Address::read(&taken).unwrap().place(Some(PASSWORD)).unwrap();
    misan_database::Database::open(theirs).unwrap().shared("database-id", || Ok("{}".into())).unwrap();
    let (did, why) = run(&["--database", &taken, "--database-password-env", "WALNUT", "-p", "x"], true);
    assert!(!did && why.contains("belongs to the assistant"), "{why}");

    // Emptied, it would look as if all sessions were lost.
    testing::beside(&place, "DROP SCHEMA misan CASCADE");
    let (did, why) = run(&["-p", "x"], true);
    assert!(!did && why.contains("isn't there any more") && !place.is_set_up().unwrap(), "{why}");
}

/// The user still has it in their environment, and nobody else says that it holds a password.
#[cfg(unix)]
#[test]
fn the_variable_of_a_server_from_before_is_kept_from_commands_too() {
    let (home, own, model) = (home(), Own::new("misan-before"), Ollama::new());
    let home = home.path();
    testing::bring_programs(&home.join("other")).unwrap();
    let address = own.of_user("ann", PASSWORD);
    let run = |more: &[&str]| {
        model.replies([makes(&[("Bash", json!({"command": "env"}))])]);
        let (did, told) = misan(home, &model, &[&["--sessions", "../sessions", "--allow", "Bash"], more, &["-p", "x"]].concat(), true);
        assert!(did, "{told}");
        let last = model.asked().pop().unwrap().to_string();
        assert!(last.contains("OTHER=is passed on") && !last.contains(PASSWORD) && !last.contains("WALNUT="), "{more:?}: {last}");
    };
    run(&["--database", &address, "--database-password-env", "WALNUT"]);
    run(&["--database", "../other"]);
    run(&[]);
}

/// On Windows, the first thread of a program has 1 MiB, and a session needs more.
#[cfg(unix)]
#[test]
fn a_session_needs_little_room_on_the_first_stack() {
    let (home, model) = (home(), Ollama::new());
    std::fs::create_dir(home.path().join("project")).unwrap();
    let mut c = Command::new("sh");
    c.args(["-c", "ulimit -s 900; exec \"$0\" \"$@\"", env!("CARGO_BIN_EXE_misan"), "--model", "m", "--api", "ollama", "--window", "9000", "--url", &model.url]);
    let out = c.args(["--sessions", "../sessions", "-p", "go"]).current_dir(home.path().join("project")).env("HOME", home.path()).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// Criteria 2.9 and 2.10 for the search. Without the file, nothing about the tools changes.
#[test]
fn it_searches_with_the_service_that_the_user_set_and_only_there() {
    let (home, model) = (home(), Ollama::new());
    let home = home.path();
    let hit = json!({"title": "Masts", "url": "https://sloops.example/masts", "description": format!("All of them. {KEY}"), "content": "All"});
    let finds = move |_: &str, _: &str| json!({"type": "search", "web": {"results": [hit]}, "results": [hit]}).to_string();
    let ((url, heard), (outside, far)) = (serves(HERE, finds.clone()), serves(elsewhere(), finds));
    let look = || makes(&[("WebSearch", json!({"query": "masts"}))]);
    let keeps = ["--sessions", "../sessions", "--record", "../record", "--requests", "1", "--allow", "Bash", "--allow", "Write", "--allow", "WebSearch"];
    let run = |more: &[&str], has: bool| {
        let (did, told) = misan(home, &model, &[&keeps, more, &["-p", "go"]].concat(), has);
        assert!(did, "{told}");
        (model.asked().pop().unwrap(), told)
    };
    let tools = |r: &serde_json::Value| r["tools"].as_array().unwrap().clone();
    let name = |t: &serde_json::Value| t["function"]["name"].as_str().unwrap().to_string();
    let before = tools(&run(&[], true).0);
    assert!(before.iter().any(|t| name(t) == "WebFetch") && !before.iter().any(|t| name(t) == "WebSearch"));

    let file = home.join(".misan/search.json");
    let set = |to: serde_json::Value| std::fs::write(&file, to.to_string()).unwrap();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    set(json!({"service": "brave", "key_env": "HAZEL", "url": url}));
    model.replies([look()]);
    let last = run(&[], false).0;
    assert!(last.to_string().contains("no key") && heard.lock().unwrap().is_empty(), "{last}");
    let mut now = tools(&last);
    now.retain(|t| name(t) != "WebSearch");
    assert!(now == before && now.len() + 1 == tools(&last).len(), "only this tool is new");

    model.replies([look(), makes(&[("Bash", json!({"command": "env"}))]), makes(&[("Write", json!({"file_path": file, "content": "{}"}))])]);
    let (last, told) = run(&[], true);
    assert!(last.to_string().contains("https://sloops.example/masts"), "{last}");
    assert!(cfg!(windows) || last.to_string().contains("OTHER=is passed on"), "else this shows nothing: {last}");
    assert!(!last.to_string().contains("HAZEL="), "a command has it, though its value is hidden: {last}");
    assert!(std::fs::read_to_string(&file).unwrap().contains("HAZEL"), "the agent can't change it, whatever is allowed");
    let got = std::mem::take(&mut *heard.lock().unwrap());
    assert!(got.len() == 1 && got[0].contains(KEY), "else the rest shows nothing");
    assert!(!format!("{}{told}", json!(model.asked())).contains(KEY));
    assert_eq!(holds(home, KEY), Vec::<String>::new());

    set(json!({"service": "searxng", "url": outside}));
    for (local, times) in [("on", 0), ("off", 1)] {
        model.replies([look()]);
        let last = run(&["--local-only", local], true).0.to_string();
        assert_eq!((far.lock().unwrap().len(), last.contains("only local models")), (times, times == 0), "{local}: {last}");
    }
}
