//! Docker or Podman, by their command line, and the one container that a worker has.

use crate::folder::{Begun, Look, INSIDE};
use crate::Limits;
use misan_harness::settings::native;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// How long Docker itself gets for anything, such as starting a container.
const PATIENCE: Duration = Duration::from_secs(60);
/// How long a command waits for each one that is before it in its folder: as long as one may run, and Docker may take to end it.
const TURN: Duration = Duration::from_secs(15 * 60);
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
/// The part of the memory that all containers together may take. The rest is for the computer itself and what else runs on it.
const SHARE: (u64, u64) = (3, 4);
/// A container gets at least this much memory, and at least so much of it for `/tmp`, in MB.
const LEAST: u32 = 256;
const LEAST_KEPT: u32 = 16;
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
    /// Files of this computer that can be read inside, with their place there.
    pub shown: Vec<(PathBuf, String)>,
    /// Variables that all in there get.
    pub env: Vec<(String, String)>,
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
    pub has_bash: AtomicBool,
    /// How many the service has. It refuses to give more.
    processors: f32,
    /// What all containers together may take, in MB. Nothing if the service doesn't say what it has.
    memory_mb: Option<u32>,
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
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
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
    pub async fn new(program: &str, own: &Path, image: &str) -> Result<Arc<Engine>, String> {
        let name: OsString = program.into();
        // Only this needs the service behind the program, in both of them.
        ask(&name, &texts(&["ps", "-q"])).await?;
        if image.is_empty() || image.starts_with('-') {
            return Err(format!("{image:?} is no name of an image"));
        }
        let found = ask(&name, &texts(&["image", "inspect", "--format", "{{.Id}}", image])).await;
        let found = found.map_err(|e| format!("The image {image} is not here, and none is fetched unasked. The user can get it with \"{program} pull {image}\". ({e})"))?;
        let io = |e: io::Error| format!("The folder for containers can't be used: {e}");
        for folder in ["programs", "begun", "busy", "live", "nothing", "told"] {
            std::fs::create_dir_all(own.join(folder)).map_err(io)?;
        }
        let id = number();
        let lock = {
            let _all = one_at_a_time(own).map_err(io)?;
            let lock = File::create(own.join("programs").join(&id)).map_err(io)?;
            lock.lock().map_err(io)?;
            lock
        };
        // Another program may use it now, so it is only made if it is missing.
        File::options().create(true).append(true).open(own.join("empty")).map_err(io)?;
        let place = own.to_str().ok_or("The name of the folder for containers is not text")?.to_string();
        let user = owner(&lock.metadata().map_err(io)?);
        let is_podman = Path::new(program).file_stem().is_some_and(|n| n.eq_ignore_ascii_case("podman"));
        let count = if is_podman { "{{.Host.CPUs}}" } else { "{{.NCPU}}" };
        // The service can have fewer than this computer, such as Docker Desktop in its own machine.
        let processors = match ask(&name, &texts(&["info", "--format", count])).await.ok().and_then(|n| n.parse::<u32>().ok()) {
            Some(n @ 1..) => n as f32,
            _ => std::thread::available_parallelism().map_or(1.0, |n| n.get() as f32),
        };
        let memory = if is_podman { "{{.Host.MemTotal}}" } else { "{{.MemTotal}}" };
        let memory = ask(&name, &texts(&["info", "--format", memory])).await.ok().and_then(|n| n.parse::<u64>().ok());
        let memory_mb = memory.map(|n| u32::try_from((n >> 20) * SHARE.0 / SHARE.1).unwrap_or(u32::MAX)).filter(|n| *n > 0);
        let has_bash = AtomicBool::new(false);
        let engine = Engine { program: name, is_podman, own: own.into(), place, id, image: found, has_bash, processors, memory_mb, user, _lock: lock };
        let engine = Arc::new(engine);
        engine.sweep().await;
        engine.try_out(image).await?;
        Ok(engine)
    }

    /// Whether the image has what the tools need, and whether this folder is what a container gets to see. It is not if the service
    /// runs on another computer.
    async fn try_out(&self, image: &str) -> Result<(), String> {
        let test = self.own.join("try").join(&self.id);
        let io = |e: io::Error| format!("The folder for containers can't be used: {e}");
        std::fs::create_dir_all(&test).map_err(io)?;
        std::fs::write(test.join("mark"), &self.id).map_err(io)?;
        let way = Way { task: "try".into(), network: false, limits: Limits::default(), shown: vec![], env: vec![] };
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
        self.has_bash.store(lines.any(|l| l == "bash"), Ordering::Relaxed);
        Ok(())
    }

    /// As whom the tools work inside: the user of this program, so that the files are theirs. Never as root for the files of
    /// somebody else.
    fn user(&self, folder: &Path) -> io::Result<(u32, u32)> {
        if self.user.0 != 0 { Ok(self.user) } else { Ok(owner(&std::fs::metadata(folder)?)) }
    }

    /// Removes the containers of programs that ended without doing so, and looks at what their commands left. Such a folder can be large
    /// and the service slow, so this blocks no thread that others need.
    pub async fn sweep(self: &Arc<Self>) {
        let engine = self.clone();
        // What fails here is tried again by the next one.
        let _ = tokio::task::spawn_blocking(move || engine.sweep_now()).await;
    }

    fn sweep_now(&self) -> io::Result<()> {
        // One is enough. The folders stay taken until it is through, so nobody who works in them misses anything.
        let sweeper = File::options().create(true).truncate(false).write(true).open(self.own.join("sweep"))?;
        if sweeper.try_lock().is_err() {
            return Ok(());
        }
        // What is there now. The notes come last, so that for each folder that is given back the notes about it are known. The containers
        // come after them, so that none of these commands still runs unseen.
        let over = |of: &str| -> io::Result<Vec<PathBuf>> {
            let all = std::fs::read_dir(self.own.join(of))?.flatten();
            Ok(all.filter(|e| self.is_over(program_of(&e.file_name().to_string_lossy()))).map(|e| e.path()).collect())
        };
        let (programs, busy, live, begun) = {
            let _all = one_at_a_time(&self.own)?;
            (over("programs")?, over("busy")?, over("live")?, over("begun")?)
        };
        let label = format!("label={PLACE}={}", self.place);
        let mut gone = Ok(());
        for one in self.say(&["ps", "-a", "--format", "{{.Names}}", "--filter", &label])?.lines() {
            let of = format!("{{{{index .Config.Labels \"{PROGRAM}\"}}}}");
            let of = match self.say(&["inspect", "--type", "container", "--format", &of, one]) {
                Ok(of) => of,
                // It can be gone by now.
                Err(_) if self.say(&["ps", "-a", "-q", "--filter", &format!("name=^{one}$")])?.is_empty() => continue,
                Err(e) => return Err(e),
            };
            let is_over = one_at_a_time(&self.own).map(|_all| self.is_over(of.trim()))?;
            if is_over {
                gone = gone.and(remove(&self.program, one));
            }
        }
        gone?;
        for file in begun {
            // One that can't be read was cut off while it was written, before its command began.
            if let Some(begun) = std::fs::read(&file).ok().and_then(|t| serde_json::from_slice::<Begun>(&t).ok()) {
                let text = begun.finish(self.ended(&begun.container));
                self.tell(Path::new(begun.folder()), &text)?;
            }
            std::fs::remove_file(file)?;
        }
        // Only now others may work in these folders.
        for file in busy.into_iter().chain(live) {
            std::fs::remove_file(file)?;
        }
        for file in programs {
            let _ = std::fs::remove_dir_all(self.own.join("try").join(file.file_name().unwrap_or_default()));
            std::fs::remove_file(file)?;
        }
        Ok(())
    }

    /// What the client says to a short question. Blocks.
    fn say(&self, args: &[&str]) -> io::Result<String> {
        let out = out_by(&self.program, args, Instant::now() + PATIENCE / 3)?;
        if !out.status.success() {
            return Err(io::Error::other(String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into())
    }

    /// When this container ended, if the service still knows. It keeps only its last few hundred events, and none if it starts anew.
    fn ended(&self, container: &str) -> Option<SystemTime> {
        let of = format!("container={container}");
        let only = ["--filter", &of, "--filter", "event=die", "--format", "{{.TimeNano}}"];
        let said = self.say(&[&["events", "--since", "1", "--until", "0s"], &only[..]].concat());
        let at = said.ok()?.lines().last()?.trim().parse().ok()?;
        Some(SystemTime::UNIX_EPOCH + Duration::from_nanos(at))
    }

    /// Only asked while the lock of all programs is held.
    fn is_over(&self, id: &str) -> bool {
        // An empty or strange name is none of ours, but the label of the place says that the container is.
        let is_name = !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
        id != self.id && (!is_name || File::open(self.own.join("programs").join(id)).is_ok_and(|f| f.try_lock().is_ok()) || !self.own.join("programs").join(id).exists())
    }

    /// Waits until no other command runs in this folder, in one above it or in one below it, and no container is started for them.
    /// Else such a command could put a link in the place of a folder while Docker mounts it here, and so open any folder of this
    /// computer, or do the same while files are put aside. Who came first is first.
    ///
    /// It also waits until what those before it may use leaves enough for these limits, wherever they work.
    pub async fn turn(self: &Arc<Self>, folder: &Path, limits: &Limits) -> Result<Turn, String> {
        let mine = self.line_up(folder, limits).map_err(|e| format!("Nothing was run, since it could not be noted: {e}"))?;
        let (mut since, mut last) = (tokio::time::Instant::now(), None);
        loop {
            let first = self.before(&mine).map_err(|e| format!("Nothing was run, since nobody knows who else works in the folder: {e}"))?;
            let Some((number, is_left)) = first else { return Ok(mine) };
            // The time counts for each one before this, so that only one that does not end is an error.
            if last.replace(number) != Some(number) {
                since = tokio::time::Instant::now();
            }
            if since.elapsed() > TURN {
                return Err("Another command still works in this folder, or its container could not be ended. Tell the user.".into());
            }
            if is_left {
                self.sweep().await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Takes the last place in the line of those who want a folder for themselves.
    fn line_up(&self, folder: &Path, limits: &Limits) -> io::Result<Turn> {
        let _all = one_at_a_time(&self.own)?;
        let names = std::fs::read_dir(self.own.join("busy"))?.flatten().map(|e| place_in_line(&e.path()));
        let number = names.max().unwrap_or_default() + 1;
        let mine = Turn(self.own.join("busy").join(format!("{}.{number}", self.id)));
        let fits = self.fits(limits);
        let entry = Entry { folder: folder.to_string_lossy().into(), memory_mb: fits.memory_mb, processors: fits.processors };
        std::fs::write(&mine.0, serde_json::to_vec(&entry)?)?;
        Ok(mine)
    }

    /// The first one before this who wants the same folder, or one above or below it: the number, and whether the program is gone. Its
    /// container may still run. If all of them leave too little of the computer, it is the first of all.
    fn before(&self, mine: &Turn) -> io::Result<Option<(u64, bool)>> {
        let _all = one_at_a_time(&self.own)?;
        let own: Entry = serde_json::from_slice(&std::fs::read(&mine.0)?)?;
        let mut all = vec![];
        for e in std::fs::read_dir(self.own.join("busy"))?.flatten() {
            let number = place_in_line(&e.path());
            if number >= place_in_line(&mine.0) {
                continue;
            }
            // One whose turn ended just now is gone.
            let Ok(other) = std::fs::read(e.path()) else { continue };
            // One that can't be read could be in this folder.
            all.push((number, serde_json::from_slice::<Entry>(&other).ok(), e.file_name()));
        }
        all.sort_by_key(|(number, ..)| *number);
        let overlaps = |o: &Option<Entry>| o.as_ref().is_none_or(|o| Path::new(&own.folder).starts_with(&o.folder) || Path::new(&o.folder).starts_with(&own.folder));
        let used = |all: &[(u64, Option<Entry>, OsString)]| all.iter().filter_map(|(_, o, _)| o.as_ref()).fold((0u32, 0f32), |(m, p), o| (m.saturating_add(o.memory_mb), p + o.processors));
        let (memory, processors) = used(&all);
        let has_room = processors + own.processors <= self.processors
            && self.memory_mb.is_none_or(|most| memory.saturating_add(own.memory_mb).saturating_add(self.kept_by_all()) <= most);
        let first = all.iter().find(|(_, o, _)| !has_room || overlaps(o));
        Ok(first.map(|(number, _, name)| (*number, self.is_over(program_of(&name.to_string_lossy())))))
    }

    /// These limits, with no more than one container may have here: at most half of what is for all, since the other half is for what others keep
    /// in `/tmp` between two commands.
    fn fits(&self, l: &Limits) -> Limits {
        let memory_mb = self.memory_mb.map_or(l.memory_mb, |most| l.memory_mb.min((most / 2).max(LEAST)));
        Limits { memory_mb, processors: l.processors.min(self.processors), ..l.clone() }
    }

    /// What all containers that are there may keep in `/tmp`, in MB.
    fn kept_by_all(&self) -> u32 {
        let all = std::fs::read_dir(self.own.join("live")).into_iter().flatten().flatten();
        all.filter_map(|e| std::fs::read_to_string(e.path()).ok()?.parse::<u32>().ok()).fold(0, u32::saturating_add)
    }

    /// Notes a container that is about to start, with what it may keep in `/tmp`: as much as its limits say, or what others leave of the half that is
    /// for that.
    fn notes_live(&self, l: &Limits) -> io::Result<(PathBuf, Limits)> {
        let _all = one_at_a_time(&self.own)?;
        let mut fits = self.fits(l);
        if let Some(most) = self.memory_mb {
            fits.temporary_mb = fits.temporary_mb.min((most / 2).saturating_sub(self.kept_by_all()).max(LEAST_KEPT));
        }
        let file = self.own.join("live").join(format!("{}.{}", self.id, number()));
        std::fs::write(&file, fits.temporary_mb.to_string())?;
        Ok((file, fits))
    }

    fn note(&self, folder: &str, text: &str) -> io::Result<PathBuf> {
        // Their names are in the order of time.
        let file = self.own.join("told").join(number());
        std::fs::write(&file, serde_json::to_vec(&(folder, text))?).map(|()| file)
    }

    /// Keeps a text for the next command or worker in this folder, in a file whose name is returned.
    pub fn tell(&self, folder: &Path, text: &str) -> io::Result<PathBuf> {
        let _all = one_at_a_time(&self.own)?;
        self.note(&folder.to_string_lossy(), text)
    }

    pub fn own(&self) -> &Path {
        &self.own
    }

    /// Hands over what is to be told about commands that were cut off or stopped, with the folder of each. Only once, and only what
    /// concerns `folder`, since a worker must not hear of the files of another one. None stands for all of them.
    pub fn told(&self, folder: Option<&str>, hand: impl FnOnce(Vec<(String, String)>)) {
        let Ok(_all) = one_at_a_time(&self.own) else { return };
        let mut files: Vec<_> = std::fs::read_dir(self.own.join("told")).into_iter().flatten().flatten().map(|e| e.path()).collect();
        files.sort();
        let read = |f: PathBuf| Some((serde_json::from_slice::<(String, String)>(&std::fs::read(&f).ok()?).ok()?, f));
        let (texts, files): (Vec<_>, Vec<_>) = files.into_iter().filter_map(read).filter(|((of, _), _)| folder.is_none_or(|f| f == of)).unzip();
        hand(texts);
        for file in files {
            let _ = std::fs::remove_file(file);
        }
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
        for (name, value) in &way.env {
            more(&["--env", &format!("{name}={value}")]);
        }
        if self.is_podman && self.user.0 != 0 {
            more(&["--userns", "keep-id"]);
        }
        // The process that keeps the container belongs to somebody else than the tools, so nothing that they run can stop it.
        let keeper = if user.0 == 65534 { "65533:65533" } else { "65534:65534" };
        more(&["--user", keeper, "--workdir", INSIDE, "--mount", &mount(folder, INSIDE, false)?]);
        for (file, to) in &way.shown {
            more(&["--mount", &mount(file, to, true)?]);
        }
        for path in &look.held {
            more(&["--mount", &mount(path, &inside(folder, path)?, false)?]);
        }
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

/// Somebody in the line of those who run commands, with what theirs may use.
#[derive(Deserialize, Serialize)]
struct Entry {
    folder: String,
    memory_mb: u32,
    processors: f32,
}

/// Which program a file is about, by its name.
fn program_of(name: &str) -> &str {
    name.split('.').next().unwrap_or_default()
}

/// Its place in the line, which only grows while anybody waits. A strange name comes first, so that nobody passes it.
fn place_in_line(file: &Path) -> u64 {
    file.extension().and_then(|n| n.to_str()?.parse().ok()).unwrap_or_default()
}

/// The right to run a command in a folder, or the place in the line for it.
pub struct Turn(PathBuf);

impl Drop for Turn {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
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
    pub name: String,
    user: (u32, u32),
    /// The process in there that keeps it.
    keeper: u32,
    pub look: Look,
    /// Its input. The container ends with it.
    _held: Option<ChildStdin>,
    client: Mutex<Child>,
    noted: Noted,
}

/// That a container is there. The note goes with this.
struct Noted(Option<PathBuf>);

impl Drop for Noted {
    fn drop(&mut self) {
        if let Some(file) = self.0.take() {
            let _ = std::fs::remove_file(file);
        }
    }
}

impl Live {
    pub async fn start(engine: &Engine, way: &Way, folder: &Path, look: &Look) -> Result<Live, String> {
        look.fits(folder)?;
        let name = format!("misan-{}", number());
        let user = engine.user(folder).map_err(|e| format!("The task folder can't be opened: {e}"))?;
        let (noted, limits) = engine.notes_live(&way.limits).map_err(|e| format!("The container could not be noted: {e}"))?;
        let noted = Noted(Some(noted));
        let args = engine.arguments(&name, &Way { limits, ..way.clone() }, folder, look, user)?;
        let mut client = command(&engine.program, &args).stdin(Stdio::piped()).spawn().map_err(|e| format!("The container did not start: {e}"))?;
        let (held, out, err) = (client.stdin.take(), client.stdout.take(), client.stderr.take());
        // From here on it is removed, whatever happens.
        let mut live = Live { program: engine.program.clone(), name, user, keeper: 0, look: look.clone(), _held: held, client: Mutex::new(client), noted };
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

    /// Starts a program of the caller beside the commands, and hands over its output and its input. It belongs to somebody else than the
    /// commands, so none of them can stop it or read its memory.
    pub fn beside(&self, engine: &Engine, program: &[&str]) -> Result<(Child, ChildStdout, ChildStdin), String> {
        let user = if self.user.0 == 65532 { "65531:65531" } else { "65532:65532" };
        let all = texts(&[&["exec", "-i", "--user", user, &self.name], program].concat());
        let mut c = command(&engine.program, &all);
        let mut child = c.stdin(Stdio::piped()).spawn().map_err(|e| format!("Nothing was run in the container: {e}"))?;
        let (Some(out), Some(to)) = (child.stdout.take(), child.stdin.take()) else { return Err("Nothing was run in the container.".into()) };
        Ok((child, out, to))
    }

    /// Ends all that a command left running, and says whether there was something. An error means that something may still run.
    pub async fn clear(&self, engine: &Engine) -> Result<bool, String> {
        // One call ends them all, so none can start others meanwhile. The one that keeps the container belongs to somebody else. The name
        // of a process can hold anything, but no end of a line, so its state is read from a line of its own.
        const SCRIPT: &str = "over() { while read -r k s x; do [ \"$k\" = State: ] && { [ \"$s\" = Z ]; return; }; done; }; \
            found=0; i=0; while [ $i -lt 40 ]; do any=0; for p in /proc/[0-9]*; do n=${p#/proc/}; \
            [ $n = 1 ] || [ $n = $$ ] || [ $n = $1 ] || [ ! -r $p/status ] || over <$p/status || { any=1; found=1; }; done 2>/dev/null; \
            [ $any$i = 00 ] || [ $any = 1 ] || { echo $found; exit 0; }; kill -9 -1 2>/dev/null; \
            i=$((i+1)); [ $any = 0 ] || sleep 0.05 2>/dev/null || sleep 1; done; exit 9";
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
        // With the client its input ends, and so does the container, also if the service takes no new orders.
        let _ = self.client.lock().unwrap_or_else(PoisonError::into_inner).start_kill();
        remove(&self.program, &self.name)
    }
}

/// Removes a container with all that runs in it. It may be gone already. Blocks, but no longer than `PATIENCE` also if the service
/// does not answer.
fn remove(program: &OsString, name: &str) -> io::Result<()> {
    let end = Instant::now() + PATIENCE;
    // One client may hang while the next one is answered.
    let out = |args: &[&str]| out_by(program, args, end.min(Instant::now() + PATIENCE / 3));
    while Instant::now() < end {
        // The service may be removing it itself just now, so only what is left counts.
        match out(&["rm", "-f", "-v", name]) {
            Err(e) if e.kind() != io::ErrorKind::TimedOut => return Err(e),
            _ => {}
        }
        if out(&["ps", "-a", "-q", "--filter", &format!("name=^{name}$")]).is_ok_and(|o| o.status.success() && o.stdout.is_empty()) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, format!("{} did not end it within {} seconds", program.to_string_lossy(), PATIENCE.as_secs())))
}

/// Runs a client that says little, until that time at most. Blocks.
fn out_by(program: &OsString, args: &[&str], end: Instant) -> io::Result<std::process::Output> {
    let mut c = command(program, &texts(args));
    let mut child = c.as_std_mut().spawn()?;
    while child.try_wait()?.is_none() {
        if Instant::now() >= end {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::new(io::ErrorKind::TimedOut, "no answer"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output()
}

impl Drop for Live {
    fn drop(&mut self) {
        // The end of the client and of its input ends the container already, and the service removes it then. This also reaches one that
        // was only about to start, and it waits for nothing here.
        let _ = self.client.get_mut().unwrap_or_else(PoisonError::into_inner).start_kill();
        let (program, name) = (self.program.clone(), self.name.clone());
        let noted = Noted(self.noted.0.take());
        std::thread::spawn(move || {
            // Its memory counts until it is gone.
            let mut noted = Some(noted);
            for wait in [0, 1, 4] {
                std::thread::sleep(Duration::from_secs(wait));
                if remove(&program, &name).is_ok() {
                    noted = None;
                }
            }
            drop(noted);
        });
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// One without a service: its client is a program that says nothing.
    fn engine(own: &Path) -> Arc<Engine> {
        for folder in ["programs", "begun", "busy", "live", "told"] {
            std::fs::create_dir_all(own.join(folder)).unwrap();
        }
        let id = number();
        let lock = File::create(own.join("programs").join(&id)).unwrap();
        lock.lock().unwrap();
        let (own, place, image, has_bash) = (own.into(), String::new(), String::new(), Default::default());
        Arc::new(Engine { program: "true".into(), is_podman: false, own, place, id, image, has_bash, processors: 4.0, memory_mb: Some(8_000), user: (0, 0), _lock: lock })
    }

    fn small() -> Limits {
        Limits { memory_mb: 100, processors: 0.5, ..Limits::default() }
    }

    /// Commands in different folders wait for each other only if the computer has not enough for all of them. No one is so large that it never
    /// gets its turn.
    #[tokio::test(start_paused = true)]
    async fn all_that_run_at_once_fit_into_the_computer() {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let of = |memory_mb, processors| Limits { memory_mb, processors, ..Limits::default() };
        let soon = async |at: &'static str, l: Limits| tokio::time::timeout(Duration::from_secs(5), e.turn(Path::new(at), &l)).await.ok().map(|t| t.unwrap());
        let a = soon("/a", of(3_000, 1.0)).await.unwrap();
        let b = soon("/b", of(3_000, 1.0)).await.unwrap();
        assert!(soon("/c", of(3_000, 1.0)).await.is_none(), "9 GB of 8");
        assert!(soon("/c", of(1_000, 3.0)).await.is_none(), "5 processors of 4");
        let c = soon("/c", of(1_000, 2.0)).await.unwrap();
        // What waiting containers may hold in `/tmp` counts too.
        drop(c);
        std::fs::write(dir.path().join("live/1-1.x"), "1500").unwrap();
        assert!(soon("/c", of(1_000, 2.0)).await.is_none());
        drop((a, b));
        // Larger than the computer, it gets what one can have.
        let whole = soon("/c", of(64_000, 32.0)).await.unwrap();
        let fits = e.fits(&of(64_000, 32.0));
        assert_eq!((fits.memory_mb, fits.processors), (4_000, 4.0));
        drop(whole);
        // `/tmp` of all together never takes more than half.
        let given: u32 = (0..10).map(|_| e.notes_live(&Limits { temporary_mb: 900, ..Limits::default() }).unwrap().1.temporary_mb).sum();
        assert!((2_500..2_700).contains(&given), "{given}");
    }

    #[tokio::test(start_paused = true)]
    async fn who_came_first_is_first_and_only_one_that_does_not_end_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        // As two programs.
        let engines = [engine(dir.path()), engine(dir.path())];
        let order = Mutex::new(vec![]);
        let one = async |i: usize| {
            tokio::time::sleep(Duration::from_secs(i as u64)).await;
            let turn = engines[i % 2].turn(Path::new(["/task", "/task/sub"][i % 2]), &small()).await;
            order.lock().unwrap().push((i, turn.as_ref().err().cloned()));
            tokio::time::sleep(Duration::from_secs(600)).await;
            drop(turn);
        };
        tokio::join!(one(0), one(1), one(2), one(3));
        assert_eq!(*order.lock().unwrap(), [(0, None), (1, None), (2, None), (3, None)]);
        // Another folder waits for nobody, and nobody waits longer since others gave up before.
        let _stuck = engines[0].turn(Path::new("/task"), &small()).await.unwrap();
        engines[1].turn(Path::new("/other"), &small()).await.unwrap();
        let start = tokio::time::Instant::now();
        let small = small();
        let (a, b) = tokio::join!(engines[0].turn(Path::new("/task"), &small), engines[1].turn(Path::new("/task"), &small));
        assert!(a.is_err() && b.is_err() && start.elapsed() < TURN + Duration::from_secs(5), "{:?}", start.elapsed());
    }

    /// The runtime of the test has one thread, so what others see in the middle of it shows that they need not wait.
    #[tokio::test]
    async fn looking_after_ended_programs_stops_nobody_else() {
        let dir = tempfile::tempdir().unwrap();
        let (own, task) = (dir.path().join("own"), dir.path().canonicalize().unwrap().join("task"));
        let engine = engine(&own);
        std::fs::create_dir(&task).unwrap();
        let begun = serde_json::json!({"folder": task, "kept": [], "closed": [], "shut": [], "aside": [], "links": [], "container": "c",
            "until": SystemTime::now()});
        for i in 0..40 {
            std::fs::write(own.join(format!("begun/12-ab.{i}")), begun.to_string()).unwrap();
        }
        std::fs::write(own.join("busy/12-ab.1"), serde_json::json!({"folder": task, "memory_mb": 1, "processors": 0.1}).to_string()).unwrap();
        let count = |of: &str| std::fs::read_dir(own.join(of)).unwrap().count();
        let others = async {
            let mut seen = 0;
            while count("begun") > 0 {
                engine.turn(Path::new("/other"), &small()).await.unwrap();
                // Nobody gets the folder itself before all was done.
                if count("told") > 0 && count("begun") > 0 {
                    assert!(own.join("busy/12-ab.1").exists());
                    seen += 1;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            seen
        };
        let ((), (), seen) = tokio::join!(engine.sweep(), engine.sweep(), others);
        assert!(seen > 0, "all others stood still");
        engine.turn(&task, &small()).await.unwrap();
        engine.told(None, |all| assert!(all.len() == 40 && all[0].1.contains("cut off"), "{all:?}"));
        assert_eq!(["begun", "busy"].map(count), [0, 0]);
    }
}
