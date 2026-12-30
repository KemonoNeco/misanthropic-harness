//! Finds the folders that a text names, such as a command, by what is really on the disk.
//!
//! A text doesn't say where a name ends: it can go on after a space, a bracket or a comma, and `/a/shop (old)` is not `/a/shop`. So each
//! reading counts for which something is there. That can be too much, which costs a question at most. Too little would let out what is in a
//! folder that nobody noted.
//!
//! This is no shell. Where one would put a name together (`shop$X`), the folder that it lies in counts, since it may be any in there. A pattern
//! (`sh*`, `shop{,-old}`) counts by what it stands for just now if that is little, and else by the folder.
//!
//! Whoever says yes to a folder clears all in it for good, so no command may ask for more than it names either: a path that only goes on
//! behind a quote or a bracket (`"$HOME"/*`) begins no new one, and what is above counts only if nothing better is there.
//!
//! What isn't on the disk isn't found. **What it can't see**, since the name doesn't stand in the text: what a program reads by itself, what the
//! output of another command says (`"/a/shop $(echo '(old)')/x"`), what code puts together (`'/a/shop' + ' (old)/x'`), a neighbour with a longer
//! name that a loop or a parameter puts together, and a value from a file that a shell reads.
//!
//! So a value or a word may only be believed in a command of a small, strict form, see [`plain`]. For any other one, whoever asks the user
//! has to ask for all that it could mean as well.

use crate::settings::is_elsewhere;
use globset::GlobBuilder;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

/// How many names are looked up for one text. Beyond that, a name is only taken to go on as far as its word does.
const LOOKS: usize = 1_000_000;
/// The most entries of a folder that are looked at, and how deep a name goes.
const ENTRIES: usize = 1_000_000;
const DEEP: usize = 64;
/// The longest name on all usual disks, in bytes.
const NAME: usize = 255;
/// The most folders that a command goes to first, from which its names can count too.
const FROM: usize = 20;
/// Where a system keeps its programs. Nothing private is there.
const SYSTEM: &[&str] = &["/bin", "/sbin", "/usr/bin", "/usr/sbin", "/usr/local/bin", "/opt/homebrew/bin"];
/// What stands before a folder to which a command goes. Others count as well, but these come first.
const GOES: &[&str] = &["cd", "pushd", "chdir", "Set-Location", "Push-Location", "sl", "-C", "--directory", "--chdir", "--prefix"];
/// Behind one of these, a shell or a pattern puts a name together.
const JOINS: &[char] = &['{', '*', '?', '[', '$', '`'];

/// The real folders that this text names. For a file, that is the folder that it lies in. Names count from the project and from where the
/// text goes with `cd`, and links by where they lead. Folders in the project are among them.
pub fn folders(text: &str, project: &Path) -> BTreeSet<PathBuf> {
    folders_from(text, project, std::env::home_dir().as_deref())
}

fn folders_from(text: &str, project: &Path, home: Option<&Path>) -> BTreeSet<PathBuf> {
    let (from, home) = (vec![(project.into(), true)], home.map(Path::to_path_buf));
    let mut disk = Disk { lists: HashMap::new(), left: LOOKS, found: BTreeSet::new(), dirs: vec![], above: vec![], is_named: false, sure: true, fits: HashMap::new(), from, home };
    // As it stands, and with what its variables stand for: the project by its name, and also as the folder in which the text is by then.
    let text = &without_stars(&without_remarks(text));
    let mut all = vec![text.to_string()];
    let place = project.to_string_lossy();
    for here in [place.as_ref(), "."] {
        let new = Values::new(here, disk.home.as_deref()).put_in(text, 0);
        if !all.contains(&new) {
            all.push(new);
        }
    }
    all.iter().for_each(|t| disk.reads_all(t));
    let is_system = |f: &PathBuf| cfg!(unix) && SYSTEM.iter().any(|s| f == Path::new(s));
    disk.found.retain(|f| !is_system(f));
    disk.found
}

/// A name of a variable at the start of this text.
fn variable(text: &str) -> &str {
    let end = text.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(text.len());
    if text.starts_with(|c: char| c.is_ascii_digit()) { "" } else { &text[..end] }
}

/// The word at the start of this text as a shell takes it, without its quotes, and its length there.
fn word(text: &str) -> (String, usize) {
    let (mut out, mut open, mut is_plain) = (String::new(), None, false);
    for (i, c) in text.char_indices() {
        match open {
            _ if is_plain => (is_plain, _) = (false, out.push(c)),
            None if c == '\\' => is_plain = true,
            None if c == '"' || c == '\'' => open = Some(c),
            Some(q) if q == c => open = None,
            None if c.is_whitespace() || ";&|)`".contains(c) => return (out, i),
            _ => out.push(c),
        }
    }
    (out, text.len())
}

/// Commands that give a variable a value that does not stand there.
const SETS: [&str; 9] = ["read", "for", "foreach", "select", "mapfile", "readarray", "getopts", "unset", "printf"];

/// What the variables of a command stand for.
struct Values<'a> {
    /// Those that are set in it.
    known: HashMap<String, String>,
    /// Those that got a value somewhere that nobody knows, or that were used without one.
    unknown: BTreeSet<String>,
    used: BTreeSet<String>,
    /// The project.
    here: &'a str,
    home: Option<String>,
}

/// The variables in this command whose value can't be told from it nor from the environment. What they stand for can be anywhere.
pub fn unknown(command: &str, project: &Path) -> BTreeSet<String> {
    let mut values = Values::new(&project.to_string_lossy(), std::env::home_dir().as_deref()).unknown_in(command);
    // By a number or a sign, a script means what it was started with.
    values.remove("");
    values
}

impl Values<'_> {
    fn new<'a>(here: &'a str, home: Option<&Path>) -> Values<'a> {
        Values { known: HashMap::new(), unknown: BTreeSet::new(), used: BTreeSet::new(), here, home: home.map(|h| h.to_string_lossy().into_owned()) }
    }

    fn unknown_in(mut self, text: &str) -> BTreeSet<String> {
        self.put_in(text, 0);
        self.unknown.intersection(&self.used).cloned().collect()
    }

    fn of(&mut self, name: &str) -> String {
        self.used.insert(name.into());
        if let Some(v) = self.known.get(name) {
            return v.clone();
        }
        let found = match name {
            "HOME" | "USERPROFILE" => self.home.clone(),
            "PWD" => Some(self.here.into()),
            _ if self.unknown.contains(name) => None,
            _ => std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()),
        };
        let Some(v) = found else {
            self.unknown.insert(name.into());
            return ".".into();
        };
        // Only one that is a path. What else is in there is nobody's business.
        let is_path = Path::new(&v).is_absolute() && !v.contains('\n') && (cfg!(windows) || !v.contains(':')) || v == self.here;
        if is_path {
            return v;
        }
        // Such as `../other`. Nobody opens a file below all of the folders of programs.
        if name != "PATH" {
            self.unknown.insert(name.into());
        }
        ".".into()
    }

    /// Notes a value that is set in the text, which begins here.
    fn set(&mut self, name: &str, text: &str, deep: usize) {
        let raw = &text[..whole_word(text)];
        let whole = if deep < 4 && raw.len() < 1 << 12 { self.put_in(raw, deep + 1) } else { "$(".into() };
        let value = word(&whole).0;
        if whole.contains(['$', '`', '*', '?']) || value.len() > 1 << 12 {
            // What another command says, for example.
            self.known.remove(name);
            self.unknown.insert(name.into());
        } else {
            // It can have had another one before, such as in a loop.
            self.known.insert(name.into(), value);
        }
    }

    /// The text with the values of its variables, as far as they stand in it or are those of this program. One that nobody knows is taken for
    /// the folder in which the text is. It also writes out what a shell means by `cd` alone, `$(dirname x)` and `$'x'`.
    fn put_in(&mut self, text: &str, deep: usize) -> String {
        let most = text.len() * 4 + (1 << 16);
        let (mut out, mut at, mut before, mut sign, mut said) = (String::new(), 0, ' ', ';', "");
        while let Some(c) = text[at..].chars().next() {
            if out.len() > most {
                return out + &text[at..];
            }
            let rest = &text[at..];
            let is_start = before.is_whitespace() || "\"'`;|&(){}".contains(before);
            let (put, len) = if c == '$' {
                let name = variable(&rest[1..]);
                let braced = rest.strip_prefix("${").map(variable).unwrap_or_default();
                let set = rest[1 + name.len()..].trim_start_matches(' ');
                if let Some(inner) = rest.strip_prefix("$'") {
                    let end = inner.find('\'').unwrap_or(inner.len());
                    (unescaped(&inner[..end]), (end + 3).min(rest.len()))
                } else if let Some(says) = ["$(pwd)", "$(pwd -P)", "$(realpath .)", "$(readlink -f .)"].into_iter().find(|s| rest.starts_with(s)) {
                    (self.here.into(), says.len())
                } else if let Some(says) = ["$(dirname \"$0\")", "$(dirname $0)"].into_iter().find(|s| rest.starts_with(s)) {
                    // A command that isn't in a file is started by the name of the shell.
                    (self.here.into(), says.len())
                } else if rest.starts_with(TOP) {
                    let top = Path::new(self.here).ancestors().find(|p| p.is_absolute() && p.join(".git").exists());
                    (top.map_or(self.here.into(), |t| t.to_string_lossy().into_owned()), TOP.len())
                } else if let Some(inner) = rest.strip_prefix("$(dirname ").filter(|_| deep < 4) {
                    let len = whole_word(inner);
                    let of = word(&self.put_in(&inner[..len], deep + 1)).0;
                    (format!("{of}/.."), "$(dirname ".len() + len + usize::from(inner[len..].starts_with(')')))
                } else if let Some(name) = rest.get(..5).filter(|r| r.eq_ignore_ascii_case("$env:")).map(|_| variable(&rest[5..])).filter(|n| !n.is_empty()) {
                    (self.of(name), 5 + name.len())
                } else if !name.is_empty() && is_start && set.starts_with('=') && !set.starts_with("==") {
                    // As PowerShell sets one.
                    self.set(name, set[1..].trim_start_matches(' '), deep);
                    (rest[..1 + name.len()].into(), 1 + name.len())
                } else if !name.is_empty() {
                    (self.of(name), 1 + name.len())
                } else if !braced.is_empty() {
                    // What is behind the name there changes the value, such as `%/*`. The whole one is the best guess.
                    let mut open = 0;
                    let ends = |c: char| {
                        open += (c == '{') as i32 - (c == '}') as i32;
                        c == '}' && open == 0
                    };
                    let end = rest.find(ends).map_or(rest.len(), |e| e + 1);
                    let mut value = self.of(braced);
                    // `${a:-/b}` is `/b` if `a` has no value, and `${a:+/b}` if it has one.
                    let other = rest[2 + braced.len()..end].trim_end_matches('}').trim_start_matches(':');
                    if let Some(other) = other.strip_prefix(['-', '=', '+']).filter(|_| deep < 4) {
                        if self.unknown.contains(braced) || rest[2 + braced.len()..].trim_start_matches(':').starts_with('+') {
                            value = self.put_in(other, deep + 1).trim_matches(['"', '\'']).into();
                        }
                    }
                    if end != braced.len() + 3 {
                        self.unknown.insert(braced.into());
                    }
                    // `${PWD%/*}` is the folder above, and `${PWD/a/b}` can be one beside it.
                    let sign = &rest[2 + braced.len()..end];
                    if Path::new(&value).is_absolute() && (sign.starts_with("%/") || sign.starts_with('/')) {
                        value += "/..";
                    }
                    (value, end)
                } else {
                    ("$".into(), 1)
                }
            } else if c == '~' && is_start && !rest[1..].starts_with(|c: char| goes_on(c) || c == '/') {
                ("~/".into(), 1)
            } else if let Some(inner) = rest.strip_prefix("`dirname ").filter(|_| deep < 4) {
                let len = whole_word(inner).min(inner.find('`').unwrap_or(inner.len()));
                let of = word(&self.put_in(&inner[..len], deep + 1)).0;
                (format!("{of}/.."), "`dirname ".len() + len + usize::from(inner[len..].starts_with('`')))
            } else if rest.starts_with("`pwd`") {
                (self.here.into(), "`pwd`".len())
            } else if rest.starts_with("cd") && is_start && (";&|({`\n".contains(sign) || "\"'".contains(before) || follows(&out)) && goes_home(&rest[2..]) {
                ("cd ~/".into(), 2)
            } else {
                let name = if is_start { variable(rest) } else { "" };
                if let Some(new) = rest[name.len()..].strip_prefix('=').filter(|_| !name.is_empty()) {
                    self.set(name, new, deep);
                } else if !name.is_empty() && (SETS.contains(&said) || rest[name.len()..].starts_with("+=")) {
                    self.known.remove(name);
                    self.unknown.insert(name.into());
                }
                // `read a b` sets each of them.
                if ";&|\n".contains(c) {
                    said = "";
                } else if !name.is_empty() && !SETS.contains(&said) {
                    said = name;
                }
                // All of a word at once, or its rest could be taken for one.
                let len = name.len().max(c.len_utf8());
                (rest[..len].into(), len)
            };
            // One that nobody knows can be any name in a folder, also that of a link.
            let is_inside = c == '$' && put == "." && out.ends_with('/') && out.trim_end_matches('/').ends_with(goes_on);
            let put = if is_inside { "*".into() } else { put };
            let last = text[..at + len].chars().next_back().unwrap_or(' ');
            if last == '\n' || !last.is_whitespace() {
                sign = last;
            }
            (out, at, before) = (out + &put, at + len, last);
        }
        out
    }
}

/// The length of the word at the start of this text, with its quotes and with commands in it.
fn whole_word(text: &str) -> usize {
    let (mut open, mut inner, mut before) = (None, 0usize, ' ');
    for (i, c) in text.char_indices() {
        match open {
            Some('\'') if c == '\'' => open = None,
            Some('\'') => {}
            _ if before == '\\' => {}
            _ if c == '(' && (before == '$' || inner > 0) => inner += 1,
            _ if c == ')' && inner > 0 => inner -= 1,
            _ if inner > 0 => {}
            Some(q) if q == c => open = None,
            None if c == '"' || c == '\'' => open = Some(c),
            None if c.is_whitespace() || ";&|)".contains(c) => return i,
            _ => {}
        }
        before = if before == '\\' { ' ' } else { c };
    }
    text.len()
}

/// What is told of a command that is so simple that its reading is exact, see [`plain`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plain {
    /// The text that a program gets as its input (`<<'E'`).
    pub input: Option<Range<usize>>,
    /// Whether that text is only saved or shown, and no program runs that could be made of it.
    pub is_only_saved: bool,
    /// Whether the whole disk stands there as a word of its own.
    pub names_all: bool,
}

/// Programs and words of a shell that change what the rest means, or run a text as a command.
const CHANGES: &[&str] = &[
    ".", "source", "eval", "read", "declare", "typeset", "local", "readonly", "set", "setopt", "shopt", "alias", "unalias", "unset", "function", "trap",
    "exec", "if", "then", "else", "elif", "fi", "for", "do", "done", "while", "until", "case", "esac", "select", "time", "coproc", "let", "mapfile",
    "readarray", "getopts", "pushd", "popd", "dirs", "command", "builtin", "enable", "emulate", "return", "break", "continue", "foreach", "repeat",
    "[", "[[", "!", "{", "}", "test", "chroot", "sudo", "doas", "su", "export",
];
/// These run a text as a command, also if another program starts them.
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh", "mksh", "ash", "fish", "tcsh", "csh", "pwsh", "powershell", "cmd", "busybox", "env", "eval", "source"];
/// These don't run what they save or show.
const SAVES: &[&str] = &["cat", "tee", "git", "mkdir", "chmod", "echo", "printf", "ls", "cd", "touch", "head", "tail", "wc"];
/// Names of variables that a shell itself goes by.
const OWN: &[&str] = &["HOME", "PWD", "OLDPWD", "IFS", "CDPATH", "ENV", "SHELLOPTS", "BASHOPTS", "GLOBIGNORE", "USERPROFILE", "SHELL"];
/// What another command says is only known for these.
const SAYS: &[&str] = &[
    "$(pwd)", "$(pwd -P)", "$(realpath .)", TOP, "$(dirname \"$0\")", "$(dirname $0)", "$(dirname \"$PWD\")", "$(dirname $PWD)", "$(dirname \"$(pwd)\")",
    "$(dirname $(pwd))",
];
const TOP: &str = "$(git rev-parse --show-toplevel)";

/// Whether this command has a small, strict form in which a value or a name can't mean anything else than it seems to: simple commands behind
/// one another, with closed quotes, values that are set once and for sure, and one plain loop at a time. **Only in such a command may a closer look
/// take a question away.** All else is nothing here, also if it would be harmless. Then whoever asks has to ask for all that it could mean.
pub fn plain(command: &str) -> Option<Plain> {
    // PowerShell takes much of this in another way.
    if cfg!(windows) {
        return None;
    }
    let mut r = Reader { text: command, at: 0, waits: None, input: None, words: 0 };
    let mut done = Plain { is_only_saved: true, ..Plain::default() };
    let (mut set, mut looped, mut went, mut stray) = (HashSet::<String>::new(), None::<String>, 0, false);
    // Whether this command surely runs, whether it is part of a pipe, and whether `do` has to come.
    let (mut is_first, mut is_piped, mut waits) = (true, false, false);
    loop {
        let (mut words, has_target, end) = r.simple()?;
        let next_piped = end == End::Pipe;
        if words.is_empty() {
            // Only between lines and at the end.
            if has_target || !is_first || is_piped || !matches!(end, End::Line | End::Text) {
                return None;
            }
            if end == End::Text {
                break;
            }
            continue;
        }
        let in_pipe = is_piped || next_piped;
        if waits {
            (words[0].raw == "do").then_some(())?;
            words.remove(0);
            waits = false;
            if words.is_empty() && end == End::Line {
                continue;
            }
        }
        let first = words.first()?.clone();
        for (i, w) in words.iter().enumerate() {
            let is_value = i == usize::from(first.raw == "export") && w.assigns().is_some();
            for name in &w.uses {
                let is_known = ["HOME", "PWD"].contains(&name.as_str()) || set.contains(name);
                let is_path = name == "PATH" && is_value && w.assigns() == Some("PATH");
                // One of a loop stands for whole words of its first line, and for no part of a path.
                let is_looped = looped.as_deref() == Some(name) && i > 0 && [format!("${name}"), format!("\"${name}\""), format!("\"${{{name}}}\"")].contains(&w.raw);
                (is_known || is_path || is_looped).then_some(())?;
            }
            (went == 0 || !w.raw.contains(TOP)).then_some(())?;
            stray |= !is_value && w.has_name;
            done.names_all |= w.raw == "/";
        }
        let runs = first.raw.rsplit('/').next().unwrap_or_default();
        if first.raw == "for" {
            let name = words.get(1).filter(|n| variable(&n.raw) == n.raw && !n.raw.is_empty())?.raw.clone();
            let is_whole = words.get(2).is_some_and(|w| w.raw == "in") && words.len() > 3 && !has_target && !in_pipe && is_first && end == End::Line;
            (is_whole && looped.is_none() && !set.contains(&name) && !OWN.contains(&name.as_str())).then_some(())?;
            (looped, waits) = (Some(name), true);
        } else if first.raw == "done" {
            (words.len() == 1 && looped.take().is_some() && !is_piped && is_first).then_some(())?;
        } else if let Some(name) = first.assigns().or(words.get(1).filter(|_| first.raw == "export").and_then(Word::assigns)) {
            let is_alone = words.len() == 1 + usize::from(first.raw == "export") && !has_target && !in_pipe && is_first && looped.is_none();
            let is_own = OWN.contains(&name) || name.starts_with("BASH_") || name.starts_with("LD_") || name.starts_with("DYLD_");
            (is_alone && !is_own && set.insert(name.into())).then_some(())?;
        } else {
            // Else it could be any program.
            (first.raw.contains('/') || first.raw.chars().all(|c| goes_on(c) || c == '+')).then_some(())?;
            (!CHANGES.contains(&runs) && !words.iter().any(|w| SHELLS.contains(&w.raw.trim_matches(['"', '\'']).rsplit('/').next().unwrap_or_default()))).then_some(())?;
            if runs == "cd" {
                let to = words.get(1).is_none_or(|w| !w.raw.trim_start_matches(['"', '\'']).starts_with('-'));
                (words.len() < 3 && to && !has_target && !in_pipe && looped.is_none() && went < 8).then_some(())?;
                went += 1;
            }
            done.is_only_saved &= SAVES.contains(&runs) && !first.raw.contains('/');
        }
        (is_first, is_piped) = (matches!(end, End::Line | End::Text), next_piped);
        if end == End::Text {
            break;
        }
    }
    // A name with `=` in a text or for another program is taken for a value by whoever looks for these.
    let has_values = |t: &str| t.contains('$');
    let is_split = match &r.input {
        Some(i) => has_values(&command[..i.start]) || has_values(&command[i.end..]),
        None => has_values(command),
    };
    (looped.is_none() && !waits && is_first && !(stray && is_split)).then_some(())?;
    done.input = r.input;
    Some(done)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// Also `;`.
    Line,
    /// `&&` or `||`.
    Else,
    Pipe,
    Text,
}

#[derive(Clone, Debug, Default)]
struct Word {
    /// As it stands there.
    raw: String,
    /// The variables in it.
    uses: Vec<String>,
    /// Something in it looks like `NAME=`.
    has_name: bool,
}

impl Word {
    /// The variable that this sets, if it stands in front.
    fn assigns(&self) -> Option<&str> {
        let name = variable(&self.raw);
        (!name.is_empty() && self.raw[name.len()..].starts_with('=')).then_some(name)
    }
}

/// Reads a plain command, and gives nothing at whatever it doesn't know.
struct Reader<'a> {
    text: &'a str,
    at: usize,
    /// The word with which the input ends that comes behind this line, and whether that is quoted.
    waits: Option<(String, bool)>,
    input: Option<Range<usize>>,
    words: usize,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    /// Whether this comes next. If so, it is read.
    fn eats(&mut self, what: &str) -> bool {
        let is_next = self.rest().starts_with(what);
        self.at += if is_next { what.len() } else { 0 };
        is_next
    }

    fn blanks(&mut self) {
        self.at += self.rest().len() - self.rest().trim_start_matches([' ', '\t']).len();
    }

    /// The words of one command, whether it has a file for its input or output, and what comes behind it.
    fn simple(&mut self) -> Option<(Vec<Word>, bool, End)> {
        let (mut words, mut has_target) = (vec![], false);
        loop {
            self.blanks();
            let rest = self.rest();
            let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            if rest[digits..].starts_with(['<', '>']) || rest.starts_with("&>") {
                self.at += digits;
                has_target = true;
                if self.eats("<<") {
                    self.waits = Some(self.end_word().filter(|_| self.waits.is_none() && self.input.is_none())?);
                } else if self.eats(">&") {
                    (self.eats("1") || self.eats("2")).then_some(())?;
                    (self.rest().is_empty() || self.rest().starts_with([' ', '\t', '\n', ';', '|', '&'])).then_some(())?;
                } else {
                    let _ = self.eats("&>") || self.eats(">>") || self.eats(">") || self.eats("<");
                    self.blanks();
                    // In front of the command, it is rare and hard to read.
                    (!words.is_empty()).then_some(())?;
                    (self.word()?.uses.iter().all(|n| ["HOME", "PWD"].contains(&n.as_str()))).then_some(())?;
                }
                continue;
            }
            let end = match rest.chars().next() {
                None => End::Text,
                Some('#') => {
                    let line = rest.split('\n').next().unwrap_or_default();
                    (!line.contains(['"', '\'', '`', '$', '\\', '='])).then_some(())?;
                    self.at += line.len();
                    continue;
                }
                Some('\n') => {
                    self.at += 1;
                    if let Some((end, is_quoted)) = self.waits.take() {
                        self.take_input(&end, is_quoted)?;
                    }
                    End::Line
                }
                Some(';') => {
                    self.at += 1;
                    // Two of them belong to `case`, and none stands alone.
                    (!words.is_empty() && !self.rest().starts_with([';', '&'])).then_some(())?;
                    End::Line
                }
                Some('&') => {
                    self.eats("&&").then_some(())?;
                    End::Else
                }
                Some('|') => {
                    if self.eats("||") {
                        End::Else
                    } else {
                        self.at += 1;
                        (!self.rest().starts_with('&')).then_some(())?;
                        End::Pipe
                    }
                }
                Some(_) => {
                    self.words += 1;
                    (self.words < 2_000 && self.at < 1 << 14 || self.input.as_ref().is_some_and(|i| self.at - i.len() < 1 << 14)).then_some(())?;
                    words.push(self.word()?);
                    continue;
                }
            };
            (end != End::Text || self.waits.is_none()).then_some(())?;
            // A line can go on behind these. With such an input, that is hard to read.
            if matches!(end, End::Else | End::Pipe) {
                (!words.is_empty()).then_some(())?;
                self.blanks();
                (self.waits.is_none() || !self.rest().starts_with('\n')).then_some(())?;
                self.at += self.rest().len() - self.rest().trim_start().len();
            }
            return Some((words, has_target, end));
        }
    }

    /// The word with which the input ends, and whether it is quoted.
    fn end_word(&mut self) -> Option<(String, bool)> {
        (!self.rest().starts_with(['<', '-'])).then_some(())?;
        self.blanks();
        let quote = ["'", "\""].into_iter().find(|q| self.eats(q));
        let end = variable(self.rest()).to_string();
        self.at += end.len();
        let is_closed = quote.is_none_or(|q| self.eats(q)) && (self.rest().is_empty() || self.rest().starts_with([' ', '\t', '\n']));
        (is_closed && !end.is_empty()).then_some((end, quote.is_some()))
    }

    fn take_input(&mut self, end: &str, is_quoted: bool) -> Option<()> {
        let from = self.at;
        for line in self.rest().split_inclusive('\n') {
            if line.strip_suffix('\n').unwrap_or(line) == end {
                let input = from..self.at;
                // Else a shell puts values into it.
                (is_quoted || !self.text[input.clone()].contains(['$', '`', '\\'])).then_some(())?;
                self.input = Some(input);
                // The end of the line stays, but nothing needs it.
                self.at += line.len();
                return Some(());
            }
            self.at += line.len();
        }
        None
    }

    fn word(&mut self) -> Option<Word> {
        let start = self.at;
        let mut w = Word::default();
        let is_name = |c: Option<char>| c.is_some_and(goes_on);
        while let Some(c) = self.rest().chars().next() {
            let before = self.text[start..self.at].chars().next_back();
            match c {
                ' ' | '\t' | '\n' | ';' | '|' | '&' => break,
                // `..>a` and `a<b` are read in more than one way.
                '<' | '>' | '(' | ')' | '`' | '}' => return None,
                '\\' => {
                    let next = self.rest()[1..].chars().next();
                    (before.is_some() && matches!(next, Some(' ' | '(' | ')'))).then_some(())?;
                    self.at += 2;
                }
                // Behind a letter, it could be an apostrophe.
                '\'' | '"' if is_name(before) => return None,
                '\'' => {
                    let inner = &self.rest()[1..];
                    let inner = &inner[..inner.find('\'')?];
                    let is_value = |(i, _): (usize, &str)| inner[i + 1..].starts_with(|c: char| c.is_ascii_alphabetic() || "_{(".contains(c));
                    let is_path = |(i, _): (usize, &str)| inner[i + 1..].starts_with(|c: char| c.is_alphanumeric() || "\\.~".contains(c)) && inner.contains('\\');
                    (!inner.contains('`') && !inner.match_indices('$').any(is_value) && !inner.match_indices('\\').any(is_path)).then_some(())?;
                    self.at += inner.len() + 2;
                }
                '"' => {
                    self.at += 1;
                    loop {
                        match self.rest().chars().next()? {
                            '"' => break,
                            '\\' | '`' => return None,
                            // At the end of a pattern to search for.
                            '$' if self.rest()[1..].starts_with(['"', ' ']) => self.at += 1,
                            '$' => self.value(&mut w)?,
                            c => self.at += c.len_utf8(),
                        }
                    }
                    self.at += 1;
                }
                '$' => self.value(&mut w)?,
                '{' => {
                    let inner = self.rest()[1..].split_once('}')?.0;
                    let is_list = inner.contains(',') && !inner.contains("..") && !inner.contains(|c: char| c.is_whitespace() || "{\"'`$\\;|&<>()~".contains(c));
                    is_list.then_some(())?;
                    self.at += inner.len() + 2;
                }
                '~' if before.is_none_or(|b| "=:".contains(b)) => {
                    // Else it is the home of somebody, or where the shell was before.
                    self.at += 1;
                    let rest = self.rest();
                    (rest.is_empty() || rest.starts_with(['/', ' ', '\t', '\n', ';', '|', '&', ':'])).then_some(())?;
                }
                c if c.is_control() => return None,
                c => self.at += c.len_utf8(),
            }
        }
        w.raw = self.text[start..self.at].into();
        let bare = w.raw.replace(['"', '\''], "");
        (!w.raw.is_empty() && !w.raw.starts_with('=') && !["[", "[[", "]", "]]", "!", "{", "}"].contains(&bare.as_str())).then_some(())?;
        // An option with a path right behind it, unless a `=` stands between them.
        let option = bare.split('=').next().unwrap_or_default();
        (!bare.starts_with('-') || !option.contains(['/', '~', ':', '@', '$']) && !option.contains("..")).then_some(())?;
        // A list of paths in PowerShell.
        (!bare.contains("..,") && !bare.contains(",..")).then_some(())?;
        w.has_name = w.raw.char_indices().any(|(i, _)| {
            let is_start = w.raw[..i].chars().next_back().is_none_or(|c| c.is_whitespace() || "\"'`;|&(){}".contains(c));
            let name = if is_start { variable(&w.raw[i..]) } else { "" };
            !name.is_empty() && (w.raw[i + name.len()..].starts_with('=') || w.raw[i + name.len()..].starts_with("+="))
        });
        Some(w)
    }

    /// A variable by its plain name, or one of the few commands whose answer is known.
    fn value(&mut self, w: &mut Word) -> Option<()> {
        if SAYS.iter().any(|s| self.eats(s)) {
            return Some(());
        }
        self.at += 1;
        let is_braced = self.eats("{");
        let name = variable(self.rest());
        self.at += name.len();
        (!name.is_empty() && (!is_braced || self.eats("}"))).then_some(())?;
        w.uses.push(name.into());
        // As PowerShell sets one.
        (!self.rest().starts_with('=')).then_some(())
    }
}

/// The command without what it only says by `echo` or `printf`, since nothing is read there, so `echo $HOME` is no reason to ask. That holds
/// only where the words go nowhere else. So a command stays as it is if it has a pipe, a file, a group, a pattern or another command in it.
pub fn without_words(command: &str) -> String {
    let plain = command.replace("${", "").replace("||", "");
    // `${a:=/b}` sets one.
    let sets = command.split("${").skip(1).any(|p| !p[variable(p).len()..].starts_with('}'));
    let is_more = sets || plain.contains(['|', '(', '`', '{', '<', '>', '*', '?', '[', '\\']) || ["alias", "function", "$_", "!", "-v", "_}"].iter().any(|w| plain.contains(w));
    if is_more || !["echo", "printf"].iter().any(|w| command.contains(w)) {
        return command.into();
    }
    let quoted = quoted(command);
    let mut parts = vec![];
    let mut from = 0;
    for (i, c) in command.char_indices() {
        if matches!(c, ';' | '&' | '|' | '\n') && !quoted.iter().any(|q| q.contains(&i)) {
            parts.push(&command[from..i]);
            parts.push(&command[i..i + 1]);
            from = i + 1;
        }
    }
    parts.push(&command[from..]);
    parts.into_iter().filter(|p| !matches!(p.split_whitespace().next(), Some("echo" | "printf"))).collect()
}

/// Whether nothing comes after a `cd` that ends here.
fn goes_home(rest: &str) -> bool {
    let mut next = rest.trim_start_matches([' ', '\t']);
    while let Some(more) = ["--", "-P", "-L"].iter().find_map(|o| next.strip_prefix(o)).filter(|m| !m.starts_with(goes_on)) {
        next = more.trim_start_matches([' ', '\t']);
    }
    let next = next.strip_prefix(['1', '2']).filter(|n| n.starts_with('>')).unwrap_or(next);
    next.is_empty() || next.starts_with([';', '&', '|', ')', '`', '>', '\n', '\r'])
}

/// Whether a command comes behind the last word of this.
fn follows(out: &str) -> bool {
    let last = out.trim_end().rsplit(char::is_whitespace).next().unwrap_or_default();
    ["then", "do", "else", "command", "builtin", "!"].contains(&last)
}

/// What stands between `$'` and `'`. It can be a name that is no text.
fn unescaped(text: &str) -> String {
    let (mut out, mut at) = (vec![], 0);
    let bytes = text.as_bytes();
    while at < bytes.len() {
        let digits = |from: usize, most: usize, of: u32| {
            let all = &text[from.min(text.len())..];
            let len = all.bytes().take(most).take_while(|b| char::from(*b).is_digit(of)).count();
            u32::from_str_radix(&all[..len], of).ok().map(|n| (n, len))
        };
        let code = match (bytes[at], bytes.get(at + 1)) {
            (b'\\', Some(b'x')) => digits(at + 2, 2, 16).map(|(n, l)| (n, l + 2, false)),
            (b'\\', Some(b'u')) => digits(at + 2, 4, 16).map(|(n, l)| (n, l + 2, true)),
            (b'\\', Some(b'U')) => digits(at + 2, 8, 16).map(|(n, l)| (n, l + 2, true)),
            (b'\\', Some(b'0'..=b'7')) => digits(at + 1, 3, 8).map(|(n, l)| (n, l + 1, false)),
            (b'\\', Some(c)) if c.is_ascii() => Some((u32::from(*c), 2, false)),
            _ => None,
        };
        match code {
            Some((n, len, true)) => {
                out.extend(char::from_u32(n).unwrap_or('\u{fffd}').to_string().bytes());
                at += len;
            }
            Some((n, len, false)) => {
                out.push(n as u8);
                at += len;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether this begins with one of the devices that are in many commands, and from which nothing private comes.
pub fn is_device(text: &str) -> bool {
    ["/dev/null", "/dev/stdin", "/dev/stdout", "/dev/stderr", "/dev/tty", "/dev/fd", "/dev/zero", "/dev/urandom", "/dev/random"]
        .iter()
        .any(|d| text.strip_prefix(d).is_some_and(|r| !r.starts_with(goes_on)))
}

/// The parts of a command that are quoted, and those that a program gets as its input (`<<E`).
fn quoted(text: &str) -> Vec<Range<usize>> {
    let (mut all, mut open, mut before, mut at) = (vec![], None::<(char, usize)>, ' ', 0);
    while let Some(c) = text[at..].chars().next() {
        match open {
            Some((q, from)) if q == c && before != '\\' => {
                all.push(from..at);
                open = None;
            }
            None if c == '"' || c == '\'' && !goes_on(before) => open = Some((c, at + 1)),
            None if text[at..].starts_with("<<") && before != '<' => {
                if let Some(input) = input(text, at + 2) {
                    all.push(input.clone());
                    // The rest of its first line belongs to the command.
                    if !text[at..input.start].contains(['"', '\'']) || input.is_empty() {
                        (at, before) = (input.end, '\n');
                        continue;
                    }
                }
            }
            _ => {}
        }
        before = c;
        at += c.len_utf8();
    }
    all.extend(open.map(|(_, from)| from..text.len()));
    all
}

/// Where a path goes on behind a quote, a bracket or what another command says, as in `"$HOME"/a`, `{a,b}/c` and `$(x)/a`. No path begins
/// at such a slash. If that isn't sure, it isn't among these, since a program can have a path right behind a word (`dofile'/a'`).
struct Joins {
    /// Where the slashes are.
    slashes: HashSet<usize>,
    /// Those among them behind a bracket, so what stands before is no plain name.
    cuts: HashSet<usize>,
    /// Where a pattern goes on behind a quote, as in `"a"*`.
    signs: HashSet<usize>,
    /// The quotes that open right behind a slash, as in `~/"a b"`.
    opens: HashSet<usize>,
}

impl Joins {
    fn new(text: &str) -> Joins {
        let (mut closing, mut opening) = (HashSet::new(), HashSet::new());
        let mut parts: Vec<_> = vec![(0..text.len(), 0)];
        while let Some((part, deep)) = parts.pop() {
            let start = part.start;
            for q in quoted(&text[part]) {
                let q = q.start + start..q.end + start;
                // One line of a script is no reason to take the next for quoted.
                if !q.is_empty() && !text[q.clone()].contains('\n') && text[q.end..].starts_with(['"', '\'']) {
                    closing.insert(q.end);
                    opening.insert(q.start - 1);
                }
                let escaped: Vec<_> = text[q.clone()].match_indices("\\\"").map(|(i, _)| i + q.start + 1).collect();
                for pair in escaped.as_chunks::<2>().0.iter().filter(|p| !text[p[0]..p[1]].contains('\n')) {
                    opening.insert(pair[0]);
                    closing.insert(pair[1]);
                }
                if deep < 3 {
                    parts.push((q, deep + 1));
                }
            }
        }
        let mut all = Joins { slashes: HashSet::new(), signs: HashSet::new(), cuts: HashSet::new(), opens: HashSet::new() };
        let (mut groups, mut ticks, mut goes_on, mut is_cut, mut before) = (vec![], 0, false, false, ' ');
        // The word so far: where it begins, and whether it has a slash and an open brace.
        let (mut word, mut has_slash, mut has_brace) = (0, false, false);
        for (i, c) in text.char_indices() {
            if c == '/' && goes_on && !(cfg!(windows) && "\"'".contains(before)) {
                all.slashes.insert(i);
                if is_cut {
                    all.cuts.insert(i);
                }
            }
            if "*?[{".contains(c) && goes_on && !is_cut && !cfg!(windows) && "\"'".contains(before) {
                all.signs.insert(i);
            }
            if before == '/' && opening.contains(&i) {
                all.opens.insert(i);
            }
            (goes_on, is_cut) = match c {
                '"' | '\'' if closing.contains(&i) => (true, is_cut),
                '"' | '\'' if opening.contains(&i) => {
                    // A program can have a path right behind a word (`dofile'/a'`), but hardly a pattern for all.
                    let is_pattern = text[i + 1..].trim_start_matches('/').starts_with(['*', '?', '[']);
                    (goes_on || has_slash || is_pattern && i - word > 2, is_cut)
                }
                // Without one that opens, it can belong to `case`.
                ')' => (groups.pop().is_some(), true),
                '`' => (ticks % 2 == 1, true),
                '}' => (has_brace, true),
                _ => (false, false),
            };
            match c {
                '(' => groups.push(()),
                '`' => ticks += 1,
                '/' => has_slash = true,
                '{' => has_brace = true,
                '}' => has_brace = false,
                _ => {}
            }
            if c.is_whitespace() || ";|&()<>=,`\"'".contains(c) {
                word = i + 1;
                has_slash &= "\"'".contains(c);
                has_brace &= !c.is_whitespace();
            }
            before = c;
        }
        all
    }
}

/// The command with each path in one word that only a quote or a bracket cuts, for whoever splits it at those. What another command says
/// in front of a path becomes `_`.
pub fn joined(command: &str) -> String {
    let command = without_remarks(command);
    let Joins { slashes, cuts, opens, .. } = Joins::new(&command);
    let mut out = String::new();
    for (i, c) in command.char_indices() {
        if c == '/' && slashes.contains(&i) {
            let is_cut = cuts.contains(&i);
            let plain = out.trim_end_matches(|c| "\"'\\".contains(c) || is_cut && ")`}".contains(c));
            // `${a}/b` is `$a/b`.
            let name = plain.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_').len();
            let is_variable = out[plain.len()..].starts_with('}') && plain[..name].ends_with("${");
            let len = plain.len();
            out.truncate(len);
            if is_variable {
                out.remove(name - 1);
            } else if is_cut {
                out.push_str(" _");
            }
        } else if opens.contains(&i) && command[i + 1..].starts_with(|c: char| !c.is_whitespace() && !"\"'".contains(c)) {
            continue;
        } else if c == '{' && out.ends_with('/') {
            // Some of what is in the folder, and not all.
            out.push('*');
        }
        out.push(c);
    }
    out
}

/// The text without the signs that begin a remark (`/* so */`) in what a program gets, since these look like a pattern for the whole disk.
/// Only at the start of a line or behind the end of something, so that `ls /* */` still counts. The same goes for `a + '/*'` in a program.
fn without_remarks(text: &str) -> String {
    if !text.contains("/*") {
        return text.into();
    }
    let mut quoted = quoted(text);
    quoted.sort_by_key(|q| (q.start, std::cmp::Reverse(q.end)));
    // Only the outer ones, since a script can have quotes of its own.
    let mut last = 0;
    quoted.retain(|q| q.end > last && { last = q.end; true });
    remarks_out(text, &quoted)
}

/// The same for what a program gets as its input.
pub fn without_remarks_in(input: &str) -> String {
    remarks_out(input, std::slice::from_ref(&(0..input.len())))
}

fn remarks_out(text: &str, quoted: &[Range<usize>]) -> String {
    let end = text.rfind("*/").unwrap_or(0);
    // Where nobody runs it, no place is one for a command.
    let is_text = !starts_shell(text);
    let mut out = text.to_string();
    for (i, _) in text.match_indices("/*") {
        let after = text[i + 2..].trim_start_matches('*');
        let at = quoted.partition_point(|q| q.end <= i);
        let Some(line) = quoted.get(at).filter(|q| q.start <= i).map(|q| &text[q.start..i]) else { continue };
        let plain = line.trim_end_matches([' ', '\t']);
        let is_first = is_text || plain.is_empty() || plain.ends_with(['\n', ';', '{', '}', ',', '(']);
        let is_sum = line.strip_suffix(['"', '\'']).is_some_and(|b| b.trim_end().ends_with('+'));
        if is_sum || is_first && after.starts_with(char::is_whitespace) && end > i + 1 {
            out.replace_range(i..i + 1, " ");
            // Its end looks like a pattern for all that lies here.
            if let Some(end) = text[i + 2..].find("*/").filter(|_| !is_sum) {
                out.replace_range(i + 2 + end..i + 4 + end, "  ");
            }
        }
    }
    out
}

/// Whether a text in quotes can be a command there, since a shell or a program that starts one gets it.
fn starts_shell(command: &str) -> bool {
    let more = ["ssh", "xargs", "parallel", "watch", "su", "system", "popen", "Popen", "subprocess", "exec", "execSync", "spawn"];
    let words = command.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
    words.into_iter().any(|w| SHELLS.contains(&w) || more.contains(&w))
}

/// The text without stars that stand alone in quotes, as in `"2 * 3"`, `'*'` and `"*/*"`. No shell takes these for a pattern, and else they
/// would count for each link that lies here.
fn without_stars(text: &str) -> String {
    if !text.contains('*') || starts_shell(text) {
        return text.into();
    }
    let ends = |c: char| c.is_whitespace() || "\"'`,;:=()[]{}|&<>".contains(c);
    let mut out = text.to_string();
    for q in quoted(text) {
        let inner = &text[q.clone()];
        let mut from = 0;
        for (i, len) in inner.char_indices().filter(|(_, c)| ends(*c)).map(|(i, c)| (i, c.len_utf8())).chain([(inner.len(), 0)]) {
            let word = &inner[from..i];
            if word.starts_with('*') && word.chars().all(|c| "*/".contains(c)) {
                out.replace_range(q.start + from..q.start + i, &" ".repeat(word.len()));
            }
            from = i + len;
        }
    }
    out
}

/// The lines after the one in which a program is told the word with which its input ends, which stands here.
fn input(text: &str, at: usize) -> Option<Range<usize>> {
    let word = text[at..].trim_start_matches('-').trim_start_matches([' ', '"', '\'', '\\']);
    let word = &word[..word.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(word.len())];
    if !word.starts_with(|c: char| c.is_alphabetic() || c == '_') {
        return None;
    }
    let from = at + text[at..].find('\n')? + 1;
    let mut end = from;
    for line in text[from..].split_inclusive('\n') {
        if line.trim() == word {
            break;
        }
        end += line.len();
    }
    Some(from..end)
}

/// Whether a slash that stands alone means the whole disk somewhere in this command, as in `ls /`. It can also divide two numbers, begin a
/// remark in a program, or be the sign at which a program splits a text. Only what is surely one of these is none.
pub fn names_all(command: &str) -> bool {
    let quoted = quoted(command);
    let parts = |c: char| c.is_whitespace() || "\"'`;|&<>(){},=\\".contains(c);
    let mut at = 0;
    while let Some(from) = command[at..].find('/').map(|i| at + i) {
        let to = from + command[from..].len() - command[from..].trim_start_matches('/').len();
        at = to;
        let (before, after) = (&command[..from], &command[to..]);
        if before.ends_with(|c| !parts(c)) || after.starts_with(|c| !parts(c)) {
            continue;
        }
        let is_quoted = quoted.iter().any(|q| q.contains(&from));
        if !(if to - from == 1 { is_sign(before, after) } else { is_quoted && is_remark(after) }) {
            return true;
        }
    }
    false
}

/// Whether two slashes before this begin a remark, or stand for "or else" in a filter.
fn is_remark(after: &str) -> bool {
    let line = after.split('\n').next().unwrap_or_default().trim_start();
    line.starts_with(|c: char| c.is_alphanumeric())
}

/// Whether one slash between these is no path.
fn is_sign(before: &str, after: &str) -> bool {
    let is_number = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit() || c == '.');
    let last = |t: &str| t.trim_end().rsplit(char::is_whitespace).next().unwrap_or_default().trim_start_matches(['"', '\'', '(', '{', '[']).to_string();
    // Two numbers, or the value of something and a number. `2>` is another matter.
    let next = after.trim_start();
    let end = next.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(next.len());
    let a = last(before);
    let divides = is_number(&next[..end]) && !next[end..].starts_with(|c: char| c.is_alphanumeric() || matches!(c, '>' | '<' | '/' | '_' | '-'));
    if divides && before.ends_with(' ') && (is_number(&a) || a.starts_with('$') || a.ends_with(')')) {
        return true;
    }
    // From here on, only one that is quoted by itself.
    let inner = |t: &str| t.strip_suffix(['"', '\'']).map(|t| t.trim_end_matches('\\').to_string());
    let (Some(before), Some(after)) = (inner(before), after.trim_start_matches('\\').strip_prefix(['"', '\''])) else { return false };
    let calls = ["split(", "join(", "replace(", "replaceAll(", "strip(", "startswith(", "endswith(", "startsWith(", "endsWith(", "includes(", "indexOf("];
    if after.starts_with(".join(") || calls.iter().any(|c| before.ends_with(c)) {
        return true;
    }
    let of = before.rsplit(['|', ';', '&', '(', '\n']).next().unwrap_or_default();
    match of.split_whitespace().next() {
        Some("tr") => true,
        Some("cut") => last(&before) == "-d",
        Some("awk") => last(&before) == "-F",
        _ => false,
    }
}

fn root(of: &Path) -> PathBuf {
    of.ancestors().last().unwrap_or(of).into()
}

/// Some systems don't tell large and small letters apart.
fn fold(name: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) { name.to_lowercase() } else { name.into() }
}

fn goes_on(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// Whether a name can end before this text. After a dot, the end of a sentence is one too.
fn ends(rest: &str) -> bool {
    let after = rest.trim_start_matches('.');
    !rest.starts_with(goes_on) || rest.starts_with('.') && !after.starts_with(|c: char| goes_on(c) || c == '/')
}

/// The names in a folder, and the bytes of the longest.
struct List {
    names: BTreeMap<String, OsString>,
    /// With what they begin.
    firsts: HashSet<String>,
    longest: usize,
    /// Whether a name has a space or a sign at which a word of a command ends.
    is_odd: bool,
}

struct Disk {
    /// What is in a folder, by the names as [`fold`] gives them. Nothing if that can't be seen.
    lists: HashMap<PathBuf, Option<List>>,
    left: usize,
    found: BTreeSet<PathBuf>,
    /// The folders among them that the text named last.
    dirs: Vec<PathBuf>,
    /// Where `..` led without the name behind it being there, and whether what the text named last is there from any folder.
    above: Vec<PathBuf>,
    is_named: bool,
    /// Whether the text surely goes to where the name counts from. Else `..` there could lead anywhere further up.
    sure: bool,
    /// What each pattern stood for.
    fits: HashMap<(PathBuf, String), Option<Vec<PathBuf>>>,
    /// From where a name can count, and whether the text surely goes there, first the project.
    from: Vec<(PathBuf, bool)>,
    home: Option<PathBuf>,
}

impl Disk {
    /// In each way in which a shell could take its quotes and slashes.
    fn reads_all(&mut self, text: &str) {
        self.reads(text);
        // A shell takes quotes out, also in the middle of a name. A backslash can stand before a space, or between two folders, and in
        // PowerShell a backquote stands before a space.
        let quotes: &[char] = &['"', '\''];
        let plain = text.replace("\\\n", "").replace('\\', "");
        if text.contains(quotes) {
            self.reads(&plain.replace(quotes, ""));
        }
        if text.contains('\\') {
            self.reads(&plain);
            self.reads(&text.replace('\\', "/"));
        }
        if text.contains("` ") || text.contains("`(") {
            self.reads(&text.replace(['`', '"', '\''], "").replace('\\', "/"));
        }
    }

    fn reads(&mut self, text: &str) {
        // Each reading is one of the whole command, so `cd ..` in two of them goes up only once.
        self.from.truncate(1);
        // Only outside of quotes, a star alone stands for all that is there.
        let quoted = quoted(text);
        let mut quoted = quoted.iter().peekable();
        let joins = Joins::new(text);
        // The word that is read just now, whether it had a slash, and whether the text goes to what comes next.
        let (mut before, mut word, mut has_slash, mut goes) = (' ', 0, false, false);
        for (i, c) in text.char_indices() {
            while quoted.next_if(|q| q.end <= i).is_some() {}
            if before.is_whitespace() && !c.is_whitespace() {
                (word, has_slash) = (i, false);
            }
            let starts = before.is_whitespace() || "\"'`;|&<>(){}[,=@".contains(before);
            // An option can have a path right behind it, such as `-I/a` or `-Csrc`.
            let is_option = text[word..].starts_with('-');
            let is_letter = i == word + 2 && !text[word..].starts_with("--");
            let is_behind = is_option && i > word && (c == '/' && !has_slash || is_letter || text[i..].starts_with("../") || text[i..].starts_with("~/"));
            // What is left out or searched for isn't read by its name.
            let is_none = before == '=' && !"/.~".contains(c) && ["--exclude", "--ignore", "--grep"].iter().any(|o| text[word..].starts_with(o));
            if !c.is_whitespace() && !"\"'`".contains(c) && (starts || is_behind) && !is_none && !joins.slashes.contains(&i) && !joins.signs.contains(&i) {
                let is_star = c == '*' && quoted.peek().is_some_and(|q| q.contains(&i)) && !text[i + 1..].starts_with(|c: char| !c.is_whitespace());
                if !is_star {
                    self.begins(&text[i..], before, goes || is_letter && text[word..].starts_with("-C"));
                }
            }
            has_slash |= c == '/';
            if c.is_whitespace() && !before.is_whitespace() {
                let whole = &text[word..i];
                let last = whole.rsplit(|c: char| "\"'`;|&(){}=".contains(c)).next().unwrap_or_default();
                // Options can stand in between.
                goes = GOES.iter().any(|g| last.eq_ignore_ascii_case(g)) || goes && whole.starts_with('-');
            }
            before = c;
        }
    }

    /// A name can begin here. With `goes`, the text goes to it, so others can count from there.
    fn begins(&mut self, text: &str, before: char, goes: bool) {
        if is_device(text) {
            return;
        }
        if let Some(rest) = text.strip_prefix("file://") {
            // An address ends at a space, and writes one as `%20`.
            let rest = rest.strip_prefix("localhost").unwrap_or(rest).split(|c: char| c.is_whitespace() || "\"'`".contains(c)).next().unwrap_or_default();
            let plain = crate::secrets::unescaped(rest);
            for rest in [Some(rest), plain.as_deref()].into_iter().flatten().filter(|r| r.starts_with('/')) {
                let is_drive = cfg!(windows) && rest.get(2..4) == Some(":/");
                let (from, rest) = if is_drive { (PathBuf::from(&rest[1..4]), &rest[4..]) } else { (root(&self.from[0].0), rest) };
                self.follow(&from, rest, 0);
            }
            return;
        }
        // Between other signs, this means a range or the rest of something.
        let is_alone = text.strip_prefix("..").is_some_and(|r| !r.starts_with('/'));
        if is_alone && (!(before.is_whitespace() || "\"'`=".contains(before)) || text[2..].starts_with(|c: char| !c.is_whitespace() && !"\"'`;|&)".contains(c))) {
            return;
        }
        // Such as `A { b, .. }`.
        if is_alone && text[2..].trim_start().starts_with(['}', ']']) {
            return;
        }
        let is_drive = cfg!(windows) && text.as_bytes()[0].is_ascii_alphabetic() && text.get(1..3) == Some(":/");
        let home = self.home.clone().filter(|_| text.starts_with("~/"));
        // As Git Bash writes a drive.
        let is_bash = cfg!(windows) && text.starts_with('/') && text.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic) && text.get(2..3) == Some("/");
        let (from, rest) = match home {
            Some(home) => (vec![home], &text[2..]),
            None if is_bash => (vec![PathBuf::from(format!("{}:/", &text[1..2]))], &text[3..]),
            None if text.starts_with('/') => (vec![root(&self.from[0].0)], &text[1..]),
            None if is_drive => (vec![PathBuf::from(&text[..3])], &text[3..]),
            None => {
                // All that is there is only looked at where the text surely goes.
                let is_star = text.starts_with('*') && !text[1..].starts_with(|c: char| !c.is_whitespace() && !"\"'`;|&<>()".contains(c));
                let (from, lists) = (&self.from, &mut self.lists);
                // Most words begin like nothing that is there, which is told at once.
                let first = fold(text.chars().next().map_or("", |c| &text[..c.len_utf8()]));
                let is_other = text.starts_with(['.', '*', '?', '[', '{', '/']);
                let mut can = |f: &PathBuf| {
                    if !lists.contains_key(f) {
                        lists.insert(f.clone(), list(f));
                    }
                    let list = lists.get(f).and_then(Option::as_ref);
                    is_other || list.is_none_or(|l| l.firsts.contains(&first))
                };
                (from.iter().filter(|(f, goes)| (*goes || !is_star) && can(f)).map(|(f, _)| f.clone()).collect(), text)
            }
        };
        self.dirs.clear();
        self.above.clear();
        self.is_named = false;
        let is_name = |r: &str| r.starts_with(|c: char| !c.is_whitespace() && !"\"'`;|&<>()".contains(c));
        // `~/"a b"` is read without its quotes too.
        if text.strip_prefix("~/").is_some_and(|r| !is_name(r) && !(r.starts_with(['"', '\'']) && is_name(&r[1..]))) {
            self.found(&from[0]);
        }
        let project = self.from[0].0.clone();
        for f in &from {
            self.sure = !self.from.iter().any(|(k, s)| k == f && !s);
            if f.starts_with(&project) || !self.from.iter().any(|(k, _)| k == f) {
                self.follow(f, rest, 0);
                continue;
            }
            // All of that folder counts already, but not where its links lead.
            let all = std::mem::take(&mut self.found);
            self.follow(f, rest, 0);
            self.found.retain(|n| n == f || !n.starts_with(f));
            self.found.extend(all);
        }
        // Where `..` leads to nothing that is there, the folder further up is meant. Not if the same name is there from another folder to
        // which the text goes, unless a shell puts the name together.
        let is_joined = text[..text.ceil_char_boundary(1 << 10)].split(char::is_whitespace).next().is_some_and(|w| w.contains(['$', '`']));
        for above in std::mem::take(&mut self.above) {
            if is_joined || !self.is_named {
                let before = self.dirs.len();
                self.found(&above);
                // Nobody goes to it by a name that isn't there.
                self.dirs.truncate(if is_joined { self.dirs.len() } else { before });
            }
        }
        // Whatever stands before it, the text may go there. No list of commands would ever be whole.
        for new in std::mem::take(&mut self.dirs) {
            self.goes_to(new, goes);
        }
    }

    /// Names count from this folder too. Where the text surely goes comes before others.
    fn goes_to(&mut self, folder: PathBuf, surely: bool) {
        if let Some(there) = self.from.iter_mut().find(|(f, _)| *f == folder) {
            there.1 |= surely;
        } else if self.from.len() < FROM {
            self.from.push((folder, surely));
        } else if let Some(at) = self.from.iter().rposition(|(_, s)| !s).filter(|_| surely) {
            self.from[at] = (folder, true);
        }
    }

    /// Goes down by all names that are there and with which the text begins. False if nothing is found.
    fn follow(&mut self, folder: &Path, text: &str, deep: usize) -> bool {
        let text = text.trim_start_matches('/');
        // `'../'"a"/b` is one path.
        let plain = text.trim_start_matches(['"', '\'']);
        let text = if plain.starts_with(goes_on) { plain } else { text };
        // Links can lead in circles, with two ways on at each.
        self.left = self.left.saturating_sub(if text.starts_with("..") { 100 } else { 10 });
        if deep > DEEP || self.left == 0 && deep > 8 {
            return self.found(folder);
        }
        let above = folder.parent().unwrap_or(folder);
        // Behind a link, programs go up from where it leads to, and only a shell from its name.
        let real = text.starts_with("..").then_some(folder).and_then(|f| f.canonicalize().ok()).filter(|r| r != folder);
        let real = real.as_deref().and_then(Path::parent).filter(|r| *r != above);
        if let Some(rest) = text.strip_prefix("./") {
            return self.follow(folder, rest, deep + 1);
        }
        if let Some(rest) = text.strip_prefix("../") {
            // Else the folder that it leads to is meant.
            for above in [Some(above), real].into_iter().flatten() {
                if !self.follow(above, rest, deep + 1) && self.sure {
                    self.above.push(above.into());
                }
            }
            return true;
        }
        if text.strip_prefix("..").is_some_and(|r| !r.starts_with(goes_on)) {
            if !self.sure {
                return false;
            }
            real.map(|r| self.found(r));
            return self.found(above);
        }
        // No longer than a name can be, with the sign behind it.
        let part = &text[..text.ceil_char_boundary(NAME + 1)];
        let part = part.split(['/', '\n']).next().unwrap_or_default();
        if self.each(folder, part, &text[part.len()..], deep) {
            return true;
        }
        let mut is_found = self.patterns(folder, part);
        for (name, len) in self.names(folder, part) {
            let (path, rest) = (folder.join(name), &text[len..]);
            if rest.starts_with(JOINS) && !rest[1..].is_empty() && !is_end(rest) {
                self.found(folder);
            }
            // A link to another computer counts by itself. To open it can send the user's sign-in there, before they were asked.
            if is_elsewhere(&path) {
                self.is_named |= self.found(&path);
                is_found = true;
                continue;
            }
            // `"/a"/b` and `"/a/"b` are one path. PowerShell takes the first for two.
            let plain = rest.trim_start_matches(['"', '\'', '/', '\\']);
            let is_deeper = rest[..rest.len() - plain.len()].contains('/');
            if cfg!(windows) && !rest.starts_with('/') && is_deeper {
                self.found(&path);
            }
            // Only the last one that is there is meant, and not all that lead to it.
            let goes_on = is_deeper && path.is_dir() && self.follow(&path, plain, deep + 1);
            let is_last = !goes_on && (is_program(&path) || self.found(&path));
            self.is_named |= is_last;
            is_found |= goes_on || is_last;
        }
        is_found
    }

    /// The names in a folder with which this part of a path begins, each with its length there.
    fn names(&mut self, folder: &Path, part: &str) -> Vec<(OsString, usize)> {
        let is_short = self.left == 0;
        let list = self.lists.entry(folder.into()).or_insert_with(|| list(folder));
        let Some(List { names, longest, .. }) = list else {
            // It is there but can't be looked into, so whatever is named in it counts by the folder.
            if !part.is_empty() {
                self.found.insert(folder.into());
            }
            return vec![];
        };
        let mut found = vec![];
        // No name there is longer, so most looks end soon. Small letters can take other room than large ones.
        let longest = NAME.min(if cfg!(any(windows, target_os = "macos")) { *longest * 3 } else { *longest });
        let whole = part.char_indices().map(|(i, _)| i).chain([part.len()]).take_while(|i| *i <= longest);
        for end in whole.filter(|i| *i > 0 && ends(&part[*i..])) {
            self.left = self.left.saturating_sub(1);
            if let Some(name) = names.get(&fold(&part[..end])) {
                found.push((name.clone(), end));
            }
            if is_short && part[end..].starts_with(char::is_whitespace) {
                break;
            }
        }
        found
    }

    /// A pattern can stand for a link that leads elsewhere.
    fn patterns(&mut self, folder: &Path, part: &str) -> bool {
        if !part.contains(['*', '?', '[', '{']) {
            return false;
        }
        // Up to the first space, or as far as this part goes, since a space can have a sign before it.
        let first = part.split(ends_word).next().unwrap_or_default();
        let list = self.lists.entry(folder.into()).or_insert_with(|| list(folder));
        let is_odd = list.as_ref().is_none_or(|l| l.is_odd);
        let is_whole = is_odd && first.len() < part.len() && !first.is_empty() && self.left > 0 && self.pattern(folder, part, false);
        first.contains(['*', '?', '[', '{']) && self.pattern(folder, first, true) || is_whole
    }

    /// If a pattern has a part of a name in it and stands for a few things, only those are meant, and not all that lies beside them.
    fn each(&mut self, folder: &Path, part: &str, rest: &str, deep: usize) -> bool {
        // Up to the first space. A name with one is looked for too.
        let cut = part.find(|c: char| c.is_whitespace() || ";|&<>)".contains(c)).unwrap_or(part.len());
        let (whole, part) = (part, &part[..cut]);
        let rest = if cut < whole.len() { &whole[cut..] } else { rest };
        // `{1..3}` is no pattern, and what a shell puts together isn't known.
        if self.left == 0 || part.contains(['"', '\'', '`', '(', '$', '\\']) || part.contains("..") || !part.contains(['*', '?', '[', '{']) || !part.contains(char::is_alphanumeric) {
            return false;
        }
        let all = self.fitting(folder, part).unwrap_or_default();
        if all.is_empty() || all.len() > 8 {
            return false;
        }
        if cut < whole.len() && self.lists.get(folder).and_then(Option::as_ref).is_none_or(|l| l.is_odd) {
            self.pattern(folder, whole, false);
        }
        for path in all {
            if self.is_away(&path) || is_program(&path) {
                continue;
            }
            let goes_on = rest.starts_with('/') && !is_elsewhere(&path) && path.is_dir() && self.follow(&path, rest, deep + 1);
            if !goes_on {
                self.is_named |= self.found(&path);
            }
        }
        true
    }

    /// What is there for a pattern. Nothing if it is none.
    fn fitting(&mut self, folder: &Path, part: &str) -> Option<Vec<PathBuf>> {
        self.left = self.left.saturating_sub(10);
        // If there are too many, each stands for all.
        let part = if self.left == 0 { "*" } else { part };
        let key = (folder.to_path_buf(), part.to_string());
        if let Some(known) = self.fits.get(&key) {
            return known.clone();
        }
        let all = self.look_for(folder, part);
        self.fits.insert(key, all.clone());
        all
    }

    fn look_for(&mut self, folder: &Path, part: &str) -> Option<Vec<PathBuf>> {
        let glob = GlobBuilder::new(&fold(part)).empty_alternates(true).build().ok()?.compile_matcher();
        let list = self.lists.entry(folder.into()).or_insert_with(|| list(folder));
        let Some(List { names, .. }) = list else { return Some(vec![]) };
        // Only names that begin as it does have to be compared.
        let part = fold(part);
        let start = part.split(['*', '?', '[', '{', '\\']).next().unwrap_or_default();
        let near = names.range(start.to_string()..).take_while(|(n, _)| n.starts_with(start));
        // As in a shell, one with a dot in front has to be named with it, which braces can do.
        let is_dotted = part.starts_with(['.', '{']);
        let mut looks = 100;
        let fits = near.inspect(|_| looks += 1).filter(|(n, _)| (is_dotted || !n.starts_with('.')) && glob.is_match(n)).map(|(_, n)| folder.join(n)).collect();
        self.left = self.left.saturating_sub(looks);
        Some(fits)
    }

    fn pattern(&mut self, folder: &Path, part: &str, is_sure: bool) -> bool {
        // Its links were found before then, and the folder is named again.
        let is_known = self.fits.contains_key(&(folder.to_path_buf(), part.to_string()));
        let Some(all) = self.fitting(folder, part) else { return is_sure && self.found(folder) };
        for path in all.iter().filter(|p| !is_known && p.is_symlink()) {
            if !self.is_away(path) && !is_program(path) {
                self.found(path);
            }
        }
        !all.is_empty() && self.found(folder)
    }

    /// Whether this is a link that leads to another computer. It counts by where it leads, and isn't opened, since that alone can send the
    /// user's sign-in there before they were asked.
    fn is_away(&mut self, path: &Path) -> bool {
        let there = away(path, 40);
        let is_away = there.is_some();
        self.found.extend(there);
        is_away
    }

    fn found(&mut self, path: &Path) -> bool {
        if is_elsewhere(path) {
            self.found.insert(path.into());
            return true;
        }
        let Ok(real) = path.canonicalize() else { return false };
        let folder = if real.is_dir() {
            self.dirs.push(real.clone());
            real
        } else {
            real.parent().unwrap_or(&real).into()
        };
        self.found.insert(folder);
        true
    }
}

/// Where a path leads if a link on the way goes to another computer. Nothing is opened for that. A link in a circle counts by itself.
fn away(path: &Path, hops: u32) -> Option<PathBuf> {
    let all: Vec<_> = path.components().collect();
    let mut at = PathBuf::new();
    for (i, c) in all.iter().enumerate() {
        if matches!(c, Component::ParentDir) {
            at.pop();
            continue;
        }
        at.push(c);
        if !matches!(c, Component::Normal(_)) || !at.is_symlink() {
            continue;
        }
        let Ok(to) = std::fs::read_link(&at) else { continue };
        let rest: PathBuf = all[i + 1..].iter().collect();
        let text = to.to_string_lossy();
        let is_share = text.get(..8).is_some_and(|s| s.eq_ignore_ascii_case(r"\\?\UNC\"));
        if is_share || cfg!(windows) && (text.starts_with(r"\\") && !text.starts_with(r"\\?\") || text.starts_with("//")) {
            return Some(to.join(rest));
        }
        if hops == 0 {
            return Some(path.into());
        }
        // From here on, the way goes there.
        return away(&at.parent().unwrap_or(&at).join(to).join(rest), hops - 1);
    }
    None
}

fn ends_word(c: char) -> bool {
    c.is_whitespace() || "\"'`;|&<>()".contains(c)
}

/// Whether the sign here only ends something, such as code in a text.
fn is_end(rest: &str) -> bool {
    rest.starts_with('`') && !rest[1..].starts_with(goes_on)
}

/// Whether this is a link to a program, such as that of Python in the folder of a project. Only one that the system could run by itself
/// counts, and that lies in a folder for programs. A script or any other text behind a link is none, so nothing readable hides that way.
fn is_program(path: &Path) -> bool {
    use std::io::Read;
    // To open one that leads to another computer can send the user's sign-in there.
    if !path.is_symlink() || is_elsewhere(path) {
        return false;
    }
    let Ok(real) = path.canonicalize() else { return false };
    if !real.is_file() || real.parent().and_then(Path::file_name).is_none_or(|n| n != "bin") {
        return false;
    }
    let mut first = [0; 4];
    let is_read = std::fs::File::open(&real).and_then(|mut f| f.read_exact(&mut first)).is_ok();
    // As programs begin on Linux, Windows and macOS.
    let macos = [[0xcf, 0xfa, 0xed, 0xfe], [0xca, 0xfe, 0xba, 0xbe], [0xfe, 0xed, 0xfa, 0xcf]];
    is_read && (first == *b"\x7fELF" || first.starts_with(b"MZ") || macos.contains(&first))
}

fn list(folder: &Path) -> Option<List> {
    let all = std::fs::read_dir(folder).ok()?.take(ENTRIES + 1).flatten();
    let names: BTreeMap<_, _> = all.map(|e| e.file_name()).map(|n| (fold(&n.to_string_lossy()), n)).collect();
    let longest = names.iter().map(|(a, b)| a.len().max(b.len())).max().unwrap_or(0);
    (names.len() <= ENTRIES).then(|| {
        let firsts = names.keys().filter_map(|n| Some(n[..n.chars().next()?.len_utf8()].to_string())).collect();
        let is_odd = names.keys().any(|n| n.contains(ends_word));
        List { names, firsts, longest, is_odd }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(all: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        for file in all {
            std::fs::create_dir_all(real.join(file).parent().unwrap()).unwrap();
            std::fs::write(real.join(file), "").unwrap();
        }
        (dir, real)
    }

    #[test]
    fn a_name_goes_on_as_far_as_something_is_there() {
        let (_dir, at) = place(&["shop/a", "shop (old)/a", "shop, 2/deep down/a", "shop's/a", "p/src/b"]);
        let p = at.join("p");
        let of = |text: &str| folders(text, &p).into_iter().filter(|f| !f.starts_with(&p)).collect::<Vec<_>>();
        for (name, more) in [("shop (old)", ""), ("shop, 2/deep down", ""), ("shop's", ""), ("shop", "")] {
            let path = format!("{}/{name}/a{more}", at.display());
            let escaped = path.replace(' ', "\\ ").replace('(', "\\(").replace(')', "\\)").replace('\'', "\\'");
            for text in [format!("cat \"{path}\""), format!("cat {escaped}"), format!("x -I{path} y"), format!("--at={path};ls"), format!("cat '../{name}/a'")] {
                assert!(of(&text).contains(&at.join(name)), "{text}: {:?}", of(&text));
            }
        }
        // One that isn't there counts by the folder that it would be in.
        assert_eq!(of(&format!("cat {}/gone/x", at.display())), vec![at.clone()]);
        assert_eq!(of("ls .."), vec![at.clone()]);
        for text in ["cat src/b", "ls ./src > /dev/null", "s/a/b/", "a/b and/or c", "", "/", "//", "./", "cat shop/a"] {
            assert!(of(text).is_empty(), "{text}: {:?}", of(text));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_counts_by_where_it_leads() {
        let (_dir, at) = place(&["private/a", "p/src/b"]);
        let p = at.join("p");
        std::os::unix::fs::symlink(at.join("private"), p.join("link")).unwrap();
        for text in ["cat link/a", "cat ./link/a", "cat src/../link/a", "cd link"] {
            assert!(folders(text, &p).contains(&at.join("private")), "{text}");
        }
    }

    /// About 7 s in a build for tests, 11 s beside other work. A look that grew with the square of the text would take many minutes.
    #[test]
    fn a_long_text_takes_no_long_time() {
        let (_dir, at) = place(&["p/src/b", "p/a"]);
        let start = std::time::Instant::now();
        let all = folders(&"some words, src/b and (more) a ".repeat(10_000), &at.join("p"));
        assert!(all.iter().all(|f| f.starts_with(at.join("p"))) && start.elapsed().as_secs() < 30, "{:?} {all:?}", start.elapsed());
        // Much lies there. What is really named is found all the same, and no more.
        let many = at.join("many");
        std::fs::create_dir(&many).unwrap();
        (0..20_000).for_each(|i| std::fs::write(many.join(format!("f{i}")), "").unwrap());
        let all = folders(&format!("cat <<E\n{}\nE\ncat ../p/a", "Some words, f7 and more. ".repeat(4_000)), &many);
        assert_eq!(all, BTreeSet::from([many.clone(), at.join("p")]));
        let named: String = (0..40).map(|i| format!("d{i}/ ")).collect();
        (0..40).for_each(|i| std::fs::create_dir(at.join(format!("p/d{i}"))).unwrap());
        folders(&format!("ls {named}\n{}", "Some words, f7 and more. ".repeat(4_000)), &at.join("p"));
        folders(&"../".repeat(100_000), &at.join("p"));
        folders(&"/".repeat(100_000), &at.join("p"));
        for part in ["\"/* a\" + '/*' ", "  /** Gives `a * b` */\n  a(b: C, d = '../e'): F { return this.x * 2; }\n", "x'/* ", "\"$(a \"${b}\"/c)\"/{d,e}/f*/ ", "\\\"../"] {
            folders(&part.repeat(1_500), &at.join("p"));
            joined(&part.repeat(1_500));
        }
        assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
    }

    /// Each pattern is looked up once, however often it stands there.
    #[test]
    fn a_long_text_with_patterns_takes_no_long_time_in_a_large_folder() {
        let (_dir, at) = place(&["p/a"]);
        let p = at.join("p");
        (0..20_000).for_each(|i| std::fs::write(p.join(format!("f{i}")), "").unwrap());
        let start = std::time::Instant::now();
        folders(&format!("cat > a.ts <<'E'\n{}E", "/** Gives a* and b?c. */\nx.*y [a]; `f1*` */z\n".repeat(200)), &p);
        folders(&(0..2_000).map(|i| format!("ls f{i}* ")).collect::<String>(), &p);
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    }

    #[test]
    fn a_name_that_a_shell_puts_together_counts_by_the_folder_that_it_is_in() {
        let (_dir, at) = place(&["shop-old/a", "shop (old)/a", "p/src/b", "shop/a"]);
        let (p, x) = (at.join("p"), at.display());
        let of = |text: &str| folders(text, &p);
        // What a pattern stands for is all there to see, so each of these counts, and what lies beside them doesn't.
        let (old, both) = (at.join("shop (old)"), [at.join("shop"), at.join("shop-old")]);
        for text in ["cat ../shop{,-old}/a", &format!("cat {x}/shop{{,-old}}/a")] {
            assert_eq!(of(text), BTreeSet::from(both.clone()), "{text}");
        }
        for text in ["cat ../sh*/a", "cat ../shop*/a"] {
            assert_eq!(of(text), both.iter().cloned().chain([old.clone()]).collect(), "{text}");
        }
        assert_eq!((of("cat ../shop?old/a"), of("cat ../[s]hop/a")), (BTreeSet::from([both[1].clone()]), BTreeSet::from([both[0].clone()])));
        std::fs::create_dir(at.join(".shop")).unwrap();
        assert_eq!(of("cat ../{.shop,shop}/a; x"), BTreeSet::from([at.join(".shop"), at.join("shop")]));
        assert_eq!(of("ls ../sh*d | head"), BTreeSet::from([at.join("shop-old")]));
        for text in ["cat ../shop$X/a", "cat ../sh*$X/a", "cat ../no*/a", "cat ../{shop,x{1..3}}/a", "cat ../{shop,'x y'}/a"] {
            assert!(of(text).contains(&at), "{text}: {:?}", of(text));
        }
        for text in ["cat ../shop\"-old\"/a", "cat ../sh'op-old'/a", &format!("cat {x}/shop\"-old\"/a"), "cat ../shop\\-old/a", "tar -xzf../shop-old/a"] {
            assert!(of(text).contains(&at.join("shop-old")), "{text}: {:?}", of(text));
        }
        for text in ["cat ../shop' (old)'/a", &format!("tar -xzf{x}/shop (old)/a"), "tar -xzf../shop (old)/a"] {
            assert!(of(text).contains(&at.join("shop (old)")), "{text}: {:?}", of(text));
        }
        // Read as it stands, it is the other one too, which costs nothing here.
        assert!(of(&format!("cat {x}/shop\\\n-old/a")).contains(&at.join("shop-old")));
        for text in [format!("curl file://{x}/shop-old/a"), format!("curl -T x 'file://localhost{x}/shop-old/a'")] {
            assert_eq!(of(&text), BTreeSet::from([at.join("shop-old")]), "{text}");
        }
        assert!(of(&format!("curl file://{x}/shop%20(old)/a")).contains(&at.join("shop (old)")));
        // An exact name counts, and one that only begins alike doesn't.
        assert_eq!(of("cat ../shop-old/a"), BTreeSet::from([at.join("shop-old")]));
        let two: BTreeSet<_> = ["shop", "shop-old"].map(|n| at.join(n)).into();
        assert_eq!(of("cat ../shop ../shop-old/a"), two);
        assert_eq!(of("Look at ../shop, and then at ../shop-old."), two);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_found_in_whatever_way_it_is_named() {
        let (_dir, at) = place(&["private/a", "p/src/b", "p/src/deep/c", "private/bin/secret"]);
        let (p, private) = (at.join("p"), at.join("private"));
        std::os::unix::fs::symlink(&private, p.join("src/link")).unwrap();
        for text in ["(cd src && cat link/a)", "x=$(cd src && cat link/a)", "`cd src; cat link/a`", "true;cd src;cat link/a", "cd -P src && cat link/a", "cd -- src; cat link/a",
                     "git -Csrc show link", "make -Csrc link", "env --chdir=src cat link/a", "tar --directory src -c link", "npm --prefix src run link", "Set-Location src; Get-Content link/a",
                     "sl src; gc link/a", "cd src\ncat <<E\n* x\nE\ncat *", "cd src; echo $((1<<2)); cat *", "cd -P src && cat *", "(cd src; cat *)",
                     "cd src && cat link/a", "pushd src; cat link/a", "git -C src show link", "cd src && cd deep && cat ../link/a", "cat src/li*/a", "cat src/l?nk/a",
                     "cat src/{link,b}/a", "cat src/l\"ink\"/a", "cat src/'link'/a", "cd src && cat *", "bash -c 'cd src && cat li*/a'", "ls src/*"] {
            assert!(folders(text, &p).contains(&private), "{text}: {:?}", folders(text, &p));
        }
        // A program behind a link is only run. A text there can be read, whatever it is called and may do.
        std::fs::create_dir_all(p.join(".venv/bin")).unwrap();
        std::os::unix::fs::symlink(private.join("bin/secret"), p.join(".venv/bin/python")).unwrap();
        let run = |first: &[u8]| {
            std::fs::write(private.join("bin/secret"), first).unwrap();
            std::fs::set_permissions(private.join("bin/secret"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            folders(".venv/bin/python -m pytest", &p).contains(&private.join("bin"))
        };
        assert!(run(b"#!/bin/sh\necho secret") && run(b"") && run(b"text") && !run(b"\x7fELF and more"));
        // Nor does it hide what is named beside it.
        assert!(folders(&format!(".venv/bin/python {}/a", private.display()), &p).contains(&private));
    }

    /// With this home, and the project `p` in it.
    #[cfg(unix)]
    #[test]
    fn variables_count_by_what_they_stand_for() {
        let (_dir, at) = place(&["p/src/b", "private/sub/x", "private/a", "shop (old)/a", "shop-old/a", "shop/a", "shop.x/a"]);
        let p = at.join("p");
        std::fs::create_dir(p.join("odd")).unwrap();
        for (to, name) in [("private", "link"), ("private/sub", "odd name"), ("private", "odd/out")] {
            std::os::unix::fs::symlink(at.join(to), p.join(name)).unwrap();
        }
        let of = |text: &str| folders_from(text, &p, Some(&at));
        for text in ["cat \"${HOME}/private/a\"", "cat ${HOME}/private/a", "cat \"$HOME\"/private/a", "cat \"$(pwd)/link/a\"", "cat ${PWD}/link/a", "cat `pwd`/link/a",
                     "cat \"$(dirname \"$PWD\")/private/a\"", "cd src && cat \"$PWD/../link/a\"", "x=link; cat $x/a", "for d in odd; do cat $d/out/a; done",
                     "export D=\"$HOME/private\" && cat \"$D/a\"", "$d = 'link'; Get-Content $d/a", "cat 'odd name/../a'", "cat \"odd name/../a\"", "cat odd\\ name/../a",
                     "cat \"odd name\"/../a", "ls 'odd name/..'"] {
            assert!(of(text).contains(&at.join("private")), "{text}: {:?}", of(text));
        }
        for text in ["cd && cat private/a", "cd; cat private/a", "cd\ncat private/a", "(cd; cat private/a)", "cd | cat private/a", "cd $HOME && cat private/a", "cd \"$HOME\" && cat private/a",
                     "cd ~ && cat private/a", "true && cd && ls", "x=$(cd; cat private/a)", "D=$(dirname \"$PWD\"); cat $D/shop/a"] {
            assert!(of(text).contains(&at), "{text}: {:?}", of(text));
        }
        let shop = at.join("shop");
        let shop = shop.to_str().unwrap();
        for text in ["cat \"${HOME}/shop (old)/a\"".to_string(), format!("S={shop}; cat \"$S (old)/a\""), format!("S='{shop}'; cat \"${{S}} (old)/a\""), format!("A={shop} && S=$A && cat \"$S (old)/a\""),
                     format!("cat {shop}\\ ?old?/a"), format!("cat {shop}\" \"?old?/a"), format!("cat {shop}` (old)/a")] {
            assert!(of(&text).contains(&at.join("shop (old)")) || of(&text).contains(&at), "{text}: {:?}", of(&text));
        }
        assert!(of(&format!("S={shop}; cat ${{S}}-old/a")).contains(&at.join("shop-old")));
        assert!(of(&format!("S={shop}; cat $S.x/a")).contains(&at.join("shop.x")));
        // The value that it has there counts, and one that nobody knows adds nothing.
        assert_eq!(of(&format!("S=src; S={shop}; cat $S/a")), BTreeSet::from([p.join("src"), at.join("shop")]));
        assert!(of("cat $UNHEARD_OF/a \"$1\" $? ${x%/*} $((1 + 2)) \"$@\"").iter().all(|f| f.starts_with(&p)));
        // It gets no longer without an end.
        of(&format!("a={}; {}", "x".repeat(1_000), "b=$a$a; a=$b$b; ".repeat(500)));
    }

    #[test]
    fn from_where_nothing_has_that_name_no_folder_further_up_counts() {
        let (_dir, at) = place(&["x/p/sub/b", "x/private/a", "x/shop/a", "y/a"]);
        let p = at.join("x/p");
        let of = |text: &str| folders(text, &p).into_iter().filter(|f| !f.starts_with(&p)).collect::<Vec<_>>();
        assert_eq!(of("cd sub && cat ../../private/a"), [at.join("x/private")]);
        assert_eq!(of("cat ../../y/a ../shop/a"), [at.join("x/shop"), at.join("y")]);
        // Here nobody knows better.
        for (text, folder) in [("cd sub && cat ../../gone/a", "x"), ("cat ../shop/../gone/a", "x"), ("cat ../gone/a ../shop/a", "x"), ("cd sub; cat ../../private$x/a", "x")] {
            assert!(of(text).contains(&at.join(folder)), "{text}: {:?}", of(text));
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_command_of_the_strict_form_is_plain() {
        for text in ["cat \"$HOME\"/a", "D=~/shop; cat \"$D/a\" | head -5 > b 2>&1", "export PATH=$HOME/bin:$PATH && cargo test", "cd \"$(dirname \"$0\")\"/.. && ls",
                     "for f in \"$PWD\"/*; do echo \"$f\"; done", "for f in a b; do\n  cat \"$f\"\ndone\n", "cat > a <<'E'\nX=1; $(b) \"\nE\nls", "# so\nls a/{b,c}", "cat ../a\\ b/c || true",
                     "grep 'a$' \"b\" --at=/c", "cat <<'E' > a && make\n$(\nE\nls", "sed 's/a/b/' a\n\n"] {
            assert!(plain(text).is_some(), "{text}");
        }
        for text in ["HOME=src", "X=1 cat a", "X=1; X=2", "true && X=1; ls", "X=1 | cat", "X+=1", "cat $X", "X=1; cat ${X%a}", "cat $OLDPWD/a", "(ls)", "f() { ls; }", "{ ls; }",
                     "if true; then ls; fi", "while read x; do ls; done", ". a", "source a", "eval ls", "bash -c ls", "timeout 5 sh a", "/usr/bin/env ls", "make X=1; cat $HOME/a",
                     "echo \"X=1\"; cat $HOME/a", "[ -f a ]", "ls `x`", "ls $(x)", "cd ..>a", "cd a >b", "cd -", "cd -P a", "cd a | ls", "cat a>b", "echo x # \"", "echo it's 'a'", "echo 'a",
                     "tar -C/ a", "gci -Path:/", "gci ..,a", "ls {a,..}", "ls {1..3}", "ls ~x", "cat <<E\n$X\nE", "cat <<'E'\nE x", "cat <<'E' &&\nls\nE", "cat <<'E' | cat <<'F'\nE\nF", "ls &", "$X = 1", "test $HOME = a", "expr $HOME = a", "ls \\ a",
                     "for f in a; do cat $f/b; done", "for f in a; do cd \"$f\"; done", "for f in a; do ls", "ls; done", "X=1; for X in a; do ls; done", "cd a; ls $(git rev-parse --show-toplevel)",
                     "echo $'a'", "ls \"a\\\"b\"", "ls >", "| ls", "ls ||", "a ;; b", "cat '$HOME/a'", "cat <(ls)", "ls ! a", "IFS=/", "ls a\rb"] {
            assert!(plain(text).is_none(), "{text}");
        }
        let input = plain("cat > a <<'E'\nb\nE\nsh2 a").unwrap();
        assert!(input.input == Some(14..16) && !input.is_only_saved && !input.names_all);
        assert!(plain("cat > a <<'E'\nb\nE\nchmod +x a").unwrap().is_only_saved && plain("ls 1 / 2").unwrap().names_all);
        // Whatever stands there, reading it ends.
        for part in ["\"", "'a' ", "$(pwd)", "a;", "{a,b}", "<<'E'\n", "\\ ", "é", "&&", "#"] {
            plain(&part.repeat(3_000));
        }
    }

    /// Such a link is dead here. On Windows, to open it connects to the other computer.
    #[cfg(unix)]
    #[test]
    fn a_link_to_another_computer_counts_by_where_it_leads_and_is_not_opened() {
        let (_dir, at) = place(&["p/src/b"]);
        let p = at.join("p");
        std::os::unix::fs::symlink(r"\\?\UNC\server\share", p.join("away")).unwrap();
        std::os::unix::fs::symlink("../away/bin", p.join("src/tool")).unwrap();
        let share = PathBuf::from(r"\\?\UNC\server\share");
        for text in ["cat away/a", "cat ./away", "cat aw*/a", "ls *", "cat 'away/a b'", "cd src && cat ../away/a", "D=away; cat $D/a"] {
            assert!(folders(text, &p).contains(&share), "{text}: {:?}", folders(text, &p));
        }
        assert!(folders("src/tool x", &p).contains(&share.join("bin")));
    }

    #[test]
    fn what_is_not_there_leads_no_further_up_than_it_says() {
        let (_dir, at) = place(&["x/y/p/src/b", "x/y/shop/a", "x/y/other/a"]);
        let (p, y) = (at.join("x/y/p"), at.join("x/y"));
        let of = |text: &str| folders(text, &p).into_iter().filter(|f| !f.starts_with(&p)).collect::<Vec<_>>();
        for text in ["cat \"../gone/x\" \"../gone/y\"", "git worktree add ../new -b fix && cd ../new && ls", "cat > a.ts <<'E'\nimport a from '../index';\nimport b from '../util';\nE",
                     "ls .. && ls \"..\""] {
            assert_eq!(of(text), [&*y], "{text}");
        }
        assert_eq!(of("cd ../shop && cat ../other/a"), [y.join("other"), y.join("shop")]);
        // All of the one above counts then.
        assert_eq!(of("cd .. && cat \"shop/a\""), [&*y]);
        assert_eq!(of("cd .. && cd .. && ls"), [at.join("x"), y]);
    }

    #[cfg(unix)]
    #[test]
    fn a_star_in_quotes_is_no_pattern_for_each_link() {
        let (_dir, at) = place(&["p/src/b", "far/a"]);
        let (p, far) = (at.join("p"), at.join("far"));
        std::os::unix::fs::symlink(&far, p.join("link")).unwrap();
        for text in ["python3 -c \"print(2 * 3)\"", "awk '{ print $1 * 2 }' x", "mysql -e \"SELECT * FROM users\"", "mysql -e 'SELECT count(*) FROM x'", "curl -H \"Accept: */*\" x",
                     "tar --exclude '*' x", "cat > a <<'E'\nlet a = 1; /** Gives a. */\nfn b() {} /** c */\nE", "grep -r x --exclude-dir=link", "cat \"$PWD/b\"*", "cat 'src/'*", "git log --grep=link"] {
            assert!(!folders(text, &p).contains(&far), "{text}");
        }
        for text in ["cat *", "cat */a", "sh -c 'cat *'", "bash -c \"head *\"", "ssh here 'cat *'", "grep x \"a\" *", "cat \"$PWD/li\"*", "cat ''*", "cat \"$PWD/\"*", "cat 'link'", "cat \"src/../lin\"*", "ls --at=link"] {
            assert!(folders(text, &p).contains(&far), "{text}");
        }
    }

    /// Whatever stands there, looking at it ends well.
    #[test]
    fn no_text_breaks_the_look() {
        let (_dir, at) = place(&["p/src/b", "p/é a/b", "shop (old)/a"]);
        let p = at.join("p");
        let parts = ["\u{a0}", "\u{3000}", "\u{2028}", "é", "$(dirname ", "`dirname ", ")", "(", "`", "\"", "'", "$'", "\\", " ", "\n", "/", "..", "~", "*", "/*", "*/", "{", "}", ",", "${", "$x", "x=",
                     "%/*", ":-", "<<'E'\n", "\nE\n", ">", "|", "&&", ";", "cd", "echo ", "#", "src", "é a", "shop (old)", "$HOME", "$env:", "-C", "--grep=", "for f in ", "; do ", "done", "\u{1f600}"];
        let mut seed = 7u64;
        let mut next = |most: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % most
        };
        assert_eq!(joined("ls {\u{1f600}}/a"), "ls {\u{1f600} _/a");
        for _ in 0..8_000 {
            let text: String = (0..1 + next(14)).map(|_| parts[next(parts.len())]).collect();
            let _ = (folders(&text, &p), unknown(&text, &p), joined(&text), plain(&text), names_all(&text), without_words(&text), without_remarks_in(&text));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_path_goes_on_behind_a_quote() {
        let (_dir, at) = place(&["p/src/b", "home/shop/a", "home/my shop/a", "home/other/a"]);
        let (p, home) = (at.join("p"), at.join("home"));
        let of = |text: &str| folders_from(text, &p, Some(&home)).into_iter().filter(|f| !f.starts_with(&p)).collect::<Vec<_>>();
        for text in ["cat \"$HOME\"/shop/a", "cat '../home'/shop/a", "cat \"$HOME\"'/shop/a'", "S=\"$HOME\"/shop; cat \"$S\"/a", "cat ../home'/shop'/a",
                     "sh -c \"cat '$HOME'/shop/a\""] {
            assert_eq!(of(text), [home.join("shop")], "{text}");
        }
        assert_eq!(of("cat \"$HOME/my shop\"/a"), [home.join("my shop")]);
        assert_eq!(of("cat \"$HOME\"/shop/../other/a"), [home.join("other")]);
        assert_eq!(of(&format!("scp h:\"{}\"/shop/a .", home.display())), [home.join("shop")]);
        for text in ["ls \"$HOME\"/", "ls \"$HOME\"", "ls '../home'/ x", "cat \"$HOME\"/gone", "ls \"$HOME\" /x", "ls \"$HOME\"/'x y'"] {
            assert!(of(text).contains(&home), "{text}: {:?}", of(text));
        }
    }

    /// Whoever says yes to a folder clears all that is in it, so no command may ask for more than it names.
    #[cfg(unix)]
    #[test]
    fn a_path_that_is_cut_names_no_folder_above() {
        let (_dir, at) = place(&["p/src/b", "p/a/b", "home/shop/a", "home/my shop/a", "home/other/a", "home/a (b)/a"]);
        let (p, home) = (at.join("p"), at.join("home"));
        let of = |text: &str| folders_from(text, &p, Some(&home)).into_iter().filter(|f| !f.starts_with(&p)).collect::<Vec<_>>();
        for text in ["ls \"src\"/*", "ls \"$PWD\"/*", "ls ${PWD}/*", "ls {src,a}/*", "ls src\"/*\"", "ls $(git rev-parse --show-toplevel)/*", "ls \"$(x)\"/tmp", "ls `x`/*",
                     "cat <<'E' > a\n/* a */\nx; /* b */\n/**\n * c\n */\nE", "python3 -c \"print(glob('src' + '/*'))\"", "sh -c 'ls \"src\"/*'"] {
            assert_eq!(of(text), [""; 0].map(PathBuf::from), "{text}");
        }
        let shop = home.join("shop");
        for (text, all) in [("cd \"$(dirname \"$0\")\"/.. && ls", vec![&at]), ("cd .. && ls \"$PWD\"", vec![&at]), ("ls \"$HOME\"/*", vec![&home]), ("ls \"$HOME\"/shop/*", vec![&shop]), ("sh -c \"ls \\\"$HOME\\\"/shop/*\"", vec![&shop]),
                            ("cat ~/{shop,other}/a", vec![&home.join("other"), &shop]), ("cat ~/sho?/a", vec![&shop]), ("cat ~/\"my shop\"/a", vec![&home.join("my shop")]),
                            ("cat ~/*/a", vec![&home]), ("cat \"$HOME/my shop\"/*", vec![&home.join("my shop")]), ("cat \"$HOME/a (b)\"/*", vec![&home.join("a (b)")])] {
            assert_eq!(of(text).iter().collect::<Vec<_>>(), all, "{text}");
        }
        for text in ["ls /", "ls /*", "ls \"a\" /*", "ls \"/\"*", "ls 'x'; ls /*", "sh -c 'ls /* */'", "ls $(x) /*", "print(glob(r'/*'))"] {
            assert!(of(text).contains(&PathBuf::from("/")) || names_all(text), "{text}: {:?}", of(text));
        }
        // Behind a word, a program can begin a path without a space.
        for text in [format!("lua -e \"dofile'{}/a'\"", shop.display()), format!("case x in a){}/a;; esac", shop.display())] {
            assert_eq!(of(&text), [&*shop], "{text}");
        }
    }

    #[test]
    fn the_value_that_stands_for_a_missing_one_counts() {
        let (_dir, at) = place(&["p/src/b", "shop/a"]);
        let (p, shop) = (at.join("p"), at.join("shop"));
        for text in ["cat \"${NOT_SET_x:-@}/a\"", "cat ${NOT_SET_x-@}/a", "cat \"${NOT_SET_x:=${NOT_SET_y:-@}}\"/a", "cat ${HOME:+@}/a", "D=\"${NOT_SET_x:-@}\"; cat $D/a"] {
            let text = text.replace('@', &shop.display().to_string());
            assert!(folders(&text, &p).contains(&shop), "{text}");
        }
    }

    #[test]
    fn a_path_is_one_word_without_what_cuts_it() {
        for (text, one) in [("ls \"$HOME\"/a", "ls \"$HOME/a"), ("ls ${X}/a \"${X}\"/b", "ls $X/a \"$X/b"), ("ls $(x)/a", "ls $(x _/a"), ("ls ~/\"a b\"", "ls ~/a b\""),
                            ("ls /a/{b,c}", "ls /a/*{b,c}"), ("ls 'a' /b (c) /d don't /e", "ls 'a' /b (c) /d don't /e")] {
            assert_eq!(joined(text), one);
        }
    }

    #[test]
    fn a_variable_is_unknown_if_nothing_tells_its_value() {
        let of = |text: &str| unknown(text, Path::new("/p")).into_iter().collect::<Vec<_>>().join(" ");
        for text in ["cat $HOME/a \"${HOME}/b\" $PWD/c", "S=/a; cat $S/a", "A=$HOME/x B=\"$A y\"; cat $B/a", "D=$(dirname \"$PWD\"); cat $D/a", "export PATH=$HOME/bin:$PATH && x", "$d = '/a'; gc $d/b", "cat a"] {
            assert_eq!(of(text), "", "{text}");
        }
        for text in ["cat $NOT_SET_x/a", "cat $NOT_SET_x/a; NOT_SET_x=/b", "NOT_SET_x=/a; NOT_SET_x+=/../b; cat $NOT_SET_x/a",
                     "NOT_SET_x=/a; read -r y NOT_SET_x; cat $NOT_SET_x/a", "NOT_SET_x=/a; printf -v NOT_SET_x b; cat $NOT_SET_x/a",
                     "NOT_SET_x=/a; unset NOT_SET_x; cat $NOT_SET_x/a", "NOT_SET_x=/a; read -r NOT_SET_x < f; cat $NOT_SET_x/a", "NOT_SET_x=/a; while x; do cat $NOT_SET_x/a; NOT_SET_x=$(y); done", "NOT_SET_x=$(cat f); cat $NOT_SET_x/a", "read NOT_SET_x; cat \"${NOT_SET_x}\"/a", "NOT_SET_x=/a/b/c; cat ${NOT_SET_x%/*}/a", "NOT_SET_x=`x`; cat $NOT_SET_x/a",
                     "NOT_SET_x=/a/*; cat $NOT_SET_x/a", "for NOT_SET_x in a; do cat $NOT_SET_x/a; done"] {
            assert_eq!(of(text), "NOT_SET_x", "{text}");
        }
    }

    #[test]
    fn words_that_are_only_said_read_nothing() {
        for (text, left) in [("echo $HOME", ""), ("echo ~", ""), ("echo \"In ${HOME}; and /a\" && ls a", "&& ls a"), ("cd a; printf '%s' /a/b\nls", "cd a;\nls"), ("ls || echo /a", "ls ||")] {
            assert_eq!(without_words(text).trim(), left, "{text}");
        }
        for text in ["echo /a/b | xargs cat", "cat $(echo /a/b)", "echo 'cat /a/b' > x.sh; sh x.sh", "echo /a/*", "{ true; echo /a/b; } | sh", "for x in 1; do echo /a; done | sh", "echo /a/b; cat $_",
                     "echo /a/b; cat ${_}", "printf -v x /a/b; cat $x", "alias echo=cat; echo /a/b", "echo $(cat /a/b)", "echo `cat /a/b`", "bash -c 'echo a; cat /a/b'", "echo /a/b; cat !$", "exec 3>x; echo /a",
                     "echo \"$(</a/b)\"", "xecho /a/b", "cat /a/b # echo", "X=1 echo /a", "echo ${x:=/a/b}; cat $x", "echo ${x=/a/b}; cat $x"] {
            assert_eq!(without_words(text), text);
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_in_a_circle_come_to_an_end() {
        let (_dir, at) = place(&["p/x/a", "q/x/a"]);
        for (to, name) in [("q/x", "p/l"), ("p/x", "q/l")] {
            std::os::unix::fs::symlink(at.join(to), at.join(name)).unwrap();
        }
        let start = std::time::Instant::now();
        folders(&"l/../".repeat(60), &at.join("p"));
        assert!(start.elapsed().as_secs() < 8, "{:?}", start.elapsed());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_that_is_no_text_counts() {
        use std::os::unix::ffi::OsStrExt;
        let (_dir, at) = place(&["p/src/b", "shop/a"]);
        let odd = at.join(std::ffi::OsStr::from_bytes(b"shop \xe4"));
        std::fs::create_dir(&odd).unwrap();
        std::fs::write(odd.join("a"), "").unwrap();
        for text in [format!("cat $'{}/shop \\344/a'", at.display()), format!("cat $'{}/shop \\xe4/a'", at.display()), format!("cat {}/shop*/a", at.display())] {
            let all = folders(&text, &at.join("p"));
            assert!(all.contains(&odd) || all.contains(&at), "{text}: {all:?}");
        }
    }

    #[test]
    fn a_slash_alone_is_the_whole_disk_only_where_it_is_a_path() {
        for text in ["ls /", "find / -name x", "ls / 2>/dev/null", "find -maxdepth 1 / -name x", "sh -c 'ls /'", "bash -c \"du -s / | sort\"", "ls '/'", "ls -d /", "ls -F /", "ls //",
                     "sh -c 'ls //'", "cp -r / backup", "tar cf $x / 5>&1", "python3 -c \"import os; os.listdir('/')\"", "(cd /; ls)", "cd / && ls", "x=/; ls $x", "echo 1 / 2; ls /"] {
            assert!(names_all(text), "{text}");
        }
        for text in ["echo \"10 / 2 // 3\"", "python3 -c \"print('a/b'.split('/'))\"", "python3 -c \"print('/'.join(x))\"", "node -e \"x.split(\\\"/\\\")\"", "awk '{ s += $1 / 2 }' a",
                     "expr 10 / 2", "echo $((10 / 2))", "tr '/' '_' < a", "echo a | cut -d '/' -f 1", "awk -F '/' '{ print }' a", "jq '.a // 0' a", "cat > a.js <<E\n// A text\nlet x = 1 / 2; // more\nE",
                     "ls src", "", "cat /etc/x", "echo a//b"] {
            assert!(!names_all(text), "{text}");
        }
    }

    /// What is only text, and what stays in the project, is no reason to ask.
    #[test]
    fn daily_commands_name_nothing_else() {
        let (_dir, at) = place(&["p/src/main.rs", "p/tests/a.py", "p/package.json", "p/node_modules/x/i.js", "p/target/debug/x", "other/a", "home/a"]);
        let p = at.join("p");
        #[cfg(unix)]
        if Path::new("/usr/bin/env").exists() {
            std::fs::create_dir_all(p.join(".venv/bin")).unwrap();
            std::os::unix::fs::symlink("/usr/bin/env", p.join(".venv/bin/python")).unwrap();
        }
        for text in [
            "git status", "git diff HEAD^..", "git log main..other", "git log --oneline HEAD~3..HEAD -- src", "git commit -m 'Fix a/b and/or c. See (..) too'",
            "git commit -F - <<'E'\nFix the shop\n\n* one (1/2)\n* two: src/main.rs, 50%\nE", "git push -u origin a/b", "git show HEAD:src/main.rs",
            "cargo test --workspace --features a,b -- --nocapture 2>&1 | tail -5", "RUSTFLAGS='-C debuginfo=0' cargo build --target-dir=target",
            "rg 'Some(..)' src", "rg 'Foo { a, .. }' src | head", "rg '[a-z]+/(\\d+)' src", "npm install && npm run build -- --out=dist", "npx tsc -p . > /dev/null 2>&1",
            ".venv/bin/python -m pytest tests/a.py::test_x", "python3 -c 'print(1/2, [1:2], {\"a\": 3})'", "PATH=/usr/bin:$PATH make -j4", "node -e \"require('x')\"",
            "sed -i 's/a/b/g; s#/x/y#z#' src/main.rs", "sed -n '1,20p' src/main.rs", "find . -name '*.rs' -not -path './target/*' -exec wc -l {} +", "ls -la *", "ls src/*.rs",
            "awk '{ s += $1 / 2 } END { print s }' src/main.rs", "cat > src/new.rs <<EOF\n//! A text.\nuse a::{b, c};\nfn a() { b[..2] } // 1/2\nEOF",
            "#!/usr/bin/env bash\nset -e\nfor f in src/*; do echo \"$f\"; done", "curl -s https://example.com/home/a?b=c | jq '.[0] // {}'", "x=$(cat src/main.rs); echo ${x%/*}",
            "for d in src tests; do echo \"$d\"; ls $d/; done", "export X=1; ./src/run \"$X\" > \"$OUT\"", "cd src && ls && cd - && cargo test", "S=src; wc -l $S/main.rs \"${S}\"/*.rs", "cd \"$(git rev-parse --show-toplevel)\" && ls",
            "test -f src/main.rs && echo yes || echo no", "tar czf out.tgz src", "gcc -Isrc -Lsrc -o a src/a.c", "docker run --rm -v data:/data x sh -c 'ls /'",
        ] {
            let all: Vec<_> = folders(text, &p).into_iter().filter(|f| !f.starts_with(&p)).collect();
            assert!(all.is_empty(), "{text}: {all:?}");
        }
    }
}
