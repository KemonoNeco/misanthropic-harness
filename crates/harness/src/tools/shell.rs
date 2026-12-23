use super::background::{unfinished, Background, Folder};
use super::jobs::{Jobs, Notices};
use super::*;
use process_wrap::tokio::*;
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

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

    /// Starts a command with nothing to read from, and pipes for what it writes.
    pub(super) fn start(&self, command: &str, project: &Path) -> Result<Process, String> {
        let project = crate::settings::native(project);
        let mut wrap = CommandWrap::with_new(&self.path, |c| {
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
        #[cfg(unix)]
        wrap.wrap(ProcessGroup::leader());
        wrap.spawn().map(Process).map_err(|e| format!("The command could not start: {e}."))
    }
}

/// A command that was started. When this is dropped, it is killed with everything it started.
pub(super) struct Process(pub(super) Box<dyn ChildWrapper>);

impl Drop for Process {
    fn drop(&mut self) {
        // On Unix, KillOnDrop alone would only reach the shell itself.
        kill(self.0.as_mut());
    }
}

/// Kills a process that was started in a group or job of its own, with everything it started.
pub(super) fn kill(child: &mut dyn ChildWrapper) {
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
fn descendants(root: u32) -> Vec<u32> {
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
fn kill_each(all: &[u32]) {
    if all.is_empty() {
        return;
    }
    let mut c = std::process::Command::new("/bin/sh");
    c.args(["-c", "kill -9 \"$@\"", "sh"]).args(all.iter().map(u32::to_string));
    let _ = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

pub(super) fn exit_code(s: ExitStatus) -> String {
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
    pub fn in_background(mut self, jobs: Arc<Jobs>, notices: Notices, folder: Folder) -> Shell {
        self.spec.schema["properties"]["run_in_background"] = json!({
            "type": "boolean",
            "description": "Go on at once, without a time limit. Output goes to a file, and a notice tells when it ends"
        });
        self.background = Some(Background::new(jobs, notices, folder));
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

    fn text(mut self) -> String {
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
        format!("{a}\n[{dropped} bytes left out]\n{b}")
    }
}

/// A stream that is being read. What came so far can be taken at any time.
struct Reading {
    task: tokio::task::JoinHandle<()>,
    ends: Arc<Mutex<Ends>>,
}

impl Reading {
    fn of(from: Option<impl AsyncRead + Unpin + Send + 'static>) -> Reading {
        let ends: Arc<Mutex<Ends>> = Arc::default();
        let to = ends.clone();
        let task = tokio::spawn(async move {
            let Some(mut from) = from else { return };
            let mut buf = vec![0; 16 * 1024];
            while let Ok(n @ 1..) = from.read(&mut buf).await {
                to.lock().unwrap_or_else(PoisonError::into_inner).add(&buf[..n]);
            }
        });
        Reading { task, ends }
    }

    /// The text, and whether something still held the stream open when the patience ran out.
    async fn text(mut self, patience: Duration) -> (String, bool) {
        let held = tokio::time::timeout(patience, &mut self.task).await.is_err();
        self.task.abort();
        let ends = std::mem::take(&mut *self.ends.lock().unwrap_or_else(PoisonError::into_inner));
        (ends.text(), held)
    }
}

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
            let project = job.settings().project();
            if let Some(b) = background.filter(|_| a.run_in_background) {
                let what = a.description.as_deref().unwrap_or(&a.command);
                return b.run(&program, &a.command, what, project).await;
            }
            let ms = a.timeout.unwrap_or(DEFAULT_MS);
            let mut process = match program.start(&a.command, project) {
                Ok(p) => p,
                Err(e) => return Output::error(e),
            };
            let child = &mut process.0;
            let out = Reading::of(child.stdout().take());
            let err = Reading::of(child.stderr().take());
            let ended = tokio::time::timeout(Duration::from_millis(ms), exit(child.as_mut())).await;
            if ended.is_err() {
                kill(child.as_mut());
                let _ = tokio::time::timeout(Duration::from_secs(5), exit(child.as_mut())).await;
            }
            let (mut text, mut held) = (String::new(), false);
            for part in [out, err] {
                // On Unix a program left running holds the pipe, as may one that escaped the kill.
                let (t, open) = part.text(Duration::from_secs(5)).await;
                held |= open;
                if !text.is_empty() && !text.ends_with('\n') && !t.is_empty() {
                    text.push('\n');
                }
                text += &t;
            }
            clear(process.0.as_mut()).await;
            if held {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text += "[Something the command started kept the output open. This is what came until now.]";
            }
            match ended {
                Ok(Ok(s)) if s.success() => Output::ok(if text.is_empty() { "[No output]".into() } else { text }),
                Ok(Ok(s)) => Output::error(format!("Exit code {}\n{text}", exit_code(s))),
                Ok(Err(e)) => Output::error(format!("Lost track of the command: {e}.\n{text}")),
                Err(_) => Output::error(format!("Stopped after {ms} ms.\n{text}")),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test(start_paused = true)]
    async fn what_came_is_kept_when_a_stream_stays_open() {
        let (mut to, from) = tokio::io::duplex(64);
        to.write_all(b"said").await.unwrap();
        let reading = Reading::of(Some(from));
        assert_eq!(reading.text(Duration::from_secs(5)).await, ("said".to_string(), true));
        let (mut to, from) = tokio::io::duplex(64);
        to.write_all(b"all").await.unwrap();
        drop(to);
        assert_eq!(Reading::of(Some(from)).text(Duration::from_secs(5)).await, ("all".to_string(), false));
    }
}
