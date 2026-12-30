//! Questions about code, answered by language servers that the user set up.
//!
//! A server is another program with the user's rights: it reads the whole project by itself, and some run the project's
//! build. So it only ever comes from the user's settings. What it says about files that the user's rules hide from
//! searches is left out.
//!
//! A server is told about changes to the files that it has open, and not about other new, changed or deleted ones: the
//! harness does not say that it can do that, so a server has to watch the folder itself.

use super::files::load;
use super::shell::kill;
use super::*;
use crate::env::Env;
use crate::guard::stamp;
use crate::settings::{display, native, Settings};
use process_wrap::tokio::*;
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::MutexGuard;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use futures::future::Shared;
use futures::FutureExt;
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout};
use url::Url;

/// Places in one answer.
const MOST: usize = 100;
/// Bytes shown of a source line, and of a name.
const LINE: usize = 200;
const HOVER: usize = 10_000;
/// Bytes of the lines before a message, and of the message.
const HEAD: u64 = 8 * 1024;
const BODY: u64 = 32 * 1024 * 1024;
/// Bytes kept from the end of what a server writes to its error output.
const ERRORS: usize = 1000;
/// Files that a server is told about at the same time.
const OPEN: usize = 32;
/// Messages that wait for a server to read them. More than one call sends at once.
const QUEUE: usize = 2 * OPEN;
/// A server without work in progress knows its project this long after it started or finished some work.
const QUIET: Duration = Duration::from_secs(2);
/// Work in progress for longer than this is not taken for getting started.
const LONGEST_START: Duration = Duration::from_secs(600);
/// A server may take as long as this many calls to start.
const CALLS_TO_START: u32 = 10;

/// Error codes for work that a change or the server itself broke off.
const TRY_AGAIN: std::ops::RangeInclusive<i64> = -32802..=-32800;

/// A language server from the user's own settings, never from the project.
#[derive(Clone, Debug)]
pub struct Server {
    /// The name of a program, or its full path. On Windows, a script needs its ending, such as `.cmd`.
    pub command: String,
    pub args: Vec<String>,
    /// The language of each file ending, such as `rs` to `rust`.
    pub extensions: BTreeMap<String, String>,
    /// How long one call may take. A server that takes longer to start goes on with it, and later calls wait for it.
    pub timeout_ms: u64,
}

impl Default for Server {
    fn default() -> Server {
        Server { command: String::new(), args: vec![], extensions: BTreeMap::new(), timeout_ms: 60_000 }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs work that blocks on a thread made for that.
async fn aside<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|_| "The tool stopped unexpectedly.".to_string())
}

fn message(mut m: Value) -> Vec<u8> {
    m["jsonrpc"] = "2.0".into();
    let body = m.to_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}

/// The next message, or `None` when there are no more.
async fn frame(from: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Vec<u8>>, String> {
    let mut head = (&mut *from).take(HEAD);
    let mut length = None;
    loop {
        let mut line = Vec::new();
        head.read_until(b'\n', &mut line).await.map_err(|e| format!("Its output broke off: {e}."))?;
        if line.is_empty() && head.limit() > 0 {
            return Ok(None);
        }
        let line = String::from_utf8_lossy(&line);
        match line.split_once(':') {
            Some((key, n)) if key.eq_ignore_ascii_case("content-length") => length = n.trim().parse::<u64>().ok(),
            Some(_) => {}
            None if line.trim().is_empty() && line.ends_with('\n') => break,
            None => return Err(format!("It wrote something that is no message: {:?}.", cut(&line, LINE))),
        }
    }
    let length = length.filter(|n| *n <= BODY).ok_or("It sent a message without a length, or a too long one.")?;
    let mut body = Vec::new();
    from.take(length).read_to_end(&mut body).await.map_err(|e| format!("Its output broke off: {e}."))?;
    Ok((body.len() as u64 == length).then_some(body))
}

/// Why a request got no result.
enum Fault {
    Said { code: i64, text: String },
    /// The server is gone.
    Over,
}

struct State {
    waiting: HashMap<u64, oneshot::Sender<Result<Value, Fault>>>,
    /// Work that the server said it began.
    progress: HashSet<String>,
    /// When it last started or finished some work.
    settled: Instant,
    heard: Instant,
    /// Why no more answers will come. Empty when the server ended by itself.
    over: Option<String>,
}

impl State {
    /// Takes a message in, and gives back the answer if the server wants one.
    fn take(&mut self, m: Value) -> Option<Value> {
        self.heard = Instant::now();
        let id = m.get("id").filter(|id| !id.is_null());
        match (m["method"].as_str(), id) {
            (Some(method), Some(id)) => Some(match method {
                "workspace/configuration" => {
                    let items = m["params"]["items"].as_array().map_or(0, Vec::len);
                    json!({"id": id, "result": vec![Value::Null; items]})
                }
                "client/registerCapability" | "client/unregisterCapability" | "window/workDoneProgress/create" => {
                    json!({"id": id, "result": null})
                }
                _ => json!({"id": id, "error": {"code": -32601, "message": format!("{method} is not supported")}}),
            }),
            (Some("$/progress"), None) => {
                let token = m["params"]["token"].to_string();
                match m["params"]["value"]["kind"].as_str() {
                    Some("begin") if self.progress.len() < 1000 => {
                        self.progress.insert(token);
                    }
                    Some("end") if self.progress.remove(&token) => self.settled = self.heard,
                    _ => {}
                }
                None
            }
            (Some(_), None) => None,
            (None, id) => {
                let answer = match m.get("error") {
                    Some(e) => Err(Fault::Said {
                        code: e["code"].as_i64().unwrap_or(0),
                        text: cut(e["message"].as_str().unwrap_or("no reason given"), 500).into(),
                    }),
                    None => Ok(m["result"].clone()),
                };
                if let Some(to) = id.and_then(Value::as_u64).and_then(|id| self.waiting.remove(&id)) {
                    let _ = to.send(answer);
                }
                None
            }
        }
    }
}

/// Reads all that the server sends, until it ends or breaks the protocol.
async fn listen(from: impl AsyncRead + Unpin, state: Arc<Mutex<State>>, to: mpsc::Sender<Vec<u8>>) {
    let mut from = BufReader::new(from);
    let why = loop {
        let body = match frame(&mut from).await {
            Ok(Some(b)) => b,
            Ok(None) => break String::new(),
            Err(why) => break why,
        };
        let Ok(Ok(m)) = aside(move || serde_json::from_slice::<Value>(&body)).await else {
            break "It sent broken JSON.".into();
        };
        let answer = lock(&state).take(m);
        if answer.is_some_and(|a| to.try_send(message(a)).is_err()) {
            break "It asked for more and more without reading the answers.".into();
        }
    };
    let mut s = lock(&state);
    s.over.get_or_insert(why);
    s.waiting.clear();
}

/// The end of what a server wrote to its error output, and whether that is all.
#[derive(Default)]
struct Errors(Vec<u8>, bool);

async fn keep_errors(mut from: impl AsyncRead + Unpin, errors: Arc<Mutex<Errors>>) {
    let mut buf = vec![0; 4096];
    while let Ok(n @ 1..) = from.read(&mut buf).await {
        let mut e = lock(&errors);
        e.0.extend(&buf[..n]);
        let over = e.0.len().saturating_sub(ERRORS);
        e.0.drain(..over);
    }
    lock(&errors).1 = true;
}

/// A file that the server was told about.
#[derive(Clone)]
struct Doc {
    path: PathBuf,
    uri: String,
    version: u32,
    stamp: u64,
}

/// A running server.
struct Client {
    name: String,
    child: Mutex<Box<dyn ChildWrapper>>,
    to: mpsc::Sender<Vec<u8>>,
    state: Arc<Mutex<State>>,
    errors: Arc<Mutex<Errors>>,
    tasks: Vec<AbortHandle>,
    next: AtomicU64,
    /// What it said it can do.
    can: Value,
    /// The file used last comes last.
    open: tokio::sync::Mutex<Vec<Doc>>,
    born: Instant,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.end();
        self.tasks.iter().for_each(AbortHandle::abort);
    }
}

/// Takes a request back if nobody waits for it any more.
struct Pending<'a>(u64, &'a Client);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if lock(&self.1.state).waiting.remove(&self.0).is_some() {
            let _ = self.1.to.try_send(message(json!({"method": "$/cancelRequest", "params": {"id": self.0}})));
        }
    }
}

fn uri(path: &Path) -> Result<String, String> {
    let url = Url::from_file_path(native(path)).map_err(|_| format!("{} is no full path.", display(path)))?;
    Ok(url.into())
}

/// The files a server knows from now on, and the messages that tell it.
type News = (Vec<Doc>, Vec<Vec<u8>>);

/// Brings a server up to date about files that changed on disk, and about the one that a call needs, if it names one: its path, its
/// language and its text.
fn catch_up(mut docs: Vec<Doc>, file: Option<(PathBuf, String, String)>) -> Result<News, String> {
    let mut news = vec![];
    let tell = |what: &str, params: Value| message(json!({"method": format!("textDocument/{what}"), "params": params}));
    let close = |d: &Doc| tell("didClose", json!({"textDocument": {"uri": d.uri}}));
    docs.retain_mut(|d| {
        let given = file.as_ref().filter(|(path, ..)| d.path == *path);
        let now = given.map_or_else(|| load(&d.path), |(_, _, text)| Ok(text.clone()));
        let Ok(now) = now else {
            news.push(close(d));
            return false;
        };
        let s = stamp(now.as_bytes());
        if s != d.stamp {
            (d.version, d.stamp) = (d.version + 1, s);
            let doc = json!({"uri": d.uri, "version": d.version});
            news.push(tell("didChange", json!({"textDocument": doc, "contentChanges": [{"text": now}]})));
        }
        true
    });
    let Some((path, language, text)) = file else { return Ok((docs, news)) };
    if docs.iter().all(|d| d.path != path) {
        let doc = Doc { uri: uri(&path)?, version: 1, stamp: stamp(text.as_bytes()), path: path.clone() };
        let item = json!({"uri": doc.uri, "languageId": language, "version": 1, "text": text});
        news.push(tell("didOpen", json!({ "textDocument": item })));
        docs.push(doc);
        if docs.len() > OPEN {
            news.push(close(&docs.remove(0)));
        }
    }
    docs.sort_by_key(|d| d.path == path);
    Ok((docs, news))
}

fn is_empty(v: &Value) -> bool {
    match v {
        Value::Array(a) => a.is_empty(),
        v => v.is_null(),
    }
}

impl Client {
    async fn start(server: &Server, folder: &Path, env: &Env) -> Result<Client, String> {
        let name = &server.command;
        let program = Path::new(name);
        if !program.is_absolute() && program.components().count() > 1 {
            return Err(format!("The language server {name} must be a full path or just a name. The user can fix it."));
        }
        let mut wrap = CommandWrap::with_new(program, |c| {
            env.strip(c, &[crate::effects::program_name(name)]);
            c.args(&server.args).current_dir(native(folder));
            c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            // Keeps scripts from running a program of the project instead of the one they mean.
            #[cfg(windows)]
            c.env("NoDefaultCurrentDirectoryInExePath", "1");
        });
        wrap.wrap(KillOnDrop);
        #[cfg(windows)]
        wrap.wrap(CreationFlags(0x0800_0000)).wrap(JobObject); // no console window
        #[cfg(unix)]
        wrap.wrap(ProcessGroup::leader());
        let mut child = wrap.spawn().map_err(|e| {
            format!("The language server {name} could not start: {e}. The user has to install it. Use Grep instead.")
        })?;
        let pipes = (child.stdin().take(), child.stdout().take(), child.stderr().take());
        let (Some(mut stdin), Some(stdout), Some(stderr)) = pipes else { return Err("The server has no pipe.".into()) };
        let now = Instant::now();
        let state = State { waiting: HashMap::new(), progress: HashSet::new(), settled: now, heard: now, over: None };
        let (state, errors) = (Arc::new(Mutex::new(state)), Arc::<Mutex<Errors>>::default());
        let (to, mut queue) = mpsc::channel::<Vec<u8>>(QUEUE);
        // Only this task writes, so that a dropped call can't leave half a message.
        let write = tokio::spawn(async move {
            while let Some(m) = queue.recv().await {
                if stdin.write_all(&m).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let tasks = vec![
            write.abort_handle(),
            tokio::spawn(listen(stdout, state.clone(), to.clone())).abort_handle(),
            tokio::spawn(keep_errors(stderr, errors.clone())).abort_handle(),
        ];
        let mut client = Client {
            name: name.clone(),
            child: Mutex::new(child),
            to,
            state,
            errors,
            tasks,
            next: AtomicU64::new(1),
            can: Value::Null,
            open: Default::default(),
            born: now,
        };
        client.greet(&uri(folder)?).await?;
        Ok(client)
    }

    async fn greet(&mut self, folder: &str) -> Result<(), String> {
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": {"name": "misan"},
            "rootUri": folder,
            "workspaceFolders": [{"uri": folder, "name": folder.rsplit('/').next()}],
            "capabilities": {
                "general": {"positionEncodings": ["utf-16"]},
                "window": {"workDoneProgress": true},
                "workspace": {"configuration": true, "symbol": {}},
                "textDocument": {
                    "synchronization": {},
                    "definition": {"linkSupport": true},
                    "implementation": {"linkSupport": true},
                    "references": {},
                    "hover": {"contentFormat": ["plaintext", "markdown"]},
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                    "callHierarchy": {}
                }
            }
        });
        match self.request("initialize", &params).await {
            Ok(mut v) => self.can = v["capabilities"].take(),
            Err(f) => return Err(self.explain(f).await),
        }
        let _ = self.to.send(message(json!({"method": "initialized", "params": {}}))).await;
        self.born = Instant::now();
        lock(&self.state).settled = self.born;
        Ok(())
    }

    fn is_able(&self, what: &str) -> bool {
        !matches!(self.can[what], Value::Null | Value::Bool(false))
    }

    async fn request(&self, method: &str, params: &Value) -> Result<Value, Fault> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (answer, wait) = oneshot::channel();
        {
            let mut s = lock(&self.state);
            if s.over.is_some() {
                return Err(Fault::Over);
            }
            s.waiting.insert(id, answer);
        }
        let _pending = Pending(id, self);
        let m = message(json!({"id": id, "method": method, "params": params}));
        self.to.send(m).await.map_err(|_| Fault::Over)?;
        wait.await.unwrap_or(Err(Fault::Over))
    }

    /// Asks until the answer counts. A server that just started often finds nothing, or fails, because it does not know
    /// the project yet. Any server may ask to try again when a file changed meanwhile.
    async fn ask(&self, method: &str, params: &Value, until: Instant) -> Result<Value, Fault> {
        let mut pause = Duration::from_millis(100);
        for tries in 1.. {
            let starting = self.is_starting() && Instant::now() < until;
            let answer = self.request(method, params).await;
            let again = match &answer {
                Ok(v) => starting && is_empty(v),
                Err(Fault::Said { code: -32602..=-32600, .. }) => false,
                Err(Fault::Said { code, .. }) if TRY_AGAIN.contains(code) => starting || tries < 5,
                Err(Fault::Said { .. }) => starting,
                Err(Fault::Over) => false,
            };
            if !again {
                return answer;
            }
            sleep(pause).await;
            pause = (pause * 2).min(Duration::from_secs(1));
        }
        Err(Fault::Over)
    }

    fn is_busy(&self) -> bool {
        self.born.elapsed() < LONGEST_START && !lock(&self.state).progress.is_empty()
    }

    fn is_starting(&self) -> bool {
        self.is_busy() || (self.born.elapsed() < LONGEST_START && lock(&self.state).settled.elapsed() < QUIET)
    }

    fn is_over(&self) -> bool {
        lock(&self.state).over.is_some()
    }

    /// Tells the server about a file that a call needs, and about changes to those it knows.
    async fn show(&self, file: Option<(PathBuf, String, String)>) -> Result<(), String> {
        let mut open = self.open.lock().await;
        let docs = open.clone();
        let (docs, news) = aside(move || catch_up(docs, file)).await??;
        // From here on all or nothing happens, also when the call is dropped.
        if let Ok(room) = self.to.reserve_many(news.len()).await {
            room.zip(news).for_each(|(slot, m)| slot.send(m));
            *open = docs;
        }
        Ok(())
    }

    /// Stops the server and what it started. Nothing happens if it ended before.
    fn end(&self) {
        lock(&self.state).over.get_or_insert_with(|| "It was stopped.".into());
        kill(lock(&self.child).as_mut());
    }

    async fn explain(&self, fault: Fault) -> String {
        let name = &self.name;
        let text = match fault {
            Fault::Said { text, .. } => return format!("The language server {name} answered with an error: {text}"),
            Fault::Over => lock(&self.state).over.clone().unwrap_or_default(),
        };
        let mut code = None;
        if text.is_empty() {
            // The exit code and the last errors come a moment after the end of the output.
            for _ in 0..20 {
                code = lock(&self.child).inner_mut().try_wait().ok().flatten();
                if code.is_some() && lock(&self.errors).1 {
                    break;
                }
                sleep(Duration::from_millis(50)).await;
            }
        }
        self.end();
        let code = code.and_then(|c| c.code()).map(|c| format!(" with exit code {c}")).unwrap_or_default();
        let errors = String::from_utf8_lossy(&lock(&self.errors).0).trim().to_string();
        let errors = if errors.is_empty() { errors } else { format!(" Its last errors:\n{errors}\n") };
        format!("The language server {name} stopped{code}. {text}{errors} The next call starts it again.")
    }
}

/// A server for one folder. Empty until it runs, and locked while it starts.
/// A server that starts in a task of its own, so that it outlives a call that can't wait for it.
struct Start {
    client: Shared<BoxFuture<'static, Result<Arc<Client>, String>>>,
    task: AbortHandle,
}

impl Start {
    fn new(server: Server, folder: PathBuf, env: Env) -> Start {
        let task = tokio::spawn(async move {
            let limit = Duration::from_millis(server.timeout_ms).saturating_mul(CALLS_TO_START);
            let late = |_| Err(format!("The language server {} did not start within {limit:?}. Use Grep.", server.command));
            timeout(limit, Client::start(&server, &folder, &env)).await.unwrap_or_else(late).map(Arc::new)
        });
        let handle = task.abort_handle();
        let client = task.map(|r| r.unwrap_or_else(|_| Err("The language server was stopped while it started.".into())));
        Start { client: client.boxed().shared(), task: handle }
    }

    /// The server if it has started.
    fn ready(&self) -> Option<Arc<Client>> {
        self.client.peek().and_then(|r| r.as_ref().ok()).cloned()
    }

    fn is_starting(&self) -> bool {
        !self.task.is_finished()
    }
}

impl Drop for Start {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The language servers of a session. They run from their first use until the session ends.
pub struct Servers {
    list: Vec<Server>,
    env: Env,
    running: Mutex<HashMap<(usize, PathBuf), Start>>,
}

impl Servers {
    pub fn new(list: Vec<Server>) -> Arc<Servers> {
        Servers::with(list, Env::default())
    }

    /// The same with the user's choice of the keys that servers get from the environment.
    pub(crate) fn with(list: Vec<Server>, env: Env) -> Arc<Servers> {
        Arc::new(Servers { list, env, running: Mutex::default() })
    }

    fn endings(&self) -> String {
        let all = self.list.iter().flat_map(|s| s.extensions.keys());
        all.map(|e| format!(".{}", e.trim_start_matches('.'))).collect::<Vec<_>>().join(", ")
    }

    /// The server for a call, and the language of its file.
    fn pick(&self, a: &Args) -> Result<(usize, String), String> {
        let Some(file) = &a.file_path else {
            return match (a.operation, self.list.len()) {
                (Operation::WorkspaceSymbol, 1) => Ok((0, String::new())),
                (Operation::WorkspaceSymbol, _) => {
                    Err("There are several language servers. Set filePath to any file in the language you mean.".into())
                }
                _ => Err("filePath is missing.".into()),
            };
        };
        let ending = Path::new(file).extension().and_then(|e| e.to_str()).unwrap_or("");
        let fits = |e: &str| !ending.is_empty() && e.trim_start_matches('.').eq_ignore_ascii_case(ending);
        let find = |s: &Server| s.extensions.iter().find(|(e, _)| fits(e)).map(|(_, l)| l.clone());
        let hit = self.list.iter().enumerate().find_map(|(n, s)| Some((n, find(s)?)));
        hit.ok_or_else(|| format!("No language server is set up for {file}, only for {}. Use Grep.", self.endings()))
    }

    async fn client(&self, n: usize, folder: &Path) -> Result<Arc<Client>, String> {
        let client = {
            let mut running = lock(&self.running);
            let new = || Start::new(self.list[n].clone(), folder.into(), self.env.clone());
            let start = running.entry((n, folder.into())).or_insert_with(new);
            // One that failed or ended is started again. Until someone has waited for it, how it went is not known.
            let failed = matches!(start.client.peek(), Some(Err(_)));
            if failed || start.ready().is_some_and(|c| c.is_over()) {
                *start = new();
            }
            start.client.clone()
        };
        client.await
    }

    /// What to tell the model when time ran out. Stops a server that shows no sign of life.
    fn too_slow(&self, n: usize, folder: &Path) -> String {
        let (name, ms) = (&self.list[n].command, self.list[n].timeout_ms);
        let (starting, client) = match lock(&self.running).get(&(n, folder.into())) {
            Some(s) => (s.is_starting(), s.ready()),
            None => (false, None),
        };
        let busy = client.as_ref().is_some_and(|c| c.is_busy());
        if let Some(c) = client.filter(|_| !busy) {
            if lock(&c.state).heard.elapsed() >= Duration::from_millis(ms / 2) {
                c.end();
            }
        }
        let hint = match (starting, busy) {
            (true, _) => "It is still starting: try again later",
            (_, true) => "It is still indexing: try again later",
            _ => "Try again",
        };
        format!("The language server {name} gave no answer within {ms} ms. {hint}, or use Grep.")
    }

    /// Ends the servers for a folder and waits until they let go of it. For threads that may block.
    pub fn leave(&self, folder: &Path) {
        let mut gone = vec![];
        lock(&self.running).retain(|(_, f), start| {
            let stays = !f.starts_with(folder);
            if !stays {
                start.task.abort();
                gone.push((start.task.clone(), start.client.clone()));
            }
            stays
        });
        for (task, client) in gone {
            // A server that was still starting ends with its task.
            for _ in 0..40 {
                if task.is_finished() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let Some(Ok(c)) = client.now_or_never() else { continue };
            c.end();
            for _ in 0..40 {
                if !matches!(lock(&c.child).try_wait(), Ok(None)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Operation {
    GoToDefinition,
    FindReferences,
    Hover,
    DocumentSymbol,
    WorkspaceSymbol,
    GoToImplementation,
    PrepareCallHierarchy,
    IncomingCalls,
    OutgoingCalls,
}
use Operation::*;

impl Operation {
    /// The request, and how a server says that it can answer it.
    fn method(self) -> (&'static str, &'static str) {
        match self {
            GoToDefinition => ("textDocument/definition", "definitionProvider"),
            FindReferences => ("textDocument/references", "referencesProvider"),
            Hover => ("textDocument/hover", "hoverProvider"),
            DocumentSymbol => ("textDocument/documentSymbol", "documentSymbolProvider"),
            WorkspaceSymbol => ("workspace/symbol", "workspaceSymbolProvider"),
            GoToImplementation => ("textDocument/implementation", "implementationProvider"),
            PrepareCallHierarchy | IncomingCalls | OutgoingCalls => {
                ("textDocument/prepareCallHierarchy", "callHierarchyProvider")
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    operation: Operation,
    #[serde(rename = "filePath")]
    file_path: Option<String>,
    line: Option<u64>,
    character: Option<u64>,
    query: Option<String>,
}

/// The names in a line, each with the number of its first character.
fn names(line: &str) -> Vec<(usize, &str)> {
    let mut all = vec![];
    let (mut at, mut rest) = (1, line);
    while let Some(c) = rest.chars().next() {
        let is_name = |c: char| c.is_alphanumeric() || c == '_';
        let end = rest.find(|x| is_name(x) != is_name(c)).unwrap_or(rest.len());
        let (part, more) = rest.split_at(end);
        if is_name(c) {
            all.push((at, part));
        }
        at += part.chars().count();
        rest = more;
    }
    all
}

/// The place that a call names, in lines and characters from 1.
struct Place {
    line: usize,
    character: usize,
    text: String,
}

impl Place {
    fn new(text: &str, line: u64, character: u64) -> Result<Place, String> {
        let (line, character) = (line as usize, character as usize);
        let Some(found) = text.lines().nth(line.saturating_sub(1)) else {
            return Err(format!("There is no line {line}: the file has {} lines.", text.lines().count()));
        };
        let count = found.chars().count();
        // An editor also has a place after the last character.
        if character > count + 1 {
            return Err(format!("There is no character {character}: line {line} has {count} characters."));
        }
        Ok(Place { line, character, text: found.into() })
    }

    /// The same as language servers count: from 0, and in UTF-16 units.
    fn position(&self) -> Value {
        let units: usize = self.text.chars().take(self.character - 1).map(char::len_utf16).sum();
        json!({"line": self.line - 1, "character": units})
    }

    /// Helps a model that counted wrong.
    fn hint(&self) -> String {
        let (all, at) = (names(&self.text), self.character);
        let on = match all.iter().find(|(start, n)| (*start..=start + n.chars().count()).contains(&at)) {
            Some((_, name)) => format!("on {:?}", cut(name, LINE)),
            None => "not on a name".into(),
        };
        let list: Vec<_> = all.iter().take(20).map(|(start, n)| format!("{} {start}", cut(n, 50))).collect();
        let (more, list) = (if all.len() > 20 { ", and more" } else { "" }, list.join(", "));
        format!("Line {}, character {at} is {on}. Names in this line, with their character: {list}{more}.", self.line)
    }
}

/// A place in a server's answer, still in the server's counting.
struct Hit {
    uri: String,
    line: usize,
    unit: usize,
    label: String,
}

fn hit(uri: &Value, range: &Value, label: String) -> Option<Hit> {
    let number = |k: &str| range["start"][k].as_u64().map(|n| n as usize);
    Some(Hit { uri: uri.as_str()?.into(), line: number("line")?, unit: number("character")?, label })
}

fn location(v: &Value, label: String) -> Option<Hit> {
    match v.get("targetUri") {
        Some(uri) => hit(uri, &v["targetSelectionRange"], label),
        None => hit(&v["uri"], &v["range"], label),
    }
}

fn list(v: Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a,
        Value::Null => vec![],
        v => vec![v],
    }
}

/// Such as `Method total in Shop`.
fn label(v: &Value, inside: Option<&str>) -> String {
    const KINDS: [&str; 26] = [
        "File", "Module", "Namespace", "Package", "Class", "Method", "Property", "Field", "Constructor", "Enum",
        "Interface", "Function", "Variable", "Constant", "String", "Number", "Boolean", "Array", "Object", "Key",
        "Null", "EnumMember", "Struct", "Event", "Operator", "TypeParameter",
    ];
    let kind = v["kind"].as_u64().and_then(|k| KINDS.get((k as usize).checked_sub(1)?)).unwrap_or(&"Symbol");
    let inside = inside.filter(|i| !i.is_empty()).map(|i| format!(" in {}", cut(i, LINE))).unwrap_or_default();
    format!("{kind} {}{inside}", cut(v["name"].as_str().unwrap_or("?"), LINE))
}

/// Symbols come as a tree for one file, or as a list with a place for each.
fn symbols(all: &[Value], uri: &Value, inside: Option<&str>, hits: &mut Vec<Option<Hit>>) {
    for s in all {
        if let Some(place) = s.get("location") {
            hits.push(location(place, label(s, s["containerName"].as_str())));
        } else {
            hits.push(hit(uri, &s["selectionRange"], label(s, inside)));
            let children = s["children"].as_array().map_or(&[][..], |c| c);
            symbols(children, uri, s["name"].as_str(), hits);
        }
    }
}

/// Who calls, or who is called, and the lines where that happens.
fn call(v: &Value, from: bool) -> Option<Hit> {
    let (other, text) = if from { (&v["from"], "calls") } else { (&v["to"], "called") };
    let all = v["fromRanges"].as_array().map_or(&[][..], |a| a);
    let lines: Vec<_> = all.iter().filter_map(|r| r["start"]["line"].as_u64()).map(|n| n.saturating_add(1)).collect();
    let shown: Vec<_> = lines.iter().take(10).map(u64::to_string).collect();
    let (s, more) = (if lines.len() == 1 { "" } else { "s" }, if lines.len() > 10 { " and more" } else { "" });
    let label = format!("{}, {text} on line{s} {}{more}", label(other, None), shown.join(", "));
    hit(&other["uri"], &other["selectionRange"], label)
}

fn hover_text(contents: &Value) -> String {
    match contents {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(hover_text).collect::<Vec<_>>().join("\n\n"),
        v => v["value"].as_str().unwrap_or("").into(),
    }
}

/// Turns places into text, without those in files that the user's settings hide from searches.
struct View {
    settings: Arc<Settings>,
    /// What the guard let this call through for: one file, or the project.
    root: Paths,
    files: HashMap<String, Option<PathBuf>>,
    /// The file that was needed last.
    text: Option<(PathBuf, String)>,
    left_out: usize,
}

impl View {
    /// The file on this computer behind an address, if it may be shown.
    fn file(&mut self, uri: &str) -> Option<PathBuf> {
        if let Some(known) = self.files.get(uri) {
            return known.clone();
        }
        let find = || {
            let named = Url::parse(uri).ok().filter(|u| u.scheme() == "file")?.to_file_path().ok()?;
            // This also refuses other computers before anything touches them.
            let real = Paths::of(self.settings.project(), [named.to_str()?]).ok()?.real()[0].clone();
            let (a, b) = (display(&named), display(&real));
            let same = if cfg!(windows) { a.eq_ignore_ascii_case(&b) } else { a == b };
            (self.may_show(&real) && (same || self.may_show(&named))).then_some(real)
        };
        let found = find();
        self.files.insert(uri.into(), found.clone());
        found
    }

    fn may_show(&self, path: &Path) -> bool {
        if let Ok(below) = path.strip_prefix(&self.root.real()[0]) {
            return self.settings.may_search("LSP", &self.root, below);
        }
        let top = path.ancestors().last().unwrap_or(path);
        self.settings.may_search("LSP", &Paths::project(top), path.strip_prefix(top).unwrap_or(path))
    }

    /// The character's number and the text of a line, if the file can be read.
    fn line(&mut self, path: &Path, h: &Hit) -> Option<(usize, String)> {
        if self.text.as_ref().is_none_or(|(p, _)| p != path) {
            self.text = Some((path.into(), load(path).unwrap_or_default()));
        }
        let line = self.text.as_ref()?.1.lines().nth(h.line)?;
        let mut units = 0;
        let before = line.chars().take_while(|c| {
            units += c.len_utf16();
            units <= h.unit
        });
        let (character, line) = (before.count() + 1, line.trim());
        let short = cut(line, LINE);
        Some((character, format!("{short}{}", if short.len() < line.len() { " [line cut]" } else { "" })))
    }

    fn show(&mut self, hits: Vec<Option<Hit>>) -> String {
        let (mut out, mut shown, mut more) = (String::new(), 0, 0);
        for (i, h) in hits.iter().enumerate() {
            if shown == MOST {
                more = hits.len() - i;
                break;
            }
            let Some((h, path)) = h.as_ref().and_then(|h| Some((h, self.file(&h.uri)?))) else {
                self.left_out += 1;
                continue;
            };
            let (character, source) = self.line(&path, h).unwrap_or((h.unit.saturating_add(1), String::new()));
            let place = display(path.strip_prefix(self.settings.project()).unwrap_or(&path));
            let label = if h.label.is_empty() { String::new() } else { format!("[{}] ", h.label) };
            out += &format!("{place}:{}:{character}: {label}{source}\n", h.line.saturating_add(1));
            shown += 1;
        }
        if more > 0 {
            out += &format!("[{more} more left out.]\n");
        }
        out
    }
}

pub struct Lsp(Spec, Arc<Servers>);

impl Lsp {
    /// `None` when no server is set up.
    pub fn new(servers: Arc<Servers>) -> Option<Lsp> {
        if servers.list.is_empty() {
            return None;
        }
        let text = format!(
            "Asks a language server about code: where a symbol is defined, implemented or used, its type and \
             documentation, the symbols in a file or the project, who calls what. For {} files.",
            servers.endings()
        );
        let schema = json!({
            "type": "object",
            "properties": {
                "operation": {"type": "string", "enum": [
                    "goToDefinition", "findReferences", "hover", "documentSymbol", "workspaceSymbol",
                    "goToImplementation", "prepareCallHierarchy", "incomingCalls", "outgoingCalls"
                ]},
                "filePath": {"type": "string", "description": "Absolute, or relative to the project"},
                "line": {"type": "integer", "description": "Line of the symbol, from 1"},
                "character": {"type": "integer", "description": "First character of the symbol, counted from 1"},
                "query": {"type": "string", "description": "For workspaceSymbol only: name or part of it"}
            },
            "required": ["operation"],
            "additionalProperties": false
        });
        Some(Lsp(Spec::new("LSP", text, schema), servers))
    }
}

async fn answer(servers: &Servers, a: Args, n: usize, language: String, job: &Job) -> Result<String, String> {
    // Later than this, an empty answer from a server that is still starting has to do.
    let until = Instant::now() + Duration::from_millis(servers.list[n].timeout_ms / 2);
    let settings = job.shared_settings();
    let file = a.file_path.as_ref().and_then(|_| job.paths().last().cloned());
    let (operation, query) = (a.operation, a.query.unwrap_or_default());
    let (mut text, mut place) = (String::new(), None);
    if let Some(f) = file.clone() {
        text = aside(move || load(&f)).await??;
        if !matches!(operation, DocumentSymbol | WorkspaceSymbol) {
            place = Some(Place::new(&text, a.line.unwrap_or(1), a.character.unwrap_or(1))?);
        }
    }

    let client = servers.client(n, settings.project()).await?;
    let (method, provider) = operation.method();
    if !client.is_able(provider) {
        let what = job.input()["operation"].as_str().unwrap_or("this");
        return Err(format!("The language server {} can't do {what}.", client.name));
    }
    let address = file.as_deref().map(uri).transpose()?;
    client.show(file.map(|f| (f, language, text))).await?;
    let position = place.as_ref().map(Place::position);
    let params = match operation {
        WorkspaceSymbol => json!({ "query": query }),
        DocumentSymbol => json!({"textDocument": {"uri": address}}),
        FindReferences => {
            json!({"textDocument": {"uri": address}, "position": position, "context": {"includeDeclaration": true}})
        }
        _ => json!({"textDocument": {"uri": address}, "position": position}),
    };
    let found = match client.ask(method, &params, until).await {
        Ok(v) => v,
        Err(f) => return Err(client.explain(f).await),
    };

    let whole = operation == WorkspaceSymbol;
    let root = if whole { Paths::project(settings.project()) } else { job.named_paths().clone() };
    let mut view = View { settings, root, files: HashMap::new(), text: None, left_out: 0 };
    let mut hits = vec![];
    match operation {
        Hover => {
            let text = hover_text(&found["contents"]);
            if !text.trim().is_empty() {
                // The text comes from where the name is defined, and that may be in a hidden file.
                let mut places = vec![];
                if client.is_able("definitionProvider") {
                    match client.ask("textDocument/definition", &params, until).await {
                        Ok(v) => places = list(v),
                        // It knows no such place.
                        Err(Fault::Said { code, .. }) if !TRY_AGAIN.contains(&code) => {}
                        Err(f) => return Err(client.explain(f).await),
                    }
                    if places.is_empty() && client.is_busy() {
                        return Err("The language server is still indexing. Try again later, or use Grep.".into());
                    }
                }
                let files: Vec<_> = places.iter().filter_map(|v| location(v, String::new())).map(|h| h.uri).collect();
                if files.is_empty() && view.settings.hides_files("LSP") {
                    return Err("The user's settings hide some files, and the server does not say which file this is \
                                from, so its text is not shown. Use Grep."
                        .into());
                }
                let hidden = move || files.iter().any(|u| u.starts_with("file:") && view.file(u).is_none());
                if aside(hidden).await? {
                    return Err("The user's settings hide the file that defines this, so its text is not shown.".into());
                }
                let short = cut(&text, HOVER);
                let note = if short.len() < text.len() { "\n[The rest is left out.]" } else { "" };
                return Ok(format!("{short}{note}"));
            }
        }
        IncomingCalls | OutgoingCalls => {
            // What a function in a hidden file calls is hidden too.
            let items = aside(move || {
                let mut items = list(found);
                let count = items.len();
                items.retain(|i| i["uri"].as_str().is_some_and(|u| view.file(u).is_some()));
                view.left_out += count - items.len();
                (view, items)
            });
            let (back, items) = items.await?;
            view = back;
            let from = operation == IncomingCalls;
            let method = if from { "callHierarchy/incomingCalls" } else { "callHierarchy/outgoingCalls" };
            for item in items {
                match client.ask(method, &json!({ "item": item }), until).await {
                    Ok(v) => hits.extend(list(v).iter().map(|c| call(c, from))),
                    Err(f) => return Err(client.explain(f).await),
                }
            }
        }
        DocumentSymbol | WorkspaceSymbol => symbols(&list(found), &json!(address), None, &mut hits),
        PrepareCallHierarchy => {
            hits.extend(list(found).iter().map(|i| hit(&i["uri"], &i["selectionRange"], label(i, None))));
        }
        GoToDefinition | FindReferences | GoToImplementation => {
            hits.extend(list(found).iter().map(|v| location(v, String::new())));
        }
    }
    let (mut out, left_out) = aside(move || (view.show(hits), view.left_out)).await?;
    if out.is_empty() {
        out = match place {
            Some(p) => format!("Nothing found. {}\n", p.hint()),
            None => "Nothing found.\n".into(),
        };
    }
    if left_out > 0 {
        out += &format!("[{left_out} left out: hidden by the user's settings, or not in a file on this computer.]\n");
    }
    if client.is_busy() {
        out += "[The language server is still indexing, so there may be more. Try again later.]\n";
    }
    Ok(out)
}

impl Tool for Lsp {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn parallel(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: Args = args("LSP", input)?;
        self.1.pick(&a)?;
        let paths = match (a.operation, &a.file_path) {
            (WorkspaceSymbol, _) if a.query.is_none_or(|q| q.trim().is_empty()) => {
                return Err("query is missing: give a name or a part of it.".into());
            }
            (WorkspaceSymbol, None) => Paths::project(project),
            (WorkspaceSymbol, Some(f)) => Paths::of(project, [".", f])?,
            (_, f) => Paths::of(project, f.as_deref())?,
        };
        let from_one = |n: Option<u64>| n.is_some_and(|n| n > 0);
        if !matches!(a.operation, WorkspaceSymbol | DocumentSymbol) && !(from_one(a.line) && from_one(a.character)) {
            return Err("This needs line and character. Both count from 1.".into());
        }
        Ok(Access::Read(paths).into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let servers = self.1.clone();
        Box::pin(async move {
            let a = args::<Args>("LSP", job.input());
            let (a, (n, language)) = match a.and_then(|a| servers.pick(&a).map(|p| (a, p))) {
                Ok(x) => x,
                Err(e) => return Output::error(e),
            };
            let limit = Duration::from_millis(servers.list[n].timeout_ms);
            match timeout(limit, answer(&servers, a, n, language, &job)).await {
                Ok(done) => done.into(),
                Err(_) => Output::error(servers.too_slow(n, job.settings().project())),
            }
        })
    }
}
