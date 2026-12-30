//! What counts as a finding: a request and a check that the harness can repeat. What an agent says about it is only its title.

use crate::gate::{Got, No, Sending};
use misan_harness::settings::Settings;
use misan_harness::wire::Half;
use misan_plugin_traffic::clean::{Body, Cleaner, HIDDEN};
use misan_plugin_traffic::proxy::{Outcome, Passed};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime};
use url::Url;

/// What is kept of a body, around what was looked for.
const KEPT: usize = 4_000;
/// The answer of a server that is overloaded or broken says nothing about what was found.
const NO_ANSWER: &[u16] =
    &[407, 408, 425, 429, 500, 502, 503, 504, 507, 509, 520, 521, 522, 523, 524, 525, 526, 527, 529, 530, 598, 599];
/// With these, the body is a part or missing, whatever the page holds.
const NO_BODY: &[u16] = &[204, 206, 304];
/// More than is kept is cleaned, so that the name of a secret at the edge is still seen.
const AROUND: usize = 4 * KEPT;
const LEFT: &str = "[left out]";

/// What has to hold for the answer. All that is given counts.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Stands in the body, letter by letter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_text: Option<String>,
    /// Such as `Server`, or `Server: old/1.0` with what has to stand in its value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_header: Option<String>,
}

fn split(header: &str) -> (&str, Option<&str>) {
    header.split_once(':').map_or((header.trim(), None), |(n, v)| (n.trim(), Some(v.trim())))
}

impl Check {
    pub fn is_whole(&self, method: &str) -> Result<(), String> {
        if method == "HEAD" && (self.text.is_some() || self.no_text.is_some()) {
            return Err("The answer to HEAD has no body, so it shows nothing about a text. Use GET.".into());
        }
        let texts = [&self.text, &self.no_text, &self.header, &self.no_header];
        if self.status.is_none() && texts.iter().all(|t| t.is_none()) {
            return Err("The check is empty. Give at least one of status, text, no_text, header and no_header.".into());
        }
        if texts.iter().any(|t| t.as_ref().is_some_and(|t| t.trim().is_empty() || t.len() > 2_000)) {
            return Err("A text of the check is empty or longer than 2000 bytes.".into());
        }
        Ok(())
    }

    /// What of it doesn't hold. Nothing if all does.
    fn fails(&self, got: &Got, body: &str) -> Option<String> {
        let header = |h: &str| {
            let (name, value) = split(h);
            got.headers.iter().any(|(n, v)| n.eq_ignore_ascii_case(name) && value.is_none_or(|w| v.contains(w)))
        };
        if let Some(s) = self.status.filter(|s| *s != got.status) {
            return Some(format!("the status is {}, not {s}", got.status));
        }
        if self.text.as_ref().is_some_and(|t| !body.contains(t.as_str())) {
            return Some(format!("the text of the check is not in the body (status {})", got.status));
        }
        if self.no_text.as_ref().is_some_and(|t| body.contains(t.as_str())) {
            return Some(format!("the text that should be missing is in the body (status {})", got.status));
        }
        if let Some(h) = self.header.as_ref().filter(|h| !header(h)) {
            return Some(format!("the header {h} is not there (status {})", got.status));
        }
        self.no_header.as_ref().filter(|h| header(h)).map(|h| format!("the header {h} is there (status {})", got.status))
    }
}

/// What came of a try.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    There,
    Gone,
    /// The target didn't answer in a way that says anything.
    Unclear,
}

impl Verdict {
    pub fn word(self) -> &'static str {
        match self {
            Verdict::There => "there",
            Verdict::Gone => "gone",
            Verdict::Unclear => "unclear",
        }
    }
}

/// What the harness saw when it sent the request itself.
#[derive(Clone, Debug)]
pub struct Tried {
    pub verdict: Verdict,
    pub why: String,
    /// The request and the answer, without keys. Missing if there was no answer.
    pub evidence: Option<String>,
}

pub fn hash(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The text without keys, for whatever is kept or shown. The marks of the harness mean a key that an agent must not write over, so they get
/// other words here. Else no report could hold one.
pub fn clean(settings: &Settings, text: &str) -> String {
    settings.for_saving(text).replace("[hidden: ", "[left out: ")
}

/// A cookie without its value, which signs somebody in. Only its name and its rules are kept, as they matter for findings. A server can
/// also write several into one header, so of the rules nothing is kept that is none.
fn cookie(value: &str) -> String {
    let mut parts = value.split(';');
    let mut out = match parts.next().unwrap_or_default().split_once('=') {
        Some((name, _)) => format!("{}={LEFT}", name.trim()),
        None => LEFT.into(),
    };
    for part in parts {
        let (name, value) = part.split_once('=').map_or((part.trim(), None), |(n, v)| (n.trim(), v.split(',').next()));
        let (name, more) = name.split_once(',').map_or((name, false), |(n, _)| (n.trim(), true));
        if ["path", "domain", "secure", "httponly", "samesite", "max-age", "expires", "partitioned", "priority"].contains(&&*name.to_lowercase()) {
            out += &format!("; {name}{}", value.filter(|_| !more).map(|v| format!("={}", v.trim())).unwrap_or_default());
        }
    }
    out
}

/// One direction of an exchange as it may be kept.
pub struct Side {
    pub headers: Vec<String>,
    pub body: String,
}

/// The address and both directions without keys, passwords and cookies: what has the name of a secret goes, also in an address, a form
/// or JSON, and what has the form of a key. The bodies must be short, since a page can be made to take long here.
pub fn cleaned(settings: &Settings, s: &Sending, got: &[(String, String)], body: &str) -> (String, Side, Side) {
    let half = |headers: &[(String, String)], body: &str| {
        let mut map = HeaderMap::new();
        for (n, v) in headers.iter().filter(|(n, _)| !is_apart(n)) {
            if let (Ok(n), Ok(v)) = (HeaderName::try_from(n), HeaderValue::from_bytes(v.as_bytes())) {
                map.append(n, v);
            }
        }
        let plain: String = body.chars().map(|c| if c.is_control() && !matches!(c, '\t' | '\n' | '\r') { char::REPLACEMENT_CHARACTER } else { c }).collect();
        Half { headers: map, size: plain.len() as u64, body: Some(plain.into_bytes()), whole: true }
    };
    let sent = String::from_utf8_lossy(&s.body);
    let passed = Passed {
        at: SystemTime::now(),
        took: Duration::ZERO,
        method: s.method.clone(),
        address: s.url.to_string(),
        status: None,
        outcome: Outcome::Read,
        sent: half(&s.headers, &sent),
        got: half(got, body),
    };
    let c = Cleaner::default().clean(passed, &|t| clean(settings, &t));
    let own = |t: &str| t.replace(HIDDEN, LEFT);
    let side = |side: &misan_plugin_traffic::clean::Side, all: &[(String, String)]| {
        let mut headers: Vec<_> = side.headers.iter().map(|(n, v)| format!("{n}: {}", own(v))).collect();
        for (n, v) in all.iter().filter(|(n, _)| is_apart(n)) {
            let v = if n.eq_ignore_ascii_case("set-cookie") { cookie(v) } else { v.clone() };
            headers.push(format!("{n}: {}", clean(settings, &v)));
        }
        let body = match &side.body {
            Body::Text(t) => own(t),
            Body::Not(_) if side.size == 0 => String::new(),
            Body::Not(why) => format!("[{why}]"),
        };
        Side { headers, body }
    };
    (own(&c.address), side(&c.sent, &s.headers), side(&c.got, got))
}

/// Headers that are looked at here: cookies, and how the body is packed, which was not unpacked.
fn is_apart(name: &str) -> bool {
    ["set-cookie", "content-encoding"].iter().any(|n| name.eq_ignore_ascii_case(n))
}

/// Why this can't be sent again later from what is saved. Keys are never saved, so it must hold none.
pub fn repeatable(settings: &Settings, s: &Sending, check: &Check) -> Result<(), String> {
    let (address, sent, _) = cleaned(settings, s, &[], "");
    if address.contains(LEFT) || sent.body.contains(LEFT) || sent.headers.iter().any(|h| h.contains(LEFT)) {
        return Err(
            "The request of a finding can't have a header or a value that signs somebody in, such as a cookie or a token. The harness saves none of \
             those, so it could not repeat it."
                .into(),
        );
    }
    let texts = [Some(s.url.as_str()), check.text.as_deref(), check.no_text.as_deref(), check.header.as_deref(), check.no_header.as_deref()];
    let body = String::from_utf8_lossy(&s.body);
    let all = texts.into_iter().flatten().chain([&*body]).chain(s.headers.iter().map(|(_, v)| v.as_str()));
    if all.into_iter().any(|t| settings.for_saving(t) != t) {
        return Err("The request or the check holds a key or password, and those are not saved. Check for something beside it instead.".into());
    }
    Ok(())
}

/// The part of a text around a place, and what is left out.
fn around(text: &str, at: usize, outside: (usize, usize)) -> String {
    let from = text.floor_char_boundary(at.saturating_sub(KEPT / 2));
    let to = text.floor_char_boundary((from + KEPT).min(text.len()));
    let (before, after) = (from + outside.0, text.len() - to + outside.1);
    let mut out = String::new();
    if before > 0 {
        out += &format!("[{before} bytes before this]\n");
    }
    out += &text[from..to];
    if after > 0 {
        out += &format!("\n[{after} bytes after this]");
    }
    out
}

pub fn judge(settings: &Settings, s: &Sending, check: &Check, got: Result<Got, No>) -> Tried {
    let got = match got {
        Ok(got) => got,
        Err(no) => return Tried { verdict: Verdict::Unclear, why: no.to_string(), evidence: None },
    };
    let body = String::from_utf8_lossy(&got.body);
    let fails = check.fails(&got, &body);
    // A body that is packed was not read, and one that is missing or a part shows nothing about a text.
    let is_text = check.text.is_some() || check.no_text.is_some();
    let is_packed = got.header("content-encoding").is_some_and(|e| !matches!(e.trim(), "" | "identity"));
    let is_unread = is_text && (is_packed || (NO_BODY.contains(&got.status) && check.status != Some(got.status)));
    let is_no_answer = NO_ANSWER.contains(&got.status) && check.status != Some(got.status);
    // What was not loaded can hold the text all the same.
    let is_cut = got.cut && (check.no_text.is_some() || (fails.is_some() && check.text.is_some()));
    let (verdict, why) = match fails {
        _ if is_no_answer => (Verdict::Unclear, format!("the target answered with {}, which says that it doesn't work just now", got.status)),
        _ if is_unread => (Verdict::Unclear, format!("the body could not be read as text (status {}{})", got.status, if is_packed { ", packed" } else { "" })),
        _ if is_cut => (Verdict::Unclear, "the answer is too long to look through all of it".into()),
        None => (Verdict::There, "all of the check holds".into()),
        Some(why) => (Verdict::Gone, why),
    };
    let kept = clean(settings, &body);
    let at = check.text.as_ref().or(check.no_text.as_ref()).and_then(|t| kept.find(t.as_str())).unwrap_or(0);
    let from = kept.floor_char_boundary(at.saturating_sub(AROUND / 2));
    let to = kept.floor_char_boundary((from + AROUND).min(kept.len()));
    let (address, sent, answer) = cleaned(settings, s, &got.headers, &kept[from..to]);
    let at = check.text.as_ref().or(check.no_text.as_ref()).and_then(|t| answer.body.find(t.as_str())).unwrap_or(0);
    let evidence = json!({
        "request": {"method": s.method, "url": address, "headers": sent.headers, "body": sent.body},
        "answer": {"status": got.status, "headers": answer.headers, "body": around(&answer.body, at, (from, kept.len() - to)), "bytes": got.body.len()},
        "check": check,
        "verdict": verdict.word(),
        "why": why,
    });
    Tried { verdict, why, evidence: Some(evidence.to_string()) }
}

/// A request as it is saved.
#[derive(Debug, Deserialize, Serialize)]
pub struct Saved {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body: String,
}

impl Saved {
    pub fn of(s: &Sending) -> Saved {
        Saved { method: s.method.clone(), url: s.url.to_string(), headers: s.headers.clone(), body: String::from_utf8_lossy(&s.body).into_owned() }
    }

    pub fn again(self) -> Result<Sending, String> {
        let url = Url::parse(&self.url).map_err(|e| format!("The saved address can't be read: {e}."))?;
        Ok(Sending { method: self.method, url, headers: self.headers, body: self.body.into_bytes() })
    }
}
