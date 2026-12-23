//! Keeps keys and passwords out of the environment of the programs that the harness starts, and out of what the model,
//! the record and saved sessions get to see.
//!
//! This prevents accidents. It is no wall: a command runs as the user, and can still read a file that holds a key.

use crate::secrets::has_secret;
use std::borrow::Cow;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};

/// Which variables the user wants to pass on although they hold a key.
#[derive(Clone, Debug, Default)]
pub struct Env {
    /// A variable, and the program that it is for. Without one it goes to all.
    pass: Vec<(Option<String>, String)>,
    pub(crate) hidden: Hidden,
}

/// Shorter values turn up in other words too often to be hidden.
const SHORTEST: usize = 8;

fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// Whether a variable of this name usually holds a key or password.
fn named_like_a_key(name: &str) -> bool {
    const WORDS: &[&str] = &[
        "KEY", "KEYS", "APIKEY", "TOKEN", "TOKENS", "SECRET", "SECRETS", "PASSWORD", "PASSWD", "PASSPHRASE", "PASS",
        "CREDENTIAL", "CREDENTIALS", "PAT",
    ];
    const ENDS: &[&str] = &["APIKEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD"];
    // These say something about a key, or where it is.
    const ABOUT: &[&str] = &["PATH", "FILE", "DIR", "URL", "NAME", "SOCK", "LIMIT", "COUNT", "SIZE", "TIMEOUT", "TYPE"];
    let name = name.to_uppercase();
    let words: Vec<_> = name.split(['_', '-', '.']).collect();
    // GIT_CONFIG_KEY_0 is the name of a setting.
    let about = words.last().is_some_and(|w| ABOUT.contains(w)) || name.starts_with("MAX_") || name.starts_with("GIT_CONFIG_KEY_");
    !about && words.iter().any(|w| WORDS.contains(w) || ENDS.iter().any(|e| w.ends_with(e)))
}

/// The passwords of addresses such as `postgres://me:secret@host`.
fn passwords(value: &str) -> Vec<&str> {
    let one = |(at, _): (usize, &str)| {
        let rest = &value[at + 3..];
        let end = rest.find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#')).unwrap_or(rest.len());
        let (user, _) = rest[..end].rsplit_once('@')?;
        user.split_once(':').map(|(_, password)| password).filter(|p| !p.is_empty())
    };
    value.match_indices("://").filter_map(one).collect()
}

fn holds_key(name: &str, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    // The place of a file with keys, such as GOOGLE_APPLICATION_CREDENTIALS, is no key.
    let named = named_like_a_key(name) && !(Path::new(value).is_absolute() && Path::new(value).exists());
    named || has_secret(value) || !passwords(value).is_empty()
}

fn lossy(s: &OsStr) -> Cow<'_, str> {
    s.to_string_lossy()
}

impl Env {
    /// Learns which keys the program itself has.
    pub(crate) fn new() -> Env {
        let env = Env::default();
        for (name, value) in std::env::vars_os() {
            let (name, value) = (lossy(&name), lossy(&value));
            if !holds_key(&name, &value) {
                continue;
            }
            match &passwords(&value)[..] {
                [] => env.hidden.add(&name, &value),
                all => all.iter().for_each(|p| env.hidden.add(&name, p)),
            }
        }
        env
    }

    pub(crate) fn pass(&mut self, program: Option<&str>, name: &str) {
        self.pass.push((program.map(str::to_lowercase), name.into()));
    }

    fn passes(&self, name: &str, programs: &[String]) -> bool {
        let to = |p: &Option<String>| p.as_ref().is_none_or(|p| programs.contains(p));
        self.pass.iter().any(|(program, n)| same(n, name) && to(program))
    }

    /// The variables of this program that hold a key and that these programs, in lower case, don't get.
    pub fn left_out(&self, programs: &[String]) -> Vec<String> {
        let all = std::env::vars_os().map(|(n, v)| (lossy(&n).into_owned(), lossy(&v).into_owned()));
        let mut names: Vec<_> =
            all.filter(|(n, v)| holds_key(n, v) && !self.passes(n, programs)).map(|(n, _)| n).collect();
        // Git fails if one of the settings that it was told to expect is missing.
        const COUNT: &str = "GIT_CONFIG_COUNT";
        if names.iter().any(|n| n.starts_with("GIT_CONFIG_VALUE_")) && std::env::var_os(COUNT).is_some() {
            names.push(COUNT.into());
        }
        names.sort();
        names
    }

    /// Takes the keys out of what a program is started with. Call this before the variables are set that it should have.
    pub(crate) fn strip(&self, c: &mut tokio::process::Command, programs: &[String]) {
        for name in self.left_out(programs) {
            c.env_remove(name);
        }
    }
}

/// What stands where a key was.
fn mark(name: &str) -> String {
    format!("[hidden: {name}]")
}

/// Values of keys that nobody else should see. All copies share the same list.
#[derive(Clone, Default)]
pub struct Hidden(Arc<RwLock<Vec<(String, String)>>>);

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Hidden({})", self.0.read().unwrap_or_else(PoisonError::into_inner).len())
    }
}

impl Hidden {
    /// Hides this value from now on. One that is short, or a plain word, would take other text with it and stays.
    pub fn add(&self, name: &str, value: &str) {
        let value = value.trim();
        if value.len() < SHORTEST || value.chars().all(|c| c.is_ascii_lowercase()) {
            return;
        }
        let mut all = self.0.write().unwrap_or_else(PoisonError::into_inner);
        // As it is, and as it stands in JSON.
        let json = serde_json::Value::from(value).to_string();
        for form in [value, &json[1..json.len() - 1]] {
            if !all.iter().any(|(_, v)| v == form) {
                all.push((name.into(), form.into()));
            }
        }
        // The longest first, since one can be a part of another.
        all.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
    }

    /// Whether this is a copy of the same list.
    pub(crate) fn same(&self, other: &Hidden) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// What `hide` can put in place of a key.
    pub(crate) fn marks(&self) -> Vec<String> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).iter().map(|(name, _)| mark(name)).collect()
    }

    /// The text with the name of each key in place of its value.
    pub fn hide(&self, text: String) -> String {
        let all = self.0.read().unwrap_or_else(PoisonError::into_inner);
        all.iter().fold(text, |text, (name, value)| {
            if text.contains(value.as_str()) { text.replace(value.as_str(), &mark(name)) } else { text }
        })
    }

    /// How many bytes at the end may be the start of a key.
    fn begun(&self, text: &str) -> usize {
        let all = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let part = |value: &str| {
            let most = text.len().min(value.len() - 1);
            (1..=most).rev().find(|n| value.is_char_boundary(*n) && text.ends_with(&value[..*n])).unwrap_or(0)
        };
        all.iter().map(|(_, v)| part(v)).max().unwrap_or(0)
    }
}

/// Hides keys in a text that arrives in pieces, since a key can be cut in two.
#[derive(Default)]
pub(crate) struct Veil {
    hidden: Hidden,
    rest: String,
}

impl Veil {
    pub fn new(hidden: &Hidden) -> Veil {
        Veil { hidden: hidden.clone(), rest: String::new() }
    }

    /// What can be shown so far.
    pub fn add(&mut self, text: &str) -> String {
        let mut text = self.hidden.hide(std::mem::take(&mut self.rest) + text);
        self.rest = text.split_off(text.len() - self.hidden.begun(&text));
        text
    }

    /// What was held back.
    pub fn end(&mut self) -> String {
        std::mem::take(&mut self.rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_known_by_name_or_form() {
        let key = format!("sk-{}", "a1b2".repeat(8));
        for (name, value) in [
            ("OPENAI_API_KEY", "x"), ("GH_TOKEN", "x"), ("npm_config_authToken", "x"), ("DB_PASSWORD", "x"), ("SOME", &key),
            ("DATABASE_URL", "postgres://me:geheim@db/x"), ("aws_secret_access_key", "x"),
        ] {
            assert!(holds_key(name, value), "{name}");
        }
        for (name, value) in [
            ("PATH", "/bin"), ("PWD", "/x"), ("MONKEY", "x"), ("MAX_TOKENS", "5"), ("SSH_AUTH_SOCK", "/x"), ("KEY_FILE", "/x"),
            ("HOME", "/root"), ("TOKEN", ""), ("PROXY", "http://localhost:80"), ("TOKENIZERS_PARALLELISM", "false"),
            ("GOOGLE_APPLICATION_CREDENTIALS", env!("CARGO_MANIFEST_DIR")),
        ] {
            assert!(!holds_key(name, value), "{name}");
        }
    }

    #[test]
    fn a_key_in_pieces_is_hidden() {
        let hidden = Hidden::default();
        hidden.add("K", "abc12345xyz");
        hidden.add("SHORT", "abc");
        let mut veil = Veil::new(&hidden);
        let mut all = String::new();
        for piece in ["one abc", "123", "45xyz two abc", " three abc1"] {
            all += &veil.add(piece);
            assert!(!all.contains("abc12345"));
        }
        all += &veil.end();
        assert_eq!(all, "one [hidden: K] two abc three abc1");
    }
}
