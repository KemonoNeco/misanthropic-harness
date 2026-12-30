//! Takes keys, cookies and passwords out of an exchange before anything of it is saved.
//!
//! What is secret is known by the name beside it: of a header, of a field in an address, a form, JSON, XML or a page, and of anything
//! that looks like `name=value` or `name: value`. What was found is then taken out of the whole exchange, and of those that follow,
//! since servers repeat things. At the end, the harness's own hiding goes over it. If in doubt, more goes than has to.
//!
//! What it can't find: a secret with no name beside it and no known form, such as in a sentence, or in the columns of a table.

use crate::proxy::{Outcome, Passed};
use base64::prelude::{Engine, BASE64_STANDARD};
use flate2::read::{DeflateDecoder, MultiGzDecoder, ZlibDecoder};
use misan_harness::env::named_like_a_key;
use misan_harness::wire::{Half, MOST};
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::io::Read;
use url::form_urlencoded::byte_serialize;
use url::Url;

/// What stands where a secret was.
pub const HIDDEN: &str = "[hidden]";
/// How many secrets are remembered for the exchanges that follow.
const REMEMBERED: usize = 500;
/// Texts in texts in texts. Deeper than this, nobody needs it and it goes as a whole.
const DEEP: usize = 8;
/// Only in lines longer than this, a value without quotes ends before the line does, since a whole page can be one line.
const LONG_LINE: usize = 1000;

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
const PACKED: &str = "It is packed in a way that can't be read here.";

/// Why there is no body, as it was saved.
pub(crate) fn reason(saved: &str) -> &'static str {
    [NONE, BROKE, NO_TEXT, LONG, PACKED].into_iter().find(|r| *r == saved).unwrap_or(NOT_READ)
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
        if value != HIDDEN && value.len() >= if is_word { 8 } else if is_number { 6 } else { 4 } {
            self.0.insert(value.into());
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
            plain.split_once(':').into_iter().for_each(|(_, password)| self.add(password));
        }
    }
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
    const PARTS: [&str; 21] = [
        "key", "tok", "secr", "pass", "pwd", "pw", "cred", "pat", "auth", "cook", "ses", "sid", "jwt", "otp", "mfa", "pin", "srf", "sig", "asser",
        "bearer", "saml",
    ];
    const WORDS: [&str; 23] = [
        "auth", "authorization", "bearer", "cookie", "cookies", "pwd", "pw", "passcode", "session", "sid", "jwt", "otp", "totp", "mfa", "pin", "csrf",
        "xsrf", "signature", "sig", "assertion", "dpop", "samlresponse", "sessid",
    ];
    const ENDS: [&str; 11] =
        ["token", "secret", "password", "passwd", "passphrase", "apikey", "cookie", "sessionid", "sessid", "authorization", "credential"];
    if name.len() > 200 {
        return false;
    }
    let name = decoded(name);
    let lower = name.to_lowercase();
    if !PARTS.iter().any(|p| lower.contains(p)) && lower != "dpop" {
        return false;
    }
    let words = words(&name);
    let whole = words.concat();
    ["password", "passwd", "secret"].iter().any(|p| whole.contains(p))
        || ENDS.iter().any(|e| whole.ends_with(e))
        || words.iter().any(|w| WORDS.contains(&w.as_str()))
        || named_like_a_key(&words.join("_"))
}

impl Cleaner {
    /// `hide` is the harness's own hiding. It goes over each text last.
    pub fn clean(&mut self, p: Passed, hide: &dyn Fn(String) -> String) -> Clean {
        let mut found = Found::default();
        let address = address(&p.address, &mut found);
        let mut sent = side(p.sent, &mut found);
        let mut got = side(p.got, &mut found);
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
        for new in found.0 {
            // Those of before are only known if they can't be a part of other text.
            if new.len() >= 8 && !self.before.contains(&new) {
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

/// Takes what was found out of a text, in each form that it can have there.
struct Last(Vec<String>);

impl Last {
    fn new(found: &Found, before: &VecDeque<String>) -> Last {
        let mut all = HashSet::new();
        for value in found.0.iter().chain(before) {
            let json = Value::from(value.as_str()).to_string();
            let html = value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
            all.extend([
                json[1..json.len() - 1].to_string(),
                html,
                utf8_percent_encode(value, NON_ALPHANUMERIC).to_string(),
                byte_serialize(value.as_bytes()).collect(),
                BASE64_STANDARD.encode(value),
                value.clone(),
            ]);
        }
        let mut all: Vec<_> = all.into_iter().collect();
        // The longest first, since one can be a part of another.
        all.sort_by_key(|v| std::cmp::Reverse(v.len()));
        Last(all)
    }

    fn over(&self, text: String) -> String {
        self.0.iter().fold(text, |text, v| if text.contains(v.as_str()) { text.replace(v.as_str(), HIDDEN) } else { text })
    }
}

fn side(h: Half, found: &mut Found) -> Side {
    let mut headers = vec![];
    for (name, value) in &h.headers {
        let value = String::from_utf8_lossy(value.as_bytes());
        if names_a_secret(name.as_str()) || value_opens(&value) {
            found.add_header(name.as_str(), &value);
            headers.push((name.to_string(), HIDDEN.to_string()));
        } else {
            headers.push((name.to_string(), text(&value, found, 0)));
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
                    Body::Text(body(t.trim_start_matches('\u{feff}'), found))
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
    let how = value.trim().split(' ').next().unwrap_or_default();
    value.trim().contains(' ') && ["basic", "bearer", "digest", "negotiate"].iter().any(|h| how.eq_ignore_ascii_case(h)) && !value.contains("realm=")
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

fn body(t: &str, found: &mut Found) -> String {
    // The parts of such a form say their names in a line above.
    let first = t.lines().next().unwrap_or_default().trim_end();
    if first.starts_with("--") && first.len() > 2 && t.to_lowercase().contains("content-disposition") {
        let part = |part: &str, found: &mut Found| {
            let gap = [("\r\n\r\n", 4), ("\n\n", 2)].iter().filter_map(|(g, n)| Some((part.find(g)?, *n))).min();
            let Some((head, rest)) = gap.map(|(at, n)| part.split_at(at + n)) else { return scan(part, found, 0) };
            let has_name = head.split([';', '\n']).filter_map(|p| p.trim().split_once('=')).any(|(n, v)| {
                n.trim().to_lowercase().starts_with("name") && names_a_secret(v.trim().trim_matches('"'))
            });
            let content = rest.trim_end_matches(['\r', '\n']);
            let end = &rest[content.len()..];
            if has_name {
                found.add(content);
                return format!("{head}{HIDDEN}{end}");
            }
            format!("{}{}{end}", scan(head, found, 0), text(content, found, 0))
        };
        return t.split(first).map(|p| part(p, found)).collect::<Vec<_>>().join(first);
    }
    text(t, found, 0)
}

/// Cleans a text of any kind.
fn text(t: &str, found: &mut Found, depth: usize) -> String {
    if depth > DEEP {
        return HIDDEN.into();
    }
    let short = t.trim();
    if short.starts_with(['{', '[', '"']) {
        if let Ok(mut v) = serde_json::from_str::<Value>(short) {
            // Always written anew, since a field that is there twice is only seen once.
            json(&mut v, found, depth);
            return v.to_string();
        }
    }
    let is_one = !short.is_empty() && !short.contains(|c: char| c.is_whitespace() || "<>\"'{}".contains(c));
    if is_one && short.contains("://") && Url::parse(short).is_ok_and(|u| u.has_host()) {
        return address(short, found);
    }
    let name = short.split(['=', '&']).next().unwrap_or_default();
    if is_one && short.contains('=') && !name.contains([':', '/', '?', ',', ';']) {
        return form(short, found, depth, false);
    }
    // Each line can be JSON by itself, also with a word before it.
    let scanned = scan(t, found, depth);
    let line = |line: &str, found: &mut Found| {
        let at = line.find(['{', '['])?;
        let mut v = serde_json::from_str::<Value>(line[at..].trim_end()).ok().filter(|v| v.is_object() || v.is_array())?;
        let before = v.clone();
        json(&mut v, found, depth);
        (v != before).then(|| format!("{}{v}{}", &line[..at], &line[line.trim_end().len()..]))
    };
    scanned.split_inclusive('\n').map(|l| line(l, found).unwrap_or_else(|| l.into())).collect()
}

fn json(v: &mut Value, found: &mut Found, depth: usize) {
    match v {
        Value::String(t) => *t = text(t, found, depth + 1),
        Value::Array(all) => {
            // A name can stand before its value.
            let mut is_secret = false;
            for v in all {
                let names = v.as_str().is_some_and(|n| n.len() < 60 && names_a_secret(n));
                if is_secret {
                    hide(v, found);
                } else {
                    json(v, found, depth);
                }
                is_secret = names && !is_secret;
            }
        }
        Value::Object(all) => {
            // Or in a field of its own.
            let names = ["name", "key", "id", "field", "header", "param", "label", "k", "n"];
            let is_secret = all.iter().any(|(k, v)| names.contains(&k.to_lowercase().as_str()) && v.as_str().is_some_and(names_a_secret));
            for (k, v) in all.iter_mut() {
                let is_value = ["value", "val", "v", "content", "data", "text", "string"].iter().any(|n| k.to_lowercase().ends_with(n));
                if names_a_secret(k) && !(is_secret && names.contains(&k.to_lowercase().as_str())) || is_secret && is_value {
                    hide(v, found);
                } else {
                    json(v, found, depth);
                }
            }
        }
        _ => {}
    }
}

/// All that is in it.
fn hide(v: &mut Value, found: &mut Found) {
    match v {
        Value::String(t) => {
            found.add(t);
            *v = HIDDEN.into();
        }
        Value::Number(n) => {
            found.add(&n.to_string());
            *v = HIDDEN.into();
        }
        Value::Array(all) => all.iter_mut().for_each(|v| hide(v, found)),
        Value::Object(all) => all.values_mut().for_each(|v| hide(v, found)),
        _ => {}
    }
}

fn address(t: &str, found: &mut Found) -> String {
    let Ok(mut u) = Url::parse(t) else { return scan(t, found, 0) };
    let has_sign_in = !u.username().is_empty() || u.password().is_some();
    // A key can stand in either place.
    if let Some(p) = u.password() {
        found.add(&decoded(p));
    } else {
        found.add(&decoded(u.username()));
    }
    let _ = (u.set_username(""), u.set_password(None));
    let more = |t: Option<&str>, found: &mut Found| t.map(|t| form(t, found, 0, true));
    let (query, fragment) = (more(u.query(), found), more(u.fragment(), found));
    u.set_query(None);
    u.set_fragment(None);
    let mut all = scan(u.as_str(), found, 0);
    if has_sign_in {
        all = all.replacen("://", &format!("://{HIDDEN}@"), 1);
    }
    query.into_iter().for_each(|q| all += &format!("?{q}"));
    fragment.into_iter().for_each(|f| all += &format!("#{f}"));
    all
}

/// `a=1&b=2`, as in an address or a form.
fn form(t: &str, found: &mut Found, depth: usize, is_address: bool) -> String {
    let value = |v: &str| decoded(&v.replace('+', " ")).into_owned();
    let one = |pair: &str, found: &mut Found| {
        let Some((name, v)) = pair.split_once('=') else {
            let (plain, clean) = (value(pair), text(&value(pair), found, depth + 1));
            return if plain == clean { pair.into() } else { byte_serialize(clean.as_bytes()).collect() };
        };
        let plain = value(v);
        // What a sign-in sends back in the address opens the account once.
        if names_a_secret(&name.replace('+', " ")) || (is_address && name == "code") {
            found.add(&plain);
            found.add(v);
            return format!("{name}={HIDDEN}");
        }
        let clean = text(&plain, found, depth + 1);
        if plain == clean { pair.into() } else { format!("{name}={}", byte_serialize(clean.as_bytes()).collect::<String>()) }
    };
    t.split('&').map(|p| one(p, found)).collect::<Vec<_>>().join("&")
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

/// How long the value is that a text starts with, and how much stands before it, such as a quote.
fn value(t: &str, to_line_end: bool, named_in: &str) -> (usize, usize) {
    if let Some(q) = quote(t) {
        let (from, mut at) = (q.len(), q.len());
        // An end that has one more slash before it than the start is none.
        while let Some(next) = t[at..].find(q) {
            at += next;
            let slashes = t[from..at].len() - t[from..at].trim_end_matches('\\').len();
            if slashes.is_multiple_of(2) {
                return (from, at - from);
            }
            at += q.len();
        }
        return (from, t.len() - from);
    }
    let line = t.find('\n').unwrap_or(t.len());
    if t.starts_with(['{', '[']) {
        let mut open = 0;
        for (at, c) in t.char_indices() {
            open += i32::from(matches!(c, '{' | '[')) - i32::from(matches!(c, '}' | ']'));
            if open == 0 {
                return (0, at + 1);
            }
        }
        return (0, t.len());
    }
    if to_line_end && line <= LONG_LINE {
        // In some files, it stands in the lines below, further to the right.
        if matches!(t[..line].trim(), "" | "|" | ">" | "|-" | ">-" | "|+" | ">+") {
            let left = named_in.len() - named_in.trim_start().len();
            let below = t[(line + 1).min(t.len())..].split_inclusive('\n');
            let below: usize = below.take_while(|l| l.len() - l.trim_start().len() > left).map(str::len).sum();
            return ((line + 1).min(t.len()), below);
        }
        return (0, t[..line].trim_end_matches('\r').len());
    }
    let ends = |c: char| c.is_whitespace() || "&\"'`<>".contains(c) || (to_line_end && ",;}".contains(c));
    (0, t.find(ends).unwrap_or(t.len()))
}

/// Looks for names of secrets in any text, and takes out what stands beside them.
fn scan(t: &str, found: &mut Found, depth: usize) -> String {
    let in_name = |c: char| c.is_alphanumeric() || "_-.[]%$".contains(c);
    let (mut out, mut at, mut done) = (String::with_capacity(t.len()), 0, 0);
    while let Some(start) = t[at..].find(in_name).map(|n| at + n) {
        let end = t[start..].find(|c| !in_name(c)).map_or(t.len(), |n| start + n);
        let (name, rest) = (&t[start..end], &t[end..]);
        at = end;
        // Before a host, as in `https://name:password@host`.
        if let Some(rest) = rest.strip_prefix("://") {
            let part = &rest[..rest.find(|c: char| c.is_whitespace() || "/?#\"'<>\\".contains(c)).unwrap_or(rest.len())];
            if let Some((who, _)) = part.rsplit_once('@') {
                found.add(&decoded(who.split_once(':').map_or(who, |(_, p)| p)));
                out += &format!("{}://{HIDDEN}", &t[done..end]);
                (at, done) = (end + 3 + who.len(), end + 3 + who.len());
            }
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
        if !names_a_secret(name) {
            continue;
        }
        let line = t[..start].rfind('\n').map_or(0, |n| n + 1);
        let Some((from, len)) = beside(&t[line..start], name.starts_with("--"), rest) else { continue };
        let (from, to) = (end + from, end + from + len);
        if len > 0 {
            found.add(&t[from..to]);
            found.add_header("", &t[from..to]);
            found.add(&decoded(&t[from..to]));
            out += &t[done..from];
            out += HIDDEN;
            (at, done) = (to, to);
        }
    }
    out + &t[done..]
}

/// Where the value of a name stands in the rest of the text, and how long it is. `before` is the line up to the name.
fn beside(before: &str, is_option: bool, rest: &str) -> Option<(usize, usize)> {
    let skip = |t: &str| t.len() - t.trim_start().len();
    let of = |from: usize, to_line_end: bool| {
        let (more, len) = value(&rest[from..], to_line_end, before);
        Some((from + more, len))
    };
    let tag_before = before.rfind('<').is_some_and(|n| before[n + 1..].chars().all(|c| c.is_alphanumeric() || c == ':'));
    let mut at = 0;
    // <password>, also with something behind the name.
    if tag_before {
        let end = rest.find('>')?;
        let inside = &rest[end + 1..];
        let inside = &inside[..inside.find("</").unwrap_or(inside.len())];
        // <key>password</key> only says what follows.
        return (!rest[..end].ends_with('/') && !names_a_secret(inside.trim())).then(|| (end + 1, inside.len()));
    }
    // <input name="password" value="..">, with the two in either order.
    let is_name = ["name=", "id=", "type=", "property=", "key=", "autocomplete="];
    let tag = before.rfind('<').map(|n| &before[n..]).filter(|t| !t.contains('>'));
    if tag.is_some_and(|t| is_name.iter().any(|n| t.trim_end_matches(['"', '\'']).to_lowercase().ends_with(n))) {
        let end = rest.find('>').unwrap_or(rest.len());
        let value = ["value=", "content="].iter().filter_map(|n| Some(rest[..end].find(n)? + n.len())).min()?;
        return of(value, false);
    }
    // --password secret
    let next = skip(rest);
    if is_option && next > 0 && !rest.trim_start().starts_with(['=', ':', '-']) {
        return of(next, false);
    }
    let quoted = quote(rest);
    quoted.into_iter().for_each(|q| at += q.len());
    at += skip(&rest[at..]);
    // <key>password</key><string>secret</string>
    if at == 0 && rest.starts_with("</") && before.ends_with('>') {
        let next = rest[2..].find('<')? + 2;
        let value = next + rest[next..].find('>')? + 1;
        return Some((value, rest[value..].find('<').unwrap_or(rest.len() - value)));
    }
    let sign = [":=", "=>", "==", "=", ":", "%3D", "%3d", "%3A", "%3a"].into_iter().find(|s| rest[at..].starts_with(s))?;
    // A line break before the sign belongs to something else, unless the name was in quotes.
    if quoted.is_none() && rest[..at].contains('\n') {
        return None;
    }
    at += sign.len();
    let spaces = &rest[at..at + skip(&rest[at..])];
    // One in quotes is JSON or the like, where the value can stand in the next line.
    at += if quoted.is_some() { spaces.len() } else { spaces.find('\n').unwrap_or(spaces.len()) };
    let is_first = before.trim().is_empty() || before.trim() == "export";
    of(at, quoted.is_none() && (sign == ":" || (sign == "=" && is_first)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "Hunter2-Zebra_99";

    fn cleaned(t: &str) -> String {
        body(t, &mut Found::default())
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
        // Of a field that is there twice, only the last one can be read.
        assert_eq!(cleaned(r#"{"x":{"password":"Hunter2"},"x":1}"#), r#"{"x":1}"#);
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
