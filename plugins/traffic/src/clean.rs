//! Takes keys, cookies and passwords out of an exchange before anything of it is saved.
//!
//! What is secret is known by the name beside it: of a header, of a field in an address, a form, JSON, XML or a page, and of anything
//! that looks like `name=value` or `name: value`. What was found is then taken out of the whole exchange, and of those that follow,
//! since servers repeat things. At the end, the harness's own hiding goes over it. If in doubt, more goes than has to. All else stays as
//! it was, to the byte.
//!
//! What it can't find: a secret with no name beside it and no known form, such as in a sentence, in the columns of a table, or packed in
//! base64 under a name that says nothing.

use crate::proxy::{Outcome, Passed};
use aho_corasick::{AhoCorasick, MatchKind};
use base64::prelude::{Engine, BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD};
use flate2::read::{DeflateDecoder, MultiGzDecoder, ZlibDecoder};
use misan_harness::env::named_like_a_key;
use misan_harness::wire::{Half, MOST};
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::Value;
use serde::de::IgnoredAny;
use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::io::Read;
use url::form_urlencoded::byte_serialize;

/// What stands where a secret was.
pub const HIDDEN: &str = "[hidden]";
/// How many secrets are remembered for the exchanges that follow.
const REMEMBERED: usize = 500;
/// The longest secret that is looked for elsewhere too, and how many bytes all of one exchange may have. With more, no body is kept.
const LONGEST: usize = 4096;
const ALL: usize = 2 << 20;
/// Texts in texts in texts. Deeper than this, nobody needs it and it goes as a whole.
const DEEP: usize = 8;
/// Only in lines longer than this, a value without quotes ends before the line does, since a whole page can be one line.
const LONG_LINE: usize = 1000;
/// How far to look back in a line for what stands before a name.
const BACK: usize = 300;
/// The words before a key that only say how it is used.
const SCHEMES: [&str; 8] = ["basic", "bearer", "digest", "negotiate", "token", "apikey", "api-key", "key"];

/// A body without secrets, or why there is none.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Text(String),
    Not(&'static str),
}

const NONE: &str = "There was none.";
const NOT_READ: &str = "It could not be read, or was too long.";
const BROKE: &str = "It broke off.";
const NO_TEXT: &str = "It is no text.";
const LONG: &str = "It is too long once it is unpacked.";
const TOO_MANY: &str = "There were too many secrets in it.";
const PACKED: &str = "It is packed in a way that can't be read here.";

/// Why there is no body, as it was saved.
pub(crate) fn reason(saved: &str) -> &'static str {
    [NONE, BROKE, NO_TEXT, LONG, PACKED, TOO_MANY].into_iter().find(|r| *r == saved).unwrap_or(NOT_READ)
}

/// One direction without secrets.
#[derive(Clone, Debug)]
pub struct Side {
    pub headers: Vec<(String, String)>,
    pub body: Body,
    /// The bytes that went over the line.
    pub size: u64,
}

/// An exchange without secrets.
#[derive(Clone, Debug)]
pub struct Clean {
    pub method: String,
    pub address: String,
    pub outcome: Outcome,
    pub sent: Side,
    pub got: Side,
}

/// Cleans one exchange after the other, and remembers what it found.
#[derive(Default)]
pub struct Cleaner {
    before: VecDeque<String>,
}

/// The secrets of one exchange.
#[derive(Default)]
struct Found(HashSet<String>);

impl Found {
    fn add(&mut self, value: &str) {
        let value = value.trim();
        // Short ones and plain words would take other text with them. Where they stand by their name, they are gone in any case.
        let is_word = value.chars().all(|c| c.is_ascii_lowercase());
        let is_number = value.chars().all(|c| c.is_ascii_digit());
        // What is longer is no password, but the rest of a text that never ended. It is gone where it stood.
        if value != HIDDEN && value.len() <= LONGEST && value.len() >= if is_word { 8 } else if is_number { 6 } else { 4 } {
            self.0.insert(value.into());
        }
    }

    /// Some services take a key as the name.
    fn add_name(&mut self, name: &str) {
        if like_a_secret(name) {
            self.add(name);
        }
    }

    /// What such a header says: `Basic` with a name and a password, `Bearer` with a key, or one or more cookies.
    fn add_header(&mut self, name: &str, value: &str) {
        if name.contains("cookie") {
            for one in value.split(if name.starts_with("set-") { '\n' } else { ';' }) {
                let value = one.split(';').next().and_then(|c| c.split_once('=')).map_or("", |(_, v)| v.trim().trim_matches('"'));
                self.add(value);
                self.add(&decoded(value));
            }
            return;
        }
        self.add(value);
        let Some((how, key)) = value.trim().split_once(' ') else { return };
        self.add(key);
        if how.eq_ignore_ascii_case("basic") {
            let plain = BASE64_STANDARD.decode(key.trim()).unwrap_or_default();
            let plain = String::from_utf8_lossy(&plain);
            if let Some((name, password)) = plain.split_once(':') {
                self.add(password);
                self.add_name(name);
            }
        }
    }
}

/// Whether a word looks made up by a machine, or like a good password.
fn like_a_secret(word: &str) -> bool {
    word.len() >= 8 && word.contains(|c: char| c.is_ascii_digit()) && word.contains(|c: char| c.is_alphabetic())
}

/// Whether it is no name with a version, no date and no word that somebody writes.
fn made_up(word: &str) -> bool {
    let has = |f: fn(char) -> bool| word.contains(f);
    word.len() >= 16 && !word.contains([':', '/', '.']) && has(|c| c.is_ascii_digit()) && has(|c| c.is_alphabetic())
        && (word.len() >= 24 || has(|c| c.is_lowercase()) && has(|c| c.is_uppercase()) || !has(|c| !c.is_ascii_hexdigit()))
}

/// Headings such as `Authentication` and `API keys`, which are about secrets and name none.
fn is_topic(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    name.ends_with('s') && !name.ends_with("ss") || ["auth", "session", "cookie", "signature"].iter().any(|t| name.contains(t))
}

fn decoded(text: &str) -> Cow<'_, str> {
    percent_decode_str(text).decode_utf8_lossy()
}

/// The words of a name: `X-Api-Key`, `accessToken` and `user[pass_word]` have several.
fn words(name: &str) -> Vec<String> {
    let (mut all, mut last) = (vec![String::new()], ' ');
    for c in name.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && last.is_lowercase()) {
            all.push(String::new());
        }
        if let (true, Some(word)) = (c.is_alphanumeric(), all.last_mut()) {
            word.extend(c.to_lowercase());
        }
        last = c;
    }
    all.retain(|w| !w.is_empty());
    all
}

/// Whether what has this name is a secret.
pub fn names_a_secret(name: &str) -> bool {
    // Nearly all words of a text end here.
    const PARTS: [&str; 25] = [
        "key", "tok", "secr", "pass", "pwd", "pw", "cred", "pat", "auth", "cook", "ses", "sid", "jwt", "otp", "mfa", "pin", "srf", "sig", "asser",
        "bearer", "saml", "code", "verif", "dpop", "kennw",
    ];
    const WORDS: [&str; 25] = [
        "auth", "authorization", "authentication", "bearer", "cookie", "pwd", "pw", "passcode", "session", "sid", "jwt", "otp", "totp", "mfa", "pin",
        "csrf", "xsrf", "signature", "sig", "assertion", "dpop", "samlresponse", "sessid", "verifier", "pass",
    ];
    const ENDS: [&str; 15] = [
        "token", "secret", "password", "passwd", "passphrase", "apikey", "cookie", "sessionid", "sessid", "authorization", "credential", "passwort",
        "kennwort", "pwd", "key",
    ];
    const NOT: [&str; 7] = ["monkey", "turkey", "donkey", "hockey", "jockey", "whiskey", "lackey"];
    // What a code has to be of, since most are of an error or a country.
    const CODES: [&str; 11] =
        ["auth", "authorization", "authentication", "device", "recovery", "backup", "verification", "security", "access", "login", "invite"];
    if name.len() > 200 {
        return false;
    }
    let name = decoded(name);
    let lower = name.to_lowercase();
    if !PARTS.iter().any(|p| lower.contains(p)) {
        return false;
    }
    // `pass1`, `tokens` and `accessToken2` are meant too.
    let plain = |w: &str| {
        let w = w.trim_end_matches(|c: char| c.is_ascii_digit());
        w.strip_suffix('s').filter(|_| !w.ends_with("ss")).unwrap_or(w).to_string()
    };
    let words: Vec<_> = words(&name).iter().map(|w| plain(w)).filter(|w| !w.is_empty()).collect();
    let whole = words.concat();
    if words.first().is_some_and(|w| w == "max") {
        return false;
    }
    ["password", "passwd", "secret"].iter().any(|p| whole.contains(p))
        || (ENDS.iter().any(|e| whole.ends_with(e)) && !NOT.iter().any(|n| whole.ends_with(n)))
        || whole.ends_with("userpass")
        || words.iter().any(|w| WORDS.contains(&w.as_str()))
        || words.windows(2).any(|w| CODES.contains(&w[0].as_str()) && w[1] == "code")
        || named_like_a_key(&words.join("_"))
}

impl Cleaner {
    /// `hide` is the harness's own hiding. It goes over each text last.
    pub fn clean(&mut self, p: Passed, hide: &dyn Fn(String) -> String) -> Clean {
        let mut found = Found::default();
        let address = address(&p.address, &mut found, 0);
        let mut sent = side(p.sent, &mut found);
        let mut got = side(p.got, &mut found);
        if found.0.iter().map(String::len).sum::<usize>() > ALL {
            for side in [&mut sent, &mut got] {
                // Headers could repeat one of them.
                side.headers.iter_mut().for_each(|(_, v)| *v = HIDDEN.into());
                side.body = Body::Not(TOO_MANY);
            }
            found.0.clear();
        }
        let last = Last::new(&found, &self.before);
        let end = |text: &mut String| *text = hide(last.over(std::mem::take(text)));
        for side in [&mut sent, &mut got] {
            side.headers.iter_mut().for_each(|(name, value)| {
                end(name);
                end(value);
            });
            if let Body::Text(text) = &mut side.body {
                end(text);
            }
        }
        let known: HashSet<String> = self.before.iter().cloned().collect();
        for new in found.0 {
            // Those of before are only known if they can't be a part of other text, or a server could blank words with a cookie.
            if (like_a_secret(&new) || new.len() >= 20) && !known.contains(&new) {
                self.before.push_back(new);
            }
        }
        while self.before.len() > REMEMBERED {
            self.before.pop_front();
        }
        let (mut address, mut method) = (address, p.method);
        end(&mut address);
        end(&mut method);
        let outcome = match p.outcome {
            Outcome::Read => Outcome::Read,
            Outcome::Answered => Outcome::Answered,
            Outcome::Unreadable(why) => Outcome::Unreadable(hide(last.over(why))),
            Outcome::Refused(why) => Outcome::Refused(hide(last.over(why))),
            Outcome::Failed(why) => Outcome::Failed(hide(last.over(why))),
        };
        Clean { method, address, outcome, sent, got }
    }
}

/// Takes what was found out of a text, in each form that it can have there. In one pass, since there can be thousands.
struct Last(Option<AhoCorasick>);

impl Last {
    fn new(found: &Found, before: &VecDeque<String>) -> Last {
        let mut all = HashSet::new();
        for value in found.0.iter().chain(before) {
            let json = Value::from(value.as_str()).to_string();
            let html = value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
            let percent = utf8_percent_encode(value, NON_ALPHANUMERIC).to_string();
            let form: String = byte_serialize(value.as_bytes()).collect();
            // As browsers write it in an address.
            let kept = [("%2D", "-"), ("%5F", "_"), ("%2E", "."), ("%7E", "~"), ("%21", "!"), ("%27", "'"), ("%28", "("), ("%29", ")"), ("%2A", "*")];
            let script = kept.iter().fold(percent.clone(), |t, (from, to)| t.replace(from, to));
            for t in [&percent, &form, &script] {
                if let Some(small) = with_small_escapes(t) {
                    all.insert(small);
                }
            }
            let base64 = [BASE64_STANDARD.encode(value), BASE64_URL_SAFE_NO_PAD.encode(value)];
            all.extend([json[1..json.len() - 1].to_string(), html, percent, form, script, value.clone()].into_iter().chain(base64));
        }
        all.retain(|v| !v.is_empty());
        let find = (!all.is_empty()).then(|| AhoCorasick::builder().match_kind(MatchKind::LeftmostLongest).build(all));
        Last(find.and_then(Result::ok))
    }

    fn over(&self, text: String) -> String {
        match &self.0 {
            Some(find) if find.is_match(&text) => {
                let (mut out, mut done) = (String::with_capacity(text.len()), 0);
                for m in find.find_iter(&text) {
                    out += &text[done..m.start()];
                    out += HIDDEN;
                    done = m.end();
                }
                out + &text[done..]
            }
            _ => text,
        }
    }
}

/// `%2f` for `%2F`.
fn with_small_escapes(t: &str) -> Option<String> {
    let mut left = 0;
    let small = |c: char| {
        left = if c == '%' { 2 } else { i32::max(left - 1, -1) };
        if left >= 0 && c != '%' { c.to_ascii_lowercase() } else { c }
    };
    t.contains('%').then(|| t.chars().map(small).collect())
}

fn side(h: Half, found: &mut Found) -> Side {
    let mut headers = vec![];
    for (name, value) in &h.headers {
        let value = String::from_utf8_lossy(value.as_bytes());
        if names_a_secret(name.as_str()) || value_opens(&value) {
            found.add_header(name.as_str(), &value);
            headers.push((name.to_string(), HIDDEN.to_string()));
        } else {
            headers.push((name.to_string(), if name == "location" || name == "referer" { address(&value, found, 0) } else { text(&value, found, 0) }));
        }
    }
    let header = |name: &str| h.headers.get_all(name).iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join(",").to_lowercase();
    let body = match h.body {
        _ if h.size == 0 => Body::Not(NONE),
        None => Body::Not(NOT_READ),
        Some(_) if !h.whole => Body::Not(BROKE),
        Some(b) => match unpacked(b, &header("content-encoding")) {
            Ok(b) => match String::from_utf8(b) {
                // What has such signs is no text, though it can hold one.
                Ok(t) if !t.contains(|c: char| c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\x0c' | '\x1b')) => {
                    Body::Text(body(t.trim_start_matches('\u{feff}'), &header("content-type"), found))
                }
                _ => Body::Not(NO_TEXT),
            },
            Err(why) => Body::Not(why),
        },
    };
    Side { headers, body, size: h.size }
}

/// A header with any name can say how somebody is let in.
fn value_opens(value: &str) -> bool {
    let words: Vec<_> = value.split_whitespace().take(3).collect();
    let is_scheme = |w: &str| SCHEMES.iter().any(|s| w.eq_ignore_ascii_case(s));
    words.len() > 1 && is_scheme(words[0]) && !value.contains("realm=") && (words.len() == 2 || words[0].eq_ignore_ascii_case("digest"))
}

fn unpacked(mut body: Vec<u8>, encodings: &str) -> Result<Vec<u8>, &'static str> {
    fn all(from: impl Read) -> Result<Vec<u8>, &'static str> {
        let mut to = vec![];
        from.take(MOST as u64 + 1).read_to_end(&mut to).map_err(|_| PACKED)?;
        if to.len() > MOST { Err(LONG) } else { Ok(to) }
    }
    // The last one was put on last.
    for how in encodings.rsplit(',').map(str::trim) {
        body = match how {
            "" | "identity" => body,
            "gzip" | "x-gzip" => all(MultiGzDecoder::new(&body[..]))?,
            "deflate" => match all(ZlibDecoder::new(&body[..])) {
                Err(PACKED) => all(DeflateDecoder::new(&body[..]))?,
                done => done?,
            },
            _ => return Err(PACKED),
        };
    }
    Ok(body)
}

/// The mark between the parts of a form with files.
fn boundary<'a>(t: &'a str, kind: &str) -> Option<&'a str> {
    if !t.contains("ontent-") && !t.contains("CONTENT-") {
        return None;
    }
    let mut lines = t.lines().map(str::trim_end).take(1000).peekable();
    while let Some(line) = lines.next() {
        let is_head = lines.peek().is_some_and(|l| l.get(..8).is_some_and(|l| l.eq_ignore_ascii_case("content-")));
        // The header has it too, in small letters here.
        if line.len() > 2 && line.starts_with("--") && (is_head || kind.contains(&format!("boundary={}", line[2..].to_lowercase()))) {
            return Some(line);
        }
    }
    None
}

fn body(t: &str, kind: &str, found: &mut Found) -> String {
    if let Some(mark) = boundary(t, kind) {
        return t.split(mark).map(|p| part(p, found)).collect::<Vec<_>>().join(mark);
    }
    // Curl calls anything a form, also JSON.
    if kind.contains("x-www-form-urlencoded") && t.contains('=') && !is_json(t) {
        return form(t, found, 0, false);
    }
    text(t, found, 0)
}

/// One part of a form with files. It says its name in a line above.
fn part(part: &str, found: &mut Found) -> String {
    let gap = [("\r\n\r\n", 4), ("\n\n", 2)].iter().filter_map(|(g, n)| Some((part.find(g)?, *n))).min();
    let Some((head, rest)) = gap.map(|(at, n)| part.split_at(at + n)) else { return scan(part, found, 0) };
    let has_name = head.split([';', '\n']).filter_map(|p| p.trim().split_once('=')).any(|(n, v)| {
        n.trim().to_lowercase().starts_with("name") && names_a_secret(v.trim().trim_matches('"'))
    });
    let content = rest.trim_end_matches(['\r', '\n']);
    let end = &rest[content.len()..];
    if has_name && !content.is_empty() {
        found.add(content);
        return format!("{head}{HIDDEN}{end}");
    }
    format!("{}{}{end}", scan(head, found, 0), text(content, found, 0))
}

fn is_json(t: &str) -> bool {
    !too_deep(t) && t.trim_start().starts_with(['{', '[', '"']) && serde_json::from_str::<IgnoredAny>(t.trim()).is_ok()
}

/// Deeper than serde_json reads a `Value`.
fn too_deep(t: &str) -> bool {
    let (mut deep, mut quoted, mut escaped) = (0_usize, false, false);
    t.bytes().any(|b| {
        match b {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'{' | b'[' if !quoted => deep += 1,
            b'}' | b']' if !quoted => deep = deep.saturating_sub(1),
            _ => {}
        }
        deep > 127
    })
}

/// Whether it is `a=1&b=2`, also with signs in it that should have been escaped.
fn is_form(t: &str) -> bool {
    let is_name = |n: &str| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || "_-.[]%$+*~@".contains(c));
    !t.contains('\n') && t.contains('=') && t.split('&').all(|p| p.split_once('=').is_some_and(|(n, _)| is_name(n)))
}

/// Cleans a text of any kind.
fn text(t: &str, found: &mut Found, depth: usize) -> String {
    if depth > DEEP {
        return HIDDEN.into();
    }
    if is_json(t) {
        return json(t, found, depth);
    }
    let short = t.trim();
    let is_one = !short.is_empty() && !short.contains(|c: char| c.is_whitespace() || "<>\"'{}".contains(c));
    if (is_one || short.contains('&')) && is_form(short) {
        let from = t.len() - t.trim_start().len();
        return format!("{}{}{}", &t[..from], form(short, found, depth, false), &t[from + short.len()..]);
    }
    // Each line can be JSON by itself, also with a word before it.
    let scanned = scan(&tags(t, found, 0), found, depth);
    let line = |line: &str, found: &mut Found| {
        let at = line.find(['{', '[']).filter(|at| is_json(&line[*at..]))?;
        Some(format!("{}{}", &line[..at], json(&line[at..], found, depth)))
    };
    scanned.split_inclusive('\n').map(|l| line(l, found).unwrap_or_else(|| l.into())).collect()
}

/// A part of a text in JSON, and where it stands.
struct Node {
    from: usize,
    to: usize,
    kind: Kind,
}

enum Kind {
    Text(String),
    Number,
    /// `true`, `false` and `null`.
    Word,
    List(Vec<Node>),
    Fields(Vec<(Node, Node)>),
}

impl Node {
    /// Reads what begins here, in a text that is known to be right.
    fn read(t: &str, at: &mut usize) -> Node {
        let skip = |at: &mut usize| *at += t[*at..].find(|c: char| !(c.is_ascii_whitespace() || matches!(c, ',' | ':'))).unwrap_or(t.len() - *at);
        let ends = |at: &mut usize, end: char| {
            skip(at);
            let ends = t[*at..].starts_with(end) || *at >= t.len();
            *at += usize::from(ends && *at < t.len());
            ends
        };
        skip(at);
        let from = *at;
        let kind = match t[from..].chars().next() {
            Some('{') => {
                *at += 1;
                let mut all = vec![];
                while !ends(at, '}') {
                    all.push((Node::read(t, at), Node::read(t, at)));
                }
                Kind::Fields(all)
            }
            Some('[') => {
                *at += 1;
                let mut all = vec![];
                while !ends(at, ']') {
                    all.push(Node::read(t, at));
                }
                Kind::List(all)
            }
            Some('"') => {
                let mut escaped = false;
                let end = t[from + 1..].bytes().position(|b| {
                    let is_end = b == b'"' && !escaped;
                    escaped = b == b'\\' && !escaped;
                    is_end
                });
                *at = end.map_or(t.len(), |n| from + n + 2);
                Kind::Text(serde_json::from_str(&t[from..*at]).unwrap_or_default())
            }
            _ => {
                *at += t[from..].find(|c: char| c.is_ascii_whitespace() || ",:]}".contains(c)).unwrap_or(t.len() - from).max(1).min(t.len() - from);
                if t[from..].starts_with(['t', 'f', 'n']) { Kind::Word } else { Kind::Number }
            }
        };
        Node { from, to: *at, kind }
    }

    fn text(&self) -> Option<&str> {
        if let Kind::Text(t) = &self.kind { Some(t) } else { None }
    }
}

/// What goes out of a text, and what stands there then.
type Cuts = Vec<(usize, usize, String)>;

fn cut_out(t: &str, cuts: Cuts) -> String {
    let (mut out, mut done) = (String::with_capacity(t.len()), 0);
    for (from, to, new) in cuts {
        out += &t[done..from];
        out += &new;
        done = to;
    }
    out + &t[done..]
}

fn json(t: &str, found: &mut Found, depth: usize) -> String {
    let mut cuts = vec![];
    look(t, &Node::read(t, &mut 0), found, depth, &mut cuts);
    cut_out(t, cuts)
}

fn look(t: &str, n: &Node, found: &mut Found, depth: usize, cuts: &mut Cuts) {
    match &n.kind {
        Kind::Text(old) => {
            let new = text(old, found, depth + 1);
            if new != *old {
                cuts.push((n.from, n.to, Value::from(new).to_string()));
            }
        }
        Kind::List(all) => {
            // A name can stand before its value.
            let mut is_secret = false;
            for v in all {
                if is_secret { hide(t, v, found, cuts) } else { look(t, v, found, depth, cuts) }
                is_secret = !is_secret && v.text().is_some_and(|n| n.len() < 60 && names_a_secret(n));
            }
        }
        Kind::Fields(all) => {
            // Or in a field of its own.
            let names = ["name", "key", "id", "field", "header", "param", "label", "type", "k", "n"];
            let is_name = |k: &str| names.contains(&k.to_lowercase().as_str());
            let is_secret = all.iter().any(|(k, v)| k.text().is_some_and(is_name) && v.text().is_some_and(names_a_secret));
            let has = |names: &[&str]| all.iter().any(|(k, _)| k.text().is_some_and(|k| names.contains(&k)));
            let (is_sign_in, may_be) = (has(&["grant_type"]), has(&["redirect_uri", "client_id"]));
            for (key, v) in all {
                let k = key.text().unwrap_or_default();
                let is_value = ["value", "values", "val", "v", "content", "data", "text", "string", "default"].iter().any(|n| k.to_lowercase().ends_with(n));
                look(t, key, found, depth, cuts);
                // How many tokens a model took is no secret.
                if matches!(v.kind, Kind::Number) && k.to_lowercase().ends_with("tokens") {
                    continue;
                }
                if (names_a_secret(k) && !(is_secret && is_name(k) && v.text().is_some_and(names_a_secret))) || (is_secret && is_value) || (k == "code" && (is_sign_in || (may_be && v.text().is_some_and(is_once)))) {
                    hide(t, v, found, cuts);
                } else {
                    look(t, v, found, depth, cuts);
                }
            }
        }
        _ => {}
    }
}

/// Whether it can be the code of a sign-in, and no error or country.
fn is_once(code: &str) -> bool {
    code.len() >= 8 || (code.len() >= 5 && code.contains(|c: char| c.is_ascii_digit()))
}

/// All that is in it.
fn hide(t: &str, n: &Node, found: &mut Found, cuts: &mut Cuts) {
    match &n.kind {
        Kind::Text(old) if old.is_empty() => {}
        Kind::Text(old) => {
            found.add(old);
            found.add_header("", old);
            cuts.push((n.from, n.to, format!("\"{HIDDEN}\"")));
        }
        Kind::Number => {
            found.add(&t[n.from..n.to]);
            cuts.push((n.from, n.to, format!("\"{HIDDEN}\"")));
        }
        Kind::Word => {}
        Kind::List(all) => all.iter().for_each(|v| hide(t, v, found, cuts)),
        Kind::Fields(all) => {
            for (k, v) in all {
                // Tokens can be the names, with what they are for as the values.
                if k.text().is_some_and(like_a_secret) {
                    hide(t, k, found, cuts);
                }
                hide(t, v, found, cuts);
            }
        }
    }
}

/// Of an address, also of one without its host. All that is no secret stays as it was written.
fn address(t: &str, found: &mut Found, depth: usize) -> String {
    let (scheme, rest) = t.split_once("://").map_or(("", t), |(s, r)| (&t[..s.len() + 3], r));
    let (rest, fragment) = rest.split_once('#').map_or((rest, None), |(r, f)| (r, Some(f)));
    let (rest, query) = rest.split_once('?').map_or((rest, None), |(r, q)| (r, Some(q)));
    let mut all = String::from(scheme);
    let mut path = rest;
    if !scheme.is_empty() {
        // A password in the address of a database can have a slash in it. In other addresses, what follows a slash is the path.
        let is_web = ["http://", "https://"].iter().any(|s| scheme.eq_ignore_ascii_case(s));
        let end = rest.find(['/', '\\']).filter(|_| is_web).unwrap_or(rest.len());
        let mut host = 0;
        if let Some(at) = rest[..end].rfind('@') {
            let who = &rest[..at];
            match who.split_once(':') {
                Some((name, password)) => {
                    found.add(&decoded(password));
                    found.add_name(&decoded(name));
                }
                None => found.add(&decoded(who)),
            }
            all += &format!("{HIDDEN}@");
            host = at + 1;
        }
        let end = rest[host..].find(['/', '\\']).map_or(rest.len(), |n| host + n);
        all += &rest[host..end];
        path = &rest[end..];
    }
    // Links to set a new password have the key for it behind that word.
    let mut opens = false;
    let segment = |s: &str, found: &mut Found| {
        if opens && like_a_secret(s) {
            found.add(&decoded(s));
            return HIDDEN.into();
        }
        opens |= names_a_secret(s);
        scan(s, found, depth)
    };
    let mut segment = segment;
    all += &path.split('/').map(|s| segment(s, found)).collect::<Vec<_>>().join("/");
    query.into_iter().for_each(|q| all += &format!("?{}", form(q, found, depth, true)));
    fragment.into_iter().for_each(|f| all += &format!("#{}", form(f, found, depth, true)));
    all
}

/// `a=1&b=2`, as in an address or a form.
fn form(t: &str, found: &mut Found, depth: usize, is_address: bool) -> String {
    let is_sign_in = t.contains("grant_type=");
    // A name can stand in a field of its own.
    let beside = t.split('&').any(|p| p.split_once('=').is_some_and(|(n, v)| ["name", "key", "field", "header", "param"].iter().any(|w| n.eq_ignore_ascii_case(w)) && names_a_secret(v)));
    let value = |v: &str| decoded(&v.replace('+', " ")).into_owned();
    let one = |pair: &str, found: &mut Found| {
        let split = pair.split_once('=').filter(|(n, _)| !n.contains(['?', '"', '\'', '{', '<', ':', '\n']));
        let Some((name, v)) = split else {
            let (plain, clean) = (value(pair), text(&value(pair), found, depth + 1));
            return if plain == clean { pair.into() } else { byte_serialize(clean.as_bytes()).collect() };
        };
        let plain = value(v);
        // What a sign-in sends back in the address opens the account once.
        let once = ["code", "ticket"].iter().any(|n| name.eq_ignore_ascii_case(n)) && (is_address || is_sign_in || name != "code");
        let is_its_value = beside && ["value", "val", "content", "data"].iter().any(|n| name.eq_ignore_ascii_case(n));
        // Then this is the name of the other one.
        let is_name = beside && name.eq_ignore_ascii_case("key") && names_a_secret(v);
        if !v.is_empty() && !is_name && (names_a_secret(&name.replace('+', " ")) || once || is_its_value) {
            found.add(&plain);
            found.add(v);
            found.add_header("", &plain);
            return format!("{name}={HIDDEN}");
        }
        let clean = text(&plain, found, depth + 1);
        if plain == clean { pair.into() } else { format!("{name}={}", byte_serialize(clean.as_bytes()).collect::<String>()) }
    };
    t.split('&').map(|p| one(p, found)).collect::<Vec<_>>().join("&")
}

/// Tags of a page whose text is for people.
const PROSE: [&str; 20] = [
    "h1", "h2", "h3", "h4", "h5", "h6", "a", "p", "li", "button", "title", "label", "option", "span", "b", "strong", "em", "div", "legend", "summary",
];

/// Goes through a page or XML from tag to tag. What a tag or an element with the name of a secret holds goes.
fn tags(t: &str, found: &mut Found, depth: usize) -> String {
    const LONG_TAG: usize = 4_000;
    // Fields can hold far more, but to look for the end of each again and again must not take long.
    let mut room = t.len().saturating_mul(4);
    // XML in XML. What is found there goes from the whole exchange at the end.
    if depth == 0 && t.contains("&lt;/") {
        tags(&t.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&"), found, 1);
    }
    let Some(end_of_all) = t.rfind('>') else { return t.into() };
    let closes = |(at, _): (usize, &str)| t[at + 2..t.floor_char_boundary(at + 200)].split(|c: char| c == '>' || c.is_whitespace()).next();
    let closed: HashSet<&str> = t.match_indices("</").filter_map(closes).collect();
    let mut cuts: Cuts = vec![];
    // The last tag that opened something.
    let mut opened = "";
    let (mut at, mut last) = (0, 0);
    // Whether there can still be a comment that ends.
    let mut comments = true;
    // The element that is a secret, and whether the last text was the name of one.
    // With how many of the same name are open in it.
    let (mut inside, mut follows): (Option<(String, usize)>, bool) = (None, false);
    // How many of the next texts go if they look like a secret, and whether they have to look much like one.
    let mut perhaps = (0_u8, false);
    let words = |from: usize, to: usize, inside: &Option<(String, usize)>, follows: &mut bool, perhaps: &mut (u8, bool), opened: &str, found: &mut Found, cuts: &mut Cuts| {
        let whole = &t[from..to];
        let short = whole.trim();
        if short.is_empty() {
            return;
        }
        let from = from + whole.len() - whole.trim_start().len();
        let is_name = short.len() < 60 && names_a_secret(short);
        let looks = perhaps.0 > 0 && !short.contains(char::is_whitespace) && if perhaps.1 { made_up(short) } else { like_a_secret(short) };
        perhaps.0 = if looks { 0 } else { perhaps.0.saturating_sub(1) };
        // A password can look like the name of one.
        if *follows || looks || (inside.is_some() && (!is_name || like_a_secret(short))) {
            found.add(short);
            cuts.push((from, from + short.len(), HIDDEN.into()));
        }
        // A heading is no name of what is below it.
        let is_prose = PROSE.iter().any(|p| opened.eq_ignore_ascii_case(p));
        if is_name && !*follows && is_prose {
            *perhaps = (1, is_topic(short));
        }
        *follows = is_name && !*follows && !is_prose;
    };
    while let Some(start) = t[at..].find('<').map(|n| at + n) {
        if start > end_of_all {
            break;
        }
        let tag = &t[start + 1..];
        if let Some(text) = tag.strip_prefix("![CDATA[") {
            if at <= start && last < start && inside.is_some() {
                words(last, start, &inside, &mut follows, &mut perhaps, opened, found, &mut cuts);
            }
            let from = t.len() - text.len();
            let end = text.find("]]>").map_or(t.len(), |n| from + n);
            words(from, end, &inside, &mut follows, &mut perhaps, opened, found, &mut cuts);
            (at, last) = ((end + 3).min(t.len()), (end + 3).min(t.len()));
            continue;
        }
        // Comments can have a quote alone in them, and what was once in use.
        if tag.starts_with("!--") {
            if at <= start && last < start && (last > 0 || inside.is_some()) {
                words(last, start, &inside, &mut follows, &mut perhaps, opened, found, &mut cuts);
            }
            let from = start + 4;
            let end = if comments { t[from..].find("-->").map(|n| from + n) } else { None };
            comments = end.is_some();
            if let Some(end) = end {
                let (old, is_all) = (&t[from..end], inside.is_some());
                let new = if is_all && !old.trim().is_empty() { HIDDEN.into() } else if old.contains('<') { tags(old, found, depth.max(1)) } else { old.into() };
                if new != old {
                    cuts.push((from, end, new));
                }
                (at, last) = (end + 3, end + 3);
            } else {
                (at, last) = (from, from);
            }
            continue;
        }
        if !tag.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?')) {
            at = start + 1;
            continue;
        }
        let mut quote = None;
        let is_field = |n: &str| ["input", "textarea", "select", "meta", "output"].iter().any(|f| n.eq_ignore_ascii_case(f));
        let most = if is_field(&tag[..tag.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(tag.len())]) { LONG_TAG.max(room) } else { LONG_TAG };
        let end = tag.bytes().take(most).position(|b| {
            match quote {
                Some(q) if b == q => quote = None,
                None if matches!(b, b'"' | b'\'') => quote = Some(b),
                _ => {}
            }
            b == b'>' && quote.is_none()
        });
        if most > LONG_TAG {
            room = room.saturating_sub(end.unwrap_or(most.min(tag.len())).saturating_sub(LONG_TAG));
        }
        let Some(end) = end.map(|n| start + 1 + n) else {
            at = start + 1;
            continue;
        };
        if at <= start && last < start && (last > 0 || inside.is_some()) {
            words(last, start, &inside, &mut follows, &mut perhaps, opened, found, &mut cuts);
        }
        let tag = &t[start + 1..end];
        let name = tag.trim_start_matches('/');
        let name = &name[..name.find(|c: char| c.is_whitespace() || c == '/').unwrap_or(name.len())];
        if tag.starts_with('/') {
            if let Some((_, open)) = inside.as_mut().filter(|(n, _)| n == name) {
                *open -= 1;
            }
            inside.take_if(|(_, open)| *open == 0);
        } else {
            opened = name;
            let all = attributes(tag);
            let of = ["name", "type", "property", "key", "autocomplete", "itemprop"];
            // Whole parts of a page have an id such as `session`.
            let is_field = is_field(name);
            let is_secret = all.iter().any(|(n, v)| (of.contains(&n.to_lowercase().as_str()) || (is_field && ["id", "aria-label"].iter().any(|w| n.eq_ignore_ascii_case(w)))) && names_a_secret(&tag[v.clone()]));
            let has_id = all.iter().any(|(n, v)| n.eq_ignore_ascii_case("id") && names_a_secret(&tag[v.clone()]));
            // The text before a field can be its name. What a button says is none.
            let is_button = all.iter().any(|(n, v)| n.eq_ignore_ascii_case("type") && ["submit", "button", "reset", "checkbox", "radio", "image"].iter().any(|b| tag[v.clone()].eq_ignore_ascii_case(b)));
            let is_named = is_field && !is_button && (follows || perhaps.0 > 0);
            if is_named {
                (follows, perhaps) = (false, (0, false));
            }
            for (_, v) in all.iter().filter(|(n, v)| (is_secret || has_id || is_named) && !v.is_empty() && ["value", "content"].iter().any(|w| n.eq_ignore_ascii_case(w))) {
                found.add(&tag[v.clone()]);
                cuts.push((start + 1 + v.start, start + 1 + v.end, HIDDEN.into()));
            }
            let empty = tag.ends_with('/') || ["input", "meta", "link", "br", "img", "hr"].iter().any(|v| name.eq_ignore_ascii_case(v));
            if let Some((_, open)) = inside.as_mut().filter(|(n, _)| !empty && n == name) {
                *open += 1;
            }
            // `Vec<Key>` in code is never closed.
            if !empty && inside.is_none() && (is_secret || has_id || names_a_secret(name.rsplit(':').next().unwrap_or(name))) {
                if closed.contains(name) && (is_secret || !has_id) {
                    inside = Some((name.into(), 1));
                } else {
                    // What it holds can begin with words about it.
                    perhaps = (if has_id { 3 } else { 1 }, has_id && all.iter().any(|(n, v)| n.eq_ignore_ascii_case("id") && is_topic(&tag[v.clone()])));
                }
            }
        }
        (at, last) = (end + 1, end + 1);
    }
    if last > 0 && (inside.is_some() || perhaps.0 > 0) {
        words(last, t.len(), &inside, &mut follows, &mut perhaps, opened, found, &mut cuts);
    }
    cut_out(t, cuts)
}

/// The names in a tag, and where their values stand.
fn attributes(tag: &str) -> Vec<(&str, std::ops::Range<usize>)> {
    let (mut all, mut at) = (vec![], 0);
    while let Some(sign) = tag[at..].find('=').map(|n| at + n) {
        let name = tag[at..sign].trim_end();
        let name = &name[name.rfind(|c: char| c.is_whitespace() || "\"'/".contains(c)).map_or(0, |n| name.ceil_char_boundary(n + 1))..];
        let from = sign + 1 + tag[sign + 1..].len() - tag[sign + 1..].trim_start().len();
        let quote = tag[from..].chars().next().filter(|c| matches!(c, '"' | '\''));
        let from = from + usize::from(quote.is_some());
        let end = tag[from..].find(|c: char| quote.map_or(c.is_whitespace(), |q| c == q)).map_or(tag.len(), |n| from + n);
        all.push((name, from..end));
        at = (end + usize::from(quote.is_some())).min(tag.len());
    }
    all
}

/// The quote that a text starts with, as it stands there.
fn quote(t: &str) -> Option<&str> {
    let slashes = t.len() - t.trim_start_matches('\\').len();
    let rest = &t[slashes..];
    if rest.starts_with(['"', '\'', '`']) {
        return Some(&t[..slashes + 1]);
    }
    ["&quot;", "&#34;", "&#39;", "&#x27;", "\\u0022", "\\u0027", "\\x22", "\\x27"].into_iter().find(|q| t.starts_with(q)).map(|q| &t[..q.len()])
}

/// How long the value is that a text starts with, and how much stands before it, such as a quote. `left` is how far the line of its name
/// is moved to the right.
fn value(t: &str, to_line_end: bool, left: usize) -> (usize, usize) {
    // Python and Rust mark some texts with letters.
    let mark = t.len() - t.trim_start_matches(['b', 'r', 'u', 'f', 'B']).len();
    let mark = if mark <= 2 && t[mark..].starts_with(['"', '\'']) { mark } else { 0 };
    if let Some(q) = quote(&t[mark..]) {
        let (from, mut at) = (mark + q.len(), mark + q.len());
        // An end that has one more slash before it than the start is none.
        while let Some(next) = t[at..].find(q) {
            at += next;
            let slashes = t[from..at].len() - t[from..at].trim_end_matches('\\').len();
            // Two next to each other are one text, or stand for one quote in it.
            let goes_on = t[at + q.len()..].starts_with(['"', '\'']);
            if slashes.is_multiple_of(2) && !goes_on {
                return (from, at - from);
            }
            at += q.len() + usize::from(goes_on);
        }
        return (from, t.len() - from);
    }
    if t.starts_with(['{', '[']) {
        let (mut open, mut quote, mut escaped) = (0, None, false);
        for (at, c) in t.char_indices() {
            match quote {
                Some(q) => {
                    if c == q && !escaped {
                        quote = None;
                    }
                    escaped = c == '\\' && !escaped;
                }
                None => {
                    match c {
                        '"' | '\'' => quote = Some(c),
                        '{' | '[' => open += 1,
                        '}' | ']' => open -= 1,
                        _ => {}
                    }
                    if open == 0 {
                        return (0, at + 1);
                    }
                }
            }
        }
        return (0, t.len());
    }
    let near = &t[..t.floor_char_boundary(LONG_LINE + 1)];
    let line = near.find('\n').or((near.len() == t.len()).then_some(t.len()));
    if let Some(line) = line.filter(|_| to_line_end) {
        // In some files, it stands in the lines below, further to the right.
        if matches!(t[..line].trim(), "" | "|" | ">" | "|-" | ">-" | "|+" | ">+") {
            let below = t[(line + 1).min(t.len())..].split_inclusive('\n');
            let below: usize = below.take_while(|l| l.len() - l.trim_start().len() > left).map(str::len).sum();
            return ((line + 1).min(t.len()), below);
        }
        return (0, t[..line].trim_end_matches('\r').len());
    }
    let ends = |c: char| c.is_whitespace() || "&\"'`<>".contains(c) || (to_line_end && ",;}".contains(c));
    let end = |t: &str| t.find(ends).unwrap_or(t.len());
    let first = end(t);
    // `Bearer` alone is no key.
    if SCHEMES.iter().any(|s| t[..first].eq_ignore_ascii_case(s)) && t[first..].starts_with(' ') {
        return (0, first + 1 + end(&t[first + 1..]));
    }
    let mut all = first;
    while t[all..].starts_with("; ") && t[all + 2..][..end(&t[all + 2..])].contains('=') {
        all += 2 + end(&t[all + 2..]);
    }
    (0, all)
}

/// Looks for names of secrets in any text, and takes out what stands beside them.
fn scan(t: &str, found: &mut Found, depth: usize) -> String {
    let in_name = |c: char| c.is_alphanumeric() || "_-.[]%$".contains(c);
    let (mut out, mut at, mut done, mut line) = (String::with_capacity(t.len()), 0, 0, 0);
    while let Some(start) = t[at..].find(in_name).map(|n| at + n) {
        if let Some(n) = t[at..start].rfind('\n') {
            line = at + n + 1;
        }
        let end = t[start..].find(|c| !in_name(c)).map_or(t.len(), |n| start + n);
        let (name, rest) = (&t[start..end], &t[end..]);
        at = end;
        if rest.starts_with("://") {
            let to = end + rest.find(|c: char| c.is_whitespace() || "\"'<>\\`".contains(c)).unwrap_or(rest.len());
            out += &t[done..start];
            out += &address(&t[start..to], found, depth);
            (at, done) = (to, to);
            continue;
        }
        if name.contains('%') {
            let plain = decoded(name);
            if plain.contains(['=', ':']) {
                let clean = text(&plain, found, depth + 1);
                if clean != plain {
                    out += &t[done..start];
                    out += &utf8_percent_encode(&clean, NON_ALPHANUMERIC).to_string();
                    done = end;
                }
                continue;
            }
        }
        let in_query = name.eq_ignore_ascii_case("code") && t[..start].ends_with(['?', '&']);
        if !in_query && !names_a_secret(name) {
            continue;
        }
        let near = t.ceil_char_boundary(start.saturating_sub(BACK)).max(line);
        let Some((from, len)) = beside(&t[near..start], near == line, name, rest) else { continue };
        let (from, to) = (end + from, end + from + len);
        if len > 0 {
            found.add(&t[from..to]);
            found.add_header("", &t[from..to]);
            found.add(&decoded(&t[from..to]));
            out += &t[done..from];
            out += HIDDEN;
            if let Some(n) = t[at..to].rfind('\n') {
                line = at + n + 1;
            }
            (at, done) = (to, to);
        }
    }
    out + &t[done..]
}

/// Where the value of a name stands in the rest of the text, and how long it is. `before` is the line up to the name, from its start if
/// `is_whole`.
fn beside(before: &str, is_whole: bool, name: &str, rest: &str) -> Option<(usize, usize)> {
    let skip = |t: &str| t.len() - t.trim_start().len();
    let left = skip(before);
    let of = |from: usize, to_line_end: bool| {
        let (more, len) = value(&rest[from..], to_line_end, left);
        Some((from + more, len))
    };
    let (next, quoted) = (skip(rest), quote(rest));
    // --password secret
    if name.starts_with("--") && next > 0 && !rest[next..].starts_with(['=', ':', '-']) {
        return of(next, false);
    }
    // PASSWORD 'secret', and `password secret` in a file that lists sign-ins, there also in one line.
    if next > 0 && rest[next..].starts_with(['\'', '"']) {
        return of(next, false);
    }
    if next > 0 && !rest[..next].contains('\n') {
        let words = &rest[next..];
        let word = words.find(char::is_whitespace).unwrap_or(words.len());
        let line_ends = words[word..].trim_start_matches([' ', '\t', '\r']).is_empty() || words[word..].trim_start_matches([' ', '\t', '\r']).starts_with('\n');
        let is_alone = is_whole && before.trim().is_empty() && line_ends;
        let is_file = before.contains("login ") || before.contains("machine ");
        if (is_alone || is_file) && word > 0 && !words.starts_with(['=', ':', '-']) {
            return Some((next, word));
        }
    }
    let mut at = quoted.map_or(0, str::len);
    // **Password**: secret
    if quoted.is_none() {
        at += rest.len() - rest.trim_start_matches('*').len();
    }
    // setPassword("secret")
    if rest.starts_with('(') && quote(&rest[1..]).is_some() {
        return of(1, false);
    }
    // $c['password'] = 'secret'
    if quoted.is_some() && rest[at..].starts_with(']') {
        at += 1;
    }
    // set("password", "secret"), and `name: password` with a `value: secret` behind it.
    let after = &rest[at..];
    let after = after.trim_start_matches([' ', '\t', '\r', '\n', ',']);
    let gap = rest.len() - after.len();
    if gap > at {
        if quoted.is_some() && rest[at..gap].contains(',') && quote(after).is_some() {
            let q = quote(after)?.len();
            let word = after[q..].find(|c: char| !c.is_alphanumeric()).map_or("", |n| &after[q..q + n]);
            // Unless that is the name of the next field.
            if !after[q + word.len()..].trim_start_matches(['"', '\'', '\\', ' ']).starts_with([':', '=']) {
                return of(gap, false);
            }
        }
        let is_name = before.trim_end().trim_end_matches(['"', '\'']).trim_end();
        let is_name = is_name.ends_with([':', '=']) && {
            let n = is_name.trim_end_matches([':', '=']).trim_end().trim_end_matches(['"', '\'']);
            ["name", "key", "field", "header"].iter().any(|w| n.to_lowercase().ends_with(w))
        };
        if is_name {
            let q = quote(after).map_or(0, str::len);
            let word = ["value", "content", "val"].iter().find(|w| after[q..].get(..w.len()).is_some_and(|a| a.eq_ignore_ascii_case(w)))?;
            let from = q + word.len();
            let from = from + quote(&after[from..]).map_or(0, str::len);
            let from = from + skip(&after[from..]);
            if after[from..].starts_with([':', '=']) {
                let from = from + 1 + skip(&after[from + 1..]);
                return of(gap + from, true);
            }
        }
    }
    at += skip(&rest[at..]);
    let sign = [":=", "=>", "===", "!==", "!=", "==", "=", ":", "%3D", "%3d", "%3A", "%3a", "\\u003d", "\\u003D", "\\x3d", "&#61;", "&#x3D;"].into_iter().find(|s| rest[at..].starts_with(s))?;
    // A line break before the sign belongs to something else, unless the name was in quotes.
    if quoted.is_none() && rest[..at].contains('\n') {
        return None;
    }
    at += sign.len();
    // In code, a comparison with something that is no text says nothing.
    if ["===", "!==", "!="].contains(&sign) && quote(rest[at..].trim_start()).is_none() {
        return None;
    }
    let spaces = &rest[at..at + skip(&rest[at..])];
    // One in quotes is JSON or the like, where the value can stand in the next line.
    at += if quoted.is_some() { spaces.len() } else { spaces.find('\n').unwrap_or(spaces.len()) };
    let is_first = is_whole && (before.trim().is_empty() || before.trim() == "export");
    of(at, quoted.is_none() && (sign == ":" || (sign == "=" && is_first)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "Hunter2-Zebra_99";

    fn cleaned(t: &str) -> String {
        body(t, "", &mut Found::default())
    }

    #[test]
    fn names_of_secrets_are_known_in_every_spelling() {
        for name in [
            "Authorization", "X-Api-Key", "apiKey", "access_token", "accessToken", "passwd", "user[password]", "user%5Bpassword%5D", "pwd", "PHPSESSID",
            "connect.sid", "csrfmiddlewaretoken", "X-CSRF-Token", "X-Amz-Signature", "sig", "client_secret", "oldPassword", "passwordConfirm", "jwt",
            "Private-Token", "session", "otp", "credentials", "X-Auth-Email-Auth", "SAMLResponse", "key", "refresh-token", "dpop",
        ] {
            assert!(names_a_secret(name), "{name}");
        }
        for name in ["author", "authority", "monkey", "Content-Type", "design", "token_type", "max_tokens", "compass", "side", "inside", "path", "spin", "keyboard", "mouse", ""] {
            assert!(!names_a_secret(name), "{name}");
        }
    }

    #[test]
    fn a_secret_beside_its_name_goes_from_every_kind_of_text() {
        let whole = |t: &str| t.replace("SECRET", S);
        for t in [
            r#"{"password":"SECRET","a":1}"#, r#"{"a":{"b":[{"token":"SECRET"}]}}"#, r#"{"credentials":{"user":"me","pw":"SECRET"}}"#,
            r#"{"p\u0061ssword":"SECRET"}"#, r#"[["Authorization","Bearer SECRET"]]"#,
            r#"["Host","a","Cookie","a=SECRET"]"#, r#"{"name":"password","value":"SECRET"}"#, r#"{"body":"{\"password\":\"SECRET\"}"}"#,
            r#"{"body":"user=me&password=SECRET"}"#, r#"{"url":"https://a.example/?token=SECRET"}"#, r#"{"query":"mutation { login(password: \"SECRET\") }"}"#,
            "user=me&password=SECRET", "password=SECRET", "a=1&user%5Bpassword%5D=SECRET", "payload=%7B%22password%22%3A%22SECRET%22%7D&b=1",
            "one\npassword=SECRET\ntwo", "export API_KEY=SECRET", "password: SECRET\n", "a:\n  password: |\n    SECRET\n  b: 1", "Cookie: a=b; c=SECRET",
            "curl -H 'Authorization: Bearer SECRET' x", "tool --password SECRET go", "var token = 'SECRET';", "go({password:\"SECRET\"})",
            "x = {\n  \"password\" :\n  \"SECRET\",\n  // no JSON\n}", r#"data: {"token":"SECRET"}"#, "{\"a\":1}\n{\"token\":\"SECRET\"}\n",
            r#"f("{\"password\":\"SECRET\"}")"#, r#"f("{\u0022password\u0022:\u0022SECRET\u0022}")"#, "<a><password>SECRET</password></a>",
            r#"<wsse:Password Type="x">SECRET</wsse:Password>"#, r#"<input type="hidden" name="csrf_token" value="SECRET">"#,
            r#"<meta name="csrf-token" content="SECRET">"#, "<key>Password</key><string>SECRET</string>", r#"<div data-token="SECRET">"#,
            "see https://me:SECRET@a.example/x for", "https://me:SECRET@a.example/x", "https://a.example/?u=https://me:SECRET@a.example/x", "https://a.example/cb#access_token=SECRET&x=1",
            "https://a.example/cb?code=SECRET", "&quot;password&quot;:&quot;SECRET&quot;",
            "--b1\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nSECRET\r\n--b1\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n--b1--\r\n",
            "--b1\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n{\"token\":\"SECRET\"}\r\n--b1--\r\n",
        ] {
            let clean = cleaned(&whole(t));
            assert!(!clean.contains(S) && !decoded(&clean).contains(S), "{t}\n{clean}");
            assert!(clean.contains(HIDDEN) || decoded(&clean).contains(HIDDEN), "{t}\n{clean}");
        }
    }

    #[test]
    fn a_secret_with_odd_signs_goes_whole() {
        for (t, rest) in [
            (r#"{"password":"a\"Tail-1"}"#, "Tail"), (r#"f({"password": "a\"Tail-1", b})"#, "Tail"), ("PASSWORD=a&Tail-1 b\nx", "Tail"), ("password: a, Tail-1", "Tail"),
            ("x password='a\\'Tail-1' y", "Tail"), ("password=\"Tail-1", "Tail"),
        ] {
            assert!(!cleaned(t).contains(rest), "{t}: {}", cleaned(t));
        }
    }

    #[test]
    fn ordinary_text_stays_as_it_is() {
        for t in [
            "hello", "", "a=1&b=2", "one: two\nthree = four", r#"{"a":1,"author":"me","n":1.5}"#, "<p class=\"x\">The password was wrong.</p>",
            "https://a.example/b?c=d#e", "def f(x):\n    return x == 1\n", "a%20b", "50% off", "\u{e4}\u{f6}\u{fc} = 1",
        ] {
            assert_eq!(cleaned(t), t);
        }
        assert_eq!(cleaned("user=me&password=x&b=2"), "user=me&password=[hidden]&b=2");
        // Also a field that is there twice, a long number, and spaces.
        assert_eq!(cleaned(r#"{"x": {"password":"Hunter2"}, "x":12345678901234567890123}"#), r#"{"x": {"password":"[hidden]"}, "x":12345678901234567890123}"#);
        assert_eq!(cleaned("a\ntoken: x\nb"), "a\ntoken: [hidden]\nb");
    }

    #[test]
    fn any_text_can_be_cleaned_without_a_panic() {
        let parts = ["password", "=", ":", "\"", "\\", "{", "}", "[", "]", "<", ">", "</", "\u{e4}", "%", "%22", "&quot;", "\n", " ", "--", "://", "@", "a", "\r\n\r\n"];
        let mut n = 7_u64;
        for _ in 0..20_000 {
            let mut t = String::new();
            for _ in 0..12 {
                n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                t += parts[(n >> 33) as usize % parts.len()];
            }
            cleaned(&t);
        }
    }
}
