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
        let files = files::get(programs.unwrap_or(&folder), tell)?;
        // Only now, so that the server's user can't lead root elsewhere while it unpacks.
        #[cfg(unix)]
        if let Some((user, group)) = instead_of_root(&folder) {
            std::os::unix::fs::chown(&folder, Some(user), Some(group)).map_err(wrong)?;
        }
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
        let (mut started, mut failed) = (false, None::<ExitStatus>);
        loop {
            let mut give_up = false;
            let fault = match self.answers() {
                Ok(()) => return Ok(()),
                // It is still starting, or about to stop.
                Err(Fault::Busy(_)) if start.elapsed() < START => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(Fault::Refused(why)) => {
                    // Another start can't change that.
                    give_up = true;
                    why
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
    /// there, only one of those can be in the way, and still is.
    fn free_number(&self) {
        let Some((arguments, rest)) = self.process() else { return };
        if !self.is_ours(&arguments) {
            // With the rights of the server, not with those of root: the file could be a link by now.
            let mut c = self.as_server("sh");
            c.args(["-c", "printf %s \"$1\" > \"$2\"", "sh", &format!("{}\n{rest}", std::process::id())]);
            c.arg(self.data().join("postmaster.pid"));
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
        if matches!(self.answers(), Err(Fault::Refused(_) | Fault::Other(_))) && !self.process().is_some_and(|(a, _)| self.is_ours(&a)) {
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

/// The real path of a folder that need not be there yet.
fn real(folder: &Path) -> io::Result<PathBuf> {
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
    let done = Command::new("sh").args(["-c", ":"]).current_dir(around).uid(user).gid(group).status();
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
