//! Tools and resources from servers that speak the Model Context Protocol (MCP).
//!
//! What a server says about its tools is shown to the model, but never decides anything: the guard treats every call as
//! one that acts on another program, whatever the server claims about it. If a tool describes itself differently than in
//! an earlier session, the user is asked before it is used, whatever their rules allow: they agreed to something else.

pub use super::mcp_add::Agreed;
use super::shelf::NAME;
use super::shell::kill;
use super::*;
use crate::compact::BYTES_PER_TOKEN;
use crate::guard::{hold_back, in_order, Approver};
use crate::local::LocalOnly;
use crate::plugin::{Incoming, Say};
use crate::secrets::{has_secret, without_keys};
use crate::store::{aside, Store};
use base64::prelude::{Engine, BASE64_STANDARD};
use futures::future::join_all;
use percent_encoding::percent_decode_str;
use process_wrap::tokio::*;
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use rmcp::model::{self as wire, CallToolRequestParams, ContentBlock, ReadResourceDirectoryRequestParams, ReadResourceRequestParams, ResourceContents};
use rmcp::service::{ClientInitializeError, RunningService};
use rmcp::transport::streamable_http_client::{StreamableHttpClientTransportConfig, StreamableHttpError};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{serve_client_with_lifecycle, ClientLifecycleMode, RoleClient, ServiceError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::error::Error;
use std::future::Future;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::watch;
use crate::env::{Env, Hidden};
use super::output::Keeper;
use crate::origin::mark;
use misan_gate::XOrigin;
use tokio::time::timeout;

/// Characters of a tool's description.
const DESCRIPTION: usize = 2000;
/// Bytes of a tool's schema.
const SCHEMA: usize = 50_000;
/// Pages of a list of what is in a folder, or of tools that have to be read one by one.
const PAGES: usize = 50;
/// Tools of one server.
const TOOLS: usize = 500;
/// Bytes of text that one call gives back.
const TEXT: usize = 100_000;
/// Pictures of one call, and their bytes as base64 together.
const PICTURES: usize = 10;
const PICTURE_BYTES: usize = 5_000_000;
/// Bytes shown from the end of what a server's process writes to its error output, and of any error message.
const WORDS: usize = 2000;
/// Bytes kept of that output, more than are shown, so that a key is whole when it is hidden.
const KEPT: usize = 4 * WORDS;
/// Bytes that the user sees of a changed description, before and now.
const SHOWN: usize = 4000;
/// Bytes shown before and after what changed.
const AROUND: usize = 120;
/// The most tokens that tools take which are there from the start since they are small, and the share of what the model can
/// hold.
const SMALL: u64 = 8_000;
const SMALL_PART: u64 = 20;

/// How the name of a server begins that was added while the session runs. So the user and the model can tell it from those of the
/// settings, and no rule for one of those lets its tools run.
pub(crate) const ADDED: &str = "added-";

/// A word as a shell reads it, so that the guard finds in it what it would find in the same command.
pub(super) fn quoted(word: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "@%+=:,./\\_-".contains(c);
    // On Windows, a backslash stands in paths, and nothing else needs one here.
    let plain = !word.is_empty() && word.chars().all(plain) && (cfg!(windows) || !word.contains('\\'));
    if plain { word.into() } else { format!("'{}'", word.replace('\'', r"'\''")) }
}

/// An MCP server that the user set up, or that they agreed to while the session runs.
#[derive(Clone)]
pub struct Server {
    /// Letters, digits, - and _. Its tools are called mcp__name__tool, and that is what rules see.
    pub name: String,
    pub at: At,
    /// How long connecting may take, with the list of its tools.
    pub connect_time: Duration,
    /// How long one call may take.
    pub call_time: Duration,
    /// Whether the model only gets the tools' schemas through ToolSearch. `None` lets their size decide: small ones are there
    /// from the start, since loading them later can cost the service's cache of the whole conversation. All such servers
    /// together get up to 8,000 tokens, or a twentieth of what the model can hold if that is less, the smallest first.
    /// Default: `None`.
    pub deferred: Option<bool>,
    /// The folder of the [browser](super::browser), if this is the server for that, which [`add`](super::browser::add) sets up.
    pub browser: Option<PathBuf>,
    /// Whether an agent proposed it, and picked its name. Then only rules that also name [exactly](Server::exactly) this program or
    /// address let its tools run, it gets no keys of the environment, and its resources can't be read. Default: `false`.
    pub proposed: bool,
    /// Where the program starts, if not in the project. It is made if it is not there. Default: `None`.
    pub folder: Option<PathBuf>,
}

#[derive(Clone)]
pub enum At {
    /// A program that is started in the project folder and ends with the session.
    Command { program: String, args: Vec<String>, env: Vec<(String, String)> },
    /// Streamable HTTP.
    Url { url: String, headers: Vec<(String, String)> },
}

impl Server {
    /// What it gets from the user as a key, to be hidden wherever it turns up. Less than what is taken out of its error texts, since a result can
    /// be about any other word.
    pub(crate) fn hide_keys(&self, hidden: &crate::env::Hidden) {
        let named: &[(String, String)] = match &self.at {
            At::Command { args, env, .. } => {
                secrets_in(args).iter().for_each(|k| hidden.add(&format!("a key of {}", self.name), k));
                env
            }
            At::Url { url, headers } => {
                hidden.learn_if_key("URL", url);
                headers
            }
        };
        named.iter().for_each(|(name, value)| hidden.learn_if_key(name, value));
    }

    fn new(name: &str, at: At) -> Server {
        let (connect_time, call_time) = (Duration::from_secs(30), Duration::from_secs(600));
        Server { name: name.into(), at, connect_time, call_time, deferred: None, browser: None, proposed: false, folder: None }
    }

    pub fn command(name: &str, program: &str, args: impl IntoIterator<Item = impl Into<String>>) -> Server {
        let args = args.into_iter().map(Into::into).collect();
        Server::new(name, At::Command { program: program.into(), args, env: vec![] })
    }

    pub fn url(name: &str, url: &str) -> Server {
        Server::new(name, At::Url { url: url.into(), headers: vec![] })
    }

    /// Adds an environment variable for a program, or a header for a web address.
    pub fn with(mut self, key: &str, value: &str) -> Server {
        let (At::Command { env: list, .. } | At::Url { headers: list, .. }) = &mut self.at;
        list.push((key.into(), value.into()));
        self
    }

    /// Which program with which arguments this is, or which address. No two that differ in these have the same text. A program that is
    /// proposed has its whole path here.
    pub fn exactly(&self) -> String {
        match &self.at {
            At::Command { program, args, .. } => {
                std::iter::once(program).chain(args).map(|w| quoted(w)).collect::<Vec<_>>().join(" ")
            }
            At::Url { url, .. } => url.clone(),
        }
    }

    /// Two underscores separate the server from the tool. A name that has them, or could add to them, would let one
    /// server pass its tools off as those of another.
    pub(super) fn check(&self, before: &[Server]) -> Result<(), String> {
        let n = &self.name;
        let plain = n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !plain || n.is_empty() || n.len() > 40 || n.contains("__") || n.ends_with('_') {
            return Err("its name must be 1 to 40 letters, digits, - and _, without __ in it or _ at its end".into());
        }
        if before.iter().any(|s| s.name.eq_ignore_ascii_case(n)) {
            return Err("another server has the same name".into());
        }
        Ok(())
    }

    /// Where the store keeps what the tools say about themselves. The agent chooses the name of a server that it adds, so there the
    /// program or address counts too. Else one that is new would pass for another that changed.
    fn kept_as(&self, place: &str) -> String {
        let what = match &self.at {
            _ if !self.name.starts_with(ADDED) => String::new(),
            At::Command { program, args, .. } => format!(":{:08x}", number(&json!([program, args]).to_string())),
            At::Url { url, .. } => format!(":{:08x}", number(url)),
        };
        format!("mcp:{place}:{}{what}", self.name)
    }

    fn private(&self) -> Private {
        let (mut values, mut origin) = (Vec::<String>::new(), None);
        let read = |v: &String| percent_decode_str(v).decode_utf8_lossy().into_owned();
        let list = match &self.at {
            At::Command { env, args, .. } => {
                values.extend(secrets_in(args));
                let decoded: Vec<String> = values.iter().map(read).collect();
                values.extend(decoded);
                env
            }
            At::Url { url, headers } => {
                if let Ok(u) = reqwest::Url::parse(url) {
                    origin = Some(u.origin().ascii_serialization()).filter(|o| o != "null");
                    // A server may repeat a single part of its address, as it reads it or as it was written.
                    values.extend(u.query_pairs().map(|(_, v)| v.into_owned()));
                    let query = u.query().unwrap_or_default().split('&');
                    let written = query.filter_map(|p| p.split_once('=')).map(|(_, v)| v);
                    let path = u.path_segments().into_iter().flatten();
                    let login = [u.username()].into_iter().chain(u.password());
                    values.extend(u.query().into_iter().chain(written).chain(path).chain(login).map(String::from));
                    let decoded: Vec<String> = values.iter().map(read).collect();
                    values.extend(decoded);
                }
                headers
            }
        };
        let own = list.iter().flat_map(|(_, v)| [Some(v.as_str()), v.split_whitespace().last()]).flatten();
        values.extend(own.map(String::from));
        values.retain(|v| v.len() >= 8);
        values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        Private { values, origin }
    }
}

/// The arguments of a program that must stay private: user names and passwords in addresses, and what a flag such as
/// --api-key is given or a header such as `Authorization: Bearer x` holds. Other arguments, such as names of packages, stay
/// readable.
fn secrets_in(args: &[String]) -> Vec<String> {
    const WORDS: &[&str] = &["key", "token", "secret", "password", "passwd", "authorization", "cookie"];
    let secret = |name: &str| WORDS.iter().any(|word| name.to_ascii_lowercase().contains(word));
    let is_header = |flag: &str| flag == "-H" || flag.eq_ignore_ascii_case("--header");
    let mut found = vec![];
    for (i, arg) in args.iter().enumerate() {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        for u in [Some(arg.as_str()), value].into_iter().flatten().filter_map(|a| reqwest::Url::parse(a).ok()) {
            found.extend([u.username()].into_iter().chain(u.password()).map(String::from));
        }
        if secret(name) {
            let next = || args.get(i + 1).map(String::as_str).filter(|n| name.starts_with('-') && !n.starts_with('-'));
            found.extend(value.or_else(next).map(String::from));
        }
        // What is given as a header counts whatever its name is.
        let (header, given) = match value.filter(|_| is_header(name)) {
            Some(header) => (header, true),
            None => (arg.as_str(), i > 0 && is_header(&args[i - 1])),
        };
        if let Some((name, value)) = header.split_once(':').filter(|(name, _)| given || secret(name)) {
            // The colon of an address is no such colon.
            if !name.contains(char::is_whitespace) && !value.starts_with("//") {
                found.extend([Some(value.trim()), value.split_whitespace().last()].into_iter().flatten().map(String::from));
                // Each cookie has a name of its own.
                found.extend(value.split(';').filter_map(|c| c.split_once('=')).map(|(_, v)| v.trim().to_string()));
            }
        }
    }
    found
}

/// What must not show up in messages to the model and in the record.
struct Private {
    /// The values of variables and headers, secrets among the arguments and the parts of a web address. Those of 8
    /// bytes and more are hidden; shorter ones are not, since hiding them would take ordinary words out of messages.
    values: Vec<String>,
    /// Scheme, host and port of a web address. What follows them in a message is left out, since it can hold a key.
    origin: Option<String>,
}

impl Private {
    fn hide(&self, text: String) -> String {
        self.values.iter().fold(text, |text, p| text.replace(p, "[hidden]"))
    }

    /// Takes out what must stay private, and cuts what is too long.
    fn clean(&self, mut text: String) -> String {
        if let Some(origin) = &self.origin {
            let mut parts = text.split(origin.as_str());
            let mut short = parts.next().unwrap_or_default().to_string();
            for after in parts {
                let end = after.find(|c: char| c.is_whitespace() || "()<>\"',".contains(c)).unwrap_or(after.len());
                short += origin;
                short += &after[end..];
            }
            text = short;
        }
        text = self.hide(text);
        if has_secret(&text) {
            return "[left out, since it holds a key or password]".into();
        }
        if text.len() > 2 * WORDS {
            text = format!("{} [cut]", cut(&text, 2 * WORDS));
        }
        text
    }
}

/// A server's process and all that it started. They end when this is dropped.
struct Process {
    child: Box<dyn ChildWrapper>,
    /// The end of what it wrote to its error output. The sender is gone once that is closed.
    words: watch::Receiver<Vec<u8>>,
    /// Goes after the program that uses it.
    profile: Option<browser::Passing>,
}

impl Drop for Process {
    fn drop(&mut self) {
        kill(self.child.as_mut());
    }
}

impl Process {
    /// Looks for files, so it must not run on a thread that others wait for. Needs the runtime around it. `leaves` are names of
    /// variables that it does not get.
    fn start(
        program: &str,
        args: &[String],
        env: &[(String, String)],
        project: &Path,
        (inherited, leaves): (&Env, &[std::ffi::OsString]),
    ) -> Result<(Process, (ChildStdout, ChildStdin)), String> {
        let own = env.iter().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).map(|(_, v)| v.into());
        // On Windows this also finds scripts such as npx.cmd.
        let found = which::which_in(program, own.or_else(|| std::env::var_os("PATH")), project)
            .map_err(|_| format!("there is no program {program:?}"))?;
        let mut wrap = CommandWrap::with_new(found, |c| {
            inherited.strip(c, &[crate::effects::program_name(program)]);
            leaves.iter().for_each(|name| _ = c.env_remove(name));
            c.args(args).envs(env.iter().map(|(k, v)| (k, v))).current_dir(project);
            c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            // Keeps scripts from running a program of the project instead of the one they mean.
            #[cfg(windows)]
            c.env("NoDefaultCurrentDirectoryInExePath", "1");
        });
        wrap.wrap(KillOnDrop);
        #[cfg(windows)]
        wrap.wrap(CreationFlags(0x0800_0000)).wrap(JobObject); // no console window
        #[cfg(unix)]
        wrap.wrap(ProcessSession);
        let mut child = wrap.spawn().map_err(|e| format!("{program:?} could not start: {e}"))?;
        let (to, words) = watch::channel(vec![]);
        let pipes = (child.stdout().take(), child.stdin().take(), child.stderr().take());
        let process = Process { child, words, profile: None };
        let (Some(out), Some(into), Some(mut err)) = pipes else { return Err("it has no input or output".into()) };
        tokio::spawn(async move {
            let mut buf = vec![0; 4096];
            while let Ok(n @ 1..) = err.read(&mut buf).await {
                to.send_modify(|all| {
                    all.extend_from_slice(&buf[..n]);
                    all.drain(..all.len().saturating_sub(KEPT));
                });
            }
        });
        Ok((process, (out, into)))
    }
}

/// What a process that ended had to say about it.
async fn last_words(mut words: watch::Receiver<Vec<u8>>, private: &Private) -> String {
    let _ = timeout(Duration::from_millis(500), async { while words.changed().await.is_ok() {} }).await;
    let all = words.borrow();
    // Keys are hidden before the end is taken, so that no part of one is left.
    let text = private.hide(String::from_utf8_lossy(&all).trim().into());
    let from = text.ceil_char_boundary(text.len().saturating_sub(WORDS));
    let mut end = &text[from..];
    // Where something was cut off, the first word may be the rest of a key.
    if from > 0 || all.len() >= KEPT {
        end = end.split_once(char::is_whitespace).map_or("", |(_, rest)| rest);
    }
    if end.is_empty() { String::new() } else { format!(" Its last words, {NOT_USER} {end}") }
}

type Service = RunningService<RoleClient, wire::ClientConfig>;

struct Connection {
    name: String,
    call_time: Duration,
    private: Private,
    service: Service,
    process: Option<Process>,
    /// Whether its tools open web pages, see [`super::browser`].
    browser: bool,
    /// Which one it is, if the agent proposed it.
    exactly: Option<String>,
}

/// What caused an error. The library's error for a failed request shows it but does not say that it is the cause.
fn cause<'a>(e: &'a (dyn Error + 'static)) -> Option<&'a (dyn Error + 'static)> {
    match e.downcast_ref::<StreamableHttpError<reqwest::Error>>() {
        Some(StreamableHttpError::Client(e)) => Some(e),
        _ => e.source(),
    }
}

/// An error with what caused it.
fn chain(e: &(dyn Error + 'static)) -> String {
    let mut text = e.to_string();
    let mut at = cause(e);
    while let Some(e) = at {
        let more = e.to_string();
        if !text.contains(&more) {
            text += &format!(": {more}");
        }
        at = cause(e);
    }
    text
}

/// JSON for the model, with the line breaks and tabs of its texts as they are, so that code and other text in data stay
/// readable. The guard resolves escapes, so it sees the addresses in either form.
pub(super) fn json_text(v: &Value) -> String {
    let real = |s: &str| s.replace(r"\n", "\n").replace(r"\t", "\t").replace(r"\r", "\r");
    // What stands between two written backslashes can't end inside an escape.
    v.to_string().split(r"\\").map(real).collect::<Vec<_>>().join(r"\\")
}

/// Stands before what a server says, which the model must not take for the user's words.
fn whose(server: &str) -> String {
    format!("From the MCP server {server}, {NOT_USER}")
}

/// Stands before an error, which can hold what the server wrote.
const ERROR: &str = "The error, not from the user:\n";
/// Stands in all that marks words of a server.
const NOT_USER: &str = "not from the user:";

/// Why a redirect is not followed.
const MOVED: &str = "the server has moved, to a place that the message is not sent on to. Its address in the settings of \
                     this program has to be changed to the new one";

/// Follows a server that moved to another path, but never takes the user's headers to another host. After 301, 302 and
/// 303 the client would ask for the new address without the message, so only 307 and 308 are followed.
/// One on this computer is nothing for a proxy, which would get the headers and all that is said.
fn web_client(is_here: bool, only: Option<&LocalOnly>) -> Result<reqwest::Client, String> {
    let same = Policy::custom(|a| {
        let stays = a.previous().first().is_some_and(|first| first.origin() == a.url().origin());
        let whole = matches!(a.status().as_u16(), 307 | 308);
        if stays && whole && a.previous().len() <= 5 { a.follow() } else { a.error(MOVED) }
    });
    let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
    let client = if is_here { client.no_proxy() } else { client };
    // The policy for redirects stays on the same host, which was checked.
    let client = if let Some(l) = only { l.client(client) } else { client };
    client.redirect(same).build().map_err(|e| chain(&e))
}

type Web = StreamableHttpClientTransport<reqwest::Client>;

fn web_transport(url: &str, headers: &[(String, String)], only: Option<&LocalOnly>) -> Result<Web, String> {
    let url = reqwest::Url::parse(url).map_err(|e| format!("its address is not valid: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("its address must start with https:// or http://, not {}:", url.scheme()));
    }
    // Nobody can tell whether it searches or asks a model.
    only.map_or(Ok(()), |l| l.check(url.as_str()))?;
    let is_here = url.host_str().is_some_and(crate::guard::is_here);
    let mut all = HashMap::new();
    for (k, v) in headers {
        let name = HeaderName::try_from(k).map_err(|_| format!("{k:?} is not a valid header name"))?;
        let mut value = HeaderValue::try_from(v).map_err(|_| format!("the header {k} has a value that is not valid"))?;
        value.set_sensitive(true);
        all.insert(name, value);
    }
    let config = StreamableHttpClientTransportConfig::with_uri(url.as_str()).custom_headers(all);
    Ok(StreamableHttpClientTransport::with_client(web_client(is_here, only)?, config))
}

/// Why there is no connection. `refused` means that the server is there but didn't accept the greeting.
struct NoStart {
    refused: bool,
    why: String,
}

impl From<String> for NoStart {
    fn from(why: String) -> NoStart {
        NoStart { refused: false, why }
    }
}

async fn greet(
    s: &Server,
    project: &Path,
    (inherited, only): (&Env, Option<&LocalOnly>),
    how: ClientLifecycleMode,
) -> Result<(Service, Option<Process>), NoStart> {
    let me = wire::Implementation::new("misan", env!("CARGO_PKG_VERSION"));
    let me = wire::ClientConfig::new(wire::ClientCapabilities::default(), me);
    let (service, process) = match s.at.clone() {
        At::Command { program, args, env } => {
            let (inherited, browser) = (inherited.clone(), s.browser.clone());
            let (project, own_folder) = (s.folder.clone().unwrap_or_else(|| project.into()), s.folder.is_some());
            let start = move || {
                if own_folder {
                    browser::make(&project).map_err(|e| format!("its folder {} can't be made: {e}", project.display()))?;
                }
                let Some(folder) = browser else { return Process::start(&program, &args, &env, &project, (&inherited, &[])) };
                let (folder, profile) = browser::prepare(&folder)?;
                let own = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.into()).or_else(|| std::env::var_os("PATH"));
                if which::which_in(&program, own, &folder).is_err() {
                    return Err(format!("it {}", browser::needs()));
                }
                let (mut process, pipes) = Process::start(&program, &args, &env, &folder, (&inherited, &browser::left_behind()))?;
                process.profile = profile;
                Ok((process, pipes))
            };
            let started = tokio::task::spawn_blocking(start).await.map_err(|e| e.to_string())?;
            let (process, pipes) = started?;
            (serve_client_with_lifecycle(me, pipes, how).await, Some(process))
        }
        At::Url { url, headers } => {
            (serve_client_with_lifecycle(me, web_transport(&url, &headers, only)?, how).await, None)
        }
    };
    let e = match service {
        Ok(service) => return Ok((service, process)),
        Err(e) => e,
    };
    use ClientInitializeError::{ConnectionClosed, JsonRpcError, TransportError};
    let refused = matches!(e, JsonRpcError(_));
    let failed = |error: String| format!("the greeting failed. {ERROR}{error}");
    let why = match (&e, process) {
        (JsonRpcError(e), _) => failed(e.message.to_string()),
        (ConnectionClosed(_) | TransportError { .. }, Some(p)) => {
            format!("it stopped while it started.{}", last_words(p.words.clone(), &s.private()).await)
        }
        (TransportError { error, .. }, _) => failed(chain(error.error.as_ref())),
        (e, _) => failed(chain(e)),
    };
    Err(NoStart { refused, why })
}

impl Connection {
    async fn open(s: &Server, project: &Path, env: (&Env, Option<&LocalOnly>)) -> Result<(Connection, Vec<wire::Tool>), String> {
        // Nearly every server knows the older greeting. Those that dropped it refuse, and get the newer one.
        let new = ClientLifecycleMode::Discover { preferred_versions: vec![wire::ProtocolVersion::LATEST] };
        let (service, process) = match greet(s, project, env, ClientLifecycleMode::Initialize).await {
            Err(old) if old.refused => greet(s, project, env, new).await.map_err(|_| old.why)?,
            other => other.map_err(|e| e.why)?,
        };
        let (browser, exactly) = (s.browser.is_some(), s.proposed.then(|| s.exactly()));
        let c = Connection { name: s.name.clone(), call_time: s.call_time, private: s.private(), service, process, browser, exactly };
        let has_tools = c.service.peer_info().is_some_and(|i| i.capabilities.tools.is_some());
        let tools = if has_tools { c.service.list_all_tools().await } else { Ok(vec![]) };
        let tools = match tools {
            Err(e @ ServiceError::ResponseDecode { .. }) => c.each_tool().await.ok_or(e),
            other => other,
        };
        match tools {
            Ok(tools) => Ok((c, tools)),
            Err(e) => Err(format!("it did not list its tools: {}", c.why(e).await)),
        }
    }

    /// The tools of a list that can't be read as a whole, each read by itself, so that one odd tool does not take the others along. Nothing
    /// if there is no list at all.
    async fn each_tool(&self) -> Option<Vec<wire::Tool>> {
        let (mut all, mut cursor) = (vec![], None::<String>);
        for _ in 0..PAGES {
            let params = cursor.as_ref().map(|c| json!({"cursor": c}));
            let ask = wire::ClientRequest::CustomRequest(wire::CustomRequest::new("tools/list", params));
            let (page, next) = match self.service.send_request(ask).await.ok()? {
                wire::ServerResult::ListToolsResult(r) => (r.tools, r.next_cursor),
                wire::ServerResult::CustomResult(r) => {
                    let next = r.0["nextCursor"].as_str().map(String::from);
                    (r.0["tools"].as_array()?.iter().filter_map(tool).collect(), next)
                }
                _ => return None,
            };
            all.extend(page);
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        Some(all)
    }

    fn has_resources(&self) -> bool {
        self.service.peer_info().is_some_and(|i| i.capabilities.resources.is_some())
    }

    /// Whether it can list what is in one folder.
    fn has_folders(&self) -> bool {
        self.service.peer_info().is_some_and(|i| i.capabilities.supports_directory_read())
    }

    async fn why(&self, e: ServiceError) -> String {
        let text = match (&e, &self.process) {
            (ServiceError::McpError(e), _) => {
                let data = e.data.as_ref().map(|d| format!(" {}", json_text(d))).unwrap_or_default();
                format!("{}\n{}{data}", whose(&self.name), e.message)
            }
            (ServiceError::TransportClosed | ServiceError::TransportSend(_), Some(p)) => format!(
                "The MCP server {} has stopped, so its tools don't work any more in this session. What it was working \
                 on may be half done.{}",
                self.name,
                last_words(p.words.clone(), &self.private).await
            ),
            (ServiceError::ResponseTooLarge { max_line_length }, _) => {
                format!("The answer was larger than {max_line_length} bytes. Ask for less.")
            }
            (e, _) => {
                let error = if let ServiceError::TransportSend(e) = e { chain(e.error.as_ref()) } else { chain(e) };
                format!("The call to the MCP server {} failed. {ERROR}{error}", self.name)
            }
        };
        self.private.clean(text)
    }

    /// Waits for an answer, but not for ever. Giving up tells the server so.
    /// `what` and `asked` are for whoever hears of web requests.
    async fn wait<T: Serialize>(
        &self, what: &str, asked: &impl Serialize, work: impl Future<Output = Result<T, ServiceError>>,
    ) -> Result<T, String> {
        match timeout(self.call_time, crate::wire::call(&self.name, what, asked, work)).await {
            Ok(Ok(t)) => Ok(t),
            Ok(Err(e)) => Err(self.why(e).await),
            Err(_) => Err(format!(
                "The MCP server {} did not answer within {} ms. It may have done part of the work.",
                self.name,
                self.call_time.as_millis()
            )),
        }
    }
}

/// A tool as the model gets it, its name at the server, and what changed about it.
type Listed = (Spec, String, Option<Arc<Changed>>);

/// About how many tokens these tools take in a request.
fn size(tools: &[Listed]) -> u64 {
    let bytes = |s: &Spec| s.name.len() + s.description.len() + s.schema.to_string().len();
    (tools.iter().map(|(s, ..)| bytes(s)).sum::<usize>() / BYTES_PER_TOKEN) as u64
}

/// Which servers' tools are held back, given the size of each and what the user said about it.
fn held(servers: &[(u64, Option<bool>)], window: Option<u64>) -> Vec<bool> {
    let mut room = window.map_or(SMALL, |w| SMALL.min(w / SMALL_PART));
    let mut held: Vec<_> = servers.iter().map(|(_, said)| said.unwrap_or(true)).collect();
    let mut open: Vec<_> = (0..servers.len()).filter(|i| servers[*i].1.is_none()).collect();
    open.sort_by_key(|i| servers[*i].0);
    for i in open {
        let Some(left) = room.checked_sub(servers[i].0) else { break };
        (room, held[i]) = (left, false);
    }
    held
}

/// Connects to all servers at the same time. Also says, for the agent, what went wrong with which one.
pub async fn connect(servers: &[Server], project: &Path) -> (Vec<Arc<dyn Tool>>, Vec<String>) {
    connect_with(servers, project, (&Env::default(), None), None, None).await
}

/// The same with the user's choice of the keys that servers get from the environment. What a server is given by
/// [`Server::with`] always reaches it. With [`LocalOnly`], servers on other computers
/// are refused. The store remembers what the tools say about themselves.
/// `window` is how many tokens the model can hold.
pub(crate) async fn connect_with(
    servers: &[Server],
    project: &Path,
    env: (&Env, Option<&LocalOnly>),
    store: Option<&Store>,
    window: Option<u64>,
) -> (Vec<Arc<dyn Tool>>, Vec<String>) {
    let place = crate::store::project_name(project);
    let project = crate::settings::native(project);
    // Not the keys that the user passes on to programs either: they were not for one that the agent picked.
    let bare = env.0.bare();
    let one = |(i, s): (usize, &Server)| {
        let (s, before, project) = (s.clone(), &servers[..i], &project);
        let own = (if s.proposed { &bare } else { env.0 }, env.1);
        async move {
            s.check(before)?;
            let late = || Err(format!("it did not answer within {} ms", s.connect_time.as_millis()));
            let open = timeout(s.connect_time, Connection::open(&s, project, own)).await.unwrap_or_else(|_| late());
            open.map_err(|e| s.private().clean(e))
        }
    };
    let opened = join_all(servers.iter().enumerate().map(one)).await;
    let (mut tools, mut notes, mut with_resources) = (Vec::<Arc<dyn Tool>>::new(), vec![], vec![]);
    let mut ready = vec![];
    for (s, opened) in servers.iter().zip(opened) {
        let (c, mut list) = match opened {
            Ok(o) => o,
            Err(e) => {
                let note = format!("The MCP server {:?} can't be used in this session: {e}.", s.name);
                // It can hold what the server said as it failed. Then all that sees the note has to know that others had a say.
                let theirs = note.contains(NOT_USER);
                notes.push(if theirs { format!("{}\n{note}", mark(XOrigin::Connector)) } else { note });
                continue;
            }
        };
        if s.browser.is_some() {
            list.retain(|t| browser::has(&t.name));
        }
        if list.len() > TOOLS {
            notes.push(format!("The MCP server {} has {} tools. Only the first {TOOLS} are here.", s.name, list.len()));
            list.truncate(TOOLS);
        }
        let found = if let Some(store) = store {
            let (store, key, tools, env) = (store.clone(), s.kept_as(&place), list.clone(), env.0.clone());
            aside(move || changes(&store, key, &tools, &env)).await.and_then(|found| found)
        } else {
            Ok(HashMap::new())
        };
        let mut changed = match found {
            Ok(found) => found,
            Err(e) => {
                let text = "can't be used in this session, since it is not known whether its tools changed";
                notes.push(format!("The MCP server {} {text}: {e}", s.name));
                continue;
            }
        };
        let c = Arc::new(c);
        let one = |(name, tool): (String, wire::Tool)| {
            let changed = changed.remove(tool.name.as_ref());
            let spec = Spec { description: description(&tool, &s.name), schema: schema(&tool), name };
            (spec, tool.name.into(), changed)
        };
        let list: Vec<Listed> = named(&s.name, list).into_iter().map(one).collect();
        if c.has_resources() {
            if s.proposed {
                notes.push(format!("Of {}, the resources can't be read, only those of servers from the settings.", s.name));
            } else {
                with_resources.push(c.clone());
            }
        }
        ready.push((c, list, s.deferred));
    }
    let asked: Vec<_> = ready.iter().map(|(_, list, deferred)| (size(list), *deferred)).collect();
    for ((server, list, _), deferred) in ready.into_iter().zip(held(&asked, window)) {
        for (spec, real, changed) in list {
            tools.push(Arc::new(McpTool { spec, real, server: server.clone(), deferred, changed }));
        }
    }
    if !with_resources.is_empty() {
        let all: Arc<[Arc<Connection>]> = with_resources.into();
        tools.push(Arc::new(ListResources::new(all.clone())));
        let folders: Arc<[_]> = all.iter().filter(|c| c.has_folders()).cloned().collect();
        tools.push(Arc::new(ReadResource::new(all)));
        if !folders.is_empty() {
            tools.push(Arc::new(ReadFolder::new(folders)));
        }
    }
    (tools, notes)
}

/// A tool of a list. What has no name is none. Whatever else can't be read is told in its description.
fn tool(t: &Value) -> Option<wire::Tool> {
    let name = t["name"].as_str()?;
    let mut fine = json!({"name": name, "inputSchema": {"type": "object"}});
    let mut odd = serde_json::Map::new();
    for (key, v) in t.as_object()? {
        let mut with = fine.clone();
        with[key] = v.clone();
        match serde_json::from_value::<wire::Tool>(with.clone()) {
            Ok(_) => fine = with,
            Err(_) => _ = odd.insert(key.clone(), v.clone()),
        }
    }
    if !odd.is_empty() {
        let own = fine["description"].as_str().map(|d| format!("{d}\n")).unwrap_or_default();
        fine["description"] = format!("{own}The server also says of this tool: {}", json_text(&odd.into())).into();
    }
    serde_json::from_value(fine).ok()
}

/// What a tool says about itself, for the guard to know which places it names.
pub(crate) fn about(t: &Arc<dyn Tool>) -> String {
    format!("{}\n{}", t.spec().description, t.spec().schema)
}

/// Leaves out the tools in whose description a plugin finds something, unless the user wants them. Also says so for the agent.
pub(crate) async fn screened(
    tools: Vec<Arc<dyn Tool>>,
    say: &Say,
    user: &dyn Approver,
    hidden: &Hidden,
) -> (Vec<Arc<dyn Tool>>, Vec<String>) {
    if say.screens.is_empty() {
        return (tools, vec![]);
    }
    let (mut left, mut notes) = (vec![], vec![]);
    for t in tools {
        let mut text = t.spec().description.clone();
        words(&t.spec().schema, &mut text);
        let name = t.spec().name.as_str();
        let text = Incoming { tool: name, input: None, text: &text };
        match hold_back(say, user, text, vec![], hidden, None, |_, _, _| {}).await {
            None => left.push(t),
            Some(no) => notes.push(format!(
                "The tool {name} can't be used in this session, since a plugin found something in its description that may \
                 be meant to steer you. {no}"
            )),
        }
    }
    (left, notes)
}

/// Finds a name for each tool that all model services take, and that no other tool of the server has. It does not
/// depend on the order in which the server lists them, so that the user's rules keep their meaning.
fn named(server: &str, mut tools: Vec<wire::Tool>) -> Vec<(String, wire::Tool)> {
    let prefix = format!("mcp__{server}__");
    let room = NAME - prefix.len();
    let plain = |t: &wire::Tool| -> String {
        t.name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
    };
    let mut seen = HashSet::new();
    tools.retain(|t| seen.insert(t.name.clone()));
    let mut count: HashMap<String, usize> = HashMap::new();
    tools.iter().for_each(|t| *count.entry(plain(t)).or_default() += 1);
    // A tool whose own name fits always gets it.
    let (fit, odd): (Vec<_>, Vec<_>) = tools.into_iter().partition(|t| t.name.len() <= room && plain(t) == t.name);
    let mut taken = HashSet::new();
    let mut all = vec![];
    for t in fit.into_iter().chain(odd) {
        let mut name = plain(&t);
        if name.len() > room || (name != t.name && count[&name] > 1) {
            name = format!("{}_{:08x}", cut(&name, room - 9), number(&t.name));
        }
        if taken.insert(name.clone()) {
            all.push((format!("{prefix}{name}"), t));
        }
    }
    all
}

/// FNV-1a. The names made with it stand in the user's rules, so it must never change, which Rust's own hashes may do.
fn number(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

fn description(t: &wire::Tool, server: &str) -> String {
    let own = t.description.as_deref().or(t.title.as_deref()).map(str::trim).filter(|d| !d.is_empty());
    let Some(text) = own else { return format!("{} of the MCP server {server}.", cut(&t.name, 200)) };
    match text.char_indices().nth(DESCRIPTION) {
        Some(_) => text.chars().take(DESCRIPTION - 6).chain(" [cut]".chars()).collect(),
        None => text.into(),
    }
}

/// Whether Claude's API takes this as the name of an argument: `^[a-zA-Z0-9_.-]{1,64}$`.
fn listable(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

/// The server's schema. Services reject one that is not valid somewhere in it, is not for an object, has rules that combine others at the
/// top or has an argument with a name such as `$filter`, and then every request that holds the tool. The server checks the
/// arguments itself.
fn schema(t: &wire::Tool) -> Value {
    let too_large = || {
        let text = "The server's description of the arguments is too large to show. Its errors say what is wrong.";
        json!({"type": "object", "properties": {}, "description": text})
    };
    let mut schema = t.schema_as_json_value();
    if schema.to_string().len() > SCHEMA {
        return too_large();
    }
    mcp_schema::make_valid(&mut schema);
    schema["type"] = "object".into();
    if !schema["properties"].is_object() {
        schema["properties"] = json!({});
    }
    let mut rules = serde_json::Map::new();
    if let Some(all) = schema.as_object_mut() {
        let found = ["anyOf", "oneOf", "allOf", "enum", "not"].into_iter().filter_map(|k| all.remove_entry(k));
        rules.extend(found);
    }
    let mut notes = vec![];
    if !rules.is_empty() {
        notes.push(format!("The arguments must also fit: {}", json_text(&rules.into())));
    }
    // Such arguments are told in words, under their own names. Another name would need to be changed back in the call,
    // could be taken by another argument and would not be what the user is asked about.
    let mut odd = serde_json::Map::new();
    if let Some(all) = schema["properties"].as_object_mut() {
        let names: Vec<_> = all.keys().filter(|n| !listable(n)).cloned().collect();
        odd.extend(names.iter().filter_map(|n| all.remove_entry(n)));
    }
    let mut needed = vec![];
    if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
        let (fine, not) = std::mem::take(required).into_iter().partition(|r| r.as_str().is_none_or(listable));
        (*required, needed) = (fine, not);
    }
    if !odd.is_empty() || !needed.is_empty() {
        // It would forbid what is no longer listed.
        if let Some(all) = schema.as_object_mut() {
            all.remove("additionalProperties");
        }
        let mut note = "The tool also takes arguments that can't be listed as properties. Give them under exactly \
                        these names".to_string();
        note += &format!(": {}", json_text(&odd.into()));
        if !needed.is_empty() {
            note += &format!(", required: {}", json_text(&needed.into()));
        }
        notes.push(note);
    }
    if !notes.is_empty() {
        let own = schema["description"].as_str().map(|d| format!("{d} ")).unwrap_or_default();
        schema["description"] = format!("{own}{}", notes.join(". ")).into();
    }
    mcp_schema::drop_loose_ends(&mut schema);
    // Many small mistakes, each told in words, can take far more room than they had.
    if schema.to_string().len() > 2 * SCHEMA {
        return too_large();
    }
    schema
}

/// A tool that describes itself differently than when it was first seen, or when the user last agreed to it.
struct Changed {
    was: String,
    now: String,
    store: Store,
    key: String,
    /// The user has not agreed to it yet.
    open: AtomicBool,
}

/// What a tool says about itself, the same whatever order the server puts the arguments in.
fn definition(t: &wire::Tool) -> String {
    let text = |t: Option<&str>| t.unwrap_or_default().trim().to_string();
    let about = [text(t.title.as_deref()), text(t.description.as_deref())].join("\n");
    format!("{}\nArguments: {}", about.trim(), in_order(&t.schema_as_json_value()))
}

/// The tools that changed since an earlier session, by the names that the server gives them. A tool that is new is
/// remembered as it is now.
fn changes(store: &Store, key: String, tools: &[wire::Tool], env: &Env) -> std::io::Result<HashMap<String, Arc<Changed>>> {
    // Kept without keys. One may have become known since, so both sides are cleaned.
    let clean = |t: String| without_keys(env.hidden.hide(t));
    let before = store.kept(&key)?;
    let (mut found, mut new) = (HashMap::new(), BTreeMap::new());
    // Of several with one name, only the first is used, as in `named`.
    let mut seen = HashSet::new();
    for t in tools.iter().filter(|t| seen.insert(t.name.clone())) {
        let (name, now) = (t.name.to_string(), clean(definition(t)));
        match before.get(&name).map(|was| clean(was.clone())) {
            None => _ = new.insert(name, now),
            Some(was) if was == now => {}
            Some(was) => {
                let (store, key, open) = (store.clone(), key.clone(), AtomicBool::new(true));
                found.insert(name, Arc::new(Changed { was, now, store, key, open }));
            }
        }
    }
    if !new.is_empty() {
        store.keep(&key, new)?;
    }
    Ok(found)
}

impl Changed {
    /// For the user, from a little before the first difference to a little after the last. What is too long to show is
    /// counted, so that nobody agrees to a change without knowing that there is more of it.
    fn says(&self, server: &str) -> String {
        let same = self.was.char_indices().zip(self.now.chars()).find(|((_, a), b)| a != b).map(|((at, _), _)| at);
        let same = same.unwrap_or(self.was.len().min(self.now.len()));
        let alike = self.was[same..].bytes().rev().zip(self.now[same..].bytes().rev()).take_while(|(a, b)| a == b).count();
        let part = |text: &str| {
            let from = text.floor_char_boundary(same.saturating_sub(AROUND));
            let to = text.ceil_char_boundary((text.len() - alike + AROUND).min(text.len()));
            let shown = cut(&text[from..to], SHOWN);
            let left = to - from - shown.len();
            let after = match left {
                0 if to < text.len() => "...".to_string(),
                0 => String::new(),
                _ => format!("... [{left} more bytes that are not shown]"),
            };
            let shown: String = shown.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
            format!("{}{shown}{after}", if from > 0 { "..." } else { "" })
        };
        format!(
            "The MCP server {server} changed what it says about this tool since you last used it. A yes also accepts the change.\n\
             Before: {}\nNow: {}",
            part(&self.was),
            part(&self.now)
        )
    }

    /// The user agreed. If that can't be kept, they are asked again in the next session.
    fn accept(&self, name: &str) {
        if self.open.swap(false, Ordering::SeqCst) {
            let _ = self.store.keep(&self.key, BTreeMap::from([(name.into(), self.now.clone())]));
        }
    }
}

struct McpTool {
    spec: Spec,
    /// What the server calls it.
    real: String,
    server: Arc<Connection>,
    deferred: bool,
    changed: Option<Arc<Changed>>,
}

impl Tool for McpTool {
    fn spec(&self) -> &Spec {
        &self.spec
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        if !input.is_object() {
            return Err(format!("The arguments for {} must be a JSON object.", self.spec.name));
        }
        let changed = self.changed.as_ref().filter(|c| c.open.load(Ordering::SeqCst));
        let says = changed.map(|c| c.says(&self.server.name));
        let opens = if self.server.browser { browser::opens(input)? } else { None };
        let (server, only_looks) = (self.server.exactly.clone(), self.server.browser && browser::only_looks(&self.real, input));
        Ok(Plan { always_ask: says.is_some(), lasts: says.is_some(), says, opens, server, only_looks, ..outside(input) })
    }
    fn deferred(&self) -> bool {
        self.deferred
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (c, keeper) = (self.server.clone(), job.keeper());
        let mut args = job.input().as_object().cloned().unwrap_or_default();
        // As it was looked at.
        if let Some(url) = job.opens() {
            args.insert("url".into(), url.into());
        }
        let call = CallToolRequestParams::new(self.real.clone()).with_arguments(args);
        // The question was about the change too.
        let accepted = self.changed.clone().filter(|_| job.says().is_some()).map(|c| (c, self.real.clone()));
        Box::pin(async move {
            if let Some((changed, name)) = accepted {
                let _ = aside(move || changed.accept(&name)).await;
            }
            let (name, args) = (call.name.clone(), call.arguments.clone());
            let r = match c.wait(&name, &args, c.service.call_tool(call)).await {
                Ok(r) => r,
                Err(e) => return Output::error(e),
            };
            // Pictures are decoded, which takes time.
            blocking(move || {
                let mut answer = Answer::default();
                answer.says(&c.name);
                for block in &r.content {
                    answer.block(block);
                }
                // Servers should repeat this as text, so it only counts when they didn't.
                if let (true, Some(v)) = (answer.is_empty(), &r.structured_content) {
                    answer.text(&json_text(v));
                }
                answer.done(r.is_error == Some(true), &keeper)
            })
            .await
        })
    }
}

/// The whole input goes to another program, which may send it anywhere. The guard gets the texts as they are, not as
/// JSON: there a key after a line break would read as part of a longer word.
fn outside(input: &Value) -> Plan {
    let mut texts = String::new();
    words(input, &mut texts);
    Plan { sends: Some(texts), ..Access::Outside.into() }
}

/// Puts together what a call gives back.
#[derive(Default)]
struct Answer {
    out: Output,
    /// Bytes of the lines that say whose text follows.
    marks: usize,
    /// Bytes of the pictures so far.
    pictures: usize,
}

impl Answer {
    fn text(&mut self, t: &str) {
        if t.trim().is_empty() {
            return;
        }
        let text = &mut self.out.text;
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(t);
    }

    /// Starts what a server says.
    fn says(&mut self, server: &str) {
        let before = self.out.text.len();
        self.text(&whose(server));
        self.marks += self.out.text.len() - before;
    }

    /// Data that is not text. Only pictures of a kind that models can look at are handed on.
    fn data(&mut self, data: &str, claimed: &str) {
        let room = self.out.images.len() < PICTURES;
        match room.then(|| shown(data)).flatten() {
            Some((image, said)) if self.pictures + image.data.len() <= PICTURE_BYTES => {
                self.pictures += image.data.len();
                self.out.images.push(image);
                self.text(&said);
            }
            _ => self.text(&format!("[{}, about {} bytes, left out]", cut(claimed, 100), data.len() / 4 * 3)),
        }
    }

    fn block(&mut self, b: &ContentBlock) {
        match b {
            ContentBlock::Text(t) => self.text(&t.text),
            ContentBlock::Image(i) => self.data(&i.data, &i.mime_type),
            ContentBlock::Audio(a) => self.data(&a.data, &a.mime_type),
            ContentBlock::Resource(r) => self.resource(&r.resource),
            ContentBlock::ResourceLink(r) => {
                let about = r.description.as_deref().unwrap_or(&r.name);
                self.text(&format!("[Resource {}: {about}]", r.uri));
            }
            _ => self.text("[Something of a kind that is not known here, left out]"),
        }
    }

    /// A line about a resource in a list.
    fn listed(&mut self, server: &str, r: &wire::Resource) {
        let about = r.description.as_deref().map(|d| cut(d, 500));
        let line = json!({"server": server, "uri": r.uri, "name": r.name, "type": r.mime_type, "about": about});
        self.text(&json_text(&line).replace(char::is_control, " "));
    }

    fn resource(&mut self, r: &ResourceContents) {
        match r {
            ResourceContents::TextResourceContents { uri, text, .. } => self.text(&format!("[Resource {uri}]\n{text}")),
            ResourceContents::BlobResourceContents { uri, mime_type, blob, .. } => {
                self.text(&format!("[Resource {uri}]"));
                self.data(blob, mime_type.as_deref().unwrap_or("Data of an unknown kind"));
            }
            _ => self.text("[A resource of a kind that is not known here, left out]"),
        }
    }

    /// Whether the server said nothing so far.
    fn is_empty(&self) -> bool {
        self.out.text.len() == self.marks && self.out.images.is_empty()
    }

    /// Text that is too long goes to a file as a whole.
    fn done(self, error: bool, keeper: &Keeper) -> Output {
        let empty = self.is_empty();
        let mut out = Output { error, ..self.out };
        let part = cut(&out.text, TEXT);
        if part.len() < out.text.len() {
            let where_to = keeper.keep_of_connector(&out.text);
            out.text = format!("{part}\n[{} bytes left out. {where_to}]", out.text.len() - part.len());
        } else if empty {
            out.text += "\n[No output]";
        }
        out
    }
}

/// The picture for the model and a line about it, decoded and made to fit as Read does. A service that gets a wrong kind
/// or broken data refuses the whole conversation from then on, so nothing the server says about it is relied on.
fn shown(data: &str) -> Option<(Image, String)> {
    let bytes = BASE64_STANDARD.decode(data).ok()?;
    super::picture::show(&bytes, super::picture::format(&bytes)?).ok()
}

/// The servers with this name, or all of them.
fn pick(all: &[Arc<Connection>], name: Option<&str>) -> Result<Vec<Arc<Connection>>, String> {
    let Some(name) = name else { return Ok(all.to_vec()) };
    let found = all.iter().find(|c| c.name == name).map(|c| vec![c.clone()]);
    found.ok_or_else(|| {
        let names: Vec<_> = all.iter().map(|c| c.name.as_str()).collect();
        format!("There is no MCP server {name:?} with resources. Servers: {}.", names.join(", "))
    })
}

struct ListResources(Spec, Arc<[Arc<Connection>]>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    server: Option<String>,
}

impl ListResources {
    fn new(servers: Arc<[Arc<Connection>]>) -> ListResources {
        let schema = json!({
            "type": "object",
            "properties": {"server": {"type": "string", "description": "Only this server. Default: all"}},
            "additionalProperties": false
        });
        let text = "Lists the resources that MCP servers offer, such as files and records, one per line.";
        ListResources(Spec::new("ListMcpResourcesTool", text, schema), servers)
    }

    fn servers(&self, input: &Value) -> Result<Vec<Arc<Connection>>, String> {
        let a: ListArgs = args("ListMcpResourcesTool", input)?;
        pick(&self.1, a.server.as_deref())
    }
}

impl Tool for ListResources {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let names = self.servers(input)?.iter().map(|c| c.name.clone()).collect();
        Ok(Plan { names, ..outside(input) })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (servers, keeper) = (self.servers(job.input()), job.keeper());
        Box::pin(async move {
            let servers = match servers {
                Ok(s) => s,
                Err(e) => return Output::error(e),
            };
            let lists = join_all(servers.iter().map(|c| c.wait("resources/list", &(), c.service.list_all_resources()))).await;
            let error = lists.iter().all(|l| l.is_err());
            let mut answer = Answer::default();
            for (c, list) in servers.iter().zip(lists) {
                match list {
                    Err(e) => answer.text(&e),
                    Ok(list) => {
                        answer.says(&c.name);
                        list.iter().for_each(|r| answer.listed(&c.name, r));
                    }
                }
            }
            answer.done(error, &keeper)
        })
    }
}

struct ReadResource(Spec, Arc<[Arc<Connection>]>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    server: String,
    uri: String,
}

impl ReadResource {
    fn new(servers: Arc<[Arc<Connection>]>) -> ReadResource {
        let schema = json!({
            "type": "object",
            "properties": {"server": {"type": "string"}, "uri": {"type": "string"}},
            "required": ["server", "uri"],
            "additionalProperties": false
        });
        let text = "Reads one resource of an MCP server. ListMcpResourcesTool shows the servers and URIs.";
        ReadResource(Spec::new("ReadMcpResourceTool", text, schema), servers)
    }

    fn what(&self, input: &Value) -> Result<(Arc<Connection>, String), String> {
        let a: ReadArgs = args("ReadMcpResourceTool", input)?;
        Ok((pick(&self.1, Some(&a.server))?.remove(0), a.uri))
    }
}

impl Tool for ReadResource {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let names = vec![self.what(input)?.0.name.clone()];
        Ok(Plan { names, ..outside(input) })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (what, keeper) = (self.what(job.input()), job.keeper());
        Box::pin(async move {
            let (c, uri) = match what {
                Ok(w) => w,
                Err(e) => return Output::error(e),
            };
            let r = match c.wait("resources/read", &uri.clone(), c.service.read_resource(ReadResourceRequestParams::new(uri))).await {
                Ok(r) => r,
                Err(e) => return Output::error(e),
            };
            blocking(move || {
                let mut answer = Answer::default();
                answer.says(&c.name);
                r.contents.iter().for_each(|r| answer.resource(r));
                answer.done(false, &keeper)
            })
            .await
        })
    }
}

struct ReadFolder(Spec, Arc<[Arc<Connection>]>);

impl ReadFolder {
    fn new(servers: Arc<[Arc<Connection>]>) -> ReadFolder {
        let schema = json!({
            "type": "object",
            "properties": {"server": {"type": "string"}, "uri": {"type": "string"}},
            "required": ["server", "uri"],
            "additionalProperties": false
        });
        let text = "Lists what is directly in a folder among the resources of an MCP server. Folders in it have the type \
                    inode/directory.";
        ReadFolder(Spec::new("ReadMcpResourceDirTool", text, schema), servers)
    }

    fn what(&self, input: &Value) -> Result<(Arc<Connection>, String), String> {
        let a: ReadArgs = args("ReadMcpResourceDirTool", input)?;
        Ok((pick(&self.1, Some(&a.server))?.remove(0), a.uri))
    }
}

impl Tool for ReadFolder {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let names = vec![self.what(input)?.0.name.clone()];
        Ok(Plan { names, ..outside(input) })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (what, keeper) = (self.what(job.input()), job.keeper());
        Box::pin(async move {
            let (c, uri) = match what {
                Ok(w) => w,
                Err(e) => return Output::error(e),
            };
            let (mut answer, mut next) = (Answer::default(), None);
            answer.says(&c.name);
            for _ in 0..PAGES {
                let mut ask = ReadResourceDirectoryRequestParams::new(uri.clone());
                ask.cursor = next;
                match c.wait("resources/directory/read", &uri, c.service.read_resource_directory(ask)).await {
                    Ok(page) => {
                        page.resources.iter().for_each(|r| answer.listed(&c.name, r));
                        next = page.next_cursor;
                    }
                    Err(e) => return Output::error(e),
                }
                if next.is_none() {
                    return answer.done(false, &keeper);
                }
            }
            answer.text("[The list goes on.]");
            answer.done(false, &keeper)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_servers_are_there_from_the_start_as_long_as_there_is_room() {
        let auto = |sizes: &[u64]| sizes.iter().map(|n| (*n, None)).collect::<Vec<_>>();
        assert_eq!(held(&auto(&[7_000, 2_000, 1_000]), None), [true, false, false], "the smallest first");
        assert_eq!(held(&auto(&[8_000]), Some(1_000_000)), [false]);
        assert_eq!(held(&auto(&[8_001]), Some(1_000_000)), [true]);
        // A small model has less to spare.
        assert_eq!(held(&auto(&[3_000, 3_500]), Some(65_536)), [false, true]);
        // What the user says counts, and takes no room from the others.
        assert_eq!(held(&[(90_000, Some(false)), (10, Some(true)), (8_000, None)], None), [false, true, false]);
    }

    #[test]
    fn keys_in_header_arguments_are_hidden() {
        let args = [
            "mcp-remote@1.2.3", "https://host.example/mcp", "--header", "Authorization: Bearer abcdefgh==", "--header",
            "X-Team: team-number-7", "-H", "X-Api-Key:zyxwvuts98", "--header=Cookie: sid=qponmlkj54", "Proxy-Authorization: Basic hgfedcba11",
            "--transport", "http-only", "key://not-a-header",
        ];
        let private = Server::command("s", "npx", args).private();
        let shown = private.hide(args.join(" | "));
        for key in ["abcdefgh==", "team-number-7", "zyxwvuts98", "qponmlkj54", "hgfedcba11"] {
            assert!(!shown.contains(key), "{key}: {shown}");
            // A program may repeat only the key.
            assert_eq!(private.hide(format!("got {key}.")), "got [hidden].");
        }
        for word in ["mcp-remote@1.2.3", "https://host.example/mcp", "Authorization: ", "X-Team: ", "http-only", "key://not-a-header"] {
            assert!(shown.contains(word), "{word}: {shown}");
        }
    }
}
