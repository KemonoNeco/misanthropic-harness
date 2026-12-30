use super::files::special;
use super::*;
use crate::settings::{display, Settings};
use globset::{GlobBuilder, GlobMatcher};
use grep_matcher::{LineTerminator, Matcher};
use grep_regex::{ErrorKind, RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkContextKind, SinkFinish, SinkMatch};
use ignore::types::{Types, TypesBuilder};
use serde::Deserialize;
use serde_json::json;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

const FILES: usize = 100;
const MATCHES: usize = 250;
const TEXT: usize = 30_000;
/// Bytes shown of one line.
const LINE: usize = 500;
/// What Grep may hold of one file: all of it with multiline, else one line.
const HEAP: usize = 64 * 1024 * 1024;
/// A search that takes longer stops with what it has.
const TIME: Duration = Duration::from_secs(60);
const LATE: &str = "[The search stopped early, after 60 seconds. There may be more. Use a narrower path.]\n";

/// When a search has to end: after its time, or when nobody waits for it any more.
#[derive(Clone)]
struct Until {
    gone: Arc<AtomicBool>,
    end: Instant,
    /// Set once the search was told to end, so that the result can say so.
    cut: Arc<AtomicBool>,
}

impl Until {
    fn over(&self) -> bool {
        let over = self.gone.load(Ordering::Relaxed) || Instant::now() >= self.end;
        if over {
            self.cut.store(true, Ordering::Relaxed);
        }
        over
    }
    fn cut(&self) -> bool {
        self.cut.load(Ordering::Relaxed)
    }
}

/// Sets the flag when the call is dropped.
struct Waiting(Arc<AtomicBool>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Runs a search on a thread of its own, which can't be stopped from outside and so has to look at `Until`.
fn search(time: Duration, run: impl FnOnce(&Until) -> Output + Send + 'static) -> BoxFuture<'static, Output> {
    let gone = Arc::<AtomicBool>::default();
    let waiting = Waiting(gone.clone());
    Box::pin(async move {
        let _waiting = waiting;
        blocking(move || run(&Until { gone, end: Instant::now() + time, cut: Arc::default() })).await
    })
}

/// A file that fails to read once the search has to end. That also ends the search of a file without matches.
struct Watched<'a, R>(R, &'a Until);

impl<R: io::Read> io::Read for Watched<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.1.over() {
            return Err(io::Error::other("the search stopped"));
        }
        self.0.read(buf)
    }
}

fn root(project: &Path, path: &Option<String>) -> Result<Access, String> {
    Ok(Access::Read(match path {
        Some(p) => Paths::of(project, [p.as_str()])?,
        None => Paths::project(project),
    }))
}

fn matcher(pattern: &str) -> Result<GlobMatcher, String> {
    let g = GlobBuilder::new(pattern).literal_separator(true).build();
    Ok(g.map_err(|e| format!("Wrong glob pattern: {e}."))?.compile_matcher())
}

/// A pattern for the files under `root`, which may start with ./ or be a full path to them. Says too whether it has a
/// slash: then it counts for the whole path from `root`, and not for names in any folder.
fn pattern(text: &str, root: &Path) -> Result<(GlobMatcher, bool), String> {
    let plain = if cfg!(windows) { text.replace('\\', "/") } else { text.into() };
    let mut rest = plain.as_str();
    if rest.starts_with('/') || Path::new(rest).is_absolute() {
        let folder = display(root);
        let folder = folder.trim_end_matches('/');
        let same = |s: &str| if cfg!(windows) { s.eq_ignore_ascii_case(folder) } else { s == folder };
        let under = rest.get(..folder.len()).is_some_and(same).then(|| &rest[folder.len()..]);
        rest = under
            .and_then(|r| r.strip_prefix('/'))
            .ok_or("The pattern is a full path to another folder. Give that folder as path.")?;
    }
    // Nothing above the folder is searched, and paths have no "." or empty parts to match.
    if rest.split(['/', '{', ',', '}']).any(|p| p == "..") {
        return Err("The pattern can't have \"..\". Give the folder it leads to as path.".into());
    }
    let parts: Vec<_> = rest.split('/').filter(|p| !matches!(*p, "" | ".")).collect();
    Ok((matcher(&parts.join("/"))?, plain.contains('/')))
}

/// `*.rs` finds files in any folder; a pattern with a slash is matched against the whole relative path.
fn fits(m: &GlobMatcher, whole: bool, rel: &Path) -> bool {
    m.is_match(rel) || (!whole && rel.file_name().is_some_and(|n| m.is_match(n)))
}

/// One pattern of a `glob`. With a ! in front it leaves files out.
struct Part {
    m: GlobMatcher,
    whole: bool,
    out: bool,
}

impl Part {
    fn new(text: &str, root: &Path) -> Result<Part, String> {
        let (text, out) = match text.strip_prefix('!') {
            // A folder that is named with a slash behind it is left out wherever it is.
            Some(rest) => (rest.trim_end_matches('/'), true),
            None => (text, false),
        };
        let (m, whole) = pattern(text, root)?;
        Ok(Part { m, whole, out })
    }

    fn fits(&self, rel: &Path) -> bool {
        if !self.out {
            return fits(&self.m, self.whole, rel);
        }
        // Leaving out a folder leaves out what is in it. A full path is a named file, whose folders don't count.
        let folders = if rel.is_absolute() { 1 } else { usize::MAX };
        rel.ancestors().take(folders).any(|a| fits(&self.m, self.whole, a))
    }
}

/// As in ripgrep, the last part that fits decides. A file that none fits passes if all of them only leave out.
fn lets(parts: &[Part], rel: &Path) -> bool {
    match parts.iter().rev().find(|p| p.fits(rel)) {
        Some(p) => !p.out,
        None => parts.iter().all(|p| p.out),
    }
}

/// The patterns in Grep's `glob`. Spaces, and commas outside braces, separate them. A full path stays whole, since the
/// names of its folders may have both.
fn split(glob: &str) -> Vec<&str> {
    if Path::new(glob.trim_start_matches('!')).has_root() {
        return vec![glob];
    }
    let mut depth = 0usize;
    let ends = |c: char| {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        c.is_whitespace() || (c == ',' && depth == 0)
    };
    glob.split(ends).filter(|p| !p.is_empty()).collect()
}

/// Whether git ignores all that is in this folder. Python's `.venv`, for one, has a `.gitignore` that says so.
fn is_all_ignored(root: &Path) -> bool {
    let Ok(all) = std::fs::read_dir(root) else { return false };
    let mut seen = ignore::WalkBuilder::new(root).hidden(false).max_depth(Some(1)).build().filter_map(Result::ok);
    // The .gitignore itself may be let through.
    let own = |name: &std::ffi::OsStr| name == ".git" || name == ".gitignore";
    all.filter_map(Result::ok).any(|e| !own(&e.file_name())) && !seen.any(|e| e.depth() > 0 && !own(e.file_name()))
}

/// Whether git ignores this folder, or one that it is in. Inside such a folder the rule that names it matches nothing
/// any more, so the folder itself does not show it. The ignore crate is asked on the way down from the repository.
fn is_in_ignored(root: &Path, project: &Path) -> bool {
    let repo = root.ancestors().find(|a| a.join(".git").exists());
    // Without one, only `.ignore` files count.
    let above = || root.ancestors().filter(|a| a.join(".ignore").exists()).last();
    let Some(mut top) = repo.or_else(above) else { return false };
    // Whether the project is ignored does not matter for what is inside it.
    if root.starts_with(project) && project.starts_with(top) {
        top = project;
    }
    let to = root.to_path_buf();
    let mut way = ignore::WalkBuilder::new(top);
    way.hidden(false).filter_entry(move |e| to.starts_with(e.path()));
    !way.build().filter_map(Result::ok).any(|e| e.path() == root)
}

/// What a search did not look into.
#[derive(Default)]
struct Left {
    /// What the user's rules turned down.
    closed: AtomicUsize,
    /// Folders and files that could not be opened.
    failed: AtomicUsize,
}

/// Files under `root` that git would not ignore, or all of them if git ignores everything in it or the folder itself,
/// since then the call named an ignored folder. Only those that the user's rules let a search see.
fn walk(
    at: &Paths,
    tool: &'static str,
    settings: &Settings,
    until: &Until,
    left: &Arc<Left>,
) -> impl Iterator<Item = PathBuf> {
    let (rules, at, until, left) = (settings.clone(), at.clone(), until.clone(), left.clone());
    let failed = left.clone();
    let root = at.real()[0].clone();
    let mut all = ignore::WalkBuilder::new(&root);
    if root != settings.project() && (is_all_ignored(&root) || is_in_ignored(&root, settings.project())) {
        all.standard_filters(false);
    }
    all.hidden(false)
        .filter_entry(move |e| {
            if e.depth() == 0 || e.file_name() == ".git" {
                return e.depth() == 0;
            }
            let may = rules.may_search(tool, &at, e.path().strip_prefix(&root).unwrap_or(e.path()));
            if !may {
                left.closed.fetch_add(1, Ordering::Relaxed);
            }
            may
        })
        .build()
        .take_while(move |_| !until.over())
        .filter_map(move |e| e.map_err(|_| failed.failed.fetch_add(1, Ordering::Relaxed)).ok())
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| e.into_path())
}

/// Tells the model that there is more than it got to see, without giving names.
fn left_out(left: &Left) -> String {
    let failed = match left.failed.load(Ordering::Relaxed) {
        0 => String::new(),
        n => {
            let what = if n == 1 { "folder or file" } else { "folders or files" };
            format!("[{n} {what} could not be opened, so there may be more.]\n")
        }
    };
    let (what, why, one) = match left.closed.load(Ordering::Relaxed) {
        0 => return failed,
        1 => ("1 file or folder", "it holds credentials, or the user's rules close it", "it"),
        n => (&*format!("{n} files or folders"), "they hold credentials, or the user's rules close them", "one"),
    };
    format!("{failed}[{what} left out: {why}. Reading {one} by its path may ask the user.]\n")
}

fn relative<'a>(root: &Path, path: &'a Path) -> &'a Path {
    match path.strip_prefix(root) {
        Ok(p) if !p.as_os_str().is_empty() => p,
        _ => path,
    }
}

/// A file as Read and the other tools take it: from the project if it is inside, else in full.
fn shown(settings: &Settings, path: &Path) -> String {
    display(relative(settings.project(), path))
}

fn missing(path: &Path) -> Output {
    Output::error(format!("{} does not exist.", display(path)))
}

/// All files that fit a pattern, for a part of the harness that counts them.
#[derive(Debug, Default)]
pub struct Listed {
    pub files: Vec<PathBuf>,
    /// How many files and folders were left out, since they hold credentials or the user's rules close them.
    pub closed: usize,
    /// How many could not be opened.
    pub failed: usize,
    /// Whether the search took too long, so that there may be more.
    pub cut: bool,
}

/// Finds the same files in the project as the Glob tool, but not only the newest. Blocks, for a minute at most.
pub fn list(settings: &Settings, glob: &str) -> Result<Listed, String> {
    let at = Paths::project(settings.project());
    let (only, left) = ([Part::new(glob, settings.project())?], Arc::<Left>::default());
    let until = Until { gone: Arc::default(), end: Instant::now() + TIME, cut: Arc::default() };
    let files = walk(&at, "Glob", settings, &until, &left).filter(|p| lets(&only, relative(settings.project(), p))).collect();
    let (closed, failed) = (left.closed.load(Ordering::Relaxed), left.failed.load(Ordering::Relaxed));
    Ok(Listed { files, closed, failed, cut: until.cut() })
}

pub struct Glob(Spec);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GlobArgs {
    pattern: String,
    path: Option<String>,
}

impl Glob {
    pub fn new() -> Glob {
        Glob(Spec {
            name: "Glob".into(),
            description: "Finds files by name pattern, such as **/*.rs. Oldest change first, up to 100. Leaves out files \
                          that git ignores, unless path names the ignored folder or file, or one in it."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string", "description": "Folder to search. Default: the project"}
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        })
    }
}

impl Tool for Glob {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn parallel(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: GlobArgs = args("Glob", input)?;
        matcher(&a.pattern)?;
        Ok(root(project, &a.path)?.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        search(TIME, move |until| {
            let Ok(a) = args::<GlobArgs>("Glob", job.input()) else { return Output::error("Wrong arguments.") };
            let root = &job.paths()[0];
            if !root.exists() {
                return missing(root);
            }
            let only = match Part::new(&a.pattern, root) {
                Ok(p) => [p],
                Err(e) => return Output::error(e),
            };
            // Only the newest are kept, however many there are. The oldest of them is on top.
            let (mut newest, mut older, left) = (BinaryHeap::new(), 0, Arc::default());
            for p in walk(job.named_paths(), "Glob", job.settings(), until, &left) {
                if lets(&only, relative(root, &p)) {
                    let changed = p.metadata().and_then(|d| d.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
                    newest.push(Reverse((changed, p)));
                    if newest.len() > FILES {
                        newest.pop();
                        older += 1;
                    }
                }
            }
            let sorted = newest.into_sorted_vec().into_iter().rev();
            let mut out: String = sorted.map(|Reverse((_, p))| shown(job.settings(), &p) + "\n").collect();
            if older > 0 {
                out += &format!("[{older} older files left out. Use a narrower pattern.]\n");
            }
            let note = left_out(&left);
            if out.is_empty() && !until.cut() {
                out = "No files found.".into();
                if !note.is_empty() {
                    out.push('\n');
                }
            }
            out += &note;
            if until.cut() {
                out += LATE;
            }
            Output::ok(out)
        })
    }
}

pub struct Grep(Spec);

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    FilesWithMatches,
    Content,
    Count,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrepArgs {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(default)]
    output_mode: Mode,
    #[serde(default, rename = "-i")]
    ignore_case: bool,
    context: Option<usize>,
    #[serde(default)]
    multiline: bool,
    head_limit: Option<usize>,
    // Claude Code's models send these too. They work, but are not in the schema, which every request carries.
    /// Line numbers are always shown.
    #[serde(rename = "-n")]
    _numbers: Option<bool>,
    /// Only the matches themselves, without the rest of their lines.
    #[serde(default, rename = "-o")]
    only_matches: bool,
    #[serde(rename = "-A")]
    after: Option<usize>,
    #[serde(rename = "-B")]
    before: Option<usize>,
    #[serde(rename = "-C")]
    around: Option<usize>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    offset: usize,
}

/// The file type that ripgrep knows by this name.
fn types(name: Option<&str>) -> Result<Option<Types>, String> {
    let build = |name| TypesBuilder::new().add_defaults().select(name).build();
    name.map(build).transpose().map_err(|e| format!("Wrong type: {e}. Use glob instead."))
}

impl Grep {
    pub fn new() -> Grep {
        Grep(Spec {
            name: "Grep".into(),
            description: "Searches file contents with a regular expression. Leaves out files that git ignores, unless \
                          path names the ignored folder or file, or one in it."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string", "description": "File or folder. Default: the project"},
                    "glob": {"type": "string",
                             "description": "Only files that match, such as *.rs. Separate several with spaces or \
                                             commas. !*.min.js leaves files out"},
                    "output_mode": {"type": "string", "enum": ["files_with_matches", "content", "count"],
                                    "description": "Default: files_with_matches. count gives the matches in each file"},
                    "-i": {"type": "boolean", "description": "Ignore case"},
                    "context": {"type": "integer", "description": "Lines to show around each match"},
                    "multiline": {"type": "boolean", "description": "Let a match span lines"},
                    "head_limit": {"type": "integer",
                                   "description": "Most results to return. Default: 250. With multiline, matches on \
                                                   neighbouring lines are shown together, even past this"}
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        })
    }
}

/// The part of a long line to show: its start, or around the match if that lies further on.
fn part(re: &RegexMatcher, line: &str) -> String {
    if line.len() <= LINE {
        return line.into();
    }
    let from = match re.find(line.as_bytes()) {
        Ok(Some(m)) if m.end() > LINE => line.floor_char_boundary(m.start().saturating_sub(100)),
        _ => 0,
    };
    format!("{}{} [line cut]", if from > 0 { "..." } else { "" }, cut(&line[from..], LINE))
}

struct Lines<'a> {
    name: &'a str,
    mode: Mode,
    re: &'a RegexMatcher,
    until: &'a Until,
    /// Show the matches without the rest of their lines.
    only: bool,
    /// Matches, or in the other modes files, that are still to be left out, for `offset`.
    skip: &'a mut usize,
    out: &'a mut String,
    room: usize,
    hits: usize,
    /// A match of this file was shown.
    shown: bool,
    /// Context lines that are shown only if the match after them is.
    held: Vec<(Option<u64>, Vec<u8>)>,
    /// Matches were left out.
    full: bool,
    /// A zero byte ended the search of the file.
    binary: bool,
}

impl Lines<'_> {
    fn line(&mut self, sep: char, number: Option<u64>, bytes: &[u8]) {
        let first = number.unwrap_or(0);
        for (i, l) in String::from_utf8_lossy(bytes).lines().enumerate() {
            // One match can be the whole file.
            if self.out.len() > TEXT {
                self.full = true;
                return;
            }
            let (n, l) = (first + i as u64, part(self.re, l));
            self.out.push_str(&format!("{}{sep}{n}{sep}{l}\n", self.name));
        }
    }

    /// Shows each match in these lines on its own, without the first `skip` and at most `most` of the others.
    fn parts(&mut self, first: u64, bytes: &[u8], mut skip: usize, mut most: usize) {
        // The number of the line at `seen`. Counting from the start for each match would take for ever in a long block.
        let (re, mut number, mut seen) = (self.re, first, 0);
        let _ = re.find_iter(bytes, |m| {
            if skip > 0 {
                skip -= 1;
                return true;
            }
            if most == 0 {
                self.full = true;
                return false;
            }
            most -= 1;
            if !m.is_empty() {
                number += bytes[seen..m.start()].iter().filter(|b| **b == b'\n').count() as u64;
                seen = m.start();
                self.line(':', Some(number), &bytes[m.start()..m.end()]);
            }
            !self.full && !self.until.over()
        });
    }

    /// How many matches the searcher handed over. With multiline, those on neighbouring lines come as one block.
    fn count(&self, searcher: &Searcher, m: &SinkMatch) -> usize {
        if !searcher.multi_line() {
            // Pages of content are counted in lines.
            // With `-o`, each match is shown on a line of its own.
            if self.mode != Mode::Count && !self.only {
                return 1;
            }
            // It hands over one line, which may hold several.
            let line = m.bytes().strip_suffix(b"\n").unwrap_or(m.bytes());
            let mut n = 0;
            let found = self.re.find_iter(line.strip_suffix(b"\r").unwrap_or(line), |_| {
                n += 1;
                true
            });
            return found.map_or(1, |()| n.max(1));
        }
        let (block, mut n) = (m.bytes_range_in_buffer(), 0);
        let found = self.re.find_iter_at(m.buffer(), block.start, |found| {
            let inside = found.start() < block.end;
            n += usize::from(inside);
            inside
        });
        // The searcher found one in this block, whatever a second look says.
        found.map_or(1, |()| n.max(1))
    }
}

impl Sink for Lines<'_> {
    type Error = io::Error;

    fn matched(&mut self, searcher: &Searcher, m: &SinkMatch) -> io::Result<bool> {
        if self.until.over() {
            return Ok(false);
        }
        let found = self.count(searcher, m);
        if self.mode == Mode::Content {
            if self.hits >= self.room || self.out.len() > TEXT {
                self.full = true;
                return Ok(false);
            }
            if *self.skip >= found {
                *self.skip -= found;
                self.held.clear();
            } else {
                // A block is not split: it is shown whole if any of it belongs to this page. Matches that are shown alone
                // are, unless they come as a block.
                let skip = std::mem::take(self.skip);
                self.shown = true;
                let first = m.line_number().unwrap_or(0);
                for (n, bytes) in std::mem::take(&mut self.held) {
                    if n.unwrap_or(0) + searcher.before_context() as u64 >= first {
                        self.line('-', n, &bytes);
                    }
                }
                match self.only {
                    true if searcher.multi_line() => self.parts(first, m.bytes(), 0, usize::MAX),
                    true => {
                        let most = (self.room - self.hits).saturating_sub(skip);
                        self.parts(first, m.bytes(), skip, most);
                    }
                    false => self.line(':', m.line_number(), m.bytes()),
                }
            }
        }
        self.hits += found;
        Ok(self.mode != Mode::FilesWithMatches)
    }

    fn context(&mut self, _: &Searcher, c: &SinkContext) -> io::Result<bool> {
        if self.mode == Mode::Content {
            if *c.kind() == SinkContextKind::After && self.shown {
                self.line('-', c.line_number(), c.bytes());
            } else {
                self.held.push((c.line_number(), c.bytes().to_vec()));
            }
        }
        Ok(true)
    }

    fn finish(&mut self, _: &Searcher, f: &SinkFinish) -> io::Result<()> {
        self.binary = f.binary_byte_offset().is_some();
        Ok(())
    }
}

impl Tool for Grep {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn parallel(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: GrepArgs = args("Grep", input)?;
        for part in a.glob.as_deref().map_or(vec![], split) {
            matcher(part.strip_prefix('!').unwrap_or(part))?;
        }
        types(a.kind.as_deref())?;
        Ok(root(project, &a.path)?.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        search(TIME, move |until| {
            let Ok(a) = args::<GrepArgs>("Grep", job.input()) else { return Output::error("Wrong arguments.") };
            let root = &job.paths()[0];
            if !root.exists() {
                return missing(root);
            }
            if let Some(why) = special(root) {
                return Output::error(why);
            }
            let mut re = RegexMatcherBuilder::new();
            // With CRLF, $ also matches before the \r of Windows line ends.
            re.case_insensitive(a.ignore_case).multi_line(true).dot_matches_new_line(a.multiline).crlf(true);
            if a.multiline {
                re.line_terminator(None);
            }
            let re = match re.build(&a.pattern) {
                Ok(r) => r,
                Err(e) if matches!(e.kind(), ErrorKind::NotAllowed(_)) => {
                    return Output::error("The pattern has a line break, which only matches with multiline set to true.");
                }
                Err(e) => return Output::error(format!("The pattern is not a valid regular expression: {e}")),
            };
            let parts = a.glob.as_deref().map_or(vec![], split);
            let only = match parts.into_iter().map(|p| Part::new(p, root)).collect::<Result<Vec<_>, _>>() {
                Ok(p) => p,
                Err(e) => return Output::error(e),
            };
            let kind = match types(a.kind.as_deref()) {
                Ok(k) => k,
                Err(e) => return Output::error(e),
            };
            let around = a.around.or(a.context).unwrap_or(0);
            // There is nothing around a match that is shown alone.
            let lines = |n: Option<usize>| if a.only_matches { 0 } else { n.unwrap_or(around).min(50) };
            let mut searcher = SearcherBuilder::new()
                // A file that was named is searched whatever it holds. Among many, a zero byte marks a binary one.
                .binary_detection(if root.is_file() { BinaryDetection::none() } else { BinaryDetection::quit(0) })
                .line_number(true)
                .line_terminator(LineTerminator::crlf())
                .multi_line(a.multiline)
                .heap_limit(Some(HEAP))
                .before_context(lines(a.before))
                .after_context(lines(a.after))
                .build();
            // 0 is no limit, as in Claude Code.
            let limit = match a.head_limit {
                Some(0) => usize::MAX,
                n => n.unwrap_or(MATCHES).saturating_add(a.offset),
            };
            let (mut out, mut skip, mut total) = (String::new(), a.offset, 0);
            let (mut stopped, mut unsearched, mut binary) = (false, 0, 0);
            let left = Arc::default();
            for path in walk(job.named_paths(), "Grep", job.settings(), until, &left) {
                if !lets(&only, relative(root, &path))
                    || kind.as_ref().is_some_and(|k| k.matched(&path, false).is_ignore())
                {
                    continue;
                }
                if total >= limit || out.len() > TEXT {
                    stopped = true;
                    break;
                }
                let name = shown(job.settings(), &path);
                let mut sink = Lines {
                    name: &name,
                    mode: a.output_mode,
                    re: &re,
                    until,
                    only: a.only_matches,
                    skip: &mut skip,
                    out: &mut out,
                    room: limit - total,
                    hits: 0,
                    shown: false,
                    held: vec![],
                    full: false,
                    binary: false,
                };
                let searched = std::fs::File::open(&path)
                    .and_then(|file| searcher.search_reader(&re, Watched(file, until), &mut sink));
                let (hits, full) = (sink.hits, sink.full);
                stopped |= full;
                binary += usize::from(sink.binary);
                unsearched += usize::from(searched.is_err() && !until.cut());
                if hits == 0 {
                    continue;
                }
                if a.output_mode == Mode::Content {
                    total += hits;
                    continue;
                }
                total += 1;
                if skip > 0 {
                    skip -= 1;
                } else if a.output_mode == Mode::Count {
                    out += &format!("{name}:{hits}\n");
                } else {
                    out += &format!("{name}\n");
                }
            }
            if total == 0 {
                out += "No matches found.\n";
            } else if a.only_matches && a.output_mode == Mode::Content && total > a.offset && out.is_empty() {
                out += "[The pattern matches, but only empty text.]\n";
            } else if total <= a.offset {
                out = format!("[No results after offset {}.]\n", a.offset);
            }
            if stopped {
                out += "[Stopped at the limit. There may be more matches.]\n";
            }
            if unsearched > 0 {
                let files = if unsearched == 1 { "file" } else { "files" };
                out += &format!("[{unsearched} {files} could not be searched: unreadable, or too large for this search.]\n");
            }
            if binary > 0 {
                let files = if binary == 1 { "file" } else { "files" };
                let how = "To search one, give it as path.";
                out += &format!("[{binary} {files} with zero bytes not searched in full. {how}]\n");
            }
            out += &left_out(&left);
            if until.cut() {
                out += LATE;
            }
            Output::ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn until(time: Duration) -> Until {
        Until { gone: Arc::default(), end: Instant::now() + time, cut: Arc::default() }
    }

    #[test]
    fn a_search_that_is_over_finds_and_reads_nothing_more() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "x").unwrap();
        let (at, settings) = (Paths::project(dir.path()), Settings::new(dir.path()).unwrap());
        let (late, early) = (until(Duration::ZERO), until(TIME));
        let left = Arc::default();
        assert_eq!(walk(&at, "Grep", &settings, &early, &left).count(), 1);
        assert_eq!(walk(&at, "Grep", &settings, &late, &left).count(), 0);
        assert!(io::Read::read(&mut Watched(&b"x"[..], &early), &mut [0; 1]).is_ok());
        assert!(io::Read::read(&mut Watched(&b"x"[..], &late), &mut [0; 1]).is_err());
        assert!(late.cut() && !early.cut());
    }

    #[tokio::test]
    async fn a_dropped_call_ends_its_search() {
        let (ended, end) = std::sync::mpsc::channel();
        let call = search(Duration::from_secs(600), move |until| {
            while !until.over() {
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = ended.send(());
            Output::ok("")
        });
        assert!(tokio::time::timeout(Duration::from_millis(100), call).await.is_err());
        end.recv_timeout(Duration::from_secs(20)).expect("the search goes on");
    }
}
