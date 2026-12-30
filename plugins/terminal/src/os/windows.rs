//! Windows PowerShell in a pseudo console. This was only compiled and read, and its script was run with PowerShell 7 on Linux.

use super::Shows;
use base64::prelude::*;
use misan_harness::tools::ShellKind;
use portable_pty::{Child, CommandBuilder, MasterPty};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use win32job::{ExtendedLimitInfo, Job};

pub const KIND: ShellKind = ShellKind::PowerShell;
const DRIVER: &str = include_str!("driver.ps1");

/// Two pipes that the shell makes, since std can open such a pipe but not make one.
pub struct Way(String);

impl Way {
    pub fn new() -> io::Result<Way> {
        // The random part of its name.
        let new = tempfile::Builder::new().prefix("misan-terminal-").rand_bytes(24).tempdir()?;
        Ok(Way(new.path().file_name().unwrap_or_default().to_string_lossy().into_owned()))
    }

    pub fn shell(&self) -> io::Result<CommandBuilder> {
        let none = || io::Error::new(io::ErrorKind::NotFound, "there is no PowerShell here");
        let root = std::env::var_os("SystemRoot").ok_or_else(none)?;
        let path = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let mut c = CommandBuilder::new(path.is_file().then_some(path).ok_or_else(none)?);
        // In this form no quote is changed on the way.
        let text: Vec<u8> = DRIVER.encode_utf16().flat_map(u16::to_le_bytes).collect();
        c.args(["-NoLogo", "-NoProfile", "-EncodedCommand", &BASE64_STANDARD.encode(text)]);
        Ok(c)
    }

    pub fn prepare(&self, c: &mut CommandBuilder) {
        c.env("MISAN_TERMINAL_WAY", &self.0);
        c.env("GIT_PAGER", "cat");
    }

    pub fn connect(self, shell: &mut dyn Child) -> io::Result<Ways> {
        let until = Instant::now() + Duration::from_secs(20);
        let mut open = |end: &str, read: bool| loop {
            match OpenOptions::new().read(read).write(!read).open(format!(r"\\.\pipe\{}-{end}", self.0)) {
                Ok(f) => return io::Result::Ok(f),
                Err(e) if Instant::now() > until || shell.try_wait()?.is_some() => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        let (commands, status) = (open("in", false)?, open("out", true)?);
        Ok(Ways { commands: Box::new(commands), status: Box::new(status), over: None, _folder: None })
    }
}

pub struct Ways {
    pub commands: Box<dyn Write + Send>,
    pub status: Box<dyn Read + Send>,
    /// Only needed on Unix, where the pipe does not close by itself.
    pub over: Option<File>,
    pub _folder: Option<tempfile::TempDir>,
}

pub fn command(text: &str) -> Vec<u8> {
    (BASE64_STANDARD.encode(text) + "\n").into_bytes()
}

pub fn end_of_input() -> &'static [u8] {
    b"\x1a\r"
}

/// Windows ends all that is in the job when its last handle closes, also when the harness is killed.
pub struct Ender(Job);

impl Ender {
    pub fn new(_mark: &str) -> io::Result<Ender> {
        let mut limits = ExtendedLimitInfo::new();
        limits.limit_kill_on_job_close();
        Job::create_with_limit_info(&limits).map(Ender).map_err(io::Error::other)
    }

    pub fn holds(&mut self, shell: &dyn Child, _: &Tty) -> io::Result<()> {
        let handle = shell.as_raw_handle().ok_or(io::ErrorKind::NotFound)?;
        self.0.assign_process(handle as isize).map_err(io::Error::other)
    }

    pub fn end(self) -> bool {
        true
    }
}

#[derive(Clone)]
pub struct Tty;

impl Tty {
    pub fn of(_: &dyn MasterPty) -> Tty {
        Tty
    }
    /// The shell does it itself before each command.
    pub fn forget(&self) {}
    /// The console takes all that is typed, and nobody else can tell what was read.
    pub fn has_unread(&self) -> bool {
        false
    }
    /// Windows tells this only to the programs in the console.
    pub fn shows(&self) -> Shows {
        Shows::Unknown
    }
    pub fn changes_text(&self) -> bool {
        false
    }
}

pub fn folder_of(_: Option<u32>) -> Option<PathBuf> {
    None
}
