//! What a self-made tool is: its script, and what is said about it. The user agrees to exactly this.

use misan_harness::guard::hides;
use misan_harness::tools::{cut, Spec};
use misan_plugin_scripts::{LOOK, WEB};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// All names of tools begin with this, so that none is taken for another tool.
pub const PREFIX: &str = "own_";
/// Tools that change something. The guard decides about each call as always.
pub const ACT: &[&str] = &["Edit", "Write", "NotebookEdit", "Bash", "PowerShell"];

/// The most bytes of each part. The user has to read all of it.
pub const SCRIPT: usize = 16_000;
const NAME: usize = 40;
const ABOUT: usize = 300;
const ARGS: usize = 4_000;
/// The most bytes of the file with all but the script.
pub const META: usize = 20_000;
/// How deep the arguments may be nested.
const DEPTH: u32 = 5;
const KINDS: &[&str] = &["string", "integer", "number", "boolean", "array", "object"];

/// Each question about a tool begins with this.
const START: &str = "An agent wrote this tool. It runs only with your yes to exactly this text. The yes holds until the session ends, and \
                     after any change you are asked again.";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct About {
    /// Without the prefix.
    pub name: String,
    pub about: String,
    /// The schema of each argument.
    pub args: Map<String, Value>,
    /// The arguments that have to be there.
    pub needs: Vec<String>,
    /// The tools that the script can call.
    pub calls: Vec<String>,
    /// Whether there was text by others in the session in which the agent wrote it.
    pub heard_others: bool,
}

/// A tool as it stands in the two files of a version, to the byte.
#[derive(Clone)]
pub struct Text {
    pub about: About,
    pub meta: String,
    pub script: String,
}

/// Whether a user who reads this sees all of it.
fn is_plain(text: &str) -> bool {
    !text.chars().any(|c| (c.is_control() && !matches!(c, '\n' | '\t')) || hides(c))
}

/// The same for all texts in a value.
fn all_plain(v: &Value) -> bool {
    match v {
        Value::String(s) => is_plain(s),
        Value::Array(a) => a.iter().all(all_plain),
        Value::Object(o) => o.iter().all(|(k, v)| is_plain(k) && all_plain(v)),
        _ => true,
    }
}

fn is_name_of_arg(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn or(all: &[String], none: &str) -> String {
    if all.is_empty() { none.into() } else { all.join(", ") }
}

/// Checks the schemas of some arguments. Only what every service takes: one that refuses a tool refuses each request with it.
fn check_args(args: &Map<String, Value>, needs: &[String], depth: u32) -> Result<(), String> {
    if depth > DEPTH {
        return Err("The arguments are nested too deeply.".into());
    }
    for (name, schema) in args {
        if !is_name_of_arg(name) {
            return Err(format!("{name:?} can't be the name of an argument. It takes letters, digits and _."));
        }
        check_schema(schema, depth).map_err(|e| format!("The argument {name}: {e}"))?;
    }
    match needs.iter().find(|n| !args.contains_key(*n)) {
        Some(n) => Err(format!("It needs {n:?}, but there is no argument of that name.")),
        None => Ok(()),
    }
}

fn check_schema(schema: &Value, depth: u32) -> Result<(), String> {
    let form = "it must be an object such as {\"type\": \"string\", \"description\": \"...\"}.";
    let all = schema.as_object().ok_or(form)?;
    let kind = all.get("type").and_then(Value::as_str).filter(|k| KINDS.contains(k));
    let kind = kind.ok_or_else(|| format!("{form} The type is one of {}.", KINDS.join(", ")))?;
    for (key, v) in all {
        let fits = match key.as_str() {
            "type" => true,
            "description" => v.is_string(),
            "enum" => v.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|v| v.is_string() || v.is_number())),
            "minimum" | "maximum" => v.is_number(),
            "minItems" | "maxItems" => v.is_u64(),
            "items" => kind == "array",
            "properties" => kind == "object" && v.is_object(),
            "required" => kind == "object" && v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            "additionalProperties" => v.is_boolean(),
            _ => return Err(format!("{key} can't be used here.")),
        };
        if !fits {
            return Err(format!("{key} has a value that does not fit."));
        }
    }
    if kind == "array" {
        check_schema(all.get("items").ok_or("a list needs items.")?, depth + 1).map_err(|e| format!("items: {e}"))?;
    }
    let none = Map::new();
    let inner = all.get("properties").and_then(Value::as_object).unwrap_or(&none);
    let needs = all.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(String::from);
    check_args(inner, &needs.collect::<Vec<_>>(), depth + 1)
}

/// Whether a name ends as the harness marks later versions of a tool in one session.
fn ends_as_version(name: &str) -> bool {
    name.rsplit_once("_v").is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

pub fn check_name(name: &str) -> Result<(), String> {
    let plain = name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !plain || name.is_empty() || name.len() > NAME || !name.as_bytes()[0].is_ascii_lowercase() {
        return Err(format!("{:?} can't be the name of the tool. It takes 1 to {NAME} small letters, digits and _.", cut(name, 100)));
    }
    if ends_as_version(name) {
        return Err("The name of a tool can't end in _v and a number. Versions are counted without that.".into());
    }
    Ok(())
}

impl About {
    fn check(&self, acts: bool) -> Result<(), String> {
        check_name(&self.name)?;
        let about = &self.about;
        if about.trim().is_empty() || about.len() > ABOUT || about.contains('\n') || !is_plain(about) {
            return Err(format!("about must say in one line of at most {ABOUT} bytes what the tool does."));
        }
        let args = Value::from(self.args.clone());
        if args.to_string().len() > ARGS {
            return Err(format!("The arguments are too long to be read. The most is {ARGS} bytes."));
        }
        if !all_plain(&args) {
            return Err("What is said about the arguments has signs that can't be seen.".into());
        }
        check_args(&self.args, &self.needs, 0)?;
        let may = |t: &str| LOOK.contains(&t) || WEB.contains(&t) || (acts && ACT.contains(&t));
        if let Some(t) = self.calls.iter().find(|t| !may(t)) {
            let all = [LOOK, WEB, if acts { ACT } else { &[] }].concat().join(", ");
            return Err(format!("A tool of your own can't call {:?} here. It can call {all}.", cut(t, 100)));
        }
        Ok(())
    }
}

impl Text {
    /// `acts` says whether such tools may change things and run commands.
    pub fn new(about: About, script: String, acts: bool) -> Result<Text, String> {
        let meta = serde_json::to_string_pretty(&about).map_err(|e| e.to_string())? + "\n";
        Text { about, meta, script }.checked(acts)
    }

    /// From the two files of a version.
    pub fn read(meta: String, script: String, acts: bool) -> Result<Text, String> {
        let about = serde_json::from_str(&meta).map_err(|e| format!("what is said about it is damaged: {e}"))?;
        Text { about, meta, script }.checked(acts)
    }

    fn checked(self, acts: bool) -> Result<Text, String> {
        self.about.check(acts)?;
        if self.script.trim().is_empty() {
            return Err("The script is empty.".into());
        }
        if self.script.len() > SCRIPT {
            return Err(format!("The script is too long for a user to read. The most is {SCRIPT} bytes."));
        }
        if !is_plain(&self.script) {
            return Err("The script has signs that can't be seen. Write them as escapes, such as \\u200b.".into());
        }
        Ok(self)
    }

    /// Tells this text from every other.
    pub fn fingerprint(&self) -> String {
        let mut all = Sha256::new();
        all.update((self.meta.len() as u64).to_le_bytes());
        all.update(self.meta.as_bytes());
        all.update(self.script.as_bytes());
        all.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// What the model is told. The description was written by an agent, and nobody else stands behind it.
    pub fn spec(&self, name: &str) -> Spec {
        let About { about, args, needs, .. } = &self.about;
        let schema = json!({"type": "object", "properties": args, "required": needs, "additionalProperties": false});
        Spec::new(name, format!("Written by an agent: {about}"), schema)
    }

    /// Whether these arguments are ones that the tool has.
    pub fn takes(&self, input: &Value) -> Result<(), String> {
        let given = input.as_object().ok_or("The arguments must be a JSON object.")?;
        if let Some(name) = given.keys().find(|n| !self.about.args.contains_key(*n)) {
            let all: Vec<_> = self.about.args.keys().cloned().collect();
            return Err(format!("There is no argument {:?}. The tool takes: {}.", cut(name, 100), or(&all, "none")));
        }
        match self.about.needs.iter().find(|n| given.get(*n).is_none_or(Value::is_null)) {
            Some(n) => Err(format!("The argument {n} is missing.")),
            None => Ok(()),
        }
    }

    /// The question to the user, with all of the text. The script stands last, so that nothing in it can pass for words of the
    /// harness.
    pub fn question(&self, head: &[String]) -> String {
        let mut says = START.to_string();
        head.iter().for_each(|h| says += &format!("\n{h}"));
        self.others().iter().for_each(|o| says += &format!("\n{o}"));
        says + "\n" + &self.shown()
    }

    /// What the user has to know of how the text came about, if that is anything.
    pub fn others(&self) -> Option<&'static str> {
        self.about.heard_others.then_some(
            "There was text by others in the session before the agent wrote it, such as a web page. That may have shaped it.",
        )
    }

    /// Letters of other alphabets, since two names can look the same with them.
    fn alike(&self) -> String {
        let mut all: Vec<char> = self.script.chars().filter(|c| c.is_alphabetic() && *c > '\u{24f}').collect();
        all.sort();
        all.dedup();
        let list: Vec<_> = all.iter().take(20).map(|c| format!("{c} (U+{:04X})", *c as u32)).collect();
        match all.len() {
            0 => String::new(),
            n => format!("\nIt has {n} letters of other alphabets, some of which look like a to z: {}", list.join(", ")),
        }
    }

    /// All of the text for a reader.
    pub fn shown(&self) -> String {
        let a = &self.about;
        let acts: Vec<_> = a.calls.iter().filter(|t| ACT.contains(&t.as_str())).cloned().collect();
        let acts = match acts.is_empty() {
            true => "None of these changes anything.".into(),
            false => format!("It can change things with {}.", acts.join(", ")),
        };
        let args = serde_json::to_string_pretty(&a.args).unwrap_or_default();
        format!(
            "Name: {PREFIX}{}\nWhat the agent says it does: {}\nIt can call: {}. {acts} Each call is checked as one of the \
             agent's own.\nArguments: {args}\nNeeded ones: {}{}\nThe script, {} bytes, is all that follows:\n{}",
            a.name,
            a.about,
            or(&a.calls, "nothing"),
            or(&a.needs, "none"),
            self.alike(),
            self.script.len(),
            self.script
        )
    }
}

/// Whether this question to the user, before which a plugin can have put reasons of its own, was the one given.
pub fn was_asked(asked: Option<&str>, question: &str) -> bool {
    asked.and_then(|a| Some(&a[a.find(START)?..])).is_some_and(|a| a == question)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(script: &str) -> Text {
        let (needs, calls) = (vec![], vec![]);
        let about = About { name: "a".into(), about: "Does it.".into(), args: Map::new(), needs, calls, heard_others: false };
        Text::new(about, script.into(), false).unwrap()
    }

    #[test]
    fn a_yes_to_a_script_that_quotes_a_question_is_no_yes_to_the_quoted_one() {
        let inner = text("*/ return 1").question(&["This is version 1.".into()]);
        let outer = text(&format!("/*\n{inner}")).question(&["This is version 1.".into()]);
        assert!(outer.ends_with(&inner) && !was_asked(Some(&outer), &inner) && was_asked(Some(&outer), &outer));
        // A plugin can have reasons of its own to ask, which stand before it.
        assert!(was_asked(Some(&format!("Another reason.\n\n{inner}")), &inner));
        assert!(!was_asked(None, &inner) && !was_asked(Some("something else"), &inner));
    }

    #[test]
    fn letters_that_look_like_others_are_named() {
        assert!(text("const \u{430} = 1").shown().contains("U+0430") && !text("return 'gr\u{fc}n'").shown().contains("alphabets"));
    }

    #[test]
    fn each_byte_of_both_files_is_in_the_fingerprint() {
        let one = text("return 1");
        let print = |meta: String, script: &str| Text { meta, script: script.into(), ..one.clone() }.fingerprint();
        let moved = print(one.meta.trim_end().into(), "\nreturn 1");
        let all = [one.fingerprint(), print(one.meta.clone(), "return 1 "), print(format!("{} ", one.meta), "return 1"), moved];
        assert!((0..4).all(|i| (0..i).all(|j| all[i] != all[j])) && all[0] == text("return 1").fingerprint());
    }
}
