//! What a shell command does, as far as its words show.
//!
//! This is a guess from the text and cannot be complete: a script or an unusual spelling hides its effects (A1 in
//! spec/COVERAGE.md). It leans towards reporting too much, which only leads to a question that shows the exact command.
//! `GitCommit` is different: without git-ai it is a refusal, so it is only reported where git would really commit.

mod closely;
mod network;
mod unfold;

use crate::guard::{authority, is_here};
use crate::settings::fold;
use misan_gate::XEffect;
pub(crate) use network::uses_network;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::Path;

/// Everything in a command that may be a file on this computer, such as `.env` in `curl -F file=@.env`. Not the key that a
/// program only uses to get in, and not places on another computer, such as `host:.env`. The home folder is written `~`,
/// however the command names it.
pub fn files(text: &str) -> Vec<String> {
    files_by(text).1
}

/// The same by the plain way to read the command alone, and by all of them. The second begins with the first. What the other
/// ways find is looked up on its own, so that it takes nothing from the limits of the first.
pub(crate) fn files_by(text: &str) -> (Vec<String>, Vec<String>) {
    let root = names_root(text);
    in_each(homes(text).into(), files_in, |f| with_slashes(f, root), like_windows(text))
}

/// What is found in the first of these texts, and that with what is in the others too. With `slashed`, the second also has each
/// as `slash` changes it.
fn in_each<T, S>(texts: Vec<String>, mut find: impl FnMut(&str) -> Vec<T>, slash: S, slashed: bool) -> (Vec<T>, Vec<T>)
where
    T: Clone + Eq + Hash,
    S: Fn(&T) -> Option<T>,
{
    let texts = unique(texts);
    let first = unique(find(&texts[0]));
    let mut all = first.clone();
    texts[1..].iter().for_each(|t| all.extend(find(t)));
    if slashed && !cfg!(windows) {
        let also: Vec<_> = all.iter().filter_map(slash).collect();
        all.extend(also);
    }
    (first, unique(all))
}

fn files_in(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    // `simple` cuts words at brackets, also in quotes, so each word that looks like a path is looked at whole too.
    let quoted: Vec<Vec<String>> = ['\\', '`'].into_iter().flat_map(|escape| tokens(text, escape))
        .map(|words| words.into_iter().map(|t| t.text).collect()).collect();
    let with_spaces = spaced(text, quoted.iter().flatten());
    let whole = |w: &String| is_path(w) && !w.contains(char::is_whitespace);
    for (words, cut) in simple(text).into_iter().map(|w| (w, true)).chain(quoted.into_iter().map(|w| (w, false))) {
        let any = |names: &[&str]| words.iter().any(|w| names.contains(&program(w).to_lowercase().as_str()));
        let (enters, remote, curl) = (any(&["ssh", "scp", "sftp"]), any(REMOTE), any(&["curl"]));
        let uses = |w: &String| (enters && w == "-i") || matches!(w.as_str(), "--key" | "--cert" | "--netrc-file");
        for (i, word) in words.iter().enumerate() {
            // `$env:TEMP/a` in PowerShell is a place here. Its `$` is gone by now.
            let away = remote && word.find(':').is_some_and(|at| {
                at > 1 && !word[..at].contains(['=', '/', '\\']) && !word[..at].eq_ignore_ascii_case("env")
            });
            if (cut || whole(word)) && !away && !(i > 0 && uses(&words[i - 1])) {
                found.extend(names(word, remote));
                found.extend(uploaded(word).filter(|_| curl).into_iter().flat_map(|f| names(f, remote)));
            }
        }
    }
    found.extend(with_spaces);
    if cfg!(windows) {
        let also: Vec<_> = found.iter().filter_map(|f| without_dots(f)).collect();
        found.extend(also);
    }
    found
}

/// What some shell takes out of a name.
const SIGNS: [char; 5] = ['\'', '"', '\\', '`', '^'];

/// Whether a text holds one of these names, also with quotes, escapes or the end of a line in the middle, as in `p\wsh`.
pub(crate) fn mentions(text: &str, names: &[&str]) -> bool {
    let holds = |text: &str| names.iter().any(|n| text.contains(n));
    holds(text) || holds(&lines_joined(text).replace(SIGNS, ""))
}

/// The text without line ends that only make a line longer.
fn lines_joined(text: &str) -> String {
    text.replace("\r\n", "\n").replace("\\\n", "").replace("`\n", "")
}

/// Whether a text in lower case holds a name that ends in `.exe`, however it is written. In `cursor.execute` it goes on.
fn names_exe(text: &str) -> bool {
    let ends = |rest: &str| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_');
    text.match_indices('.').any(|(at, _)| {
        "exe".chars().try_fold(&text[at + 1..], |rest, c| rest.trim_start_matches(SIGNS).strip_prefix(c)).is_some_and(ends)
    })
}

/// Whether a command may start PowerShell, whichever tool runs it.
pub(crate) fn has_powershell(text: &str) -> bool {
    mentions(&text.to_lowercase(), &["pwsh", "powershell"])
}

/// Whether it may start a program that takes a backslash for a slash and names in any letter case, outside Windows too:
/// PowerShell, or a program of Windows under WSL.
pub(crate) fn like_windows(text: &str) -> bool {
    let text = text.to_lowercase();
    has_powershell(&text) || names_exe(&text) || names_exe(&lines_joined(&text))
}

/// A path as PowerShell opens it. It takes `\` for `/` on every system, while everything else takes it for a part of a name,
/// except on Windows. `root` says whether `\` alone is the root of the disk, see `names_root`.
pub(crate) fn with_slashes(path: &str, root: bool) -> Option<String> {
    let counts = path.contains('\\') && (root || path.contains(|c| c != '\\'));
    counts.then(|| path.replace('\\', "/"))
}

/// Whether a backslash stands alone as a word in this text, as in `Remove-Item \`. Right before a sign or the end of a line, one
/// only takes the meaning of that away in Bash, as in the `\;` and `\(` of find. So there it only counts if there is more than
/// one, or if it stands in quotes, where PowerShell and cmd.exe may get it.
pub(crate) fn names_root(text: &str) -> bool {
    let sign = |c: char| matches!(c, ';' | '(' | ')' | '{' | '}' | '|' | '&' | ',' | '<' | '>' | '\r' | '\n');
    let begins = |c: char| c.is_whitespace() || sign(c) || matches!(c, '\'' | '"' | '`' | '=' | '@' | ':');
    let shell = mentions(&text.to_lowercase(), &["pwsh", "powershell", "cmd.exe"]);
    // Where it is not sure which quotes are open, all count as open.
    let mut unsure = has_text_to_read(text) || text.contains("$'");
    // `comment` says whether it surely is one, since it begins a line. `run` is the number of backslashes right before `c`.
    let (mut quote, mut comment, mut run, mut before) = (None, None, 0, '\n');
    let mut chars = text.chars().chain([' ', ' ']).peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            run += 1;
            continue;
        }
        let escaped = run % 2 == 1 && quote != Some('\'');
        if run > 0 && begins(before) {
            let next = *chars.peek().unwrap_or(&' ');
            let root = match c {
                // A quote behind it only ends the word if nothing else follows, unlike in `-name \"*.exe\"`.
                '\'' | '"' => next.is_whitespace() || matches!(next, '\'' | '"' | ')' | ';')
                    || (sign(next) && (unsure || c == '\'' || !escaped)),
                // A pattern, as in `"-split '\|'"` or `\(\)`.
                _ if sign(c) && run == 1
                    && (before == '(' || (matches!(before, '\'' | '"') && quote.is_some_and(|q| q != before))) => false,
                _ if sign(c) && shell => run > 1 || unsure || quote.is_some(),
                // `bash -c "find -exec x \\;"` hands on one of the two.
                ';' | '(' | ')' => (if quote == Some('"') { (run + 1) / 2 } else { run }) % 2 == 0,
                _ if sign(c) => run > 1,
                _ => c.is_whitespace(),
            };
            if root {
                return true;
            }
        }
        match c {
            '\n' => comment = None,
            '#' if quote.is_none() => comment = comment.or(Some(run == 0 && before == '\n')),
            '\'' | '"' if !escaped && comment != Some(true) && quote.is_none_or(|q| q == c) => {
                unsure |= comment.is_some();
                quote = if quote.is_some() { None } else { Some(c) };
            }
            _ => {}
        }
        // An escape there makes the line go on.
        (run, before) = (0, if c == '\n' && escaped { ' ' } else { c });
    }
    false
}

/// Programs that read `host:path` as a place on another computer.
const REMOTE: &[&str] = &["ssh", "scp", "sftp", "rsync"];

/// The names in a word, also those around a `:`, as in `-Path:a` or `a:/b`, unless it could be a place on another
/// computer. An address is no file, except one of `file://`.
fn names(word: &str, remote: bool) -> Vec<String> {
    let mut all = Vec::new();
    for part in parts(word) {
        if part.contains("://") {
            let is_file = part.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("file://"));
            all.extend(is_file.then(|| part[7..].to_string()));
            continue;
        }
        if !remote {
            let mut from = 0;
            for (at, _) in part.match_indices(':') {
                let before = &part[from..at];
                // The colon of a drive, and of `$env:TEMP`.
                let drive = before.len() == 1 && before.as_bytes()[0].is_ascii_alphabetic();
                if !drive && !before.eq_ignore_ascii_case("env") {
                    all.push(before.to_string());
                    from = at + 1;
                }
            }
            if from > 0 {
                all.push(part[from..].to_string());
            }
        }
        all.push(part);
    }
    all.retain(|n| !n.is_empty());
    all
}

/// The file in curl's `-T<file>`, also behind other short options.
fn uploaded(word: &str) -> Option<&str> {
    // All that take no value.
    let letters = word.strip_prefix('-')?.trim_start_matches(|c| "012346aBfgGiIjJklLMnNOpqRsSvVZ#:".contains(c));
    letters.strip_prefix('T').filter(|f| !f.is_empty())
}

/// The path as Windows opens it, which drops dots and spaces at the end of each name. `None` if nothing changes.
fn without_dots(path: &str) -> Option<String> {
    let trim = |name: &'_ str| -> String {
        let short = name.trim_end_matches(['.', ' ']);
        // `.` and `..` are folders of their own.
        if name.chars().all(|c| c == '.') { name.into() } else { short.into() }
    };
    let all: String = path.split_inclusive(['/', '\\']).map(|p| {
        let name = p.trim_end_matches(['/', '\\']);
        trim(name) + &p[name.len()..]
    }).collect();
    (all != path).then_some(all)
}

#[cfg(test)]
mod tests {
    #[test]
    fn programs_for_versions_and_packages_load_text_by_others() {
        for c in ["git pull", "git -C a fetch origin", "npm view x readme", "cd a && npx x", "python -m pip install x", "curl https://a.test/b", "cargo search x", "docker run x"] {
            assert!(super::loads(c), "{c}");
        }
        for c in ["git log", "git add .", "git show HEAD", "npm run build", "cargo test", "echo git pull", "ls"] {
            assert!(!super::loads(c), "{c}");
        }
    }

    /// These would delete a whole drive if a test ran them, so only their text is looked at.
    #[test]
    fn a_backslash_before_a_semicolon_is_the_drive_in_powershell_alone() {
        let drive = |c: &str, bash| super::changes_in(c, super::How::Closed { bash }).moved.contains("\\");
        for c in [
            "find . -exec rm {} \\;", "find . -exec mv {} b \\; ; ls", "rm -f x.log \\; ls", "rm -f x.log \\\n  y.log",
            "rm -f x.log \\\r\n  y.log",
        ] {
            assert!(!drive(c, true) && drive(c, false), "{c}");
        }
        assert!(!drive("find . \\( -name a \\) -exec rm {} \\;", true));
        // Bash hands these on as they are, or names the drive itself.
        for c in ["powershell -Command 'Remove-Item -Recurse \\; ls'", "rm -r \\\\; ls", "rm -r '\\'; ls", "rm -r \\\\ ; ls"] {
            assert!(drive(c, true) && drive(c, false), "{c}");
        }
    }

    #[test]
    fn windows_drops_dots_and_spaces_at_the_end_of_names() {
        let same = |p: &str, q: Option<&str>| assert_eq!(super::without_dots(p).as_deref(), q, "{p}");
        same("secret.txt.", Some("secret.txt"));
        same(r"a. \id_rsa .", Some(r"a\id_rsa"));
        same("../a/./.env", None);
    }
}

/// Those that a rule for reading should hold for. A word that could be anything, such as `build`, only counts where the
/// program takes files: `ls build` looks into the folder, `cargo build` does not.
pub fn read_files(text: &str) -> Vec<String> {
    read_files_by(text, &files_by(text)).1
}

/// The same in both parts, with what `files_by` found in the text, which takes a while for a long one.
pub(crate) fn read_files_by(text: &str, files: &(Vec<String>, Vec<String>)) -> (Vec<String>, Vec<String>) {
    let mut seen = HashMap::new();
    let plain = |t: &str| {
        let mut found = Vec::new();
        plain_files(t, 0, &mut seen, &mut found);
        found
    };
    let root = names_root(text);
    let (first, all) = in_each(homes(text).into(), plain, |f| with_slashes(f, root), like_windows(text));
    let paths = |files: &[String]| files.iter().filter(|f| is_path(f)).cloned().collect::<Vec<_>>();
    let first = unique([paths(&files.0), first].concat());
    let all = unique([first.clone(), paths(&files.1), all].concat());
    (first, all)
}

/// How many places in one command are looked at as the program that changes files.
const MOST_PLACES: usize = 16;

/// The files that a command may change: those it names, unless its program only reads, and those it writes to with `>`.
/// The second part holds those that a program moves, deletes or replaces, for which a folder also stands for what is in it.
/// The third holds those in which some shell or program may take `*`, `?` and `[` for wildcards.
pub fn changed_files(text: &str) -> (Vec<String>, HashSet<String>, HashSet<String>) {
    let (mut files, mut moved, mut wild) = (vec![], HashSet::new(), HashSet::new());
    for Written { changes: c, .. } in changes_by(text, How::Rules).1.each {
        files.extend(c.files);
        moved.extend(c.moved);
        wild.extend(c.wild);
    }
    (unique(files), moved, wild)
}

/// What a command may change, see [`changed_files`].
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Changes {
    pub files: Vec<String>,
    pub moved: HashSet<String>,
    pub wild: HashSet<String>,
    /// Of those that are moved or replaced, the folders in which only these names change if they are there already, also with
    /// wildcards. A command that leaves any doubt has none.
    pub gets: HashMap<String, Vec<String>>,
    /// Those that may be replaced or deleted with all that is in them, as far as can be told. That is too much to ask about each time,
    /// but enough to refuse a change to what is [closed](crate::settings::Settings::close).
    pub doubt: Vec<String>,
    /// Folders in which only what has one of these names is changed, at any depth. Only for a closer look.
    pub finds: HashMap<String, Vec<String>>,
}

impl Changes {
    /// Has what may be replaced or deleted looked at too, and says what that is.
    pub fn count_doubt(&mut self) -> HashSet<String> {
        let all = std::mem::take(&mut self.doubt);
        self.wild.extend(all.iter().cloned());
        self.files.extend(all.iter().cloned());
        all.into_iter().collect()
    }
}

/// What a command is looked at for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum How {
    /// For the rules of the user, where a question may follow.
    Rules,
    /// For what is [closed](crate::settings::Settings::close). With `bash`, no other shell reads the text itself, though it may hold
    /// scripts for others.
    Closed { bash: bool },
}

/// What a command may change, and what it writes itself: there, no `*` stands for the `{}` where find puts a name, so each one can be
/// looked up on disk.
#[derive(Clone, PartialEq)]
pub(crate) struct Written {
    pub changes: Changes,
    pub own: Option<Changes>,
}

/// Stands for a `{}` in such a text. No file has this name.
const PUT: &str = "\u{fffc}";

fn written_in(text: &str, how: How) -> Written {
    Written { changes: changes_in(text, how), own: text.contains("{}").then(|| changes_in(&text.replace("{}", PUT), how)) }
}

impl Changes {
    /// Those with a backslash, as [`with_slashes`] changes them.
    fn slashed(&self, root: bool) -> Changes {
        let slash = |f: &String| with_slashes(f, root);
        let set = |all: &HashSet<String>| all.iter().filter_map(slash).collect();
        let list = |all: &[String]| all.iter().filter_map(slash).collect();
        // Two names can become the same. Then a folder that counts as a whole by one of them does so.
        let whole: HashSet<_> = self.moved.iter().filter(|f| !self.gets.contains_key(*f)).filter_map(slash).collect();
        let named = |all: &HashMap<String, Vec<String>>| {
            let mut found: HashMap<_, Vec<_>> = HashMap::new();
            for (folder, names) in all {
                if let Some(folder) = slash(folder).filter(|f| !whole.contains(f)) {
                    found.entry(folder).or_default().extend(names.iter().cloned());
                }
            }
            found
        };
        Changes {
            files: list(&self.files), moved: set(&self.moved), wild: set(&self.wild), gets: named(&self.gets), doubt: list(&self.doubt),
            finds: named(&self.finds),
        }
    }
}

/// What is found in a command for one look at it, see `Settings::command_hits`.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Looked {
    /// What the command and those within it may change. One that can be read in several ways has an entry for each.
    pub each: Vec<Written>,
    /// The folders that the command goes to, as `goes_to` gives them.
    pub goes: Vec<Vec<String>>,
    /// If it also goes to folders that are not known, the words that say which, as in `cd "$(dirname a/b)"`.
    pub perhaps: Vec<String>,
    /// All words of the command, if there are such folders.
    pub words: Vec<String>,
    /// Whether nothing was left out for being too much.
    pub all_seen: bool,
}

impl Looked {
    /// Adds what another way to read the command finds.
    fn add(&mut self, more: Looked) {
        self.each.extend(more.each);
        self.goes.extend(more.goes);
        self.perhaps.extend(more.perhaps);
        self.words.extend(more.words);
        self.all_seen &= more.all_seen;
    }
}

/// What a command may change by the plain way to read it alone, and by all of them. The second begins with the first, as in `files_by`.
pub(crate) fn changes_by(text: &str, how: How) -> (Looked, Looked) {
    let (commands, whole, all_seen) = match how {
        How::Rules => (vec![text.into()], 1, true),
        How::Closed { bash } => closely::commands(text, bash),
    };
    let read: Vec<_> = commands.iter().map(|t| homes(t)).collect();
    // All commands are read in the same way each time, since the variables of one can stand in another. Mostly the ways are the same.
    let mut ways = unique((0..WAYS).map(|way| read.iter().map(|t| &t[way]).collect::<Vec<_>>()).collect()).into_iter();
    let see = |way: Vec<&String>| match how {
        How::Rules => Looked { each: way.iter().map(|t| written_in(t, how)).collect(), all_seen: true, ..Looked::default() },
        How::Closed { bash } => closely::look(&way, whole, bash),
    };
    let mut first = ways.next().map(see).unwrap_or_default();
    first.all_seen &= all_seen;
    let mut all = first.clone();
    ways.for_each(|way| all.add(see(way)));
    let slashes = like_windows(text) && !cfg!(windows);
    if how == How::Rules {
        (first.goes, all.goes) = goes_to_by(text);
    } else {
        let texts: Vec<_> = commands[..whole].iter().map(|t| home(t, Names::OfFolders)).collect();
        if !(0..WAYS).any(|way| texts.iter().zip(&read).all(|(t, read)| *t == read[way])) {
            all.add(closely::folders(&texts.iter().collect::<Vec<_>>()));
        }
        if slashes {
            // As in `goes_to_by`, `\` alone always counts as the root.
            let slash = |f: &String| f.replace('\\', "/");
            let ways: Vec<_> = all.goes.iter().map(|way| way.iter().map(slash).collect()).collect();
            all.goes.extend(ways);
            for words in [&mut all.perhaps, &mut all.words] {
                let also: Vec<_> = words.iter().map(slash).collect();
                words.extend(also);
            }
        }
        all.goes = unique(all.goes);
        (all.perhaps, all.words) = (unique(all.perhaps), unique(all.words));
    }
    if slashes {
        let root = names_root(text);
        let slashed = |w: &Written| Written { changes: w.changes.slashed(root), own: w.own.as_ref().map(|own| own.slashed(root)) };
        let also: Vec<_> = all.each.iter().map(slashed).filter(|w| !w.changes.files.is_empty() || !w.changes.doubt.is_empty()).collect();
        all.each.extend(also);
    }
    (first, all)
}

/// With more names, a folder counts as a whole.
const MOST_NAMES: usize = 64;

/// Programs that only read the files they are given.
const READ: &[&str] = &[
    "cat", "less", "more", "head", "tail", "grep", "egrep", "fgrep", "rg", "ag", "diff", "cmp", "wc", "ls", "dir", "stat",
    "file", "test", "[", "echo", "printf", "type", "bat", "sort", "uniq", "nl", "cd", "find", "tree", "realpath", "gc",
    "get-content", "select-string", "sls", "get-childitem", "md5sum", "sha256sum",
];
// These only count for a closer look, since a refusal follows there.
const READ_TOO: &[&str] = &[
    "du", "df", "basename", "dirname", "readlink", "sha1sum", "sha512sum", "shasum", "b3sum", "cksum", "strings", "nm", "ldd", "od", "hexdump", "cut", "tr", "jq", "date",
    "pwd", "which", "get-item", "gi", "get-filehash", "test-path", "resolve-path", "split-path", "join-path", "measure-object", "write-output", "write-host",
];

/// Whether this program only reads, as far as a closer look has to know.
fn only_reads(name: &str) -> bool {
    READ.contains(&name) || READ_TOO.contains(&name)
}

/// Whether what xargs starts only reads: a program, or a script for a shell in one word.
fn starts_a_reader(word: &str) -> bool {
    tokens(word, '\\').iter().all(|words| {
        let plain: Vec<_> = words.iter().map(|t| t.text.to_lowercase()).collect();
        let writes = words.iter().any(|t| t.file && t.text != "/dev/null");
        !writes && !plain.iter().any(|w| w == "-delete" || w.starts_with("-exec") || w.starts_with("-ok")) && only_reads(program(&plain[starts(&plain).max(1) - 1]))
    })
}

fn changes_in(text: &str, how: How) -> Changes {
    let (closely, bash) = (how != How::Rules, how == How::Closed { bash: true });
    const READ_GIT: &[&str] = &["add", "blame", "commit", "diff", "grep", "log", "show", "status"];
    const MOVE: &[&str] = &[
        "mv", "cp", "rm", "rmdir", "rsync", "ln", "install", "rd", "del", "erase", "ri", "remove-item", "move", "move-item",
        "mi", "copy", "copy-item", "cpi", "xcopy", "robocopy", "ren", "rename", "rename-item", "rni",
    ];
    let moves = |w: &str| MOVE.contains(&program(w));
    // A letter in a group of short options, such as the `i` in `-Ei`.
    let short = |w: &str, c: char| w.starts_with('-') && !w.starts_with("--") && w.contains(c);
    // The braces that find and xargs put a name in don't end the command, and could be any name.
    let (written, text) = (text, text.replace("{}", "*"));
    // Whether each word that is only a `*` stands for what find puts there, and none for all that is in a folder.
    let only_put = closely && !written.split_whitespace().any(|w| w.trim_matches(['\'', '"', ';', ')']) == "*");
    let mut finds: HashMap<String, Vec<String>> = HashMap::new();
    let (mut found, mut moved, mut wild) = (Vec::new(), HashSet::new(), HashSet::new());
    // Those that are moved, deleted or replaced as a whole.
    let (mut gets, mut whole): (HashMap<_, Vec<_>>, HashSet<_>) = Default::default();
    // All words, and whether what a program moves or deletes may stand anywhere among them.
    let (mut all, mut anywhere, mut doubt) = (Vec::new(), false, Vec::new());
    // Whether xargs hands names to a program that may change them, and all words but the folders of a find that looks for certain names.
    let (mut handed, mut seeks) = (false, HashSet::new());
    for escape in ['\\', '`'] {
        // Names from code count as wildcards after all if what the code prints may get to a command that changes files.
        let outside = outside(&text, escape).filter(|o| is_clear(o));
        let passes_on = outside.as_ref().is_some_and(|o| o.replace("||", "").contains(['|', '(', '`', '$']));
        let (mut from_code, mut codes, mut others_read) = (Vec::new(), 0, true);
        // Whether a `cd` before went to a folder that is not known, and whether the last command only answers a question of the next.
        let (mut lost, mut answers) = (false, false);
        for mut words in tokens(&text, escape) {
            // The end of an `-exec` is `\;` in Bash, and a line goes on after a `\`. Read as in PowerShell, that would name the whole drive.
            words.retain(|t| !(bash && t.escapes));
            if closely && cfg!(windows) {
                closely::without_switches(&mut words);
            }
            if words.is_empty() {
                continue;
            }
            let plain: Vec<_> = words.iter().filter(|t| !t.file).map(|t| t.text.to_lowercase()).collect();
            let at = starts(&plain).max(1) - 1;
            let name = plain.get(at).map_or("", |w| program(w));
            let next = plain.get(at + 1).map_or("", String::as_str);
            let any = |f: &dyn Fn(&str) -> bool| plain.iter().any(|w| f(w));
            // Options and arguments with which a program that otherwise only reads writes a file.
            let writes = match name {
                "sort" | "tree" => any(&|w| short(w, 'o') || w.starts_with("--o")),
                // The second name is where it writes to.
                "uniq" => plain.iter().skip(at + 1).filter(|w| !w.starts_with('-') && w.parse::<u64>().is_err()).count() > 1,
                "find" => any(&|w| matches!(w, "-execdir" | "-ok" | "-okdir" | "-fprint" | "-fprint0" | "-fprintf" | "-fls")),
                "git" => any(&|w| w.starts_with("--output")),
                "sed" => any(&|w| short(w, 'i') || w.starts_with("--in-place")),
                _ => false,
            };
            // Behind a starter that was added later, all words still count, as they did when it was taken for the program.
            let reads = !writes
                && !plain[..at].iter().enumerate().any(|(i, w)| !led(i, w))
                && ((READ.contains(&name) || (closely && READ_TOO.contains(&name))) && !any(&|w| w == "-delete" || w == "-exec")
                    || name == "sed"
                    || (name == "git" && READ_GIT.contains(&next)));
            // It may also stand behind an option that takes a value, as in `sudo -u root mv a b`.
            let given: Vec<String> = words.iter().filter(|t| !t.file).map(|t| t.text.clone()).collect();
            let changes = |i: &usize| {
                let w = plain[*i].as_str();
                moves(w) || w.contains(' ') || matches!(program(w), "git" | "find" | "sed" | "sort" | "tree")
            };
            // As in `sudo /bin/mv a b`, where the path looks like an option of Windows.
            let paths = (1..at).filter(|i| plain[*i].starts_with('/') && plain[*i][1..].contains('/'));
            let others: Vec<_> = paths.chain(behind_options(&given)).filter(|i| *i != at).collect();
            let behind = others.iter().copied().filter(changes);
            let mut places: Vec<_> = (at < plain.len()).then_some(at).into_iter().chain(behind).take(MOST_PLACES + 1).collect();
            // Past that many, every word counts as replaced.
            let too_many = places.len() > MOST_PLACES;
            places.truncate(MOST_PLACES);
            // One that copies or moves tells what it replaces by where it puts things.
            let args: Vec<&str> = given.iter().map(String::as_str).collect();
            let mut replaces = too_many;
            let cut = words.last().is_some_and(|t| t.cut);
            // Whether a variable or another command gives it some of its names, and whether they all stand there as they are.
            let hides = lost || cut || given.iter().any(|w| w.contains(['$', '`']) || (w.contains(' ') && w.contains(['(', '{'])));
            lost |= hides && matches!(name, "cd" | "pushd" | "chdir" | "set-location" | "sl" | "push-location");
            // Folders of which it is known what is changed in them.
            let sought = if closely && !hides { closely::sought(&given) } else { None };
            let (places_sought, names_sought) = sought.unwrap_or_default();
            let starts_sought: HashSet<String> = given[places_sought.clone()].iter().flat_map(|w| parts(w)).collect();
            starts_sought.iter().for_each(|w| finds.entry(w.clone()).or_default().extend(names_sought.iter().cloned()));
            // The names in variables of known value are filled in later.
            let is_plain = !cut && !given.iter().any(|w| closely::without_known(w).contains(['$', '`', '(', ')', '{', '}', '[', '%']));
            if closely && !hides && is_seeker(&plain) {
                seeks.extend(starts_sought.iter().cloned());
            }
            if closely && plain[..at].iter().any(|w| matches!(program(w), "xargs" | "parallel")) {
                let last = behind_options(&given).end.max(at + 1).min(given.len()) - 1;
                let is_script = given[last].contains(char::is_whitespace);
                if !(if last == at && !is_script { reads } else { starts_a_reader(&given[last]) }) {
                    // A shell can make another path from the name that it gets, and so can a word.
                    let is_script = is_script || plain[..last].iter().any(|w| TAKE_SCRIPTS.contains(&program(w)) && program(w) != "xargs");
                    anywhere |= is_script || given[at..].iter().any(|w| w.contains('*') && w.contains(['/', '\\']));
                    handed = true;
                }
            }
            all.extend(given.iter().flat_map(|w| parts(w)));
            for &at in &places {
                let name = program(&plain[at]);
                let next = plain.get(at + 1).map_or("", String::as_str);
                // The program may also be in a script in quotes, as in `bash -c "mv a b"`.
                let inner = |w: &String| w.contains(' ') && commands(w).iter().any(|c| moves(&c[starts(c) - 1]));
                let takes = moves(name)
                    || inner(&plain[at])
                    || (name == "git" && matches!(next, "mv" | "rm"))
                    || (name == "find" && (any(&|w| w == "-delete")
                        || plain.windows(2).any(|w| (w[0].starts_with("-exec") || w[0].starts_with("-ok")) && moves(&w[1]))));
                // What it gets can come from a list that another program makes.
                let piped = (words[0].piped && !answers) || plain[..at].iter().any(|w| matches!(program(w), "xargs" | "parallel"));
                // These add no names of their own.
                let alone = plain[..at].iter().all(|w| matches!(program(w), "sudo" | "env" | "nohup" | "time" | "nice" | "command"));
                anywhere |= takes && (hides || piped);
                let puts = match name {
                    "git" if next == "mv" => Some(replaced("mv", &args[(at + 2).min(args.len())..])),
                    "cp" | "mv" | "rsync" | "ln" | "install" | "move" | "move-item" | "mi" | "copy" | "copy-item" | "cpi"
                    | "xcopy" | "robocopy" => Some(replaced(name, &args[at + 1..])),
                    _ => None,
                };
                replaces |= takes && puts.is_none();
                let into = if is_plain && alone { into(name, &args[at + 1..]) } else { None };
                // Where the names come from elsewhere, all that is in the folder may be replaced, but not the folder itself.
                let gets_any = (closely && into.is_none() && (hides || piped || !alone)).then(|| folder_for(name, &args[(at + 1).min(args.len())..])).flatten();
                for file in puts.into_iter().flatten() {
                    found.push(file.clone());
                    wild.insert(file.clone());
                    match &into {
                        Some((to, names)) if *to == file => gets.entry(file.clone()).or_default().extend(names.iter().cloned()),
                        _ if gets_any.as_ref() == Some(&file) => {
                            doubt.push(file);
                            continue;
                        }
                        _ => _ = whole.insert(file.clone()),
                    }
                    moved.insert(file);
                }
            }
            answers = name == "yes" || (name == "echo" && matches!(next, "y" | "n" | "yes" | "no"));
            let all_places: Vec<_> = std::iter::once(at).chain(others).take(MOST_PLACES).filter(|i| *i < args.len()).collect();
            let takes_out = all_places.iter().any(|i| unpacks(program(&plain[*i]), &args[i + 1..]));
            let is_find = all_places.iter().any(|i| program(&plain[*i]) == "find");
            // Where a list in braces cuts find off from what it does, that stands later in the text.
            anywhere |= hides && (takes_out || (is_find && ["-delete", "-exec", "-ok"].iter().any(|o| text.contains(o)) && (cut || lets_change(&plain))));
            anywhere |= name == "parallel" && any(&moves);
            if takes_out || (is_find && lets_change(&plain)) {
                // The folder may stand right after its option, as in `-C/a` and `--directory=/a`.
                let value = |w: &str| match w.split_once(['=', ':']).filter(|_| w.starts_with('-')) {
                    Some((_, value)) => value.to_string(),
                    None => ["-C", "-d", "-o"].iter().find_map(|o| w.strip_prefix(o)).unwrap_or(w).to_string(),
                };
                let is_put = |w: &str| is_find && only_put && w == "*";
                let some = given.iter().enumerate().filter(|(i, w)| !places_sought.contains(i) && !is_put(w));
                doubt.extend(some.map(|(_, w)| value(w)).filter(|w| !w.is_empty()));
            }
            if matches!(name, "curl" | "wget") {
                // As in `-o/a/b` and `-sLo/a/b`.
                let after = |w: &String| w.strip_prefix('-').filter(|w| !w.starts_with('-'))?.split_once(['o', 'O']).map(|(_, file)| file.to_string());
                let files: Vec<_> = given.iter().filter_map(after).filter(|f| !f.is_empty()).flat_map(|f| parts(&f).collect::<Vec<_>>()).collect();
                wild.extend(files.iter().cloned());
                found.extend(files);
            }
            let is = |names: &[&str]| places.iter().any(|at| names.contains(&program(&plain[*at])));
            let (sorts, edits) = (is(&["sort", "tree"]), is(&["sed"]));
            let code = if outside.is_some() { code(&words) } else { vec![] };
            codes += usize::from(!code.is_empty());
            // The `e` command of sed runs what it reads.
            others_read &= (reads && !edits) || !code.is_empty() || words.iter().all(|t| t.sum);
            for (i, t) in words.iter().enumerate().filter(|(_, t)| t.file || !reads) {
                // A script in quotes holds commands of its own.
                let inner = t.text.split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '(' | ')')).flat_map(parts);
                let names: Vec<_> = parts(&t.text).chain(inner).collect();
                if replaces && !t.file {
                    let all = || names.iter().filter(|n| !starts_sought.contains(*n)).cloned();
                    moved.extend(all());
                    whole.extend(all());
                }
                if code.contains(&i) {
                    from_code.extend(names.iter().cloned());
                } else if !t.sum {
                    wild.extend(names.iter().cloned());
                }
                found.extend(names);
                // As in `sort -oFILE`.
                if sorts && short(&t.text, 'o') {
                    let files: Vec<_> = t.text.split_once('o').into_iter().flat_map(|(_, file)| parts(file)).collect();
                    wild.extend(files.iter().cloned());
                    found.extend(files);
                }
            }
            // The `w FILE` command of sed writes, also where sed otherwise only reads. Whatever follows a `w` counts, up
            // to the end of the line, but not after very many of them.
            if edits {
                for line in words.iter().flat_map(|t| t.text.lines()) {
                    let after = line.rmatch_indices('w').take(32).map(|(i, _)| line[i + 1..].trim());
                    let files: Vec<_> = after.filter(|f| !f.is_empty()).map(String::from).collect();
                    wild.extend(files.iter().cloned());
                    found.extend(files);
                }
            }
        }
        // With two pieces of code, one may run what the other prints.
        if passes_on && (codes > 1 || !others_read) {
            wild.extend(from_code);
        }
    }
    if anywhere {
        doubt.append(&mut all);
    } else if handed {
        found.extend(seeks.iter().cloned());
        doubt.extend(all.into_iter().filter(|w| !seeks.contains(w)));
    }
    gets.retain(|file, _| !whole.contains(file));
    Changes { files: unique(found), moved, wild, gets, doubt: unique(doubt), finds }
}

/// Whether find hands what it finds to a program that may change it.
fn lets_change(words: &[String]) -> bool {
    const READ: &[&str] = &[
        "cat", "head", "tail", "grep", "egrep", "fgrep", "rg", "diff", "cmp", "wc", "ls", "stat", "file", "test", "echo", "printf", "du", "basename", "dirname", "realpath",
        "readlink", "md5sum", "sha1sum", "sha256sum", "shasum", "b3sum", "strings", "nm", "ldd", "xxd", "od", "hexdump", "awk", "sort",
    ];
    let edits = words.iter().any(|w| w.starts_with("-i") || (w.starts_with('-') && !w.starts_with("--") && w.contains('i') && w.len() < 5) || w.starts_with("--in-place"));
    let runs = words.windows(2).filter(|w| w[0].starts_with("-exec") || w[0].starts_with("-ok"));
    let runs = runs.map(|w| if matches!(w[1].as_str(), "sudo" | "env" | "nice") { "" } else { program(&w[1]) });
    // Behind these, the program is the next word.
    let behind = words.windows(3).filter(|w| w[0].starts_with("-exec") && matches!(w[1].as_str(), "sudo" | "env" | "nice")).map(|w| program(&w[2]));
    runs.filter(|name| !name.is_empty()).chain(behind).any(|name| !READ.contains(&name) && (name != "sed" || edits))
}

/// Whether a program with these arguments takes files out of an archive, which can have any names.
fn unpacks(name: &str, args: &[&str]) -> bool {
    let first = args.first().copied().unwrap_or("");
    match name {
        "tar" | "bsdtar" => {
            (!first.starts_with('-') && first.contains('x'))
                || args.iter().any(|w| (w.starts_with('-') && !w.starts_with("--") && w.contains('x')) || w.starts_with("--extr") || *w == "--get")
        }
        "7z" | "7za" | "7zz" | "unrar" => matches!(first, "x" | "e"),
        _ => matches!(name, "unzip" | "expand-archive"),
    }
}

/// Whether this is a find that does nothing itself with what it finds.
fn is_seeker(words: &[String]) -> bool {
    words.iter().any(|w| program(w) == "find") && !words.iter().any(|w| ["-exec", "-ok", "-delete", "-fprint", "-fls"].iter().any(|a| w.starts_with(a)))
}

/// The folder that a program copies or moves things into.
fn folder_for(name: &str, args: &[&str]) -> Option<String> {
    let short = |w: &str, all: &[char]| w.starts_with('-') && !w.starts_with("--") && w.contains(all);
    // With these, a link to a folder is replaced itself, or more or less than the last name of a path goes there.
    const MORE: &[&str] = &["--no-t", "--no-d", "--parents", "--rel", "--files-from", "-con"];
    let odd = match name {
        "ln" => args.iter().any(|w| short(w, &['T', 'n', 'h'])),
        "mv" => args.iter().any(|w| short(w, &['T', 'h'])),
        "cp" | "install" => args.iter().any(|w| short(w, &['T'])),
        "rsync" => args.iter().any(|w| short(w, &['R'])),
        "copy-item" | "cpi" | "move-item" | "mi" => false,
        _ => true,
    };
    let to = targets(name, args);
    let [to] = to[..] else { return None };
    let is_odd = odd || args.iter().any(|w| MORE.iter().any(|m| w.to_lowercase().starts_with(m))) || parts(to).ne([to.to_string()]);
    (!is_odd).then(|| to.to_string())
}

/// The same with the names that they get there. Only where both stand there in full.
fn into(name: &str, args: &[&str]) -> Option<(String, Vec<String>)> {
    let to = folder_for(name, args)?;
    let from: Vec<_> = operands(name, args).iter().filter(|w| **w != to).flat_map(|w| parts(w)).take(MOST_NAMES + 1).collect();
    let named = |w: &String| {
        // With a slash at the end, some copy what is in the folder, and rsync does so for `host::folder` and `rsync://host/folder`.
        let last = w.rsplit(['/', '\\', ':']).next()?;
        (!w.contains("::") && !w.contains("://") && last.contains(|c: char| c.is_alphanumeric() || matches!(c, '*' | '?'))).then(|| last.to_string())
    };
    let names: Vec<_> = from.iter().map(named).collect::<Option<_>>()?;
    (1..=MOST_NAMES).contains(&names.len()).then_some((to, names))
}

/// The words of a command, by number, that are code in which `*`, `?` and `[` stand for no files, as in
/// `sqlite3 db 'select * from t'`. Only for programs known not to expand them, and only what they take as code: another
/// argument, as in `awk -v c='rm *' 'BEGIN { system(c) }'`, may be a command by its content.
fn code(words: &[Token]) -> Vec<usize> {
    const BEFORE: &[&str] = &[
        "sudo", "env", "nohup", "time", "command", "exec", "timeout", "then", "do", "else", "if", "while", "until", "elif", "!",
    ];
    let all: Vec<_> = words.iter().enumerate().filter(|(_, t)| !t.file).collect();
    let sets = |w: &str| w.split_once('=').is_some_and(|(n, _)| n.chars().all(|c| c.is_alphanumeric() || c == '_'));
    // No options, since the word after one may be its value and not the program.
    let before = |w: &str| BEFORE.contains(&w) || w.parse::<u64>().is_ok() || sets(w);
    let Some(at) = all.iter().position(|(_, t)| !before(&t.text)) else { return vec![] };
    let (name, rest) = (program(&all[at].1.text).to_lowercase(), &all[at + 1..]);
    let version = name.strip_prefix("python").or(name.strip_prefix("py"));
    let mut found = Vec::new();
    if version.is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.')) {
        // After the name of a file, `-c` is an option of that program.
        let flag = |w: &str| matches!(w, "-B" | "-E" | "-I" | "-O" | "-P" | "-q" | "-s" | "-S" | "-u" | "-v");
        let mut rest = rest.iter().skip_while(|(_, t)| flag(&t.text));
        found.extend(rest.next().filter(|(_, t)| t.text == "-c").and(rest.next()));
    } else if matches!(name.as_str(), "awk" | "gawk" | "mawk" | "nawk") {
        let mut rest = rest.iter();
        while let Some(word) = rest.next() {
            match word.1.text.as_str() {
                "-F" | "-v" => _ = rest.next(),
                w if w.starts_with("-F") || w.starts_with("-v") => {}
                // Others may load or run something.
                w if w.starts_with('-') => break,
                _ => {
                    found.push(word);
                    break;
                }
            }
        }
    } else if name == "jq" {
        found.extend(rest);
    } else if name == "sqlite3" {
        // A line with a dot first is no SQL. `.shell` runs a command, and `.once |sh` one with what the SQL prints.
        let mut dots = rest.iter().flat_map(|(_, t)| t.text.split(['\n', '\r'])).filter(|l| l.trim_start().starts_with('.'));
        if !dots.any(|l| l.contains(['|', '*', '?', '['])) {
            found.extend(rest);
        }
    }
    found.into_iter().filter(|(_, t)| only_operators(t)).map(|(i, _)| *i).collect()
}

/// Whether each `*`, `?` and `[` in this piece of code stands outside the texts in it. One in a text may be for a shell, as
/// in `os.system("rm *")`. Where it is not sure what is a text, the answer is no.
fn only_operators(t: &Token) -> bool {
    // A variable could hold the quotes. A comment is no operator, and `@/rm *.md/` is a text in gawk.
    let unsure = t.bare || t.live.contains(['$', '`']) || ["#", "\\", "/*", "--", "@"].iter().any(|s| t.text.contains(s));
    let quoted = t.text.contains(['\'', '"']);
    // A quote can stand in a pattern of awk, in a name in SQL, and in a longer quote of Python.
    if unsure || (quoted && (t.text.contains(['/', '[']) || t.text.contains("'''") || t.text.contains("\"\"\""))) {
        return false;
    }
    let mut quote = None;
    for c in t.text.chars() {
        match quote {
            Some(q) if q == c => quote = None,
            Some(_) if matches!(c, '*' | '?' | '[') => return false,
            None if matches!(c, '\'' | '"') => quote = Some(c),
            _ => {}
        }
    }
    quote.is_none()
}

/// The text without what is in quotes, but with the `$` of variables there. `None` if it is not sure where quotes end.
fn outside(text: &str, escape: char) -> Option<String> {
    let (mut all, mut quote, mut sum_to) = (String::new(), None, 0);
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        let rest = &text[at..];
        // PowerShell takes these for the plain ones.
        if matches!(c, '\u{2018}'..='\u{201e}') {
            return None;
        } else if c == escape && quote != Some('\'') {
            chars.next();
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
                all.push(c);
            } else if q == '"' && matches!(c, '$' | '`') {
                // Quotes in these begin anew.
                if c == '`' || rest.starts_with("$(") || rest.starts_with("${") {
                    return None;
                }
                all.push(c);
            }
        } else if let Some(len) = sum(rest) {
            sum_to = at + len;
        } else if at >= sum_to {
            quote = matches!(c, '\'' | '"').then_some(c);
            all.push(c);
        }
    }
    quote.is_none().then_some(all)
}

/// Whether the text outside quotes has nothing that lets quotes end elsewhere in one of the shells, such as `$'\''`, a
/// comment or a here-document, that gives a program another meaning, or that writes to a file whose name is worked out.
fn is_clear(outside: &str) -> bool {
    let text: String = outside.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    let short = |w: &str| w.eq_ignore_ascii_case("sal") || w.eq_ignore_ascii_case("nal");
    !["$'", "@'", "@\"", "#", "<<", "--%", "alias", "hash", ">$", ">("].iter().any(|s| text.contains(s))
        && !outside.split(|c: char| !c.is_alphanumeric()).any(short)
}

/// How long the sum is that this text begins with, such as `$((2 * 3))`. It must begin with a number or a variable:
/// PowerShell runs `$((rm * 2))` as a command.
fn sum(text: &str) -> Option<usize> {
    let rest = text.strip_prefix("$((")?;
    let inner = &rest[..rest.find(|c: char| !(c.is_ascii_alphanumeric() || " _$+-*/%".contains(c)))?];
    let first = inner.trim_start_matches(' ').split([' ', '+', '-', '*', '/', '%']).next()?;
    let begins = match first.strip_prefix('$') {
        Some(name) => name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && !name.contains('$'),
        None => !first.is_empty() && first.bytes().all(|b| b.is_ascii_digit()),
    };
    (begins && rest[inner.len()..].starts_with("))")).then_some(inner.len() + 5)
}

/// Programs of Windows have options such as `/Y`.
fn is_option(name: &str, word: &str) -> bool {
    word.starts_with('-') || (matches!(name, "copy" | "move" | "xcopy" | "robocopy") && word.starts_with('/') && !word[1..].contains('/'))
}

/// The arguments of a program that copies or moves which are no options, and no values of options, as in `install a b -m 644`.
fn operands<'a>(name: &str, args: &[&'a str]) -> Vec<&'a str> {
    // The last letter of a group takes the next word if none before it takes the rest of the group.
    let group = |w: &str, letters: &[char]| {
        w.strip_prefix('-').is_some_and(|g| !g.starts_with('-') && g.ends_with(letters) && g.find(letters) == g.char_indices().last().map(|(i, _)| i))
    };
    const RSYNC: &[&str] = &[
        "--exclude", "--include", "--exclude-from", "--include-from", "--files-from", "--filter", "--rsh", "--rsync-path", "--bwlimit", "--max-size", "--min-size", "--timeout",
        "--contimeout", "--port", "--log-file", "--compare-dest", "--copy-dest", "--link-dest", "--backup-dir", "--suffix", "--partial-dir", "--temp-dir", "--chmod", "--chown",
        "--out-format", "--compress-level", "--password-file", "--block-size", "--modify-window", "--max-delete",
        "--info", "--debug", "--iconv", "--usermap", "--groupmap", "--remote-option", "--log-file-format", "--write-batch", "--only-write-batch", "--read-batch",
        "--compress-choice", "--checksum-choice", "--checksum-seed", "--skip-compress", "--stop-after", "--stop-at", "--address", "--sockopts", "--outbuf", "--protocol",
        "--max-alloc", "--copy-as", "--early-input",
    ];
    // The options of PowerShell that are only switched on, as far as they have to be written. All others take a value.
    const SWITCHES: &[&str] = &["-r", "-fo", "-verb", "-vb", "-pas", "-wh", "-wi", "-conf", "-cf", "-cont", "-db", "-deb", "-us"];
    // Their names may be cut short.
    let long = |w: &str, all: &[&str]| w.len() > 3 && all.iter().any(|o| o.starts_with(w));
    let takes = |w: &str| match name {
        // In PowerShell, some of these are its own commands.
        _ if ["-erroraction", "-ea"].contains(&w.to_lowercase().as_str()) => true,
        "cp" | "mv" | "ln" => long(w, &["--suffix"]) || (name == "cp" && w.starts_with("--no-p") && long(w, &["--no-preserve"])) || group(w, &['S', 't']),
        "install" => long(w, &["--suffix", "--mode", "--owner", "--group"]) || group(w, &['S', 'm', 'o', 'g', 't']),
        "rsync" => RSYNC.contains(&w) || group(w, &['e', 'f', 'B', 'T', 'M']),
        "copy-item" | "cpi" | "move-item" | "mi" => w.starts_with('-') && !w.contains(':') && !SWITCHES.iter().any(|o| w.to_lowercase().starts_with(o)),
        _ => false,
    };
    let end = args.iter().position(|w| *w == "--").unwrap_or(args.len());
    let is_name = |i: usize| i > end || (i < end && !is_option(name, args[i]) && !(i > 0 && takes(args[i - 1])));
    let mut all: Vec<_> = (0..args.len()).filter(|i| is_name(*i)).map(|i| args[i]).collect();
    // What stands behind an option that names it in PowerShell is one of the files.
    let named = |w: &str| ["-pat", "-lit", "-ps"].iter().any(|o| w.to_lowercase().starts_with(o));
    let files = args.windows(2).filter(|w| name.contains('-') && named(w[0])).map(|w| w[1]);
    all.splice(0..0, files);
    all
}

/// Where a program that copies or moves puts things.
fn targets<'a>(name: &str, args: &[&'a str]) -> Vec<&'a str> {
    let unix = matches!(name, "cp" | "mv" | "ln" | "install");
    let plain = operands(name, args);
    let short = |w: &str, c: char| w.starts_with('-') && !w.starts_with("--") && w.contains(c);
    // Options that name the folder to put things in: `-t`, also in a group, `--target-directory` and `-Destination`.
    let mut to: Vec<&str> = Vec::new();
    for (i, w) in args.iter().enumerate().take_while(|(_, w)| **w != "--").filter(|(_, w)| w.starts_with('-') && name != "rsync") {
        let (option, value) = w.split_once(['=', ':']).map_or((*w, None), |(o, v)| (o, Some(v)));
        let long = option.len() > 2 && ["--target-directory", "-destination"].iter().any(|o| o.starts_with(&option.to_lowercase()));
        // After these letters the rest of the group is their value.
        let group = w.split_once('t').filter(|(o, _)| unix && short(w, 't') && !o.contains(['S', 'm', 'o', 'g']));
        let value = if long { value } else if let Some((_, v)) = group { Some(v).filter(|v| !v.is_empty()) } else { continue };
        to.extend(value.or(args.get(i + 1).copied()));
    }
    if to.is_empty() {
        to.extend(match plain[..] {
            // These then put it in the folder they are in.
            [_] if matches!(name, "ln" | "copy" | "copy-item" | "cpi" | "xcopy" | "robocopy") => Some("."),
            // Names of files follow.
            _ if name == "robocopy" => plain.get(1).copied(),
            _ => plain.last().copied(),
        });
    }
    to
}

/// What a program that copies or moves may replace or take away, by its arguments: where it puts things, and what it moves.
fn replaced(name: &str, args: &[&str]) -> Vec<String> {
    let moves = matches!(name, "mv" | "move" | "move-item" | "mi");
    let unix = matches!(name, "cp" | "mv" | "ln" | "install");
    let short = |w: &str, c: char| w.starts_with('-') && !w.starts_with("--") && w.contains(c);
    let plain = operands(name, args);
    let to = targets(name, args);
    // With these the content of a folder, or more than the last name of a path, goes there.
    let more = matches!(name, "xcopy" | "robocopy")
        || args.iter().any(|w| ["--no-t", "--parents", "--relative", "--files-from"].iter().any(|o| w.starts_with(o)))
        || args.iter().any(|w| (unix && short(w, 'T')) || (name == "rsync" && short(w, 'R')));
    let targets: HashSet<&str> = to.iter().copied().collect();
    let from: Vec<_> = plain.iter().filter(|w| !targets.contains(*w)).flat_map(|w| parts(w)).collect();
    // The name that each gets there, unless that is not known or it stands for what is in a folder.
    let named = |w: &String| {
        // With a slash at the end, rsync and the cp of macOS copy what is in the folder.
        let content = w.ends_with('/') && (name == "rsync" || (name == "cp" && cfg!(target_os = "macos")));
        let last = w.trim_end_matches(['/', '\\']).rsplit(['/', '\\', ':']).next().unwrap_or("");
        let known = last.contains(char::is_alphanumeric) && !last.contains(['*', '?', '[', '$', '%']);
        (known && !content).then(|| last.to_string())
    };
    let names: Option<Vec<_>> = from.iter().map(named).collect();
    // More than one place is a mistake, and all names in all places could be very many.
    let names = names.filter(|n| !more && !n.is_empty() && to.len() == 1);
    let mut found = Vec::new();
    for to in to {
        match &names {
            // Such a folder is there already, so it only gets something new in it.
            Some(names) if to.chars().all(|c| matches!(c, '.' | '~' | '/' | '\\')) => {
                found.extend(names.iter().map(|n| format!("{}/{n}", to.trim_end_matches(['/', '\\']))));
            }
            _ => found.extend(parts(to)),
        }
    }
    if moves || args.iter().any(|w| w.starts_with("--remove-s")) {
        found.extend(from);
    }
    found
}

/// The folders that a command goes to, in order, for finding what its other words stand for. There is a list for each way
/// to read the command, since it is not known which shell runs it.
pub fn goes_to(text: &str) -> Vec<Vec<String>> {
    goes_to_by(text).1
}

/// The same in both parts, as in `files_by`.
pub(crate) fn goes_to_by(text: &str) -> (Vec<Vec<String>>, Vec<Vec<String>>) {
    let texts = homes(text).into_iter().chain([home(text, Names::OfFolders)]).collect();
    // Here `\` alone always counts as the root, since `cd \;` in PowerShell goes there and no `\;` of find stands behind a `cd`.
    let slash = |way: &Vec<String>| Some(way.iter().map(|f| f.replace('\\', "/")).collect());
    in_each(texts, ways_to, slash, like_windows(text))
}

/// The same for a text in which the home folder is `~` already.
fn ways_to(text: &str) -> Vec<Vec<String>> {
    ['\\', '`'].map(|escape| {
        let mut found = Vec::new();
        go(text, escape, false, 0, &mut found);
        found
    }).into()
}

/// Programs that go to another folder.
const GO: &[&str] = &["cd", "chdir", "pushd", "sl", "set-location", "push-location"];

/// Finds them also in scripts within the text. `inside` says that the text begins in the middle of a command.
fn go(text: &str, escape: char, inside: bool, depth: u32, found: &mut Vec<String>) {
    for (i, command) in tokens(text, escape).into_iter().enumerate() {
        let cut = command.last().is_some_and(|t| t.cut && !t.text.ends_with('$'));
        let words: Vec<_> = command.into_iter().filter(|t| !t.file).map(|t| t.text).collect();
        let Some(at) = starts(&words).checked_sub(1) else { continue };
        let name = program(&words[at]).to_lowercase();
        if GO.contains(&name.as_str()) && !(inside && i == 0) {
            // The `/d` of cmd also changes the drive.
            let option = |w: &str| w.starts_with('-') || (cfg!(windows) && w.eq_ignore_ascii_case("/d"));
            let rest = &words[at + 1..];
            // A bare `cd` goes home. `cd -` goes back to where the command was before.
            let home = (name == "cd" && rest.is_empty()).then(|| "~".into());
            found.extend(rest.iter().find(|w| !option(w)).cloned().or(home));
            // What stands in brackets says where, and that is not known.
            found.extend(cut.then(|| "$".into()));
        }
        if depth < 4 {
            let before = &words[..behind_options(&words).end.max(at + 1)];
            let scripts = before.iter().any(|w| TAKE_SCRIPTS.contains(&program(w).to_lowercase().as_str()));
            for (i, w) in words.iter().enumerate().filter(|(_, w)| w.contains(char::is_whitespace)) {
                // What is only text for its program, such as a message, may still hold commands after a `;` or `$(`. A
                // here-document ends with a line break, and each of its lines may be one.
                let inside = !scripts && i > at && !w.ends_with('\n') && !w.trim_start().starts_with(ends);
                go(w, escape, inside, depth + 1, found);
            }
        }
    }
}

fn unique<T: Clone + Eq + Hash>(mut all: Vec<T>) -> Vec<T> {
    let mut seen = HashSet::new();
    all.retain(|f| seen.insert(f.clone()));
    all
}

/// The names in a word such as `file=@a,b`, or `x>>a`. A name can hold `@`, `=` and `,` itself, as folders of npm do, so
/// what is cut at them also counts whole, and from each of its first few on.
fn parts(word: &str) -> impl Iterator<Item = String> + '_ {
    let cut = word.split(['=', '@', ',', ';', '<', '>']);
    // Longer texts are no paths.
    let lists = word.split([';', '<', '>']).filter(|list| list.len() < 1000 && list.contains(['=', '@', ',']));
    let whole = lists.flat_map(|list| {
        let items = list.contains(',').then(|| list.split(','));
        items.into_iter().flatten().chain([list])
    });
    let whole = whole.flat_map(|name| {
        let after = name.match_indices(['=', '@']).take(8).map(|(at, _)| &name[at + 1..]);
        std::iter::once(name).chain(after)
    });
    cut.chain(whole).map(str::trim).filter(|p| !p.is_empty()).map(String::from)
}

/// Whether a word looks like a path, and not like any other word.
fn is_path(word: &str) -> bool {
    word.contains(['/', '\\', '.', '~'])
}

/// The text with each way to name the home folder as `~`, such as `$HOME`, `${env:USERPROFILE}` and `%USERPROFILE%`, in
/// each way it may be read: first with `~name` and the like as they are, then with them read as Bash does, and with names
/// that Bash leaves as they are. A folder can have such a name, so `'~1/../a'` may be in the project. Mostly these are all
/// the same.
fn homes(text: &str) -> [String; WAYS] {
    if !text.contains(['~', '$', '%']) {
        return std::array::from_fn(|_| text.into());
    }
    [home(text, Names::OfHome), home(&tildes(text), Names::OfHome), home(text, Names::AsWritten)]
}

const WAYS: usize = 3;

/// What names such as `$HOME` and `~` stand for.
#[derive(Clone, Copy, PartialEq)]
enum Names {
    /// All for the home folder.
    OfHome,
    /// For a folder of that name where Bash surely takes them so, as in `'$HOME'`. Where that is not sure, only those that lead
    /// out of it again with `..`. Else each file in the home folder would count as one in the project.
    AsWritten,
    /// The same, but where it is not sure, they always do. For folders that a command goes to, as the `..` may come later.
    OfFolders,
}

fn home(text: &str, names: Names) -> String {
    let literal = names != Names::OfHome;
    // From where on it is not known where quotes end, since one of these may hold a quote that is none.
    let unsure = if has_text_to_read(text) {
        0
    } else if text.contains('#') || text.contains("$'") {
        text.find('\'').unwrap_or(text.len())
    } else {
        text.len()
    };
    // Then it is not known which shell reads the names that Bash doesn't know.
    let windows = literal && (cfg!(windows) || like_windows(text));
    let mut reader = Reader::new(text);
    let (mut all, mut from) = (String::with_capacity(text.len()), 0);
    // The quote that is open, where it began, and where a character with an escape before it stands.
    let (mut quote, mut began, mut escaped) = (None, 0, None);
    let mut room = 400_000;
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        if windows {
            reader.see(at, c, quote);
        }
        match c {
            '\\' if literal && quote != Some('\'') => {
                escaped = Some(at + 1);
                if !text[at + 1..].starts_with(['~', '$']) {
                    chars.next();
                }
            }
            '\'' | '"' if quote.is_none() => (quote, began) = (Some(c), at),
            '\'' | '"' if quote == Some(c) => quote = None,
            '$' | '%' if at >= from => {
                let Some(len) = home_at(&text[at..]) else { continue };
                let mark = text[..at].chars().next_back().filter(|c| SIGNS.contains(c));
                let mut out = || names == Names::OfFolders || leads_out(&text[at + len..], mark, &mut room);
                let escaped = escaped == Some(at);
                let stays = literal && if c == '%' || text[at..at + len].contains(':') {
                    // On Windows, Bash makes something else of `$env:HOME`, unless it is told to leave it. PowerShell knows it.
                    let kept = !cfg!(windows) || c == '%' || escaped || quote == Some('\'');
                    let before = if quote.is_some() { began } else { at };
                    !windows || (kept && out() && !reader.knows_name(before, c == '%'))
                } else {
                    (mark == Some('\'') && quote == mark)
                        || (escaped && quote.is_none())
                        // A program or shell that gets this may have quotes and escapes of its own.
                        || (mark.is_some() && (quote == Some('\'') || escaped || at > unsure) && out())
                };
                if !stays {
                    all += &text[from..at];
                    all.push('~');
                    from = at + len;
                }
            }
            // A quote on either side of it is enough, or an escape before it.
            '~' if literal => {
                let before = text[..at].ends_with(['\'', '"', '\\']);
                if before || (text[at + 1..].starts_with(['\'', '"']) && !is_in_word(text, at)) {
                    all += &text[from..at];
                    all += "./";
                    from = at;
                }
            }
            _ => {}
        }
    }
    all + &text[from..]
}

/// Whether a command holds a text for a program to read, as with `<<E`. In `1<<4` it is a number, and `<<<` takes one word.
fn has_text_to_read(command: &str) -> bool {
    command.match_indices("<<").any(|(at, _)| {
        let (before, after) = (command[..at].chars().next_back(), command[at + 2..].chars().next());
        let is_number = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
        before != Some('<') && after != Some('<') && !(is_number(before) && is_number(after))
    })
}

/// Which program gets the words at some point of a text, where that is sure. For names of the home folder that Bash leaves as
/// they are: only the program that is started can know them. What else the command names doesn't count, as in `cat a.exe %HOME%`.
struct Reader<'a> {
    text: &'a str,
    /// Where the command began. `None` where its words may be for another program, as behind `>` and `)`.
    from: Option<usize>,
    /// Its program, once that was looked for. It is only looked for once, so that a long command doesn't take long.
    program: Option<Option<String>>,
    before: char,
    /// From the first quote or joined line on, it may not be known where these end, as with `# it's`. Then no program is sure.
    unsure: usize,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str) -> Self {
        let unsure = if has_text_to_read(text) {
            0
        } else if text.contains('#') || text.contains("$'") {
            // At the end of a comment, a backslash joins no lines, so the next one is a command of its own.
            [text.find(['\'', '"']), text.find("\\\n")].into_iter().flatten().min().unwrap_or(text.len())
        } else {
            text.len()
        };
        Self { text, from: Some(0), program: None, before: ' ', unsure }
    }

    /// The next character, but not one with an escape before it. `quote` is the one that is open there.
    fn see(&mut self, at: usize, c: char, quote: Option<char>) {
        let to_file = matches!(self.before, '<' | '>');
        self.before = c;
        match (quote, c) {
            (None, ';' | '&' | '|' | '\n' | '(') if !to_file => (self.from, self.program) = (Some(at + 1), None),
            (None, ')' | '`' | '<' | '>') => self.from = None,
            // Quotes in these begin anew.
            (Some('"'), '`' | '$') if c == '`' || self.text[at + 1..].starts_with(['(', '{']) => self.unsure = 0,
            _ => {}
        }
    }

    /// Whether the word that begins here goes to one that knows the name in it: cmd.exe `%USERPROFILE%`, and PowerShell
    /// `$env:USERPROFILE`. Where that is not sure, the answer is no.
    fn knows_name(&mut self, at: usize, percent: bool) -> bool {
        let Some(from) = self.from.filter(|_| at <= self.unsure) else { return false };
        let program = self.program.get_or_insert_with(|| sure_program(&self.text[from..at]));
        program.as_ref().is_some_and(|p| if percent { p == "cmd.exe" } else { p.starts_with("pwsh") || p.starts_with("powershell") })
    }
}

/// The program that a command surely starts, in lower case and without its folder, also behind `sudo`, `timeout 5` and the
/// like. `command` is its text up to some later word.
fn sure_program(command: &str) -> Option<String> {
    // Not the shells and others that may take a word for a script or a host.
    const BEFORE: &[&str] = &[
        "sudo", "doas", "env", "nohup", "time", "command", "exec", "xargs", "nice", "timeout", "stdbuf", "setsid", "then", "do",
        "else", "!", "if", "while", "until", "elif",
    ];
    // `{ a; }`, but not `{a,b}`, which is two words.
    if command.trim_start().strip_prefix('{').is_some_and(|c| !c.starts_with(char::is_whitespace)) {
        return None;
    }
    let commands = tokens(command, '\\');
    let mut words = commands.first()?.iter().map(|t| t.text.as_str());
    // The starter so far, and whether the last word was an option that may take the next one as its value.
    let (mut starter, mut option) = ("", false);
    let sets = |w: &str| w.split_once('=').is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == '_'));
    let program = loop {
        let word = words.next()?;
        if word.starts_with('-') && !starter.is_empty() {
            let own = WITH_VALUES.iter().position(|(name, ..)| *name == starter).map_or(0, |i| 1 << i);
            let value = takes_value(own, word);
            option = !value && word != "--";
            if value {
                words.next()?;
            }
        } else if let Some(name) = BEFORE.iter().find(|b| **b == word.rsplit('/').next().unwrap_or(word)) {
            (starter, option) = (name, false);
        } else if !(sets(word) || (starter == "timeout" && word.starts_with(|c: char| c.is_ascii_digit()))) {
            break word;
        }
    };
    // Its name may go on after this text.
    let whole = words.next().is_some() || (commands.len() == 1 && command.ends_with(char::is_whitespace));
    (whole && !option).then(|| program.rsplit(['/', '\\']).next().unwrap_or(program).to_lowercase())
}

/// Whether a path that goes on with this text leads out of its first folder with `..`. `mark` is the quote before that, if any.
/// `room` is how many characters may still be looked at for one command. Without any left, the answer is yes.
fn leads_out(rest: &str, mark: Option<char>, room: &mut usize) -> bool {
    let quote = |c: char| Some(c).filter(|c| matches!(c, '\'' | '"'));
    let (mut open, mut last, mut dots) = (mark.and_then(quote), ' ', 0);
    // No path is longer than that. What the shell takes out doesn't count.
    let mut path = 4096;
    for c in rest.chars() {
        let Some(left) = room.checked_sub(1) else { return true };
        *room = left;
        if c == '\n' && last == '\\' {
            last = c;
            continue;
        }
        if open.is_none() {
            open = quote(c);
        } else if open == Some(c) {
            open = None;
        }
        if open.is_none() && c.is_whitespace() && last != '\\' {
            return false;
        }
        last = c;
        if !SIGNS.contains(&c) {
            dots = if c == '.' { dots + 1 } else { 0 };
            path -= 1;
        }
        if dots == 2 {
            return true;
        } else if path == 0 {
            return false;
        }
    }
    false
}

/// Whether the `~` here stands in the middle of a word, as in the short name PROGRA~1.
fn is_in_word(text: &str, at: usize) -> bool {
    text[..at].ends_with(|c: char| c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '-' | '_' | '~'))
}

/// The text with `~name` of this user as `~`. The folders that Bash calls `~+`, `~-` and `~1` are ones that the command is
/// or was in, so they become `.`.
fn tildes(text: &str) -> String {
    let own = std::env::home_dir().and_then(|h| Some(h.file_name()?.to_str()?.to_string()));
    let login = ["USER", "LOGNAME", "USERNAME"].into_iter().filter_map(|n| std::env::var(n).ok());
    let own: Vec<String> = own.into_iter().chain(login).filter(|n| !n.is_empty()).map(|n| fold(&n)).collect();
    // Only this fills the list that the numbers above 0 count in, and each command begins with an empty one.
    let has_list = mentions(text, &["pushd"]);
    let (mut all, mut from) = (String::with_capacity(text.len()), 0);
    for (at, _) in text.match_indices('~') {
        if at < from || is_in_word(text, at) {
            continue;
        }
        let rest = &text[at + 1..];
        let name = &rest[..rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))).unwrap_or(rest.len())];
        let number = name.strip_prefix(['+', '-']).unwrap_or(name);
        let was_in = !name.is_empty() && number.chars().all(|c| c == '0' || (has_list && c.is_ascii_digit()));
        let put = if was_in { "." } else if own.contains(&fold(name)) { "~" } else { continue };
        all += &text[from..at];
        all += put;
        from = at + 1 + name.len();
    }
    all + &text[from..]
}

/// How long the variable for the home folder is that this text begins with.
fn home_at(text: &str) -> Option<usize> {
    let begins = |t: &str, n: &str| t.get(..n.len()).is_some_and(|s| s.eq_ignore_ascii_case(n)).then_some(n.len());
    let name = |t: &str| begins(t, "HOME").or_else(|| begins(t, "USERPROFILE"));
    if let Some(rest) = text.strip_prefix('%') {
        let n = name(rest)?;
        return rest[n..].starts_with('%').then_some(n + 2);
    }
    let rest = text.strip_prefix('$')?;
    let open = usize::from(rest.starts_with('{'));
    let env = begins(&rest[open..], "env:").unwrap_or(0);
    let n = name(&rest[open + env..])?;
    let after = &rest[open + env + n..];
    let ends = if open == 1 { after.starts_with('}') } else { !after.starts_with(|c: char| c.is_alphanumeric() || c == '_') };
    ends.then_some(1 + open + env + n + open)
}

/// A word of a command as its shell reads it, without its quotes.
#[derive(Debug, Default)]
struct Token {
    text: String,
    /// It stands after `<` or `>`.
    file: bool,
    /// The part of the text in which this shell runs `$(` and backticks. Not what is in single quotes or escaped, or in a
    /// here-document whose name is quoted.
    live: String,
    /// It has a `*`, `?` or `[` outside quotes.
    bare: bool,
    /// It is a part of a sum such as `$((2 * 3))`, where a `*` stands for no files.
    sum: bool,
    /// It is the first of a command that gets what another one prints.
    piped: bool,
    /// After it, a list in braces or a command within this one begins, so the rest of this command is not known.
    cut: bool,
    /// It is only the backslash of a `\;` or `\(` that stands by itself, or of one at the end of a line, read as PowerShell does.
    escapes: bool,
}

/// The simple commands in a text, with quotes resolved. `escape` is a backslash for Bash, a backtick for PowerShell. The
/// text of a here-document is one word of the command that gets it. Where it is not sure that there is one, the commands
/// follow a second time, read without it: what may be a command counts as one.
fn tokens(text: &str, escape: char) -> Vec<Vec<Token>> {
    let (mut all, sure) = read(text, escape, false);
    if !sure {
        all.extend(read(text, escape, true).0);
    }
    all
}

/// The same in one of two ways. The first takes every `<<` for a here-document, which ends at a line that only holds its
/// name, spaces aside. The second takes none for one in arithmetic or without its exact end line, and ends the others
/// only there. It also says whether both ways read the same.
fn read(text: &str, escape: char, exact: bool) -> (Vec<Vec<Token>>, bool) {
    let mut sure = true;
    // How many `((` are open, and the last character outside quotes: in `((1<<n))`, the `<<` is a shift.
    let (mut arithmetic, mut last) = (0u32, ' ');
    // Where each line that may end a here-document last begins. Only looked for once, however many `<<` there are.
    let mut lines: Option<[HashMap<&str, usize>; 2]> = None;
    let (mut all, mut words, mut word): (Vec<Vec<Token>>, Vec<Token>, Option<Token>) = Default::default();
    let mut chars = text.char_indices().peekable();
    // What a quote began with, whether a file comes next, and the ends of here-documents that begin on the next line,
    // each with whether it is quoted.
    let (mut quote, mut file, mut heres): (Option<char>, bool, Vec<(String, bool, bool)>) = Default::default();
    let (mut sum_to, mut piped) = (0, false);
    while let Some((at, c)) = chars.next() {
        // For `Token::escapes`.
        let escapes = |w: &Token| w.text == "\\" && text[..at].ends_with('\\') && !text[..at].ends_with("\\\\");
        let start = |file: &mut bool| Token { file: std::mem::take(file), sum: at < sum_to, ..Token::default() };
        if c == escape && quote != Some('\'') {
            match chars.next() {
                // The line goes on.
                Some((_, '\n')) | None => {}
                Some((_, '\r')) => _ = chars.next_if(|(_, c)| *c == '\n'),
                Some((_, c)) => {
                    let w = word.get_or_insert_with(|| start(&mut file));
                    w.text.push(c);
                    // In double quotes, Bash runs nothing for these. A shell that gets the text does.
                    if !(escape == '\\' && quote == Some('"') && matches!(c, '`' | '$')) {
                        w.live.push(c);
                    }
                }
            }
        } else if quote.is_some() {
            if quote == Some(c) {
                quote = None;
            } else if let Some(w) = &mut word {
                w.text.push(c);
                if quote == Some('"') {
                    w.live.push(c);
                }
            }
        } else if matches!(c, '\'' | '"') {
            last = c;
            quote = Some(c);
            word.get_or_insert_with(|| start(&mut file));
        } else if c == '#' && word.is_none() && !text[..at].ends_with("${") && !(escape == '\\' && text[..at].ends_with(['{', '}'])) {
            while chars.next_if(|(_, c)| *c != '\n').is_some() {}
        } else if c.is_whitespace() && c != '\n' {
            word.iter_mut().for_each(|w| w.escapes = c == '\r' && escapes(w));
            words.extend(word.take());
        } else if c == '<' && text[at..].starts_with("<<<") {
            // The word after it is what the command reads, not a file, and no here-document begins.
            words.extend(word.take());
            chars.next();
            chars.next();
        } else if matches!(c, '<' | '>') {
            // As in `a[1<<n]=1` and `let x=1<<n`.
            let index = word.as_ref().is_some_and(|w| w.text.contains('['));
            // The number in `2>file` says which output goes there, and is no word of the command.
            let output = c == '>' && word.as_ref().is_some_and(|w| w.text.bytes().all(|b| b.is_ascii_digit()) && text[..at].ends_with(&w.text));
            words.extend(word.take().filter(|w| !output || w.text.is_empty()));
            let shift = arithmetic > 0 || index || words.first().is_some_and(|w| w.text == "let");
            let here = c == '<' && text[at..].starts_with("<<");
            if here {
                chars.next();
                chars.next_if(|(_, c)| *c == '-');
                let rest = chars.peek().map_or("", |(i, _)| &text[*i..]).trim_start_matches([' ', '\t']);
                let name = rest.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | ')')).next();
                let bare = |n: &str| (n.replace(['\'', '"', '\\'], ""), n.contains(['\'', '"', '\\']));
                if let Some((name, literal)) = name.map(bare).filter(|(n, _)| !n.is_empty()) {
                    let tabs = text[at..].starts_with("<<-");
                    // Also a number, as in `1<<4`, is hardly a name.
                    let odd = shift || name.starts_with(|c: char| c.is_ascii_digit());
                    let at_line = *lines.get_or_insert_with(|| end_lines(text))[usize::from(tabs)].get(&*name).unwrap_or(&0);
                    let found = at_line > at;
                    sure &= !odd && found;
                    if !(exact && (odd || !found)) {
                        heres.push((name, literal, tabs));
                    }
                }
            }
            file = !here;
        } else if ends(c) && c != '$' {
            match c {
                '(' if last == '(' => arithmetic += 1,
                ')' if last == ')' => arithmetic = arithmetic.saturating_sub(1),
                _ => {}
            }
            last = c;
            if let Some(w) = &mut word {
                w.escapes = escapes(w);
            }
            words.extend(word.take());
            file = false;
            if c == '\n' {
                for (name, literal, tabs) in std::mem::take(&mut heres) {
                    let from = chars.peek().map_or(text.len(), |(i, _)| *i);
                    let mut to = from;
                    for line in text[from..].split_inclusive('\n') {
                        let ends_here = ends_at(line, &name, tabs);
                        // A line that the two ways take differently.
                        sure &= ends_here.is_some() == (line.trim() == name);
                        match ends_here {
                            // With `EOF)`, what follows the name is read on.
                            Some(length) if exact => {
                                to += length;
                                break;
                            }
                            _ => to += line.len(),
                        }
                        if !exact && line.trim() == name {
                            break;
                        }
                    }
                    let live = if literal { "" } else { &text[from..to] };
                    words.push(Token { text: text[from..to].into(), live: live.into(), ..Token::default() });
                    while chars.next_if(|(i, _)| *i < to).is_some() {}
                }
            }
            if let [first, ..] = &mut words[..] {
                first.piped = std::mem::take(&mut piped);
                words.last_mut().into_iter().for_each(|w| w.cut = matches!(c, '(' | '{' | '`'));
                all.push(std::mem::take(&mut words));
            }
            piped |= c == '|' && !text[..at].ends_with('|') && !text[at..].starts_with("||");
        } else {
            last = c;
            if c == '[' && text[..at].ends_with('$') {
                // The arithmetic of `$[ ]`, which `]` leaves open: from here on, `<<` is not sure.
                arithmetic += 1;
            }
            let w = word.get_or_insert_with(|| start(&mut file));
            w.text.push(c);
            w.live.push(c);
            w.bare |= matches!(c, '*' | '?' | '[');
            if c == '$' {
                sum_to = sum(&text[at..]).map_or(sum_to, |len| at + len);
            }
        }
    }
    words.extend(word);
    words.first_mut().into_iter().for_each(|w| w.piped = piped);
    all.push(words);
    all.retain(|w| !w.is_empty());
    (all, sure)
}

/// How much of a line ends a here-document of this name: the whole line, or the name before a `)`.
fn ends_at(line: &str, name: &str, tabs: bool) -> Option<usize> {
    let bare = if tabs { line.trim_start_matches('\t') } else { line };
    let rest = bare.strip_prefix(name)?;
    if rest.trim_end_matches(['\r', '\n']).is_empty() {
        Some(line.len())
    } else {
        rest.starts_with(')').then(|| line.len() - rest.len())
    }
}

/// Where the last line begins that ends a here-document of each name, without and with tabs before it.
fn end_lines(text: &str) -> [HashMap<&str, usize>; 2] {
    let mut all: [HashMap<&str, usize>; 2] = Default::default();
    let mut from = 0;
    for line in text.split_inclusive('\n') {
        for (tabs, found) in all.iter_mut().enumerate() {
            let bare = if tabs == 1 { line.trim_start_matches('\t') } else { line };
            let bare = bare.trim_end_matches(['\r', '\n']);
            found.insert(bare, from);
            if let Some((name, _)) = bare.split_once(')') {
                found.insert(name, from);
            }
        }
        from += line.len();
    }
    all
}

/// Paths with spaces in them: what any two quotes enclose, since quotes can stand in others, and spaces with an escape.
/// `words` are those of the text as each shell reads it.
fn spaced<'a>(text: &str, words: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut found = Vec::new();
    let mut note = |t: &str| {
        // Longer texts are no paths.
        if t.len() < 1000 && t.contains(' ') && is_path(t) {
            found.extend(parts(t.trim_end_matches('\\')).filter(|p| p.contains(' ')));
        }
    };
    for quote in ['\'', '"'] {
        text.split(quote).skip(1).for_each(&mut note);
    }
    words.for_each(|w| note(w));
    found
}

/// Programs whose arguments are files or folders.
const TAKE_FILES: &[&str] = &[
    "ag", "awk", "base64", "bat", "cat", "chmod", "chown", "cmp", "comm", "cp", "cut", "diff", "dir", "du", "egrep", "fgrep",
    "file", "find", "gawk", "grep", "gunzip", "gzip", "head", "hexdump", "install", "jq", "less", "ln", "ls", "md5sum", "more",
    "mv", "nano", "nl", "od", "open", "paste", "readlink", "realpath", "rg", "rm", "rmdir", "rsync", "scp", "sed",
    "sha1sum", "sha256sum", "shred", "sort", "source", "split", "stat", "strings", "tac", "tail", "tar", "tee", "touch",
    "tree", "uniq", "unlink", "unzip", "vi", "vim", "wc", "xxd", "zcat", "zip",
    // A loop over files, and what PowerShell and cmd have for single files.
    "for", "dd", "copy", "copy-item", "cpi", "del", "gc", "get-content", "move", "move-item", "remove-item", "select-string",
    "sls", "type",
];
/// Programs that take another command as text.
const TAKE_SCRIPTS: &[&str] = &[
    "bash", "sh", "zsh", "dash", "cmd", "powershell", "pwsh", "eval", "ssh", "su", "watch", "xargs", "iex",
    "invoke-expression", "script",
];

/// Whether a program takes a command as one text. `xargs` takes it as separate words.
fn takes_text(program: &str) -> bool {
    program != "xargs" && TAKE_SCRIPTS.contains(&program)
}

/// Finds the plain words that name files, also in scripts within the text.
fn plain_files(text: &str, depth: u32, seen: &mut HashMap<String, u32>, found: &mut Vec<String>) {
    // Both ways to escape mostly find the same scripts. Each is only read again from closer to the top, where it goes deeper.
    if depth > 0 {
        if seen.get(text).is_some_and(|at| *at <= depth) {
            return;
        }
        seen.insert(text.to_string(), depth);
    }
    for escape in ['\\', '`'] {
        for command in tokens(text, escape) {
            found.extend(command.iter().filter(|t| t.file).flat_map(|t| names(&t.text, false)));
            let words: Vec<_> = command.into_iter().filter(|t| !t.file).map(|t| t.text).collect();
            let Some(at) = starts(&words).checked_sub(1) else { continue };
            let name = program(&words[at]).to_lowercase();
            let remote = REMOTE.contains(&name.as_str());
            let takes = |i: &usize| TAKE_FILES.contains(&program(&words[*i]).to_lowercase().as_str());
            for (nth, later) in behind_options(&words).filter(takes).enumerate() {
                // Past that many, all that follows counts as files, once.
                if nth == MOST_PLACES {
                    found.extend(words[later + 1..].iter().flat_map(|w| names(w, false)));
                    break;
                }
                let name = program(&words[later]).to_lowercase();
                let all = arguments(&name, &words[later + 1..]);
                found.extend(all.flat_map(|w| names(w, REMOTE.contains(&name.as_str()))));
            }
            if depth < 4 {
                let runs = |w: &String| TAKE_SCRIPTS.contains(&program(w).to_lowercase().as_str());
                let scripts = words[..behind_options(&words).end.max(at + 1)].iter().any(runs);
                for w in words.iter().filter(|w| w.contains(char::is_whitespace)) {
                    if scripts {
                        plain_files(w, depth + 1, seen, found);
                    }
                    if let Some((_, inner)) = w.split_once("$(") {
                        plain_files(inner, depth + 1, seen, found);
                    }
                }
            }
            // `bash name` runs that file, and `curl -T name` sends it.
            for i in 1..=at {
                // Not behind `ssh host` or `su user`, whose command is not the name of a file to run.
                let given = TAKE_SCRIPTS.contains(&program(&words[i - 1]).to_lowercase().as_str()) && led(i - 1, &words[i - 1]);
                if given && (i == at || !words[i].starts_with('-')) {
                    found.extend(names(&words[i], false));
                }
            }
            let sent = words.windows(2).filter(|w| matches!(w[0].as_str(), "-T" | "--upload-file"));
            found.extend(sent.flat_map(|w| names(&w[1], false)));
            if words.iter().any(|w| program(w) == "curl") {
                found.extend(words.iter().filter_map(|w| uploaded(w)).flat_map(|f| names(f, false)));
            }
            if TAKE_FILES.contains(&name.as_str()) {
                found.extend(arguments(&name, &words[at + 1..]).flat_map(|w| names(w, remote)));
            }
        }
    }
}

/// The arguments of such a program without those that are no files: options, names to look for, and patterns.
fn arguments<'a>(name: &str, words: &'a [String]) -> impl Iterator<Item = &'a str> {
    let searches = matches!(name, "grep" | "egrep" | "fgrep" | "rg" | "ag");
    let is_find = name == "find";
    let gives_pattern = |w: &String| {
        let short = w.starts_with('-') && !w.starts_with("--") && w.contains(['e', 'f']);
        short || w.starts_with("--regexp") || w.starts_with("--file")
    };
    let mut pattern = searches && !words.iter().any(gives_pattern);
    let mut named = false;
    words.iter().filter_map(move |w| {
        if std::mem::take(&mut named) {
            return None;
        }
        if w.starts_with('-') {
            let names = ["-name", "-iname", "-path", "-ipath", "-wholename", "-regex", "-type"];
            named = is_find && names.contains(&w.as_str());
            let (option, value) = w.split_once(['=', ':'])?;
            let picks = ["--exclude", "--include", "--ignore", "--glob", "--color"].iter().any(|o| option.starts_with(o));
            return (!picks).then_some(value);
        }
        (!std::mem::take(&mut pattern)).then_some(w.as_str())
    })
}

/// Whether a command runs files that it doesn't name, such as tests or a build.
pub fn runs_any(text: &str) -> bool {
    const RUNNERS: &[&str] = &[
        "make", "nmake", "ninja", "cmake", "ctest", "msbuild", "just", "npm", "pnpm", "yarn", "bun", "npx", "cargo", "go",
        "dotnet", "gradle", "gradlew", "mvn", "mvnw", "pytest", "tox", "nox", "unittest", "rake", "docker", "docker-compose",
    ];
    // These start another program, or a module after `-m`.
    const STARTERS: &[&str] = &["poetry", "uv", "pipenv", "hatch", "pdm", "rye", "coverage", "conda"];
    simple(text).iter().chain(&spoken(text)).any(|words| {
        let end = behind_options(words).end;
        let words: Vec<_> = words.iter().map(|w| w.to_lowercase()).collect();
        // For each place, the module after the first `-m` from there on. Once for the whole command.
        let mut modules = vec![None; words.len() + 1];
        for i in (0..words.len()).rev() {
            modules[i] = if words[i] == "-m" { words.get(i + 1) } else { modules[i + 1] };
        }
        let last_run = words.iter().rposition(|w| w == "run");
        (0..end).any(|at| {
            let name = program(&words[at]);
            let python = name.starts_with("python") || matches!(name, "py" | "pypy" | "coverage");
            let module = modules[at + 1].filter(|_| python);
            RUNNERS.contains(&name)
                || module.is_some_and(|m| RUNNERS.contains(&m.as_str()))
                || (STARTERS.contains(&name) && last_run > Some(at) && module.is_none())
        })
    })
}

/// The command with its lists in braces written out, in each way to read it.
pub(crate) fn with_lists(text: &str) -> Vec<String> {
    unfold::unfolded(text, true).0
}

/// Splits a command into the simple commands it seems to contain, each as lower-case words without quotes.
fn commands(text: &str) -> Vec<Vec<String>> {
    let lower = |w: Vec<String>| w.iter().map(|w| w.to_lowercase()).collect();
    simple(text).into_iter().map(lower).collect()
}

/// Characters that end one command and may start another.
fn ends(c: char) -> bool {
    matches!(c, ';' | '|' | '&' | '\n' | '\r' | '(' | ')' | '{' | '}' | '`' | '$')
}

/// The text, and below it the same as a shell may read it: a line goes on after a backslash or backtick at its end, and
/// quotes make one word, of which only the last part is kept if it is a path with spaces. Which shell will run it is not
/// known here, so both ways count.
pub fn readings(text: &str) -> String {
    let joined = text.replace("\r\n", "\n").replace("\\\n", "").replace("`\n", " ").replace("\\ ", "_");
    let mut all = format!("{text}\n");
    let splits = |c: char| c.is_whitespace() || ends(c);
    let mut rest = joined.as_str();
    while let Some(at) = rest.find(['\'', '"']) {
        let quote = &rest[at..at + 1];
        let Some((word, after)) = rest[at + 1..].split_once(quote) else { break };
        all += &rest[..at];
        all += &if word.contains(splits) { program(word).replace(splits, "_") } else { word.into() };
        rest = after;
    }
    all + rest
}

fn simple(text: &str) -> Vec<Vec<String>> {
    let plain: String = readings(text)
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '^'))
        .map(|c| if ends(c) { '\n' } else { c })
        .collect();
    let words = |l: &str| l.split_whitespace().map(String::from).collect::<Vec<_>>();
    plain.lines().map(words).filter(|w| !w.is_empty()).collect()
}

/// Whether a program may still come after this word, the first of which has number 0.
fn leads_on(i: usize, w: &str) -> bool {
    led(i, w) || added(i, w)
}

/// Programs that start another one, and those of the next list that only do so: a command that changes files still
/// names all of its words after them.
const BEFORE: &[&str] = &[
    "sudo", "doas", "env", "nohup", "time", "command", "exec", "builtin", "xargs", "nice", "timeout", "stdbuf", "bash", "sh",
    "zsh", "dash", "cmd", "powershell", "pwsh", "start", "eval", "then", "do", "else", "!", "if", "while", "setsid", "until",
    "elif",
];
const STARTS_TOO: &[&str] = &[
    "iex", "invoke-expression", "su", "watch", "ssh", "wsl", "busybox", "ksh", "ash", "fish", "csh", "tcsh", "ionice", "flock",
    "chroot", "unbuffer", "pkexec", "runuser", "strace", "ltrace", "chronic", "call", "script", "source", ".", "coproc", "parallel",
];

fn led(i: usize, w: &str) -> bool {
    let option = i > 0 && (w.starts_with(['-', '/']) || w.starts_with(|c: char| c.is_ascii_digit()));
    // Also `X+=1`.
    let sets = w.split_once('=')
        .is_some_and(|(n, _)| n.strip_suffix('+').unwrap_or(n).chars().all(|c| c.is_alphanumeric() || c == '_'));
    option || sets || BEFORE.contains(&program(w).to_lowercase().as_str())
}

/// The same for what `changed_files` must not take to mean that a program only reads.
fn added(i: usize, w: &str) -> bool {
    // As in `bash +e`, and the number in `2>x cmd` and `2>&1 cmd`, which is no program.
    let number = !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit());
    number || (i > 0 && w.starts_with('+')) || STARTS_TOO.contains(&program(w).to_lowercase().as_str())
}

/// How many of the words may be the program: the first, and those after `X=1`, `sudo` and the like.
fn starts(words: &[String]) -> usize {
    words.len().min(words.iter().enumerate().take_while(|(i, w)| leads_on(*i, w)).count() + 1)
}

/// Programs with options whose value is the next word, with the letters and names of those options.
const WITH_VALUES: &[(&str, &str, &[&str])] = &[
    ("sudo", "ughpCDRrtTU", &[
        "--user", "--group", "--host", "--prompt", "--close-from", "--chdir", "--chroot", "--role", "--type",
        "--command-timeout", "--other-user",
    ]),
    ("doas", "uC", &[]),
    ("env", "uC", &["--unset", "--chdir"]),
    ("nice", "n", &["--adjustment"]),
    ("timeout", "sk", &["--signal", "--kill-after"]),
    ("stdbuf", "ioe", &["--input", "--output", "--error"]),
    ("xargs", "adEILnPsJRS", &["--arg-file", "--delimiter", "--max-args", "--max-procs", "--max-chars"]),
    ("time", "fo", &["--format", "--output"]),
    ("exec", "a", &[]),
    ("bash", "oO", &["--rcfile", "--init-file"]),
    ("sh", "oO", &[]),
    ("zsh", "oO", &["--rcfile"]),
    ("dash", "o", &[]),
    ("ksh", "o", &[]),
    ("powershell", "", &[]),
    ("pwsh", "", &[]),
    ("ssh", "BbcDEeFIiJLlmOoPpQRSWw", &[]),
    ("su", "sgGw", &["--shell", "--group", "--supp-group", "--whitelist-environment"]),
    ("runuser", "usgGw", &["--user", "--shell", "--group"]),
    ("watch", "nq", &["--interval", "--equexit"]),
    ("flock", "wE", &["--timeout", "--conflict-exit-code"]),
    ("chroot", "", &["--userspec", "--groups"]),
    ("ionice", "cnpPu", &["--class", "--classdata", "--pid"]),
    ("wsl", "du", &["--distribution", "--user", "--cd"]),
];
/// Those that take a word of their own before the command, such as the host of ssh.
const OWN_WORD: &[&str] = &["ssh", "su", "runuser", "flock", "chroot"];

/// Whether this is an option of PowerShell whose value is the next word. Its names may be cut short, in any letter case.
fn parameter(word: &str) -> bool {
    // Each with how much of it has to be written, so that `-c` stays the command.
    const NAMES: &[(&str, usize)] = &[
        ("executionpolicy", 1), ("windowstyle", 1), ("version", 1), ("outputformat", 1), ("inputformat", 2),
        ("psconsolefile", 2), ("configurationname", 6), ("workingdirectory", 2), ("settingsfile", 3), ("custompipename", 2),
    ];
    let Some(name) = word.strip_prefix(['-', '/']) else { return false };
    let name = name.trim_start_matches('-').to_lowercase();
    ["ep", "ex", "wd", "of", "if"].contains(&name.as_str()) || NAMES.iter().any(|(n, min)| name.len() >= *min && n.starts_with(&name))
}

/// Whether the word after this option is its value, for any of these programs: bit `i` stands for `WITH_VALUES[i]`.
fn takes_value(programs: u32, option: &str) -> bool {
    WITH_VALUES.iter().enumerate().filter(|(i, _)| programs & (1 << i) != 0).any(|(_, (name, letters, names))| {
        if matches!(*name, "powershell" | "pwsh") {
            return parameter(option);
        }
        // The shells take the next word wherever such a letter stands in the group, and also after a `+`.
        let shell = matches!(*name, "bash" | "sh" | "zsh" | "dash" | "ksh");
        match option.strip_prefix('-').or_else(|| option.strip_prefix('+').filter(|_| shell)) {
            Some(_) if option.starts_with("--") => names.contains(&option),
            Some(group) if shell => group.contains(|c| letters.contains(c)),
            // In a group, what follows such a letter is its value already.
            Some(group) => group.find(|c| letters.contains(c)).is_some_and(|at| at + 1 == group.len()),
            None => false,
        }
    })
}

/// Which of those programs a command has named so far, and whether one still waits for its own word.
#[derive(Clone, Copy, Default)]
struct Named {
    programs: u32,
    waits: bool,
}

impl Named {
    fn add(&mut self, before: Option<&String>, word: &str) {
        if let Some(i) = WITH_VALUES.iter().position(|(name, ..)| program(word).eq_ignore_ascii_case(name)) {
            self.programs |= 1 << i;
            self.waits |= OWN_WORD.contains(&WITH_VALUES[i].0);
        } else if !word.starts_with('-') && !before.is_some_and(|b| takes_value(self.programs, b)) {
            self.waits = false;
        }
    }
}

/// Where else the program may be, after an option that takes the next word as its value, as in `sudo -u root`.
fn behind_options(words: &[String]) -> std::ops::Range<usize> {
    let from = starts(words);
    let mut end = from;
    // What the words before the last option named. It is kept, so that a long command is only read once.
    let (mut named, mut read) = (Named::default(), 0);
    // The last word so far is the program, unless it is a value.
    while end < words.len() && end > 1 {
        let (option, last) = (end - 2, &words[end - 1]);
        while read < option {
            named.add(read.checked_sub(1).map(|i| &words[i]), &words[read]);
            read += 1;
        }
        let value = takes_value(named.programs, &words[option]) || {
            let mut with = named;
            with.add(option.checked_sub(1).map(|i| &words[i]), &words[option]);
            with.waits && !last.starts_with('-') && !takes_value(with.programs, &words[option])
        };
        if !value {
            break;
        }
        end += 1;
        while end < words.len() && leads_on(end - 1, &words[end - 1]) {
            end += 1;
        }
    }
    from..end
}

/// How many places of one command a reading for the rules begins at, and how large all further readings may be.
const MOST_STARTS: usize = 64;
const MOST_BYTES: usize = 8 << 20;

/// Each command in the text in its plainest spelling, for the user's deny and ask rules: one space between words, no
/// quotes, and nothing before the program such as `X=1` or `sudo`. Once without the folder of the program, and once with it.
pub fn plain(text: &str) -> Vec<String> {
    plainly(text).0
}

/// The same, and whether these are all. A long text could else take very long and very much memory, so the rules then
/// have to hold without a look.
pub(crate) fn plainly(text: &str) -> (Vec<String>, bool) {
    let from = |words: &[String], i: usize| {
        std::iter::once(program(&words[i])).chain(words[i + 1..].iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
    };
    let (mut found, mut room) = (Vec::new(), MOST_BYTES);
    for words in simple(text).iter().chain(&spoken(text)) {
        let mut at: Vec<_> = (0..behind_options(words).end).collect();
        // Only when they are many, those that can't be a program are passed over, such as the numbers in `ids="1 2"`.
        if at.len() > MOST_STARTS {
            at.retain(|&i| {
                let w = &words[i];
                i == 0 || !(w.starts_with('-') || w.contains('=') || w.bytes().all(|b| b.is_ascii_digit()))
            });
        }
        if at.len() > MOST_STARTS {
            return (unique(found), false);
        }
        for i in at {
            let reading = from(words, i);
            // A rule can also name the program as it is written here, such as `./deploy.sh`.
            let written = (program(&words[i]) != words[i]).then(|| words[i..].join(" "));
            // The same file in its shortest spelling. A shell also takes a script without `./`.
            let shortest = shortest(&words[i], i > 0).filter(|w| *w != words[i]);
            let shortest = shortest.map(|w| [&[w], &words[i + 1..]].concat().join(" "));
            for reading in std::iter::once(reading).chain(written).chain(shortest) {
                // The command as it starts is no more than its text, so it always has room.
                if i > 0 {
                    let Some(left) = room.checked_sub(reading.len()) else { return (unique(found), false) };
                    room = left;
                }
                found.push(reading);
            }
        }
    }
    (unique(found), true)
}

/// The path of a program below the folder that the command runs in, as `./x`. Of `x` alone only if `alone`.
fn shortest(word: &str, alone: bool) -> Option<String> {
    let below = ["$PWD/", "${PWD}/", "$(pwd)/"].iter().find_map(|p| word.strip_prefix(p)).unwrap_or(word);
    if below.starts_with(['/', '-', '$', '~']) || below.contains(['\\', '=', ':']) || !(word.contains('/') || alone) {
        return None;
    }
    let parts: Vec<_> = below.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    (!parts.is_empty()).then(|| format!("./{}", parts.join("/")))
}

/// The words of each command as a shell reads them, also of the scripts in it. Unlike in `simple`, a `$` stays in its word
/// and what a redirection names is left out, so neither is taken for the program in `X=$Y >z cmd`.
fn spoken(text: &str) -> Vec<Vec<String>> {
    let mut all = Vec::new();
    for escape in ['\\', '`'] {
        hear(text, escape, 0, &mut all);
    }
    let mut seen = HashSet::new();
    all.retain(|words| seen.insert(words.clone()));
    all
}

fn hear(text: &str, escape: char, depth: u32, all: &mut Vec<Vec<String>>) {
    for command in tokens(text, escape) {
        let words: Vec<_> = command.into_iter().filter(|t| !t.file).map(|t| t.text).collect();
        if words.is_empty() {
            continue;
        }
        for words in started_by(&words).into_iter().chain([words]) {
            if depth < 4 {
                let before = &words[..behind_options(&words).end];
                let scripts = before.iter().map(|w| program(w).to_lowercase()).any(|w| w == "trap" || TAKE_SCRIPTS.contains(&w.as_str()));
                for w in words.iter().filter(|w| w.contains(char::is_whitespace)) {
                    if scripts || w.contains("$(") || w.contains('`') {
                        hear(w, escape, depth + 1, all);
                    }
                }
            }
            all.push(words);
        }
    }
}

/// The commands that a program gets among its own words and starts, as in `find . -exec psql a {} \;` and `trap psql EXIT`.
fn started_by(words: &[String]) -> Vec<Vec<String>> {
    let named = |names: &[&str]| words[..starts(words)].iter().position(|w| names.contains(&program(w).to_lowercase().as_str()));
    let of_fd = named(&["fd", "fdfind"]).is_some();
    let begins = |w: &str| ["-exec", "-execdir", "-ok", "-okdir"].contains(&w) || (of_fd && ["-x", "-X", "--exec", "--exec-batch"].contains(&w));
    let mut all = vec![];
    // Each ends where the next one begins, so that many of them take no longer.
    for part in words.split(|w| w == ";").flat_map(|p| p.split(|w| begins(w)).skip(1)) {
        all.extend((!part.is_empty()).then(|| part.to_vec()));
    }
    // As in `--exec=psql`, and in a group such as `-Hx`.
    for (at, w) in words.iter().enumerate().filter(|_| of_fd) {
        let given = ["--exec=", "--exec-batch="].iter().find_map(|o| w.strip_prefix(o)).filter(|v| !v.is_empty());
        let group = w.len() > 2 && w.starts_with('-') && !w.starts_with("--") && w.ends_with(['x', 'X']);
        let started = given.map(|v| [&[v.to_string()], &words[at + 1..]].concat());
        let started = started.or_else(|| group.then(|| words[at + 1..].to_vec()));
        all.extend(started.filter(|c| !c.is_empty() && all.len() < MOST_STARTS));
    }
    // Programs of Git that start one for each folder or commit.
    let git = named(&["git"]).map(|at| behind_git(&words[at + 1..]));
    if let Some([does, how, rest @ ..]) = git {
        let starts = matches!((does.as_str(), how.as_str()), ("submodule", "foreach") | ("bisect", "run"));
        all.extend((starts && !rest.is_empty()).then(|| rest.to_vec()));
    }
    if let Some(at) = named(&["trap"]) {
        // A text of several words is read as a script.
        all.extend(words[at + 1..].iter().find(|w| !w.starts_with('-')).filter(|w| !w.contains(char::is_whitespace)).map(|w| vec![w.clone()]));
    }
    all
}

/// The programs that a command seems to start, in lower case.
pub fn programs(text: &str) -> Vec<String> {
    let of = |words: Vec<String>| {
        (0..behind_options(&words).end).map(|i| program(&words[i]).to_lowercase()).collect::<Vec<_>>()
    };
    unique(simple(text).into_iter().chain(spoken(text)).flat_map(of).collect())
}

/// The name of one program, in lower case.
pub fn program_name(path: &str) -> String {
    program(path).to_lowercase()
}

/// The name of a program without its folder and without the ending that Windows lets people leave out.
fn program(word: &str) -> &str {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    match name.rsplit_once('.') {
        Some((n, end)) if ["exe", "cmd", "bat", "ps1", "com"].iter().any(|e| end.eq_ignore_ascii_case(e)) => n,
        _ => name,
    }
}

/// Whether git would make a commit with these arguments. `given` are the same with their letter case.
fn commits(rest: &[String], given: &[String], heres: bool) -> bool {
    let mut words = rest.iter().map(String::as_str);
    let command = loop {
        match words.next() {
            Some("-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env") => _ = words.next(),
            Some(w) if w.starts_with('-') => {}
            w => break w,
        }
    };
    let command = command.unwrap_or("");
    let never = |w: &str| match w {
        "-h" | "--help" => true,
        "--dry-run" => command == "commit",
        "--abort" | "--quit" | "--no-commit" => command != "commit",
        "--ff-only" | "--squash" => command == "merge",
        "-n" => matches!(command, "cherry-pick" | "revert"),
        _ => false,
    };
    let args: Vec<_> = words.clone().collect();
    matches!(command, "commit" | "merge" | "rebase" | "cherry-pick" | "revert" | "am")
        && !words.any(never)
        // The words of a `<<` stay among the others here, so that the one before an option may not be the one shown.
        && (heres || !only_looks(command, &args, &given[given.len() - args.len()..]))
}

/// The further arguments with which git commits nothing. Where a shell may add words to them, none of these counts, nor
/// does one that may be the value of an option before it.
fn only_looks(command: &str, args: &[&str], given: &[String]) -> bool {
    // PowerShell may put no word for `@x`.
    if args.iter().any(|a| a.contains(['$', '`', '{']) || a.starts_with('@')) {
        return false;
    }
    // Whether the word at `i` surely is an option of its own.
    let own = |i: usize| {
        // A number may belong to a redirection behind it, as in `-m 2>x --short`.
        let number = |a: &&&str| !a.is_empty() && a.bytes().all(|b| b.is_ascii_digit());
        let before = args[..i].iter().rev().find(|a| !number(a)).map_or("", |a| *a);
        !before.starts_with('-') || matches!(before, "-a" | "--all" | "-s" | "--signoff" | "-q" | "--quiet" | "-v" | "--verbose")
    };
    match command {
        // These are all that they can be given.
        "rebase" => matches!(args, ["--show-current-patch" | "--edit-todo"]),
        "am" => matches!(args, ["--show-current-patch" | "--show-current-patch=diff" | "--show-current-patch=raw"]),
        // Each of these only shows what would be committed.
        "commit" => !args.iter().any(|a| *a == "--" || a.starts_with("--no-")) && args.iter().enumerate()
            .any(|(i, a)| matches!(*a, "--short" | "--porcelain" | "--long") && own(i)),
        // `-n` with other letters. After `m`, `S` or `X` the rest of the word is a value.
        "cherry-pick" | "revert" => given.iter().enumerate().any(|(i, a)| {
            let group = a.strip_prefix('-').filter(|g| !g.starts_with('-'));
            let n = group.is_some_and(|g| g.trim_start_matches(['e', 'x', 's', 'r']).starts_with('n'));
            n && own(i)
        }),
        _ => false,
    }
}

/// Whether `git commit` gets `-n` in one word with other options, as in `-nm x`. The words are read with their quotes, so
/// that those of a message don't count.
fn skips_in_group(text: &str, escape: char, depth: u32) -> bool {
    tokens(text, escape).into_iter().any(|command| {
        let words: Vec<_> = command.into_iter().filter(|t| !t.file).map(|t| t.text).collect();
        let named = |w: &String, name: &str| program(w).eq_ignore_ascii_case(name);
        let git = words.iter().position(|w| named(w, "git"));
        let commit = git.and_then(|g| words[g..].iter().position(|w| w == "commit").map(|c| g + c + 1));
        let mut value = false;
        let skips = commit.is_some_and(|from| {
            words[from..].iter().any(|w| {
                // Whether this word is the value of the one before.
                if std::mem::take(&mut value) {
                    return false;
                }
                let Some(letters) = w.strip_prefix('-').filter(|l| !l.starts_with('-')) else {
                    value = w == "--message";
                    return false;
                };
                // After a letter that takes a value, the rest of the word is that value, or else the next word is.
                let takes = letters.find(|c| "mFCctuS".contains(c));
                value = takes.is_some_and(|at| at + 1 == letters.len() && !letters.ends_with(['u', 'S']));
                letters[..takes.unwrap_or(letters.len())].contains('n')
            })
        });
        let script = |w: &String| takes_text(&program(w).to_lowercase());
        let inner = |w: &String| w.contains(char::is_whitespace) && skips_in_group(w, escape, depth + 1);
        skips || (depth < 4 && words.iter().any(script) && words.iter().any(inner))
    })
}

/// Whether git would make a commit. The words are read with their quotes, since a search or a message that only names
/// `git commit` must not count. Comments don't count either.
fn makes_commit(text: &str, escape: char, depth: u32) -> bool {
    tokens(text, escape).into_iter().any(|command| {
        let (words, live): (Vec<_>, Vec<_>) = command.into_iter().filter(|t| !t.file).map(|t| (t.text, t.live)).unzip();
        let Some(at) = starts(&words).checked_sub(1) else { return false };
        // Letter case matters for options.
        let behind = behind_options(&words);
        let given = words;
        let words: Vec<_> = given.iter().map(|w| w.to_lowercase()).collect();
        let shell = |w: &String| takes_text(program(w));
        // Also `wsl bash -c` and `docker exec x sh -c`.
        let told = words.windows(2).any(|w| shell(&w[0]) && w[1].starts_with('-') && w[1].ends_with('c'));
        let scripts = told || words[..behind.end.max(at + 1)].iter().any(shell);
        let mut gits = (0..=at).chain(behind).filter(|i| program(&words[*i]) == "git");
        // Past a number that no real command has, it counts as a commit without a look.
        if gits.by_ref().take(MOST_STARTS).any(|i| commits(&words[i + 1..], &given[i + 1..], text.contains("<<"))) || gits.next().is_some() {
            return true;
        }
        // A script that is given to a shell, and what a text has run for it.
        depth < 4
            && words.iter().zip(live).filter(|(w, _)| w.contains(char::is_whitespace)).any(|(w, live)| {
                let first = live.find("$(").into_iter().chain(live.find('`')).min();
                (scripts && makes_commit(w, escape, depth + 1))
                    || first.is_some_and(|at| makes_commit(&live[at + 1..], escape, depth + 1))
            })
    })
}

/// Programs that run nothing that they are given as words or input, so that no text there can make a commit.
const COMMIT_NOTHING: &[&str] = &[
    "basename", "cat", "cd", "cut", "date", "dirname", "echo", "grep", "head", "ls", "pwd", "tail", "tr", "true", "uniq", "wc",
    "whoami",
];

/// Whether a command of these words surely makes no commit. Only the plain names count, without a path or `X=1` before.
fn commits_none(words: &[String]) -> bool {
    let word = |i: usize| words.get(i).map_or("", String::as_str);
    match word(0) {
        "gh" => matches!(word(1), "pr" | "issue" | "release")
            && matches!(word(2), "create" | "comment" | "edit" | "review" | "list" | "view" | "status" | "close"),
        // Some options of these name a program to run, and so does an address with `::`.
        "git" => matches!(word(1), "add" | "branch" | "checkout" | "diff" | "fetch" | "log" | "push" | "remote" | "rev-parse"
            | "show" | "status" | "switch")
            && !words[2..].iter().any(|w| {
                w.contains('$') || w.contains("::") || ["--ex", "--rec", "--upl"].iter().any(|o| w.starts_with(o))
            }),
        name => COMMIT_NOTHING.contains(&name),
    }
}

/// Reads commands in the small part of the language of the shells that is understood completely here, up to the end of the
/// text or, inside `$(`, up to its `)`. `None` for anything else, and for a command that might commit. What it accepts,
/// PowerShell reads with the same quotes, or not at all: it runs nothing from a text with `<<` in its code.
fn plainly_harmless(mut rest: &str, nested: u32) -> Option<&str> {
    let (mut words, mut word): (Vec<String>, Option<String>) = Default::default();
    // Whether the word at hand is the one that a redirection names, which is no argument.
    let mut file = false;
    // Here-documents that begin on the next line: their end, whether tabs may stand before it, and whether the name is
    // quoted.
    let mut heres: Vec<(&str, bool, bool)> = Vec::new();
    // Whether the character before is a plain letter or digit, which is never the case after a quote.
    let mut plain_before = false;
    // What ends a command: `words` holds it.
    let done = |words: &mut Vec<String>| {
        let fine = words.is_empty() || commits_none(words);
        words.clear();
        fine.then_some(())
    };
    let take = |words: &mut Vec<String>, word: &mut Option<String>, file: &mut bool| {
        if let Some(w) = word.take() {
            if !std::mem::take(file) {
                words.push(w);
            }
        }
    };
    loop {
        let mut chars = rest.chars();
        let Some(c) = chars.next() else {
            take(&mut words, &mut word, &mut file);
            done(&mut words)?;
            return (nested == 0 && heres.is_empty() && !file).then_some("");
        };
        let after = chars.as_str();
        let letter_before = std::mem::take(&mut plain_before);
        match c {
            ' ' | '\t' => take(&mut words, &mut word, &mut file),
            '\'' => {
                let (inner, after) = after.split_once('\'')?;
                // `@'` begins a text of its own kind in PowerShell.
                if !heres.is_empty() || word.as_deref().is_some_and(|w| w.ends_with('@')) {
                    return None;
                }
                word.get_or_insert_default().push_str(inner);
                rest = after;
                continue;
            }
            '"' => {
                if !heres.is_empty() || word.as_deref().is_some_and(|w| w.ends_with('@')) {
                    return None;
                }
                let w = word.get_or_insert_default();
                let mut inner = after;
                rest = loop {
                    let at = inner.find(['"', '$', '`', '\\'])?;
                    w.push_str(&inner[..at]);
                    let found = &inner[at..];
                    if let Some(after) = found.strip_prefix('"') {
                        break after;
                    } else if let Some(sub) = found.strip_prefix("$(") {
                        w.push('$');
                        inner = substitution(sub, nested)?;
                    } else if found.starts_with('$') && !found[1..].starts_with(['{', '[']) {
                        w.push('$');
                        inner = &found[1..];
                    } else {
                        return None;
                    }
                };
                continue;
            }
            '$' if after.starts_with('(') => {
                if !heres.is_empty() {
                    return None;
                }
                word.get_or_insert_default().push('$');
                rest = substitution(&after[1..], nested)?;
                continue;
            }
            '$' if !after.starts_with(['{', '[', '\'', '"']) => word.get_or_insert_default().push('$'),
            ')' if nested > 0 && heres.is_empty() => {
                take(&mut words, &mut word, &mut file);
                done(&mut words)?;
                return (!file).then_some(after);
            }
            '\n' => {
                take(&mut words, &mut word, &mut file);
                done(&mut words)?;
                if file {
                    return None;
                }
                rest = after;
                for (name, tabs, quoted) in std::mem::take(&mut heres) {
                    loop {
                        // A here-document without its end line is not understood.
                        if rest.is_empty() {
                            return None;
                        }
                        let (line, more) = rest.split_once('\n').unwrap_or((rest, ""));
                        rest = more;
                        let line = if tabs { line.trim_start_matches('\t') } else { line };
                        if line == name {
                            break;
                        }
                        // Bash may also end it at a line that only begins so, as in `EOF)`.
                        if line.trim_start().starts_with(name) && line.trim_start()[name.len()..].trim_start().starts_with(')') {
                            return None;
                        }
                        if !quoted && line.contains(['$', '`', '\\']) {
                            return None;
                        }
                    }
                }
                continue;
            }
            ';' | '|' | '&' => {
                take(&mut words, &mut word, &mut file);
                done(&mut words)?;
                if file {
                    return None;
                }
            }
            '<' | '>' => {
                // The number in `2>x` is no argument either.
                file |= word.as_deref().is_some_and(|w| w.bytes().all(|b| b.is_ascii_digit()));
                take(&mut words, &mut word, &mut file);
                if file {
                    return None;
                }
                if let Some(here) = after.strip_prefix('<').filter(|h| c == '<' && !h.starts_with('<')) {
                    let tabs = here.starts_with('-');
                    let here = here.strip_prefix('-').unwrap_or(here).trim_start_matches([' ', '\t']);
                    let quote = here.chars().next().filter(|q| matches!(q, '\'' | '"'));
                    let here = &here[usize::from(quote.is_some())..];
                    let end = here.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(here.len());
                    let (name, more) = here.split_at(end);
                    let more = match quote {
                        Some(q) => more.strip_prefix(q)?,
                        None => more,
                    };
                    if name.is_empty() || !(more.is_empty() || more.starts_with([' ', '\t', '\n', ';', '|', '&', '>'])) {
                        return None;
                    }
                    heres.push((name, tabs, quote.is_some()));
                    rest = more;
                    continue;
                }
                // `<<<`, `>>` and `2>&1`. What follows is a word like any other, but `<(` and `>(` run commands.
                let after = after.trim_start_matches(['<', '>']);
                let after = after.strip_prefix('&').unwrap_or(after);
                if after.starts_with(['(', '#']) {
                    return None;
                }
                // What a redirection names is no program.
                if words.is_empty() {
                    return None;
                }
                file = true;
                rest = after.trim_start_matches([' ', '\t']);
                continue;
            }
            // A comment in one of the shells and not in the other.
            '#' if !letter_before => return None,
            '\\' | '`' | '(' | ')' | '{' | '}' => return None,
            c if !c.is_ascii_graphic() => return None,
            c => {
                word.get_or_insert_default().push(c);
                plain_before = c.is_ascii_alphanumeric();
            }
        }
        rest = after;
    }
}

/// The same for what follows a `$(`. Arithmetic is not read.
fn substitution(rest: &str, nested: u32) -> Option<&str> {
    let after = (nested < 8 && !rest.starts_with('(')).then(|| plainly_harmless(rest, nested + 1)).flatten()?;
    // The outermost one covers those inside it.
    let end = rest.len() - after.len() - 1;
    let agrees = |comments| old_bash_end(rest, comments).is_some_and(|at| at.is_none_or(|at| at == end));
    (nested > 0 || agrees(false) && agrees(true)).then_some(after)
}

/// Where the Bash 3.2 of macOS ends a `$(`: it counts quotes and brackets and knows no here-documents, so a text in one
/// can end it early, and what follows would run. `Some(None)` if it finds no end, so that nothing runs. Versions differ
/// in whether a comment is left out. `None` for what is not known here.
fn old_bash_end(text: &str, comments: bool) -> Option<Option<usize>> {
    let mut open = vec![')'];
    let mut chars = text.char_indices().peekable();
    let mut before = ' ';
    while let Some((at, c)) = chars.next() {
        let Some(&end) = open.last() else { break };
        let next = chars.peek().map(|(_, c)| *c);
        if end == '\'' {
            if c == end {
                open.pop();
            }
        } else if c == '\\' {
            chars.next();
        } else if c == end {
            open.pop();
            if open.is_empty() {
                return Some(Some(at));
            }
        } else if c == '$'
            && (end != '`' && matches!(next, Some('{' | '[')) || end == ')' && matches!(next, Some('\'' | '"')))
        {
            return None;
        } else if c == '$' && end == '"' && next == Some('(') {
            chars.next();
            open.push(')');
        } else if c == '`' && end != '`' || end == ')' && matches!(c, '\'' | '"') {
            open.push(c);
        } else if end == ')' && c == '(' {
            open.push(')');
        } else if end == ')' && c == '#' && comments && (before.is_whitespace() || ";|&(".contains(before)) {
            while chars.next_if(|(_, c)| *c != '\n').is_some() {}
        }
        before = c;
    }
    Some(None)
}

/// Whether there is surely no commit in a text, where `makes_commit` may think so: a quote inside `$(` does not end the
/// quote around it, and what follows its `)` is not run.
fn surely_no_commit(text: &str) -> bool {
    // Quotes for PowerShell only, its `--%`, and line breaks of Windows are left alone.
    let odd = |c: char| matches!(c, '\r' | '\0' | '\u{2018}'..='\u{201f}');
    !text.contains(odd) && !text.contains("--%") && plainly_harmless(text, 0).is_some()
}

pub fn of_command(text: &str) -> Vec<XEffect> {
    let mut found = Vec::new();
    if ['\\', '`'].iter().any(|escape| makes_commit(text, *escape, 0)) && !surely_no_commit(text) {
        found.push(XEffect::GitCommit);
    }
    if ['\\', '`'].iter().any(|escape| skips_in_group(text, *escape, 0)) {
        found.push(XEffect::SkipGitHooks);
    }
    // Also as a shell reads it: a comment or a quoted text then holds no word such as `--help` that would excuse.
    for written in simple(text).into_iter().chain(spoken(text)) {
        let words: Vec<_> = written.iter().map(|w| w.to_lowercase()).collect();
        let after = After::new(&words, &written);
        // Any word may be the program: `sudo rm`, `xargs rm`, `bash -c "rm a"`, `X=1 rm`.
        for (i, word) in words.iter().enumerate() {
            of_program(program(word), &after, i + 1, &mut found);
        }
    }
    // Here letter case counts, since `git switch -c` only makes a branch, and `-C` moves one that is there. Only as a shell reads it, so that a
    // message about such a command is none.
    if spoken(text).iter().any(|words| forces_git(words)) {
        found.push(XEffect::DestructiveEdit);
    }
    if writes_to_device(text) {
        found.push(XEffect::PermanentDelete);
    }
    let mut seen = Vec::new();
    found.retain(|e| {
        let kind = std::mem::discriminant(e);
        !seen.contains(&kind) && {
            seen.push(kind);
            true
        }
    });
    found
}

/// Whether a command of Git throws work away that can't be had back, or moves a branch away from it. What `of_program` finds by any of its words
/// is not here.
fn forces_git(words: &[String]) -> bool {
    let of = |at: usize| {
        let Some((does, args)) = behind_git(&words[at + 1..]).split_first() else { return false };
        let args = || args.iter().take_while(|w| *w != "--");
        // Git takes a long option also if it is cut short.
        let long = |name: &str| args().any(|w| w.len() > 4 && w.starts_with("--") && name.starts_with(w.split('=').next().unwrap_or(w)));
        let short = |letters: &[char]| args().any(|w| w.starts_with('-') && !w.starts_with("--") && w.contains(letters));
        let first = args().find(|w| !w.starts_with('-')).map(String::as_str);
        match does.as_str() {
            "worktree" => match first {
                Some("remove" | "move") => short(&['f']) || long("--force"),
                Some("add") => short(&['B']),
                _ => false,
            },
            // The usual step in a new repository only names one, and never asked.
            "branch" if args().filter(|w| *w != "-M").count() == 1 && short(&['M']) => false,
            "branch" => short(&['f', 'M', 'C']) || long("--force"),
            "update-ref" => args().filter(|w| !w.starts_with('-')).count() > 1,
            // What is known of the branches of another repository is had back from there.
            "fetch" | "pull" => args().any(|w| w.starts_with('+') && w.split_once(':').is_some_and(|(_, to)| !to.contains("remotes/"))),
            "apply" => short(&['R']) || long("--reverse"),
            "switch" => short(&['C']) || long("--force-create"),
            "reflog" => matches!(first, Some("expire" | "delete")),
            "gc" => args().any(|w| w.starts_with("--prune") && w != "--prune=never"),
            "prune" => !short(&['n']) && !long("--dry-run"),
            "reset" => long("--merge"),
            // What `foreach` starts is a command of its own.
            "submodule" if first == Some("foreach") => false,
            "rm" | "submodule" => short(&['f']) || long("--force"),
            // `-b` only makes a new one.
            "checkout" => short(&['B', 'f']) || long("--force"),
            "checkout-index" => short(&['f']) || long("--force"),
            "read-tree" => long("--reset"),
            "filter-branch" | "filter-repo" => true,
            _ => false,
        }
    };
    // Only as the program, since any text can name such a command.
    (0..behind_options(words).end).any(|at| program(&words[at]).eq_ignore_ascii_case("git") && of(at))
}

/// The words behind Git's own options, some of which take the next word.
fn behind_git(rest: &[String]) -> &[String] {
    const VALUES: &[&str] = &["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--super-prefix", "--attr-source"];
    let mut from = 0;
    while let Some(w) = rest.get(from).filter(|w| w.starts_with('-')) {
        from += if VALUES.contains(&w.as_str()) { 2 } else { 1 };
    }
    rest.get(from..).unwrap_or_default()
}

/// Whether a command of Git only makes a branch or shows what was put aside, although its name can also throw changes away. `words` are all
/// that follow, so nothing else may stand there.
fn only_adds(words: &[String]) -> bool {
    let name = |w: &String| !w.is_empty() && !w.starts_with('-') && w.chars().all(|c| c.is_alphanumeric() || "/._-~".contains(c));
    let words = behind_git(words);
    let words = words.strip_suffix(&["2>/dev/null".to_string()]).unwrap_or(words);
    match words {
        [does, b, new, from @ ..] if does == "checkout" && b == "-b" => name(new) && from.len() < 2 && from.iter().all(name),
        [does, list, rest @ ..] if does == "stash" && list == "list" => rest.is_empty(),
        [does, show, rest @ ..] if does == "stash" && show == "show" => rest.iter().all(|w| w == "-p" || w == "--stat"),
        _ => false,
    }
}

/// Whether a word names a disk or another device whose content would be lost, such as `/dev/sda` or `\\.\PhysicalDrive0`.
fn is_device(word: &str) -> bool {
    // These keep nothing, or are only another name for a stream or for memory.
    const HARMLESS: &[&str] = &["null", "zero", "full", "random", "urandom", "stdin", "stdout", "stderr", "tty", "ptmx"];
    let word = word.trim_matches(['\'', '"']).to_lowercase().replace('\\', "/");
    if let Some(name) = word.strip_prefix("/dev/") {
        // A dot or colon at the end is that of a sentence around it.
        let name = name.trim_end_matches(['.', ':']);
        let folder = ["fd/", "pts/", "shm/", "tcp/", "udp/"].iter().any(|f| name.starts_with(f));
        return !name.is_empty() && !folder && !HARMLESS.contains(&name);
    }
    word.strip_prefix("//./").is_some_and(|n| n.starts_with("physicaldrive") || n.trim_end_matches('/').ends_with(':'))
}

/// Whether a redirection in this text leads to a device.
fn writes_to_device(text: &str) -> bool {
    text.match_indices('>').any(|(at, _)| {
        // Of a run of them only the last is looked at, or a long one would be read once for each.
        if text[at + 1..].starts_with('>') {
            return false;
        }
        let rest = text[at + 1..].trim_start_matches(['|', '!']).trim_start();
        // Only what a device name can have, so that text right behind it doesn't count. Quotes may stand around the name
        // or its parts.
        let mut name = String::new();
        for c in rest.chars() {
            match c {
                '\'' | '"' if name.is_empty() || name.ends_with('/') => {}
                // Only Windows names have backslashes.
                '\\' if name.starts_with("/dev/") => break,
                c if c.is_alphanumeric() || "/\\._-:$".contains(c) => name.push(c),
                _ => break,
            }
        }
        is_device(&name)
    })
}

/// Options of a program whose value is the next word.
const OF_GH: &[&str] = &["-r", "--repo", "--hostname"];
const OF_DOCKER: &[&str] = &["-h", "--host", "--context", "-c", "--config", "-f", "--file", "-p", "--project-name"];
const OF_PACKAGES: &[&str] = &[
    "-w", "--workspace", "-f", "--filter", "-c", "--dir", "--cwd", "--prefix", "--config", "--registry", "--manifest-path",
];
/// All of the above and more. Both lists are used, since a word that is no value of one program may be one of another.
const OF_DOCKER_TOO: &[&str] = &[
    "-h", "--host", "--context", "-c", "--config", "-f", "--file", "-p", "--project-name", "-l", "--log-level", "--env-file",
    "--profile", "--project-directory", "--ansi", "--progress", "--parallel", "--tlscacert", "--tlscert", "--tlskey",
];
const OF_PACKAGES_TOO: &[&str] = &[
    "-w", "--workspace", "-f", "--filter", "-c", "--dir", "--cwd", "--prefix", "--config", "--registry", "--manifest-path",
    "--tag", "--otp", "--access", "--userconfig", "--globalconfig", "--cache", "--loglevel", "--auth-type", "--color", "-z",
    "--target-dir", "--lockfile-path", "--directory", "--project", "--cache-dir", "--config-file", "--reporter",
];
const VALUES: [&[&str]; 5] = [OF_GH, OF_DOCKER, OF_PACKAGES, OF_DOCKER_TOO, OF_PACKAGES_TOO];

/// The words of one command, and what there is from each place on. It is all worked out once, since every word may be the
/// program, and a look through the rest for each of them would take very long for a long command.
struct After<'a> {
    words: &'a [String],
    /// The same with their letter case.
    written: &'a [String],
    /// Where each word last stands, and the last of those that begin or look like these.
    last: HashMap<&'a str, usize>,
    hooks: Option<usize>,
    get: Option<usize>,
    wipe: Option<usize>,
    change: Option<usize>,
    of: Option<usize>,
    drive: Option<usize>,
    force: Option<usize>,
    delete: Option<usize>,
    device: Option<usize>,
    /// From each place on: the next `config`, how many words are no options, and for each list of `VALUES` the next word
    /// that is no option and no value of one.
    config: Vec<usize>,
    bare: Vec<usize>,
    plain: [Vec<usize>; VALUES.len()],
}

impl<'a> After<'a> {
    fn new(words: &'a [String], written: &'a [String]) -> Self {
        let n = words.len();
        let last: HashMap<_, _> = words.iter().enumerate().map(|(i, w)| (w.as_str(), i)).collect();
        let find = |f: &dyn Fn(&str) -> bool| words.iter().rposition(|w| f(w));
        let (mut config, mut bare) = (vec![n; n + 2], vec![0; n + 2]);
        for i in (0..n).rev() {
            config[i] = if words[i] == "config" { i } else { config[i + 1] };
            bare[i] = bare[i + 1] + usize::from(!words[i].starts_with('-'));
        }
        let plain = VALUES.map(|values| {
            let mut next = vec![n; n + 2];
            for i in (0..n).rev() {
                let w = words[i].as_str();
                next[i] = if values.contains(&w) { next[i + 2] } else if w.starts_with(['-', '+']) { next[i + 1] } else { i };
            }
            next
        });
        Self {
            words,
            written,
            last,
            hooks: find(&|w| w.starts_with("core.hookspath")),
            get: find(&|w| w.starts_with("--get")),
            wipe: find(&|w| w.starts_with("/w")),
            change: find(&|w| w.starts_with('/') && !matches!(w, "/enum" | "/v" | "/?")),
            of: find(&|w| w.starts_with("of=")),
            drive: find(&|w| w.len() == 2 && w.ends_with(':')),
            // What follows the `c` of `git switch` is a name, as in `-cfix`.
            force: find(&|w| w.strip_prefix('-').and_then(|g| g.split('c').next())
                .is_some_and(|g| g.contains('f') && g.chars().all(|c| "dfmqt".contains(c)))),
            // Other letters than those of `git branch` are a value, as in `--sort -committerdate`.
            delete: find(&|w| w.strip_prefix('-')
                .is_some_and(|g| g.contains('d') && g.chars().all(|c| "acdfilmqrtuvz".contains(c)))),
            device: find(&is_device),
            config,
            bare,
            plain,
        }
    }

    fn has(&self, from: usize, word: &str) -> bool {
        self.last.get(word).is_some_and(|at| *at >= from)
    }

    /// The first words from there on that are no options and no values of those in `VALUES[list]`.
    fn plain_words(&self, list: usize, from: usize) -> [&'a str; 3] {
        let mut at = from;
        [(); 3].map(|()| {
            let word = self.words.get(self.plain[list][at.min(self.words.len())]);
            at = self.plain[list][at.min(self.words.len())] + 1;
            word.map_or("", String::as_str)
        })
    }
}

/// Whether any part of a command may send something: a program that does, or an address.
fn may_send(text: &str) -> bool {
    const SENDERS: &[&str] = &[
        "curl", "wget", "iwr", "invoke-webrequest", "irm", "invoke-restmethod", "ssh", "scp", "sftp", "rsync", "ftp", "nc",
        "ncat", "telnet", "send-mailmessage",
    ];
    // The name of `gh` is short and also that of a folder, as in `cd gh`, so it only counts where a program may stand.
    let gh = |words: &Vec<String>| words[..behind_options(words).end].iter().any(|w| program(w) == "gh");
    let lower = |w: Vec<String>| w.iter().map(|w| w.to_lowercase()).collect::<Vec<_>>();
    let mut all = commands(text).into_iter().chain(spoken(text).into_iter().map(lower));
    text.contains("://") || all.any(|words| gh(&words) || words.iter().any(|w| SENDERS.contains(&program(w))))
}

/// Whether a command seems to send something to another computer.
pub fn sends(text: &str) -> bool {
    may_send(text) && !excused(text, |words| !names_far(words) && is_harmless(words))
}

/// Whether what a command prints may come from another computer: it sends something there, or a program for versions or
/// packages gets something.
pub(crate) fn loads(text: &str) -> bool {
    const ALWAYS: &[&str] = &["npx", "uvx", "pipx"];
    const PROGRAMS: &[&str] = &[
        "git", "npm", "pnpm", "yarn", "bun", "pip", "pip3", "uv", "cargo", "go", "gem", "composer", "docker", "podman", "brew",
        "apt", "apt-get", "winget", "choco", "scoop",
    ];
    const GET: &[&str] = &[
        "fetch", "pull", "clone", "push", "ls-remote", "submodule", "view", "info", "show", "search", "install", "i", "ci", "add",
        "update", "upgrade", "download", "get", "index", "audit", "run",
    ];
    // These stay on this computer, though they are called like something that does not.
    let here = |name: &str, does: &str| match name {
        "git" => matches!(does, "show" | "add"),
        "docker" | "podman" => false,
        _ => does == "run",
    };
    let gets = |words: &Vec<String>| {
        let starts = &words[..behind_options(words).end];
        starts.iter().any(|w| ALWAYS.contains(&program(w))) || words.iter().enumerate().any(|(i, w)| {
            let name = program(w);
            let stands = i < starts.len() || (i > 0 && words[i - 1] == "-m");
            stands && PROGRAMS.contains(&name) && words[i + 1..].iter().any(|d| GET.contains(&d.as_str()) && !here(name, d))
        })
    };
    let lower = |w: Vec<String>| w.iter().map(|w| w.to_lowercase()).collect::<Vec<_>>();
    sends(text) || commands(text).iter().any(gets) || spoken(text).into_iter().map(lower).any(|w| gets(&w))
}

/// The same for the files that a command names. A program that sends nothing, such as grep, may name an address and a file.
pub fn sends_files(text: &str) -> bool {
    may_send(text) && !excused(text, is_harmless)
}

/// Whether a command that may send something surely doesn't. Only what is fully understood is excused, since a mistake
/// here would hide from the user that a key leaves.
fn excused(text: &str, harmless: impl Fn(&[Token]) -> bool) -> bool {
    // What a shell would still change, what the two shells read differently, and settings that lead requests elsewhere.
    let plain = text.replace("\\\r\n", " ").replace("\\\n", " ");
    if !plain.is_ascii() || plain.contains(['$', '`', '(', '{', '^', '\\']) || plain.to_lowercase().contains("proxy") {
        return false;
    }
    let all = tokens(&plain, '\\');
    // Another program could get the address through a pipe or a file.
    let far = all.iter().any(|w| names_far(w));
    all.iter().all(|w| {
        let quiet = !far && !has_sender(w) && !w.iter().any(|t| t.text.contains("://"));
        quiet || stays_here(w) || (!has_sender(w) && harmless(w))
    })
}

/// Whether a command is of a program that sends nothing, whatever its arguments are.
fn is_harmless(words: &[Token]) -> bool {
    const HARMLESS: &[&str] = &[
        "[", "cat", "cd", "cp", "cut", "diff", "echo", "egrep", "false", "fgrep", "grep", "head", "jq", "less", "ls", "mkdir",
        "more", "mv", "printf", "rg", "sed", "sort", "tail", "tee", "test", "touch", "tr", "true", "uniq", "wc", "add-content",
        "get-content", "out-file", "select-string", "set-content", "write-host", "write-output",
    ];
    // Of git's commands, these stay on this computer whatever their arguments are.
    const LOCAL_GIT: &[&str] = &["add", "blame", "commit", "diff", "grep", "log", "show", "status", "tag"];
    // As it is written, since `./test` is a program of the project.
    let Some(name) = words.first().map(|t| t.text.to_lowercase()) else { return true };
    match name.as_str() {
        "git" => words.get(1).is_some_and(|c| LOCAL_GIT.contains(&c.text.as_str())),
        // With more words, it runs a script with arguments.
        "." | "source" => words.len() == 2,
        name => HARMLESS.contains(&name),
    }
}

/// Whether these words hold an address with `://` that is not on this computer.
fn names_far(words: &[Token]) -> bool {
    let far = |t: &str| t.match_indices("://").any(|(at, _)| !leads_here(&t[at + 3..]));
    words.iter().any(|t| far(&t.text))
}

/// Whether the address at the start of a text, after any `://`, is surely on this computer. A name that is cut off early
/// could go on to another one, as in `localhost~.evil.test`.
fn leads_here(address: &str) -> bool {
    // None of these can be part of a host name for curl. A `%`, a bracket or a brace could.
    let host = authority(address).split(|c: char| "!$'\"^`*<>=;,&()+".contains(c)).next().unwrap_or("");
    let (name, port) = match host.find(']') {
        Some(end) if host.starts_with('[') => host.split_at(end + 1),
        _ => host.split_at(host.find(':').unwrap_or(host.len())),
    };
    let port_ok = port.is_empty() || port.strip_prefix(':').is_some_and(|p| p.chars().all(|c| c.is_ascii_digit()));
    port_ok && is_here(&name.trim_end_matches('.').to_lowercase())
}

/// Whether any of these words is a program that sends, also within a longer text.
fn has_sender(words: &[Token]) -> bool {
    let split = |c: char| c.is_whitespace() || ends(c) || matches!(c, '\'' | '"');
    words.iter().any(|t| t.text.split(split).any(|w| !w.is_empty() && may_send(w) && !w.contains("://")))
}

/// Whether this is curl with only options that are known here, and only addresses on this computer.
fn stays_here(words: &[Token]) -> bool {
    // Those that take a value, and those that don't. Not -L, since an answer could then lead elsewhere.
    const VALUE: &[&str] = &[
        "--data", "--data-ascii", "--data-binary", "--data-raw", "--data-urlencode", "--form", "--form-string", "--header",
        "--json", "--max-time", "--output", "--request", "--retry", "--upload-file", "--user", "--write-out",
    ];
    const FLAG: &[&str] = &["--fail", "--get", "--head", "--include", "--insecure", "--show-error", "--silent", "--verbose"];
    let mut words = words.iter().filter(|t| !t.file).map(|t| t.text.as_str());
    if words.next() != Some("curl") {
        return false;
    }
    let mut hosts = 0;
    while let Some(word) = words.next() {
        if let Some(name) = word.strip_prefix("--") {
            let known = |list: &[&str], n: &str| list.contains(&n);
            let (option, value) = name.split_once('=').map_or((word, false), |(n, _)| (&word[..n.len() + 2], true));
            if known(VALUE, option) {
                if !value {
                    words.next();
                }
            } else if value || !known(FLAG, option) {
                return false;
            }
        } else if let Some(letters) = word.strip_prefix('-').filter(|l| !l.is_empty()) {
            let rest = letters.trim_start_matches(|c| "sSfikvGI".contains(c));
            match rest.chars().next() {
                None => {}
                Some(c) if "dFHXoumTw".contains(c) => {
                    if rest.len() == 1 {
                        words.next();
                    }
                }
                Some(_) => return false,
            }
        } else {
            let address = ["http://", "https://"].iter().find_map(|s| word.strip_prefix(s)).unwrap_or(word);
            if !leads_here(address) {
                return false;
            }
            hosts += 1;
        }
    }
    hosts > 0
}

/// What the program `name` does with the words from `from` on.
fn of_program(name: &str, after: &After, from: usize, found: &mut Vec<XEffect>) {
    use XEffect::*;
    let has = |w: &str| after.has(from, w);
    let any = |at: Option<usize>| at.is_some_and(|at| at >= from);
    let installs = || has("install") || has("add") || has("i");
    published(name, after, from, found);
    match name {
        "git" => {
            if has("push") {
                found.push(GitPush);
            }
            let skips = has("--no-verify") || (has("commit") && has("-n"));
            if skips || any(after.hooks) {
                found.push(SkipGitHooks);
            }
            let written = after.written.get(from..).unwrap_or_default();
            let drops = ["checkout", "restore", "clean", "stash"].iter().any(|n| has(n)) && !only_adds(written);
            // Also `-f` and `-d` in a group of options, such as `-qf` and `-Df`.
            let forced = has("--force") || has("--discard-changes") || any(after.force);
            let deletes = has("-d") || has("--delete") || any(after.delete);
            if drops || (has("switch") && forced) || (has("reset") && has("--hard"))
                || ((has("branch") || has("update-ref")) && deletes)
            {
                found.push(DestructiveEdit);
            }
            // With a name and a value it writes a setting for all projects.
            let reads = ["get", "list", "--list", "-l"].iter().any(|w| has(w)) || any(after.get);
            let behind = (after.config[from.min(after.words.len())] + 1).min(after.words.len());
            let words = after.bare[behind];
            // These change a setting with a single name, or with none. Further on, a word is a name or what is looked for.
            let edits = after.words.get(behind).is_some_and(|w| matches!(w.as_str(), "unset" | "remove-section" | "rename-section" | "edit"))
                || ["--unset", "--unset-all", "--remove-section", "--rename-section", "--edit", "-e"].iter().any(|w| has(w));
            if (has("--global") || has("--system")) && (words > 1 && !reads || has("config") && edits) {
                found.push(StandingRule);
            }
        }
        "rm" | "rmdir" | "rd" | "del" | "erase" | "ri" | "unlink" | "shred" | "remove-item" | "clear-recyclebin"
        | "-delete" | "format-volume" | "clear-disk" | "remove-partition" | "diskpart" => found.push(PermanentDelete),
        // Only with a drive, since `npm run format` is another program.
        "format" if any(after.drive) => found.push(PermanentDelete),
        "cipher" if any(after.wipe) => found.push(PermanentDelete),
        "vssadmin" if has("delete") && has("shadows") => found.push(PermanentDelete),
        "tee" | "cp" | "copy" if any(after.device) => found.push(PermanentDelete),
        "bcdedit" if any(after.change) => {
            found.push(ModifySecuritySettings)
        }
        "dd" if any(after.of) => found.push(PermanentDelete),
        n if n.starts_with("mkfs") || n.ends_with("]::delete") => found.push(PermanentDelete),
        "truncate" | "clear-content" | "clc" => found.push(DestructiveEdit),
        "cp" | "mv" | "copy" | "move" if has("/dev/null") => found.push(DestructiveEdit),
        "setx" | "crontab" | "register-scheduledtask" | "new-service" => found.push(StandingRule),
        "schtasks" if has("/create") || has("/change") || has("/delete") => found.push(StandingRule),
        "reg" if has("add") || has("delete") || has("import") => found.push(StandingRule),
        "set-executionpolicy" => found.push(ModifySecuritySettings),
        "npm" | "pnpm" | "yarn" | "bun" | "pip" | "pip3" | "uv" | "cargo" | "gem" | "go" if installs() => {
            found.push(InstallThirdPartyCode)
        }
        // These fetch a package and run it, as `npx` does.
        "pnpm" | "yarn" if has("dlx") => found.push(InstallThirdPartyCode),
        "npm" | "bun" if [2, 4].iter().any(|list| {
            let first = after.plain_words(*list, from)[0];
            first == "x" || (name == "npm" && first == "exec")
        }) => found.push(InstallThirdPartyCode),
        "npx" | "uvx" | "bunx" | "pipx" => found.push(InstallThirdPartyCode),
        "winget" | "choco" | "scoop" | "apt" | "apt-get" | "brew" | "dnf" | "pacman" | "msiexec" if from < after.words.len() => {
            found.push(InstallSoftware)
        }
        "curl" | "wget" | "iwr" | "invoke-webrequest" | "irm" | "invoke-restmethod" | "start-bitstransfer" => {
            found.push(Download)
        }
        "taskkill" | "kill" | "pkill" | "killall" | "stop-process" | "spps" | "shutdown" | "reboot" | "poweroff"
        | "stop-computer" | "restart-computer" => found.push(StopForeignProcess),
        "set-mppreference" | "netsh" | "ufw" | "set-netfirewallprofile" => found.push(DisableProtection),
        _ => {}
    }
}

/// What others get to see, or can no longer get: packages, releases, and what is said on GitHub in the user's name.
fn published(name: &str, after: &After, from: usize, found: &mut Vec<XEffect>) {
    use XEffect::*;
    // Any word can be the program, so this is only worked out where it has to be.
    const PROGRAMS: &[&str] =
        &["gh", "cargo", "npm", "pnpm", "yarn", "bun", "twine", "uv", "gem", "docker", "podman"];
    if !PROGRAMS.contains(&name) {
        return;
    }
    let has = |w: &str| after.has(from, w);
    // Words are in lower case here, so for docker `-h` may be `-H`, which takes a host. It only asks for help at the end.
    let docker = matches!(name, "docker" | "podman");
    let short_help = if docker { from < after.words.len() && after.words.last().is_some_and(|w| w == "-h") } else { has("-h") };
    if has("--help") || short_help {
        return;
    }
    let tries = has("--dry-run") || (name == "cargo" && has("-n"));
    let lists: &[usize] = match name {
        "gh" => &[0],
        "docker" | "podman" => &[1, 3],
        _ => &[2, 4],
    };
    for &list in lists {
        let words = after.plain_words(list, from);
        let two = (words[0], words[1]);
        match (name, two) {
            // A gist is there for all who have its address, also one that is not listed.
            ("gh", ("pr", "merge") | ("release", "create") | ("gist", "create" | "edit")) => found.push(PublishPublic),
            ("gh", ("pr", "create" | "edit" | "ready" | "close" | "reopen" | "comment" | "review")
                | ("issue", "create" | "edit" | "close" | "reopen" | "comment")) => found.push(SendAsUser),
            ("gh", ("release" | "repo" | "issue" | "gist", "delete") | ("release", "delete-asset")) => found.push(PermanentDelete),
            // Where the words stand is not looked at, so a `delete` elsewhere counts too.
            ("gh", ("api", _)) if ["-xdelete", "-x=delete", "--method=delete"].iter().any(|w| has(w))
                || ((has("-x") || has("--method")) && has("delete")) => found.push(PermanentDelete),
            ("gh", ("release", "edit" | "upload")) => found.push(PublishPublic),
            ("gh", ("repo", "create")) if has("--public") => found.push(PublishPublic),
            ("gh", ("repo", "edit")) if has("--visibility=public") || (has("--visibility") && has("public")) => {
                found.push(PublishPublic)
            }
            ("cargo" | "npm" | "pnpm" | "yarn" | "bun" | "uv", ("publish", _)) if !tries => found.push(PublishPublic),
            ("yarn", ("workspace", _)) if !tries && words[2] == "publish" => found.push(PublishPublic),
            ("npm" | "pnpm", ("unpublish", _)) if !tries => found.push(PermanentDelete),
            ("twine", ("upload", _)) | ("gem", ("push", _)) => found.push(PublishPublic),
            ("docker" | "podman", ("push", _) | ("image" | "compose" | "manifest", "push")) => found.push(PublishPublic),
            ("docker" | "podman", _) if has("--push") => found.push(PublishPublic),
            _ => {}
        }
    }
}
