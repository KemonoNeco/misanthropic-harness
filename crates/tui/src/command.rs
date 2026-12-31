//! The commands that the user can type after a `/`.

/// A command. A program can add some of its own, see [`Program::commands`](crate::Program::commands).
#[derive(Clone, Copy)]
pub struct Command {
    pub name: &'static str,
    /// What can follow it, for the help. Empty if nothing can.
    pub takes: &'static str,
    pub about: &'static str,
    /// What has to be there for it.
    pub(crate) needs: Needs,
}

impl Command {
    /// One of a program, with a name of small letters and hyphens. The window's own count before one of the same name.
    pub const fn new(name: &'static str, takes: &'static str, about: &'static str) -> Command {
        command(name, takes, about, Needs::Program)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Needs {
    Nothing,
    /// A program that can start sessions and make models.
    Program,
    /// A place where sessions are saved.
    Store,
    Both,
    /// A program that tells which folders were granted.
    Folders,
}

const fn command(name: &'static str, takes: &'static str, about: &'static str, needs: Needs) -> Command {
    Command { name, takes, about, needs }
}

pub const ALL: &[Command] = &[
    command("clear", "", "begin a new session with an empty conversation", Needs::Program),
    command("compact", "[what to keep]", "sum up the conversation to make room", Needs::Nothing),
    command("model", "[name]", "use another model from here on", Needs::Program),
    command("effort", "[level]", "how much the model thinks", Needs::Program),
    command("resume", "[id]", "go on with a saved session", Needs::Both),
    command("branch", "", "go on in a copy, and keep this session as it is", Needs::Both),
    command("folders", "[folder to take back]", "where it changes files without asking, to take that back", Needs::Folders),
    command("rename", "name", "give this session a name", Needs::Store),
    command("good", "[why]", "note that the last answer was good. Nothing of it goes to a model by itself", Needs::Store),
    command("bad", "[style, content or refused, and why]", "note that the last answer was bad", Needs::Store),
    command("status", "", "the model, the session and how full it is", Needs::Nothing),
    command("copy", "", "put the last answer on the clipboard", Needs::Nothing),
    command("continue", "", "go on after an error or a limit", Needs::Nothing),
    command("undo", "", "take the last message back, if nothing answered it yet", Needs::Nothing),
    command("help", "", "the commands and keys", Needs::Nothing),
    command("quit", "", "close the window", Needs::Nothing),
];

/// Other names that people try.
const ALSO: &[(&str, &str)] = &[("new", "clear"), ("exit", "quit"), ("sessions", "resume"), ("fork", "branch")];

/// Something that begins like a command.
pub enum Typed<'a> {
    Known(Command, &'a str),
    /// Nothing but one word after the `/`, and there is no such command.
    Unknown(&'a str),
    /// A message, such as one that begins with a path.
    Message,
}

/// `more` are those of the program.
pub fn read<'a>(text: &'a str, more: &[Command]) -> Typed<'a> {
    let Some(text) = text.trim().strip_prefix('/') else { return Typed::Message };
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let name = ALSO.iter().find(|(also, _)| *also == word).map_or(word, |(_, name)| name);
    match ALL.iter().chain(more).find(|c| c.name == name) {
        Some(c) => Typed::Known(*c, rest.trim()),
        None if rest.is_empty() && !word.is_empty() && word.chars().all(|c| c.is_ascii_lowercase() || c == '-') => Typed::Unknown(word),
        None => Typed::Message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_commands_are_taken_for_commands() {
        let known = |t| if let Typed::Known(c, rest) = read(t, &[]) { Some((c.name, rest.to_string())) } else { None };
        assert_eq!(known("/model  qwen3:8b "), Some(("model", "qwen3:8b".into())));
        assert_eq!(known("/compact the plan\nand names"), Some(("compact", "the plan\nand names".into())));
        assert_eq!(known("/new"), Some(("clear", "".into())));
        assert!(matches!(read("/clera", &[]), Typed::Unknown("clera")));
        for message in ["/", "/usr/bin is full", "/tmp has files", "/etc/hosts", "what does /clear do?"] {
            assert!(matches!(read(message, &[]), Typed::Message), "{message}");
        }
    }
}
