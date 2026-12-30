//! A browser for the agent: the MCP server of Playwright, with a profile of its own. Off unless a program turns it on.
//!
//! The user's own browser and its profile are never touched. The server starts at a fixed version, in a folder of its own and not
//! in the project, since npm takes programs and settings from the folder that it is started in, which an agent can write to. Its
//! calls go through the guard as those of any MCP server, and what it reads counts as text by others. No agent reads its folder:
//! what the server writes there, such as the log of a page, would come without that mark.
//!
//! Looking at the page that is open asks nobody: its text, its messages and the list of tabs. Each step that does something still asks.
//!
//! The harness sees the address that a call names, and holds it to what WebFetch holds it to: no files, no addresses with a
//! password, no connection without encryption but to this computer, and what the user's rules close for WebFetch is closed here
//! too. It does not see where a link, a form, a script of the page, code of `browser_evaluate` or a redirect leads. Playwright itself refuses files there, but
//! other computers in the network and servers on this one can be reached so. The switch for local models only doesn't hold it, as
//! it doesn't hold WebFetch.

use super::mcp::Server;
use super::web;
use crate::session::Config;
use crate::settings::Settings;
use serde_json::Value;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What the server is called, and so its tools: `mcp__browser__browser_navigate`.
pub const NAME: &str = "browser";
/// Never the newest one, which could be another program each day. It names the versions of all that it needs just as exactly.
pub const PACKAGE: &str = "@playwright/mcp@0.0.88";
/// The program that fetches and starts it comes with Node.js.
const STARTER: &str = "npx";
/// The first start loads the server.
const CONNECT: Duration = Duration::from_secs(120);
/// The one tool that is left out. Its code runs in the server and not in the page: it reads and writes any file of the user, also one
/// that their rules or the guard close for all other tools, and the guard can't tell that from the text of a program. All others go the
/// way of every call. The server itself only takes files for an upload that lie in its folder, and code in a page reaches no files.
const LEFT_OUT: &str = "browser_run_code";
/// What the user may set for the server with variables. All others that it knows stay behind, since some lead it to a browser that
/// is already open, to another profile or to files.
const KEPT: [&str; 6] = ["BROWSER", "EXECUTABLE_PATH", "HEADLESS", "SANDBOX", "PROXY_SERVER", "PROXY_BYPASS"];

/// Options of npm that it hands on in variables. If this program was started by npx, they say what that one runs, and not the one here.
const OUTER: [&str; 7] =
    ["PACKAGE", "CALL", "WORKSPACE", "WORKSPACES", "INCLUDE_WORKSPACE_ROOT", "NODE_OPTIONS", "SCRIPT_SHELL"];

/// The folders for the browser. All lie in one that is the harness's own.
struct Folders {
    /// With the cookies of the sites where the user signed in there.
    profile: PathBuf,
    /// Pictures and other files that the server writes. It runs here, and reaches no other files.
    files: PathBuf,
    /// Where npm looks for programs and settings. Nothing but the harness puts anything here.
    start: PathBuf,
}

/// Below the folder for the browser: those that are there for one session only, and a file that whoever makes or removes one locks.
const PASSING: &str = "passing";
const LOCK: &str = "lock";
/// How long a browser that was ended may still hold its files.
const LETS_GO: Duration = Duration::from_secs(10);

impl Folders {
    fn of(folder: &Path) -> Folders {
        let [profile, files, start] = ["profile", "files", "start"].map(|f| folder.join(f));
        Folders { profile, files, start }
    }
}

/// The server, with all that it keeps in this folder.
pub(super) fn server(folder: &Path) -> Server {
    let f = Folders::of(folder);
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let args = [
        "--yes", "--ignore-scripts", "--prefer-offline", "--prefix", &text(&f.start), PACKAGE, "--user-data-dir", &text(&f.profile),
        "--output-dir", &text(&f.files),
        // Else a page could offer the agent tools of its own.
        "--no-webmcp",
        // Else each page that opens is written to a file that the agent can't find. It asks for what it needs.
        "--snapshot-mode", "none",
    ]
    .map(String::from);
    Server { connect_time: CONNECT, browser: Some(folder.into()), ..Server::command(NAME, STARTER, args) }
}

/// Gives the agent a browser, which keeps everything in this folder. The folder must be whole and outside the project.
pub fn add(c: &mut Config, folder: &Path) -> Result<(), String> {
    if !folder.is_absolute() {
        return Err(format!("The folder for the browser needs its whole path, not {}.", folder.display()));
    }
    c.mcp.push(server(folder));
    keeps_from(&mut c.settings, folder)
}

/// The same with a profile that is there for this session alone and goes with it, so that more than one can have a browser at a time. Nothing that
/// the user did in another one is there, such as signing in.
pub fn add_passing(c: &mut Config, folder: &Path) -> Result<(), String> {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let name = format!("{}-{}-{now}", std::process::id(), MADE.fetch_add(1, Ordering::SeqCst));
    add(c, &folder.join(PASSING).join(name))?;
    // All of them, and not only its own.
    keeps_from(&mut c.settings, folder)
}

/// Keeps the agent out of the folder, and from changing what the browser starts with. For each session that could reach it, also
/// without a browser.
pub fn keeps_from(settings: &mut Settings, folder: &Path) -> Result<(), String> {
    settings.guard(folder);
    settings.lock_away(folder)
}

/// Why there can be no browser here, for the user. Nothing if there can.
pub fn missing() -> Option<String> {
    which::which(STARTER).is_err().then(|| format!("The browser {}.", needs()))
}

/// What to say if npm is not there.
pub(super) fn needs() -> String {
    "needs Node.js, which is not installed here (https://nodejs.org has it)".into()
}

/// The folder of a browser that is there for one session. It is removed once this is dropped, or by the next one if the program ended before.
pub(super) struct Passing(PathBuf, Option<File>);

impl Passing {
    /// Makes it, and removes those that nobody uses any more.
    fn make(folder: &Path) -> std::io::Result<Passing> {
        let all = folder.parent().unwrap_or(folder);
        make(all)?;
        // Else one that is just made could count as left behind.
        let turn = File::create(all.join(LOCK))?;
        turn.lock()?;
        for old in std::fs::read_dir(all)?.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            let is_used = File::open(old.join(LOCK)).is_ok_and(|f| matches!(f.try_lock(), Err(TryLockError::WouldBlock)));
            if !is_used {
                // One that can't be removed now is tried again the next time.
                let _ = std::fs::remove_dir_all(&old);
            }
        }
        make(folder)?;
        let used = File::create(folder.join(LOCK))?;
        used.lock()?;
        Ok(Passing(folder.into(), Some(used)))
    }
}

impl Drop for Passing {
    fn drop(&mut self) {
        let (folder, used) = (std::mem::take(&mut self.0), self.1.take());
        // The browser ends a moment after its server, and still writes.
        std::thread::spawn(move || {
            let until = Instant::now() + LETS_GO;
            while std::fs::remove_dir_all(&folder).is_err() && folder.exists() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100));
            }
            drop(used);
        });
    }
}

/// Makes the folders, and says in which one the server runs. Nobody else on this computer can look into them.
pub(super) fn prepare(folder: &Path) -> Result<(PathBuf, Option<Passing>), String> {
    let is_passing = folder.parent().is_some_and(|p| p.ends_with(PASSING));
    let made = is_passing.then(|| Passing::make(folder)).transpose();
    let passing = made.map_err(|e| format!("its folder {} can't be made: {e}", folder.display()))?;
    let f = Folders::of(folder);
    for at in [&f.profile, &f.files, &f.start] {
        make(at).map_err(|e| format!("its folder {} can't be made: {e}", at.display()))?;
    }
    // npx looks here for programs before all other places, and the tools of the browser write files here, such as the answer of a page.
    let programs = f.files.join("node_modules");
    let gone = match programs.symlink_metadata() {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(&programs),
        Ok(_) => std::fs::remove_file(&programs),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    };
    gone.map_err(|e| format!("{} is in the way and can't be removed: {e}", programs.display()))?;
    Ok((f.files, passing))
}

/// Makes a folder that nobody else on this computer can look into.
pub(super) fn make(folder: &Path) -> std::io::Result<()> {
    let mut new = std::fs::DirBuilder::new();
    new.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
    new.create(folder)
}

/// The variables of this program that the server must not get.
pub(super) fn left_behind() -> Vec<std::ffi::OsString> {
    let is_one = |name: &std::ffi::OsString| {
        let name = name.to_string_lossy().to_uppercase();
        name.strip_prefix("PLAYWRIGHT_MCP_").is_some_and(|n| !KEPT.contains(&n))
            || name.strip_prefix("NPM_CONFIG_").is_some_and(|n| OUTER.contains(&n))
    };
    std::env::vars_os().map(|(name, _)| name).filter(is_one).collect()
}

/// Whether the agent gets this tool of the server.
pub(super) fn has(tool: &str) -> bool {
    !tool.starts_with(LEFT_OUT)
}

/// Whether this call only looks at the page that is open. Another argument, such as the name of a file to write to, makes it one like all others. This holds
/// for the fixed version of the server alone, whose tools are known.
pub(super) fn only_looks(tool: &str, input: &Value) -> bool {
    let takes: &[&str] = match tool {
        "browser_snapshot" => &["target", "depth", "boxes"],
        "browser_console_messages" => &["level", "all"],
        "browser_tabs" if input["action"] == "list" => &["action"],
        _ => return false,
    };
    input.as_object().is_some_and(|all| all.keys().all(|k| takes.contains(&k.as_str())))
}

/// The address that a call opens, as WebFetch would load it. An error if WebFetch would refuse it.
pub(super) fn opens(input: &Value) -> Result<Option<String>, String> {
    input.get("url").and_then(Value::as_str).map(web::address_with_place).transpose()
}
