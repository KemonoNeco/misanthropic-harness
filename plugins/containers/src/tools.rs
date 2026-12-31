//! The tools of a worker. Each opens files only through a program inside the container. What is worked out here is only which path
//! a call means, for the guard, and what is done with the text that came out.

use crate::engine::{inside, Ran};
use crate::folder::{is_aside, INSIDE};
use crate::room::{Done, Inner, Need};
use crate::{EDIT, GLOB, GREP, READ, RUN, WRITE};
use futures::future::BoxFuture;
use globset::GlobBuilder;
use misan_gate::XTool;
use misan_harness::guard::{stamp, Job};
use misan_harness::plugin::Registry;
use misan_harness::settings::Paths;
use misan_harness::tools::{args, cut, files, picture, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The largest file for the tools for files.
const LARGEST: usize = 16 << 20;
const LINES: usize = 2000;
const LINE_BYTES: usize = 2000;
const TOTAL_BYTES: usize = 100_000;
const FILES: usize = 100;
const MATCHES: usize = 250;
/// Bytes shown of a line that Grep found.
const FOUND_BYTES: usize = 500;
/// The time that a command gets unless the call names another one, and the most, in seconds.
pub const SECONDS: (u64, u64) = (120, 600);
/// Kept from the start and from the end of what a command says.
pub const SAID: (usize, usize) = (15_000, 15_000);
/// Folders with what programs made, which a search only looks into when it is told to.
const MADE: &[&str] = &["node_modules", "target", ".venv", "__pycache__"];

/// How a script in the container says what is wrong with a path. Others are errors of the programs that it uses.
const NOT_THERE: i32 = 40;
const IS_FOLDER: i32 = 41;
const NO_FILE: i32 = 42;
const NO_RIGHT: i32 = 43;
const CUT_OFF: i32 = 44;
const WRONG_PATTERN: i32 = 45;

const LOAD: &str = "[ -e \"$1\" ] || exit 40; [ -d \"$1\" ] && exit 41; [ -f \"$1\" ] || exit 42; exec head -c \"$2\" \"$1\"";
/// The new text is written beside the file first, so that a failure never leaves half of it. A file with several names is written
/// into, so that it stays one file.
const SAVE: &str = "d=${1%/*}; mkdir -p \"$d\" || exit 1; [ -d \"$1\" ] && exit 41; \
    if [ -e \"$1\" ]; then [ -f \"$1\" ] || exit 42; [ -w \"$1\" ] || exit 43; fi; \
    t=\"$d/.misan-$2.tmp\"; trap 'rm -f \"$t\"' EXIT; cat >\"$t\" || exit 1; [ \"$(wc -c <\"$t\")\" -eq \"$3\" ] || exit 44; \
    if [ -e \"$1\" ]; then chmod \"$(stat -c %a \"$1\")\" \"$t\" || exit 1; \
    [ \"$(stat -c %h \"$1\")\" -gt 1 ] && { cat \"$t\" >\"$1\"; exit; }; fi; mv -f \"$t\" \"$1\"";
const LIST: &str = "[ -e \"$1\" ] || exit 40; if [ -f \"$1\" ]; then printf '%s\\0' \"$1\"; else p=$1; shift; find \"$p\" -name .git -prune -o -type f \"$@\" -print0; fi";
/// What a search looks into, and what it leaves out: a file of several GB takes minutes.
const SMALL: [&str; 2] = ["-size", "-65536k"];
const LARGE: [&str; 2] = ["-size", "+65535k"];

/// Registers the tools. Those that change something are for the worker alone: an agent that it starts to look around must not have
/// them, and nothing here tells which kind an agent is.
pub fn add(to: &mut Registry, room: Arc<Inner>, only_commands: bool) {
    let tool = |which| ToolIn::new(which, &room);
    if !only_commands {
        to.tool(Like(tool(Which::Read), XTool::Read));
        to.tool(tool(Which::Glob));
        to.tool(tool(Which::Grep));
        to.main_tool(Like(tool(Which::Write), XTool::Write));
        to.main_tool(Like(tool(Which::Edit), XTool::Edit));
    }
    // Without a network it is held in the folder. Else it is a command like others, so that a no to it is remembered as for those.
    if room.way.network {
        to.main_tool(Like(tool(Which::Run), XTool::Bash));
    } else {
        to.main_tool(tool(Which::Run));
    }
}

/// A tool that the rule check takes for one of the usual ones, so that the proven rules for that hold, such as that a file has to be
/// read before it is changed.
struct Like(ToolIn, XTool);

impl Tool for Like {
    fn spec(&self) -> &Spec {
        self.0.spec()
    }
    fn kind(&self) -> XTool {
        self.1
    }
    fn parallel(&self) -> bool {
        self.0.parallel()
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        self.0.plan(input, project)
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        self.0.run(job)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Which {
    Read,
    Write,
    Edit,
    Glob,
    Grep,
    Run,
}

struct ToolIn {
    which: Which,
    spec: Spec,
    room: Arc<Inner>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    file_path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    file_path: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GlobArgs {
    pattern: String,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrepArgs {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(default)]
    ignore_case: bool,
    #[serde(default)]
    files_only: bool,
    context: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunArgs {
    command: String,
    seconds: Option<u64>,
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

impl ToolIn {
    fn new(which: Which, room: &Arc<Inner>) -> ToolIn {
        let path = json!({"type": "string", "description": format!("Relative to the task folder, or below {INSIDE}")});
        let place = json!({"type": "string", "description": "Folder or file to search. Default: the task folder"});
        let spec = match which {
            Which::Read => Spec::new(
                READ,
                "Reads a text file or picture (png, jpg, gif, webp) in the container. Lines come back numbered from 1, up to 2000 at a time.",
                schema(json!({"file_path": path, "offset": {"type": "integer", "description": "Line to start from"},
                    "limit": {"type": "integer", "description": "Number of lines"}}), &["file_path"]),
            ),
            Which::Write => Spec::new(
                WRITE,
                format!("Creates a text file in the container, or replaces all of it. An existing file must have been read first. To change part of a file, use {EDIT}."),
                schema(json!({"file_path": path, "content": {"type": "string"}}), &["file_path", "content"]),
            ),
            Which::Edit => Spec::new(
                EDIT,
                format!("Replaces exact text in a file in the container that was read. old_string must match the file exactly, without the line \
                         numbers from {READ}, and occur once unless replace_all is true."),
                schema(json!({"file_path": path, "old_string": {"type": "string"}, "new_string": {"type": "string"},
                    "replace_all": {"type": "boolean"}}), &["file_path", "old_string", "new_string"]),
            ),
            Which::Glob => Spec::new(
                GLOB,
                format!("Finds files in the container by name pattern, such as **/*.rs. Up to {FILES}. Leaves out .git, and {} unless path names it.", MADE.join(", ")),
                schema(json!({"pattern": {"type": "string"}, "path": place}), &["pattern"]),
            ),
            Which::Grep => Spec::new(
                GREP,
                format!("Searches the text of files in the container for an extended regular expression, as grep -E takes it. Up to {MATCHES} \
                         lines. Leaves out .git, and {} unless path names it.", MADE.join(", ")),
                schema(json!({"pattern": {"type": "string"}, "path": place, "glob": {"type": "string", "description": "Only files with such names, as *.rs"},
                    "ignore_case": {"type": "boolean"}, "files_only": {"type": "boolean", "description": "Only the names of the files"},
                    "context": {"type": "integer", "minimum": 0, "maximum": 20, "description": "Lines to show around each match"}}), &["pattern"]),
            ),
            Which::Run => {
                let shell = if room.engine.has_bash.load(std::sync::atomic::Ordering::Relaxed) { "Bash" } else { "sh" };
                let network = if room.way.network { "It has a network." } else { "It has no network." };
                Spec::new(
                    RUN,
                    format!("Runs a command with {shell} in the container, in the task folder. {network} Each call starts afresh: folder changes and \
                             variables don't carry over, and what it leaves running is stopped. Only the task folder and /tmp can be written to, and \
                             /tmp is gone with the container."),
                    schema(json!({"command": {"type": "string"}, "seconds": {"type": "integer", "description":
                        format!("How long it may take, {} at most. {} if not given", SECONDS.1, SECONDS.0)}}), &["command"]),
                )
            }
        };
        ToolIn { which, spec, room: room.clone() }
    }
}

/// The path of this computer that a call means, so that the guard and the user see where it is.
fn named(project: &Path, text: &str) -> Result<Paths, String> {
    let text = match text.strip_prefix(INSIDE) {
        Some("") => ".",
        Some(rest) if rest.starts_with('/') => match rest.trim_start_matches('/') {
            "" => ".",
            rest => rest,
        },
        _ => text,
    };
    if text.contains('\0') {
        return Err("A path can't hold a character with the number 0.".into());
    }
    let paths = Paths::of(project, [text])?;
    // Also where a link leads there. Inside, it leads to something else or nowhere.
    match paths.real().iter().all(|p| p.starts_with(project)) {
        true => Ok(paths),
        false => Err(format!("{text} leads out of the task folder, which is all that the container has.")),
    }
}

impl Tool for ToolIn {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn parallel(&self) -> bool {
        matches!(self.which, Which::Read | Which::Glob | Which::Grep)
    }

    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let name = &self.spec.name;
        let searches = |path: Option<String>| Ok(Access::Read(named(project, path.as_deref().unwrap_or("."))?).into());
        match self.which {
            Which::Read => Ok(Access::Read(named(project, &args::<ReadArgs>(name, input)?.file_path)?).into()),
            Which::Write => {
                let a: WriteArgs = args(name, input)?;
                Ok(Plan { writes: Some(a.content), ..Access::Change(named(project, &a.file_path)?).into() })
            }
            Which::Edit => {
                let a: EditArgs = args(name, input)?;
                if a.old_string.is_empty() {
                    return Err(format!("old_string is empty. To create a file, use {WRITE}."));
                }
                let no_change = a.old_string == a.new_string;
                let access = Access::Change(named(project, &a.file_path)?);
                Ok(Plan { no_change, writes: Some(a.new_string), replaces: Some(a.old_string), ..access.into() })
            }
            Which::Glob => {
                let a: GlobArgs = args(name, input)?;
                let _fits = pattern(&a.pattern)?;
                searches(a.path)
            }
            Which::Grep => {
                let a: GrepArgs = args(name, input)?;
                a.glob.as_deref().map(pattern).transpose()?;
                if a.pattern.is_empty() || a.pattern.contains(['\n', '\0']) || a.pattern.len() > 10_000 {
                    return Err("The pattern has to be one line of text, up to 10000 characters.".into());
                }
                searches(a.path)
            }
            Which::Run => {
                let a: RunArgs = args(name, input)?;
                if a.command.trim().is_empty() || a.command.contains('\0') {
                    return Err("command is empty, or holds a character with the number 0.".into());
                }
                if !(1..=SECONDS.1).contains(&a.seconds.unwrap_or(SECONDS.0)) {
                    return Err(format!("A command gets between 1 and {} seconds.", SECONDS.1));
                }
                if self.room.way.network {
                    // It can reach others now, so it is a command like any other for the guard, and what it names may leave.
                    let sends = Some(a.command.clone());
                    let timeout_ms = Some(a.seconds.unwrap_or(SECONDS.0) * 1000);
                    return Ok(Plan { sends, timeout_ms, says: Some("It runs in a container with a network.".into()), ..Access::Shell(a.command).into() });
                }
                Ok(Access::Within(Paths::project(project)).into())
            }
        }
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (which, room) = (self.which, self.room.clone());
        Box::pin(async move {
            let done = match which {
                Which::Read => read(&room, &job).await,
                Which::Write => write(&room, &job).await,
                Which::Edit => edit(&room, &job).await,
                Which::Glob => glob(&room, &job).await,
                Which::Grep => grep(&room, &job).await,
                Which::Run => run(&room, &job).await,
            };
            done.unwrap_or_else(Output::error)
        })
    }
}

/// What is wrong, for a script that failed.
fn why(ran: Ran, shown: &str) -> String {
    match ran.code {
        Some(NOT_THERE) => format!("{shown} does not exist."),
        Some(IS_FOLDER) => format!("{shown} is a folder. Use {GLOB} to list files."),
        Some(NO_FILE) => format!("{shown} is a pipe, device or socket, not a file."),
        Some(NO_RIGHT) => format!("{shown} can only be read."),
        Some(CUT_OFF) => format!("{shown} was not written, since its text did not come through as a whole."),
        Some(WRONG_PATTERN) => format!("grep does not take this pattern: {}", ran.err.text().trim()),
        code => format!("{shown}: {} (exit code {})", ran.err.text().trim(), code.unwrap_or(-1)),
    }
}

/// Where a path of the call is inside, after the settings as they are now were asked. The rule of the plugin did that already, but
/// other plugins can have closed more since.
fn place(job: &Job, changes: bool) -> Result<(String, String), String> {
    let (path, settings) = (&job.paths()[0], job.settings());
    let to = inside(settings.project(), path)?;
    let shown = to.strip_prefix(INSIDE).unwrap_or(&to).trim_start_matches('/').to_string();
    if settings.stays_closed(path) || is_aside(path) || (changes && settings.stays_as_it_is(path)) {
        return Err(format!("Only the user may open or change {shown}, so it was left alone."));
    }
    Ok((to, if shown.is_empty() { ".".into() } else { shown }))
}

async fn load(held: &crate::room::Holds<'_>, job: &Job, to: &str, shown: &str) -> Result<Vec<u8>, String> {
    if held.hides(&job.paths()[0]) {
        return Err(format!("{shown} is closed here: it holds keys, has a second name that a rule closes, is a socket or pipe, or lies in a folder that can't be listed."));
    }
    let ran = held.run(LOAD, &[to, &(LARGEST + 1).to_string()], &[]).await?;
    if ran.code != Some(0) {
        return Err(why(ran, shown));
    }
    let bytes = ran.out.bytes();
    match bytes.len() > LARGEST {
        true => Err(format!("{shown} is larger than {} MB. Use {GREP}, or a command that shows a part.", LARGEST >> 20)),
        false => Ok(bytes),
    }
}

fn text(bytes: Vec<u8>, shown: &str) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|_| format!("{shown} is not text in UTF-8. Use a command."))
}

async fn save(held: &crate::room::Holds<'_>, job: &Job, to: &str, shown: &str, new: &str, said: String) -> Result<Output, String> {
    if new.len() > LARGEST {
        return Err(format!("Nothing was written: the file would be larger than {} MB.", LARGEST >> 20));
    }
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = format!("{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let ran = held.run(SAVE, &[to, &n, &new.len().to_string()], new.as_bytes()).await?;
    if ran.code != Some(0) {
        return Err(why(ran, shown));
    }
    Ok(Output { wrote: vec![(job.paths()[0].clone(), stamp(new.as_bytes()))], ..Output::ok(said) })
}

async fn read(room: &Inner, job: &Job) -> Result<Output, String> {
    let a: ReadArgs = args(READ, job.input())?;
    let (to, shown) = place(job, false)?;
    let bytes = load(&room.reads(&job.shared_settings(), Need::OneFile).await?, job, &to, &shown).await?;
    let read = vec![(job.paths()[0].clone(), stamp(&bytes))];
    if let Some(format) = picture::format(&bytes) {
        let (image, said) = picture::show(&bytes, format)?;
        return Ok(Output { read, images: vec![image], ..Output::ok(said) });
    }
    let (text, count) = match files::damaged(&bytes) {
        Some((text, count)) => (text, Some(count)),
        None => (text(bytes, &shown)?, None),
    };
    let (start, limit) = (a.offset.unwrap_or(1).max(1), a.limit.unwrap_or(LINES).min(LINES));
    let mut out = count.map(files::says_damaged).unwrap_or_default();
    let mut lines = text.lines().enumerate().skip(start - 1).peekable();
    let mut count = 0;
    while let Some((i, line)) = lines.next_if(|_| count < limit && out.len() < TOTAL_BYTES) {
        let short = cut(line, LINE_BYTES);
        let _ = writeln!(out, "{}\t{short}{}", i + 1, if short.len() < line.len() { " [line cut]" } else { "" });
        count += 1;
    }
    if let Some((i, _)) = lines.peek() {
        let _ = writeln!(out, "[More lines follow. Go on from offset {}.]", i + 1);
    } else if text.is_empty() {
        out.push_str("[The file is empty.]");
    } else if count == 0 {
        let _ = write!(out, "[The file has only {} lines.]", text.lines().count());
    }
    Ok(Output { read, ..Output::ok(out) })
}

const CHANGED: &str = "The file changed just now, so nothing was written. Read it again first.";

async fn write(room: &Inner, job: &Job) -> Result<Output, String> {
    let a: WriteArgs = args(WRITE, job.input())?;
    let (to, shown) = place(job, true)?;
    let held = room.changes(&job.shared_settings()).await?;
    if held.hides(&job.paths()[0]) {
        return Err(format!("{shown} is closed here, so it was left alone."));
    }
    let ran = held.run(LOAD, &[&to, &(LARGEST + 1).to_string()], &[]).await?;
    let now = match ran.code {
        Some(0) => Some(stamp(&ran.out.bytes())),
        Some(NOT_THERE) => None,
        _ => return Err(why(ran, &shown)),
    };
    // One that is gone may be made again.
    if now.is_some() && now != job.seen() {
        return Err(CHANGED.into());
    }
    save(&held, job, &to, &shown, &a.content, format!("Wrote {shown}.")).await
}

async fn edit(room: &Inner, job: &Job) -> Result<Output, String> {
    let a: EditArgs = args(EDIT, job.input())?;
    let (to, shown) = place(job, true)?;
    let held = room.changes(&job.shared_settings()).await?;
    let bytes = load(&held, job, &to, &shown).await?;
    if Some(stamp(&bytes)) != job.seen() {
        return Err(CHANGED.into());
    }
    let text = text(bytes, &shown)?;
    let new = replaced(&text, a.old_string, a.new_string, a.replace_all)?;
    save(&held, job, &to, &shown, &new.0, format!("Replaced {} in {shown}.", new.1)).await
}

/// The text after the edit, and how often something was replaced.
fn replaced(text: &str, mut old: String, mut new: String, all: bool) -> Result<(String, usize), String> {
    // Models write plain line ends. Match the file's own.
    if text.contains("\r\n") && !text.contains(&old) || !text.is_empty() && text.matches('\n').count() == text.matches("\r\n").count() && text.contains('\n') {
        old = old.replace("\r\n", "\n").replace('\n', "\r\n");
        new = new.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    if old == new {
        return Err("old_string and new_string differ only in line ends, which stay as the file has them.".into());
    }
    let count = text.matches(&old).count();
    if count == 0 {
        return Err("old_string was not found in the file.".into());
    }
    // Matches that overlap are counted as one.
    if !all && (count > 1 || text.find(&old) != text.rfind(&old)) {
        return Err(format!("old_string has more than one match ({count}). Add surrounding text to pick one, or set replace_all."));
    }
    if (text.len() - count * old.len()).saturating_add(count.saturating_mul(new.len())) > LARGEST {
        return Err(format!("Nothing was replaced: the file would be larger than {} MB.", LARGEST >> 20));
    }
    Ok((text.replace(&old, &new), count))
}

/// `*.rs` finds files in any folder. A pattern with a slash is for the whole path below the folder that is searched.
fn pattern(text: &str) -> Result<impl Fn(&str) -> bool, String> {
    let plain = text.trim_start_matches("./");
    let whole = plain.contains('/');
    let glob = GlobBuilder::new(plain).literal_separator(true).build().map_err(|e| format!("Wrong glob pattern: {e}."))?;
    let matcher = glob.compile_matcher();
    Ok(move |path: &str| matcher.is_match(path) || (!whole && path.rsplit('/').next().is_some_and(|n| matcher.is_match(n))))
}

/// The files below a folder, from there, and what is to be said about others. They are listed inside.
async fn list(held: &crate::room::Holds<'_>, to: &str, shown: &str, only: &[&str], fits: impl Fn(&str) -> bool) -> Result<(Vec<String>, String), String> {
    let ran = held.run(LIST, &[&[to], only].concat(), &[]).await?;
    if matches!(ran.code, Some(NOT_THERE)) {
        return Err(why(ran, shown));
    }
    let mut more = String::new();
    // A folder that can't be opened makes it fail, but the rest is there.
    if ran.code != Some(0) {
        let _ = writeln!(more, "[Not all could be looked at: {}]", cut(ran.err.text().trim(), FOUND_BYTES));
    }
    if ran.out.dropped > 0 {
        more += "[There are too many files to list all of them. Use a narrower path.]\n";
    }
    let below = format!("{}/", to.trim_end_matches('/'));
    let (mut found, mut made, mut odd) = (vec![], 0, 0);
    for name in ran.out.bytes().split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let Ok(name) = std::str::from_utf8(name) else {
            odd += 1;
            continue;
        };
        let rest = name.strip_prefix(&below).unwrap_or(name);
        let mut folders = rest.split('/').rev().skip(1);
        if name != to && folders.any(|p| MADE.contains(&p)) {
            made += 1;
        } else if fits(rest) || (name == to && fits(name.rsplit('/').next().unwrap_or(name))) {
            found.push(name.to_string());
        }
    }
    found.sort();
    if made > 0 {
        let _ = writeln!(more, "[{made} files in folders such as {} left out. To look there, name the folder as path.]", MADE.join(", "));
    }
    if odd > 0 {
        let _ = writeln!(more, "[{odd} files left out, since their names are not text.]");
    }
    Ok((found, more))
}

fn from_task(path: &str) -> &str {
    path.strip_prefix(INSIDE).map_or(path, |p| p.trim_start_matches('/'))
}

async fn glob(room: &Inner, job: &Job) -> Result<Output, String> {
    let a: GlobArgs = args(GLOB, job.input())?;
    let (to, shown) = place(job, false)?;
    let held = room.reads(&job.shared_settings(), Need::AllFiles).await?;
    let (found, more) = list(&held, &to, &shown, &[], pattern(&a.pattern)?).await?;
    let mut out: String = found.iter().take(FILES).map(|p| format!("{}\n", from_task(p))).collect();
    if found.is_empty() {
        out += "No files found.\n";
    } else if found.len() > FILES {
        let _ = writeln!(out, "[{} more files. Use a narrower pattern.]", found.len() - FILES);
    }
    Ok(Output::ok(out + &more))
}

async fn grep(room: &Inner, job: &Job) -> Result<Output, String> {
    // Files that can't be opened are told apart by what grep writes about them.
    const SCRIPT: &str = "echo | grep -E -e \"$1\" >/dev/null; [ $? -le 1 ] || exit 45; p=$1; shift; \
        cd /work && xargs -0 grep -E \"$@\" -e \"$p\" /dev/null --";
    let a: GrepArgs = args(GREP, job.input())?;
    let (to, shown) = place(job, false)?;
    let held = room.reads(&job.shared_settings(), Need::AllFiles).await?;
    let fits = a.glob.as_deref().map(pattern).transpose()?;
    let fits = |p: &str| fits.as_ref().is_none_or(|f| f(p));
    let (files, mut more) = list(&held, &to, &shown, &SMALL, fits).await?;
    // One that the call names is searched, whatever its size.
    let (large, _) = list(&held, &to, &shown, &LARGE, fits).await?;
    if files != large && !large.is_empty() {
        let _ = writeln!(more, "[Left out, since they are larger than 64 MB: {}]", cut(&large.join(", "), FOUND_BYTES));
    }
    if files.is_empty() {
        return Ok(Output::ok(format!("No files to search.\n{more}")));
    }
    let context = a.context.unwrap_or(0).min(20).to_string();
    let mut options = vec![if a.files_only { "-l" } else { "-nH" }];
    options.extend(a.ignore_case.then_some("-i"));
    if a.context.is_some() && !a.files_only {
        options.extend(["-C", &context]);
    }
    let names: Vec<u8> = files.iter().flat_map(|f| format!("./{}\0", from_task(f)).into_bytes()).collect();
    let ran = held.run(SCRIPT, &[&[&*a.pattern], &options[..]].concat(), &names).await?;
    if matches!(ran.code, Some(WRONG_PATTERN)) {
        return Err(why(ran, &shown));
    }
    let errors = ran.err.text();
    if !errors.trim().is_empty() {
        let _ = writeln!(more, "[{}]", cut(errors.trim(), FOUND_BYTES));
    }
    let too_much = ran.out.dropped > 0;
    let said = ran.out.bytes();
    let said = String::from_utf8_lossy(&said);
    let count = said.lines().count();
    let mut out = String::new();
    for line in said.lines().take(MATCHES) {
        let line = line.strip_prefix("./").unwrap_or(line);
        let short = cut(line, FOUND_BYTES);
        let _ = writeln!(out, "{short}{}", if short.len() < line.len() { " [line cut]" } else { "" });
    }
    if count == 0 {
        out += "No matches.\n";
    } else if count > MATCHES || too_much {
        let _ = writeln!(out, "[{} more lines{}. Use a narrower pattern or path.]", count - MATCHES.min(count), if too_much { " and others" } else { "" });
    }
    Ok(Output::ok(out + &more))
}

async fn run(room: &Inner, job: &Job) -> Result<Output, String> {
    let a: RunArgs = args(RUN, job.input())?;
    let seconds = a.seconds.unwrap_or(SECONDS.0);
    let done = room.command(&job.shared_settings(), &a.command, Duration::from_secs(seconds), SAID, None).await?;
    Ok(shown(done, seconds))
}

/// What a command did, for the model.
pub fn shown(done: Done, seconds: u64) -> Output {
    let (code, mut text, errors) = (done.ran.code, done.ran.out.text(), done.ran.err.text());
    if !text.is_empty() && !text.ends_with('\n') && !errors.is_empty() {
        text.push('\n');
    }
    text += &errors;
    let said = if text.trim().is_empty() { "[No output]" } else { text.trim_end() };
    match code {
        Some(0) => Output::ok(format!("{said}{}", done.more)),
        Some(code) => Output::error(format!("Exit code {code}\n{said}{}", done.more)),
        None => Output::error(format!("Stopped after {seconds} seconds, with its container, so what was in /tmp is gone.\n{said}{}", done.more)),
    }
}
