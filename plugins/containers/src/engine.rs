//! Docker or Podman, by their command line, and the one container that a worker has.

use crate::folder::{Begun, Look, INSIDE};
use crate::Limits;
use misan_harness::settings::native;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

/// How long Docker itself gets for anything, such as starting a container.
const PATIENCE: Duration = Duration::from_secs(60);
/// What the client of Docker needs to find its service. Nothing else of the environment is handed on, since it may hold keys.
const ENV: &[&str] = &[
    "PATH", "HOME", "USER", "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME", "DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG", "DOCKER_CERT_PATH",
    "DOCKER_TLS_VERIFY", "CONTAINER_HOST", "SystemRoot", "SystemDrive", "windir", "PATHEXT", "USERPROFILE", "APPDATA", "LOCALAPPDATA",
    "ProgramData", "ProgramFiles", "TEMP", "TMP",
];
/// The client puts the proxies of its own settings into each container, and their addresses can hold a password. Unless they are
/// set already, as here, to nothing.
const PROXIES: &[&str] = &["HTTP_PROXY", "HTTPS_PROXY", "FTP_PROXY", "NO_PROXY", "ALL_PROXY"];
/// The programs that an image has to have, for the tools that work with files.
const NEEDED: &str = "cat chmod find grep head mkdir mv rm sleep stat wc xargs";
const PLACE: &str = "misan.place";
const PROGRAM: &str = "misan.program";

/// The start and the end of what a program writes, however much that is.
pub struct Kept {
    room: (usize, usize),
    start: Vec<u8>,
    end: VecDeque<u8>,
    pub dropped: usize,
}

impl Kept {
    pub fn new(start: usize, end: usize) -> Kept {
        Kept { room: (start, end), start: vec![], end: VecDeque::new(), dropped: 0 }
    }

    fn add(&mut self, bytes: &[u8]) {
        let (first, rest) = bytes.split_at((self.room.0 - self.start.len()).min(bytes.len()));
        self.start.extend_from_slice(first);
        self.end.extend(rest);
        let over = self.end.len().saturating_sub(self.room.1);
        self.end.drain(..over);
        self.dropped += over;
    }

    async fn read(&mut self, from: Option<impl AsyncRead + Unpin>) {
        let Some(mut from) = from else { return };
        let mut buffer = vec![0; 64 * 1024];
        while let Ok(n @ 1..) = from.read(&mut buffer).await {
            self.add(&buffer[..n]);
        }
    }

    /// All of it, if nothing was dropped.
    pub fn bytes(self) -> Vec<u8> {
        let mut all = self.start;
        all.extend(self.end);
        all
    }

    /// For the model to read. A character that was cut in two is left out.
    pub fn text(self) -> String {
        if self.dropped == 0 {
            return String::from_utf8_lossy(&self.bytes()).into_owned();
        }
        let end: Vec<u8> = self.end.into();
        let (a, b) = (String::from_utf8_lossy(&self.start), String::from_utf8_lossy(&end));
        format!("{}\n[{} bytes left out here]\n{}", a.trim_end_matches('\u{fffd}'), self.dropped, b.trim_start_matches('\u{fffd}'))
    }
}

/// What a program in the container did.
pub struct Ran {
    /// None if the time was up.
    pub code: Option<i32>,
    pub out: Kept,
    pub err: Kept,
}

/// What a container is started with, but for the folder itself.
#[derive(Clone)]
pub struct Way {
    pub task: String,
    pub network: bool,
    pub limits: Limits,
}

pub struct Engine {
    program: OsString,
    is_podman: bool,
    own: PathBuf,
    /// Tells the containers of this folder from those of other programs.
    place: String,
    /// The number of this run of the program.
    pub id: String,
    /// The number of the image, so that nobody can put another one in the place of its name.
    image: String,
    pub has_bash: bool,
    user: (u32, u32),
    /// Held as long as the program runs. The system lets go of it whatever way the program ends.
    _lock: File,
}

/// Something that nobody else has.
fn number() -> String {
    use std::hash::{BuildHasher, Hasher};
    static N: AtomicU64 = AtomicU64::new(0);
    let mut h = std::hash::RandomState::new().build_hasher();
    h.write_u64(N.fetch_add(1, Ordering::Relaxed));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{now:x}-{:016x}", h.finish())
}

#[cfg(unix)]
fn owner(m: &std::fs::Metadata) -> (u32, u32) {
    use std::os::unix::fs::MetadataExt;
    (m.uid(), m.gid())
}

/// Docker on Windows shows all files as those of whoever asks.
#[cfg(not(unix))]
fn owner(_: &std::fs::Metadata) -> (u32, u32) {
    (1000, 1000)
}

/// A mount as Docker reads it: a line of a table, whose fields can be in quotes.
fn mount(from: &Path, to: &str, read_only: bool) -> Result<String, String> {
    let from = native(from);
    let from = from.to_str().ok_or_else(|| format!("The name {from:?} is not text, so it can't be used with a container"))?;
    let field = |text: String| format!("\"{}\"", text.replace('"', "\"\""));
    let mut all = vec![field("type=bind".into()), field(format!("source={from}")), field(format!("target={to}"))];
    all.extend(read_only.then(|| field("readonly".into())));
    Ok(all.join(","))
}

/// Where a file of the task folder is inside.
pub fn inside(folder: &Path, path: &Path) -> Result<String, String> {
    let below = path.strip_prefix(folder).map_err(|_| "This leads out of the task folder, which is all that the container has.".to_string())?;
    let mut to = INSIDE.to_string();
    for part in below {
        to.push('/');
        to += part.to_str().ok_or_else(|| format!("The name {part:?} is not text, so it can't be used with a container"))?;
    }
    Ok(to)
}

fn command(program: &OsString, args: &[String]) -> Command {
    let mut c = Command::new(program);
    c.env_clear().envs(ENV.iter().filter_map(|n| Some((n, std::env::var_os(n)?)))).args(args);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    // Else a Ctrl+C in the terminal would reach it too.
    #[cfg(unix)]
    c.process_group(0);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // no console window
    c
}

/// Runs the client to its end. The error says what it wrote.
async fn ask(program: &OsString, args: &[String]) -> Result<String, String> {
    let name = program.to_string_lossy();
    let out = tokio::time::timeout(PATIENCE, command(program, args).output()).await;
    let out = out.map_err(|_| format!("{name} does not answer"))?.map_err(|e| format!("{name} can't be started: {e}"))?;
    if !out.status.success() {
        return Err(format!("{name}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().into())
}

fn texts(all: &[&str]) -> Vec<String> {
    all.iter().map(|t| t.to_string()).collect()
}

impl Engine {
    pub async fn new(program: &str, own: &Path, image: &str) -> Result<Engine, String> {
        let name: OsString = program.into();
        // Only this needs the service behind the program, in both of them.
        ask(&name, &texts(&["ps", "-q"])).await?;
        if image.is_empty() || image.starts_with('-') {
            return Err(format!("{image:?} is no name of an image"));
        }
        let found = ask(&name, &texts(&["image", "inspect", "--format", "{{.Id}}", image])).await;
        let found = found.map_err(|e| format!("The image {image} is not here, and none is fetched unasked. The user can get it with \"{program} pull {image}\". ({e})"))?;
        let io = |e: io::Error| format!("The folder for containers can't be used: {e}");
        for folder in ["programs", "begun", "nothing"] {
            std::fs::create_dir_all(own.join(folder)).map_err(io)?;
        }
        let id = number();
        let lock = {
            let _all = one_at_a_time(own).map_err(io)?;
            let lock = File::create(own.join("programs").join(&id)).map_err(io)?;
            lock.lock().map_err(io)?;
            lock
        };
        for (file, text) in [("empty", ""), ("mark", &*id)] {
            let path = own.join(file);
            // Another program may use them now.
            if !path.exists() || file == "mark" {
                std::fs::write(own.join(&id), text).and_then(|()| std::fs::rename(own.join(&id), path)).map_err(io)?;
            }
        }
        let place = own.to_str().ok_or("The name of the folder for containers is not text")?.to_string();
        let user = owner(&lock.metadata().map_err(io)?);
        let is_podman = Path::new(program).file_stem().is_some_and(|n| n.eq_ignore_ascii_case("podman"));
        let mut engine = Engine { program: name, is_podman, own: own.into(), place, id, image: found, has_bash: false, user, _lock: lock };
        engine.sweep().await;
        engine.try_out(image).await?;
        Ok(engine)
    }

    /// Whether the image has what the tools need, and whether this folder is what a container gets to see. It is not if the service
    /// runs on another computer.
    async fn try_out(&mut self, image: &str) -> Result<(), String> {
        let test = self.own.join("try").join(&self.id);
        let io = |e: io::Error| format!("The folder for containers can't be used: {e}");
        std::fs::create_dir_all(&test).map_err(io)?;
        std::fs::write(test.join("mark"), &self.id).map_err(io)?;
        let way = Way { task: "try".into(), network: false, limits: Limits::default() };
        let tried = async {
            let live = Live::start(self, &way, &test, &Look::default()).await?;
            let script = format!(
                "cat {INSIDE}/mark; echo; for p in {NEEDED}; do command -v $p >/dev/null || echo \"needs $p\"; done; command -v bash >/dev/null && echo bash"
            );
            live.run(self, &script, &[], &[], PATIENCE, (10_000, 0)).await
        };
        let ran = tried.await.map_err(|e| format!("A container with the image {image} does not work: {e}"));
        let _ = std::fs::remove_dir_all(&test);
        let ran = ran?;
        let said = ran.out.text();
        let mut lines = said.lines();
        if lines.next() != Some(&*self.id) {
            let why = ran.err.text();
            return Err(format!("A container does not see the folders of this computer, for example since it would run on another one. {}", why.trim()));
        }
        let missing: Vec<_> = lines.clone().filter_map(|l| l.strip_prefix("needs ")).collect();
        if !missing.is_empty() {
            return Err(format!("The image {image} lacks {}, which the tools for files need. Use one that has them", missing.join(", ")));
        }
        self.has_bash = lines.any(|l| l == "bash");
        Ok(())
    }

    /// As whom the tools work inside: the user of this program, so that the files are theirs. Never as root for the files of
    /// somebody else.
    fn user(&self, folder: &Path) -> io::Result<(u32, u32)> {
        if self.user.0 != 0 { Ok(self.user) } else { Ok(owner(&std::fs::metadata(folder)?)) }
    }

    /// Removes the containers of programs that ended without doing so, and looks at what their commands left.
    pub async fn sweep(&self) {
        let label = format!("label={PLACE}={}", self.place);
        let all = ask(&self.program, &texts(&["ps", "-a", "-q", "--filter", &label])).await.unwrap_or_default();
        let mut gone = true;
        for one in all.lines() {
            let of = format!("{{{{index .Config.Labels \"{PROGRAM}\"}}}}");
            let Ok(of) = ask(&self.program, &texts(&["inspect", "--type", "container", "--format", &of, one])).await else { continue };
            if self.is_over(&of) {
                gone &= ask(&self.program, &texts(&["rm", "-f", "-v", one])).await.is_ok();
            }
        }
        // Only once nothing of them runs any more.
        if gone {
            let _ = self.look_after();
        }
    }

    fn is_over(&self, id: &str) -> bool {
        // An empty or strange name is none of ours, but the label of the place says that the container is.
        let is_name = !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
        id != self.id && (!is_name || File::open(self.own.join("programs").join(id)).is_ok_and(|f| f.try_lock().is_ok()) || !self.own.join("programs").join(id).exists())
    }

    /// Ends what the commands of such programs began, and tells the next worker.
    fn look_after(&self) -> io::Result<()> {
        let _all = one_at_a_time(&self.own)?;
        for e in std::fs::read_dir(self.own.join("begun"))?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !self.is_over(name.split('.').next().unwrap_or_default()) {
                continue;
            }
            // One that can't be read was cut off while it was written, before its command began.
            if let Some(begun) = std::fs::read(e.path()).ok().and_then(|t| serde_json::from_slice::<Begun>(&t).ok()) {
                self.note(&begun.finish())?;
            }
            std::fs::remove_file(e.path())?;
        }
        for e in std::fs::read_dir(self.own.join("programs"))?.flatten() {
            if self.is_over(&e.file_name().to_string_lossy()) {
                let _ = std::fs::remove_dir_all(self.own.join("try").join(e.file_name()));
                std::fs::remove_file(e.path())?;
            }
        }
        Ok(())
    }

    fn note(&self, text: &str) -> io::Result<()> {
        let mut told = File::options().create(true).append(true).open(self.own.join("told.txt"))?;
        io::Write::write_all(&mut told, format!("{text}\n").as_bytes())
    }

    /// Keeps a text for the next command or worker, since nobody waits for it now.
    pub fn tell(&self, text: &str) -> io::Result<()> {
        let _all = one_at_a_time(&self.own)?;
        self.note(text)
    }

    pub fn own(&self) -> &Path {
        &self.own
    }

    /// What is to be told about commands that were cut off. Only once.
    pub fn told(&self) -> Option<String> {
        let _all = one_at_a_time(&self.own).ok()?;
        let file = self.own.join("told.txt");
        let text = std::fs::read_to_string(&file).ok()?;
        std::fs::remove_file(file).ok().map(|()| text)
    }

    /// Notes that a command begins in this folder, until it was looked at.
    pub fn begins(&self, begun: &Begun) -> io::Result<PathBuf> {
        let file = self.own.join("begun").join(format!("{}.{}", self.id, number()));
        let mut to = File::create(&file)?;
        io::Write::write_all(&mut to, &serde_json::to_vec(begun)?)?;
        to.sync_all()?;
        Ok(file)
    }

    fn arguments(&self, name: &str, way: &Way, folder: &Path, look: &Look, user: (u32, u32)) -> Result<Vec<String>, String> {
        let l = &way.limits;
        let mut args = texts(&["run", "--rm", "-i", "--pull", "never", "--init", "--name", name, "--log-driver", "none", "--no-healthcheck"]);
        let mut more = |all: &[&str]| args.extend(all.iter().map(|t| t.to_string()));
        more(&["--network", if way.network { "bridge" } else { "none" }]);
        if way.network {
            // These names lead to the computer itself where Docker runs in a machine of its own.
            more(&["--add-host", "host.docker.internal:127.0.0.1", "--add-host", "gateway.docker.internal:127.0.0.1"]);
        }
        more(&["--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--read-only"]);
        more(&["--tmpfs", &format!("/tmp:rw,nosuid,nodev,exec,mode=1777,size={}m", l.temporary_mb)]);
        let memory = format!("{}m", l.memory_mb);
        more(&["--memory", &memory, "--memory-swap", &memory, "--cpus", &l.processors.to_string()]);
        more(&["--pids-limit", &l.processes.to_string()]);
        more(&["--label", &format!("{PLACE}={}", self.place), "--label", &format!("{PROGRAM}={}", self.id)]);
        more(&["--label", &format!("misan.task={}", way.task)]);
        more(&["--env", "HOME=/tmp", "--env", "TMPDIR=/tmp"]);
        for name in PROXIES {
            more(&["--env", &format!("{name}="), "--env", &format!("{}=", name.to_lowercase())]);
        }
        if self.is_podman && self.user.0 != 0 {
            more(&["--userns", "keep-id"]);
        }
        // The process that keeps the container belongs to somebody else than the tools, so nothing that they run can stop it.
        let keeper = if user.0 == 65534 { "65533:65533" } else { "65534:65534" };
        more(&["--user", keeper, "--workdir", INSIDE, "--mount", &mount(folder, INSIDE, false)?]);
        for path in &look.fixed {
            more(&["--mount", &mount(path, &inside(folder, path)?, true)?]);
        }
        for (path, is_dir) in &look.hidden {
            let nothing = self.own.join(if *is_dir { "nothing" } else { "empty" });
            more(&["--mount", &mount(&nothing, &inside(folder, path)?, true)?]);
        }
        // It ends when nothing holds the other end of its input any more, so also when this program is killed.
        more(&["--entrypoint", "/bin/sh", &self.image, "-c", "echo ready $$; exec cat >/dev/null"]);
        Ok(args)
    }
}

/// So that no program takes another one for ended that only just begins.
fn one_at_a_time(own: &Path) -> io::Result<File> {
    let file = File::options().create(true).truncate(false).write(true).open(own.join("lock"))?;
    file.lock()?;
    Ok(file)
}

/// A container that runs. When this is dropped, it is removed with all that runs in it.
pub struct Live {
    program: OsString,
    name: String,
    user: (u32, u32),
    /// The process in there that keeps it.
    keeper: u32,
    pub look: Look,
    /// Its input. The container ends with it.
    _held: Option<ChildStdin>,
    client: Mutex<Child>,
}

impl Live {
    pub async fn start(engine: &Engine, way: &Way, folder: &Path, look: &Look) -> Result<Live, String> {
        look.fits()?;
        let name = format!("misan-{}", number());
        let user = engine.user(folder).map_err(|e| format!("The task folder can't be opened: {e}"))?;
        let args = engine.arguments(&name, way, folder, look, user)?;
        let mut client = command(&engine.program, &args).stdin(Stdio::piped()).spawn().map_err(|e| format!("The container did not start: {e}"))?;
        let (held, out, err) = (client.stdin.take(), client.stdout.take(), client.stderr.take());
        // From here on it is removed, whatever happens.
        let mut live = Live { program: engine.program.clone(), name, user, keeper: 0, look: look.clone(), _held: held, client: Mutex::new(client) };
        let mut line = String::new();
        let read = async {
            if let Some(out) = out {
                let _ = BufReader::new(out.take(100)).read_line(&mut line).await;
            }
        };
        let in_time = tokio::time::timeout(PATIENCE, read).await.is_ok();
        live.keeper = line.trim().strip_prefix("ready ").and_then(|n| n.parse().ok()).unwrap_or_default();
        if live.keeper == 0 {
            let mut why = Kept::new(4_000, 0);
            let _ = tokio::time::timeout(Duration::from_secs(2), why.read(err)).await;
            let why = if in_time { why.text() } else { "it took too long".into() };
            return Err(format!("The container did not start: {}", why.trim()));
        }
        Ok(live)
    }

    /// Whether it still runs. It ends early if it has no memory left, or if somebody removes it.
    pub fn runs(&self) -> bool {
        matches!(self.client.lock().unwrap_or_else(PoisonError::into_inner).try_wait(), Ok(None))
    }

    /// Runs a script in there. `room` says how much of the start and end of its output is kept.
    pub async fn run(&self, engine: &Engine, script: &str, args: &[&str], input: &[u8], most: Duration, room: (usize, usize)) -> Result<Ran, String> {
        let user = format!("{}:{}", self.user.0, self.user.1);
        let mut all = texts(&["exec", "-i", "--user", &user, &self.name, "/bin/sh", "-c", script, "sh"]);
        all.extend(args.iter().map(|a| a.to_string()));
        let mut child = command(&engine.program, &all).stdin(Stdio::piped()).spawn().map_err(|e| format!("Nothing was run in the container: {e}"))?;
        let (to, from, errors) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let (mut out, mut err) = (Kept::new(room.0, room.1), Kept::new(room.0.min(15_000), room.1.min(15_000)));
        let code = {
            let write = async move {
                if let Some(mut to) = to {
                    // It may end without reading all.
                    let _ = to.write_all(input).await;
                    let _ = to.shutdown().await;
                }
            };
            let work = async { tokio::join!(write, out.read(from), err.read(errors), child.wait()).3 };
            tokio::time::timeout(most, work).await
        };
        let code = match code {
            Ok(status) => Some(status.map_err(|e| format!("Docker was lost on the way: {e}"))?.code().unwrap_or(-1)),
            Err(_) => None,
        };
        Ok(Ran { code, out, err })
    }

    /// Ends all that a command left running, and says whether there was something. An error means that something may still run.
    pub async fn clear(&self, engine: &Engine) -> Result<bool, String> {
        const SCRIPT: &str = "found=0; i=0; while [ $i -lt 40 ]; do any=0; for p in /proc/[0-9]*; do n=${p#/proc/}; \
            [ $n = 1 ] || [ $n = $$ ] || [ $n = $1 ] || { read -r a b s rest < $p/stat; [ \"$s\" = Z ]; } 2>/dev/null || { any=1; found=1; kill -9 $n 2>/dev/null; }; done; \
            [ $any = 0 ] && { echo $found; exit 0; }; i=$((i+1)); sleep 0.05 2>/dev/null || sleep 1; done; exit 9";
        let ran = self.run(engine, SCRIPT, &[&self.keeper.to_string()], &[], PATIENCE, (1_000, 0)).await?;
        match ran.code {
            Some(0) => Ok(ran.out.text().trim() == "1"),
            _ => Err(ran.err.text()),
        }
    }
}

impl Live {
    /// Removes it and waits for that. Blocks.
    pub fn end(&self) -> io::Result<()> {
        remove(&self.program, &self.name)
    }
}

/// Removes a container with all that runs in it. It may be gone already. Blocks.
fn remove(program: &OsString, name: &str) -> io::Result<()> {
    let out = |args: &[&str]| {
        let mut c = command(program, &texts(args));
        c.kill_on_drop(false);
        c.as_std_mut().output()
    };
    out(&["rm", "-f", "-v", name])?;
    // The service may be removing it itself just now.
    for _ in 0..100 {
        if out(&["ps", "-a", "-q", "--filter", &format!("name=^{name}$")]).is_ok_and(|o| o.status.success() && o.stdout.is_empty()) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::other("it does not end"))
}

impl Drop for Live {
    fn drop(&mut self) {
        // The end of the client and of its input ends the container already, and the service removes it then. This also reaches one that
        // was only about to start, and it waits for nothing here.
        let _ = self.client.get_mut().unwrap_or_else(PoisonError::into_inner).start_kill();
        let (program, name) = (self.program.clone(), self.name.clone());
        std::thread::spawn(move || {
            for wait in [0, 1, 4] {
                std::thread::sleep(Duration::from_secs(wait));
                let _ = remove(&program, &name);
            }
        });
    }
}
