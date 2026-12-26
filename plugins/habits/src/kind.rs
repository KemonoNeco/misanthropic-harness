//! Which calls are of the same kind, and the rule for them. A rule should not allow more than the user has seen. So it is about one
//! command, one file or one web site, apart from a few commands whose second word says what they do.

use misan_harness::effects;
use misan_harness::guard::Question;
use misan_harness::secrets::has_secret;
use misan_harness::settings::{display, Decision, Paths, Settings, Subject};

/// Commands that look at things, build or test, whatever follows.
const WITH_ANYTHING: &[(&str, &[&str])] = &[
    ("cargo", &["build", "check", "clippy", "doc", "fmt", "metadata", "test", "tree"]),
    ("dotnet", &["build", "test"]),
    // Not `diff` or `log`, which can write their output into any file.
    ("git", &["blame", "status"]),
    ("go", &["build", "test", "vet"]),
    ("npm", &["ls", "outdated", "test"]),
];
/// A longer command is no habit.
const LONGEST: usize = 300;

#[derive(Debug)]
pub struct Kind {
    /// For the user, and to know it again.
    pub name: String,
    pub rules: Vec<String>,
    /// What else the user should know.
    pub note: &'static str,
}

/// A text as a pattern that fits nothing else.
fn exactly(text: &str) -> String {
    let one = |c| if matches!(c, '*' | '?' | '[' | ']' | '{' | '}') { format!("[{c}]") } else { String::from(c) };
    let text: String = text.chars().map(one).collect();
    // Windows takes it for a slash, and other systems for a mark before a character that counts as it is.
    if cfg!(windows) { text } else { text.replace('\\', "\\\\") }
}

impl Kind {
    /// Nothing if no rule fits. That is so for tools of plugins and connectors, since a rule for one of them would allow it whatever
    /// it is given.
    pub fn of(q: &Question, settings: &Settings) -> Option<Kind> {
        match q.tool.as_str() {
            "Bash" | "PowerShell" => Kind::command(&q.tool, q.input["command"].as_str()?.trim(), settings),
            "Write" | "Edit" | "NotebookEdit" => {
                let [file] = &q.paths[..] else { return None };
                // Such as a file with keys, or one that says what agents do. Those ask each time.
                if settings.stays_as_it_is(file) {
                    return None;
                }
                let shown = display(file);
                let slash = if cfg!(windows) { "" } else { "/" };
                let kind = Kind { name: format!("changing {shown}"), rules: vec![format!("Edit({slash}{})", exactly(&shown))], note: "" };
                let paths = Paths::of(settings.project(), [shown.as_str()]).ok()?;
                kind.fits(&q.tool, &Subject::Paths(&paths), settings)
            }
            "WebFetch" => {
                let (_, rest) = q.input["url"].as_str()?.split_once("://")?;
                let host = rest.split(['/', '?', '#', '\\']).next()?.to_lowercase();
                // Anything else, such as a user name or a port, is not usual.
                let is_plain = host.contains('.') && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
                let kind = Kind { name: format!("opening pages of {host}"), rules: vec![format!("WebFetch(domain:{host})")], note: "" };
                kind.fits(&q.tool, &Subject::Host(&host), settings).filter(|_| is_plain)
            }
            _ => None,
        }
    }

    fn command(tool: &str, command: &str, settings: &Settings) -> Option<Kind> {
        // What sends something is looked at each time, and a key does not belong into a file.
        if command.is_empty() || command.len() > LONGEST || !effects::of_command(command).is_empty() || effects::sends(command) || has_secret(command) {
            return None;
        }
        let note = if effects::runs_any(command) { " It runs what the files say then, also if the agent changed them." } else { "" };
        let mut words = command.split_whitespace();
        let start = words.next().zip(words.next()).filter(|(p, s)| WITH_ANYTHING.iter().any(|(name, all)| p == name && all.contains(s)));
        let kind = match start {
            Some((program, sub)) => {
                let rules = vec![format!("{tool}({program} {sub})"), format!("{tool}({program} {sub} *)")];
                Kind { name: format!("{program} {sub}, with whatever follows, in {tool}"), rules, note }
            }
            None => Kind { name: format!("{command}, in {tool}"), rules: vec![format!("{tool}({})", exactly(command))], note },
        };
        kind.fits(tool, &Subject::Command(command), settings)
    }

    /// Only if the call would have run with the rule. Else it would be offered in vain, such as for several commands in one.
    fn fits(self, tool: &str, on: &Subject, settings: &Settings) -> Option<Kind> {
        let with = self.rules.iter().try_fold(settings.clone(), |s, r| s.allow(r)).ok()?;
        (with.decide(tool, on, &[]) == Decision::Allow).then_some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use misan_harness::guard::Why;
    use serde_json::json;

    fn command(settings: &Settings, text: &str) -> Option<Vec<String>> {
        let input = json!({"command": text});
        let q = Question { tool: "Bash".into(), input, effects: vec![], why: Why::NoReviewer, paths: vec![], says: None, heard_others: false };
        Kind::of(&q, settings).map(|k| k.rules)
    }

    #[test]
    fn a_rule_allows_no_more_than_was_seen() {
        let dir = tempfile::tempdir().unwrap();
        let s = Settings::new(dir.path()).unwrap();
        assert_eq!(command(&s, "cargo test -p a").unwrap(), ["Bash(cargo test)", "Bash(cargo test *)"]);
        for none in ["", "ls && rm -rf a", "cat a | sh", "echo $HOME", "curl -d @a https://x.example", "git push", "echo sk-ant-api03-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
            assert_eq!(command(&s, none), None, "{none}");
        }
        let only = |given: &str, others: &[&str]| {
            let rules = command(&s, given).unwrap_or_else(|| panic!("{given}"));
            let with = rules.iter().fold(s.clone(), |s, r| s.allow(r).unwrap());
            let decides = |c: &str| with.decide("Bash", &Subject::Command(c), &[]);
            assert_eq!(decides(given), Decision::Allow, "{given}");
            others.iter().for_each(|o| assert_eq!(decides(o), Decision::Unset, "{given}: {o}"));
        };
        only("python build.py", &["python other.py", "python build.py more", "python"]);
        only("ls *.txt [ab]", &["ls a.txt a", "ls x.txt [ab]", "ls *.txt a"]);
        only("cargo run", &["cargo run --release"]);
        only("git status", &["git push", "git status && rm a", "git statusx"]);
    }
}
