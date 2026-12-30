use super::background::{unfinished, Background, Said, Sink, Stream};
use super::jobs::{Jobs, Notices};
use super::*;
use process_wrap::tokio::*;
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::time::Instant;

const DEFAULT_MS: u64 = 120_000;
/// Bytes kept from the start of a command's output, and as many from its end.
const KEEP: usize = 15_000;
/// Windows starts no program with a longer command line than 32767 characters, and PowerShell gets its command there,
/// with some text around it.
const POWERSHELL_CHARS: usize = 32_000;

pub struct Shell {
    spec: Spec,
    kind: XTool,
    program: Program,
    background: Option<Background>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    command: String,
    timeout: Option<u64>,
    /// For the person who approves the command.
    description: Option<String>,
    #[serde(default)]
    run_in_background: bool,
    #[serde(default)]
    stop_at_timeout: bool,
    /// Claude Code's models can send this. There is no sandbox here, and the guard decides in any case.
    #[serde(default, rename = "dangerouslyDisableSandbox")]
    _no_sandbox: serde::de::IgnoredAny,
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "command": {"type": "string"},
            "timeout": {"type": "integer", "description": "Milliseconds, up to 600000. Default: 120000"},
            "description": {"type": "string", "description": "What the command does, in a few plain words"}
        },
        "required": ["command"],
        "additionalProperties": false
    })
}

#[cfg(windows)]
fn find_bash() -> Option<PathBuf> {
    let known = [r"C:\Program Files\Git\bin\bash.exe", r"C:\Program Files (x86)\Git\bin\bash.exe"];
    let own = std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join(r"Programs\Git\bin\bash.exe"));
    known.iter().map(PathBuf::from).chain(own).find(|p| p.is_file())
}

#[cfg(not(windows))]
fn find_bash() -> Option<PathBuf> {
    ["/bin/bash", "/usr/bin/bash"].iter().map(PathBuf::from).find(|p| p.is_file())
}

/// What runs a command line.
#[derive(Clone)]
pub(super) struct Program {
    path: PathBuf,
    is_bash: bool,
}

impl Program {
    pub(super) fn bash() -> Option<Program> {
        Some(Program { path: find_bash()?, is_bash: true })
    }

    /// Starts a command with nothing to read from, and pipes for what it writes. It gets no keys, unless the user passes
    /// them on.
    pub(super) fn start(&self, command: &str, job: &Job) -> Result<Process, String> {
        let settings = job.settings();
        let project = crate::settings::native(settings.project());
        let mark = Mark::new(&job.sender().session);
        let mut wrap = CommandWrap::with_new(&self.path, |c| {
            settings.env.strip(c, &crate::effects::programs(command));
            settings.env.add_to(c);
            // Else `cd -` and `~-` lead to where the user was before, and the check of the command knows nothing of that.
            c.env_remove("OLDPWD");
            // Nobody can answer a program here.
            if std::env::var_os("GIT_TERMINAL_PROMPT").is_none() {
                c.env("GIT_TERMINAL_PROMPT", "0");
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            c.env(MARK, &mark.0);
            if self.is_bash && cfg!(windows) {
                // Git Bash changes backslashes, quotes and line ends in its arguments, but not in its environment.
                // The variable is put into the text and removed before the command runs.
                let run = "eval \"unset MISAN_COMMAND; $MISAN_COMMAND\"";
                c.args(["-c", run]).env("MISAN_COMMAND", command);
            } else if self.is_bash {
                c.args(["-c", command]);
            } else {
                let text = format!(
                    "$ProgressPreference='SilentlyContinue'; [Console]::OutputEncoding=[Text.Encoding]::UTF8\n{command}\n\
                     if (-not $?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\n\
                     if ($LASTEXITCODE -eq 0 -and $Error[0].FullyQualifiedErrorId -like 'NativeCommandError*') {{ exit 0 }}\n\
                     exit 1 }}"
                );
                c.args(["-NoProfile", "-NonInteractive", "-Command", &text]);
            }
            c.current_dir(project).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        });
        wrap.wrap(KillOnDrop);
        #[cfg(windows)]
        wrap.wrap(CreationFlags(0x0800_0000)).wrap(JobObject); // no console window
        // A session of its own has no terminal. Else a program that asks for a password would write over the window and then wait for ever.
        #[cfg(unix)]
        wrap.wrap(ProcessSession);
        wrap.spawn().map(|child| Process(child, mark)).map_err(|e| format!("The command could not start: {e}."))
    }
}

/// The variable with which all that a command starts can be found again.
#[cfg(any(target_os = "linux", target_os = "android"))]
const MARK: &str = "MISAN_RUN_ID";

/// Tells the processes of one command from those of all others. It begins with the session, so that what an ended command left running
/// is known as one of that session.
pub(super) struct Mark(#[cfg(any(target_os = "linux", target_os = "android"))] String);

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Mark {
    fn new(session: &str) -> Mark {
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        // Another run of the program can have had the same process id.
        let (id, n) = (std::process::id(), LAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        Mark(format!("{}/{id}-{since}-{n}", session.replace('\0', "")))
    }

    /// Those that lost their parent and have a session of their own are found by nothing else.
    fn kill(&self) {
        let has_it = |pid: &u32| mark_of(*pid).is_some_and(|m| m == self.0);
        // Again, since one can start another before it is killed.
        for _ in 0..5 {
            let all: Vec<_> = parents().into_iter().map(|(pid, _)| pid).filter(|p| *p > 1 && *p != std::process::id()).filter(has_it).collect();
            if all.is_empty() {
                return;
            }
            kill_each(&all);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
impl Mark {
    fn new(_: &str) -> Mark {
        Mark()
    }
    fn kill(&self) {}
}

/// The mark of a process, if one of our commands started it and it did not take that out of its environment.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn mark_of(pid: u32) -> Option<String> {
    let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let mark = env.split(|b| *b == 0).find_map(|v| v.strip_prefix(MARK.as_bytes())?.strip_prefix(b"="))?;
    Some(String::from_utf8_lossy(mark).into_owned())
}

/// A process that a command of a session started and that still runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Living {
    /// Its number and when it began, since numbers are used again.
    pub id: String,
    /// How it was called.
    pub command: String,
    /// The number of the process that it belongs to now.
    pub parent: u32,
}

impl Living {
    /// Its number alone.
    pub fn pid(&self) -> &str {
        self.id.split('@').next().unwrap_or_default()
    }
}

/// What the commands of these sessions started and is still there, also if the command itself ended long ago, such as a program that keeps
/// keys. `None` where that can't be told, which is so on all but Linux. One that cleared its environment or that belongs to another user is
/// not found.
pub fn living(sessions: &[String]) -> Option<Vec<Living>> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let is_ours = |m: String| m.rsplit_once('/').is_some_and(|(session, _)| sessions.iter().any(|s| s == session));
        let one = |(pid, parent): (u32, u32)| {
            mark_of(pid).filter(|m| is_ours(m.clone()))?;
            let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
            let after = String::from_utf8_lossy(&stat[stat.iter().rposition(|b| *b == b')')? + 1..]).into_owned();
            // The 22nd value of all, which counts from the start of the computer.
            let began = after.split_whitespace().nth(19)?.to_string();
            let line = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
            let words: Vec<_> = line.split(|b| *b == 0).filter(|w| !w.is_empty()).map(String::from_utf8_lossy).collect();
            Some(Living { id: format!("{pid}@{began}"), command: words.join(" "), parent })
        };
        Some(parents().into_iter().filter(|(pid, _)| *pid != std::process::id()).filter_map(one).collect())
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = sessions;
        None
    }
}

/// A command that was started. When this is dropped, it is killed with everything it started.
pub(super) struct Process(pub(super) Box<dyn ChildWrapper>, Mark);

impl Process {
    /// Stops the command. If it came to its end before, what it cut loose is meant to outlive it, such as a program that keeps keys,
    /// and goes on.
    fn stop(&mut self) {
        let runs = self.0.id().is_some();
        kill(self.0.as_mut());
        if runs {
            self.1.kill();
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // On Unix, KillOnDrop alone would only reach the shell itself.
        self.stop();
    }
}

/// Kills a process that was started in a group or job of its own, with everything it started.
pub fn kill(child: &mut dyn ChildWrapper) {
    // A child can make a group of its own, as `timeout` does. It is found by its parent, so this comes first. No id
    // means that the process was waited for, and its number may be another one's by now.
    #[cfg(unix)]
    let below = child.id().map_or_else(Vec::new, descendants);
    let _ = child.start_kill();
    #[cfg(unix)]
    kill_each(&below);
}

/// Waits for the process itself to end. On Unix, waiting for its group too would not end while the harness inherits
/// what the command leaves running, as the first process of a container does.
pub(super) async fn exit(child: &mut dyn ChildWrapper) -> std::io::Result<ExitStatus> {
    #[cfg(unix)]
    let child = child.inner_mut();
    child.wait().await
}

/// Stops what is left of an ended process, and collects what the harness inherited from it.
pub(super) async fn clear(child: &mut dyn ChildWrapper) {
    kill(child);
    let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
}

/// Each process with its parent.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn parents() -> Vec<(u32, u32)> {
    let Ok(all) = std::fs::read_dir("/proc") else { return vec![] };
    let one = |e: std::fs::DirEntry| {
        let pid = e.file_name().to_str()?.parse().ok()?;
        let stat = std::fs::read(e.path().join("stat")).ok()?;
        // The name before the last bracket can hold spaces and brackets.
        let after = String::from_utf8_lossy(&stat[stat.iter().rposition(|b| *b == b')')? + 1..]).into_owned();
        Some((pid, after.split_whitespace().nth(1)?.parse().ok()?))
    };
    all.filter_map(Result::ok).filter_map(one).collect()
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn parents() -> Vec<(u32, u32)> {
    let Ok(all) = std::process::Command::new("/bin/ps").args(["-axo", "pid=,ppid="]).output() else { return vec![] };
    let one = |line: &str| {
        let mut n = line.split_whitespace().map(str::parse);
        Some((n.next()?.ok()?, n.next()?.ok()?))
    };
    String::from_utf8_lossy(&all.stdout).lines().filter_map(one).collect()
}

#[cfg(unix)]
pub(super) fn descendants(root: u32) -> Vec<u32> {
    let mut left = parents();
    // Never the first process, the harness, or numbers that `kill` reads as groups.
    left.retain(|(pid, _)| *pid > 1 && *pid != std::process::id());
    let mut found = vec![root];
    let mut next = 0;
    while let Some(&parent) = found.get(next) {
        next += 1;
        left.retain(|&(pid, of)| {
            if of == parent {
                found.push(pid);
            }
            of != parent
        });
    }
    found.split_off(1)
}

/// Through the shell, whose own `kill` every Unix has.
#[cfg(unix)]
pub(super) fn kill_each(all: &[u32]) {
    if all.is_empty() {
        return;
    }
    let mut c = std::process::Command::new("/bin/sh");
    c.args(["-c", "kill -9 \"$@\"", "sh"]).args(all.iter().map(u32::to_string));
    let _ = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

pub(super) fn exit_code(s: ExitStatus) -> String {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&s) {
        let name = match signal {
            4 => " (illegal instruction)",
            6 => " (aborted)",
            8 => " (arithmetic error)",
            9 => " (killed, maybe since the memory ran out)",
            11 => " (segmentation fault)",
            13 => " (broken pipe)",
            15 => " (terminated)",
            _ => "",
        };
        return format!("unknown, since signal {signal}{name} ended it");
    }
    s.code().map_or("unknown".into(), |c| c.to_string())
}

impl Shell {
    fn new(name: &str, kind: XTool, description: &str, program: Program) -> Shell {
        Shell { spec: Spec::new(name, description, schema()), kind, program, background: None }
    }

    /// Bash, or Git Bash on Windows.
    pub fn bash() -> Option<Shell> {
        let waits = if cfg!(windows) {
            "waits for it and everything it started"
        } else {
            "waits for it. What it leaves running is stopped"
        };
        let description = format!(
            "Runs a Bash command in the project folder and {waits}. Each call starts afresh: folder changes and \
             variables don't carry over."
        );
        Some(Shell::new("Bash", XTool::Bash, &description, Program::bash()?))
    }

    /// Windows PowerShell 5.1, which every Windows has.
    pub fn powershell() -> Option<Shell> {
        let root = std::env::var_os("SystemRoot")?;
        let path = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        // The settings that are put before the command leave no room for what must stand first.
        let description = "Runs a Windows PowerShell 5.1 command in the project folder and waits for it and everything \
                           it started. Each call starts afresh: folder changes and variables don't carry over. Don't \
                           begin with using or param; param works inside & { }.";
        let program = path.is_file().then_some(Program { path, is_bash: false })?;
        Some(Shell::new("PowerShell", XTool::PowerShell, description, program))
    }

    /// Adds `run_in_background`. Only for the main agent, since only that one hears notices.
    pub fn in_background(mut self, jobs: Arc<Jobs>, notices: Notices) -> Shell {
        self.spec.schema["properties"]["run_in_background"] = json!({
            "type": "boolean",
            "description": "Go on at once, without a time limit. Output goes to a file, and a notice tells when it ends"
        });
        self.spec.schema["properties"]["stop_at_timeout"] = json!({
            "type": "boolean",
            "description": "Stop the command at its timeout. Otherwise it goes on in the background then"
        });
        self.background = Some(Background::new(jobs, notices, &self.spec.name));
        self
    }
}

/// The start and end of a stream, however long it is.
#[derive(Default)]
struct Ends {
    start: Vec<u8>,
    end: VecDeque<u8>,
    dropped: usize,
}

impl Ends {
    fn add(&mut self, mut bytes: &[u8]) {
        let room = KEEP - self.start.len();
        let (first, rest) = bytes.split_at(room.min(bytes.len()));
        self.start.extend_from_slice(first);
        bytes = rest;
        self.end.extend(bytes);
        let over = self.end.len().saturating_sub(KEEP);
        self.end.drain(..over);
        self.dropped += over;
    }

    /// `rest` says where what is missing can be found.
    fn text(mut self, rest: &str) -> String {
        let tail = self.end.make_contiguous();
        if self.dropped == 0 {
            self.start.extend_from_slice(tail);
            return String::from_utf8_lossy(&self.start).into_owned();
        }
        // Neither side of the gap may begin or end inside a character.
        let start = &self.start[..self.start.len() - unfinished(&self.start)];
        let inside = tail.iter().take(3).take_while(|b| (0x80..0xc0).contains(*b)).count();
        let dropped = self.dropped + (self.start.len() - start.len()) + inside;
        let (a, b) = (String::from_utf8_lossy(start), String::from_utf8_lossy(&tail[inside..]));
        format!("{a}\n[{dropped} bytes left out here. {rest}]\n{b}")
    }
}

/// What a command wrote so far: the start and end of each stream for the model, and all of it in the sink.
struct Heard {
    said: Said,
    sink: Sink,
    out: Ends,
    err: Ends,
}

impl Heard {
    /// Takes in a piece. This must not be cancelled: a write that is broken off loses the output file.
    async fn add(&mut self, (from, text): (Stream, String)) {
        let ends = if matches!(from, Stream::Out) { &mut self.out } else { &mut self.err };
        ends.add(text.as_bytes());
        self.sink.add(text).await;
    }

    fn text(&mut self) -> String {
        let rest = self.sink.whole();
        let mut text = std::mem::take(&mut self.out).text(&rest);
        let errors = std::mem::take(&mut self.err).text(&rest);
        if !errors.is_empty() {
            end_line(&mut text);
        }
        text + &errors
    }
}

fn end_line(text: &mut String) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
}

/// How long a stream may stay open after the command ended or was stopped.
const PATIENCE: Duration = Duration::from_secs(5);

impl Tool for Shell {
    fn spec(&self) -> &Spec {
        &self.spec
    }
    fn kind(&self) -> XTool {
        self.kind
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: Args = args(&self.spec.name, input)?;
        if a.command.trim().is_empty() {
            return Err("command is empty.".into());
        }
        // Each quote and backslash may need one more character on the command line.
        let length = || a.command.encode_utf16().count() + a.command.matches(['"', '\\']).count();
        if !self.program.is_bash && length() > POWERSHELL_CHARS {
            return Err("The command is too long for PowerShell, which takes about 32000 characters. Put the long text \
                        into a file with Write, and let a shorter command read it."
                .into());
        }
        if a.run_in_background && self.background.is_none() {
            return Err("run_in_background is not available to you. Run the command without it.".into());
        }
        let timeout_ms = (!a.run_in_background).then(|| a.timeout.unwrap_or(DEFAULT_MS));
        Ok(Plan { timeout_ms, ..Access::Shell(a.command).into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (program, background) = (self.program.clone(), self.background.clone());
        Box::pin(async move {
            let Ok(a) = args::<Args>("shell", job.input()) else { return Output::error("Wrong arguments.") };
            let what = a.description.as_deref().unwrap_or(&a.command);
            if let Some(b) = background.as_ref().filter(|_| a.run_in_background) {
                return b.clone().run(&program, &a.command, what, &job).await;
            }
            let ms = a.timeout.unwrap_or(DEFAULT_MS);
            let mut process = match program.start(&a.command, &job) {
                Ok(p) => p,
                Err(e) => return Output::error(e),
            };
            let said = Said::by(&mut process, &job.settings().env.hidden);
            let sink = Sink::new(job.outputs(), &a.command);
            let mut heard = Heard { said, sink, out: Ends::default(), err: Ends::default() };
            let (until, mut open) = (Instant::now() + Duration::from_millis(ms), true);
            let ended = loop {
                // Only the wait for a piece is in here, since what else happens first cancels it.
                let piece = tokio::select! {
                    piece = heard.said.next(), if open => piece,
                    status = exit(process.0.as_mut()) => break Some(status),
                    () = tokio::time::sleep_until(until) => break None,
                };
                open = piece.is_some();
                if let Some(piece) = piece {
                    heard.add(piece).await;
                }
            };
            if let (None, Some(b)) = (&ended, background.filter(|_| !a.stop_at_timeout)) {
                let waits = match heard.sink.asks() {
                    true => " Its last words look like a question. It can't be answered here, so stop the task if it waits for that.",
                    false => "",
                };
                let so_far = heard.text();
                let Heard { said, sink, .. } = heard;
                let (id, path) = b.take_over(what, process, said, sink).await;
                let so_far = if so_far.is_empty() { "Nothing yet.".into() } else { so_far };
                let text = format!(
                    "The command still runs after {ms} ms, so it goes on in the background as task {id}. It was not started \
                     again. Its output goes to {path}. A notice will tell when it ends, so don't wait for it.{waits}\n\
                     Its output so far:\n{so_far}"
                );
                return Output { started: vec![id], ..Output::ok(text) };
            }
            if ended.is_none() {
                process.stop();
                let _ = tokio::time::timeout(PATIENCE, exit(process.0.as_mut())).await;
            }
            // On Unix a program left running holds the pipe, as may one that escaped the kill.
            let patience = tokio::time::sleep(PATIENCE);
            tokio::pin!(patience);
            while open {
                // The time is looked at first, so that a program that never pauses can't put it off.
                let piece = tokio::select! {
                    biased;
                    () = &mut patience => break,
                    piece = heard.said.next() => piece,
                };
                open = piece.is_some();
                if let Some(piece) = piece {
                    heard.add(piece).await;
                }
            }
            // What was held back for more, such as half a character, comes no other way while the output is open.
            if open {
                while let Some(piece) = heard.said.left() {
                    heard.add(piece).await;
                }
            }
            let mut text = heard.text();
            clear(process.0.as_mut()).await;
            if open {
                end_line(&mut text);
                text += "[Something the command started kept the output open. This is what came until now.]";
            }
            match ended {
                Some(Ok(s)) if s.success() => Output::ok(if text.is_empty() { "[No output]".into() } else { text }),
                Some(Ok(s)) => Output::error(format!("Exit code {}\n{text}", exit_code(s))),
                Some(Err(e)) => Output::error(format!("Lost track of the command: {e}.\n{text}")),
                None => Output::error(format!("Stopped after {ms} ms.\n{text}")),
            }
        })
    }
}
