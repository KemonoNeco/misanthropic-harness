//! Keeps keys and passwords out of the environment of the programs that the harness starts, and out of what the model,
//! the record and saved sessions get to see.
//!
//! This prevents accidents. It is no wall: a command runs as the user, and can still read a file that holds a key.

use crate::secrets::{has_secret, keys, unescaped};
use std::borrow::Cow;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};

/// Which variables the user wants to pass on although they hold a key.
#[derive(Clone, Debug, Default)]
pub struct Env {
    /// A variable, and the program that it is for. Without one it goes to all.
    pass: Vec<(Option<String>, String)>,
    /// What commands get besides.
    more: Vec<(String, String)>,
    pub(crate) hidden: Hidden,
}

/// Shorter values turn up in other words too often to be hidden.
const SHORTEST: usize = 8;
/// Lower-case letters alone are taken for a plain word below this. App passwords are 16 of them.
const PLAIN_WORD: usize = 16;

fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// Whether this can be the name of a variable. The standard library panics when one that can't is removed. An error about it should not
/// repeat it, since somebody may have put the key itself there, such as with `NAME=KEY`.
pub fn is_variable(name: &str) -> bool {
    !name.is_empty() && !name.contains(['=', '\0'])
}

/// Whether a variable of this name usually holds a key or password.
pub fn named_like_a_key(name: &str) -> bool {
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

/// The words with the form of a key, also where an escape such as `%20` stands before one.
fn keys_in(value: &str) -> Vec<String> {
    let plain = unescaped(value);
    [Some(value), plain.as_deref()].into_iter().flatten().flat_map(keys).map(String::from).collect()
}

fn lossy(s: &OsStr) -> Cow<'_, str> {
    s.to_string_lossy()
}

impl Env {
    /// The same without any key that the user passes on, for a program that they did not choose themselves.
    pub(crate) fn bare(&self) -> Env {
        Env { pass: vec![], more: vec![], hidden: self.hidden.clone() }
    }

    /// Learns which keys the program itself has.
    pub(crate) fn new() -> Env {
        let env = Env::default();
        for (name, value) in std::env::vars_os() {
            let (name, value) = (lossy(&name), lossy(&value));
            if !holds_key(&name, &value) {
                continue;
            }
            env.hidden.learn(&name, &value);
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

    /// Gives commands this variable too.
    pub(crate) fn give(&mut self, name: String, value: String) {
        if holds_key(&name, &value) {
            self.hidden.learn(&name, &value);
        }
        self.more.push((name, value));
    }

    /// Sets what commands get besides. Call this after [`strip`](Self::strip).
    pub(crate) fn add_to(&self, c: &mut tokio::process::Command) {
        c.envs(self.more.iter().map(|(n, v)| (n, v)));
    }

    /// Takes the keys out of what a program is started with. Call this before the variables are set that it should have.
    pub(crate) fn strip(&self, c: &mut tokio::process::Command, programs: &[String]) {
        for name in self.left_out(programs) {
            c.env_remove(name);
        }
    }
}

/// Whether this can be hidden in any text. One that is short, or a plain word, would take other text with it.
pub(crate) fn can_be_hidden(value: &str) -> bool {
    value.len() >= SHORTEST && (value.len() >= PLAIN_WORD || !value.chars().all(|c| c.is_ascii_lowercase()))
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
    /// The same for a variable or header of an MCP server, if its name or form says that it is a key.
    pub(crate) fn learn_if_key(&self, name: &str, value: &str) {
        let low = name.to_lowercase();
        // Not `AUTHOR` or `AUTH_MODE`.
        let is_login = low.contains("authorization") || low.split(['-', '_']).next_back().is_some_and(|w| matches!(w, "auth" | "cookie"));
        if is_login || holds_key(name, value) {
            // As in `Authorization: Bearer x`.
            self.learn(name, value.split_once(' ').filter(|(kind, _)| kind.chars().all(char::is_alphabetic)).map_or(value, |(_, key)| key));
        }
    }

    /// Learns what to hide of a variable with a key. Of an address with a password, the rest stays readable.
    fn learn(&self, name: &str, value: &str) {
        match &passwords(value)[..] {
            [] => self.add(name, value),
            all => all.iter().copied().chain(keys_in(value).iter().map(String::as_str)).for_each(|p| self.add(name, p)),
        }
    }

    /// Hides this value from now on, and each key or password inside it, which can also stand alone.
    pub fn add(&self, name: &str, value: &str) {
        self.add_one(name, value);
        passwords(value).into_iter().for_each(|p| self.add_one(name, p));
        keys_in(value).iter().for_each(|k| self.add_one(name, k));
    }

    /// One that is short, or a plain word, would take other text with it and stays.
    fn add_one(&self, name: &str, value: &str) {
        let value = value.trim();
        if !can_be_hidden(value) {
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

    /// Whether nobody else has this list any more, so that nothing can be added to it.
    pub(crate) fn is_left(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }

    /// Takes over what the other hides and this does not yet.
    pub(crate) fn joins(&self, other: &Hidden) {
        let new = other.0.read().unwrap_or_else(PoisonError::into_inner).clone();
        let mut all = self.0.write().unwrap_or_else(PoisonError::into_inner);
        for (name, value) in new {
            if !all.iter().any(|(_, v)| *v == value) {
                all.push((name, value));
            }
        }
        all.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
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
    pub(crate) fn begun(&self, text: &str) -> usize {
        let all = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let part = |value: &str| {
            let most = text.len().min(value.len() - 1);
            (1..=most).rev().find(|n| value.is_char_boundary(*n) && text.ends_with(&value[..*n])).unwrap_or(0)
        };
        all.iter().map(|(_, v)| part(v)).max().unwrap_or(0)
    }

    /// How many bytes at the start may be the end of a key.
    pub(crate) fn ended(&self, text: &str) -> usize {
        let all = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let part = |value: &str| {
            let most = text.len().min(value.len() - 1);
            let fits = |n: &usize| value.is_char_boundary(value.len() - n) && text.starts_with(&value[value.len() - n..]);
            (1..=most).rev().find(fits).unwrap_or(0)
        };
        all.iter().map(|(_, v)| part(v)).max().unwrap_or(0)
    }
}

/// Hides keys in a text that arrives in pieces, since a key can be cut in two.
#[derive(Default)]
pub(crate) struct Veil {
    hidden: Hidden,
    /// What may be the start of a key, as it came, also where it holds a shorter key already.
    rest: String,
}

impl Veil {
    pub fn new(hidden: &Hidden) -> Veil {
        Veil { hidden: hidden.clone(), rest: String::new() }
    }

    /// What can be shown so far.
    pub fn add(&mut self, text: &str) -> String {
        let raw = std::mem::take(&mut self.rest) + text;
        let (before, begun) = raw.split_at(raw.len() - self.hidden.begun(&raw));
        if begun.is_empty() {
            return self.hidden.hide(raw);
        }
        let (shown, mut all) = (self.hidden.hide(before.into()), self.hidden.hide(raw.clone()));
        if all == shown.clone() + &self.hidden.hide(begun.into()) {
            self.rest = begun.into();
            return shown;
        }
        // A whole key reaches into what may be the start of another, so it can't be cut there.
        self.rest = all.split_off(all.len() - self.hidden.begun(&all));
        all
    }

    /// What was held back.
    pub fn end(&mut self) -> String {
        self.hidden.hide(std::mem::take(&mut self.rest))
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
    fn a_key_inside_a_longer_value_is_hidden_wherever_it_stands() {
        let (gh, sk) = (format!("ghp_{}", "a1B2".repeat(9)), format!("sk-{}", "c3d4".repeat(9)));
        let hidden = Hidden::default();
        hidden.learn("REMOTE", &format!("https://{gh}@github.com/some-owner/repository"));
        hidden.learn("HEADERS", &format!("Authorization: Bearer {sk}"));
        hidden.learn("BOTH", &format!("postgres://some_user:geheim-pw1@database.internal/x?key=sk-{}", "e5f6".repeat(9)));
        hidden.learn("ESCAPED", &format!("Authorization=Bearer%20sk-{}", "g7h8".repeat(9)));
        hidden.learn("SHORTPW", "redis://admin:pw1@cache.internal");
        hidden.add("FROM_A_FILE", "mysql://some_user:other-pw-2@database.internal/x");
        for (text, shown) in [
            (gh.clone(), "[hidden: REMOTE]"),
            (format!("x {sk}."), "x [hidden: HEADERS]."),
            (format!("sk-{}", "e5f6".repeat(9)), "[hidden: BOTH]"),
            (format!("sk-{}", "g7h8".repeat(9)), "[hidden: ESCAPED]"),
            ("geheim-pw1".into(), "[hidden: BOTH]"),
            ("other-pw-2".into(), "[hidden: FROM_A_FILE]"),
        ] {
            assert_eq!(hidden.hide(text), shown);
        }
        // Words of the value, names of hosts and users, and short passwords stay.
        let plain = "Authorization Bearer github.com some-owner repository postgres some_user database.internal admin pw1";
        assert_eq!(hidden.hide(plain.into()), plain);
        for mark in hidden.marks() {
            assert!(["REMOTE", "HEADERS", "BOTH", "ESCAPED", "SHORTPW", "FROM_A_FILE"].iter().any(|n| mark.contains(n)));
        }
    }

    #[test]
    fn a_long_password_of_lower_case_letters_is_hidden_and_a_short_word_is_not() {
        let hidden = Hidden::default();
        hidden.learn("APP_PASSWORD", "abcdwxyzqrstmnop");
        hidden.learn("SHORT_PASSWORD", "abcdwxyzqrstmno");
        hidden.learn("DATABASE_URL", "postgres://me:qwertyuiopasdfgh@db/x");
        let text = "abcdwxyzqrstmnop abcdwxyzqrstmno qwertyuiopasdfgh";
        let shown = "[hidden: APP_PASSWORD] abcdwxyzqrstmno [hidden: DATABASE_URL]";
        assert_eq!(hidden.hide(text.into()), shown);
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

    #[test]
    fn a_key_that_starts_like_a_longer_one_does_not_uncover_the_rest_of_it() {
        let hidden = Hidden::default();
        hidden.add("LONG", "Pw-1234567-production");
        hidden.add("SHORT", "Pw-1234567");
        let show = |pieces: &[&str]| {
            let mut veil = Veil::new(&hidden);
            let mut all: String = pieces.iter().map(|p| veil.add(p)).collect();
            all += &veil.end();
            all
        };
        assert_eq!(show(&["a Pw-1234567", "-production b"]), "a [hidden: LONG] b");
        assert_eq!(show(&["a Pw-1234567", "-prod", "uction b"]), "a [hidden: LONG] b");
        // The short one alone is hidden too, at the end and before other text.
        assert_eq!(show(&["a Pw-1234567"]), "a [hidden: SHORT]");
        assert_eq!(show(&["a Pw-1234567", "-pro b"]), "a [hidden: SHORT]-pro b");
        // One that ends like it starts is whole, though its end could be the start of another.
        hidden.add("ROUND", "xyz-9-xyz");
        assert_eq!(show(&["a xyz-9-xyz", " b"]), "a [hidden: ROUND] b");
    }
}
