//! The program `outcomes`, with sessions in a server of their own, as a user has them.

mod common;

use common::{call, says, Script, User};
use misan_database::{Place, Server};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::Store;
use misan_plugin_outcomes::log::Log;
use misan_plugin_outcomes::{Options, Outcomes};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Home {
        let home = misan_testkit::home();
        std::fs::create_dir(home.path().join("project")).unwrap();
        Home(home)
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    /// The store as a program opens it, on the server in this folder.
    fn store(&self, database: &Path) -> Store {
        let server = Server::start(database, &|_| {}).unwrap();
        Store::in_database(&self.at("sessions"), Place::own(server.into())).unwrap()
    }
    /// A session with one task in the store and in the outcomes. Gives its id.
    async fn session(&self, store: Store) -> String {
        let model = Script::new("m-1");
        model.will([call("Read", json!({"file_path": "not-there"})), says("Here it is.")]);
        let outcomes = Arc::new(Outcomes::new(&self.at("outcomes"), Options::default().store(&store)).unwrap());
        let settings = Settings::new(&self.at("project")).unwrap();
        let mut c = Config::new(outcomes.counts(model), settings, Arc::new(User::default()));
        c.skills.clear();
        c.store = Some(store);
        c.plugins.push(outcomes.clone());
        let mut agent = session::start(c).await.unwrap();
        outcomes.ended(&agent.say("Add a parser", &mut |_| {}).await.unwrap());
        assert!(outcomes.settle(Duration::from_secs(20)));
        let id = agent.address().session().to_string();
        assert_eq!(outcomes.log().session(&id).unwrap().tasks.len(), 1);
        id
    }
    /// What the program prints, or why it refuses.
    fn run(&self, more: &[&Path]) -> Result<String, String> {
        let mut c = Command::new(env!("CARGO_BIN_EXE_outcomes"));
        let done = c.arg("report").arg(self.at("outcomes")).args(more).output().unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        if done.status.success() { Ok(text(&done.stdout)) } else { Err(text(&done.stderr)) }
    }
    fn kept(&self) -> Vec<String> {
        Log::open(&self.at("outcomes")).unwrap().all().unwrap().into_iter().map(|s| s.id).collect()
    }
}

/// With a wrong or an empty store, every session looks deleted, and its outcomes would go for good.
#[tokio::test]
async fn it_finds_the_sessions_beside_their_folder_and_deletes_nothing_without_them() {
    let home = Home::new();
    let beside = home.at("sessions-database");
    let store = home.store(&beside);
    let (id, other) = (home.session(store.clone()).await, home.session(store.clone()).await);
    let sessions = home.at("sessions");
    let of = Path::new("--store");

    // While another program uses the same server, and after it.
    assert!(home.run(&[of, &sessions]).unwrap().contains("m-1"));
    drop(store);
    assert!(home.run(&[of, &sessions]).unwrap().contains("m-1"));
    assert_eq!(home.kept().len(), 2);

    // The folder by another name leads to the same database.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&sessions, home.at("link")).unwrap();
        home.run(&[of, &home.at("link")]).unwrap();
        assert_eq!(home.kept().len(), 2);
    }

    // What was deleted goes here too.
    let store = home.store(&beside);
    store.delete(&other).unwrap();
    drop(store);
    home.run(&[of, &sessions]).unwrap();
    assert_eq!(home.kept(), std::slice::from_ref(&id));

    // Another folder has no sessions, and it stays as it is.
    std::fs::create_dir(home.at("empty")).unwrap();
    for wrong in ["empty", "nowhere", "project"] {
        let why = home.run(&[of, &home.at(wrong)]).unwrap_err();
        assert!(why.contains("There are no saved sessions in"), "{why}");
        assert!(!home.at(&format!("{wrong}-database")).exists());
    }

    // The user keeps the database elsewhere.
    std::fs::rename(&beside, home.at("elsewhere")).unwrap();
    let why = home.run(&[of, &sessions]).unwrap_err();
    assert!(why.contains("There are no saved sessions in") && why.contains("--database"), "{why}");
    let database = Path::new("--database");
    let why = home.run(&[of, &sessions, database, &home.at("empty")]).unwrap_err();
    assert!(why.contains("There is no database in"), "{why}");
    assert_eq!(std::fs::read_dir(home.at("empty")).unwrap().count(), 0);
    assert!(home.run(&[of, &sessions, database, &home.at("elsewhere")]).unwrap().contains("m-1"));
    assert_eq!(home.kept(), [id]);
}

/// Issue 203. What another store does not have was not deleted there, so nothing goes.
#[tokio::test]
async fn the_store_of_another_assistant_deletes_nothing() {
    let (home, other) = (Home::new(), Home::new());
    let id = home.session(home.store(&home.at("sessions-database"))).await;
    let store = other.store(&other.at("sessions-database"));
    let theirs = other.session(store.clone()).await;
    // One that they deleted says nothing about the ones here either.
    let gone = other.session(store.clone()).await;
    store.delete(&gone).unwrap();
    drop(store);
    home.run(&[Path::new("--store"), &other.at("sessions")]).unwrap();
    assert_eq!(home.kept(), [id]);
    assert_eq!(other.kept().len(), 2, "nobody looked there: {theirs}");
}

/// An earlier version saved its sessions in a file. This program doesn't take them over, and without them it would delete.
#[tokio::test]
async fn it_waits_until_old_sessions_are_taken_over() {
    let home = Home::new();
    let (of, sessions, beside) = (Path::new("--store"), home.at("sessions"), home.at("sessions-database"));
    let id = home.session(home.store(&beside)).await;
    let away = home.at("away");
    std::fs::rename(&beside, &away).unwrap();
    std::fs::write(sessions.join("sessions.db"), "old").unwrap();
    let why = home.run(&[of, &sessions]).unwrap_err();
    assert!(why.contains("Start the program that made them once"), "{why}");
    assert!(!beside.exists());

    // The database is there, but the file was not taken over yet, for example since that broke off.
    std::fs::rename(&away, &beside).unwrap();
    let why = home.run(&[of, &sessions]).unwrap_err();
    assert!(why.contains("Start the program that made them once"), "{why}");
    assert_eq!(home.kept(), std::slice::from_ref(&id));

    // As crates/import notes it.
    let store = home.store(&beside);
    let file = sessions.join("sessions.db").canonicalize().unwrap().to_string_lossy().into_owned();
    store.keep("taken over", [(file, "done".to_string())].into()).unwrap();
    drop(store);
    assert!(home.run(&[of, &sessions]).unwrap().contains("m-1"));
    assert_eq!(home.kept(), [id]);
}

/// A database that isn't the one of these sessions says nothing about them, and neither does an earlier version, which removes the
/// files of all sessions that it doesn't know.
#[tokio::test]
async fn neither_another_database_nor_an_earlier_version_deletes_what_is_kept() {
    let home = Home::new();
    let (of, sessions, database) = (Path::new("--store"), home.at("sessions"), Path::new("--database"));
    let [one, two] = [home.at("sessions-database"), home.at("other")];
    // Else its server would be fetched.
    misan_database::testing::bring_programs(&two).unwrap();
    let mut ids = [home.session(home.store(&one)).await, home.session(home.store(&two)).await];
    ids.sort();
    for named in [&one, &two, &one] {
        assert!(home.run(&[of, &sessions, database, named]).unwrap().contains("m-1"));
        assert_eq!(home.kept(), ids);
    }

    // The earlier version keeps its files here. What it wrote of a session that went on with it counts too.
    let old = home.at("outcomes/sessions");
    std::fs::create_dir_all(&old).unwrap();
    assert_eq!(std::fs::read_dir(&old).unwrap().count(), 0);
    let ours = Log::open(&home.at("outcomes")).unwrap().session(&ids[0]).unwrap();
    let mut task = serde_json::to_value(&ours.tasks[&1]).unwrap();
    (task["line"], task["n"]) = ("task".into(), 2.into());
    for id in [&*ids[0], "earlier"] {
        std::fs::write(old.join(format!("{id}.jsonl")), format!("{task}\n")).unwrap();
    }
    let tasks = |id: &str| Log::open(&home.at("outcomes")).unwrap().session(id).unwrap().tasks.len();
    assert_eq!((home.kept().len(), tasks(&ids[0]), tasks(&ids[1]), tasks("earlier")), (3, 2, 1, 1));
}
