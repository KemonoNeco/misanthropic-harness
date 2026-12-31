use super::notebook::Notebook;
use super::*;
use crate::guard::stamp;
use crate::settings::display;
use serde::Deserialize;
use serde_json::json;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::sync::MutexGuard;

const LINES: usize = 2000;
const LINE_BYTES: usize = 2000;
const TOTAL_BYTES: usize = 100_000;
/// The same when the model asked for a large part.
const LARGE_BYTES: usize = 500_000;

/// Larger files are for other tools. Text of this size is far more than a model can hold.
const LARGEST: u64 = 64 * 1024 * 1024;

/// Held from reading a file to writing it, so that two agents can't both change the same old text and lose one change.
pub(super) fn changing() -> MutexGuard<'static, ()> {
    static CHANGING: Mutex<()> = Mutex::new(());
    CHANGING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The mark that some programs on Windows put before UTF-8 text.
const MARK: char = '\u{feff}';

/// For a file that can't be shown. Without this the model would try Write, which wants it read first.
const REPLACE: &str = "Write can't replace a file that can't be read; remove it with a command first.";

pub(super) fn one(project: &Path, path: &str) -> Result<Paths, String> {
    Paths::of(project, [path])
}

/// Why this path is not opened at all: opening a named pipe waits until somebody writes to it, and a device may never
/// end.
pub(super) fn special(path: &Path) -> Option<String> {
    let is = cfg!(unix) && std::fs::metadata(path).is_ok_and(|m| !m.is_file() && !m.is_dir());
    is.then(|| format!("{} is a pipe, device or socket, not a file.", display(path)))
}

/// The first bytes of a file that is read without a call, or nothing if there is none. Anyone who can write to a project can put a link
/// to a device there, which never ends, or a pipe, which waits for ever.
pub(crate) fn start(path: &Path, most: u64) -> io::Result<Option<Vec<u8>>> {
    match std::fs::metadata(path) {
        Ok(m) if !m.is_file() => return Err(io::Error::new(io::ErrorKind::InvalidInput, "it is no file")),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(most).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// The text of such a file, also in UTF-16 and if its end was cut off. What is no text becomes a sign for that.
pub(crate) fn lossy(bytes: &[u8]) -> String {
    let text = match utf16(bytes) {
        None => String::from_utf8_lossy(bytes).into_owned(),
        Some(big) => String::from_utf16_lossy(&units(bytes, big)),
    };
    text.strip_prefix(MARK).map(String::from).unwrap_or(text)
}

/// A text with some damage in it, such as a letter in an older encoding, with a sign in the place of each such letter, and how many there
/// are. Nothing for a good text, and for what is no text at all.
pub fn damaged(bytes: &[u8]) -> Option<(String, usize)> {
    let is_good = match utf16(bytes) {
        None => std::str::from_utf8(bytes).is_ok(),
        Some(big) => bytes.len().is_multiple_of(2) && String::from_utf16(&units(bytes, big)).is_ok(),
    };
    let text = if is_good { return None } else { lossy(bytes) };
    let (count, all) = (text.matches(char::REPLACEMENT_CHARACTER).count().max(1), text.chars().count());
    let is_text = !text.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\u{c}'));
    (is_text && count * 4 <= all).then_some((text, count))
}

/// What the agent reads above such a text.
pub fn says_damaged(count: usize) -> String {
    let (letters, are) = if count == 1 { ("1 letter", "is") } else { (&*format!("{count} letters"), "are") };
    format!("[{letters} of this file {are} damaged or in another encoding, and stand here as \u{fffd}.]\n")
}

/// How much of a file Read can show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shown {
    All,
    /// It is too large, or a line is too long.
    Part,
    /// It is neither text nor a picture or PDF.
    Nothing,
}

/// Says nothing about one that can't be looked at.
pub fn shown(path: &Path) -> Option<Shown> {
    if special(path).is_some() {
        return None;
    }
    let Some(bytes) = bytes(path).ok()? else { return Some(Shown::Part) };
    if picture::format(&bytes).is_some() || pdf::is_one(&bytes) || notebook::is_one(path) {
        return Some(Shown::All);
    }
    let text = damaged(&bytes).map(|(text, _)| text).or_else(|| as_text(path, bytes).ok());
    Some(match text {
        None => Shown::Nothing,
        Some(t) if t.lines().any(|l| l.len() > LINE_BYTES) => Shown::Part,
        Some(_) => Shown::All,
    })
}

/// Why a change to a file must not be saved: another agent may have written it since this call was allowed.
pub(super) fn changed(job: &Job, path: &Path) -> Option<Output> {
    let changed = path.is_file() && job.seen() != bytes(path).ok().flatten().map(|b| stamp(&b));
    changed.then(|| Output::error("The file changed just now, so nothing was written. Read it again first."))
}

/// Reads a file, but never more than the largest size, whatever the system says its size is.
fn bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(LARGEST + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= LARGEST).then_some(bytes))
}

fn load_bytes(path: &Path) -> Result<Vec<u8>, String> {
    if let Some(why) = special(path) {
        return Err(why);
    }
    Err(match bytes(path) {
        Ok(Some(b)) => return Ok(b),
        Ok(None) => format!("{} is too large. Use Grep, or a command that shows a part. {REPLACE}", display(path)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => format!("{} does not exist.", display(path)),
        Err(_) if path.is_dir() => format!("{} is a folder. Use Glob to list files.", display(path)),
        Err(e) => format!("Can't read {}: {e}.", display(path)),
    })
}

/// Whether a file starts with the mark of UTF-16, and if so whether the high byte comes first. Windows PowerShell
/// writes such files.
fn utf16(start: &[u8]) -> Option<bool> {
    match start {
        [0xff, 0xfe, ..] => Some(false),
        [0xfe, 0xff, ..] => Some(true),
        _ => None,
    }
}

/// What comes after the mark of UTF-16.
fn units(bytes: &[u8], big: bool) -> Vec<u16> {
    let unit = if big { u16::from_be_bytes } else { u16::from_le_bytes };
    bytes[2..].as_chunks::<2>().0.iter().map(|p| unit(*p)).collect()
}

fn as_text(path: &Path, bytes: Vec<u8>) -> Result<String, String> {
    if damaged(&bytes).is_some() {
        return Err(format!("{} has letters that are damaged or in another encoding, and would be lost. Use a command to change it.", display(path)));
    }
    let text = match utf16(&bytes) {
        // The mark can't be seen, so the model gets the text without it. Saving puts it back.
        None => String::from_utf8(bytes).ok().map(|t| t.strip_prefix(MARK).map(String::from).unwrap_or(t)),
        Some(big) => String::from_utf16(&units(&bytes, big)).ok().filter(|_| bytes.len().is_multiple_of(2)),
    };
    text.ok_or_else(|| format!("{} is not text. {REPLACE}", display(path)))
}

pub(super) fn load(path: &Path) -> Result<String, String> {
    as_text(path, load_bytes(path)?)
}

/// The bytes for a text. A file that is UTF-16 stays so, and one with a mark keeps it.
fn encoded(path: &Path, text: &str) -> Vec<u8> {
    let mut start = Vec::new();
    // A new file has no start, and is UTF-8.
    let _ = File::open(path).and_then(|f| f.take(3).read_to_end(&mut start));
    let bare = text.strip_prefix(MARK).unwrap_or(text);
    let Some(big) = utf16(&start) else {
        let marked = start == MARK.to_string().as_bytes();
        return if marked { format!("{MARK}{bare}").into_bytes() } else { text.into() };
    };
    let unit = if big { u16::to_be_bytes } else { u16::to_le_bytes };
    std::iter::once(0xfeff).chain(bare.encode_utf16()).flat_map(unit).collect()
}

/// Whether the file has other names, which would keep the old text if a new file took its place.
fn is_linked(path: &Path) -> bool {
    #[cfg(unix)]
    return std::fs::metadata(path).is_ok_and(|m| std::os::unix::fs::MetadataExt::nlink(&m) > 1);
    // Windows writes into every file that is there.
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// A new file is written beside its place and then moved there, so that a failure never leaves half a file. So is an
/// existing one, except on Windows, where the new file would lose the old one's access rights, and where the file has
/// other names or is mounted by itself.
fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if path.is_file() {
        if cfg!(windows) || is_linked(path) {
            return overwrite(path, bytes);
        }
        // Moving a file there would also replace one that may not be written. A running program may be replaced.
        match OpenOptions::new().write(true).open(path) {
            Err(e) if e.kind() != io::ErrorKind::ExecutableFileBusy => return Err(e),
            _ => {}
        }
    }
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = dir.join(format!(".misan-{}-{n}.tmp", std::process::id()));
    let done = (|| {
        let old = std::fs::metadata(path).ok();
        let mut new = OpenOptions::new();
        new.write(true).create_new(true);
        // Nobody else may open it before it has the rights of the old one.
        #[cfg(unix)]
        if old.is_some() {
            std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
        }
        let mut f = new.open(&temp)?;
        if let Some(old) = old {
            f.set_permissions(old.permissions())?;
        }
        f.write_all(bytes)?;
        drop(f);
        std::fs::rename(&temp, path)
    })();
    let Err(e) = done else { return Ok(()) };
    let _ = std::fs::remove_file(&temp);
    // What is mounted by itself can't be moved over, and may lie in a folder where nothing can be made.
    let mounted = matches!(e.kind(), io::ErrorKind::ResourceBusy | io::ErrorKind::ReadOnlyFilesystem);
    if mounted && path.is_file() { overwrite(path, bytes) } else { Err(e) }
}

/// Writes into the file itself, which keeps its access rights and other names. A copy of the old content waits in the
/// user's temporary folder meanwhile; it stays there if the program or the computer stops in between.
fn overwrite(path: &Path, new: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut old = Vec::new();
    file.read_to_end(&mut old)?;
    let mut copy = tempfile::Builder::new().prefix("misan-old-").tempfile()?;
    copy.write_all(&old)?;
    let Err(e) = fill(&mut file, new) else { return Ok(()) };
    if fill(&mut file, &old).is_ok() {
        return Err(e);
    }
    let (_, kept) = copy.keep()?;
    Err(io::Error::other(format!("{e}. The old content is in {}", display(&kept))))
}

/// Makes this the whole content of an open file.
fn fill(file: &mut File, bytes: &[u8]) -> io::Result<()> {
    let len = bytes.len() as u64;
    // Room is taken first, so that a full disk shows before anything is overwritten.
    if len > file.metadata()?.len() {
        file.set_len(len)?;
    }
    file.rewind()?;
    file.write_all(bytes)?;
    file.set_len(len)
}

pub struct Read(Spec);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    file_path: String,
    offset: Option<usize>,
    limit: Option<usize>,
    pages: Option<String>,
    /// More than the usual limits at once. Claude Code's models send it, but it is not in the schema.
    #[serde(default)]
    allow_large: bool,
}

impl Read {
    pub fn new() -> Read {
        Read(Spec {
            name: "Read".into(),
            description: "Reads a text file, picture (png, jpg, gif, webp), notebook (.ipynb) or the text of a PDF. Lines come back \
                          numbered from 1, up to 2000 at a time."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "Absolute, or relative to the project"},
                    "offset": {"type": "integer", "description": "Line to start from"},
                    "limit": {"type": "integer", "description": "Number of lines"},
                    "pages": {"type": "string", "description": "Of a PDF, such as 3 or 1-5. At most 20"}
                },
                "required": ["file_path"],
                "additionalProperties": false
            }),
        })
    }
}

impl Tool for Read {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn parallel(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: ReadArgs = args("Read", input)?;
        a.pages.as_deref().map_or(Ok(()), pdf::check)?;
        Ok(Access::Read(one(project, &a.file_path)?).into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        blocking(move || {
            let Ok(a) = args::<ReadArgs>("Read", job.input()) else { return Output::error("Wrong arguments.") };
            let path = &job.paths()[0];
            let bytes = match load_bytes(path) {
                Ok(b) => b,
                Err(e) => return Output::error(e),
            };
            let read = vec![(path.clone(), stamp(&bytes))];
            if let Some(format) = picture::format(&bytes) {
                return match picture::show(&bytes, format) {
                    Ok((image, said)) => Output { read, images: vec![image], ..Output::ok(said) },
                    Err(e) => Output::error(format!("{e} {REPLACE}")),
                };
            }
            let is_pdf = pdf::is_one(&bytes);
            if a.pages.is_some() && !is_pdf {
                return Output::error("pages is only for PDF files. Use offset and limit.");
            }
            let damaged = if is_pdf { None } else { damaged(&bytes) };
            let count = damaged.as_ref().map(|(_, count)| *count);
            let content = match damaged {
                Some((text, _)) => Ok(text),
                None if is_pdf => pdf::text(&bytes, a.pages.as_deref()),
                None => as_text(path, bytes),
            };
            let mut text = match content {
                Ok(t) => t,
                Err(e) => return Output::error(e),
            };
            let mut out = String::with_capacity(text.len().min(TOTAL_BYTES) + 1024);
            out += &count.map(says_damaged).unwrap_or_default();
            if notebook::is_one(path) {
                match Notebook::parse(&text).map(|n| n.view()) {
                    Ok(view) => text = view,
                    Err(e) => {
                        let _ = writeln!(out, "[This is not a notebook: {e}. Edit can repair its text.]");
                    }
                }
            }
            let start = a.offset.unwrap_or(1).max(1);
            let (most, room) = if a.allow_large { (usize::MAX, LARGE_BYTES) } else { (LINES, TOTAL_BYTES) };
            let limit = a.limit.unwrap_or(most).min(most);
            let mut lines = text.lines().enumerate().skip(start - 1).peekable();
            let mut shown = 0;
            while let Some((i, line)) = lines.next_if(|_| shown < limit && out.len() < room) {
                let short = cut(line, LINE_BYTES);
                let _ = writeln!(out, "{}\t{short}{}", i + 1, if short.len() < line.len() { " [line cut]" } else { "" });
                shown += 1;
            }
            if let Some((i, _)) = lines.peek() {
                let _ = writeln!(out, "[More lines follow. Go on from offset {}.]", i + 1);
            } else if text.is_empty() {
                out.push_str("[The file is empty.]");
            } else if shown == 0 {
                let _ = write!(out, "[The file has only {} lines.]", text.lines().count());
            }
            Output { read, ..Output::ok(out) }
        })
    }
}

pub struct Write(Spec);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    file_path: String,
    content: String,
}

impl Write {
    pub fn new() -> Write {
        Write(Spec {
            name: "Write".into(),
            description: "Creates a file, or replaces all of it. An existing file must have been read first. \
                          To change part of a file, use Edit."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "Absolute, or relative to the project"},
                    "content": {"type": "string"}
                },
                "required": ["file_path", "content"],
                "additionalProperties": false
            }),
        })
    }
}

pub(super) fn saved(path: &Path, text: &str, said: String) -> Output {
    if let Some(why) = special(path) {
        return Output::error(why);
    }
    let bytes = encoded(path, text);
    match save(path, &bytes) {
        Ok(()) => Output { wrote: vec![(path.to_path_buf(), stamp(&bytes))], ..Output::ok(said) },
        Err(e) => Output::error(format!("Can't write {}: {e}.", display(path))),
    }
}

impl Tool for Write {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: WriteArgs = args("Write", input)?;
        Ok(Plan { writes: Some(a.content), ..Access::Change(one(project, &a.file_path)?).into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        blocking(move || {
            let Ok(a) = args::<WriteArgs>("Write", job.input()) else { return Output::error("Wrong arguments.") };
            let path = &job.paths()[0];
            let _held = changing();
            if let Some(no) = changed(&job, path) {
                return no;
            }
            // Models write plain line ends. A file whose own are all others keeps them, as with Edit.
            let is_other = |old: &str| old.contains('\n') && old.matches('\n').count() == old.matches("\r\n").count();
            if a.content.contains('\n') && !a.content.contains("\r\n") && path.is_file() && load(path).is_ok_and(|old| is_other(&old)) {
                let said = format!("Wrote {}. Its lines still end in CRLF, as before.", display(path));
                return saved(path, &a.content.replace('\n', "\r\n"), said);
            }
            saved(path, &a.content, format!("Wrote {}.", display(path)))
        })
    }
}

pub struct Edit(Spec);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

impl Edit {
    pub fn new() -> Edit {
        Edit(Spec {
            name: "Edit".into(),
            description: "Replaces exact text in a file that was read. old_string must match the file exactly, without \
                          the line numbers from Read, and occur once unless replace_all is true."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "Absolute, or relative to the project"},
                    "old_string": {"type": "string"},
                    "new_string": {"type": "string"},
                    "replace_all": {"type": "boolean"}
                },
                "required": ["file_path", "old_string", "new_string"],
                "additionalProperties": false
            }),
        })
    }
}

impl Tool for Edit {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: EditArgs = args("Edit", input)?;
        if a.old_string.is_empty() {
            return Err("old_string is empty. To create a file, use Write.".into());
        }
        let no_change = a.old_string == a.new_string;
        let (writes, replaces) = (Some(a.new_string), Some(a.old_string));
        Ok(Plan { no_change, writes, replaces, ..Access::Change(one(project, &a.file_path)?).into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        blocking(move || {
            let Ok(a) = args::<EditArgs>("Edit", job.input()) else { return Output::error("Wrong arguments.") };
            let path = &job.paths()[0];
            let _held = changing();
            let text = match load(path) {
                Ok(t) => t,
                Err(e) => return Output::error(e),
            };
            if notebook::is_one(path) && Notebook::parse(&text).is_ok() {
                return Output::error("This is a notebook. Change its cells with NotebookEdit.");
            }
            let (mut old, mut new) = (a.old_string, a.new_string);
            // Models write plain line ends. Match the file's own.
            let all_crlf = text.matches('\n').count() == text.matches("\r\n").count();
            if text.contains("\r\n") && (all_crlf || !text.contains(&old)) {
                old = old.replace("\r\n", "\n").replace('\n', "\r\n");
                new = new.replace("\r\n", "\n").replace('\n', "\r\n");
            } else if !text.contains("\r\n") && text.contains('\n') {
                old = old.replace("\r\n", "\n");
                new = new.replace("\r\n", "\n");
            }
            if old == new {
                return Output::error(
                    "old_string and new_string differ only in line ends, which Edit keeps as the file has them.",
                );
            }
            match text.matches(&old).count() {
                0 => Output::error("old_string was not found in the file."),
                n if n > 1 && !a.replace_all => Output::error(format!(
                    "old_string has {n} matches. Add surrounding text to pick one, or set replace_all."
                )),
                // Matches that overlap are counted as one above.
                1 if !a.replace_all && text.find(&old) != text.rfind(&old) => Output::error(
                    "old_string has more than one match, which overlap. Add surrounding text to pick one.",
                ),
                // Many matches and a long new_string could need more memory than there is.
                n if (text.len() - n * old.len()).saturating_add(n.saturating_mul(new.len())) as u64 > LARGEST => {
                    Output::error(format!("Nothing was replaced: the file would be larger than {} MB.", LARGEST >> 20))
                }
                n => saved(path, &text.replace(&old, &new), format!("Replaced {n} in {}.", display(path))),
            }
        })
    }
}
