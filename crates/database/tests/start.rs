//! How our own server is set up, started and stopped if something is in the way: programs that fail, a crash, another program that
//! has its number or its port by now, and a folder that others can write to.

use misan_database::testing::{self, Own};
use misan_database::{Database, Error, Place, Server};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// For what takes a few seconds. Whatever waits for itself needs longer.
const LIMIT: Duration = Duration::from_secs(60);

/// Does this in a thread, since a test that hangs says nothing.
fn within<T: Send + 'static>(most: Duration, what: impl FnOnce() -> T + Send + 'static) -> T {
    let (tell, hear) = std::sync::mpsc::channel();
    std::thread::spawn(move || tell.send(what()));
    hear.recv_timeout(most).expect("it failed or took too long")
}

/// Starts it with the program files in this folder and says what went wrong. The server is dropped within the time too.
fn failure(own: Own, programs: &Path) -> (Own, String) {
    let programs = programs.to_path_buf();
    within(LIMIT, move || {
        let e = own.try_start(&programs).expect_err("it started").to_string();
        (own, e)
    })
}

/// Changes a line of the file by which programs find the server: the first has its number, the fourth its port.
fn set_line(own: &Own, line: usize, new: &str) {
    let file = own.folder.join("data/postmaster.pid");
    let text = std::fs::read_to_string(&file).unwrap();
    let lines: Vec<_> = text.lines().enumerate().map(|(i, l)| if i == line { new } else { l }).collect();
    std::fs::write(file, lines.join("\n") + "\n").unwrap();
}

#[test]
fn a_start_without_the_password_says_so() {
    let mut own = Own::new("no-password");
    own.stop();
    std::fs::remove_file(own.folder.join("password")).unwrap();
    let (_own, e) = failure(own, &testing::folder());
    assert!(e.contains("The password of the database"), "{e}");
}

/// Without a password that fits, nobody could end it later.
#[test]
fn a_start_that_fails_since_the_password_does_not_fit_leaves_no_server_behind() {
    let mut own = Own::new("wrong-password");
    own.stop();
    let file = own.folder.join("password");
    let good = std::fs::read_to_string(&file).unwrap();
    for wrong in ["", "0123456789"] {
        std::fs::write(&file, wrong).unwrap();
        let (is, e) = failure(own, &testing::folder());
        own = is;
        // On Windows, each further start would wait half a minute for the server that runs.
        assert!(!e.contains("already exists"), "it was started again: {e}");
        let left = own.pid();
        if left.is_some() {
            own.kill();
        }
        assert_eq!(left, None, "it still runs: {e}");
        assert!(e.contains("password"), "{e}");
    }
    // One that somebody else uses stays.
    std::fs::write(&file, good).unwrap();
    own.start();
    let (db, runs) = (Database::open(own.place()).unwrap(), own.pid());
    std::fs::write(&file, "0123456789").unwrap();
    let (own, _) = failure(own, &testing::folder());
    assert_eq!(own.pid(), runs);
    db.is_there().unwrap();
    // Before the folder goes, else nobody could stop it any more.
    drop(db);
}

/// A copy names the port of the original, and has its password.
#[test]
fn a_copied_folder_gets_a_server_and_data_of_its_own_while_the_original_runs() {
    let mut own = Own::new("original");
    let db = Database::open(own.place()).unwrap();
    db.migrate("test", &["CREATE TABLE t(n BIGINT)", "INSERT INTO t VALUES (1)"]).unwrap();
    testing::beside(&own.place(), "CHECKPOINT");
    let runs = own.pid();
    let mut copy = own.copy("copied");
    copy.start();
    assert_ne!(copy.pid(), runs);
    let count = |own: &Own| testing::ask(&own.place(), "SELECT count(*)::text FROM misan.t").remove(0);
    // It has what was there when it was made, and from then on, each has its own.
    assert_eq!(count(&copy), "1");
    testing::beside(&copy.place(), "INSERT INTO misan.t VALUES (2)");
    testing::beside(&own.place(), "DELETE FROM misan.t");
    assert_eq!((count(&own), count(&copy)), ("0".into(), "2".into()));
    // The end of one leaves the other alone.
    copy.stop();
    assert_eq!((own.pid(), copy.pid()), (runs, None));
    db.is_there().unwrap();
    copy.start();
    assert_eq!(count(&copy), "2");
    drop(db);
    own.stop();
    assert_eq!(count(&copy), "2");
}

/// The end of a program that only failed to start on a copy.
#[test]
fn a_copy_that_can_not_start_does_not_stop_the_server_of_the_original() {
    let own = Own::new("original-lives");
    let copy = own.copy("copy-fails");
    let file = copy.folder.join("data/postgresql.conf");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text + "\nwalnut = 1\n").unwrap();
    let (_copy, e) = failure(copy, &testing::folder());
    assert!(e.contains("\"walnut\""), "{e}");
    Database::open(own.place()).unwrap().is_there().unwrap();
}

/// The line of a program that runs on is looked at too: by chance, the server of a copy can get the port that ours had.
#[test]
fn a_program_that_runs_on_does_not_take_the_server_of_a_copy_for_its_own() {
    let own = Own::new("port-of-copy");
    let mut copy = own.copy("has-port");
    copy.start();
    let db = Database::open(own.place()).unwrap();
    own.kill_all();
    set_line(&own, 3, &copy.port().to_string());
    db.migrate("test", &["CREATE TABLE t(n BIGINT)"]).unwrap();
    assert_ne!(own.port(), copy.port());
    assert_eq!(testing::ask(&copy.place(), "SELECT to_regclass('misan.t') IS NULL || ''"), ["true"]);
}

/// Another PostgreSQL can have got the port after a crash. It says no to our password.
#[test]
fn a_server_starts_again_though_that_of_another_program_has_its_old_port() {
    let (mut own, other) = (Own::new("port-lost"), Own::new("port-taken"));
    own.kill();
    own.stop();
    set_line(&own, 3, &other.port().to_string());
    let runs = other.pid();
    let own = within(LIMIT, move || {
        own.start();
        own
    });
    assert_ne!(own.port(), other.port());
    Database::open(own.place()).unwrap();
    assert_eq!(other.pid(), runs);
    Database::open(other.place()).unwrap();
}

/// PostgreSQL puts the folder into a line for a shell.
#[test]
fn a_folder_with_a_character_that_a_shell_would_replace_is_refused_and_nothing_runs() {
    let mut own = Own::empty("characters");
    let outer = own.folder.clone();
    std::fs::create_dir(&outer).unwrap();
    let names: &[(&str, &str)] =
        if cfg!(windows) { &[("%OS%", "%")] } else { &[("`touch left`", "`"), ("$HOME", "$"), ("a\"b", "\""), ("a\\b", "\\")] };
    for (name, c) in names {
        own.folder = outer.join(name);
        let e;
        (own, e) = failure(own, &testing::folder());
        assert!(!own.folder.join("left").exists(), "a command ran: {e}");
        assert_eq!(std::fs::read_dir(&outer).unwrap().count(), 0, "{e}");
        assert!(e.contains(&format!("the character {c} ")) && e.contains("another folder"), "{e}");
    }
    own.folder = outer;
}

#[test]
fn a_server_that_refuses_its_settings_says_why() {
    let mut own = Own::new("settings");
    own.stop();
    let file = own.folder.join("data/postgresql.conf");
    let good = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{good}\nwalnut = 1\n")).unwrap();
    let (own, e) = failure(own, &testing::folder());
    assert!(e.contains("\"walnut\""), "{e}");
    std::fs::write(&file, good).unwrap();
    Database::open(Place::own(own.another())).unwrap();
}

#[test]
fn the_server_has_our_settings_and_its_file_is_as_it_came() {
    let own = Own::lasting("as-it-came");
    let ask = |sql: &str| testing::ask(&own.place(), sql).join("|");
    let is = ask("SELECT name || '=' || setting FROM pg_settings WHERE source = 'command line' ORDER BY name COLLATE \"C\"");
    for one in [
        "fsync=on",
        "full_page_writes=on",
        "jit=off",
        "listen_addresses=127.0.0.1",
        "log_checkpoints=off",
        "log_error_verbosity=terse",
        "log_min_error_statement=panic",
        "log_min_messages=warning",
        "log_parameter_max_length=0",
        "log_parameter_max_length_on_error=0",
        "max_wal_senders=0",
        "synchronous_commit=on",
        "unix_socket_directories=",
        "wal_level=minimal",
        "wal_recycle=off",
    ] {
        assert!(is.split('|').any(|s| s == one), "{one} is not in {is}");
    }
    let sizes = ["max_wal_size", "min_wal_size", "shared_buffers"].map(|s| ask(&format!("SELECT current_setting('{s}')")));
    assert_eq!(sizes, ["256MB", "32MB", "64MB"]);
    let data = own.folder.join("data");
    assert!(!data.join("misan.conf").exists());
    assert!(!std::fs::read_to_string(data.join("postgresql.conf")).unwrap().contains("misan"));
}

/// Answers each line to this port with these bytes, one by one. Keeps what comes after the first message.
fn stranger(port: u16, answer: &'static [u8]) -> Arc<Mutex<Vec<Vec<u8>>>> {
    // The old server can take a moment to be gone.
    let start = Instant::now();
    let listener = loop {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(l) => break l,
            Err(e) => assert!(start.elapsed() < LIMIT, "{e}"),
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let heard = Arc::new(Mutex::new(vec![]));
    let theirs = heard.clone();
    std::thread::spawn(move || {
        for mut line in listener.incoming().flatten() {
            let _ = line.set_read_timeout(Some(Duration::from_secs(2)));
            let mut said = vec![0; 4096];
            let _ = line.read(&mut said);
            // Counted first, so that nobody can look too early.
            theirs.lock().unwrap().push(vec![]);
            let _ = line.write_all(answer);
            let n = line.read(&mut said).unwrap_or(0);
            theirs.lock().unwrap().last_mut().unwrap().extend(&said[..n]);
        }
    });
    heard
}

const PLAIN: &[u8] = &[b'R', 0, 0, 0, 8, 0, 0, 0, 3];
/// Welcome without a password, and ready for work.
const WELCOME: &[u8] = &[b'R', 0, 0, 0, 8, 0, 0, 0, 0, b'Z', 0, 0, 0, 5, b'I'];

#[test]
fn whoever_listens_on_the_port_of_a_dead_server_learns_nothing() {
    let own = Own::new("port-start");
    for answer in [PLAIN, WELCOME] {
        // The file with the port stays behind, and a new program starts.
        let another = own.another();
        let port = own.port();
        own.kill();
        let heard = stranger(port, answer);
        let db = Database::open(Place::own(own.another())).unwrap();
        db.migrate("test", &["CREATE TABLE t(n BIGINT)"]).unwrap();
        // The program that was there before.
        Database::open(Place::own(another)).unwrap();
        let heard: Vec<_> = heard.lock().unwrap().iter().map(|h| String::from_utf8_lossy(h).into_owned()).collect();
        assert!(!heard.is_empty() && heard.iter().all(String::is_empty), "{heard:?}");
        assert_ne!(own.port(), port);
    }
}

#[test]
fn a_program_that_runs_on_goes_to_the_new_port_after_another_one_started_the_server_again() {
    let own = Own::new("port-again");
    let db = Database::open(own.place()).unwrap();
    let port = own.port();
    own.kill();
    let _another = own.another();
    let heard = stranger(port, PLAIN);
    db.is_there().unwrap();
    assert_eq!(heard.lock().unwrap().len(), 0);
}

/// The first answer can come in pieces, and through the port that the file names now.
#[test]
fn a_first_answer_in_pieces_is_understood() {
    let own = Own::new("pieces");
    let port = own.port();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    set_line(&own, 3, &listener.local_addr().unwrap().port().to_string());
    let lines = Arc::new(Mutex::new(0));
    let count = lines.clone();
    std::thread::spawn(move || {
        for mut from in listener.incoming().flatten() {
            *count.lock().unwrap() += 1;
            let mut to = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            let (mut back, mut there) = (to.try_clone().unwrap(), from.try_clone().unwrap());
            std::thread::spawn(move || std::io::copy(&mut from, &mut to));
            std::thread::spawn(move || {
                there.set_nodelay(true).unwrap();
                let mut byte = [0];
                for n in 0.. {
                    if !matches!(back.read(&mut byte), Ok(1)) || there.write_all(&byte).is_err() {
                        return;
                    }
                    if n < 60 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            });
        }
    });
    let db = Database::open(own.place()).unwrap();
    db.is_there().unwrap();
    assert!(*lines.lock().unwrap() > 0);
    drop(db);
    set_line(&own, 3, &port.to_string());
}

/// A server that is about to start or stop is waited for, and not started once more.
#[test]
fn a_server_that_says_it_is_starting_is_waited_for() {
    let own = Own::new("busy");
    let port = own.port();
    own.kill();
    let start = Instant::now();
    let listener = loop {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(l) => break l,
            Err(e) => assert!(start.elapsed() < LIMIT, "{e}"),
        }
    };
    let count = std::thread::spawn(move || {
        let mut message = b"E\0\0\0\x00SFATAL\0VFATAL\0C57P03\0Mthe database system is starting up\0\0".to_vec();
        message[4] = message.len() as u8 - 1;
        for n in 0..3 {
            let (mut line, _) = listener.accept().unwrap();
            line.set_nodelay(true).unwrap();
            let _ = line.read(&mut [0; 4096]);
            for (i, byte) in message.iter().enumerate() {
                // An error means that the other side has gone.
                if line.write_all(&[*byte]).is_err() {
                    return n;
                }
                if i < 12 {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
        3
    });
    let another = own.another();
    assert_eq!(count.join().unwrap(), 3);
    Database::open(Place::own(another)).unwrap();
}

/// The clean-up waits for a table that another program uses. Without breaking that off, the end would take as long as the other
/// program does.
#[test]
fn the_end_of_a_program_breaks_off_a_clean_up_that_waits() {
    let own = Own::new("break-off");
    let (db, other) = (Database::open(own.place()).unwrap(), Database::open(own.place()).unwrap());
    db.migrate("test", &["CREATE TABLE t(n BIGINT)"]).unwrap();
    db.work(|w| w.deleted_from(&["t"])).unwrap();
    let (free, wait) = std::sync::mpsc::channel::<()>();
    let (tell, hear) = std::sync::mpsc::channel();
    let holds = std::thread::spawn(move || {
        other.work(|w| {
            w.batch("LOCK TABLE t IN ACCESS SHARE MODE")?;
            tell.send(()).unwrap();
            let _ = wait.recv_timeout(Duration::from_secs(25));
            Ok::<_, Error>(())
        })
    });
    hear.recv().unwrap();
    db.clean_up(Duration::ZERO);
    let waits = "SELECT 'x' FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE 'VACUUM%'";
    let start = Instant::now();
    while testing::ask(&own.place(), waits).is_empty() {
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(20));
    }
    let start = Instant::now();
    drop(db);
    assert!(start.elapsed() < Duration::from_secs(15), "{:?}", start.elapsed());
    free.send(()).unwrap();
    holds.join().unwrap().unwrap();
}

/// Where links, users and small programs in place of PostgreSQL's are as on Unix.
#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{chown, symlink, DirBuilderExt, MetadataExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};

    fn is_root() -> bool {
        tempfile::tempfile().unwrap().metadata().unwrap().uid() == 0
    }

    /// A program of the user that the server runs as.
    fn as_server(own: &Own, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let (mut c, of) = (Command::new(program), std::fs::metadata(&own.folder).unwrap());
        if is_root() {
            c.uid(of.uid()).gid(of.gid());
        }
        c
    }

    /// A folder with a program that does this in place of the one of PostgreSQL.
    fn programs(own: &Own, name: &str, does: &str) -> PathBuf {
        let real = std::fs::read_dir(testing::folder()).unwrap().flatten().map(|e| e.file_name());
        let version = real.into_iter().find(|n| n.to_string_lossy().starts_with("postgresql-")).unwrap();
        let folder = own.folder.with_extension("programs");
        let _ = std::fs::remove_dir_all(&folder);
        let bin = folder.join(version).join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(name), format!("#!/bin/sh\n{does}\n")).unwrap();
        for open in [&bin.join(name), &bin, bin.parent().unwrap(), &folder] {
            std::fs::set_permissions(open, PermissionsExt::from_mode(0o755)).unwrap();
        }
        folder
    }

    #[test]
    fn a_set_up_that_fails_gives_its_error() {
        let own = Own::empty("no-space");
        let programs = programs(&own, "initdb", "echo 'initdb: error: no space' >&2; exit 1");
        let (own, e) = failure(own, &programs);
        assert!(e.starts_with("The database can't be set up. initdb: error: no space"), "{e}");
        // Nothing of it is in the way of the next one.
        Database::open(Place::own(own.another())).unwrap();
        std::fs::remove_dir_all(programs).unwrap();
    }

    #[test]
    fn a_start_that_only_seems_to_work_gives_up() {
        let mut own = Own::new("seems");
        own.stop();
        let calls = own.folder.join("calls");
        let programs = programs(&own, "pg_ctl", "echo $1 >> calls; exit 0");
        let (_own, e) = failure(own, &programs);
        assert!(e.starts_with("The database can't be started"), "{e}");
        assert_eq!(std::fs::read_to_string(calls).unwrap(), "start\n".repeat(8));
        std::fs::remove_dir_all(programs).unwrap();
    }

    fn sleeper(own: &Own) -> Child {
        as_server(own, "sleep").arg("300").spawn().unwrap()
    }

    fn lives(child: &mut Child) -> bool {
        // A signal takes a moment.
        std::thread::sleep(Duration::from_millis(100));
        child.try_wait().unwrap().is_none()
    }

    #[test]
    fn the_end_leaves_alone_who_has_the_number_of_the_dead_server() {
        let own = Own::new("not-ours");
        let mut other = sleeper(&own);
        own.kill();
        set_line(&own, 0, &other.id().to_string());
        let start = Instant::now();
        let own = within(LIMIT, move || {
            let mut own = own;
            own.stop();
            own
        });
        assert!(lives(&mut other), "it was ended");
        assert!(start.elapsed() < Duration::from_secs(30), "{:?}", start.elapsed());
        // A start that fails ends neither that program nor this one, which PostgreSQL finds in the file from then on.
        let file = own.folder.join("data/postgresql.conf");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text + "\nwalnut = 1\n").unwrap();
        let (own, e) = failure(own, &testing::folder());
        assert!(e.contains("\"walnut\""), "{e}");
        assert_eq!(own.pid(), Some(std::process::id()));
        assert!(lives(&mut other), "it was ended");
        other.kill().unwrap();
        other.wait().unwrap();
    }

    const WAITS: &str = "MISAN_TEST_WAITS";

    /// Tests nothing. The next test starts it as another program, with a thread that has a number.
    #[test]
    #[cfg(target_os = "linux")]
    fn another_program_with_threads() {
        if std::env::var_os(WAITS).is_some() {
            // Past the test harness, which keeps what is printed.
            let me = std::fs::read_link("/proc/thread-self").unwrap();
            writeln!(std::io::stdout(), "\nthread {}", me.file_name().unwrap().to_string_lossy()).unwrap();
            let _ = std::io::stdin().read(&mut [0]);
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_server_starts_again_though_a_thread_has_its_old_number() {
        use std::io::BufRead;
        let mut own = Own::new("thread");
        let mut other = as_server(&own, std::env::current_exe().unwrap());
        other.args(["another_program_with_threads", "--nocapture"]).env(WAITS, "1");
        let mut other = other.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let said = std::io::BufReader::new(other.stdout.take().unwrap()).lines().map(Result::unwrap);
        let thread = said.into_iter().find_map(|l| l.strip_prefix("thread ").map(String::from)).unwrap();
        assert_ne!(thread, other.id().to_string());
        own.kill();
        own.stop();
        set_line(&own, 0, &thread);
        let own = within(LIMIT, move || {
            Database::open(Place::own(own.another())).unwrap();
            own
        });
        assert!(lives(&mut other), "it was ended");
        other.kill().unwrap();
        other.wait().unwrap();
        drop(own);
    }

    #[test]
    fn a_server_starts_again_though_that_of_another_folder_has_its_old_number() {
        let (mut own, other) = (Own::new("number-lost"), Own::new("number-taken"));
        let number = other.pid().unwrap();
        own.kill();
        own.stop();
        set_line(&own, 0, &number.to_string());
        within(LIMIT, move || {
            own.start();
            // The end leaves the other one alone too.
            own.kill();
            set_line(&own, 0, &number.to_string());
            own.stop();
        });
        assert_eq!(other.pid(), Some(number));
        Database::open(other.place()).unwrap();
    }

    /// So does the folder look from another container that shares it: neither the number, nor the port, nor the shared memory of
    /// the server means anything there.
    fn as_from_another_container(own: &Own) {
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        for (line, new) in [(0, "999999999"), (3, &free.to_string()), (6, "1 999999999")] {
            set_line(own, line, new);
        }
    }

    #[test]
    fn data_that_a_server_works_on_out_of_sight_is_not_given_to_a_second_one() {
        let own = Own::new("out-of-sight");
        let db = Database::open(own.place()).unwrap();
        db.migrate("test", &["CREATE TABLE t(n BIGINT)"]).unwrap();
        let file = own.folder.join("data/postmaster.pid");
        let good = std::fs::read_to_string(&file).unwrap();
        for number in ["999999999".to_string(), std::process::id().to_string()] {
            as_from_another_container(&own);
            set_line(&own, 0, &number);
            let seen = std::fs::read_to_string(&file).unwrap();
            let folder = own.folder.clone();
            let e = within(LIMIT, move || testing::start_in(&folder, &testing::folder())).unwrap_err().to_string();
            assert!(e.contains("still in use") && e.contains("container"), "{e}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), seen);
        }
        std::fs::write(&file, good).unwrap();
        db.work(|w| w.run("INSERT INTO t VALUES (1)", &[])).unwrap();
        // Once it is gone, all is as after any crash.
        own.kill();
        Database::open(Place::own(own.another())).unwrap();
    }

    /// As if the last server was started elsewhere: `None` leaves the line as it is.
    fn started_at(own: &Own, lines: [Option<&str>; 6]) {
        let file = own.folder.join("started-on");
        let text = std::fs::read_to_string(&file).unwrap();
        let new: Vec<_> = text.lines().zip(lines).map(|(is, new)| new.unwrap_or(is)).collect();
        std::fs::write(file, new.join("\n") + "\n").unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn after_a_crash_only_the_computer_that_ran_the_server_starts_it_again_by_itself() {
        let mut own = Own::new("which-computer");
        own.kill();
        own.stop();
        // Another one with the same folder can't see whether it still runs there.
        started_at(&own, [None, Some("another boot"), Some("pid:[1]"), Some("another machine"), Some("walnut"), Some("1")]);
        let number = std::fs::read_to_string(own.folder.join("data/postmaster.pid")).unwrap();
        let (mut own, e) = failure(own, &testing::folder());
        assert!(e.contains("(walnut)") && e.contains("another computer") && e.contains("started-on"), "{e}");
        assert_eq!(std::fs::read_to_string(own.folder.join("data/postmaster.pid")).unwrap(), number);
        // The user can say that it doesn't, as the error tells.
        std::fs::remove_file(own.folder.join("started-on")).unwrap();
        own.start();
        own.kill();
        own.stop();
        // This one was started anew since.
        started_at(&own, [None, Some("another boot"), None, None, None, Some("1")]);
        own.start();
        // One that ended as it should left nothing in doubt.
        own.stop();
        started_at(&own, [None, Some("another boot"), Some("pid:[1]"), Some("another machine"), Some("walnut"), Some("1")]);
        own.start();
    }

    fn a_link(own: &Own, name: &str) -> PathBuf {
        let away = own.folder.with_extension(name);
        let _ = std::fs::remove_dir_all(&away);
        std::fs::rename(own.folder.join("data"), &away).unwrap();
        symlink(&away, own.folder.join("data")).unwrap();
        away
    }

    /// The locks lie beside the link, so two folders with such a link would each start a server on the same data.
    #[test]
    fn data_that_lie_elsewhere_behind_a_link_are_refused() {
        let mut own = Own::new("linked");
        own.stop();
        let away = a_link(&own, "away");
        let started = std::fs::read_to_string(own.folder.join("started-on")).unwrap();
        let (own, e) = failure(own, &testing::folder());
        assert!(e.contains("is a link") && e.contains("the whole folder"), "{e}");
        assert_eq!(std::fs::read_to_string(own.folder.join("started-on")).unwrap(), started);
        // With the disk behind it away, no new and empty database takes its place.
        std::fs::rename(&away, away.with_extension("gone")).unwrap();
        let (own, e) = failure(own, &testing::folder());
        assert!(e.contains("is a link"), "{e}");
        assert!(own.folder.join("data").is_symlink());
        // The whole folder can lie behind one.
        std::fs::remove_file(own.folder.join("data")).unwrap();
        std::fs::rename(away.with_extension("gone"), own.folder.join("data")).unwrap();
        let link = own.folder.with_extension("link");
        let _ = std::fs::remove_file(&link);
        symlink(&own.folder, &link).unwrap();
        let first = testing::start_in(&link, &testing::folder()).unwrap();
        let (runs, second) = (own.pid(), own.another());
        assert_eq!(own.pid(), runs);
        drop((first, second));
        std::fs::remove_file(link).unwrap();
    }

    /// A program that runs on starts the server again after a crash, and the link can have been made since.
    #[test]
    fn a_program_that_runs_on_starts_no_server_on_data_behind_a_link() {
        let own = Own::new("linked-later");
        let db = Database::open(own.place()).unwrap();
        own.kill();
        let away = a_link(&own, "away");
        let e = db.is_there().unwrap_err().to_string();
        assert!(e.contains("is a link"), "{e}");
        drop(db);
        drop(own);
        std::fs::remove_dir_all(away).unwrap();
    }

    /// As on a disk with no room for one more file: nobody can make one among the data.
    #[test]
    fn a_server_can_be_used_though_no_file_can_be_made_beside_its_data() {
        let own = Own::new("no-new-file");
        let data = own.folder.join("data");
        let copy = own.copy("no-new-file-copy");
        for (folder, mode) in [(&data, 0o500), (&copy.folder.join("data"), 0o500)] {
            std::fs::set_permissions(folder, PermissionsExt::from_mode(mode)).unwrap();
        }
        let (runs, start) = (own.pid(), Instant::now());
        Database::open(Place::own(own.another())).unwrap();
        assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
        assert_eq!(own.pid(), runs);
        // A copy is still told from it. It can't start, since PostgreSQL needs such a file.
        let (copy, _) = failure(copy, &testing::folder());
        Database::open(own.place()).unwrap();
        for folder in [data, copy.folder.join("data")] {
            std::fs::set_permissions(folder, PermissionsExt::from_mode(0o700)).unwrap();
        }
    }

    /// Waiting doesn't help then, and no other container is to blame.
    #[test]
    fn a_folder_that_can_not_be_compared_ends_the_start_at_once_with_the_reason() {
        let own = Own::new("not-compared");
        let file = own.folder.join("data/postmaster.pid");
        let of = std::fs::metadata(&file).unwrap();
        // Nothing but its server's user may write it, so as root, somebody else has to own it.
        std::fs::set_permissions(&file, PermissionsExt::from_mode(0o400)).unwrap();
        if is_root() {
            chown(&file, Some(0), Some(0)).unwrap();
        }
        let (runs, start) = (own.pid(), Instant::now());
        let (own, e) = failure(own, &testing::folder());
        assert!(start.elapsed() < Duration::from_secs(8), "{:?}: {e}", start.elapsed());
        assert!(e.contains("can't be compared") && e.contains("postmaster.pid") && !e.contains("container"), "{e}");
        assert_eq!(own.pid(), runs);
        if is_root() {
            chown(&file, Some(of.uid()), Some(of.gid())).unwrap();
        }
        std::fs::set_permissions(&file, PermissionsExt::from_mode(0o600)).unwrap();
        Database::open(own.place()).unwrap();
    }

    /// Many programs can look at the same moment. None may take the server for that of a copy.
    #[test]
    fn programs_that_compare_the_folder_at_the_same_time_all_find_the_server() {
        let own = Own::new("at-once");
        let runs = own.pid();
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| (0..25).for_each(|_| Database::open(own.place()).unwrap().is_there().unwrap()));
            }
        });
        assert_eq!(own.pid(), runs);
    }

    /// The number of a server in another container belongs to somebody else here, also if its port can be reached.
    #[test]
    #[cfg(target_os = "linux")]
    fn the_end_sends_no_signal_to_the_number_of_a_server_in_another_container() {
        let mut own = Own::new("other-space");
        let (runs, mut other) = (own.pid().unwrap(), sleeper(&own));
        set_line(&own, 0, &other.id().to_string());
        started_at(&own, [None, None, Some("pid:[1]"), None, None, None]);
        own.stop();
        let lived = lives(&mut other);
        // Before the folder goes, else nobody could stop it any more.
        testing::kill(runs);
        assert!(lived, "it was ended");
        other.kill().unwrap();
        other.wait().unwrap();
    }

    /// The server of the original answers to the copy, but the number can be that of anybody.
    #[test]
    fn the_end_of_a_copy_sends_no_signal_while_the_server_of_the_original_answers() {
        let own = Own::new("original-answers");
        let mut copy = own.copy("copy-ends");
        copy.start();
        let mut other = sleeper(&copy);
        copy.kill();
        set_line(&copy, 0, &other.id().to_string());
        set_line(&copy, 3, &own.port().to_string());
        copy.stop();
        assert!(lives(&mut other), "it was ended");
        other.kill().unwrap();
        other.wait().unwrap();
        Database::open(own.place()).unwrap();
    }

    /// Without it, a server that still runs in another container would no longer be found, nor kept apart from a second one.
    #[test]
    fn a_full_disk_leaves_the_file_with_the_number_as_it_was() {
        let mut own = Own::new("full-disk");
        let mut other = sleeper(&own);
        own.kill();
        own.stop();
        set_line(&own, 0, &other.id().to_string());
        let file = own.folder.join("data/postmaster.pid");
        let text = std::fs::read_to_string(&file).unwrap();
        // With this limit, each byte that is written to a file fails.
        let mut c = Command::new("sh");
        c.args(["-c", "trap '' XFSZ && ulimit -f 0 && exec \"$@\"", "sh"]).arg(std::env::current_exe().unwrap());
        c.args(["--exact", "unix::starts_the_folder_of_another_test"]).env(FOLDER, &own.folder).env(PROGRAMS, testing::folder());
        let done = c.output().unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success() && said.contains("1 passed"), "{said}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        // With room again, it starts.
        own.start();
        Database::open(own.place()).unwrap();
        assert!(lives(&mut other), "it was ended");
        other.kill().unwrap();
        other.wait().unwrap();
    }

    /// A full disk or a power cut can leave it so.
    #[test]
    fn a_server_starts_again_though_the_file_with_its_number_is_empty() {
        let mut own = Own::new("empty-number");
        own.kill();
        own.stop();
        std::fs::write(own.folder.join("data/postmaster.pid"), "").unwrap();
        let own = within(LIMIT, move || {
            own.start();
            own
        });
        Database::open(own.place()).unwrap();
    }

    /// Others have that account too, and could read all of them.
    #[test]
    fn the_programs_of_the_server_get_only_the_variables_that_they_need() {
        let mut own = Own::new("variables");
        own.stop();
        let programs = programs(&own, "pg_ctl", "env > variables; exit 1");
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "unix::starts_the_folder_of_another_test"]).env(FOLDER, &own.folder).env(PROGRAMS, &programs);
        let done = c.env("MISAN_TEST_API_KEY", "walnut").env("PGDATA", "elsewhere").output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stdout));
        let got = std::fs::read_to_string(own.folder.join("variables")).unwrap();
        let mut names: Vec<_> = got.lines().filter_map(|l| l.split_once('=')).map(|(n, _)| n).collect();
        // Those that a shell sets itself.
        names.retain(|n| !["PWD", "OLDPWD", "SHLVL", "_"].contains(n));
        for name in &names {
            assert!(["LC_ALL", "PATH", "TMPDIR", "TZ", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"].contains(name), "{names:?}");
        }
        assert!(names.contains(&"PATH") && got.contains("LC_ALL=C"), "{got}");
        std::fs::remove_dir_all(programs).unwrap();
    }

    const FOLDER: &str = "MISAN_TEST_FOLDER";
    const PROGRAMS: &str = "MISAN_TEST_PROGRAMS";

    /// Tests nothing. The test before starts it as a program with variables of its own.
    #[test]
    fn starts_the_folder_of_another_test() {
        if let (Some(folder), Some(programs)) = (std::env::var_os(FOLDER), std::env::var_os(PROGRAMS)) {
            let e = testing::start_in(Path::new(&folder), Path::new(&programs)).unwrap_err().to_string();
            assert!(e.starts_with("The database can't be started"), "{e}");
        }
    }

    /// Whoever has the account of the server can put a link where root writes.
    #[test]
    fn root_writes_through_no_link_in_the_folder() {
        if !is_root() {
            return;
        }
        let mut own = Own::empty("links");
        std::fs::create_dir_all(&own.folder).unwrap();
        let to = own.folder.with_extension("root");
        let _ = std::fs::remove_dir_all(&to);
        std::fs::create_dir(&to).unwrap();
        let untouched = |at: &str| {
            let is = std::fs::metadata(to.join("file")).unwrap();
            assert_eq!((std::fs::read_to_string(to.join("file")).unwrap(), is.uid()), ("of root".into(), 0), "{at}");
        };
        std::fs::write(to.join("file"), "of root").unwrap();
        // At the set-up.
        symlink(to.join("file"), own.folder.join("password")).unwrap();
        own.start();
        untouched("password");
        // At a start.
        own.stop();
        symlink(to.join("file"), own.folder.join("data/misan.conf")).unwrap();
        own.start();
        untouched("misan.conf");
        // After a crash, with the number of another program.
        let mut other = sleeper(&own);
        own.kill();
        own.stop();
        set_line(&own, 0, &other.id().to_string());
        let (file, copy) = (own.folder.join("data/postmaster.pid"), to.join("number"));
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&copy, &text).unwrap();
        std::fs::remove_file(&file).unwrap();
        symlink(&copy, &file).unwrap();
        let (own, _) = failure(own, &testing::folder());
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), text);
        other.kill().unwrap();
        other.wait().unwrap();
        // A new file where a link leads.
        std::fs::remove_file(own.folder.join("in-use")).unwrap();
        symlink(to.join("new"), own.folder.join("in-use")).unwrap();
        failure(own, &testing::folder());
        assert!(!to.join("new").exists());
        std::fs::remove_dir_all(to).unwrap();
    }

    /// Its files can belong to somebody who ran it before, or who only wants root to run what lies there.
    #[test]
    fn root_never_runs_the_programs_as_root() {
        if !is_root() {
            return;
        }
        let mut own = Own::new("whose");
        own.stop();
        let of = std::fs::metadata(&own.folder).unwrap();
        chown(own.folder.join("starting"), Some(of.uid()), Some(of.gid())).unwrap();
        let programs = programs(&own, "pg_ctl", "id -u > who; exit 1");
        let (own, _) = failure(own, &programs);
        assert_eq!(std::fs::read_to_string(own.folder.join("who")).unwrap().trim(), of.uid().to_string());
        std::fs::remove_dir_all(programs).unwrap();
        Database::open(Place::own(own.another())).unwrap();
    }

    #[test]
    fn as_root_a_folder_that_the_server_can_not_enter_is_named_before_anything_is_fetched() {
        if !is_root() {
            return;
        }
        let closed = testing::folder().join(format!("closed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&closed);
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&closed).unwrap();
        let refused = |folder: &str| {
            let folder = closed.join(folder);
            let (e, told) = within(LIMIT, move || {
                let told = Mutex::new(vec![]);
                let e = Server::start(&folder, &|t| told.lock().unwrap().push(t.to_string())).err().unwrap();
                (e.to_string(), told.into_inner().unwrap())
            });
            for part in ["root", "can't enter", "closed-", "another folder"] {
                assert!(e.contains(part), "{part}: {e}");
            }
            assert!(told.is_empty(), "{told:?}");
        };
        let files = |of: &Path| std::fs::read_dir(of).unwrap().count();
        // Folders of root would be in the way of whoever runs it as another user then, as the error says.
        refused("new/database");
        assert_eq!(files(&closed), 0);
        // One that is there still belongs to whoever has it now.
        std::fs::create_dir(closed.join("database")).unwrap();
        refused("database");
        assert_eq!(std::fs::metadata(closed.join("database")).unwrap().uid(), 0);
        assert_eq!(files(&closed.join("database")), 0);
        std::fs::remove_dir_all(closed).unwrap();
    }

    #[test]
    fn as_root_the_server_can_enter_new_folders() {
        let mut own = Own::empty("outer");
        let outer = own.folder.clone();
        own.folder = outer.join("inner/database");
        let own = within(LIMIT, move || {
            Database::open(Place::own(own.another())).unwrap();
            own
        });
        let rights = |f: &Path| std::fs::metadata(f).unwrap().mode() & 0o777;
        assert_eq!(rights(&own.folder), 0o700);
        // Nobody but the server needs to get to it if that runs as the user itself.
        let most = if is_root() { 0o711 } else { 0o700 };
        assert_eq!([&outer, &outer.join("inner")].map(|f| rights(f)), [most; 2]);
        drop(own);
        std::fs::remove_dir_all(outer).unwrap();
    }

    /// Hardened systems have such a umask for root.
    #[test]
    fn as_root_the_server_can_enter_new_folders_with_a_strict_umask() {
        let mut c = Command::new("sh");
        c.args(["-c", "umask 077 && exec \"$@\"", "sh"]).arg(std::env::current_exe().unwrap());
        let done = c.args(["--exact", "unix::as_root_the_server_can_enter_new_folders"]).output().unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&done.stderr));
    }
}
