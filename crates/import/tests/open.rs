//! The one way for programs to open their sessions. Each server here is one of its own, as the user has it.

use misan_database::testing;
use misan_harness::store::{Session, Store, Which, Whole};
use misan_import::{locate, open, At, Opened, Wanted, FILE};
use misan_testkit::home;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

/// Made by the last version that used SQLite: a session with a refused call and a sub-agent, and an archived copy of it.
const OLD: &[u8] = include_bytes!("old-sessions.db");
const IDS: [&str; 2] = ["1a2c26f171c-c7e08a1cac657f99", "1a2c26f17a7-4caab8942f157a45"];

fn old_in(sessions: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(sessions.join("open")).unwrap();
    std::fs::write(sessions.join(FILE), bytes).unwrap();
}

/// Opens it, and what the user was told.
fn opened(sessions: &Path, database: Option<&Path>) -> (std::io::Result<Opened>, String) {
    let told = Mutex::new(vec![]);
    let done = open(sessions, database, &|t| told.lock().unwrap().push(t.to_string()));
    (done, told.into_inner().unwrap().join("\n"))
}

fn count(store: &Store) -> usize {
    [true, false].map(|archived| store.list(&Which { archived, ..Which::default() }).unwrap().len()).iter().sum()
}

/// Saves a session.
fn save_one(all: &Opened) {
    let (id, project) = ("one".to_string(), "/p".to_string());
    let (created, updated) = (UNIX_EPOCH, UNIX_EPOCH);
    let session = Session { id, project, created, updated, parent: None, agent: None, name: None, archived: false, messages: 0, first: None, place: None };
    all.store.take_in(&Whole { session, events: vec![], states: Default::default() }).unwrap();
}

fn runs(database: &Path) -> bool {
    database.join("data/postmaster.pid").exists()
}

#[test]
fn the_first_start_takes_over_what_the_old_version_saved_and_the_next_says_nothing() {
    let home = home();
    let sessions = home.path().join("sessions");
    old_in(&sessions, OLD);
    let (all, told) = opened(&sessions, None);
    let all = all.unwrap();
    for wanted in ["Setting up the database", "2 sessions were taken over.", "keeps its text until you delete"] {
        assert!(told.contains(wanted), "{wanted}: {told}");
    }
    let database = home.path().canonicalize().unwrap().join("sessions-database");
    assert!(all.place.folder() == Some(&database) && runs(&database));
    let s = all.store.get(IDS[0]).unwrap();
    assert_eq!((s.name.as_deref(), s.messages, s.archived), (Some("Nuts"), 10, false));
    let s = all.store.get(IDS[1]).unwrap();
    assert_eq!((s.parent.as_deref(), s.messages, s.archived), (Some(IDS[0]), 10, true));
    for id in IDS {
        let whole = all.store.whole(id).unwrap();
        assert_eq!((whole.events.len(), whole.states.len()), (17, 12));
        assert!(whole.states["refused"].contains("rm list.txt"));
        assert_eq!(whole.events.iter().filter(|e| e.agent == "agent-1").count(), 2);
    }
    assert_eq!(all.store.search("chestnut", 10).unwrap().len(), 4);
    drop(all);
    assert!(!runs(&database), "the last one stops the server");

    let (all, told) = opened(&sessions, None);
    assert_eq!((count(&all.unwrap().store), told.as_str()), (2, ""));
    assert_eq!(std::fs::read(sessions.join(FILE)).unwrap(), OLD, "the old file is as it was");
}

#[test]
fn an_old_store_that_can_not_be_read_ends_nothing_but_an_earlier_version_that_is_open_does() {
    let home = home();
    let sessions = home.path().join("sessions");
    old_in(&sessions, OLD);
    let lock = std::fs::File::create(sessions.join("open/x")).unwrap();
    lock.lock().unwrap();
    let (done, _) = opened(&sessions, None);
    let e = done.err().unwrap();
    assert!(e.kind() == ErrorKind::WouldBlock && e.to_string().contains("Close it"), "{e}");
    assert!(!runs(&home.path().join("sessions-database")), "no server is left behind");
    drop(lock);
    old_in(&sessions, &[7; 5000]);
    // Each start says so, until the file is moved away.
    for _ in 0..2 {
        let (all, told) = opened(&sessions, None);
        assert_eq!(count(&all.unwrap().store), 0);
        assert!(told.contains("None of the old sessions"), "{told}");
    }
}

/// Else a start without the name would show an empty store, as if all sessions were lost.
#[test]
fn a_database_elsewhere_is_found_again_without_its_name() {
    let home = home();
    let at = |name: &str| home.path().canonicalize().unwrap().join(name);
    let (sessions, elsewhere) = (at("sessions"), at("disk").join("mine"));
    std::fs::create_dir(at("disk")).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(at("disk"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    testing::bring_programs(&elsewhere).unwrap();
    save_one(&opened(&sessions, Some(&elsewhere)).0.unwrap());
    let (all, told) = opened(&sessions, None);
    let all = all.unwrap();
    assert_eq!((all.place.folder(), count(&all.store), told.as_str()), (Some(&*elsewhere), 1, ""));
    // A second program at the same time.
    assert_eq!(count(&opened(&sessions, None).0.unwrap().store), 1);
    drop(all);

    // Another one is named: the user hears where the sessions are that aren't shown.
    let (all, told) = opened(&sessions, Some(&at("sessions-database")));
    assert_eq!(count(&all.unwrap().store), 0);
    assert!(told.contains(&elsewhere.display().to_string()), "{told}");
    assert_eq!(count(&opened(&sessions, Some(&elsewhere)).0.unwrap().store), 1);

    // Its disk isn't there. No empty one takes its place.
    std::fs::rename(at("disk"), at("away")).unwrap();
    let (done, _) = opened(&sessions, None);
    let e = done.err().unwrap();
    assert!(e.kind() == ErrorKind::NotFound && e.to_string().contains(&elsewhere.display().to_string()), "{e}");
    assert!(!at("disk").exists());
    let (all, told) = opened(&sessions, Some(&at("away/mine")));
    assert_eq!((count(&all.unwrap().store), told.as_str()), (1, ""));
}

#[test]
fn folders_that_were_moved_or_renamed_still_belong_together() {
    let home = home();
    let at = |name: &str| home.path().canonicalize().unwrap().join(name);
    std::fs::create_dir(at("a")).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(at("a"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::rename(at("sessions-database"), at("a/sessions-database")).unwrap();
    save_one(&opened(&at("a/sessions"), None).0.unwrap());
    std::fs::rename(at("a"), at("b")).unwrap();
    let there = |sessions: PathBuf| {
        let (all, told) = opened(&sessions, None);
        let all = all.unwrap();
        assert_eq!((all.place.folder(), count(&all.store), told.as_str()), (Some(&*at("b/sessions-database")), 1, ""));
    };
    there(at("b/sessions"));
    std::fs::rename(at("b/sessions"), at("b/renamed")).unwrap();
    there(at("b/renamed"));
    // By a link, it is the same store with the same server.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(at("b/renamed"), at("link")).unwrap();
        there(at("link"));
    }
}

/// The old file has another path then, but nothing arrives a second time.
#[test]
fn after_a_move_nothing_is_said_to_be_taken_over_again() {
    let home = home();
    let at = |name: &str| home.path().canonicalize().unwrap().join(name);
    std::fs::create_dir(at("a")).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(at("a"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::rename(at("sessions-database"), at("a/sessions-database")).unwrap();
    old_in(&at("a/sessions"), OLD);
    let (all, told) = opened(&at("a/sessions"), None);
    let all = all.unwrap();
    assert!(told.contains("2 sessions were taken over"), "{told}");
    all.store.delete(IDS[1]).unwrap();
    drop(all);
    std::fs::rename(at("a"), at("b")).unwrap();
    for _ in 0..2 {
        let (all, told) = opened(&at("b/sessions"), None);
        let all = all.unwrap();
        assert_eq!((count(&all.store), told.as_str()), (1, ""));
        // Whoever looks whether that is still to be done finds the file at its new place.
        let file = at("b/sessions").join(FILE).display().to_string();
        assert!(all.store.kept_for_all().unwrap()["taken over"].contains_key(&file));
    }
}

/// The folder of the sessions is private, so the server of a program that runs as root could not get into it.
#[test]
fn the_folders_of_the_sessions_and_the_database_lie_apart() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().canonicalize().unwrap().join(name);
    let beside = (at("s"), At::Folder(at("s-database")));
    assert_eq!(locate(&at("s"), &Wanted::Last).unwrap(), beside);
    for (sessions, database) in [("s", "s"), ("s", "s/db"), ("db/s", "db"), ("s", "x/../s/db")] {
        std::fs::create_dir_all(at("x")).unwrap();
        let e = opened(&at(sessions), Some(&at(database))).0.err().unwrap();
        assert!(e.kind() == ErrorKind::InvalidInput, "{sessions}, {database}: {e}");
    }
    assert!(locate(Path::new("/"), &Wanted::Last).is_err());
    let made: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(made, ["x"], "nothing was made");
}
