//! What the owner can type to steer the bot, with the names of the window in the terminal. Each is a slash command of Discord, and also
//! works as a message that begins with `!`.

pub struct Command {
    pub name: &'static str,
    /// What can follow it. Empty if nothing can.
    pub takes: &'static str,
    pub about: &'static str,
    /// Whether it is about the conversation of a thread.
    pub in_thread: bool,
}

const fn command(name: &'static str, takes: &'static str, about: &'static str, in_thread: bool) -> Command {
    Command { name, takes, about, in_thread }
}

pub const ALL: &[Command] = &[
    command("stop", "", "end the work in this thread", true),
    command("clear", "", "begin anew in this thread, with an empty conversation", true),
    command("compact", "[what to keep]", "sum up the conversation to make room", true),
    command("model", "[name]", "show the models, or use another one everywhere", false),
    command("effort", "[level]", "how much the model thinks in this thread", true),
    command("resume", "[id]", "show saved conversations, or go on with one here", true),
    command("branch", "", "go on in a copy, and keep the conversation so far as it is", true),
    command("rename", "name", "give this conversation a name", true),
    command("good", "[why]", "note that my last answer was good. A thumbs up on any answer does the same", true),
    command("bad", "[style, content or refused, and why]", "note that my last answer was bad, as a thumbs down does", true),
    command("status", "", "the model, the conversation and how full it is", false),
    command("continue", "", "go on after an error or a limit", true),
    command("undo", "", "take the last message back, if nothing answered it yet", true),
    command("auto", "[on or off]", "only ask you about dangerous calls", false),
    command("learned", "", "what I learned lately from our conversations", false),
    command("undo-learned", "number", "take back something that I learned", false),
    command("tasks", "[stop name]", "the long tasks that I work on by myself, or end one", false),
    command("tools", "[show, keep, ask or remove, and a name]", "the tools that I wrote for myself, and which run without a question", false),
    command("mcp", "[show, keep or remove, and a name]", "the MCP servers that I proposed, and which start each time", false),
    command("traffic", "[id, goal, session or before]", "the newest web requests, or one of them. Only in private", false),
    command("goal", "[what]", "goals that agents work on until they are reached. !goal help shows all", false),
    command("decisions", "[filters, a number, or export NAME]", "who decided about each call: you, a rule, a model or a time limit. In private", false),
    command("channels", "[all or this]", "where I talk: in the whole server, or only in this channel", false),
    command("off", "", "unload the model, to free the memory of the computer", false),
    command("on", "", "load the model again", false),
    command("help", "", "all commands", false),
];

/// Other names that people try.
const ALSO: &[(&str, &str)] = &[("new", "clear"), ("reset", "clear"), ("models", "model"), ("sessions", "resume"), ("fork", "branch")];

/// The command that a message is, with what follows it. Anything else is a message for the agent.
pub fn read(text: &str) -> Option<(&'static Command, &str)> {
    let text = text.trim();
    let text = text.strip_prefix('!').or_else(|| text.strip_prefix('/'))?;
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let (word, rest) = (word.to_ascii_lowercase(), rest.trim());
    let name = ALSO.iter().find(|(also, _)| *also == word).map_or(word.as_str(), |(_, name)| name);
    ALL.iter().find(|c| c.name == name && (rest.is_empty() || !c.takes.is_empty())).map(|c| (c, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_commands_are_taken_for_commands() {
        let known = |t| read(t).map(|(c, rest)| (c.name, rest));
        assert_eq!(known(" !Off "), Some(("off", "")));
        assert_eq!(known("/model swift"), Some(("model", "swift")));
        assert_eq!(known("!compact the plan\nand names"), Some(("compact", "the plan\nand names")));
        assert_eq!(known("!goal pause 2"), Some(("goal", "pause 2")));
        assert_eq!(known("!new"), Some(("clear", "")));
        for message in ["", "!", "!wow", "off", "what does !off do?", "!off the record, I like it", "/usr/bin is full"] {
            assert_eq!(known(message), None, "{message}");
        }
    }

    #[test]
    fn discord_takes_the_names_and_descriptions() {
        assert!(ALL.iter().all(|c| c.name.chars().all(|c| c.is_ascii_lowercase() || c == '-') && c.about.len() <= 100 && c.takes.len() <= 100));
    }
}
