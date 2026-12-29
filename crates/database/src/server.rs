//! A PostgreSQL server of the harness's own, in a folder of its own. It listens on this computer only, behind a password that
//! is nowhere but in a file in that folder, never in the environment or the arguments of a program.
//!
//! All programs of the harness that use the folder share the server. The first one starts it and the last one stops it. One
//! that was killed can't, so then the next one does.

use crate::link::{self, Fault};
use crate::{files, Error};
use std::fs::{File, OpenOptions};
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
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
    port: AtomicU16,
    /// Locked, but not alone, as long as this program uses the server.
    in_use: File,
    /// It doesn't wait until the disk has what was saved. That survives a crash of the server, but not one of the computer. For
    /// tests.
    quick: bool,
}

fn other(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Other(format!("{what}: {e}"))
}

/// Only for the user's account. On Windows, a file has the rights of its folder.
fn private(path: &Path) -> io::Result<File> {
    let mut file = OpenOptions::new();
    file.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    file.open(path)
}

fn put(path: &Path, text: &str) -> io::Result<()> {
    use io::Write;
    let mut file = private(path)?;
    file.set_len(0)?;
    file.write_all(text.as_bytes())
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
        let _alone = alone(&folder)?;
        owned(&folder).map_err(wrong)?;
        let files = files::get(programs.unwrap_or(&folder), tell)?;
        let in_use = private(&folder.join("in-use")).map_err(wrong)?;
        let server = Server { bin: files.join("bin"), password: String::new(), port: 0.into(), in_use, quick, folder };
        let server = server.with_data(tell)?;
        server.in_use.lock_shared().map_err(|e| other("The lock of the database", e))?;
        server.run()?;
        Ok(server)
    }

    /// Makes sure that it runs, since it can have crashed or been stopped, perhaps by the user.
    pub(crate) fn revive(&self) -> Result<(), Error> {
        let _alone = alone(&self.folder)?;
        self.run()
    }

    /// How to connect to it as its only user, to this database.
    pub(crate) fn config(&self, database: &str) -> Config {
        let mut c = Config::new();
        c.host("127.0.0.1").port(self.port.load(Ordering::SeqCst)).user(USER).password(&self.password).dbname(database);
        c
    }

    pub(crate) fn data(&self) -> PathBuf {
        self.folder.join("data")
    }

    /// Makes the folder with the data the first time, in one step: half of one would be taken for a whole one.
    fn with_data(mut self, tell: &dyn Fn(&str)) -> Result<Server, Error> {
        let (data, password) = (self.data(), self.folder.join("password"));
        let wrong = |e: io::Error| other("The database can't be set up", e);
        if !data.is_dir() {
            tell("Setting up the database");
            let mut random = [0; 24];
            getrandom::fill(&mut random).map_err(|e| other("The database can't be set up", e))?;
            put(&password, &random.iter().map(|b| format!("{b:02x}")).collect::<String>()).map_err(wrong)?;
            owned(&password).map_err(wrong)?;
            let new = self.folder.join("data.new");
            let _ = std::fs::remove_dir_all(&new);
            let mut c = self.program("initdb");
            c.arg("-D").arg(&new).arg("--pwfile").arg(&password).args(["-U", USER, "--auth=scram-sha-256"]);
            // Sorted by bytes on every system. The harness folds the words of a search itself.
            c.args(["--encoding=UTF8", "--locale=C", "--no-instructions"]);
            if self.quick {
                c.arg("--no-sync");
            }
            let done = c.stdin(Stdio::null()).output().map_err(wrong)?;
            if !done.status.success() {
                return Err(Error::Other(format!("The database can't be set up. {}", why(&done))));
            }
            let conf = new.join("postgresql.conf");
            let mut text = std::fs::read_to_string(&conf).map_err(wrong)?;
            text += "\ninclude_if_exists = 'misan.conf'\n";
            std::fs::write(conf, text).map_err(wrong)?;
            std::fs::rename(&new, &data).map_err(wrong)?;
        }
        self.password = std::fs::read_to_string(password).map_err(|e| other("The password of the database", e))?.trim().into();
        Ok(self)
    }

    /// What differs from how PostgreSQL comes, written anew at each start.
    fn settings(&self) -> String {
        let safe = if self.quick { "off" } else { "on" };
        format!(
            "# Written by the harness at each start.\n\
             listen_addresses = '127.0.0.1'\nunix_socket_directories = ''\n\
             fsync = {safe}\nfull_page_writes = {safe}\nsynchronous_commit = on\n\
             # No other server copies this one. A small log that is deleted when done, not kept for later use, so that\n\
             # deleted text doesn't stay in it for long.\n\
             wal_level = minimal\nmax_wal_senders = 0\nwal_recycle = off\nmin_wal_size = 32MB\nmax_wal_size = 256MB\n\
             shared_buffers = 64MB\njit = off\n\
             # The messages must hold no text of the user.\n\
             log_min_messages = warning\nlog_checkpoints = off\nlog_min_error_statement = panic\nlog_error_verbosity = terse\n\
             log_parameter_max_length = 0\nlog_parameter_max_length_on_error = 0\n"
        )
    }

    /// A program of PostgreSQL. Settings for it in the environment are for another server.
    fn program(&self, name: &str) -> Command {
        let mut c = Command::new(self.bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)));
        for (name, _) in std::env::vars_os().filter(|(n, _)| n.to_string_lossy().to_uppercase().starts_with("PG")) {
            c.env_remove(name);
        }
        c.env("LC_ALL", "C").current_dir(&self.folder);
        // PostgreSQL refuses to run as root, so then it runs as the user that the folder belongs to.
        #[cfg(unix)]
        if let Some((user, group)) = instead_of_root(&self.folder) {
            std::os::unix::process::CommandExt::uid(&mut c, user);
            std::os::unix::process::CommandExt::gid(&mut c, group);
        }
        // A window of its own that isn't shown, else Ctrl+C in that of the harness would stop the server too.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        c
    }

    /// Does it answer to this password? Nothing says so but that: a number of a process can belong to another one by now.
    fn answers(&self) -> Result<u16, Option<Fault>> {
        let file = std::fs::read_to_string(self.data().join("postmaster.pid")).map_err(|_| None)?;
        let port = file.lines().nth(3).and_then(|l| l.trim().parse().ok()).ok_or(None)?;
        self.port.store(port, Ordering::SeqCst);
        link::connect(&self.config("postgres"), None).map(|_| port).map_err(Some)
    }

    fn run(&self) -> Result<(), Error> {
        let (start, log) = (Instant::now(), self.folder.join("messages"));
        let mut tries = 0;
        loop {
            match self.answers() {
                Ok(_) => return Ok(()),
                // It is still starting, or about to stop.
                Err(Some(Fault::Busy(_))) if start.elapsed() < START => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                _ => {}
            }
            let wrong = |e: io::Error| other("The database can't be started", e);
            if std::fs::metadata(&log).is_ok_and(|m| m.len() > LOG) {
                std::fs::remove_file(&log).map_err(wrong)?;
            }
            self.free_number();
            put(&self.data().join("misan.conf"), &self.settings()).map_err(wrong)?;
            owned(&self.data().join("misan.conf")).map_err(wrong)?;
            // Freed again at once. If another program takes it in between, the next try has another one.
            let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|l| l.local_addr()).map_err(wrong)?.port();
            let mut c = self.program("pg_ctl");
            c.args(["start", "-w", "-t", &START.as_secs().to_string(), "-o", &format!("-p {port}"), "-D"]).arg(self.data());
            // The server keeps what it gets here, so waiting for the end of its output would never end.
            c.arg("-l").arg(&log).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            let done = c.status().map_err(wrong)?;
            tries += 1;
            if !done.success() && (tries == TRIES || start.elapsed() > START) {
                let last = std::fs::read_to_string(&log).unwrap_or_default();
                let last: Vec<_> = last.lines().rev().take(5).collect();
                let last: Vec<_> = last.into_iter().rev().collect();
                return Err(Error::Other(format!("The database can't be started ({done}). {}", last.join(" | "))));
            }
            if !done.success() {
                std::thread::sleep(Duration::from_millis(100) * tries);
            }
        }
    }

    /// After a crash, the file still has the number of the server's process. If another program has that number by now, PostgreSQL
    /// takes it for a server that runs, and won't start. It takes no notice of the number of who starts it, and what else keeps
    /// two servers apart stays in the file.
    fn free_number(&self) {
        let file = self.data().join("postmaster.pid");
        let Ok(text) = std::fs::read_to_string(&file) else { return };
        let Some((number, rest)) = text.split_once('\n') else { return };
        // Windows asks the process itself.
        let Ok(said) = Command::new("ps").args(["-o", "stat=,comm=", "-p", number.trim()]).output() else { return };
        let said = String::from_utf8_lossy(&said.stdout).into_owned();
        let Some((state, name)) = said.trim().split_once(' ') else { return };
        if cfg!(unix) && (state.starts_with('Z') || !name.contains("postgres")) {
            let _ = std::fs::write(&file, format!("{}\n{rest}", std::process::id()));
        }
    }

    /// Stops it if no other program uses it.
    fn leave(&self) -> io::Result<()> {
        let _alone = private(&self.folder.join("starting")).and_then(|f| f.lock().map(|()| f))?;
        self.in_use.unlock()?;
        if self.in_use.try_lock().is_err() {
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
    let file = private(&folder.join("starting")).and_then(|f| f.lock().map(|()| f));
    file.map_err(|e| other("The lock of the database", e))
}

/// What a program of PostgreSQL said when it failed.
fn why(done: &Output) -> String {
    // Windows says no more than this number if a library is missing.
    if done.status.code() == Some(0xC000_0135_u32 as i32) {
        return "PostgreSQL needs the Microsoft Visual C++ Redistributable: https://aka.ms/vs/17/release/vc_redist.x64.exe".into();
    }
    let said = String::from_utf8_lossy(&done.stderr);
    format!("{} ({})", said.trim().replace('\n', " | "), done.status)
}

/// Windows puts `\\?\` before a real path, which PostgreSQL doesn't understand.
fn plain(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if cfg!(windows) && !rest.starts_with("UNC") => rest.into(),
        _ => path,
    }
}

/// The user and group for the server if this program runs as root, as in many containers.
#[cfg(unix)]
fn instead_of_root(folder: &Path) -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    let of = std::fs::metadata(folder).ok()?;
    // This program made `starting`, so it belongs to whoever runs it.
    let me = std::fs::metadata(folder.join("starting")).ok()?.uid();
    if me != 0 {
        return None;
    }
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

/// Gives this to the user that the server runs as.
fn owned(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let folder = if path.is_dir() { path } else { path.ancestors().find(|p| p.join("starting").exists()).unwrap_or(path) };
        if let Some((user, group)) = instead_of_root(folder) {
            std::os::unix::fs::chown(path, Some(user), Some(group))?;
        }
    }
    let _ = path;
    Ok(())
}
