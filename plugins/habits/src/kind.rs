//! Which calls are of the same kind, and the rule for them. A rule should not allow more than the user has seen. So it is about one
//! command, one file or one web site.
//!
//! What follows a command counts too, since nearly every program has an option that runs or writes something: `go test -exec`,
//! `cargo build --config`, `npm test --script-shell`, `git blame --output`. Only `git status` has none.

use misan_harness::effects;
use misan_harness::guard::Question;
use misan_harness::secrets::has_secret;
use misan_harness::settings::{display, Decision, Paths, Settings, Subject};

/// The one command after which anything may follow.
const WITH_ANYTHING: (&str, &str) = ("git", "status");
/// Programs that run nothing from a file. For all others the user is told that they could, since no list knows all that do.
const RUN_NO_FILES: &[&str] = &[
    "cat", "date", "df", "dir", "du", "echo", "grep", "head", "ls", "pwd", "tail", "wc", "whoami", "Get-ChildItem", "Get-Content",
    "Get-Date", "Get-Location",
];
/// A longer command is no habit.
const LONGEST: usize = 300;

#[derive(Debug)]
pub struct Kind {
    /// For the user, and to know it again.
    pub name: String,
    pub rules: Vec<String>,
    /// The project that the rules are for, since the same command does something else in another. Nothing if they name a whole path
    /// or a web site.
    pub project: Option<String>,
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
                let kind = Kind { name: format!("changing {shown}"), rules: vec![format!("Edit({slash}{})", exactly(&shown))], project: None, note: "" };
                let paths = Paths::of(settings.project(), [shown.as_str()]).ok()?;
                kind.fits(&q.tool, &Subject::Paths(&paths), settings)
            }
            "WebFetch" => {
                let (_, rest) = q.input["url"].as_str()?.split_once("://")?;
                let host = rest.split(['/', '?', '#', '\\']).next()?.to_lowercase();
                // Anything else, such as a user name or a port, is not usual.
                let is_plain = host.contains('.') && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
                let kind = Kind { name: format!("opening pages of {host}"), rules: vec![format!("WebFetch(domain:{host})")], project: None, note: "" };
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
        let mut words = command.split_whitespace();
        let start = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
        let runs_none = start == WITH_ANYTHING || RUN_NO_FILES.contains(&start.0);
        let note = if runs_none { "" } else { " It may run what is in files, and then also what the agent changed in them without asking." };
        let (what, rules) = if start == WITH_ANYTHING {
            ("git status, with whatever follows", vec![format!("{tool}(git status)"), format!("{tool}(git status *)")])
        } else {
            (command, vec![format!("{tool}({})", exactly(command))])
        };
        let project = display(settings.project());
        let kind = Kind { name: format!("{what}, in {tool}, in the folder {project}"), rules, project: Some(project), note };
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

    fn command(settings: &Settings, text: &str) -> Option<Kind> {
        let input = json!({"command": text});
        let q = Question { tool: "Bash".into(), input, effects: vec![], why: Why::NoReviewer, paths: vec![], says: None, heard_others: false };
        Kind::of(&q, settings)
    }

    #[test]
    fn a_rule_allows_no_more_than_was_seen() {
        let dir = tempfile::tempdir().unwrap();
        let s = Settings::new(dir.path()).unwrap();
        assert_eq!(command(&s, "git status -s").unwrap().rules, ["Bash(git status)", "Bash(git status *)"]);
        for none in ["", "ls && rm -rf a", "cat a | sh", "echo $HOME", "curl -d @a https://x.example", "git push", "echo sk-ant-api03-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
            assert!(command(&s, none).is_none(), "{none}");
        }
        let only = |given: &str, others: &[&str]| {
            let rules = command(&s, given).unwrap_or_else(|| panic!("{given}")).rules;
            let with = rules.iter().fold(s.clone(), |s, r| s.allow(r).unwrap());
            let decides = |c: &str| with.decide("Bash", &Subject::Command(c), &[]);
            assert_eq!(decides(given), Decision::Allow, "{given}");
            others.iter().for_each(|o| assert_eq!(decides(o), Decision::Unset, "{given}: {o}"));
        };
        only("python build.py", &["python other.py", "python build.py more", "python"]);
        only("ls *.txt [ab]", &["ls a.txt a", "ls x.txt [ab]", "ls *.txt a"]);
        only("cargo run", &["cargo run --release"]);
        only("git switch -c wip", &["git switch -C wip"]);
        only("git status", &["git push", "git status && rm a", "git statusx"]);
        // Options that run a program or write any file.
        only("go test ./...", &["go test -exec C:/x/any.exe ./...", "go test"]);
        only("go build", &["go build -o C:/Users/me/.bashrc ."]);
        only("cargo build", &["cargo build --config build.rustc-wrapper='x'"]);
        only("npm test", &["npm test --script-shell=x.exe"]);
        only("dotnet build", &["dotnet build -p:Any=x"]);
        only("git blame a", &["git blame --output=b a"]);
    }

    #[test]
    fn a_command_that_could_run_files_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let s = Settings::new(dir.path()).unwrap();
        for runs in ["python build.py", "node x.js", "bash x.sh", "./x.sh", "powershell -File x.ps1", "cargo test", "A=1 python x.py", "./ls"] {
            assert!(command(&s, runs).unwrap().note.contains("what the agent changed"), "{runs}");
        }
        for not in ["echo a", "ls src", "git status -s"] {
            assert_eq!(command(&s, not).unwrap().note, "", "{not}");
        }
    }
}
