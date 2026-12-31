//! For the tests of all crates: one server for each run, and an empty database for each test. It is never the server of a user,
//! since its folder lies in that of the build.
//!
//! The first run fetches PostgreSQL. After that, no network is needed.

use crate::{files, link, wait, Error, Place, Server, MOST};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use tokio_postgres::Client;

static SERVER: Mutex<Weak<Server>> = Mutex::new(Weak::new());
/// The databases of this run by the folder that each is for, with the one that has to go before it does, see [`stands_for`].
static MADE: Mutex<Option<HashMap<PathBuf, (String, PathBuf)>>> = Mutex::new(None);

/// The steps by which each part made its tables in this run.
static STEPS: Mutex<BTreeMap<String, Vec<String>>> = Mutex::new(BTreeMap::new());

pub(crate) fn note_steps(part: &str, steps: &[&str]) {
    let mut all = STEPS.lock().unwrap_or_else(PoisonError::into_inner);
    all.insert(part.into(), steps.iter().map(|s| s.to_string()).collect());
}

/// Those steps, by the names of the parts that were opened so far. So a test needs no way into the parts to try them at each age.
pub fn steps() -> BTreeMap<String, Vec<String>> {
    STEPS.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Where the server of this run lies, and the program files for all of them.
pub fn folder() -> PathBuf {
    let program = std::env::current_exe().unwrap_or_default();
    // Cargo marks its folder with this file.
    let target = program.ancestors().find(|p| p.join("CACHEDIR.TAG").is_file()).map(PathBuf::from);
    target.unwrap_or_else(std::env::temp_dir).join("test-database")
}

/// The server of this run. It stops with the last one who has it.
pub fn server() -> Arc<Server> {
    let mut server = SERVER.lock().unwrap_or_else(PoisonError::into_inner);
    server.upgrade().unwrap_or_else(|| {
        let new = Arc::new(Server::start_with(&folder(), None, true, &|t| eprintln!("{t}")).unwrap());
        *server = Arc::downgrade(&new);
        new
    })
}

/// A server of its own, for tests that stop or kill it. Its folder goes with it.
pub struct Own {
    server: Option<Arc<Server>>,
    pub folder: PathBuf,
    /// Whether it writes through to the disk, as that of a user does.
    lasting: bool,
}

impl Own {
    pub fn new(name: &str) -> Own {
        let mut own = Own::empty(name);
        own.start();
        own
    }

    /// One that was never started, so its folder isn't there yet.
    pub fn empty(name: &str) -> Own {
        // Has the program files, and a folder that the server can get to if the tests run as root.
        let shared = server();
        let folder = folder().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        drop(shared);
        Own { server: None, folder, lasting: false }
    }

    /// One that is as slow as that of a user.
    pub fn lasting(name: &str) -> Own {
        let mut own = Own::new(name);
        own.stop();
        own.lasting = true;
        own.start();
        own
    }

    /// Copies its files while its server runs, if it does.
    pub fn copy(&self, name: &str) -> Own {
        let folder = self.folder.with_file_name(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        copy_folder(&self.folder, &folder);
        Own { server: None, folder, lasting: self.lasting }
    }

    /// Ends the server at once, and copies its files as a power cut would leave them.
    pub fn kill_and_copy(&self, name: &str) -> Own {
        self.kill();
        self.copy(name)
    }

    /// Starts it, or joins those who use it, as another program would.
    pub fn another(&self) -> Arc<Server> {
        self.try_start(&folder()).unwrap()
    }

    /// The same if it can fail, with the program files in this folder.
    pub fn try_start(&self, programs: &Path) -> Result<Arc<Server>, Error> {
        Server::start_with(&self.folder, Some(programs), !self.lasting, &|_| {}).map(Arc::new)
    }

    pub fn start(&mut self) {
        self.server = Some(self.another());
    }

    pub fn stop(&mut self) {
        self.server = None;
    }

    pub fn place(&self) -> Place {
        Place::own(self.server.clone().unwrap())
    }

    /// The port that it listens on just now.
    pub fn port(&self) -> u16 {
        let config = self.place().config("port", "");
        config.get_ports()[0]
    }

    /// Its address, as a user would name it, by way of another port.
    pub fn address(&self, port: u16) -> String {
        let config = self.place().config("address", "");
        let password = String::from_utf8(config.get_password().unwrap().to_vec()).unwrap();
        format!("postgresql://{}:{password}@127.0.0.1:{port}/postgres", config.get_user().unwrap())
    }

    /// Makes a user with this password and a database `misan` of theirs, as somebody has it on a server of their own. Gives its address,
    /// without the password.
    pub fn of_user(&self, user: &str, password: &str) -> String {
        beside(&self.place(), &format!("CREATE ROLE {user} LOGIN PASSWORD '{password}'"));
        beside(&self.place(), &format!("CREATE DATABASE {user}_misan OWNER {user}"));
        format!("postgresql://{user}@localhost:{}/{user}_misan", self.port())
    }

    /// As in a crash, with all of its processes. Else a line that is there already can go on for a moment.
    pub fn kill(&self) {
        kill_all(self.pid().unwrap());
    }

    /// The process of the server, if it runs.
    pub fn pid(&self) -> Option<u32> {
        let file = std::fs::read_to_string(self.folder.join("data/postmaster.pid")).ok()?;
        file.lines().next()?.trim().parse().ok()
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Starts the server of this folder, or joins those who use it, as another program would. With the program files in the other one.
pub fn start_in(folder: &Path, programs: &Path) -> Result<Arc<Server>, Error> {
    Server::start_with(folder, Some(programs), true, &|_| {}).map(Arc::new)
}

/// Ends a process at once, with no time to clean up.
pub fn kill(pid: u32) {
    let (program, how) = if cfg!(windows) { ("taskkill", ["/F", "/PID"].as_slice()) } else { ("kill", ["-9"].as_slice()) };
    let done = std::process::Command::new(program).args(how).arg(pid.to_string()).output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
}

/// The same with all processes that it started.
fn kill_all(pid: u32) {
    if cfg!(windows) {
        // The server first: it starts others in the place of those that end, and one that it had just made when it is killed would never
        // run nor end, and keep its port and the file of its messages.
        let children = format!("Get-CimInstance Win32_Process -Filter \"ParentProcessId={pid} AND Name='postgres.exe'\"");
        let end = format!(
            "$ErrorActionPreference = 'SilentlyContinue'; Stop-Process -Id {pid} -Force; \
             foreach ($i in 1..100) {{ $all = @({children}); if ($all.Count -eq 0 -and -not (Get-Process -Id {pid})) {{ exit 0 }}; \
             $all | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}; Start-Sleep -Milliseconds 50 }}; exit 1"
        );
        let done = std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &end]).output().unwrap();
        assert!(done.status.success(), "the server {pid} still runs: {}", String::from_utf8_lossy(&done.stderr));
        return;
    }
    // An option for each column, since on macOS all after the first `=` is the heading.
    let children = std::process::Command::new("ps").args(["-A", "-o", "pid=", "-o", "ppid="]).output().unwrap();
    let children = String::from_utf8_lossy(&children.stdout).into_owned();
    let of = |l: &str| l.trim().split_once(' ').filter(|(_, parent)| parent.trim() == pid.to_string()).map(|(p, _)| p.to_string());
    let all: Vec<String> = children.lines().filter_map(of).chain([pid.to_string()]).collect();
    // One that ended by itself in this moment is no failure.
    let _ = std::process::Command::new("kill").arg("-9").args(&all).output().unwrap();
}

/// With the same owner, since the server refuses a folder of somebody else.
fn copy_folder(from: &Path, to: &Path) {
    if cfg!(unix) {
        let done = std::process::Command::new("cp").arg("-a").args([from, to]).output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        return;
    }
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let to = to.join(e.file_name());
        if e.path().is_dir() { copy_folder(&e.path(), &to) } else { std::fs::copy(e.path(), to).map(|_| ()).unwrap() }
    }
}

/// Puts the program files into this folder too, so that a program that a test starts there fetches nothing.
pub fn bring_programs(to: &Path) -> std::io::Result<()> {
    // Has them.
    let _server = server();
    bring(&folder().join(files::name()), &to.join(files::name()))
}

fn bring(from: &Path, to: &Path) -> std::io::Result<()> {
    // As root, the server runs as another user, who has to get to them.
    files::make(to, files::OPEN)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let to = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            bring(&e.path(), &to)?;
        } else if to.exists() {
            // Brought before. A copy would empty the link and with it the file for all tests.
        } else if cfg!(windows) || std::fs::hard_link(e.path(), &to).is_err() {
            // A link takes no space. But Windows doesn't delete one of a program that runs, be it by another name.
            std::fs::copy(e.path(), to)?;
        }
    }
    Ok(())
}

/// The part of a path that is there when its database is made. A program can ask for that before it makes the folder, and until then
/// another test must not take the database for one that is left over.
fn stands_for(folder: &Path) -> &Path {
    folder.ancestors().skip(1).find(|f| f.exists()).unwrap_or(folder)
}

fn client(server: &Server) -> Client {
    link::connect(&server.config("postgres"), true, None).unwrap()
}

fn run(client: &Client, sql: &str) -> Result<(), Error> {
    let done = wait(client.batch_execute(sql), MOST).ok_or(Error::Away("no answer".into()))?;
    done.map_err(|e| Error::Refused(crate::text(&e)))
}

/// The database that belongs to this folder, which is a new and empty one the first time. Another program that is given the
/// same folder gets the same one. Once the folder is gone, the next test takes the database away, be it of another program.
pub fn place(folder: &Path) -> Place {
    let server = server();
    // However its parts are put together: on Windows, `a/b` and `a\b` are the same.
    let folder = &folder.components().collect::<PathBuf>();
    // By its path, so that a program that a test starts finds it too.
    let sum = folder.to_string_lossy().bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    let name = format!("test_{sum:016x}");
    let mut made = MADE.lock().unwrap_or_else(PoisonError::into_inner);
    let made = made.get_or_insert_default();
    if !made.contains_key(folder) {
        let client = client(&server);
        made.retain(|_, (_, of)| of.exists());
        let all = "SELECT datname::text, shobj_description(oid, 'pg_database') FROM pg_database WHERE datname LIKE 'test\\_%'";
        for old in wait(client.query(all, &[]), MOST).unwrap().unwrap() {
            // One without a note is just being made.
            let (old, of): (String, Option<String>) = (old.get(0), old.get(1));
            if of.is_some_and(|f| !Path::new(&f).exists()) {
                // Another program can be at it too.
                let _ = run(&client, &format!("DROP DATABASE IF EXISTS {old} WITH (FORCE)"));
            }
        }
        if let Err(e) = run(&client, &format!("CREATE DATABASE {name}")) {
            assert!(e.to_string().contains("42P04"), "{e}");
        }
        let of = stands_for(folder);
        let _ = run(&client, &format!("COMMENT ON DATABASE {name} IS '{}'", of.to_string_lossy().replace('\'', "''")));
        made.insert(folder.into(), (name.clone(), of.into()));
    }
    Place { server: Some(server), named: None, database: name, mark: Arc::default() }
}

fn aside(place: &Place) -> Client {
    link::connect(&place.config("beside", ""), place.server.is_some(), None).unwrap()
}

/// Runs this beside everything else, as a program would that heeds no lock.
pub fn beside(place: &Place, sql: &str) {
    run(&aside(place), sql).unwrap();
}

/// The first column of each row, which has to be text.
pub fn ask(place: &Place, sql: &str) -> Vec<String> {
    let client = aside(place);
    let rows = wait(client.query(sql, &[]), MOST).unwrap().unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

/// All that is in the tables, to look for something that must not be there.
pub fn whole(place: &Place) -> String {
    let tables = "SELECT table_to_xml(oid, true, false, '')::text FROM pg_class WHERE relnamespace = 'misan'::regnamespace AND relkind IN ('r', 'p')";
    ask(place, tables).concat()
}

/// The folder with the files of its tables, with all in it that was written so far. Only for a server of ours.
pub fn files(place: &Place) -> PathBuf {
    beside(place, "CHECKPOINT");
    let number = ask(place, "SELECT oid::text FROM pg_database WHERE datname = current_database()");
    place.server.as_ref().unwrap().data().join("base").join(&number[0])
}

/// Copies all that is saved just now from one database to an empty one, as a power cut would leave it.
pub fn copy(from: &Place, to: &Place) {
    let (from, to) = (aside(from), aside(to));
    let get = |client: &Client, sql: &str| -> Vec<String> {
        wait(client.query(sql, &[]), MOST).unwrap().unwrap().iter().map(|r| r.get(0)).collect()
    };
    // Not the parts of a table that is split, since it has their rows too.
    let tables = "SELECT relname::text FROM pg_class WHERE relnamespace = 'misan'::regnamespace AND relkind IN ('r', 'p')
                  AND NOT relispartition ORDER BY relname";
    run(&from, "BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
    for table in get(&from, tables) {
        let rows = get(&from, &format!("SELECT coalesce(json_agg(t), '[]')::text FROM misan.{table} t")).remove(0);
        run(&to, &format!("DELETE FROM misan.{table}")).unwrap();
        let sql = format!("INSERT INTO misan.{table} SELECT * FROM json_populate_recordset(NULL::misan.{table}, $1::text::json)");
        wait(to.execute(&sql, &[&rows]), MOST).unwrap().unwrap();
    }
    // Numbers go on after those that are there.
    let columns = "SELECT format('SELECT setval(%L, (SELECT coalesce(max(%I), 0) + 1 FROM misan.%I), false)::text',
                          pg_get_serial_sequence('misan.' || table_name, column_name), column_name, table_name)
                   FROM information_schema.columns WHERE table_schema = 'misan'
                   AND pg_get_serial_sequence('misan.' || table_name, column_name) IS NOT NULL";
    for sql in get(&to, columns) {
        get(&to, &sql);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_database_of_a_folder_that_is_not_there_yet_stays_until_its_test_is_over() {
        let dir = tempfile::tempdir().unwrap();
        let early = super::place(&dir.path().join("data/sessions"));
        let is_there = || {
            let other = tempfile::tempdir().unwrap();
            let sql = format!("SELECT datname::text FROM pg_database WHERE datname = '{}'", early.database);
            super::ask(&super::place(&other.path().join("sessions")), &sql).len()
        };
        assert_eq!(is_there(), 1);
        drop(dir);
        assert_eq!(is_there(), 0);
    }

    #[test]
    fn program_files_that_were_brought_already_stay_whole() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        std::fs::create_dir_all(from.join("bin")).unwrap();
        std::fs::write(from.join("bin/server"), "whole").unwrap();
        for _ in 0..2 {
            super::bring(&from, &to).unwrap();
            for folder in [&from, &to] {
                assert_eq!(std::fs::read_to_string(folder.join("bin/server")).unwrap(), "whole", "{}", folder.display());
            }
        }
    }
}
