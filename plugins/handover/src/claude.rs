//! Starts the installed `claude` program and waits for its answer. It signs in by itself with what its user set up: this never
//! reads, keeps or passes on a login.

use misan_harness::env::Env;
use misan_harness::settings::native;
use process_wrap::tokio::*;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

/// More than an answer can have.
const MOST_BYTES: u64 = 20_000_000;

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
        let _ = self.0.start_kill();
    }
}

fn start(program: &Path, folder: &Path) -> Result<Running, String> {
    let mut wrap = CommandWrap::with_new(program, |c| {
        // Auto: its own check decides on each call, since nobody can be asked.
        c.args(["-p", "Do the task that stands on the standard input.", "--output-format", "json", "--permission-mode", "auto"]);
        // With a key of the API it would not use the login, and cost extra. Its own login is the user's to set up.
        for name in Env::default().left_out(&[]).iter().filter(|n| *n != "CLAUDE_CODE_OAUTH_TOKEN") {
            c.env_remove(name);
        }
        for name in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDECODE", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_SESSION_ID"] {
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

async fn all(from: Option<impl AsyncRead + Unpin>) -> String {
    let mut bytes = vec![];
    if let Some(from) = from {
        let _ = from.take(MOST_BYTES).read_to_end(&mut bytes).await;
    }
    String::from_utf8_lossy(&bytes).trim().into()
}

pub async fn run(program: &Path, folder: &Path, task: &str, limit: Duration) -> End {
    let mut child = match start(program, folder) {
        Ok(c) => c,
        Err(e) => return End::Failed(e),
    };
    let (to, out, err) = (child.0.stdin().take(), child.0.stdout().take(), child.0.stderr().take());
    let tell = async move {
        if let Some(mut to) = to {
            // It may end before it read all.
            let _ = to.write_all(task.as_bytes()).await;
        }
    };
    let ended = tokio::time::timeout(limit, async {
        let ((), out, err) = tokio::join!(tell, all(out), all(err));
        (child.0.wait().await, out, err)
    });
    let Ok((status, out, err)) = ended.await else {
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
