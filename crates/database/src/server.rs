//! A PostgreSQL server of the harness's own, in a folder of its own. It listens on this computer only, behind a password that
//! is nowhere but in a file in that folder, never in the environment or the arguments of a program.
//!
//! All programs of the harness that use the folder share the server. The first one starts it and the last one stops it. One
//! that was killed can't, so then the next one does.

use crate::link::{self, Fault};
use crate::started::{booted, Started};
use crate::{files, wait, Error};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
#[cfg(unix)]
use std::fs::TryLockError;
use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener};
#[cfg(unix)]
use std::os::unix::{fs::MetadataExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::Sender;
#[cfg(unix)]
use std::sync::OnceLock;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio_postgres::{Client, Config, Notification};

const USER: &str = "misan";
/// How long a start may take. After a crash, the server first goes through its log.
const START: Duration = Duration::from_secs(300);
/// How often to try again, for example if another program took the port, or parts of a killed server are still there.
const TRIES: u32 = 8;
/// How long to wait for the parts of a killed server that are still there, and for an answer about its folder.
const GONE: Duration = Duration::from_secs(10);
/// The variables that the programs of the server get if they are there, in capital letters. All others are nobody's business
/// there: as root, the server runs with an account that others can have too, and the harness has keys in some of them.
const VARIABLES: &[&str] = if cfg!(windows) {
    &[
        "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "COMSPEC", "PATH", "PATHEXT", "TEMP", "TMP", "USERNAME", "USERDOMAIN", "USERPROFILE",
        "APPDATA", "LOCALAPPDATA", "PROGRAMDATA", "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS",
    ]
} else {
    &["PATH", "TMPDIR", "TZ", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"]
};
/// From here on, a start begins a new file for the messages of the server.
const LOG: u64 = 1 << 20;

/// How many servers this program uses just now.
static USED: Mutex<usize> = Mutex::new(0);
static LET_GO: Condvar = Condvar::new();

#[derive(Debug)]
struct Uses;

impl Uses {
    fn new() -> Uses {
        *USED.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Uses
    }
}

impl Drop for Uses {
    fn drop(&mut self) {
        *USED.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        LET_GO.notify_all();
    }
}

/// For the end of a program that has let go of all that it knows of: waits until no thread uses a database of ours any more either,
/// at most this long. Whoever has the last copy stops the server, and could not do that once the program has ended. Says whether it
/// came to that.
pub fn all_let_go(most: Duration) -> bool {
    let used = USED.lock().unwrap_or_else(PoisonError::into_inner);
    let used = LET_GO.wait_timeout_while(used, most, |n| *n > 0).unwrap_or_else(PoisonError::into_inner).0;
    *used == 0
}

/// What a program needs in order to use the server of a folder.
#[derive(Debug)]
pub struct Server {
    folder: PathBuf,
    bin: PathBuf,
    password: String,
    /// Locked, but not alone, as long as this program uses the server.
    in_use: File,
    /// It doesn't wait until the disk has what was saved. That survives a crash of the server, but not one of the computer. For
    /// tests.
    quick: bool,
    /// Goes only after the server was stopped, if nobody else uses it.
    _uses: Uses,
}

fn other(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Other(format!("{what}: {e}"))
}

/// A new file for the user's account only, or for the user that the server runs as. On Windows, a file has the rights of its
/// folder. If anything is there already, be it a link, this fails: as root, it could lead to any file.
fn new(path: &Path) -> io::Result<File> {
    let mut file = OpenOptions::new();
    file.create_new(true).read(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    let file = file.open(path)?;
    #[cfg(unix)]
    if let Some((user, group)) = path.parent().and_then(instead_of_root) {
        std::os::unix::fs::fchown(&file, Some(user), Some(group))?;
    }
    Ok(file)
}

/// A file that is there only to be locked.
fn to_lock(path: &Path) -> io::Result<File> {
    match new(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => OpenOptions::new().read(true).write(true).open(path),
        done => done,
    }
}

impl Server {
    /// Starts the server of this folder, unless it runs already. The first time, this fetches PostgreSQL and takes a while.
    pub fn start(folder: &Path, tell: &dyn Fn(&str)) -> Result<Server, Error> {
        Server::start_with(folder, None, false, tell)
    }

    /// The same with the program files in another folder, which servers of many folders can share. If they aren't there yet, they
    /// are fetched into it.
    pub fn start_with_programs(folder: &Path, programs: &Path, tell: &dyn Fn(&str)) -> Result<Server, Error> {
        Server::start_with(folder, Some(programs), false, tell)
    }

    pub(crate) fn start_with(folder: &Path, programs: Option<&Path>, quick: bool, tell: &dyn Fn(&str)) -> Result<Server, Error> {
        let wrong = |e: io::Error| other(&format!("The folder of the database, {}", folder.display()), e);
        // What can be in the way is looked for before anything is made.
        let real = real(folder).map_err(wrong)?;
        if let Some(c) = replaced(&real, cfg!(windows)) {
            return Err(Error::Other(format!(
                "The database can't be in {}: PostgreSQL uses a shell, which would not take the character {c} in this name as \
                 it is. Name another folder.",
                real.display()
            )));
        }
        no_link(&real)?;
        #[cfg(unix)]
        if let Some((user, group)) = instead_of_root(&real) {
            can_enter(&real, user, group)?;
            // The server's user has to get through those of root too, but needn't see what is in them.
            files::make(real.parent().unwrap_or(&real), "066").map_err(wrong)?;
        }
        let mut make = std::fs::DirBuilder::new();
        make.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
        make.create(folder).map_err(wrong)?;
        let folder = plain(folder.canonicalize().map_err(wrong)?);
        // Before the lock, so that the lock is free when a start fails: the end of the server takes it again.
        let mut server;
        let _alone = alone(&folder)?;
        let files = match programs.map(self::real).transpose().map_err(wrong)?.filter(|p| *p != folder) {
            None => files::get(&folder, tell)?,
            Some(programs) => files_of(&programs, tell)?,
        };
        // Only now, so that the server's user can't lead root elsewhere while it unpacks.
        #[cfg(unix)]
        if let Some((user, group)) = instead_of_root(&folder) {
            std::os::unix::fs::chown(&folder, Some(user), Some(group)).map_err(wrong)?;
        }
        let in_use = to_lock(&folder.join("in-use")).map_err(wrong)?;
        server = Server { bin: files.join("bin"), password: String::new(), in_use, quick, folder, _uses: Uses::new() };
        server.with_data(tell)?;
        server.in_use.lock_shared().map_err(|e| other("The lock of the database", e))?;
        server.run()?;
        Ok(server)
    }

    /// Makes sure that it runs, since it can have crashed or been stopped, perhaps by the user.
    pub(crate) fn revive(&self) -> Result<(), Error> {
        no_link(&self.folder)?;
        let _alone = alone(&self.folder)?;
        self.run()
    }

    /// Where its data, its password and its programs lie.
    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    /// The port that it listens on now, or did when it was killed. Each start takes another one, and any program can do that, so
    /// this is looked up for each line and never remembered.
    pub(crate) fn port(&self) -> Option<u16> {
        let file = std::fs::read_to_string(self.data().join("postmaster.pid")).ok()?;
        file.lines().nth(3)?.trim().parse().ok()
    }

    /// How to connect to it as its only user, to this database. Nothing listens on port 0.
    pub(crate) fn config(&self, database: &str) -> Config {
        let mut c = Config::new();
        c.host("127.0.0.1").port(self.port().unwrap_or(0)).user(USER).password(&self.password).dbname(database);
        c
    }

    pub(crate) fn data(&self) -> PathBuf {
        self.folder.join("data")
    }

    /// Makes the folder with the data the first time, in one step: half of one would be taken for a whole one.
    fn with_data(&mut self, tell: &dyn Fn(&str)) -> Result<(), Error> {
        let (data, password) = (self.data(), self.folder.join("password"));
        let wrong = |e: io::Error| other("The database can't be set up", e);
        if !data.is_dir() {
            tell("Setting up the database");
            let mut random = [0; 24];
            getrandom::fill(&mut random).map_err(|e| other("The database can't be set up", e))?;
            let random: String = random.iter().map(|b| format!("{b:02x}")).collect();
            // From a set-up that broke off.
            let _ = std::fs::remove_file(&password);
            let half = self.folder.join("data.new");
            let _ = std::fs::remove_dir_all(&half);
            new(&password).and_then(|mut f| f.write_all(random.as_bytes()).and_then(|()| f.sync_all())).map_err(wrong)?;
            let mut c = self.program("initdb");
            c.arg("-D").arg(&half).arg("--pwfile").arg(&password).args(["-U", USER, "--auth=scram-sha-256"]);
            // Sorted by bytes on every system. The harness folds the words of a search itself.
            c.args(["--encoding=UTF8", "--locale=C", "--no-instructions"]);
            if self.quick {
                c.arg("--no-sync");
            }
            let done = c.stdin(Stdio::null()).output().map_err(wrong)?;
            if !done.status.success() {
                return Err(Error::Other(format!("The database can't be set up. {}", why(&done, &self.folder))));
            }
            files::moved(&half, &data).map_err(wrong)?;
        }
        self.password = std::fs::read_to_string(password).map_err(|e| other("The password of the database", e))?.trim().into();
        Ok(())
    }

    /// What differs from how PostgreSQL comes. It goes through a shell, so no value may hold a space or anything that `sh` or
    /// `cmd` could take for more than text. Not in a file, since the server's user could turn that into a link, and root would
    /// write where it leads.
    fn settings(&self, is_windows: bool) -> String {
        let safe = if self.quick { "off" } else { "on" };
        let all = [
            ("listen_addresses", "127.0.0.1"),
            ("unix_socket_directories", ""),
            ("fsync", safe),
            ("full_page_writes", safe),
            ("synchronous_commit", "on"),
            // No other server copies this one. A small log that is deleted when done, not kept for later use, so that deleted
            // text doesn't stay in it for long.
            ("wal_level", "minimal"),
            ("max_wal_senders", "0"),
            ("wal_recycle", "off"),
            ("min_wal_size", "32MB"),
            ("max_wal_size", "256MB"),
            ("shared_buffers", "64MB"),
            ("jit", "off"),
            // The messages must hold no text of the user.
            ("log_min_messages", "warning"),
            ("log_checkpoints", "off"),
            ("log_min_error_statement", "panic"),
            ("log_error_verbosity", "terse"),
            ("log_parameter_max_length", "0"),
            ("log_parameter_max_length_on_error", "0"),
        ];
        // By default, Windows writes the log with `open_datasync`, which can leave it in the cache of the disk, and so lose what
        // was saved in a power cut. The manual says so, and names this instead ("Reliability").
        let more = is_windows.then_some(("wal_sync_method", "fsync"));
        all.into_iter().chain(more).map(|(name, value)| format!("-c {name}={value}")).collect::<Vec<_>>().join(" ")
    }

    fn program(&self, name: &str) -> Command {
        self.as_server(self.bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
    }

    /// A program with the rights of the server, and with no more of our variables than it needs.
    fn as_server(&self, program: impl AsRef<OsStr>) -> Command {
        let mut c = Command::new(program);
        c.env_clear().envs(std::env::vars_os().filter(|(n, _)| is_needed(&n.to_string_lossy())));
        c.env("LC_ALL", "C").current_dir(&self.folder);
        // PostgreSQL refuses to run as root, so then it runs as the user that the folder belongs to.
        #[cfg(unix)]
        if let Some((user, group)) = instead_of_root(&self.folder) {
            c.uid(user).gid(group);
        }
        // A window of its own that isn't shown, else Ctrl+C in that of the harness would stop the server too.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        c
    }

    /// A line to it, and to no other: a copy of the folder names the same port and has the same password.
    pub(crate) fn connect(&self, config: &Config, wakes: Option<Sender<Notification>>) -> Result<Client, Fault> {
        let client = link::connect(config, true, wakes)?;
        if self.is_of(&client)? { Ok(client) } else { Err(Fault::Elsewhere) }
    }

    /// Whether this server works on our folder: does it see a time that we give to a file there just now? What the files hold
    /// says nothing, since a copy holds the same. A new file would say it too, but a full disk may have no room for one. The name
    /// that the server has for the folder can be another one in a container, or after the folder was moved, and on Windows it
    /// can come in letters that nobody can read.
    fn is_of(&self, client: &Client) -> Result<bool, Fault> {
        // Each start makes this file anew, so not even a copy by hard links shares it for long.
        let path = self.data().join("postmaster.pid");
        let unclear = |e: String| Fault::Unclear(format!("The folder of the database can't be compared by {}: {e}", path.display()));
        let file = match OpenOptions::new().read(true).write(true).open(&path) {
            // The server ended in this moment.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Fault::Other(e.to_string())),
            done => done.and_then(|f| self.of_server(f)).map_err(|e| unclear(e.to_string()))?,
        };
        let start = Instant::now();
        while start.elapsed() < GONE {
            // Any time between 1987 and 2021. An even second, since some disks keep no others.
            let random = getrandom::u64().map_err(|e| unclear(e.to_string()))?;
            let time = UNIX_EPOCH + Duration::from_secs((1 << 29) + (random >> 35) * 2);
            file.set_modified(time).map_err(|e| unclear(e.to_string()))?;
            let sql = "SELECT extract(epoch FROM (pg_stat_file('postmaster.pid', true)).modification)::bigint";
            let seen: Option<i64> = match wait(client.query_one(sql, &[]), GONE) {
                Some(Ok(row)) => row.get(0),
                Some(Err(e)) => return Err(Fault::Other(link::text(&e))),
                None => return Err(Fault::Other("The server doesn't answer.".into())),
            };
            if seen.and_then(|s| u64::try_from(s).ok()).map(|s| UNIX_EPOCH + Duration::from_secs(s)) == Some(time) {
                return Ok(true);
            }
            // Only if it is still ours. Another program can have given it a time of its own in between.
            if file.metadata().and_then(|m| m.modified()).map_err(|e| unclear(e.to_string()))? == time {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(random % 8));
        }
        Err(unclear("its time doesn't stay as it is set".into()))
    }

    /// Only a file of the server's user, if this program runs as root: the folder is that user's, who could have put a link there
    /// to one that is nobody else's business.
    fn of_server(&self, file: File) -> io::Result<File> {
        let of = file.metadata()?;
        #[cfg(unix)]
        if instead_of_root(&self.folder).is_some_and(|(user, _)| of.uid() != user) {
            return Err(io::Error::other("it belongs to another user than the server"));
        }
        if of.is_file() { Ok(file) } else { Err(io::Error::other("it is no file")) }
    }

    /// Does it answer to this password? Nothing says so but that: a number of a process can belong to another one by now.
    fn answers(&self) -> Result<(), Fault> {
        self.connect(&self.config("postgres"), None).map(drop)
    }

    /// The lock that says to all containers of this computer that a server works on these data. The server gets it too, with all
    /// of its processes, so it is free once the last of them is gone, however that ended. Nothing if it isn't.
    #[cfg(unix)]
    fn lock_data(&self) -> Result<Option<File>, Error> {
        let wrong = |e: io::Error| other(&format!("The lock of the server, {}", self.folder.join("runs").display()), e);
        let file = to_lock(&self.folder.join("runs")).and_then(|f| self.of_server(f)).map_err(wrong)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(wrong(e)),
        }
    }

    fn started_on(&self) -> PathBuf {
        self.folder.join("started-on")
    }

    /// Where the last start was, if that is known.
    fn last_start(&self) -> Option<Started> {
        std::fs::read_to_string(self.started_on()).ok().map(|t| Started::read(&t))
    }

    /// Refuses data on which a server may work that can't be seen from here.
    fn is_nowhere_else(&self) -> Result<(), Error> {
        let (Some(last), true) = (self.last_start(), self.data().join("postmaster.pid").exists()) else { return Ok(()) };
        if !last.may_run_elsewhere(&Started::here_and_now(), booted()) {
            return Ok(());
        }
        Err(Error::Other(format!(
            "The database in {} was last started on another computer or in another container ({}), and didn't end there as it \
             should. It may still run there, and a second server would destroy the data. End the program there. If you are sure \
             that it doesn't run any more, or if this folder is a copy, delete {} and start again.",
            self.folder.display(),
            last.name,
            self.started_on().display()
        )))
    }

    /// Notes that it is started here. Before the start, so that there is no server without it.
    fn note_start(&self) -> io::Result<()> {
        let half = self.folder.join("started-on.new");
        let _ = std::fs::remove_file(&half);
        new(&half).and_then(|mut f| f.write_all(Started::here_and_now().text().as_bytes()).and_then(|()| f.sync_all()))?;
        files::moved(&half, &self.started_on())
    }

    fn run(&self) -> Result<(), Error> {
        let (start, log) = (Instant::now(), self.folder.join("messages"));
        let mut tries = 0;
        let (mut started, mut failed) = (false, None::<ExitStatus>);
        #[cfg(unix)]
        let mut held = None;
        loop {
            let (mut give_up, mut theirs) = (false, false);
            let fault = match self.answers() {
                Ok(()) => return Ok(()),
                // It is still starting, or about to stop.
                Err(Fault::Busy(_)) if start.elapsed() < START => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(Fault::Refused(why)) => {
                    // If it is ours, another start can't change that. Else, another PostgreSQL got the port since. On Windows, only
                    // a start tells which it is, since that fails if ours runs.
                    give_up = started || self.process().is_some_and(|(a, _)| self.is_ours(&a)) || cfg!(windows) && tries > 0;
                    why
                }
                Err(e @ Fault::Elsewhere) => {
                    // It has the port, so ours is gone, and the number is that of the other one too.
                    theirs = true;
                    e.why()
                }
                Err(Fault::Unclear(why)) => {
                    // As below: elsewhere, `leave` ends it.
                    if started && cfg!(windows) {
                        let _ = self.stop();
                    }
                    return Err(Error::Other(format!(
                        "A server with the password of the database in {} runs, but whether it works on this folder can't be found \
                         out. {why}",
                        self.folder.display()
                    )));
                }
                Err(Fault::Busy(why) | Fault::Other(why)) => why,
            };
            if give_up || tries >= TRIES || tries > 0 && start.elapsed() > START {
                let last = std::fs::read(&log).unwrap_or_default();
                let last = String::from_utf8_lossy(&last);
                let last: Vec<_> = last.lines().rev().take(5).collect();
                let last: Vec<_> = last.into_iter().rev().collect();
                let what = failed.map_or(fault, |status| status.to_string());
                let hint = hint(&self.folder, cfg!(windows));
                // One that this call started can still run, for example with another password. Elsewhere, `leave` finds that out.
                if started && cfg!(windows) {
                    let _ = self.stop();
                }
                return Err(Error::Other(format!("The database can't be started ({what}). {}{hint}", last.join(" | "))));
            }
            #[cfg(unix)]
            let Some(lock) = self.lock_data()? else {
                if held.get_or_insert_with(Instant::now).elapsed() < GONE {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                return Err(Error::Other(format!(
                    "The database in {} is still in use by a server that can't be reached from here ({fault}). It may run in \
                     another container that shares this folder. A second server would destroy the data, so none was started. End \
                     the program there first, or name another folder.",
                    self.folder.display()
                )));
            };
            self.is_nowhere_else()?;
            std::thread::sleep(Duration::from_millis(100) * tries);
            tries += 1;
            if std::fs::metadata(&log).is_ok_and(|m| m.len() > LOG) {
                // Something can still have it open. Then it grows on until the next start.
                let _ = std::fs::remove_file(&log);
            }
            self.free_number(theirs);
            let wrong = |e: io::Error| other("The database can't be started", e);
            self.note_start().map_err(wrong)?;
            // Freed again at once. If another program takes it in between, the next try has another one.
            let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|l| l.local_addr()).map_err(wrong)?.port();
            #[cfg(unix)]
            let mut c = {
                // It gets the lock as a file that it doesn't know of. Its first three are taken by what it reads and writes.
                let mut c = self.as_server("sh");
                c.args(["-c", "exec \"$@\" 3<&0 < /dev/null", "sh"]).arg(self.bin.join("pg_ctl")).stdin(lock);
                c
            };
            #[cfg(not(unix))]
            let mut c = self.program("pg_ctl");
            c.args(["start", "-w", "-t", &START.as_secs().to_string()]);
            c.arg("-o").arg(format!("-p {port} {}", self.settings(cfg!(windows)))).arg("-D").arg(self.data());
            // The server keeps what it gets here, so waiting for the end of its output would never end.
            c.arg("-l").arg(&log);
            #[cfg(not(windows))]
            let done = c.stdout(Stdio::null()).stderr(Stdio::null()).status();
            // It goes on after us, so it must get no handle of ours. `Command` passes on all, also with nothing as its output,
            // and a file that our output goes to could then not be moved while it runs.
            #[cfg(windows)]
            let done = misan_apart::status(&c);
            failed = Some(done.map_err(wrong)?).filter(|s| !s.success());
            started |= failed.is_none();
        }
    }

    /// The arguments of the process that has the number of our server now, and the rest of the file with that number. Only the
    /// arguments say whether it is our server, since that of another folder can have the number too. The system may refuse to
    /// tell in which folder it works.
    fn process(&self) -> Option<(String, String)> {
        let text = std::fs::read_to_string(self.data().join("postmaster.pid")).ok()?;
        let (number, rest) = text.split_once('\n')?;
        Some((arguments(number.trim().parse().ok()?)?, rest.into()))
    }

    fn is_ours(&self, arguments: &str) -> bool {
        arguments.contains(&format!(" -D {} ", self.data().to_string_lossy()))
    }

    /// After a crash, the file still has the number of the server's process. If another program has that number by now, PostgreSQL
    /// takes it for a server that runs, and won't start. It takes no notice of the number of who starts it, and what else keeps
    /// two servers apart stays in the file. On Windows it asks through a pipe that only programs of PostgreSQL have. So
    /// there, only one of those can be in the way. It still is, unless it is known that the number is `theirs`: that of the server
    /// of another folder, from which this one was copied.
    fn free_number(&self, theirs: bool) {
        let file = self.data().join("postmaster.pid");
        let Ok(text) = std::fs::read_to_string(&file) else { return };
        if text.is_empty() && cfg!(unix) {
            // From a full disk or a power cut. PostgreSQL won't start with it, since another server could be about to write into it.
            // But that would have the lock.
            let _ = self.as_server("rm").arg("-f").arg(&file).stdin(Stdio::null()).stderr(Stdio::null()).status();
            return;
        }
        let is_other = theirs || self.process().is_some_and(|(a, _)| !self.is_ours(&a));
        if let Some((_, rest)) = text.split_once('\n').filter(|_| is_other) {
            let new = format!("{}\n{rest}", std::process::id());
            if cfg!(windows) {
                let half = file.with_extension("new");
                let _ = std::fs::write(&half, new).and_then(|()| files::moved(&half, &file));
                return;
            }
            // With the rights of the server, not with those of root: the file could be a link by now. In one step, else a full disk
            // would leave it empty.
            let mut c = self.as_server("sh");
            let write = "umask 077; [ ! -L \"$2\" ] && printf %s \"$1\" > \"$2.new\" && mv -f \"$2.new\" \"$2\"";
            c.args(["-c", write, "sh", &new]).arg(file);
            let _ = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    }

    /// Stops it if no other program uses it.
    fn leave(&self) -> io::Result<()> {
        let _alone = alone(&self.folder).map_err(io::Error::other)?;
        self.in_use.unlock()?;
        if self.in_use.try_lock().is_err() {
            return Ok(());
        }
        // If it was killed, its number can be that of another program by now, which would be ended instead. One that is there but
        // refuses our password has nobody else to end it.
        let is_away = matches!(self.answers(), Err(Fault::Refused(_) | Fault::Unclear(_) | Fault::Other(_) | Fault::Elsewhere));
        if is_away && !self.process().is_some_and(|(a, _)| self.is_ours(&a)) {
            return Ok(());
        }
        // In another container, its number is that of another program here, which would be ended instead. Whoever uses it next there
        // ends it.
        if self.last_start().is_some_and(|l| !l.has_the_processes_of(&Started::here_and_now())) {
            return Ok(());
        }
        self.stop()
    }

    fn stop(&self) -> io::Result<()> {
        let mut c = self.program("pg_ctl");
        c.args(["stop", "-w", "-t", "60", "-m", "fast", "-D"]).arg(self.data());
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|_| ())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Whoever starts next finds out what is wrong.
        let _ = self.leave();
    }
}

/// Whether the programs of the server get this variable.
fn is_needed(name: &str) -> bool {
    VARIABLES.contains(&if cfg!(windows) { name.to_uppercase() } else { name.into() }.as_str())
}

/// The program files in a folder that isn't that of the server. Those who start the servers of other folders can be at it too.
fn files_of(programs: &Path, tell: &dyn Fn(&str)) -> Result<PathBuf, Error> {
    if let Some(there) = files::there(programs) {
        return Ok(there);
    }
    files::make(programs, files::OPEN).map_err(|e| other(&format!("The folder {}", programs.display()), e))?;
    let _alone = alone(programs)?;
    files::get(programs, tell)
}

/// Only one program at a time sets up, starts or stops the server.
fn alone(folder: &Path) -> Result<File, Error> {
    let file = to_lock(&folder.join("starting")).and_then(|f| f.lock().map(|()| f));
    file.map_err(|e| other("The lock of the database", e))
}

/// What a program of PostgreSQL said when it failed.
fn why(done: &Output, folder: &Path) -> String {
    // Windows says no more than this number if a library is missing.
    if done.status.code() == Some(0xC000_0135_u32 as i32) {
        return "PostgreSQL needs the Microsoft Visual C++ Redistributable: https://aka.ms/vs/17/release/vc_redist.x64.exe".into();
    }
    let said = String::from_utf8_lossy(&done.stderr);
    format!("{} ({}){}", said.trim().replace('\n', " | "), done.status, hint(folder, cfg!(windows)))
}

/// What may be the reason that something failed. On Windows, PostgreSQL gets its arguments in the letters of the system's code
/// page, so it can't find a folder whose name has others.
fn hint(folder: &Path, is_windows: bool) -> String {
    let folder = folder.to_string_lossy();
    if !is_windows || folder.is_ascii() {
        return String::new();
    }
    format!(
        " The reason may be the name of the folder, {folder}: PostgreSQL may not understand all of its letters. \
         If so, name another folder that only you can read, with plain letters from a to z."
    )
}

/// The arguments of the process with this number, with spaces between them. One that has ended but still has its number has none.
/// On Linux, a thread has a number too, and `ps` doesn't show it.
#[cfg(target_os = "linux")]
fn arguments(number: u32) -> Option<String> {
    Some(String::from_utf8_lossy(&std::fs::read(format!("/proc/{number}/cmdline")).ok()?).replace('\0', " "))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn arguments(number: u32) -> Option<String> {
    let said = Command::new("ps").args(["-ww", "-o", "args=", "-p", &number.to_string()]).output().ok()?;
    Some(String::from_utf8_lossy(&said.stdout).into_owned()).filter(|_| said.status.success())
}

#[cfg(not(unix))]
fn arguments(_: u32) -> Option<String> {
    None
}

/// The real path of a folder that need not be there yet, as PostgreSQL understands it.
pub fn real(folder: &Path) -> io::Result<PathBuf> {
    let folder = std::path::absolute(folder)?;
    let mut missing = vec![];
    for around in folder.ancestors() {
        match around.canonicalize() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => missing.extend(around.components().next_back()),
            Err(e) => return Err(e),
            Ok(there) => return Ok(plain(there).components().chain(missing.into_iter().rev()).collect()),
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

/// Refuses data behind a link. What keeps two servers apart lies beside the data, so another folder with such a link, as a copy has
/// one, would start a second server on them. With the disk behind the link away, a new database would even take its place.
fn no_link(folder: &Path) -> Result<(), Error> {
    let data = folder.join("data");
    if !data.is_symlink() {
        return Ok(());
    }
    Err(Error::Other(format!(
        "The database can't be used, since {} is a link: two servers could then work on the same data and destroy them. Put the \
         data themselves there. If they are to lie elsewhere, move the whole folder {} and name the new one, or leave a link to \
         that.",
        data.display(),
        folder.display()
    )))
}

/// The first character of this path that a shell replaces even between double quotes. PostgreSQL puts the path between those,
/// into a line for `sh` or `cmd`. It also writes the path into a file, as one line, so a line break is refused too.
fn replaced(folder: &Path, is_windows: bool) -> Option<char> {
    let all: &[char] = if is_windows { &['%', '"'] } else { &['$', '`', '"', '\\', '\n'] };
    folder.to_string_lossy().chars().find(|c| all.contains(c))
}

/// Windows puts `\\?\` before a real path, which PostgreSQL doesn't understand.
fn plain(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if cfg!(windows) && !rest.starts_with("UNC") => rest.into(),
        _ => path,
    }
}

/// Whether this program runs as root. The files in the folder don't tell, since somebody else can have made them.
#[cfg(unix)]
fn is_root() -> bool {
    static IS: OnceLock<bool> = OnceLock::new();
    *IS.get_or_init(|| Command::new("id").arg("-u").output().is_ok_and(|o| o.stdout.trim_ascii() == b"0"))
}

/// The user and group for the server if this program runs as root, as in many containers.
#[cfg(unix)]
fn instead_of_root(folder: &Path) -> Option<(u32, u32)> {
    if !is_root() {
        return None;
    }
    if let Some(of) = std::fs::metadata(folder).ok().filter(|of| of.uid() != 0) {
        return Some((of.uid(), of.gid()));
    }
    let all = std::fs::read_to_string("/etc/passwd").ok()?;
    let find = |name: &str| {
        let mut parts = all.lines().find(|l| l.split(':').next() == Some(name))?.split(':').skip(2);
        Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
    };
    find("postgres").or_else(|| find("nobody"))
}

/// Whether this user can enter the nearest folder that is there around that of the database. The programs of PostgreSQL have to.
#[cfg(unix)]
fn can_enter(database: &Path, user: u32, group: u32) -> Result<(), Error> {
    let around = database.ancestors().skip(1).find(|f| f.exists()).unwrap_or(database);
    let path = std::env::vars_os().filter(|(n, _)| is_needed(&n.to_string_lossy()));
    let done = Command::new("sh").args(["-c", ":"]).env_clear().envs(path).current_dir(around).uid(user).gid(group).status();
    done.map(drop).map_err(|e| {
        Error::Other(format!(
            "The database can't be in {}: this program runs as root, which PostgreSQL refuses. So its server has to run as \
             the user with the number {user}, who can't enter {} ({e}). Name another folder, or don't run this program as root.",
            database.display(),
            around.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_on_windows_letters_that_are_not_plain_are_named_as_a_possible_reason() {
        for (folder, is_windows, has_one) in [
            (r"C:\Users\Żółw\.misan", true, true),
            (r"C:\Users\me\.misan", true, false),
            ("/home/Żółw/.misan", false, false),
        ] {
            let hint = hint(Path::new(folder), is_windows);
            assert_eq!(hint.contains(folder) && hint.contains("another folder"), has_one, "{hint}");
            assert_eq!(hint.is_empty(), !has_one);
        }
    }

    /// By default, Windows uses `open_datasync`, which can leave what was saved in the cache of the disk.
    #[test]
    fn only_on_windows_the_log_is_written_through_the_cache_of_the_disk_by_a_setting() {
        let dir = tempfile::tempdir().unwrap();
        let in_use = to_lock(&dir.path().join("in-use")).unwrap();
        let (folder, bin) = (dir.path().to_path_buf(), dir.path().to_path_buf());
        // Not dropped, since it would look for a server to stop.
        let server = std::mem::ManuallyDrop::new(Server { folder, bin, password: String::new(), in_use, quick: false, _uses: Uses::new() });
        assert!(server.settings(true).ends_with(" -c wal_sync_method=fsync"), "{}", server.settings(true));
        assert!(!server.settings(false).contains("wal_sync_method"));
    }

    #[test]
    fn what_a_shell_would_replace_is_found() {
        for (folder, is_windows, found) in [
            ("/home/me/it's (a) folder & more; 100%!", false, None),
            ("/home/$me", false, Some('$')),
            ("/home/`me`", false, Some('`')),
            ("/home/\"me", false, Some('"')),
            ("/home/me\\", false, Some('\\')),
            ("/home/me\n", false, Some('\n')),
            (r"C:\Users\it's (a) folder & $more ^`", true, None),
            (r"C:\Users\%me%", true, Some('%')),
        ] {
            assert_eq!(replaced(Path::new(folder), is_windows), found, "{folder}");
        }
    }

    #[test]
    fn the_real_path_of_a_folder_that_is_not_there_yet_is_known() {
        let dir = tempfile::tempdir().unwrap();
        let there = plain(dir.path().canonicalize().unwrap());
        assert_eq!(real(&dir.path().join("a/b")).unwrap(), there.join("a").join("b"));
        assert_eq!(real(dir.path()).unwrap(), there);
    }
}
