//! A PostgreSQL server of the harness's own, in a folder of its own. It listens on this computer only, behind a password that
//! is nowhere but in a file in that folder, never in the environment or the arguments of a program.
//!
//! All programs of the harness that use the folder share the server. The first one starts it and the last one stops it. One
//! that was killed can't, so then the next one does.

use crate::link::{self, Fault};
use crate::{files, Error};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener};
#[cfg(unix)]
use std::os::unix::{fs::MetadataExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
#[cfg(unix)]
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio_postgres::Config;

const USER: &str = "misan";
/// How long a start may take. After a crash, the server first goes through its log.
const START: Duration = Duration::from_secs(300);
/// How often to try again, for example if another program took the port, or parts of a killed server are still there.
const TRIES: u32 = 8;
/// From here on, a start begins a new file for the messages of the server.
const LOG: u64 = 1 << 20;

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

    /// With the program files in another folder, if they are there already.
    pub(crate) fn start_with(folder: &Path, programs: Option<&Path>, quick: bool, tell: &dyn Fn(&str)) -> Result<Server, Error> {
        let mut make = std::fs::DirBuilder::new();
        make.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
        let wrong = |e: io::Error| other(&format!("The folder of the database, {}", folder.display()), e);
        make.create(folder).map_err(wrong)?;
        let folder = plain(folder.canonicalize().map_err(wrong)?);
        // Before the lock, so that the lock is free when a start fails: the end of the server takes it again.
        let mut server;
        let _alone = alone(&folder)?;
        #[cfg(unix)]
        if let Some((user, group)) = instead_of_root(&folder) {
            // Before it is given away, and before the download.
            can_enter(folder.parent().unwrap_or(&folder), user, group)?;
            std::os::unix::fs::chown(&folder, Some(user), Some(group)).map_err(wrong)?;
        }
        let files = files::get(programs.unwrap_or(&folder), tell)?;
        let in_use = to_lock(&folder.join("in-use")).map_err(wrong)?;
        server = Server { bin: files.join("bin"), password: String::new(), in_use, quick, folder };
        server.with_data(tell)?;
        server.in_use.lock_shared().map_err(|e| other("The lock of the database", e))?;
        server.run()?;
        Ok(server)
    }

    /// Makes sure that it runs, since it can have crashed or been stopped, perhaps by the user.
    pub(crate) fn revive(&self) -> Result<(), Error> {
        let _alone = alone(&self.folder)?;
        self.run()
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
    fn settings(&self) -> String {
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
        all.map(|(name, value)| format!("-c {name}={value}")).join(" ")
    }

    fn program(&self, name: &str) -> Command {
        self.as_server(self.bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
    }

    /// A program with the rights of the server. Settings for PostgreSQL in the environment are for another one.
    fn as_server(&self, program: impl AsRef<OsStr>) -> Command {
        let mut c = Command::new(program);
        for (name, _) in std::env::vars_os().filter(|(n, _)| n.to_string_lossy().to_uppercase().starts_with("PG")) {
            c.env_remove(name);
        }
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

    /// Does it answer to this password? Nothing says so but that: a number of a process can belong to another one by now.
    fn answers(&self) -> Result<(), Fault> {
        link::connect(&self.config("postgres"), true, None).map(drop)
    }

    fn run(&self) -> Result<(), Error> {
        let (start, log) = (Instant::now(), self.folder.join("messages"));
        let mut tries = 0;
        let mut failed: Option<ExitStatus> = None;
        loop {
            let fault = match self.answers() {
                Ok(()) => return Ok(()),
                // It is still starting, or about to stop.
                Err(Fault::Busy(_)) if start.elapsed() < START => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(Fault::Busy(why) | Fault::Other(why)) => why,
            };
            if tries >= TRIES || tries > 0 && start.elapsed() > START {
                let last = std::fs::read(&log).unwrap_or_default();
                let last = String::from_utf8_lossy(&last);
                let last: Vec<_> = last.lines().rev().take(5).collect();
                let last: Vec<_> = last.into_iter().rev().collect();
                let what = failed.map_or(fault, |status| status.to_string());
                let hint = hint(&self.folder, cfg!(windows));
                return Err(Error::Other(format!("The database can't be started ({what}). {}{hint}", last.join(" | "))));
            }
            std::thread::sleep(Duration::from_millis(100) * tries);
            tries += 1;
            if std::fs::metadata(&log).is_ok_and(|m| m.len() > LOG) {
                // Something can still have it open. Then it grows on until the next start.
                let _ = std::fs::remove_file(&log);
            }
            self.free_number();
            let wrong = |e: io::Error| other("The database can't be started", e);
            // Freed again at once. If another program takes it in between, the next try has another one.
            let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|l| l.local_addr()).map_err(wrong)?.port();
            let mut c = self.program("pg_ctl");
            c.args(["start", "-w", "-t", &START.as_secs().to_string()]);
            c.arg("-o").arg(format!("-p {port} {}", self.settings())).arg("-D").arg(self.data());
            // The server keeps what it gets here, so waiting for the end of its output would never end.
            c.arg("-l").arg(&log).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            failed = Some(c.status().map_err(wrong)?).filter(|s| !s.success());
        }
    }

    /// After a crash, the file still has the number of the server's process. If another program has that number by now, PostgreSQL
    /// takes it for a server that runs, and won't start. It takes no notice of the number of who starts it, and what else keeps
    /// two servers apart stays in the file. Windows asks the process itself.
    fn free_number(&self) {
        let file = self.data().join("postmaster.pid");
        let Ok(text) = std::fs::read_to_string(&file) else { return };
        let Some((number, rest)) = text.split_once('\n') else { return };
        let Some((state, name)) = number.trim().parse().ok().and_then(process) else { return };
        if state == 'Z' || !name.contains("postgres") {
            // With the rights of the server, not with those of root: the file could be a link by now.
            let mut c = self.as_server("sh");
            c.args(["-c", "printf %s \"$1\" > \"$2\"", "sh", &format!("{}\n{rest}", std::process::id())]).arg(&file);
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
        // If it was killed, its number can be that of another program by now, which would be ended instead.
        if let Err(Fault::Other(_)) = self.answers() {
            return Ok(());
        }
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

/// The state and the name of the process with this number. On Linux, a thread has one too, and `ps` doesn't show it.
#[cfg(target_os = "linux")]
fn process(number: u32) -> Option<(char, String)> {
    let read = |what: &str| Some(String::from_utf8_lossy(&std::fs::read(format!("/proc/{number}/{what}")).ok()?).into_owned());
    // The state comes after the name, which is in brackets and can hold some itself.
    Some((read("stat")?.rsplit_once(')')?.1.trim().chars().next()?, read("comm")?))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process(number: u32) -> Option<(char, String)> {
    // An option for each column, since all after the first `=` is the heading.
    let said = Command::new("ps").args(["-ww", "-o", "stat=", "-o", "comm=", "-p", &number.to_string()]).output().ok()?;
    let said = String::from_utf8_lossy(&said.stdout).into_owned();
    let (state, name) = said.trim().split_once(' ')?;
    Some((state.chars().next()?, name.into()))
}

#[cfg(not(unix))]
fn process(_: u32) -> Option<(char, String)> {
    None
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
    let of = std::fs::metadata(folder).ok()?;
    if of.uid() != 0 {
        return Some((of.uid(), of.gid()));
    }
    let all = std::fs::read_to_string("/etc/passwd").ok()?;
    let find = |name: &str| {
        let mut parts = all.lines().find(|l| l.split(':').next() == Some(name))?.split(':').skip(2);
        Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
    };
    find("postgres").or_else(|| find("nobody"))
}

/// Whether this user can enter the folder, as the programs of PostgreSQL have to.
#[cfg(unix)]
fn can_enter(folder: &Path, user: u32, group: u32) -> Result<(), Error> {
    let done = Command::new("sh").args(["-c", ":"]).current_dir(folder).uid(user).gid(group).status();
    done.map(drop).map_err(|e| {
        Error::Other(format!(
            "The database can't be in {}: this program runs as root, which PostgreSQL refuses. So its server has to run as \
             the user with the number {user}, who can't enter that folder ({e}). Name another folder, or don't run this \
             program as root.",
            folder.display()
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
}
