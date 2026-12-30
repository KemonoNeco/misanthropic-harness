//! One shell that stays open.

use crate::line::{self, Checked};
use crate::os::{self, Ender, Shows, Tty, Way};
use crate::screen;
use misan_harness::settings::{display, native, Settings};
use misan_harness::tools::ShellKind;
use portable_pty::{native_pty_system, MasterPty, PtySize};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// The most output that waits to be read.
const UNREAD: usize = 1_000_000;
/// How long a program has to be quiet after the start of a line until that counts as a question.
const ASKS: Duration = Duration::from_millis(500);
/// The same if its last line is whole, or there is none. It may just be slow.
const SILENT: Duration = Duration::from_secs(2);
/// Output can come a little after the news that the command ended.
const LATE: Duration = Duration::from_millis(60);
/// How long output from the background can hold back the news that a command ended.
const NOISE: Duration = Duration::from_secs(1);
/// What can wait in the terminal for a program that doesn't read, in bytes. With more, not even Ctrl-C gets through, and what is left
/// would go to the next program.
const WAITS: usize = if cfg!(any(target_os = "linux", target_os = "android", windows)) { 4050 } else { 1010 };
const STARTS: Duration = Duration::from_secs(20);

#[derive(Default)]
struct State {
    /// The shell waits for its first command.
    ready: bool,
    /// Earlier commands that can have left something in the shell.
    kept: Vec<String>,
    /// The command that runs, and what was typed since it began. Nothing if the shell waits.
    running: Option<Vec<String>>,
    /// Counts what changes the state, so that a call is only carried out in the state that was asked about.
    step: u64,
    planned: Option<(String, u64)>,
    folder: PathBuf,
    /// How the last command ended.
    status: i32,
    /// How the shell ended.
    over: Option<String>,
    /// All that went to the shell.
    sent: Vec<String>,
    /// Something here can have loaded text by others.
    by_others: bool,
    unread: Vec<u8>,
    dropped: usize,
    /// Text that was held back, since it may be the start of a password.
    held: String,
    /// When something was typed or came.
    last: Option<Instant>,
    /// Something came since the last line was typed.
    came: bool,
    /// Since when the shell waits.
    idle: Option<Instant>,
    /// Bytes that were typed since the program had read everything.
    waits: usize,
}

/// The passwords that the user typed in any terminal of the session.
pub type Secrets = Arc<Mutex<Vec<String>>>;

pub struct Terminal {
    pub id: u64,
    state: Arc<Mutex<State>>,
    to: Mutex<Sender<Typed>>,
    tty: Tty,
    secrets: Secrets,
    /// `None` once it was ended.
    holds: Mutex<Option<(Ender, Box<dyn MasterPty + Send>)>>,
    pub over: Arc<Notify>,
}

/// A program that asks for a password.
pub struct Wants {
    pub program: String,
    /// All that was sent to the terminal.
    pub sent: Vec<String>,
    /// What can have to do with what runs now: that, and what the shell remembers.
    pub runs: Vec<String>,
    pub folder: PathBuf,
    pub may_show: bool,
    pub step: u64,
}

/// What goes to the shell, in the order in which it was sent.
enum Typed {
    Command(Vec<u8>),
    Keys(Vec<u8>),
}

/// What a wait ended with.
#[derive(Clone, Copy, PartialEq)]
pub enum Then {
    /// The shell waits for a command, or is gone.
    Done,
    /// The program seems to wait for an answer.
    Asks,
    /// The time is over.
    Late,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

const KIND: ShellKind = os::KIND;

impl State {
    fn came(&mut self, bytes: &[u8]) {
        self.unread.extend_from_slice(bytes);
        // In larger steps, since each one moves all that is left.
        if self.unread.len() > UNREAD * 2 {
            let mut over = self.unread.len() - UNREAD;
            // From the start of a line, so that no half of anything is left.
            let next = &self.unread[over..self.unread.len().min(over + 8192)];
            over += next.iter().position(|b| *b == b'\n').map_or_else(|| next.iter().take_while(|b| **b & 0xc0 == 0x80).count(), |at| at + 1);
            self.unread.drain(..over);
            self.dropped += over;
        }
        (self.last, self.came) = (Some(Instant::now()), true);
    }

    fn is_idle(&mut self, status: i32, folder: PathBuf) {
        // Also each line that went to a program, since the shell itself can have read it, as for `read X`.
        if let Some(ran) = self.running.take() {
            // Stopped and not ended, so it can go on with all that it knows. The numbers of these signals differ between systems.
            let stopped = (145..=150).contains(&status);
            if stopped || !ran.iter().all(|l| line::leaves_nothing(KIND, l, &self.kept)) {
                self.kept.push(ran.join("\n"));
            }
        }
        (self.ready, self.status, self.folder, self.idle) = (true, status, folder, Some(Instant::now()));
        self.step += 1;
    }

    /// What the shell makes of a new line: what it remembers, and what was typed since its last command began.
    fn before(&self, project: &Path) -> Vec<String> {
        let folder = (native(&self.folder) != native(project)).then(|| line::go_to(&native(&self.folder).to_string_lossy()));
        folder.into_iter().chain(self.kept.iter().cloned()).chain(self.running.iter().flatten().cloned()).collect()
    }

    fn typed(&mut self, text: &str) {
        self.sent.push(text.into());
        (self.last, self.came) = (Some(Instant::now()), false);
        self.step += 1;
    }

    fn asks(&self, silent: bool) -> bool {
        let quiet = self.last.map_or(Duration::ZERO, |l| l.elapsed());
        let begun = self.came && !self.unread.is_empty() && !self.unread.ends_with(b"\n");
        quiet >= ASKS && begun || silent && quiet >= SILENT
    }
}

impl Terminal {
    /// Opens a shell in the project folder. It gets no keys, as commands do.
    pub fn open(id: u64, settings: &Settings, secrets: Secrets) -> io::Result<Terminal> {
        let way = Way::new()?;
        let mut c = way.shell()?;
        c.env_clear();
        let left_out = settings.left_out();
        for (name, value) in std::env::vars_os().filter(|(n, _)| !left_out.iter().any(|l| n.to_str() == Some(l))) {
            c.env(name, value);
        }
        way.prepare(&mut c);
        // As good as random: the program, the time and a number that is never used again.
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let mark = format!("{}-{since}-{id}", std::process::id());
        c.env(os::MARK, &mark);
        c.cwd(native(settings.project()));
        let mut ender = Ender::new(&mark)?;
        let size = PtySize { rows: 50, cols: 200, pixel_width: 0, pixel_height: 0 };
        let pair = native_pty_system().openpty(size).map_err(io::Error::other)?;
        let (mut reader, mut writer) = (pair.master.try_clone_reader().map_err(io::Error::other)?, pair.master.take_writer().map_err(io::Error::other)?);
        let mut child = pair.slave.spawn_command(c).map_err(io::Error::other)?;
        // Else this program would hold the terminal open.
        drop(pair.slave);
        let tty = Tty::of(pair.master.as_ref());
        ender.holds(child.as_ref(), &tty)?;
        let shell = child.process_id();
        if cfg!(windows) {
            // The console asks where the cursor is, and shows nothing before it is told.
            writer.write_all(b"\x1b[1;1R")?;
        }

        let state = Arc::new(Mutex::new(State::default()));
        let read = state.clone();
        std::thread::spawn(move || {
            let mut piece = [0; 8192];
            while let Ok(n @ 1..) = reader.read(&mut piece) {
                lock(&read).came(&piece[..n]);
            }
        });
        // From here on, a failure drops the ender, which ends the shell.
        let ways = way.connect(child.as_mut())?;
        let (mut commands, mut status, stop) = (ways.commands, ways.status, ways.over);
        let folder = Mutex::new(ways._folder);
        let heard = state.clone();
        let (to, typed) = channel();
        let enter = to.clone();
        std::thread::spawn(move || {
            let (mut all, mut piece) = (vec![], [0; 4096]);
            while let Ok(n @ 1..) = status.read(&mut piece) {
                all.extend_from_slice(&piece[..n]);
                while let Some(end) = all.iter().position(|b| *b == 0) {
                    let message: Vec<u8> = all.drain(..=end).collect();
                    let message = String::from_utf8_lossy(&message[..end]).into_owned();
                    if message == os::AGAIN {
                        let _ = enter.send(Typed::Keys(b"\r".to_vec()));
                    }
                    let Some((status, folder_named)) = os::idle(&message) else {
                        if message == os::OVER {
                            return;
                        }
                        // Not from the shell: a command found the pipe.
                        continue;
                    };
                    // Both sides have the pipes open now.
                    lock(&folder).take();
                    lock(&heard).is_idle(status, os::folder_of(shell).unwrap_or_else(|| folder_named.into()));
                }
            }
        });
        let keys = tty.clone();
        std::thread::spawn(move || {
            // A program that doesn't read can hold this up, but nothing else.
            for t in typed {
                let done = match t {
                    Typed::Command(bytes) => {
                        // What was typed for the last program and not read is not for this one.
                        keys.forget();
                        commands.write_all(&bytes).and_then(|()| commands.flush())
                    }
                    Typed::Keys(bytes) => writer.write_all(&bytes).and_then(|()| writer.flush()),
                };
                if done.is_err() {
                    return;
                }
            }
        });
        let (ends, over) = (state.clone(), Arc::new(Notify::new()));
        let tell = over.clone();
        std::thread::spawn(move || {
            let how = child.wait().map_or_else(|e| e.to_string(), |s| format!("exit code {}", s.exit_code()));
            {
                let mut s = lock(&ends);
                (s.over, s.running) = (Some(how), None);
                s.step += 1;
            }
            if let Some(mut stop) = stop {
                let _ = stop.write_all(format!("{}\0", os::OVER).as_bytes());
            }
            tell.notify_one();
        });
        Ok(Terminal { id, state, to: Mutex::new(to), tty, secrets, holds: Mutex::new(Some((ender, pair.master))), over })
    }

    /// Waits until the shell takes commands.
    pub async fn starts(&self) -> Result<(), String> {
        let until = Instant::now() + STARTS;
        loop {
            {
                let s = lock(&self.state);
                if s.ready {
                    return Ok(());
                }
                if s.over.is_some() || Instant::now() > until {
                    let (said, _) = screen::plain(&s.unread);
                    return Err(format!("The shell did not start{}. It wrote:\n{said}", s.over.as_ref().map(|o| format!(": {o}")).unwrap_or_default()));
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Ends the shell with all that it started, and waits for that. Says whether all is gone.
    pub fn end(&self) -> bool {
        let held = lock(&self.holds).take();
        held.is_none_or(|(ender, _master)| ender.end())
    }

    /// What the guard has to look at for these lines, and what they are, in words.
    pub fn check(&self, new: &[String], project: &Path, input: &str) -> Result<(Checked, String), String> {
        let mut s = lock(&self.state);
        if let Some(how) = &s.over {
            return Err(format!("Terminal {} is over, since its shell ended with {how}. Open a new one.", self.id));
        }
        let runs = s.running.as_ref().map(|r| r[0].clone());
        for (i, l) in new.iter().enumerate() {
            if let Some(why) = line::refused(l, runs.is_some() || i > 0) {
                return Err(why);
            }
        }
        if runs.is_none() && new.first().is_none_or(|l| l.trim().is_empty()) {
            return Err("No program runs there that could read this, and command is empty.".into());
        }
        let before = s.before(project);
        let checked = line::checked(KIND, &before, new)?;
        let mut says = match &runs {
            Some(program) => format!("typed in terminal {} for {program:?}, which runs there:\n{}", self.id, shown(&new[0])),
            None => format!("in terminal {}, in {}:\n{}", self.id, display(&s.folder), new[0]),
        };
        if new.len() > 1 {
            says += "\n\nThen typed as answers, one each time it waits for more:";
            new[1..].iter().for_each(|l| says += &format!("\n{}", shown(l)));
        }
        let earlier: Vec<_> = s.kept.iter().chain(s.running.iter().flatten().skip(1)).map(String::as_str).collect();
        if !earlier.is_empty() {
            says += &format!("\n\nSent there before, and it can change what this does:\n{}", earlier.join("\n"));
        }
        s.planned = Some((input.into(), s.step));
        Ok((checked, self.hide(&says)))
    }

    /// Without the passwords, which can also stand in the name of a folder.
    fn hide(&self, text: &str) -> String {
        screen::without(text, &lock(&self.secrets), false).0
    }

    /// Types a checked line, if the shell and what runs there are still as they were then.
    pub fn send(&self, text: &str, input: &str, brings_text: bool) -> Result<(), String> {
        let mut s = lock(&self.state);
        if s.planned.take().is_none_or(|(i, step)| i != input || step != s.step) {
            return Err("Something changed in this terminal since the call was decided, such as that the program ended. So nothing was typed. Look with TerminalRead.".into());
        }
        // Before the text goes out, so that nothing that it brings can pass for the agent's own.
        s.by_others |= brings_text;
        self.goes(&mut s, text)
    }

    /// The next answer that was checked together with the first line.
    pub fn answer(&self, text: &str) -> Result<(), String> {
        let mut s = lock(&self.state);
        if s.running.is_none() {
            return Err("the program had ended".into());
        }
        self.goes(&mut s, text)
    }

    fn goes(&self, s: &mut State, text: &str) -> Result<(), String> {
        if s.over.is_some() {
            return Err("The shell has ended, so nothing was typed.".into());
        }
        if s.running.is_none() {
            s.waits = 0;
            s.running = Some(vec![text.into()]);
            self.put(Typed::Command(os::command(text)));
        } else {
            if self.tty.shows() == Shows::No {
                return Err("The program does not show what is typed now, so it asks for a password. The user types that, not you: call TerminalPassword. Nothing was typed.".into());
            }
            if self.tty.changes_text() {
                return Err("This terminal was set up to change what is typed, as stty can do, so nothing was typed. Press ctrl_c, or close it and open a new one.".into());
            }
            self.has_room(s, text)?;
            s.running.iter_mut().for_each(|r| r.push(text.into()));
            self.put(Typed::Keys(format!("{text}\r").into_bytes()));
        }
        s.typed(text);
        Ok(())
    }

    /// Whether the program can still get this, with all that waits for it already.
    fn has_room(&self, s: &mut State, text: &str) -> Result<(), String> {
        // What was typed a moment ago may not have got there yet.
        if s.last.is_none_or(|l| l.elapsed() >= LATE) && !self.tty.has_unread() {
            s.waits = 0;
        }
        if s.waits + text.len() >= WAITS {
            return Err(format!(
                "The program has not read yet what was typed before, and no more than {WAITS} bytes can wait for it, so this was not typed. Look with \
                 TerminalRead whether it goes on, or press ctrl_c."
            ));
        }
        s.waits += text.len() + 1;
        Ok(())
    }

    fn put(&self, typed: Typed) {
        // The thread is only gone when the shell is, and then the state says so.
        let _ = lock(&self.to).send(typed);
    }

    /// Presses Ctrl-C, or ends the input of the program.
    pub fn key(&self, ctrl_c: bool) -> Result<(), String> {
        let mut s = lock(&self.state);
        if s.running.is_none() {
            return Err("No program runs there.".into());
        }
        s.typed(if ctrl_c { "(Ctrl-C)" } else { "(end of input)" });
        self.put(Typed::Keys(if ctrl_c { b"\x03".to_vec() } else { os::end_of_input().to_vec() }));
        Ok(())
    }

    /// Whether a program waits that a password can be typed for.
    pub fn wants_secret(&self) -> Result<Wants, String> {
        let s = lock(&self.state);
        let Some(program) = s.running.as_ref().map(|r| r[0].clone()) else {
            return Err("No program runs there that could ask for a password.".into());
        };
        match self.tty.shows() {
            Shows::Yes => Err("The program shows what is typed, so it asks for no password now, and one would be seen. Look with TerminalRead what it asks.".into()),
            shows => {
                let runs = s.kept.iter().chain(s.running.iter().flatten()).cloned().collect();
                Ok(Wants { program, sent: s.sent.clone(), runs, folder: native(&s.folder), may_show: shows == Shows::Unknown, step: s.step })
            }
        }
    }

    /// Types what the user gave. From before that on, it is taken out of all that this terminal shows.
    pub fn type_secret(&self, secret: &str, step: u64) -> Result<(), String> {
        let mut s = lock(&self.state);
        if s.step != step || s.running.is_none() || self.tty.shows() == Shows::Yes {
            return Err("The program waited no longer when the user had typed it, so it was not handed over. Look with TerminalRead.".into());
        }
        if secret.chars().any(char::is_control) {
            return Err("What the user typed holds a control character, so it was not handed over. Ask them to try again.".into());
        }
        self.has_room(&mut s, secret)?;
        {
            let mut all = lock(&self.secrets);
            // Programs often leave out the spaces around it.
            for one in [secret, secret.trim()] {
                if !one.is_empty() && !all.iter().any(|known| known == one) {
                    all.push(one.into());
                }
            }
        }
        self.put(Typed::Keys(format!("{secret}\r").into_bytes()));
        s.typed("(a password, typed by the user)");
        Ok(())
    }

    /// Waits until there is something to do or the time is over. With `silent`, a program that stays silent counts as waiting too.
    pub async fn settles(&self, until: Instant, silent: bool) -> Then {
        loop {
            {
                let s = lock(&self.state);
                let quiet = s.last.is_none_or(|l| l.elapsed() >= LATE) || s.idle.is_some_and(|i| i.elapsed() >= NOISE);
                if s.running.is_none() && quiet {
                    return Then::Done;
                }
                if s.running.is_some() && s.asks(silent) {
                    return Then::Asks;
                }
            }
            if Instant::now() >= until {
                return Then::Late;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub fn has_news(&self) -> bool {
        !lock(&self.state).unread.is_empty()
    }

    /// The output that was not given yet, and whether some of it can be by others.
    pub fn news(&self) -> (String, bool) {
        let mut s = lock(&self.state);
        let raw = std::mem::take(&mut s.unread);
        let (text, left) = screen::plain(&raw);
        let rests = s.running.is_none();
        if !rests {
            s.unread = raw[raw.len() - left..].to_vec();
        }
        let secrets = lock(&self.secrets).clone();
        let text = std::mem::take(&mut s.held) + if s.dropped > 0 { screen::without_end(&text, &secrets) } else { &text };
        // Something in the background can go on also while the shell waits.
        let (mut text, held) = screen::without(&text, &secrets, s.over.is_none());
        if rests && !held.is_empty() {
            text += "[The end is held back, since it can be the start of a password.]";
        }
        s.held = held;
        if s.dropped > 0 {
            text = format!("[{} bytes before this were too much to keep]\n{text}", std::mem::take(&mut s.dropped));
        }
        (text, s.by_others)
    }

    /// How it stands, for the model.
    pub fn stands(&self) -> String {
        let s = lock(&self.state);
        let text = match (&s.over, &s.running) {
            (Some(how), _) => format!("The shell has ended with {how}, so this terminal is over."),
            (None, None) => format!("The shell waits for a command. The last one ended with exit code {}. Folder: {}.", s.status, display(&s.folder)),
            (None, Some(r)) => {
                let password = match self.tty.shows() {
                    Shows::No => " It asks for a password: call TerminalPassword.",
                    _ => "",
                };
                format!("{:?} still runs. What you send now goes to it.{password}", misan_harness::tools::cut(&r[0], 200))
            }
        };
        self.hide(&text)
    }

    pub fn is_over(&self) -> bool {
        lock(&self.state).over.is_some()
    }
}

/// An empty line can't be seen.
fn shown(line: &str) -> &str {
    if line.is_empty() { "(only Enter)" } else { line }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // On a thread, since this can be the one of a runtime. If the program ends before, it is done all the same.
        if let Some((ender, master)) = lock(&self.holds).take() {
            std::thread::spawn(move || {
                ender.end();
                drop(master);
            });
        }
    }
}
