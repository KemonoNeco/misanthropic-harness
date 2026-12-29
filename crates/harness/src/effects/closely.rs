//! A closer look at a command, for files that no agent may change, also not with a yes. It finds more than the look for the rules of the
//! user does, since no question follows here that shows the command to someone.

use super::*;
use crate::settings::fold;

/// Ends the name of a variable whose values are known, in the text that is looked at. No command holds this character.
const END: char = '\u{e001}';
/// More commands within one, or deeper ones, are not looked at.
const MOST_INNER: usize = 500;
const DEEPEST: u32 = 50;
/// The most `${` that are open at once.
const MOST_OPEN: usize = 50;
/// The most names that the variables of one command stand for.
const MOST_VALUES: usize = 10_000;

/// What a command and those within it may change.
pub(crate) struct Closely {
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

/// With `bash`, no other shell reads the text itself.
pub(crate) fn closely(text: &str, bash: bool) -> Closely {
    let (texts, mut all_seen) = unfold::unfolded(&tildes(text), bash);
    all_seen &= texts.iter().all(|t| braces(t).is_some());
    let values = Values::of(&texts);
    let mut inner = texts.clone();
    // In PowerShell, a backtick is an escape, and a backslash none.
    for (text, escape) in texts.iter().flat_map(|t| if bash { &['\\'][..] } else { &['\\', '`'] }.iter().map(move |e| (t, e))) {
        let mut scan = Scan { text, escape: *escape, found: vec![], too_deep: false };
        scan.walk(0, false, 0);
        all_seen &= !scan.too_deep;
        inner.extend(scan.found);
    }
    let mut inner = unique(inner);
    all_seen &= inner.len() <= MOST_INNER;
    inner.truncate(MOST_INNER);
    let mut left = MOST_VALUES;
    let each = inner.into_iter().map(|t| {
        let text = values.marked(&t);
        let mut c = written_in(&text, How::Closed { bash });
        c.changes.doubt.extend(objects(&text, bash));
        all_seen &= values.fill(&mut c.changes, &mut left);
        all_seen &= c.own.as_mut().is_none_or(|own| values.fill(own, &mut left));
        c
    }).collect();
    let (mut goes, mut perhaps) = (vec![], vec![]);
    let marked: Vec<String> = texts.iter().map(|t| values.marked(t)).collect();
    // What stands in brackets is only a `$` in what `goes_to` gives.
    let says: Vec<String> = unique(marked.iter().flat_map(|t| in_brackets(t)).collect());
    for way in marked.iter().flat_map(|t| goes_to(t)) {
        let (mut all, mut unknown) = (vec![], false);
        for folder in way {
            unknown |= folder == "$";
            if folder != "$" && without_known(&folder).contains(['$', '`', '(']) {
                perhaps.push(folder.clone());
            }
            match values.filled(&folder, &mut left) {
                Some(found) => all.extend(found.into_iter().map(|(f, _)| on_drive(&f).unwrap_or(f))),
                None => all_seen = false,
            }
        }
        if unknown {
            perhaps.extend(says.iter().cloned());
        }
        if !goes.contains(&all) {
            goes.push(all);
        }
    }
    let mut meant = vec![];
    for one in unique(perhaps) {
        match values.filled(&one, &mut left) {
            Some(found) => meant.extend(found.into_iter().map(|(f, _)| f)),
            None => all_seen = false,
        }
    }
    let words = |t: &String| all_words(t).into_iter().flat_map(|(w, _)| parts(&w).collect::<Vec<_>>()).collect::<Vec<_>>();
    let all = if meant.is_empty() { vec![] } else { unique(texts.iter().flat_map(words).collect()) };
    Closely { each, goes, perhaps: unique(meant.iter().flat_map(words).collect()), words: all, all_seen }
}

/// What stands in brackets behind each `cd` and the like, with the rest of that word.
fn in_brackets(text: &str) -> Vec<String> {
    let mut found = vec![];
    let mut at = 0;
    for word in text.split_inclusive(|c: char| c.is_whitespace() || ends(c)) {
        at += word.len();
        if !GO.contains(&program(word.trim_matches(|c: char| c.is_whitespace() || ends(c))).to_lowercase().as_str()) {
            continue;
        }
        let rest = text[at..].split(['\n', ';']).next().unwrap_or("");
        let Some(from) = rest.find(['(', '`']) else { continue };
        let rest = &text[at + from..];
        let mut open = 0;
        let end = rest.char_indices().find(|(i, c)| {
            open += i32::from(*c == '(') - i32::from(*c == ')');
            open == 0 && if rest.starts_with('`') { *i > 0 && *c == '`' } else { *c == ')' }
        });
        let end = end.map_or(rest.len(), |(i, _)| i + 1);
        let more = rest[end..].find(|c: char| c.is_whitespace() || ends(c)).unwrap_or(rest.len() - end);
        found.push(format!("({}", &rest[..end + more]));
    }
    found
}

/// A word without its variables of known value, as `Values::marked` writes them.
pub(super) fn without_known(word: &str) -> String {
    let mut pieces = word.split(END).peekable();
    let mut all = String::new();
    while let Some(piece) = pieces.next() {
        let name = piece.rfind('$').filter(|_| pieces.peek().is_some());
        all += name.map_or(piece, |at| &piece[..at]);
    }
    all
}

/// What `Get-Item` and the like get in PowerShell, if the command does more with it than to read: `Get-Item a | Clear-Content`,
/// `(gi a).Delete()`, and `gci a | % { Set-Content $_.FullName x }`.
fn objects(text: &str, bash: bool) -> Vec<String> {
    const GET: &[&str] = &["get-item", "gi", "get-childitem", "gci", "ls", "dir"];
    const CHANGE: &[&str] = &[
        "delete", "moveto", "copyto", "replace", "create", "createtext", "createsubdirectory", "createassymboliclink", "appendtext", "open", "openwrite", "encrypt", "decrypt",
        "setaccesscontrol",
    ];
    // These only pass things on, show them, or write to a file that they name themselves.
    const PASS: &[&str] = &[
        "foreach-object", "foreach", "%", "where-object", "where", "?", "select-object", "select", "sort-object", "group-object", "group", "format-table", "ft", "format-list", "fl",
        "format-wide", "fw", "measure", "out-string", "out-host", "out-null", "out-file", "tee-object", "convertto-json", "convertto-csv", "convertto-html", "export-csv",
        "export-clixml", "compare-object", "compress-archive", "set-clipboard", "push-location", "pop-location", "set-location", "sl", "if", "else", "}", "write-verbose",
    ];
    let get = if bash { &GET[..4] } else { GET };
    let mut all = homes(text);
    all.make_ascii_lowercase();
    if !get.iter().any(|g| all.contains(g)) {
        return vec![];
    }
    let is_change = |w: &str| w.rsplit_once('.').is_some_and(|(of, name)| CHANGE.contains(&name) && ![".name", ".fullname", ".basename", ".extension"].iter().any(|p| of.ends_with(p)));
    let (mut got, mut acts) = (vec![], false);
    for words in tokens(&homes(text), '`') {
        let plain: Vec<_> = words.iter().filter(|t| !t.file).map(|t| t.text.to_lowercase()).collect();
        let cut = words.last().is_some_and(|t| t.cut);
        acts |= cut && plain.last().is_some_and(|w| is_change(w));
        let at = starts(&plain).max(1) - 1;
        let name = plain.get(at).map_or("", |w| program(w));
        acts |= matches!(name, "%" | "foreach" | "foreach-object") && plain[at + 1..].iter().any(|w| CHANGE.contains(&w.as_str()));
        if let Some(at) = plain.iter().position(|w| get.contains(&program(w))) {
            let named: Vec<_> = words.iter().filter(|t| !t.file).skip(at + 1).filter(|t| !t.text.starts_with('-')).flat_map(|t| parts(&t.text)).collect();
            // Without a name, it is all in the folder where the command is.
            got.extend(if named.is_empty() { vec![".".into()] } else { named });
            continue;
        }
        // A variable of known value counts by that, but not what is asked of the object in it.
        let hides = |w: &String| without_known(w).contains('$') || w.contains(&format!("{END}."));
        let reads = name.is_empty() || name.starts_with(['$', '.', ')', '[']) || name.starts_with("get-") || only_reads(name) || PASS.contains(&name);
        acts |= !reads && (words[0].piped || cut || plain.iter().any(hides));
    }
    if acts { got } else { vec![] }
}

/// The text with `~name` of this user as `~`. The folders that Bash calls `~+`, `~-` and `~1` are ones that the command is or was in, so
/// they become `.`.
fn tildes(text: &str) -> String {
    let own = std::env::home_dir().and_then(|h| Some(h.file_name()?.to_str()?.to_string()));
    let login = ["USER", "LOGNAME", "USERNAME"].into_iter().filter_map(|n| std::env::var(n).ok());
    let own: Vec<String> = own.into_iter().chain(login).filter(|n| !n.is_empty()).map(|n| fold(&n)).collect();
    let (mut all, mut from) = (String::with_capacity(text.len()), 0);
    for (at, _) in text.match_indices('~') {
        // As in the short name PROGRA~1.
        let in_word = text[..at].ends_with(|c: char| c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '-' | '_' | '~'));
        if at < from || in_word {
            continue;
        }
        let rest = &text[at + 1..];
        let name = &rest[..rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))).unwrap_or(rest.len())];
        let number = name.strip_prefix(['+', '-']).unwrap_or(name);
        let was_in = !name.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
        let put = if was_in { "." } else if own.contains(&fold(name)) { "~" } else { continue };
        all += &text[from..at];
        all += put;
        from = at + 1 + name.len();
    }
    all + &text[from..]
}

/// Looks for commands within double quotes and texts to read, whose program only seems to be the one around them, as in
/// `echo "$(cp a b)"`. Outside quotes, each command is found as one of its own anyway.
struct Scan<'a> {
    text: &'a str,
    escape: char,
    found: Vec<String>,
    too_deep: bool,
}

impl Scan<'_> {
    /// Walks to the bracket that ends this command within another one, or to the end of the text, and says where that is.
    fn walk(&mut self, mut at: usize, inside: bool, depth: u32) -> usize {
        let text = self.text;
        if depth > DEEPEST {
            self.too_deep = true;
            return text.len();
        }
        let (mut quoted, mut open, mut heres) = (false, 0u32, Vec::<(String, bool)>::new());
        while let Some(c) = text[at..].chars().next() {
            let (rest, next) = (&text[at..], at + c.len_utf8());
            if c == self.escape {
                at = next + text[next..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
            if let Some(after) = self.command_at(at, depth, quoted) {
                at = after;
                continue;
            }
            at = next;
            if quoted {
                quoted = c != '"';
                continue;
            }
            match c {
                '"' => quoted = true,
                '\'' => at = text[next..].find('\'').map_or(next, |end| next + end + 1),
                '#' if text[..next - 1].chars().next_back().is_none_or(|b| b.is_whitespace() || matches!(b, ';' | '&' | '|' | '(')) => {
                    at = text[next..].find('\n').map_or(text.len(), |end| next + end);
                }
                '<' if rest.starts_with("<<<") => at += 2,
                '<' if rest.starts_with("<<") => {
                    let name = rest[2..].trim_start_matches('-').trim_start_matches([' ', '\t']);
                    let name = &name[..name.find(|c: char| c.is_whitespace() || ";|&<>)".contains(c)).unwrap_or(name.len())];
                    let bare = name.replace(['\'', '"', '\\'], "");
                    let literal = bare != name;
                    at += 1;
                    // Without its end, or as in `1<<4`, it is none.
                    if !bare.is_empty() && text[at..].lines().skip(1).any(|l| l.trim() == bare) {
                        at = at + text[at..].find(name).unwrap_or(0) + name.len();
                        heres.push((bare, literal));
                    }
                }
                '\n' => {
                    for (name, literal) in std::mem::take(&mut heres) {
                        let mut end = at;
                        for line in text[at..].split_inclusive('\n') {
                            if line.trim() == name {
                                break;
                            }
                            end += line.len();
                        }
                        while !literal && at < end {
                            let step = text[at..].chars().next().map_or(1, char::len_utf8);
                            at = match text[at..].starts_with(self.escape) {
                                true => at + step + text[at + step..].chars().next().map_or(0, char::len_utf8),
                                false => self.command_at(at, depth, true).unwrap_or(at + step),
                            };
                        }
                        at = at.max(end);
                        at += text[at..].split_inclusive('\n').next().map_or(0, |l| l.trim_end_matches('\n').len());
                    }
                }
                '(' => open += 1,
                ')' if open > 0 => open -= 1,
                ')' if inside => return next - 1,
                _ => {}
            }
        }
        text.len()
    }

    /// Looks into a command that begins here with `$(` or a backtick, and says where the text goes on after it. With `keep`, it counts.
    fn command_at(&mut self, at: usize, depth: u32, keep: bool) -> Option<usize> {
        let rest = &self.text[at..];
        if rest.starts_with("$(") && sum(rest).is_none() {
            let end = self.walk(at + 2, true, depth + 1);
            if keep {
                self.found.push(self.text[at + 2..end].into());
            }
            return Some((end + 1).min(self.text.len()));
        }
        if !rest.starts_with('`') || self.escape == '`' {
            return None;
        }
        let (mut end, mut escaped) = (rest.len(), false);
        for (i, c) in rest.char_indices().skip(1) {
            if c == '`' && !escaped {
                end = i;
                break;
            }
            escaped = c == '\\' && !escaped;
        }
        let inner = rest[1..end].replace("\\`", "`");
        let mut scan = Scan { text: &inner, escape: self.escape, found: vec![], too_deep: false };
        scan.walk(0, false, depth + 1);
        self.too_deep |= scan.too_deep;
        self.found.append(&mut scan.found);
        if keep {
            self.found.push(inner);
        }
        Some((at + end + 1).min(self.text.len()))
    }
}

/// What a variable may stand for, and whether that is a folder whose content may be meant too.
type Value = (String, bool);

/// What the variables in a command stand for, as far as the command itself says so, or else those of this program, which it gets.
#[derive(Default)]
struct Values {
    all: HashMap<String, Vec<Value>>,
    /// Those that could stand for more than is kept here.
    too_many: HashSet<String>,
}

fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The name of a variable that a text begins with.
fn name_at(text: &str) -> Option<&str> {
    let name = &text[..text.find(|c| !is_name(c)).unwrap_or(text.len())];
    (!name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit())).then_some(name)
}

/// All words in a text, without quotes and brackets.
fn all_words(text: &str) -> Vec<Value> {
    let words = text.split(|c: char| c.is_whitespace() || "'\"`(){};|&<>,".contains(c));
    words.filter(|w| !w.is_empty()).map(|w| (w.to_string(), true)).collect()
}

/// The word that a text begins with, without its quotes, and how long it is. What a command in it prints is not known, so all words of
/// that command count. With `escapes`, a backslash stands before a character that counts as it is.
fn value_at(text: &str, escapes: bool) -> (Vec<Value>, usize) {
    let (mut word, mut quote, mut open, mut end) = (String::new(), None, 0u32, text.len());
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match (quote, c) {
            (None | Some('"'), '\\') if escapes => match chars.next_if(|(_, c)| quote.is_none() || matches!(c, '$' | '`' | '"' | '\\' | '\n')) {
                Some((_, '\n')) => {}
                Some((_, c)) => word.push(c),
                None => word.push(c),
            },
            (Some(q), c) if q == c => quote = None,
            (None, '\'' | '"' | '`') => quote = Some(c),
            (Some(_), _) => word.push(c),
            (None, '(') => open += 1,
            (None, ')') if open > 0 => open -= 1,
            (None, c) if open == 0 && (c.is_whitespace() || ";|&)<>".contains(c)) => {
                end = at;
                break;
            }
            _ => word.push(c),
        }
    }
    let whole = &text[..end];
    (if whole.contains("$(") || whole.contains('`') { all_words(whole) } else { vec![(word, false)] }, end)
}

/// Where each `${` in a text ends, by where it begins. `None` if they lie too deep in one another.
fn braces(text: &str) -> Option<HashMap<usize, usize>> {
    let (mut open, mut found) = (vec![], HashMap::new());
    let bytes = text.as_bytes();
    for (at, b) in bytes.iter().enumerate() {
        let before = at.checked_sub(1).map(|i| bytes[i]);
        match (b, before) {
            (b'{', Some(b'$')) => open.push(at - 1),
            (b'}', before) if before != Some(b'\\') => {
                if let Some(from) = open.pop() {
                    found.insert(from, at);
                }
            }
            _ => {}
        }
        if open.len() > MOST_OPEN {
            return None;
        }
    }
    Some(found)
}

/// What the variable in `${X:-a}`, `${X-a}`, `${X:=a}`, `${X=a}`, `${X:+a}` or `${X+a}` stands for besides its value, with the name of
/// the variable. One without a usual name, such as `$1`, gets one. `text` is all of it.
fn default_in(text: &str) -> Option<(String, &str)> {
    let inner = text.strip_prefix("${")?.strip_suffix('}')?;
    let end = inner.find([':', '-', '=', '+', '}', '[', ' ', '$'])?;
    let end = if inner[end..].starts_with('[') { end + inner[end..].find(']')? + 1 } else { end };
    let name = inner[..end].split('[').next().filter(|n| !n.is_empty())?;
    let name = name_at(name).filter(|n| n.len() == name.len()).map_or_else(|| format!("_{}", name.replace(|c| !is_name(c), "_")), String::from);
    let rest = &inner[end..];
    Some((name, rest.strip_prefix(':').unwrap_or(rest).strip_prefix(['-', '=', '+'])?))
}

/// The most values of a variable that something is added to.
const MOST_JOINED: usize = 500;

impl Values {
    /// What all of these ways to read the command say.
    fn of(texts: &[String]) -> Values {
        let mut values = Values::default();
        for text in texts {
            let (all, too_many) = Values::in_text(text);
            for (name, more) in all {
                let has = values.all.entry(name).or_default();
                let known: HashSet<Value> = has.iter().cloned().collect();
                has.extend(unique(more).into_iter().filter(|v| !known.contains(v)));
            }
            values.too_many.extend(too_many);
        }
        for folder in ["PWD", "OLDPWD"] {
            values.all.entry(folder.into()).or_insert_with(|| vec![(".".into(), false)]);
        }
        values
    }

    fn in_text(text: &str) -> (HashMap<String, Vec<Value>>, HashSet<String>) {
        let mut all: HashMap<String, Vec<Value>> = HashMap::new();
        let mut too_many = HashSet::new();
        for (at, end) in braces(text).unwrap_or_default() {
            let Some((name, value)) = default_in(&text[at..=end]) else { continue };
            let bare = value.replace(['\'', '"'], "");
            let words = if value.contains(char::is_whitespace) || value.contains("$(") || value.contains('`') { all_words(value) } else { vec![] };
            let own = std::env::var(&name).ok().filter(|v| Path::new(v).is_absolute());
            all.entry(name).or_default().extend(own.into_iter().chain([bare]).map(|v| (v, false)).chain(words));
        }
        // As long as nothing depends on something else, only the last value counts for what is added to it.
        let mut latest: HashMap<&str, Vec<Value>> = HashMap::new();
        let mut branches = Branches { text, at: 0, found: false };
        let mut at = 0;
        let mut whole = None;
        while let Some(begins) = text[at..].find(|c: char| c.is_ascii_alphabetic() || c == '_') {
            at += begins;
            let Some(name) = name_at(&text[at..]) else { break };
            let before = text[..at].chars().next_back();
            let after = at + name.len();
            let rest = &text[after..];
            let spaces = rest.trim_start_matches([' ', '\t']);
            at = after;
            if !before.is_none_or(|b| b.is_whitespace() || ";&|({'\"$:`".contains(b)) {
                continue;
            }
            // PowerShell has a `$` before the name, and room around the `=`.
            let is_powershell = matches!(before, Some('$' | ':'));
            let adds = if is_powershell { spaces } else { rest }.starts_with("+=");
            let sets = |t: &'_ str| t.strip_prefix("+=").or(t.strip_prefix('=').filter(|r| !r.starts_with(['=', '~']))).map(str::len);
            if let Some(left) = sets(if is_powershell { spaces } else { rest }) {
                let from = &text[text.len() - left..];
                if too_many.contains(name) {
                    continue;
                }
                let mut new = value_at(from, true).0;
                if is_powershell {
                    // It can be put together there, as by `Join-Path a b`.
                    let line = &from[..from.find(['\n', ';']).unwrap_or(from.len())];
                    let (value, long) = value_at(line.trim_start(), false);
                    let more = !line.trim_start()[long..].trim().is_empty();
                    new = if more { all_words(line) } else { value };
                } else {
                    new.extend(value_at(from, false).0);
                }
                let new = unique(new);
                let has = all.entry(name.into()).or_default();
                let sure = !branches.before(at);
                let last = latest.entry(name).or_default();
                // One with a space and a dash is another option, and one in brackets another item of a list.
                let apart = from.starts_with('(') || new.iter().all(|(v, _)| v.trim_start().len() < v.len() && v.trim_start().starts_with('-'));
                if adds && !apart {
                    let to: &[Value] = if sure { last } else { has };
                    let sums = to.iter().flat_map(|(a, x)| new.iter().map(move |(b, y)| (format!("{a}{b}"), *x || *y))).take(MOST_JOINED + 1).collect();
                    let sums: Vec<Value> = unique(sums);
                    if sums.len() + has.len() > MOST_JOINED {
                        too_many.insert(name.to_string());
                    } else {
                        has.extend(sums.iter().cloned());
                    }
                    *last = if sums.is_empty() { new.clone() } else { sums };
                } else if !adds {
                    *last = new.clone();
                }
                has.extend(new);
                *has = unique(std::mem::take(has));
            } else if ["for", "foreach", "select"].contains(&name.to_lowercase().as_str()) {
                let rest = spaces.trim_start_matches(['(', ' ', '$']);
                let Some(name) = name_at(rest) else { continue };
                let Some(list) = rest[name.len()..].trim_start().strip_prefix("in").filter(|l| l.starts_with([' ', '\t'])) else { continue };
                let (mut values, mut list) = (vec![], list.trim_start_matches([' ', '\t']));
                while !list.is_empty() && !list.starts_with(['\n', '\r', ';', '&', '|', ')', '<', '>']) {
                    let (mut some, long) = value_at(list, true);
                    some.extend(value_at(list, false).0);
                    values.extend(some.into_iter().flat_map(|(w, holds)| w.split(',').map(|w| (w.to_string(), holds)).collect::<Vec<_>>()));
                    list = list[long..].trim_start_matches([' ', '\t']);
                }
                all.entry(name.into()).or_default().extend(values);
            } else if matches!(name, "read" | "mapfile" | "readarray") || (name == "printf" && spaces.starts_with("-v")) {
                // What it gets can be any word that stands somewhere.
                let line = &rest[..rest.find(['\n', ';', '|', '&', '<', ')']).unwrap_or(rest.len())];
                let words = whole.get_or_insert_with(|| all_words(text));
                let names = line.split_whitespace().filter_map(|w| name_at(w).filter(|n| n.len() == w.len()));
                names.for_each(|n| all.entry(n.into()).or_default().extend(words.iter().cloned()));
            }
        }
        (all, too_many)
    }

    /// The values of a variable, which has any letter case in PowerShell and cmd.
    fn get(&self, name: &str) -> Vec<Value> {
        if let Some(all) = self.all.get(name) {
            return all.clone();
        }
        let same: Vec<Value> = self.all.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).flat_map(|(_, all)| all.iter().cloned()).collect();
        if !same.is_empty() {
            return same;
        }
        // Only a path is of interest here.
        std::env::var(name).ok().filter(|v| Path::new(v).is_absolute()).map(|v| (v, false)).into_iter().collect()
    }

    /// The text with each variable of known value in one form, such as `${D%/}` and `%D%` as `$D` with a mark behind it.
    fn marked(&self, text: &str) -> String {
        let (mut all, mut rest) = (String::with_capacity(text.len()), text);
        let braces = braces(text).unwrap_or_default();
        while let Some(at) = rest.find(['$', '%']) {
            all += &rest[..at];
            rest = &rest[at..];
            let from = text.len() - rest.len();
            let default = braces.get(&from).and_then(|end| Some((default_in(&text[from..=*end])?.0, end + 1 - from)));
            let known = default.or_else(|| variable(rest).map(|(name, long)| (name.to_string(), long)));
            let known = known.filter(|(name, _)| home_at(rest).is_none() && !self.get(name).is_empty());
            match known {
                Some((name, long)) => {
                    all += &format!("${name}{END}");
                    rest = &rest[long..];
                }
                None => {
                    all += &rest[..1];
                    rest = &rest[1..];
                }
            }
        }
        all + rest
    }

    /// What a word may stand for once its variables have their values.
    fn filled(&self, word: &str, left: &mut usize) -> Option<Vec<Value>> {
        let (mut open, mut done) = (vec![(word.to_string(), false, 0)], vec![]);
        while let Some((word, holds, deep)) = open.pop() {
            *left = left.checked_sub(1)?;
            let found = word.match_indices('$').find_map(|(at, _)| {
                let name = name_at(&word[at + 1..])?;
                word[at + 1 + name.len()..].starts_with(END).then_some((at, name.to_string()))
            });
            let Some((at, name)) = found else {
                done.push((word, holds));
                continue;
            };
            if self.too_many.contains(&name) {
                return None;
            }
            // One that is made from itself has no end.
            if deep == 8 {
                continue;
            }
            for (value, more) in self.get(&name) {
                let value = self.marked(&value);
                open.push((format!("{}{value}{}", &word[..at], &word[at + 1 + name.len() + END.len_utf8()..]), holds || more, deep + 1));
            }
        }
        Some(done)
    }

    /// Adds what the names of files stand for, by variables and by shares of this computer. Says whether that was not too much.
    fn fill(&self, c: &mut Changes, left: &mut usize) -> bool {
        for (folder, names) in std::mem::take(&mut c.gets) {
            let mut all = vec![];
            for name in names {
                if !name.contains(END) {
                    all.push(name);
                    continue;
                }
                let Some(found) = self.filled(&name, left) else { return false };
                for (value, holds) in found {
                    // A shell can take one with spaces for more than one name.
                    for value in value.split_whitespace().chain([value.as_str()]) {
                        let last = value.rsplit(['/', '\\', ':']).next().unwrap_or("");
                        if holds || last.trim_matches('.').is_empty() {
                            c.doubt.push(folder.clone());
                        }
                        all.push(last.to_string());
                    }
                }
            }
            c.gets.insert(folder, unique(all));
        }
        let mut more = vec![];
        for file in unique(c.files.iter().chain(&c.doubt).cloned().collect()) {
            if file.contains(END) {
                let Some(all) = self.filled(&file, left) else { return false };
                more.extend(all.into_iter().map(|(name, holds)| (file.clone(), name, holds)));
            } else {
                more.push((file.clone(), file, false));
            }
        }
        // Those that are replaced as a whole somewhere, also under another name.
        let mut whole: HashSet<String> = c.moved.iter().filter(|f| !c.gets.contains_key(*f)).cloned().collect();
        for (from, name, holds) in more {
            let there = on_drive(&name);
            for name in there.into_iter().chain((from != name).then_some(name)) {
                if c.doubt.contains(&from) {
                    c.doubt.push(name.clone());
                }
                if holds || c.moved.contains(&from) {
                    c.moved.insert(name.clone());
                }
                match c.gets.get(&from).cloned() {
                    Some(names) if !holds => c.gets.entry(name.clone()).or_default().extend(names),
                    _ if holds || c.moved.contains(&from) => _ = whole.insert(name.clone()),
                    _ => {}
                }
                if let Some(names) = c.finds.get(&from).cloned() {
                    c.finds.entry(name.clone()).or_default().extend(names);
                }
                c.wild.insert(name.clone());
                c.files.push(name);
            }
        }
        c.gets.retain(|file, _| !whole.contains(file));
        true
    }
}

/// Whether something in a text up to some place may not run, or run more than once. Each place has to lie behind the one before.
struct Branches<'a> {
    text: &'a str,
    at: usize,
    found: bool,
}

impl Branches<'_> {
    fn before(&mut self, to: usize) -> bool {
        const WORDS: &[&str] = &["if", "then", "else", "elif", "do", "case", "while", "until", "for", "foreach"];
        let part = &self.text[self.at..to];
        self.found = self.found || part.contains(['&', '|', '(', '{']) || part.split(|c| !is_name(c)).any(|w| WORDS.contains(&w));
        self.at = to;
        self.found
    }
}

/// The name of the variable that a text begins with, as Bash, PowerShell and cmd write it, and how long all of it is.
fn variable(text: &str) -> Option<(&str, usize)> {
    if let Some(rest) = text.strip_prefix('%') {
        let name = name_at(rest)?;
        return rest[name.len()..].starts_with('%').then_some((name, name.len() + 2));
    }
    let rest = text.strip_prefix('$')?;
    let open = usize::from(rest.starts_with('{'));
    let env = if rest[open..].get(..4).is_some_and(|e| e.eq_ignore_ascii_case("env:")) { 4 } else { 0 };
    let name = name_at(&rest[open + env..])?;
    let long = 1 + open + env + name.len();
    if open == 0 {
        return Some((name, long));
    }
    // What stands behind the name there, as in `${D%/}`, changes little.
    let end = text[long..].find('}')?;
    (!text[long..long + end].contains(['$', '`', '\n'])).then_some((name, long + end + 1))
}

/// The usual name of a file on a drive of this computer that is named as Windows names those of others, or devices, such as
/// `\\localhost\c$\a`.
fn on_drive(path: &str) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let path = path.replace('\\', "/");
    let rest = path.strip_prefix("//")?;
    let is_drive = |t: &str| t.as_bytes().get(1) == Some(&b':') && t.as_bytes()[0].is_ascii_alphabetic();
    let device = rest.strip_prefix("?/").or(rest.strip_prefix("./"));
    if let Some(rest) = device.filter(|r| is_drive(r)) {
        return Some(rest.into());
    }
    let rest = match device {
        Some(d) => d.get(..4).filter(|u| u.eq_ignore_ascii_case("unc/")).map(|_| &d[4..])?,
        None => rest,
    };
    let (host, rest) = rest.split_once('/')?;
    let (share, rest) = rest.split_once('/').unwrap_or((rest, ""));
    if let Some(drive) = share.strip_suffix('$').filter(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic()) {
        return Some(format!("{drive}:/{rest}"));
    }
    let here = is_here(&host.to_lowercase()) || std::env::var("COMPUTERNAME").is_ok_and(|n| n.eq_ignore_ascii_case(host));
    // A share mostly has the name of its folder, as `Users` does.
    let home = std::env::home_dir()?;
    let drive = home.to_str().filter(|h| here && is_drive(h))?[..2].to_string();
    Some(format!("{drive}/{share}/{rest}"))
}

/// Without the options of cmd and its commands, such as the `/c` in `cmd /c del a`, which Git Bash would take for a drive.
pub(super) fn without_switches(words: &mut Vec<Token>) {
    const OF_CMD: &[&str] = &["del", "erase", "rd", "rmdir", "copy", "move", "ren", "rename", "xcopy", "robocopy", "mklink", "dir", "type", "start", "call"];
    let name = |t: &Token| program(&t.text).to_lowercase();
    let switch = |t: &Token| !t.file && t.text.strip_prefix('/').is_some_and(|o| o.len() == 1 && o.as_bytes()[0].is_ascii_alphabetic());
    let Some(cmd) = words.iter().position(|t| !t.file && name(t) == "cmd") else { return };
    // `cmd //c` is how Git Bash hands it on.
    let begins = |t: &Token| switch(t) || (t.text.starts_with("//") && t.text.len() == 3);
    let end = cmd + 1 + words[cmd + 1..].iter().take_while(|t| begins(t)).count();
    let all = words.get(end).is_some_and(|t| OF_CMD.contains(&name(t).as_str()));
    let mut at = 0;
    words.retain(|t| {
        at += 1;
        let is_begin = at - 1 > cmd && at - 1 < end;
        !(is_begin || (all && at > end && switch(t)))
    });
}

/// Programs that change the files that they are given, and no others.
const ONLY_THESE: &[&str] = &[
    "chmod", "chown", "chgrp", "rm", "rmdir", "unlink", "mv", "cp", "sed", "touch", "truncate", "gzip", "gunzip", "bzip2", "xz", "zstd", "dos2unix", "unix2dos", "strip",
    "rustfmt", "gofmt", "clang-format", "black", "prettier",
];

/// For a find that hands what it finds on or deletes it: the folders where it looks, by their number among its words, and the names that
/// it looks for. `None` if it may find others.
pub(super) fn sought(words: &[String]) -> Option<(std::ops::Range<usize>, Vec<String>)> {
    let find = words.iter().position(|w| program(w) == "find")?;
    let is_test = |w: &String| w.starts_with(['-', '(', ')', '!']);
    let from = find + 1;
    let to = from + words[from..].iter().position(is_test)?;
    // Only what stands before it says for which files something is done.
    let acts = |w: &String| ["-exec", "-ok", "-delete", "-fprint", "-fls"].iter().any(|a| w.starts_with(a));
    let is_or = |w: &String| matches!(w.as_str(), "-o" | "-or");
    // Without any of these, it hands on what it finds through a pipe, if at all.
    let (tests, act) = words[to..].split_at(words[to..].iter().position(acts).unwrap_or(words.len() - to));
    if from == to || tests.iter().any(|w| matches!(w.as_str(), "!" | "-not" | ",") || w.contains(['$', '`'])) || act.iter().any(|w| is_or(w) || w == ",") {
        return None;
    }
    // A program that runs others could change anything, and so could one that gets another path made from the name.
    let runs = act.windows(2).filter(|w| w[0].starts_with("-exec") || w[0].starts_with("-ok"));
    if runs.into_iter().any(|w| !ONLY_THESE.contains(&program(&w[1]))) || act.iter().any(|w| w.contains(['*', '\u{fffc}']) && w.contains(['/', '\\', ' '])) {
        return None;
    }
    // Without brackets, only the last of several ways to be found leads to what is done.
    let last = tests.iter().rposition(is_or).filter(|_| !tests.iter().any(|w| w.ends_with('('))).map_or(0, |at| at + 1);
    let mut names = vec![];
    // Each way has to go by a name.
    for way in tests[last..].split(is_or) {
        names.push(way.windows(2).find(|w| matches!(w[0].as_str(), "-name" | "-iname")).map(|w| w[1].clone())?);
    }
    Some((from..to, names))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inner(text: &str) -> Vec<String> {
        let mut scan = Scan { text, escape: '\\', found: vec![], too_deep: false };
        scan.walk(0, false, 0);
        scan.found
    }

    #[test]
    fn commands_in_quotes_and_texts_are_found_and_others_are_not() {
        assert_eq!(inner("echo \"$(cp a b)\""), ["cp a b"]);
        assert_eq!(inner("echo \"a `cp a b` $(cp \"c d\" e)\""), ["cp a b", "cp \"c d\" e"]);
        assert_eq!(inner("echo \"$(echo \"$(rm a)\")\""), ["rm a", "echo \"$(rm a)\""]);
        assert_eq!(inner("cat <<E\nit's $(rm a)\nE\necho \"$(rm b)\""), ["rm a", "rm b"]);
        assert_eq!(inner("# don't\necho \"$(rm a)\""), ["rm a"]);
        for none in ["echo '$(rm a)'", "echo \"\\$(rm a)\"", "echo \"$((1 + 2))\"", "cat <<'E'\n$(rm a)\nE\n", "git commit -m \"Use \\`rm\\`\"", "rm a"] {
            assert!(inner(none).is_empty(), "{none}: {:?}", inner(none));
        }
        // A message holds brackets and quotes as people write them.
        let message = "git commit -m \"$(cat <<'EOF'\nDon't:\n1) rm a\nEOF\n)\" && ls";
        assert_eq!(inner(message), ["cat <<'EOF'\nDon't:\n1) rm a\nEOF\n"]);
        let deep = "\"$(".repeat(100_000);
        let mut scan = Scan { text: &deep, escape: '\\', found: vec![], too_deep: false };
        scan.walk(0, false, 0);
        assert!(scan.too_deep);
    }

    #[test]
    fn a_variable_stands_for_what_the_command_gives_it() {
        let filled = |command: &str, word: &str| {
            let v = Values::of(&[command.to_string()]);
            let mut all: Vec<String> = v.filled(&v.marked(word), &mut 1000).unwrap().into_iter().map(|(w, _)| w).collect();
            all.sort();
            all
        };
        for (command, word) in [
            ("D=/a/b; x", "$D/c"), ("export D='/a/b'", "${D}/c"), ("D=/a/b/", "${D%/}c"), ("E=/a; D=$E/b", "$D/c"), ("$D = '/a/b'; x", "$D/c"),
            ("set D=/a/b& x", "%D%/c"), ("$env:D='/a/b'", "$env:D/c"), ("$d='/a/b'", "$D/c"),
        ] {
            assert_eq!(filled(command, word), ["/a/b/c"], "{command}");
        }
        assert_eq!(filled("for f in /a '/b c'; do x; done", "$f"), ["/a", "/b c"]);
        assert_eq!(filled("foreach ($f in /a,/b) { x }", "$f"), ["/a", "/b"]);
        assert_eq!(filled("D=$(realpath /a)", "$D/c"), ["$/c", "/a/c", "realpath/c"]);
        assert!(filled("echo /a | while read f; do x; done", "$f").contains(&"/a".into()));
        // One that nothing is said about stays, and one that is made from itself comes to an end.
        assert_eq!(filled("ls", "$NOT_SET_ANYWHERE/c"), ["$NOT_SET_ANYWHERE/c"]);
        assert!(filled("D=$D/x", "$D/c").is_empty());
    }

    #[test]
    fn the_home_folder_is_known_by_the_name_of_its_user() {
        let own = std::env::home_dir().unwrap().file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!(tildes(&format!("rm ~{own}/a ~/b ~+/c ~-/d PROGRA~1")), "rm ~/a ~/b ./c ./d PROGRA~1");
        assert_eq!(tildes(&format!("rm ~{own}x/a")), format!("rm ~{own}x/a"));
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_is_known_by_its_share() {
        for path in [r"\\localhost\c$\a\b", "//127.0.0.1/c$/a/b", r"\\?\c:\a\b", r"\\.\c:\a\b", r"\\?\UNC\localhost\c$\a\b"] {
            assert_eq!(on_drive(path).as_deref(), Some("c:/a/b"), "{path}");
        }
        assert!(on_drive(r"\\localhost\Users\me").unwrap().ends_with(":/Users/me"));
        assert_eq!((on_drive("c:/a"), on_drive("/a"), on_drive("//server/data/a")), (None, None, None));
    }

    #[test]
    fn a_find_only_counts_for_the_names_that_it_looks_for() {
        let names = |c: &str| sought(&c.split(' ').map(String::from).collect::<Vec<_>>());
        assert_eq!(names("find . -name *.sh -exec chmod +x * ;"), Some((1..2, vec!["*.sh".into()])));
        assert_eq!(names("sudo find a b ( -name *.a -o -iname *.b ) -type f -delete"), Some((2..4, vec!["*.a".into(), "*.b".into()])));
        assert_eq!(names("find . -path ./x -prune -o -name *.a -exec rm * +"), Some((1..2, vec!["*.a".into()])));
        for any in [
            "find . -name *.a -exec sh -c x ;", "find . -name *.a -exec rm */../b ;", "find . -name *.a -exec chmod 1 * ; -o -name *.b -delete",
            "find . -exec rm * ;", "find . -delete -name *.a", "find . ! -name *.a -delete", "find . -name *.a -o -type f -delete", "find -name *.a -delete", "find . -name $X -delete",
        ] {
            assert_eq!(names(any), None, "{any}");
        }
    }
}
