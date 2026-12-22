use super::*;
use crate::settings::{display, Settings};
use globset::{GlobBuilder, GlobMatcher};
use grep_matcher::{LineTerminator, Matcher};
use grep_regex::{ErrorKind, RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkFinish, SinkMatch};
use ignore::types::{Types, TypesBuilder};
use serde::Deserialize;
use serde_json::json;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Files under `root` that git would not ignore and that the user's rules let a search see.
fn walk(at: &Paths, tool: &'static str, settings: &Settings, until: &Until) -> impl Iterator<Item = PathBuf> {
    let (rules, at, until) = (settings.clone(), at.clone(), until.clone());
    let root = at.real()[0].clone();
    ignore::WalkBuilder::new(&root)
        .hidden(false)
        .filter_entry(move |e| {
            let rel = e.path().strip_prefix(&root).unwrap_or(e.path());
            e.depth() == 0 || (e.file_name() != ".git" && rules.may_search(tool, &at, rel))
        })
        .build()
        .take_while(move |_| !until.over())
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| e.into_path())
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
                          that git ignores, unless path names the ignored folder or file."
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
            let (m, whole) = match pattern(&a.pattern, root) {
                Ok(p) => p,
                Err(e) => return Output::error(e),
            };
            // Only the newest are kept, however many there are. The oldest of them is on top.
            let (mut newest, mut left) = (BinaryHeap::new(), 0);
            for p in walk(job.named_paths(), "Glob", job.settings(), until) {
                if fits(&m, whole, relative(root, &p)) {
                    let changed = p.metadata().and_then(|d| d.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
                    newest.push(Reverse((changed, p)));
                    if newest.len() > FILES {
                        newest.pop();
                        left += 1;
                    }
                }
            }
            let sorted = newest.into_sorted_vec().into_iter().rev();
            let mut out: String = sorted.map(|Reverse((_, p))| shown(job.settings(), &p) + "\n").collect();
            if left > 0 {
                out += &format!("[{left} older files left out. Use a narrower pattern.]\n");
            }
            if until.cut() {
                out += LATE;
            }
            Output::ok(if out.is_empty() { "No files found.".into() } else { out })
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
                          path names the ignored folder or file."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string", "description": "File or folder. Default: the project"},
                    "glob": {"type": "string", "description": "Only files that match, such as *.rs"},
                    "output_mode": {"type": "string", "enum": ["files_with_matches", "content", "count"],
                                    "description": "Default: files_with_matches. count gives the matches in each file"},
                    "-i": {"type": "boolean", "description": "Ignore case"},
                    "context": {"type": "integer", "description": "Lines to show around each match"},
                    "multiline": {"type": "boolean", "description": "Let a match span lines"},
                    "head_limit": {"type": "integer", "description": "Most results to return. Default: 250"}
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
    /// Matches, or in the other modes files, that are still to be left out, for `offset`.
    skip: &'a mut usize,
    out: &'a mut String,
    room: usize,
    hits: usize,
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
}

impl Sink for Lines<'_> {
    type Error = io::Error;

    fn matched(&mut self, _: &Searcher, m: &SinkMatch) -> io::Result<bool> {
        if self.until.over() {
            return Ok(false);
        }
        if self.mode == Mode::Content {
            if self.hits == self.room || self.out.len() > TEXT {
                self.full = true;
                return Ok(false);
            }
            if *self.skip > 0 {
                *self.skip -= 1;
            } else {
                self.line(':', m.line_number(), m.bytes());
            }
        }
        self.hits += 1;
        Ok(self.mode != Mode::FilesWithMatches)
    }

    fn context(&mut self, _: &Searcher, c: &SinkContext) -> io::Result<bool> {
        if self.mode == Mode::Content && *self.skip == 0 {
            self.line('-', c.line_number(), c.bytes());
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
        a.glob.as_deref().map(matcher).transpose()?;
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
            let only = match a.glob.as_deref().map(|g| pattern(g, root)).transpose() {
                Ok(p) => p,
                Err(e) => return Output::error(e),
            };
            let kind = match types(a.kind.as_deref()) {
                Ok(k) => k,
                Err(e) => return Output::error(e),
            };
            let around = a.around.or(a.context).unwrap_or(0);
            let mut searcher = SearcherBuilder::new()
                // A file that was named is searched whatever it holds. Among many, a zero byte marks a binary one.
                .binary_detection(if root.is_file() { BinaryDetection::none() } else { BinaryDetection::quit(0) })
                .line_number(true)
                .line_terminator(LineTerminator::crlf())
                .multi_line(a.multiline)
                .heap_limit(Some(HEAP))
                .before_context(a.before.unwrap_or(around).min(50))
                .after_context(a.after.unwrap_or(around).min(50))
                .build();
            // 0 is no limit, as in Claude Code.
            let limit = match a.head_limit {
                Some(0) => usize::MAX,
                n => n.unwrap_or(MATCHES).saturating_add(a.offset),
            };
            let (mut out, mut skip, mut total) = (String::new(), a.offset, 0);
            let (mut stopped, mut unsearched, mut binary) = (false, 0, 0);
            for path in walk(job.named_paths(), "Grep", job.settings(), until) {
                if only.as_ref().is_some_and(|(m, whole)| !fits(m, *whole, relative(root, &path)))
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
                    skip: &mut skip,
                    out: &mut out,
                    room: limit - total,
                    hits: 0,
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
            } else if total <= a.offset {
                // What stands there is at most context of the last match left out.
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
        assert_eq!(walk(&at, "Grep", &settings, &early).count(), 1);
        assert_eq!(walk(&at, "Grep", &settings, &late).count(), 0);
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
