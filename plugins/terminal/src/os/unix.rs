//! Bash in a terminal of Unix.

use super::{Shows, MARK};
use misan_harness::tools::ShellKind;
use nix::fcntl::OFlag;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use nix::sys::stat::Mode;
use nix::sys::termios::{tcflush, tcgetattr, FlushArg, InputFlags, LocalFlags, SpecialCharacterIndices::*};
use portable_pty::{Child, CommandBuilder, MasterPty};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

pub const KIND: ShellKind = ShellKind::Bash;
const DRIVER: &str = include_str!("driver.sh");

/// The two pipes between the harness and the shell. Their folder is only there until both sides have them open.
pub struct Way {
    folder: tempfile::TempDir,
    commands: File,
    status: File,
}

impl Way {
    pub fn new() -> io::Result<Way> {
        let folder = tempfile::Builder::new().prefix("misan-terminal-").tempdir()?;
        let pipe = |name: &str| {
            let path = folder.path().join(name);
            nix::unistd::mkfifo(&path, Mode::S_IRUSR | Mode::S_IWUSR)?;
            // For both, since else this would wait for the other side.
            OpenOptions::new().read(true).write(true).open(path)
        };
        let (commands, status) = (pipe("in")?, pipe("out")?);
        Ok(Way { folder, commands, status })
    }

    pub fn shell(&self) -> io::Result<CommandBuilder> {
        let bash = ["/bin/bash", "/usr/bin/bash", "/usr/local/bin/bash"].iter().find(|p| Path::new(p).is_file());
        let mut c = CommandBuilder::new(bash.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "there is no bash here"))?);
        c.args(["--noprofile", "--norc", "--noediting", "-i"]);
        Ok(c)
    }

    pub fn prepare(&self, c: &mut CommandBuilder) {
        // These would change what the shell does before or between the commands.
        for name in ["BASH_ENV", "ENV", "PROMPT_COMMAND", "PS0", "PS1", "PS2", "PS4", "SHELLOPTS", "BASHOPTS", "TMOUT", "POSIXLY_CORRECT", "OLDPWD"] {
            c.env_remove(name);
        }
        c.env("PROMPT_COMMAND", DRIVER);
        c.env("MISAN_TERMINAL_WAY", self.folder.path());
        // Shells that are started in this one take nothing from the user's history or key bindings, which the guard doesn't see.
        c.env("HISTFILE", "/dev/null");
        c.env("INPUTRC", "/dev/null");
        // No pictures are drawn for a reader that only gets the text, and nothing waits in a pager.
        for (name, value) in [("TERM", "dumb"), ("PAGER", "cat"), ("GIT_PAGER", "cat")] {
            c.env(name, value);
        }
    }

    pub fn connect(self, _: &mut dyn Child) -> io::Result<Ways> {
        let over = self.status.try_clone()?;
        Ok(Ways { commands: Box::new(self.commands), status: Box::new(self.status), over: Some(over), _folder: Some(self.folder) })
    }
}

pub struct Ways {
    pub commands: Box<dyn Write + Send>,
    pub status: Box<dyn Read + Send>,
    /// The harness holds both ends of the pipe, so it has to say itself that nothing more comes.
    pub over: Option<File>,
    pub _folder: Option<tempfile::TempDir>,
}

/// A command as the shell reads it from the pipe.
pub fn command(text: &str) -> Vec<u8> {
    [text.as_bytes(), &[0]].concat()
}

pub fn end_of_input() -> &'static [u8] {
    b"\x04"
}

/// Ends what a shell started, also when the harness is killed: a process of its own that waits until the pipe to it closes. Then it
/// kills all that has the mark in its environment or belongs to the session of the shell. If the harness still lives, which it says by
/// a last line, that also goes for what has the terminal open. Later, its number can be that of another terminal.
///
/// A program that clears its environment, leaves the session and closes the terminal gets away, and so may one of another user, such as
/// root. After a crash, it needs only the first two.
const WATCH: &str = r#"
trap '' HUP INT TERM QUIT
read -r sid tty
lives=
while read -r _; do lives=1; done
n=0
while [ $n -lt 50 ]; do
  n=$((n + 1))
  found=
  for p in $(grep -lsF -- "$1" /proc/[0-9]*/environ 2>/dev/null); do
    p=${p#/proc/}
    found="$found ${p%/environ}"
  done
  if [ -n "$lives" ] && [ -n "$tty" ]; then
    # The harness itself opens it for a moment now and then.
    for p in $(find /proc/[0-9]*/fd -lname "/dev/$tty" 2>/dev/null); do
      p=${p#/proc/}
      [ "${p%%/*}" != "$2" ] && found="$found ${p%%/*}"
    done
  fi
  if [ -n "$sid" ]; then
    for f in /proc/[0-9]*/stat; do
      { read -r l < "$f"; } 2>/dev/null || continue
      p=${l%% *}
      set -- "$1" "$2" ${l##*) }
      # Without those that are dead and only wait for their parent.
      [ "$6" = "$sid" ] && [ "$3" != Z ] && found="$found $p"
    done
  fi
  # macOS has no /proc. This finds what still has the terminal.
  [ ! -d /proc/self ] && [ -n "$tty" ] && found=$(ps -o pid= -t "$tty" 2>/dev/null)
  [ -z "$found" ] && echo gone && exit
  kill -9 $found 2>/dev/null
done
echo left
"#;
/// Starts it and ends at once, so that it is no child of the harness: whoever kills the harness with all that it started would kill
/// it too, and leave what got away from the shell.
const START: &str = r#"exec 3<&0; /bin/sh -c "$0" sh "$@" <&3 3<&- &"#;

pub struct Ender {
    mark: String,
    /// The shell and its terminal, as it is told.
    shell: String,
    to: ChildStdin,
    says: ChildStdout,
}

impl Ender {
    pub fn new(mark: &str) -> io::Result<Ender> {
        let mark = format!("{MARK}={mark}");
        let (to, says) = Ender::watch(&mark)?;
        Ok(Ender { mark, shell: String::new(), to, says })
    }

    fn watch(mark: &str) -> io::Result<(ChildStdin, ChildStdout)> {
        let mut c = Command::new("/bin/sh");
        // A group of its own, so that a Ctrl-C for the harness doesn't end it.
        c.args(["-c", START, WATCH, mark, &std::process::id().to_string()]).process_group(0);
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).env_remove(MARK).current_dir("/");
        let mut starts = c.spawn()?;
        let ways = starts.stdin.take().zip(starts.stdout.take()).ok_or(io::ErrorKind::BrokenPipe)?;
        if starts.wait()?.success() { Ok(ways) } else { Err(io::Error::other("nothing would end it")) }
    }

    /// From now on it ends this shell too.
    pub fn holds(&mut self, shell: &dyn Child, tty: &Tty) -> io::Result<()> {
        let tty = tty.0.as_deref().map(|t| t.display().to_string()).unwrap_or_default();
        let id = shell.process_id().ok_or(io::ErrorKind::NotFound)?;
        self.shell = format!("{id} {}\n", tty.trim_start_matches("/dev/"));
        self.to.write_all(self.shell.as_bytes())
    }

    /// Ends all of it, and waits until that is done. Says whether it is.
    pub fn end(self) -> bool {
        let (done, is_done) = channel();
        // On a thread, since a pipe has no time limit.
        std::thread::spawn(move || {
            let ends = |(mut to, mut says): (ChildStdin, ChildStdout), first: &str| {
                let _ = to.write_all(format!("{first}end\n").as_bytes());
                drop(to);
                let mut said = String::new();
                let _ = says.read_to_string(&mut said);
                said
            };
            let mut said = ends((self.to, self.says), "");
            // A command in the terminal can have killed it.
            if said.is_empty() {
                said = Ender::watch(&self.mark).map(|w| ends(w, &self.shell)).unwrap_or_default();
            }
            let _ = done.send(said.trim() == "gone");
        });
        is_done.recv_timeout(Duration::from_secs(15)).unwrap_or(false)
    }
}

/// The terminal as its programs have it.
#[derive(Clone)]
pub struct Tty(Option<PathBuf>);

impl Tty {
    pub fn of(master: &dyn MasterPty) -> Tty {
        Tty(master.tty_name())
    }

    fn open(&self) -> Option<File> {
        // It must not become the terminal of the harness, and is only open for a moment, since else it would never count as closed.
        OpenOptions::new().read(true).write(true).custom_flags((OFlag::O_NOCTTY | OFlag::O_NONBLOCK).bits()).open(self.0.as_ref()?).ok()
    }

    /// Throws away what was typed and not read.
    pub fn forget(&self) {
        if let Some(f) = self.open() {
            let _ = tcflush(&f, FlushArg::TCIFLUSH);
        }
    }

    /// Whether something that was typed still waits to be read.
    pub fn has_unread(&self) -> bool {
        self.open().is_some_and(|f| {
            let mut one = [PollFd::new(f.as_fd(), PollFlags::POLLIN)];
            poll(&mut one, PollTimeout::ZERO).is_ok() && one[0].revents().is_some_and(|r| r.contains(PollFlags::POLLIN))
        })
    }

    pub fn shows(&self) -> Shows {
        let Some(t) = self.open().and_then(|f| tcgetattr(&f).ok()) else { return Shows::Unknown };
        let has = |flag| t.local_flags.contains(flag);
        match (has(LocalFlags::ECHO), has(LocalFlags::ICANON)) {
            (true, _) => Shows::Yes,
            (false, true) => Shows::No,
            // Such a program reads each key and shows what it wants to.
            (false, false) => Shows::Unknown,
        }
    }

    /// Whether the terminal hands a program other text than was typed, since a sign that can be typed was made one that deletes, as
    /// `stty erase x` does, or since it drops the Enter between two lines.
    pub fn changes_text(&self) -> bool {
        let Some(t) = self.open().and_then(|f| tcgetattr(&f).ok()) else { return true };
        let keys = [VEOF, VEOL, VERASE, VINTR, VKILL, VQUIT, VSUSP, VSTART, VSTOP, VEOL2, VWERASE, VREPRINT, VLNEXT, VDISCARD];
        let typed = |b: u8| (0x20..0x7f).contains(&b) || (0x80..0xff).contains(&b);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let lower = t.input_flags.bits() & nix::libc::IUCLC != 0;
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let lower = false;
        let enter = |flag| t.input_flags.contains(flag);
        let drops = enter(InputFlags::IGNCR) || t.local_flags.contains(LocalFlags::ICANON) && !enter(InputFlags::ICRNL);
        lower || drops || t.input_flags.contains(InputFlags::ISTRIP) || keys.into_iter().any(|k| typed(t.control_chars[k as usize]))
    }
}

/// The folder that the shell is in. What it says itself counts elsewhere, though a line can change that.
pub fn folder_of(shell: Option<u32>) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{}/cwd", shell?)).ok()
}
