//! Commands that work while the agent does something else.

use super::jobs::{Jobs, Notices};
use super::output::{names_connector, names_outside, Folder, FILE_BYTES};
use super::shell::{clear, exit, exit_code, Process, Program, Shell};
use super::*;
use crate::origin::mark;
use crate::settings::display;
use misan_gate::XOrigin;
use serde::Deserialize;
use serde_json::json;
use crate::env::{Hidden, Veil};
use std::fs::File;
use std::io::{self, Write};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{ChildStderr, ChildStdout};
use tokio::time::Instant;

/// How much of the end of an output goes into a notice.
const TAIL_BYTES: usize = 2000;
/// How long a task is called in lists and notices.
const NAME_BYTES: usize = 100;

/// How long output is still read after a command ended, while something it left running holds it open.
const LEFT_OPEN: Duration = Duration::from_secs(5);

const WATCH_MS: u64 = 300_000;
/// Lines that a monitor prints within this time go into one notice.
const TOGETHER: Duration = Duration::from_millis(200);
const LINE_BYTES: usize = 1000;
const NOTICE_BYTES: usize = 4000;
/// A monitor that prints more bytes, or needs more notices, within a minute is stopped.
const MINUTE_BYTES: usize = 30_000;
const MINUTE_NOTICES: u32 = 60;

/// Bash, PowerShell and Monitor as the main agent gets them, as far as this computer has them.
pub fn shells(jobs: Arc<Jobs>, notices: Notices) -> Vec<Arc<dyn Tool>> {
    let connect = |s: Shell| Arc::new(s.in_background(jobs.clone(), notices.clone())) as Arc<dyn Tool>;
    let mut all: Vec<_> = [Shell::bash(), Shell::powershell()].into_iter().flatten().map(connect).collect();
    all.extend(Monitor::new(jobs, notices).map(|m| Arc::new(m) as Arc<dyn Tool>));
    all
}

/// The connection that lets a shell work in the background.
#[derive(Clone)]
pub(super) struct Background {
    jobs: Arc<Jobs>,
    notices: Notices,
    /// The name of the shell.
    tool: String,
}

impl Background {
    pub(super) fn new(jobs: Arc<Jobs>, notices: Notices, tool: &str) -> Background {
        Background { jobs, notices, tool: tool.into() }
    }

    pub(super) async fn run(self, program: &Program, command: &str, what: &str, job: &Job) -> Output {
        let id = self.jobs.number();
        let mut sink = Sink::new(job.outputs(), command);
        if let Err(e) = sink.open(&format!("task-{id}")).await {
            return Output::error(format!("Did not start: no file for the output could be made: {e}."));
        }
        let mut process = match program.start(command, job.settings()) {
            Ok(p) => p,
            Err(e) => return Output::error(e),
        };
        let said = Said::by(&mut process, &job.settings().env.hidden);
        let path = sink.path();
        self.follow(id, what, process, said, sink);
        let text = format!(
            "Task {id} works in the background. Its output goes to {path}. A notice will tell when it ends, so don't wait \
             for it."
        );
        Output { started: vec![id], ..Output::ok(text) }
    }

    /// Lets a command go on that took longer than the agent wants to wait. Returns its number and its output file.
    pub(super) async fn take_over(self, what: &str, process: Process, said: Said, mut sink: Sink) -> (u64, String) {
        let id = self.jobs.number();
        // Without a file it goes on all the same, and the notice says that its output is lost.
        if let Err(e) = sink.open(&format!("task-{id}")).await {
            sink.log.lost = format!(" No file for its output could be made: {e}.");
        }
        let path = sink.path();
        self.follow(id, what, process, said, sink);
        (id, path)
    }

    fn follow(self, id: u64, what: &str, mut process: Process, mut said: Said, mut sink: Sink) {
        let (path, what, notices) = (sink.path(), name(what), self.notices);
        let (jobs, tool) = (self.jobs.clone(), self.tool);
        self.jobs.start(id, what.clone(), async move {
            let mut until = None;
            while let Some((_, text)) = said.next_of(&mut process, &mut until).await {
                sink.add(text).await;
            }
            let (end, failed) = end(&mut process).await;
            drop(process);
            if failed {
                jobs.failed(&tool, &end);
            }
            let Log { tail, lost, .. } = &sink.log;
            let tail = after("The end of its output", tail, sink.by);
            notices.send(format!("Task {id} ({what}) {end}. Its output is in {path}.{lost}{tail}"));
        });
    }
}

/// A short name for a task, on one line.
fn name(text: &str) -> String {
    cut(text.trim().lines().next().unwrap_or(""), NAME_BYTES).into()
}

/// Text under a heading, or nothing if there is none.
fn after(heading: &str, text: &str, by: Option<XOrigin>) -> String {
    match text.trim_end() {
        "" => String::new(),
        t => format!("\n{heading}:\n{}{t}", marked(by)),
    }
}

/// Whose text a command may print, as for one that the agent waits for.
fn whose(command: &str, outputs: &Folder) -> Option<XOrigin> {
    let outside = names_outside(command) || crate::effects::loads(command);
    outside.then(|| if names_connector(command, outputs) { XOrigin::Connector } else { XOrigin::Observed })
}

/// What stands before text by others in a notice.
fn marked(by: Option<XOrigin>) -> String {
    by.map_or(String::new(), |by| format!("{}\n", mark(by)))
}

/// Waits for a command, stops what it left running, and says how it ended and whether it failed.
async fn end(process: &mut Process) -> (String, bool) {
    let status = exit(process.0.as_mut()).await;
    clear(process.0.as_mut()).await;
    match status {
        Ok(s) => (format!("ended with exit code {}", exit_code(s)), !s.success()),
        Err(e) => (format!("was lost track of ({e})"), true),
    }
}

fn keep_end(tail: &mut String, text: &str) {
    tail.push_str(text);
    tail.drain(..tail.ceil_char_boundary(tail.len().saturating_sub(TAIL_BYTES)));
}

/// The output of a command. It is only put into a file once it is long, or when the command goes on in the background.
pub(super) struct Sink {
    folder: Folder,
    /// It may be text by others, which the name of the file says.
    outside: bool,
    /// Whose text it may be, for the notice.
    by: Option<XOrigin>,
    /// What came before there was a file.
    held: String,
    path: Option<PathBuf>,
    log: Log,
}

/// Longer output goes into a file.
const HELD_BYTES: usize = 20_000;

impl Sink {
    pub(super) fn new(folder: &Folder, command: &str) -> Sink {
        let log = Log { file: None, size: 0, tail: String::new(), lost: String::new() };
        Sink { folder: folder.clone(), outside: crate::effects::loads(command), by: whose(command, folder), held: String::new(), path: None, log }
    }

    /// Makes the file, if there is none yet.
    async fn open(&mut self, name: &str) -> io::Result<()> {
        if self.path.is_some() {
            return Ok(());
        }
        let name = if self.outside { format!("{}-{name}", super::output::OUTSIDE) } else { name.to_string() };
        let folder = self.folder.clone();
        let made = tokio::task::spawn_blocking(move || folder.file(&name)).await;
        let (path, file) = made.map_err(io::Error::other).flatten()?;
        (self.path, self.log.file) = (Some(path), Some(file));
        let held = std::mem::take(&mut self.held);
        self.log.write(held).await;
        Ok(())
    }

    pub(super) async fn add(&mut self, text: String) {
        keep_end(&mut self.log.tail, &text);
        if self.path.is_some() {
            return self.log.write(text).await;
        }
        if !self.log.lost.is_empty() {
            return;
        }
        self.held += &text;
        if self.held.len() > HELD_BYTES {
            if let Err(e) = self.open("output").await {
                self.held.clear();
                self.log.lost = format!(" The rest is lost, since no file could be made: {e}.");
            }
        }
    }

    fn path(&self) -> String {
        self.path.as_ref().map_or("no file".into(), |p| display(p))
    }

    /// Says where the whole output is.
    pub(super) fn whole(&self) -> String {
        match &self.path {
            Some(p) => super::output::whole(p, self.log.size) + &self.log.lost,
            None => self.log.lost.trim().into(),
        }
    }

    /// Whether the last words look like a question, which nobody can answer.
    pub(super) fn asks(&self) -> bool {
        let last = self.log.tail.trim_end_matches([' ', '\t']);
        last.ends_with([':', '?', ']', '>', ')']) && last.lines().last().is_some_and(|l| l.len() < 200)
    }
}

/// An output file with a largest size. The command goes on when the file is full.
struct Log {
    /// Gone once nothing more can be written.
    file: Option<File>,
    size: usize,
    tail: String,
    /// Says why the file is not complete.
    lost: String,
}

impl Log {
    async fn write(&mut self, mut text: String) {
        let Some(mut file) = self.file.take() else { return };
        let full = text.len() > FILE_BYTES - self.size;
        if full {
            text.truncate(cut(&text, FILE_BYTES - self.size).len());
            text += "\n[This file is full at 50 MB. The rest of the output is left out.]\n";
            self.lost = " That file is full at 50 MB, so the rest was left out.".into();
        }
        self.size += text.len();
        let written = tokio::task::spawn_blocking(move || file.write_all(text.as_bytes()).map(|()| file)).await;
        match written.map_err(io::Error::other).flatten() {
            Ok(file) if !full => self.file = Some(file),
            Ok(_) => {}
            Err(e) => self.lost = format!(" The rest of it could not be written there: {e}."),
        }
    }
}

pub(super) enum Stream {
    Out,
    Err,
}

/// What a command writes, as it comes.
pub(super) struct Said {
    out: Text<ChildStdout>,
    err: Text<ChildStderr>,
}

impl Said {
    pub(super) fn by(process: &mut Process, hidden: &Hidden) -> Said {
        Said { out: Text::from(process.0.stdout().take(), hidden), err: Text::from(process.0.stderr().take(), hidden) }
    }

    /// Like `next`, but also `None` some time after the command ended, since what it left running may never let go of
    /// the streams. `until` keeps that time from one call to the next.
    async fn next_of(&mut self, process: &mut Process, until: &mut Option<Instant>) -> Option<(Stream, String)> {
        loop {
            let at = *until;
            tokio::select! {
                said = self.next() => return said,
                _ = exit(process.0.as_mut()), if at.is_none() => *until = Some(Instant::now() + LEFT_OPEN),
                () = tokio::time::sleep_until(at.unwrap_or_else(Instant::now)), if at.is_some() => return self.left(),
            }
        }
    }

    /// Gives up on the streams, and returns what of them was held back, one after the other.
    pub(super) fn left(&mut self) -> Option<(Stream, String)> {
        let out = self.out.left().map(|t| (Stream::Out, t));
        out.or_else(|| self.err.left().map(|t| (Stream::Err, t)))
    }

    /// `None` when nothing holds either stream any more. Nothing is lost when this is dropped while it waits.
    pub(super) async fn next(&mut self) -> Option<(Stream, String)> {
        tokio::select! {
            Some(t) = self.out.next() => Some((Stream::Out, t)),
            Some(t) = self.err.next() => Some((Stream::Err, t)),
            else => None,
        }
    }
}

/// Turns a stream into text without breaking a character that arrives in two pieces, and hides keys in it.
struct Text<R> {
    veil: Veil,
    from: Option<R>,
    buf: Vec<u8>,
    rest: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Text<R> {
    fn from(from: Option<R>, hidden: &Hidden) -> Text<R> {
        Text { veil: Veil::new(hidden), from, buf: vec![0; 16 * 1024], rest: vec![] }
    }

    /// Stops reading, and returns what waited for more.
    fn left(&mut self) -> Option<String> {
        self.from = None;
        let text = self.veil.add(&String::from_utf8_lossy(&std::mem::take(&mut self.rest))) + &self.veil.end();
        Some(text).filter(|t| !t.is_empty())
    }

    async fn next(&mut self) -> Option<String> {
        loop {
            let n = self.from.as_mut()?.read(&mut self.buf).await.unwrap_or(0);
            self.rest.extend_from_slice(&self.buf[..n]);
            let whole = if n == 0 { self.rest.len() } else { self.rest.len() - unfinished(&self.rest) };
            if n == 0 {
                self.from = None;
            }
            let mut text = self.veil.add(&String::from_utf8_lossy(&self.rest[..whole]));
            self.rest.drain(..whole);
            if n == 0 {
                text += &self.veil.end();
            }
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
}

/// The number of bytes at the end that begin a character without finishing it.
pub(super) fn unfinished(bytes: &[u8]) -> usize {
    let begins = |n: &usize| {
        let end = &bytes[bytes.len() - n..];
        std::str::from_utf8(end).is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none())
    };
    (1..=bytes.len().min(3)).find(begins).unwrap_or(0)
}

/// Runs a command and tells the agent each line it prints.
pub struct Monitor {
    spec: Spec,
    program: Program,
    jobs: Arc<Jobs>,
    notices: Notices,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchArgs {
    command: String,
    description: String,
    timeout_ms: Option<u64>,
    #[serde(default)]
    persistent: bool,
}

impl WatchArgs {
    fn limit(&self) -> Option<u64> {
        (!self.persistent).then(|| self.timeout_ms.unwrap_or(WATCH_MS))
    }
}

impl Monitor {
    /// `None` when there is no Bash.
    pub fn new(jobs: Arc<Jobs>, notices: Notices) -> Option<Monitor> {
        let schema = json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "description": {"type": "string", "description": "What you watch for, in a few words"},
                "timeout_ms": {"type": "integer", "description": "1000 to 3600000. Default: 300000"},
                "persistent": {"type": "boolean", "description": "No time limit"}
            },
            "required": ["command", "description"],
            "additionalProperties": false
        });
        let text = "Runs a Bash command in the background and sends you each line it prints as a notice, such as errors in a \
                    log or changes of a state. Print only what matters, and use grep --line-buffered in pipes. Error \
                    output does not count; add 2>&1 if it should. To hear only that a command ended, run it with Bash in \
                    the background.";
        Some(Monitor { spec: Spec::new("Monitor", text, schema), program: Program::bash()?, jobs, notices })
    }
}

impl Tool for Monitor {
    fn spec(&self) -> &Spec {
        &self.spec
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: WatchArgs = args("Monitor", input)?;
        if a.command.trim().is_empty() {
            return Err("command is empty.".into());
        }
        Ok(Plan { stream_timeout_ms: a.limit(), ..Access::Shell(a.command).into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (program, jobs, notices) = (self.program.clone(), self.jobs.clone(), self.notices.clone());
        Box::pin(async move {
            let Ok(a) = args::<WatchArgs>("Monitor", job.input()) else { return Output::error("Wrong arguments.") };
            let mut process = match program.start(&a.command, job.settings()) {
                Ok(p) => p,
                Err(e) => return Output::error(e),
            };
            let hidden = job.settings().env.hidden.clone();
            let by = whose(&a.command, job.outputs());
            let (id, limit, what) = (jobs.number(), a.limit(), name(&a.description));
            let counts = jobs.clone();
            jobs.start(id, what.clone(), async move {
                let (mut lines, mut errors) = (Lines::default(), String::new());
                let send = |text: String| notices.send(format!("Monitor {id} ({what}):\n{}{text}", marked(by)));
                let mut said = Said::by(&mut process, &hidden);
                let watch = watch(&mut process, &mut said, &mut lines, &mut errors, send);
                let (end, failed) = match limit {
                    Some(ms) => tokio::time::timeout(Duration::from_millis(ms), watch)
                        .await
                        .unwrap_or_else(|_| (format!("was stopped at its time limit of {ms} ms"), false)),
                    None => watch.await,
                };
                drop(process);
                if failed {
                    counts.failed("Monitor", &end);
                }
                // At the time limit, what was held back for more has not come yet.
                while let Some((from, text)) = said.left() {
                    match from {
                        Stream::Out => lines.add(&text),
                        Stream::Err => keep_end(&mut errors, &text),
                    }
                }
                lines.end_line();
                let (last, errors) = (after("Its last lines", &lines.take(), by), after("The end of its error output", &errors, by));
                notices.send(format!("Monitor {id} ({what}) {end}.{last}{errors}"));
            });
            let text = format!("Monitor {id} is on. Each line it prints comes as a notice. TaskStop stops it.");
            Output { started: vec![id], ..Output::ok(text) }
        })
    }
}

/// Sends lines until the command ends or prints far too much, and says which it was, and whether it failed.
async fn watch(
    process: &mut Process,
    said: &mut Said,
    lines: &mut Lines,
    errors: &mut String,
    send: impl Fn(String),
) -> (String, bool) {
    let too_much = "was stopped because it printed far too much. Start it again with a command that prints less";
    let mut until = None;
    let mut minute = Minute { since: Instant::now(), notices: 0, bytes: 0 };
    let mut due = None;
    loop {
        let next = async {
            match said.next_of(process, &mut until).await {
                Some(s) => Ok(s),
                None => Err(end(process).await),
            }
        };
        let is_too_much = tokio::select! {
            s = next => match s {
                Ok((Stream::Out, text)) => {
                    lines.add(&text);
                    if due.is_none() && !lines.text.is_empty() {
                        due = Some(Instant::now() + TOGETHER);
                    }
                    minute.adds(Instant::now(), 0, text.len())
                }
                Ok((Stream::Err, text)) => {
                    keep_end(errors, &text);
                    false
                }
                Err(end) => return end,
            },
            () = tokio::time::sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => {
                due = None;
                send(lines.take());
                minute.adds(Instant::now(), 1, 0)
            }
        };
        if is_too_much {
            return (too_much.into(), true);
        }
    }
}

/// Lines that wait to be sent.
#[derive(Default)]
struct Lines {
    text: String,
    left_out: usize,
    /// A line whose end did not come yet.
    part: String,
    part_is_cut: bool,
}

impl Lines {
    fn add(&mut self, text: &str) {
        for piece in text.split_inclusive('\n') {
            let line = piece.strip_suffix('\n').unwrap_or(piece);
            if !self.part_is_cut {
                let fits = cut(line, LINE_BYTES - self.part.len());
                self.part += fits;
                self.part_is_cut = fits.len() < line.len();
            }
            if line.len() < piece.len() {
                self.end_line();
            }
        }
    }

    fn end_line(&mut self) {
        let (line, is_cut) = (std::mem::take(&mut self.part), std::mem::take(&mut self.part_is_cut));
        let line = line.trim_end();
        if line.is_empty() {
            return;
        }
        if self.left_out > 0 || self.text.len() + line.len() > NOTICE_BYTES {
            self.left_out += 1;
            return;
        }
        self.text += line;
        self.text += if is_cut { " [line cut]\n" } else { "\n" };
    }

    fn take(&mut self) -> String {
        let mut text = std::mem::take(&mut self.text);
        match std::mem::take(&mut self.left_out) {
            0 => {}
            n => text += &format!("[{n} more lines left out]"),
        }
        text
    }
}

/// What a monitor did in the current minute.
struct Minute {
    since: Instant,
    notices: u32,
    bytes: usize,
}

impl Minute {
    /// Says whether it is too much now.
    fn adds(&mut self, now: Instant, notices: u32, bytes: usize) -> bool {
        if now - self.since >= Duration::from_secs(60) {
            *self = Minute { since: now, notices: 0, bytes: 0 };
        }
        self.notices += notices;
        self.bytes += bytes;
        self.notices > MINUTE_NOTICES || self.bytes > MINUTE_BYTES
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn what_was_held_back_is_kept_when_a_stream_is_left_open() {
        let hidden = Hidden::default();
        hidden.add("K", "abc12345xyz");
        let (mut to, from) = tokio::io::duplex(64);
        tokio::io::AsyncWriteExt::write_all(&mut to, b"one abc123").await.unwrap();
        let mut text = Text::from(Some(from), &hidden);
        assert_eq!(text.next().await.as_deref(), Some("one "));
        assert_eq!(text.left().as_deref(), Some("abc123"));
        assert_eq!((text.left(), text.next().await), (None, None));
    }

    #[test]
    fn a_monitor_may_send_so_much_in_each_minute() {
        let start = Instant::now();
        let mut m = Minute { since: start, notices: 0, bytes: 0 };
        let at = |s| start + Duration::from_secs(s);
        assert!((0..MINUTE_NOTICES).all(|_| !m.adds(at(1), 1, 10)));
        assert!(m.adds(at(59), 1, 10));
        assert!(!m.adds(at(61), 1, 10), "a new minute");
        assert!(m.adds(at(62), 0, MINUTE_BYTES));
    }
}
