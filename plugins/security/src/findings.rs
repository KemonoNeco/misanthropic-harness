//! What counts as a finding: a request and a check that the harness can repeat. What an agent says about it is only its title.

use crate::gate::{Got, No, Sending};
use misan_harness::settings::Settings;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

/// What is kept of a body, around what was looked for.
const KEPT: usize = 4_000;
/// The answer of a server that is overloaded or broken says nothing about what was found.
const NO_ANSWER: &[u16] = &[408, 425, 429, 500, 502, 503, 504, 520, 521, 522, 523, 524];
/// Headers that hold what signs somebody in.
const SIGN_IN: &[&str] = &["authorization", "cookie", "proxy-authorization", "x-api-key", "x-auth-token"];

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
    pub fn is_whole(&self) -> Result<(), String> {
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

/// The values of cookies sign somebody in, so only their names and rules are kept.
pub fn header(settings: &Settings, name: &str, value: &str) -> String {
    if SIGN_IN.iter().any(|s| name.eq_ignore_ascii_case(s)) {
        return "[left out]".into();
    }
    if name.eq_ignore_ascii_case("set-cookie") {
        let (cookie, rest) = value.split_once(';').map_or((value, String::new()), |(c, r)| (c, format!(";{r}")));
        return clean(settings, &format!("{}=[left out]{rest}", cookie.split('=').next().unwrap_or_default()));
    }
    clean(settings, value)
}

/// Why this can't be sent again later from what is saved. Keys are never saved, so it must hold none.
pub fn repeatable(settings: &Settings, s: &Sending, check: &Check) -> Result<(), String> {
    if let Some((n, _)) = s.headers.iter().find(|(n, _)| SIGN_IN.iter().any(|h| n.eq_ignore_ascii_case(h))) {
        return Err(format!("A finding can't have the header {n}, since the harness saves nothing that signs somebody in, and could not repeat it."));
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
fn around(text: &str, at: usize) -> String {
    let from = text.floor_char_boundary(at.saturating_sub(KEPT / 2));
    let to = text.floor_char_boundary((from + KEPT).min(text.len()));
    let (before, after) = (from, text.len() - to);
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
    let is_no_answer = NO_ANSWER.contains(&got.status) && check.status != Some(got.status);
    // What was not loaded can hold the text all the same.
    let is_cut = got.cut && (check.no_text.is_some() || (fails.is_some() && check.text.is_some()));
    let (verdict, why) = match fails {
        _ if is_no_answer => (Verdict::Unclear, format!("the target answered with {}, which says that it doesn't work just now", got.status)),
        _ if is_cut => (Verdict::Unclear, "the answer is too long to look through all of it".into()),
        None => (Verdict::There, "all of the check holds".into()),
        Some(why) => (Verdict::Gone, why),
    };
    let clean = clean(settings, &body);
    let at = check.text.as_ref().or(check.no_text.as_ref()).and_then(|t| clean.find(t.as_str())).unwrap_or(0);
    let headers = |all: &[(String, String)]| all.iter().map(|(n, v)| format!("{n}: {}", header(settings, n, v))).collect::<Vec<_>>();
    let evidence = json!({
        "request": {"method": s.method, "url": clean(settings, s.url.as_str()), "headers": headers(&s.headers),
            "body": clean(settings, &String::from_utf8_lossy(&s.body))},
        "answer": {"status": got.status, "headers": headers(&got.headers), "body": around(&clean, at), "bytes": got.body.len()},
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
