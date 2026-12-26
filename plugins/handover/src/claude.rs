//! Starts the installed `claude` program and waits for its answer. It signs in by itself with what its user set up: this never
//! reads, keeps or passes on a login.

use misan_harness::env::Env;
use misan_harness::settings::native;
use misan_harness::tools::shell::kill;
use process_wrap::tokio::*;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;

/// More than an answer can have.
const MOST_BYTES: usize = 20_000_000;
/// How long to wait for the rest of what it wrote once it ended.
const REST: Duration = Duration::from_secs(5);

/// How it ended.
pub enum End {
    /// Its answer.
    Done(String),
    /// Why it did not get done, such as a usage limit or a missing login, in its own words.
    Failed(String),
}

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    result: String,
    #[serde(default)]
    is_error: bool,
}

/// Where its installer puts it, or else what the search path has.
pub fn find() -> Option<PathBuf> {
    let name = if cfg!(windows) { "claude.exe" } else { "claude" };
    let own = std::env::home_dir().map(|h| h.join(".local/bin").join(name));
    let listed = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).map(|d| d.join(name)).collect::<Vec<_>>());
    own.into_iter().chain(listed.into_iter().flatten()).find(|p| p.is_absolute() && p.is_file())
}

/// Kills it with everything that it started when this is dropped.
struct Running(Box<dyn ChildWrapper>);

impl Drop for Running {
    fn drop(&mut self) {
        kill(self.0.as_mut());
    }
}

/// What would make it use another service, or another account, than the login that the user agreed to.
const ELSEWHERE: &[&str] = &[
    "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY",
];
/// Set if this program was itself started by Claude Code.
const NESTED: &[&str] = &["CLAUDECODE", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_SESSION_ID"];

fn start(program: &Path, folder: &Path, model: &str) -> Result<Running, String> {
    let mut wrap = CommandWrap::with_new(program, |c| {
        // Auto: its own check decides on each call, since nobody can be asked.
        c.args(["-p", "Do the task that stands on the standard input.", "--output-format", "json", "--permission-mode", "auto", "--model", model]);
        // With a key of the API it would not use the login, and cost extra. Its own login is the user's to set up.
        for name in Env::default().left_out(&[]).iter().filter(|n| *n != "CLAUDE_CODE_OAUTH_TOKEN") {
            c.env_remove(name);
        }
        for name in ELSEWHERE.iter().chain(NESTED) {
            c.env_remove(name);
        }
        c.current_dir(native(folder)).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    });
    wrap.wrap(KillOnDrop);
    #[cfg(windows)]
    wrap.wrap(CreationFlags(0x0800_0000)).wrap(JobObject);
    #[cfg(unix)]
    wrap.wrap(ProcessGroup::leader());
    wrap.spawn().map(Running).map_err(|e| format!("Claude Code could not start: {e}."))
}

/// Reads on its own, so that what came is there also if the end never comes.
fn read(from: Option<impl AsyncRead + Unpin + Send + 'static>) -> (Arc<Mutex<Vec<u8>>>, JoinHandle<()>) {
    let bytes = Arc::<Mutex<Vec<u8>>>::default();
    let to = bytes.clone();
    let reads = tokio::spawn(async move {
        let (Some(mut from), mut part) = (from, vec![0; 64 * 1024]) else { return };
        while let Ok(n @ 1..) = from.read(&mut part).await {
            let mut all = to.lock().unwrap_or_else(PoisonError::into_inner);
            // Read to the end all the same, or it would wait for ever to write the rest.
            let n = n.min(MOST_BYTES - all.len());
            all.extend_from_slice(&part[..n]);
        }
    });
    (bytes, reads)
}

pub async fn run(program: &Path, folder: &Path, model: &str, task: &str, limit: Duration) -> End {
    let mut child = match start(program, folder, model) {
        Ok(c) => c,
        Err(e) => return End::Failed(e),
    };
    let (out, reads_out) = read(child.0.stdout().take());
    let (err, reads_err) = read(child.0.stderr().take());
    let to = child.0.stdin().take();
    let tell = async move {
        if let Some(mut to) = to {
            // It may end before it read all.
            let _ = to.write_all(task.as_bytes()).await;
        }
    };
    // Only for itself, not for what it leaves running, such as a build server.
    let ended = tokio::time::timeout(limit, async { tokio::join!(tell, child.0.inner_mut().wait()).1 }).await;
    drop(child);
    let _ = tokio::time::timeout(REST, async { tokio::join!(reads_out, reads_err) }).await;
    let text = |b: &Mutex<Vec<u8>>| String::from_utf8_lossy(&b.lock().unwrap_or_else(PoisonError::into_inner)).trim().to_string();
    let (out, err) = (text(&out), text(&err));
    let Ok(status) = ended else {
        return End::Failed(format!("It was stopped after {} minutes.", limit.as_secs().div_ceil(60)));
    };
    let answer: Option<Answer> = serde_json::from_str(&out).ok();
    match (status, answer) {
        (Ok(s), Some(a)) if s.success() && !a.is_error => End::Done(a.result),
        (_, Some(a)) if !a.result.trim().is_empty() => End::Failed(a.result),
        (Ok(s), _) => {
            let code = s.code().map_or("no exit code".into(), |c| format!("exit code {c}"));
            let words = if err.is_empty() { out } else { err };
            End::Failed(format!("It ended with {code} and without an answer that can be read.\n{words}").trim().into())
        }
        (Err(e), _) => End::Failed(format!("It was lost track of: {e}.")),
    }
}
