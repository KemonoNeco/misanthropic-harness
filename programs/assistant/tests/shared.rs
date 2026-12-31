//! What several programs of one home share in its database, and what a user meets at the first start. The programs here are the
//! real ones, each with the real server in its home.

mod common;

use common::serves;
use futures::future::BoxFuture;
use misan_assistant::{Assistant, Base, Choices};
use misan_database::testing;
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::session;
use misan_plugin_growth::Reviews;
use misan_testkit::{calls, says};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

fn command(home: &Path, words: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_misan-assistant"));
    c.args(words).arg("--home").arg(home).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

fn text(done: &Output) -> (String, String) {
    (String::from_utf8_lossy(&done.stdout).into_owned(), String::from_utf8_lossy(&done.stderr).into_owned())
}

/// A path as the programs show it.
fn shown(path: &Path) -> String {
    misan_harness::settings::display(path)
}

/// What it printed. It has to work.
fn run(home: &Path, words: &[&str]) -> String {
    let done = command(home, words).output().unwrap();
    let (out, err) = text(&done);
    assert!(done.status.success(), "{words:?}: {out}{err}");
    out
}

/// What it said about why it can't.
fn fails(home: &Path, words: &[&str]) -> String {
    let done = command(home, words).output().unwrap();
    let (out, err) = text(&done);
    assert!(!done.status.success(), "{words:?}: {out}{err}");
    err
}

fn pid(home: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(home.join("sessions-database/data/postmaster.pid")).ok()?;
    text.lines().next()?.trim().parse().ok()
}

/// The folders in the home with a database, but for the files of the program that the test put there.
fn databases(home: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(home).into_iter().flatten().map(|e| e.unwrap().path());
    all.filter(|p| p.file_name().unwrap().to_string_lossy().contains("database") && (p.join("data").exists() || p.is_file())).collect()
}

/// Reads one file in each turn, and then says so.
struct Reads(Mutex<Vec<String>>, Mutex<Vec<PathBuf>>);

impl Model for Reads {
    fn name(&self) -> &str {
        "reads"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.0.lock().unwrap().push(format!("{}{:?}", r.system, r.messages));
        let is_new = matches!(r.messages.last(), Some(Message::User(_)));
        let next = if is_new { self.1.lock().unwrap().pop() } else { None };
        let reply = next.map_or_else(|| says("Done."), |f| calls(&[("Read", json!({"file_path": f}))]));
        Box::pin(async { Ok(reply) })
    }
}

/// The clearance of 1.11. This test is one program, and the others are started from here. For the upkeep, see
/// [`of_programs_that_look_at_once_each_due_round_is_done_by_one`].
#[tokio::test(flavor = "multi_thread")]
async fn two_programs_share_clearance_and_upkeep() {
    let (home, folder) = (misan_testkit::home(), tempfile::tempdir().unwrap());
    let (home, dir) = (home.path(), folder.path().canonicalize().unwrap());
    let name = &*shown(&dir);
    let files = ["QUARTZ", "GARNET", "TOPAZ"].map(|word| {
        std::fs::write(dir.join(word), format!("It says {word}!")).unwrap();
        shown(&dir.join(word)).into()
    });
    run(home, &["clear", "--model", "m", "--url", "https://far.example/v1", "--clear", name]);
    let model = Arc::new(Reads(Mutex::default(), Mutex::new(files.into_iter().rev().collect())));
    let base = Base::start(home, None, &[], &|_| ()).unwrap();
    let mut c = Choices::read(home).unwrap();
    assert!(c.cleared.contains(&dir));
    c.cleared.push(home.join("workspace"));
    let a = Assistant::open(&base, c, None, model.clone(), Some(&dir), Reviews::default()).unwrap();
    let mut agent = session::start(a.conversation(None).unwrap()).await.unwrap();
    agent.say("one", &mut |_| {}).await.unwrap();
    let sent = || std::mem::take(&mut *model.0.lock().unwrap()).concat();
    assert!(sent().contains("It says QUARTZ!"));

    // Another program takes the folder back, and the next call here is held to it.
    let left = run(home, &["unclear", "far.example", name]);
    assert!(!left.contains(name), "{left}");
    let e = agent.say("two", &mut |_| {}).await.unwrap_err().to_string();
    assert!(e.contains("you have not cleared that for far.example") && sent().is_empty(), "{e}");
    // What was taken back stays so after a crash of the server. The clearance has a test for a database that doesn't answer.
    testing::kill(pid(home).unwrap());
    let e = agent.say("three", &mut |_| {}).await.unwrap_err().to_string();
    assert!(e.contains("you have not cleared that for far.example") && sent().is_empty(), "{e}");
    drop((agent, a, base));
    // Nor does the folder come back with the next start, which has a server again.
    let left = run(home, &["clear"]);
    assert!(!left.contains(name), "{left}");
    assert_eq!(pid(home), None, "the last program stops the server");
}

/// Each writes the same file and the same lists.
#[test]
fn what_programs_clear_at_once_is_all_kept_and_another_service_gets_none_of_it() {
    let (home, folder) = (misan_testkit::home(), tempfile::tempdir().unwrap());
    let home = home.path();
    let dirs: Vec<_> = (0..4).map(|n| folder.path().canonicalize().unwrap().join(format!("folder-{n}"))).collect();
    dirs.iter().for_each(|d| std::fs::create_dir(d).unwrap());
    let is_there = |list: &str| -> Vec<bool> { dirs.iter().map(|d| list.contains(&shown(d))).collect() };
    let far = ["--model", "m", "--url", "https://far.example/v1"];
    // As long as there is no database, the file has it.
    run(home, &[&["clear"], &far[..], &["--clear", dirs[0].to_str().unwrap()]].concat());
    assert!(databases(home).is_empty());
    // The file only has the folders of one service. Those of the other must not get lost, nor go to this one.
    run(home, &["stats", "--model", "m", "--url", "https://other.example/v1"]);
    let list = run(home, &["clear"]);
    assert!(is_there(&list)[0] && !list.contains("other.example"), "{list}");
    run(home, &[&["stats"], &far[..]].concat());
    let all: Vec<_> = dirs[1..].iter().map(|d| command(home, &["stats", "--clear", d.to_str().unwrap()]).spawn().unwrap()).collect();
    for program in all {
        let done = program.wait_with_output().unwrap();
        assert!(done.status.success(), "{}", text(&done).1);
    }
    assert_eq!(is_there(&run(home, &["clear"])), [true; 4]);
    assert_eq!(Choices::read(home).unwrap().cleared.len(), 4);
    let list = run(home, &["clear"]);
    assert!(!list.contains("other.example"), "{list}");
}

/// A program that still has the folder in its choices must not clear it anew when it begins another conversation.
#[test]
fn a_folder_that_was_taken_back_does_not_come_back_from_the_choices_of_an_open_program() {
    let (home, folder) = (misan_testkit::home(), tempfile::tempdir().unwrap());
    let dir = folder.path().canonicalize().unwrap();
    let base = Base::start(home.path(), None, &[], &|_| ()).unwrap();
    let mut c = Choices { url: Some("https://far.example/v1".into()), model: Some("m".into()), cleared: vec![dir.clone()], ..Choices::default() };
    c.share(&base).unwrap();
    run(home.path(), &["unclear", "far.example", dir.to_str().unwrap()]);
    let is_cleared = || Choices::lists(&base).unwrap().cleared().unwrap().values().any(|all| all.contains(&dir));
    c.clearance(&base).unwrap().unwrap();
    assert!(!is_cleared());
    // Nor from the file, which still has it if the program that took it back was stopped halfway.
    c.save(home.path()).unwrap();
    run(home.path(), &["stats", "--clear", home.path().to_str().unwrap()]);
    assert!(!is_cleared() && !Choices::read(home.path()).unwrap().cleared.contains(&dir));
    // One that was cleared for the service in the other way can be taken back in this one.
    run(home.path(), &["clear", "far.example", dir.to_str().unwrap()]);
    assert!(is_cleared());
    run(home.path(), &["stats", "--unclear", dir.to_str().unwrap()]);
    assert!(!is_cleared());
}

/// It writes the file anew with what its own list has, whatever it was started for.
#[test]
fn a_folder_that_was_taken_back_does_not_come_back_from_what_an_earlier_version_writes() {
    let (home, folder) = (misan_testkit::home(), tempfile::tempdir().unwrap());
    let (home, dir) = (home.path(), folder.path().canonicalize().unwrap());
    let old = json!({"model": "m", "url": "https://far.example/v1", "cleared": [dir]}).to_string();
    let writes = || std::fs::write(home.join("choices.json"), &old).unwrap();
    std::fs::create_dir(home.join("clearance")).unwrap();
    std::fs::write(home.join("clearance/book.json"), json!({"cleared": {"far.example": [dir]}, "read": []}).to_string()).unwrap();
    writes();
    let name = &*shown(&dir);
    // The first time, its list holds.
    assert!(run(home, &["clear", "far.example", home.to_str().unwrap()]).contains(name));
    assert!(!run(home, &["unclear", "far.example", name]).contains(name));
    writes();
    run(home, &["stats", "--clear", home.to_str().unwrap()]);
    assert!(!run(home, &["clear"]).contains(name));
    assert!(!Choices::read(home).unwrap().cleared.contains(&dir));
}

/// One program reads the lists, and the other clears or takes back a folder before the first one changes something.
#[test]
fn what_another_program_changes_while_one_starts_stays() {
    let (home, folder) = (misan_testkit::home(), tempfile::tempdir().unwrap());
    let dirs = ["a", "b", "c"].map(|n| folder.path().canonicalize().unwrap().join(n));
    dirs.iter().for_each(|d| std::fs::create_dir(d).unwrap());
    let [a, b, c] = &dirs;
    let base = Base::start(home.path(), None, &[], &|_| ()).unwrap();
    let mut mine = Choices { url: Some("https://far.example/v1".into()), model: Some("m".into()), cleared: vec![a.clone()], ..Choices::default() };
    mine.share(&base).unwrap();
    let had = mine.cleared.clone();
    let lists = Choices::lists(&base).unwrap();
    lists.allow("far.example", b).unwrap();
    lists.take_back("far.example", a).unwrap();
    mine.cleared.push(c.clone());
    mine.change(&base, &had).unwrap();
    assert_eq!(lists.cleared().unwrap()["far.example"].iter().collect::<Vec<_>>(), [b, c]);

    // The same with programs.
    drop((lists, base));
    let mut all = vec![];
    for round in 0..4 {
        let new: Vec<_> = (0..4).map(|n| folder.path().canonicalize().unwrap().join(format!("{round}-{n}"))).collect();
        new.iter().for_each(|d| std::fs::create_dir(d).unwrap());
        let programs: Vec<_> = new.iter().map(|d| command(home.path(), &["clear", "far.example", d.to_str().unwrap()]).spawn().unwrap()).collect();
        for program in programs {
            let done = program.wait_with_output().unwrap();
            assert!(done.status.success(), "{}", text(&done).1);
        }
        all.extend(new);
    }
    let list = run(home.path(), &["clear"]);
    let lost: Vec<_> = all.iter().filter(|d| !list.contains(&shown(d))).collect();
    assert!(lost.is_empty(), "{lost:?}");
}

/// The files of the home say nothing of where memories come from, and nobody but the database knows what was spent.
#[test]
fn with_another_database_nothing_starts_until_the_user_said_what_holds() {
    let (home, folder) = (misan_testkit::home(), misan_testkit::home());
    let (home, dir) = (home.path(), folder.path().canonicalize().unwrap());
    let (name, other) = (&*shown(&dir), dir.join("sessions-database"));
    let (other_name, first) = (&*shown(&other), home.join("sessions-database"));
    run(home, &["clear", "far.example", name, "--model", "m", "--url", "https://far.example/v1"]);
    let cloud = json!({"model": "big", "url": "https://far.example/v1", "window": 100_000, "dollars": {"input": 1.0, "output": 5.0}, "dollars_a_month": 10});
    std::fs::write(home.join("cloud.json"), cloud.to_string()).unwrap();
    let base = Base::start(home, None, &[], &|t| panic!("{t}")).unwrap();
    run(home, &["costs"]);
    let month = jiff::Timestamp::now().to_string()[..7].to_string();
    let used = json!({"at": "far.example", "requests": 2, "cost": 9_000_000_000_000_u64});
    let count = json!({"months": {&month: {"models": {"big": used}, "told": false}}, "open": {}, "next": 2});
    testing::beside(base.shared().place(), &format!("UPDATE misan.shared SET data = '{count}' WHERE name = 'budget'"));
    drop(base);

    // Named, with nothing in it. No server is set up there, and the next start still finds the right one.
    for words in [&["costs"][..], &["clear"], &["report"], &["upkeep", "--due"], &["clear", "far.example", name]] {
        let why = fails(home, &[words, &["--database", other_name]].concat());
        assert!(why.contains("--accept-database") && why.contains("what was spent") && why.contains(&shown(&first)), "{words:?}: {why}");
        assert!(!other.join("data").exists());
    }
    assert!(run(home, &["costs"]).contains("$9.00 of $10.00") && run(home, &["clear"]).contains(name));
    // Lost, and then without the note where it was.
    let away = dir.join("away");
    std::fs::rename(&first, &away).unwrap();
    let why = fails(home, &["costs"]);
    assert!(why.contains("Bring it back") && !why.contains("delete"), "{why}");
    std::fs::remove_file(home.join("sessions/database")).unwrap();
    for words in [&["costs"][..], &["clear"], &["upkeep", "--due"], &["stats", "--unclear", name]] {
        let why = fails(home, words);
        assert!(why.contains("--accept-database") && !first.exists(), "{words:?}: {why}");
    }
    std::fs::rename(&away, &first).unwrap();
    assert!(run(home, &["costs"]).contains("$9.00 of $10.00"));

    // The user goes on with another one, but not under a program that still uses the first.
    let base = Base::start(home, None, &[], &|t| panic!("{t}")).unwrap();
    let why = fails(home, &["--accept-database", "--database", other_name]);
    assert!(why.contains("Another program still uses this home"), "{why}");
    drop(base);
    // It has one now, which is still not the one of this home.
    assert!(other.join("data").exists() && fails(home, &["clear", "--database", other_name]).contains("is not the one that this home had"));
    assert!(run(home, &["costs"]).contains("$9.00 of $10.00"));
    let done = command(home, &["--accept-database", "--database", other_name]).output().unwrap();
    let (_, told) = text(&done);
    assert!(done.status.success() && told.contains("No folder is cleared") && told.contains("$0.00"), "{told}");
    assert!(run(home, &["costs"]).contains("$0.00 of $10.00") && !run(home, &["clear"]).contains(name));
    // What it knows can come from anywhere, so no service gets it.
    let base = Base::start(home, None, &[], &|t| panic!("{t}")).unwrap();
    let model = Arc::new(Reads(Mutex::default(), Mutex::default()));
    let mut c = Choices::read(home).unwrap();
    c.share(&base).unwrap();
    let a = Assistant::open(&base, c, None, model, Some(&dir), Reviews::default()).unwrap();
    let real = home.canonicalize().unwrap();
    assert_eq!(a.missing(None).unwrap(), (Some(dir.clone()), vec![real.clone()]));
    a.clear(&[dir.clone(), real]).unwrap();
    assert_eq!(a.missing(None).unwrap(), (None, vec![]));
    drop((a, base));
    // Said again, it changes nothing. And the first one doesn't know what was learned since.
    run(home, &["--accept-database"]);
    assert!(run(home, &["clear"]).contains(name));
    assert!(fails(home, &["costs", "--database", first.to_str().unwrap()]).contains(other_name));
    // Nor can another home take it for its own.
    let third = misan_testkit::home();
    assert!(fails(third.path(), &["clear", "far.example", name, "--database", other_name]).contains("--accept-database"));
}

/// An earlier version learned something, and the list of what it read was damaged and moved away before this one came.
#[test]
fn a_home_that_knows_something_without_a_list_of_where_from_gives_it_to_no_service_unasked() {
    for (file, is_known) in [("memory/plan.md", true), ("agents/assistant/SELF.md", true), ("choices.json", false)] {
        let home = misan_testkit::home();
        let home = home.path();
        std::fs::create_dir_all(home.join(file).parent().unwrap()).unwrap();
        std::fs::write(home.join(file), "{}").unwrap();
        // The second start knows it from the database.
        for _ in 0..2 {
            let base = Base::start(home, None, &[], &|_| ()).unwrap();
            let read = Choices::lists(&base).unwrap().withheld("far.example").unwrap();
            assert_eq!(read, if is_known { vec![home.canonicalize().unwrap()] } else { vec![] }, "{file}");
        }
    }
}

#[test]
fn if_the_database_is_gone_for_good_accepting_a_new_one_is_enough_and_the_message_says_so() {
    let home = misan_testkit::home();
    let (home, at) = (home.path(), home.path().join("sessions-database"));
    let name = home.to_str().unwrap();
    // There was none before, so nothing is lost with this one.
    let done = command(home, &["--accept-database"]).output().unwrap();
    let (_, told) = text(&done);
    assert!(done.status.success() && told.contains("had no database so far") && !told.contains("nothing changed"), "{told}");
    run(home, &["clear", "far.example", name]);
    std::fs::rename(&at, home.join("lost")).unwrap();
    for words in [&["costs"][..], &["clear"], &["report"], &["upkeep", "--due"], &["--model", "m", "--url", "http://127.0.0.1:1/v1"]] {
        let why = fails(home, words);
        assert!(why.contains("Bring it back") && why.contains("start once with --accept-database") && !why.contains("name a folder for a new"), "{why}");
    }
    testing::bring_programs(&at).unwrap();
    let done = command(home, &["--accept-database"]).output().unwrap();
    let (_, told) = text(&done);
    assert!(done.status.success() && told.contains("No folder is cleared for a service any more"), "{told}");
    assert!(at.join("data").exists() && !run(home, &["clear"]).contains(name));
}

/// They only read or write files. The task of Windows would else fail each hour, and could not be turned off.
#[test]
fn without_its_database_all_that_needs_none_still_works() {
    let home = misan_testkit::home();
    let (home, at) = (home.path(), home.path().join("sessions-database"));
    run(home, &["clear", "far.example", home.to_str().unwrap(), "--model", "m", "--url", "http://127.0.0.1:1/v1"]);
    std::fs::rename(&at, home.join("lost")).unwrap();
    for words in [&["stats"][..], &["rules"], &["stats", "--quiet", "22-7"]] {
        run(home, words);
    }
    assert_eq!(Choices::read(home).unwrap().quiet, Some((22, 7)));
    // Only what they are for can still be missing.
    for words in [&["upkeep", "--hourly", "off"][..], &["finish", "no-proof"]] {
        let done = command(home, words).output().unwrap();
        assert!(!text(&done).1.contains("The database"), "{words:?}: {}", text(&done).1);
    }
    // What is cleared is in it, so that can't change without it.
    assert!(fails(home, &["stats", "--url", "https://far.example/v1"]).contains("Bring it back"));
}

/// It has the right name, but what was read, taken back and spent since is missing in it.
#[cfg(unix)]
#[test]
fn an_old_copy_of_the_database_is_not_taken_for_the_right_one() {
    let home = misan_testkit::home();
    let (home, at) = (home.path(), home.path().join("sessions-database"));
    let name = home.to_str().unwrap();
    run(home, &["clear", "far.example", name]);
    let copy = home.join("copy");
    assert!(Command::new("cp").arg("-a").args([&at, &copy]).status().unwrap().success());
    run(home, &["unclear", "far.example", name]);
    std::fs::rename(&at, home.join("right")).unwrap();
    std::fs::rename(&copy, &at).unwrap();
    let why = fails(home, &["clear"]);
    assert!(why.contains("an old copy of it"), "{why}");
    std::fs::remove_dir_all(&at).unwrap();
    std::fs::rename(home.join("right"), &at).unwrap();
    assert!(!run(home, &["clear"]).contains(name));
    // A program that was stopped while the two got a new id. The home still has the one before.
    let id = std::fs::read_to_string(home.join("database-id")).unwrap();
    run(home, &["clear"]);
    std::fs::write(home.join("database-id"), id).unwrap();
    run(home, &["clear"]);
}

/// The user puts a backup in its place without closing the window, whose next line would go there.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_is_open_does_not_go_on_with_an_old_copy_that_takes_the_place_of_the_database() {
    let home = misan_testkit::home();
    let (home, at) = (home.path(), home.path().join("sessions-database"));
    let (name, copy) = (home.to_str().unwrap(), home.join("copy"));
    run(home, &["clear", "far.example", name, "--model", "m", "--url", "https://far.example/v1"]);
    assert!(Command::new("cp").arg("-a").args([&at, &copy]).status().unwrap().success());
    let model = Arc::new(Reads(Mutex::default(), Mutex::default()));
    let base = Base::start(home, None, &[], &|_| ()).unwrap();
    let c = Choices::read(home).unwrap();
    let a = Assistant::open(&base, c, None, model.clone(), None, Reviews::default()).unwrap();
    let budget = misan_plugin_budget::Budget::open(base.shared(), &home.join("budget"), misan_plugin_budget::Budget::DEFAULT, 0).unwrap();
    let mut agent = session::start(a.conversation(None).unwrap()).await.unwrap();
    agent.say("one", &mut |_| {}).await.unwrap();
    assert!(!std::mem::take(&mut *model.0.lock().unwrap()).is_empty() && budget.this_month().is_ok());

    testing::kill(pid(home).unwrap());
    std::fs::rename(&at, home.join("right")).unwrap();
    std::fs::rename(&copy, &at).unwrap();
    // The process that has our line still answers for a moment, from the right one.
    let start = std::time::Instant::now();
    while base.shared().is_there().is_ok() {
        assert!(start.elapsed().as_secs() < 20, "it goes on with the copy");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let why = base.shared().is_there().unwrap_err().to_string();
    assert!(why.contains("another one than when this program started"), "{why}");
    assert!(agent.say("two", &mut |_| {}).await.is_err() && a.conversation(None).is_err() && model.0.lock().unwrap().is_empty());
    assert!(budget.this_month().is_err() && base.store().list(&Default::default()).is_err());
    drop((agent, a, budget, base));
    assert!(pid(home).is_none() && fails(home, &["clear"]).contains("an old copy of it"));
}

/// Something to go over, and a task whose time has come.
async fn with_work(home: &Path, url: String) -> String {
    let c = Choices { url: Some(url), model: Some("m".into()), quiet: Some((0, 0)), ..Choices::default() };
    c.save(home).unwrap();
    let base = Base::start(home, None, &[], &|_| ()).unwrap();
    let model = Arc::new(Reads(Mutex::default(), Mutex::default()));
    let a = Assistant::open(&base, c, None, model, None, Reviews::default()).unwrap();
    session::start(a.conversation(None).unwrap()).await.unwrap().say("I bought a boat!", &mut |_| {}).await.unwrap();
    drop(a);
    let place = base.shared().place();
    testing::beside(place, "UPDATE misan.sessions SET created = created - 3600000, updated = updated - 3600000");
    let state = home.join("agents/assistant/learned/reviewed.json");
    let mut began: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    began["began"] = json!(began["began"].as_u64().unwrap() - 3600);
    std::fs::write(&state, began.to_string()).unwrap();
    let task = json!({"name": "masts", "goal": "Know masts.", "done_when": "There is a list.", "next": "Look.", "every_hours": 1});
    std::fs::write(home.join("heartbeat/tasks/masts.json"), task.to_string()).unwrap();
    testing::ask(place, "SELECT id FROM misan.sessions").remove(0)
}

/// How often the model was asked to begin this work.
fn begun(heard: &Mutex<Vec<String>>, what: &str) -> usize {
    heard.lock().unwrap().iter().filter(|h| h.starts_with("POST") && h.contains(what) && !h.contains("\"role\":\"tool\"")).count()
}

/// The upkeep of 1.11. What is due is done by one of the programs that start at the same moment, and once.
#[tokio::test(flavor = "multi_thread")]
async fn of_programs_that_look_at_once_each_due_round_is_done_by_one() {
    let home = misan_testkit::home();
    let home = home.path();
    let (url, heard) = serves();
    let id = with_work(home, url).await;
    let all: Vec<_> = (0..3).map(|_| command(home, &["upkeep", "--due"]).spawn().unwrap()).collect();
    let mut said = String::new();
    for program in all {
        let done = program.wait_with_output().unwrap();
        let (out, err) = text(&done);
        assert!(done.status.success(), "{out}{err}");
        said += &out;
    }
    // Whoever came too late may have left something for the next time.
    said += &run(home, &["upkeep", "--due"]);
    assert_eq!(said.matches(&format!("Done: review {id}")).count(), 1, "{said}");
    assert_eq!(said.matches("masts").count(), 1, "{said}");
    assert!(!said.contains("Failed"), "{said}");
    assert_eq!((begun(&heard, "I bought a boat!"), begun(&heard, "Know masts.")), (1, 1), "{said}");
    assert_eq!(run(home, &["upkeep", "--due"]), "");
    assert_eq!(pid(home), None);
}

/// The server is killed while a program works, and another one gets the right to work first. For that one, the work of the first
/// looks like that of a program that crashed.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn after_the_server_was_killed_the_work_of_a_living_program_is_no_failure() {
    use std::time::Duration;
    let home = misan_testkit::home();
    let home = home.path();
    let (url, heard) = common::serves_after(Duration::from_secs(1));
    let id = with_work(home, url).await;
    let first = command(home, &["upkeep", "--due"]).spawn().unwrap();
    while !heard.lock().unwrap().iter().any(|h| h.starts_with("POST")) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let signal = |how: &str| assert!(Command::new("kill").args([how, &first.id().to_string()]).status().unwrap().success());
    // It sleeps for as long as the other one works, so that this is surely the faster one.
    signal("-STOP");
    testing::kill(pid(home).unwrap());
    let (out, err) = text(&command(home, &["upkeep", "--due"]).output().unwrap());
    signal("-CONT");
    let late = text(&first.wait_with_output().unwrap());
    assert!(late.1.contains("took over"), "{late:?}");
    let mut said = format!("{out}{err}{}", late.0);
    let state = || -> Value {
        let base = Base::start(home, None, &[], &|_| ()).unwrap();
        serde_json::from_str(&testing::ask(base.shared().place(), "SELECT data FROM misan.shared WHERE name = 'upkeep'")[0]).unwrap()
    };
    let is_fine = |s: Value| s["running"].is_null() && s["jobs"].as_object().unwrap().values().all(|j| j["trouble"] == json!({}));
    assert!(is_fine(state()), "{said} {}", state());
    // So nothing has to wait for the next try.
    said += &run(home, &["upkeep", "--due"]);
    assert!(said.contains(&format!("Done: review {id}")) && said.contains("masts") && !said.contains("Failed"), "{said}");
    assert_eq!(run(home, &["upkeep", "--due"]), "");
}

/// Each file below a folder with its bytes.
fn bytes(folder: &Path, all: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for e in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
        if e.is_dir() { bytes(&e, all) } else { drop(all.insert(e.clone(), std::fs::read(&e).unwrap())) }
    }
}

/// 1.8, as somebody meets it who had the version before.
#[test]
fn the_first_start_takes_over_all_that_the_version_before_kept_and_leaves_its_files() {
    let (home, folder) = (misan_testkit::home(), tempfile::tempdir().unwrap());
    let (home, dir) = (home.path(), folder.path().canonicalize().unwrap());
    let put = |name: &str, bytes: &[u8]| {
        std::fs::create_dir_all(home.join(name).parent().unwrap()).unwrap();
        std::fs::write(home.join(name), bytes).unwrap();
    };
    put("sessions/sessions.db", include_bytes!("../../../crates/import/tests/old-sessions.db"));
    let month = jiff::Timestamp::now().to_string()[..7].to_string();
    // A picodollar is what it counts in.
    let used = json!({"at": "far.example", "requests": 2, "cost": 7_000_000_000_000_u64});
    put("budget/budget.json", json!({"months": {&month: {"models": {"big": used}, "told": false}}, "open": {}, "next": 2}).to_string().as_bytes());
    put("clearance/book.json", json!({"cleared": {"far.example": [dir]}, "read": []}).to_string().as_bytes());
    put("upkeep/upkeep.json", json!({"day": 0, "since": 0, "jobs": {"review": {"runs": 3, "tokens": 50}}}).to_string().as_bytes());
    let report = json!({"id": 3, "at": 6, "about": "masts", "text": "It is done."});
    put("heartbeat/state.json", json!({"began": 5, "last": 6, "reports": [report], "next_report": 3}).to_string().as_bytes());
    let mut before = BTreeMap::new();
    ["sessions", "budget", "clearance", "upkeep", "heartbeat"].iter().for_each(|f| bytes(&home.join(f), &mut before));
    put("cloud.json", json!({"model": "big", "url": "https://far.example/v1", "window": 100_000, "dollars": {"input": 1.0, "output": 5.0}}).to_string().as_bytes());

    // Anything that starts the database takes over the conversations, and says so.
    let done = command(home, &["costs"]).output().unwrap();
    let (costs, told) = text(&done);
    assert!(done.status.success() && told.contains("Setting up the database") && told.contains("2 sessions were taken over."), "{told}");
    assert!(costs.contains("$7"), "{costs}");
    let cleared = run(home, &["clear"]);
    assert!(cleared.contains("far.example may see:") && cleared.contains(&shown(&dir)), "{cleared}");
    let base = Base::start(home, None, &[], &|t| panic!("{t}")).unwrap();
    let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("m".into()), ..Choices::default() };
    let a = Assistant::open(&base, c, None, Arc::new(Reads(Mutex::default(), Mutex::default())), None, Reviews::default()).unwrap();
    assert_eq!(a.heartbeat().unwrap().reports().unwrap()[0].text, "It is done.");
    let names = testing::ask(base.shared().place(), "SELECT name FROM misan.shared ORDER BY name");
    assert_eq!(names, ["budget", "clearance", "database-id", "heartbeat", "upkeep"]);
    let upkeep = testing::ask(base.shared().place(), "SELECT data FROM misan.shared WHERE name = 'upkeep'").remove(0);
    assert!(upkeep.contains("\"runs\":3"), "{upkeep}");
    drop((a, base));
    for (file, was) in before {
        assert!(std::fs::read(&file).unwrap() == was, "{}", file.display());
    }
}

/// The home for the program below, if this is it.
const ENDS: &str = "MISAN_TEST_ENDS";

/// A program that ends right after a message, as the bot does when its owner stops it.
#[test]
fn a_program_that_ends_soon() {
    let Some(home) = std::env::var_os(ENDS) else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let base = Base::start(Path::new(&home), None, &[], &|_| ()).unwrap();
        let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("m".into()), ..Choices::default() };
        let a = Assistant::open(&base, c, None, Arc::new(Reads(Mutex::default(), Mutex::default())), None, Reviews::default()).unwrap();
        a.upkeep().unwrap().busy("somebody");
    });
    drop(runtime);
    misan_assistant::let_go();
    // At once, as after the end of `main`.
    std::process::exit(0);
}

/// Threads beside the work can have the last copy of the database, and nobody but them would stop the server.
#[test]
fn a_program_that_ends_right_after_a_message_leaves_no_server() {
    let home = misan_testkit::home();
    for round in 0..5 {
        let mut program = Command::new(std::env::current_exe().unwrap());
        let done = program.args(["--exact", "a_program_that_ends_soon", "--nocapture"]).env(ENDS, home.path()).output().unwrap();
        assert!(done.status.success(), "{:?}", text(&done));
        assert_eq!(pid(home.path()), None, "round {round}");
    }
}

/// Somebody closes the terminal, or the system ends the program.
#[cfg(target_os = "linux")]
#[test]
fn a_window_that_is_closed_or_told_to_end_leaves_no_server() {
    for signal in ["-HUP", "-TERM", "the terminal is gone"] {
        let home = misan_testkit::home();
        let home = home.path();
        let (program, at) = (env!("CARGO_BIN_EXE_misan-assistant"), home.display());
        // Gives it a terminal.
        let line = format!("exec '{program}' --model m --url http://127.0.0.1:1/v1 --window 9000 --home '{at}'");
        let log = home.join("shown");
        let mut script = Command::new("script");
        script.args(["-qfec", &line]).arg(&log).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut script = script.env("TERM", "xterm").spawn().unwrap();
        let find = || {
            let done = Command::new("pgrep").args(["-f", "--", &format!("^{program} .*--home {at}$")]).output().unwrap();
            text(&done).0.trim().parse::<u32>().ok()
        };
        let until = |what: &str, holds: &dyn Fn() -> bool| {
            let start = std::time::Instant::now();
            while !holds() {
                assert!(start.elapsed().as_secs() < 60, "{signal}, {what}: {:?}", std::fs::read_to_string(&log));
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        // This is how it takes the whole terminal.
        until("no window", &|| std::fs::read(&log).is_ok_and(|b| b.windows(8).any(|w| w == b"\x1b[?1049h")));
        assert!(pid(home).is_some());
        if signal.starts_with('-') {
            assert!(Command::new("kill").args([signal, &find().unwrap().to_string()]).status().unwrap().success());
        } else {
            script.kill().unwrap();
        }
        until("still there", &|| find().is_none());
        assert_eq!(pid(home), None, "{signal}");
        script.wait().unwrap();
    }
}

/// A user who only wants to look something up waits for no server, and nothing is fetched for it.
#[test]
fn what_saves_nothing_needs_no_database() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let help = run(&home, &["--help"]);
    assert!(help.contains("--database DIR") && !home.exists());
    for words in [&["stats"][..], &["rules"], &["report"], &["clear"], &["report", "--model", "m", "--url", "http://127.0.0.1:1/v1"]] {
        let done = command(&home, words).output().unwrap();
        assert!(done.status.success() && done.stderr.is_empty(), "{words:?}: {}", text(&done).1);
        assert!(databases(&home).is_empty(), "{words:?}: {:?}", databases(&home));
    }
    assert_eq!(Choices::read(&home).unwrap().model.as_deref(), Some("m"));
    // What Windows starts each hour has nobody who reads what a first start tells.
    let why = fails(&home, &["upkeep", "--due"]);
    assert!(why.contains("Start it once by hand") && databases(&home).is_empty(), "{why}");
    let why = fails(&home, &["stats", "--database", dir.path().join("other").to_str().unwrap()]);
    assert!(why.contains("needs no database"), "{why}");
}

/// What the options change only counts once it is all there.
#[test]
fn if_the_database_does_not_start_nothing_is_remembered_and_the_reason_is_told() {
    let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (home, project) = (dir.path().join("work/home"), dir.path().join("work"));
    std::fs::create_dir_all(&project).unwrap();
    let (project, folder) = (project.to_str().unwrap(), folder.path().to_str().unwrap());
    let why = fails(&home, &["--model", "m", "--url", "https://far.example/v1", "--clear", folder, "--project", project]);
    assert!(why.contains("must not lie in the folder that it works in") && why.contains("Nothing was remembered"), "{why}");
    assert!(databases(&home).is_empty() && Choices::read(&home).unwrap() == Choices::default());
}

#[test]
fn another_folder_for_the_database_is_named_once() {
    let (home, other) = (misan_testkit::home(), misan_testkit::home());
    let there = other.path().join("sessions-database");
    run(home.path(), &["clear", "far.example", other.path().to_str().unwrap(), "--database", there.to_str().unwrap()]);
    assert!(run(home.path(), &["clear"]).contains("far.example may see"));
    assert!(there.join("data").is_dir() && !home.path().join("sessions-database/data").exists());
}

/// The server runs on after the program that started it, if another one still uses it, and an agent can look at what it was given.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn the_server_gets_no_key() {
    let home = misan_testkit::home();
    let home = home.path();
    let (url, heard) = serves();
    with_work(home, url).await;
    let cloud = json!({"model": "big", "url": "https://far.example/v1", "key_env": "FAR_KEY", "window": 100_000, "dollars": {"input": 1.0, "output": 5.0}});
    std::fs::write(home.join("cloud.json"), cloud.to_string()).unwrap();
    let keys = [("NEAR_KEY", "pebble-1"), ("FAR_KEY", "pebble-2"), ("ANTHROPIC_API_KEY", "pebble-3")];
    let mut c = command(home, &["upkeep", "--due", "--key-env", "NEAR_KEY"]);
    let mut program = c.envs(keys).spawn().unwrap();
    let mut seen = None;
    while program.try_wait().unwrap().is_none() {
        let environment = pid(home).and_then(|pid| std::fs::read(format!("/proc/{pid}/environ")).ok());
        seen = environment.filter(|e| !e.is_empty()).or(seen);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(program.wait().unwrap().success() && begun(&heard, "I bought a boat!") == 1);
    let seen = String::from_utf8_lossy(&seen.expect("the server was there")).into_owned();
    assert!(!seen.contains("pebble"), "{seen}");
}
