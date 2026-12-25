//! What a request holds, how large it can be, and how it has to look for the model that gets it.

use crate::tiers::About;
use misan_harness::guard::stamp;
use misan_harness::model::{Message, Native, Reply, Request, ToolCall};
use std::borrow::Cow;

/// What the connections may add to each part, such as marks around a notice, and to the whole request.
const AROUND_PART: u64 = 300;
const AROUND_ALL: u64 = 2_000;

/// How much a request holds, in bytes, and how many pictures.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Size {
    bytes: u64,
    parts: u64,
    pub pictures: u64,
}

impl Size {
    pub fn of(r: &Request) -> Size {
        let mut s = Size { bytes: r.system.len() as u64, parts: r.tools.len() as u64, pictures: 0 };
        let mut add = |n: usize| s.bytes += n as u64;
        for t in r.tools {
            add(t.name.len() + t.description.len() + t.schema.to_string().len());
        }
        for m in r.messages {
            s.parts += 1;
            match m {
                Message::User(t) | Message::Note(t) => add(t.len()),
                Message::Assistant(r) => {
                    add(r.text.len() + r.native.as_ref().map_or(0, |n| n.value.to_string().len()));
                    s.parts += r.calls.len() as u64;
                    r.calls.iter().for_each(|c| add(c.id.len() + c.name.len() + c.input.to_string().len()));
                }
                Message::Results(all) => {
                    s.parts += all.len() as u64;
                    s.pictures += all.iter().map(|r| r.images.len() as u64).sum::<u64>();
                    all.iter().for_each(|r| add(r.id.len() + r.text.len()));
                }
            }
        }
        s
    }

    /// More tokens than the request can have. No token is shorter than a byte, and no model takes more than it holds.
    pub fn most_tokens(&self, about: &About) -> u64 {
        let pictures = self.pictures.saturating_mul(about.picture_tokens);
        (self.bytes + self.parts * AROUND_PART + AROUND_ALL).saturating_add(pictures).min(about.window)
    }

    /// Whether the model probably holds it. When a task starts there has to be room for the work, and the guess is a high one.
    pub fn fits(&self, about: &About, starts: bool) -> bool {
        let pictures = self.pictures * about.picture_tokens.min(1_500);
        match starts {
            true => self.bytes / 3 + pictures <= about.window / 8 * 7,
            false => self.bytes / 4 + pictures <= about.window,
        }
    }
}

/// The messages as this model may get them. A native part of a reply only goes back to the model that made it, since another
/// one rejects it or takes it for its own thoughts. Any other gets the text, the calls and their results.
pub(crate) fn for_model<'a>(messages: &'a [Message], about: &About) -> Cow<'a, [Message]> {
    let changes = |m: &Message| match m {
        Message::Assistant(r) => r.native.is_some(),
        Message::Results(all) => !about.sees && all.iter().any(|r| !r.images.is_empty()),
        _ => false,
    };
    if !messages.iter().any(changes) {
        return messages.into();
    }
    let mut messages = messages.to_vec();
    for m in &mut messages {
        match m {
            Message::Assistant(r) => r.native = r.native.take().and_then(|n| own(n, &about.name)),
            Message::Results(all) if !about.sees => {
                for r in all {
                    if !std::mem::take(&mut r.images).is_empty() {
                        r.text.push_str("\n[A picture was left out here, since this model can't see pictures.]");
                    }
                }
            }
            _ => {}
        }
    }
    messages.into()
}

/// Notes in a reply which of the models it is from. This is saved with the conversation, so it also holds after a restart.
/// Two services can have a model of the same name, so that name alone does not tell.
pub(crate) fn mark(reply: &mut Reply, name: &str) {
    if let Some(n) = &mut reply.native {
        n.model = format!("{name}/{}", n.model);
    }
}

fn own(mut n: Native, name: &str) -> Option<Native> {
    n.model = n.model.strip_prefix(name)?.strip_prefix('/')?.into();
    Some(n)
}

/// The last message of whoever gives the agent its tasks.
pub(crate) fn last_task(messages: &[Message]) -> Option<(usize, &str)> {
    messages.iter().enumerate().rev().find_map(|(i, m)| match m {
        Message::User(t) => Some((i, t.as_str())),
        _ => None,
    })
}

/// Stands for a call with these arguments.
pub(crate) fn call(tool: &str, input: &serde_json::Value) -> u64 {
    stamp(format!("{tool} {input}").as_bytes())
}

/// How many of the newest steps in a row went wrong.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Run {
    /// All that was tried in each of these steps failed.
    pub errors: usize,
    /// Each of these steps made the same calls and got the same results.
    pub same: usize,
}

impl Run {
    /// Looks at the steps since the last message by the user. A call that was refused is no failure of the model: another one
    /// would not be allowed to do it either.
    pub fn of(messages: &[Message], refused: impl Fn(u64) -> bool) -> Run {
        let (mut run, mut first) = (Run::default(), None);
        let (mut all_errors, mut all_same) = (true, true);
        let start = last_task(messages).map_or(0, |(i, _)| i);
        let mut results = None;
        for m in messages[start..].iter().rev() {
            match m {
                Message::Results(all) => results = Some(all),
                Message::Assistant(r) => {
                    let Some(results) = results.take() else { continue };
                    let was = |id: &str| r.calls.iter().find(|c| c.id == id).is_some_and(|c| refused(call(&c.name, &c.input)));
                    let mut tried = results.iter().filter(|r| !was(&r.id)).peekable();
                    // Nothing was tried in a step where all was refused.
                    if tried.peek().is_some() {
                        all_errors &= tried.all(|r| r.error);
                        run.errors += all_errors as usize;
                    }
                    let one = |c: &ToolCall| call(&c.name, &c.input);
                    let step = (r.calls.iter().map(one).collect::<Vec<_>>(), results.iter().map(|r| &r.text).collect::<Vec<_>>());
                    all_same &= first.as_ref().is_none_or(|f| *f == step);
                    run.same += all_same as usize;
                    first.get_or_insert(step);
                }
                _ => {}
            }
        }
        run
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiers::{Level, Place};
    use misan_harness::model::ToolResult;
    use serde_json::json;

    fn step(input: u64, text: &str, error: bool) -> [Message; 2] {
        let c = ToolCall { id: format!("c{input}"), name: "T".into(), input: json!(input) };
        let result = ToolResult { id: c.id.clone(), text: text.into(), error, images: vec![], loaded: vec![] };
        [Message::Assistant(Reply { calls: vec![c], ..Reply::default() }), Message::Results(vec![result])]
    }

    fn talk(steps: impl IntoIterator<Item = [Message; 2]>) -> Vec<Message> {
        [Message::User("go".into())].into_iter().chain(steps.into_iter().flatten()).collect()
    }

    #[test]
    fn errors_and_repeats_in_a_row_are_counted_and_refusals_are_not() {
        let run = |m: &[Message]| Run::of(m, |_| false);
        assert_eq!(run(&talk([])), Run::default());
        let m = talk([step(1, "a", true), step(2, "b", false), step(3, "c", true), step(4, "d", true)]);
        assert_eq!(run(&m), Run { errors: 2, same: 1 });
        assert_eq!(Run::of(&m, |c| c == call("T", &json!(3))).errors, 1);
        assert_eq!(run(&talk((0..3).map(|_| step(1, "a", false)))), Run { errors: 0, same: 3 });
        // A new message by the user is a new start.
        let mut m = talk((0..3).map(|_| step(1, "a", true)));
        m.push(Message::User("on".into()));
        assert_eq!(run(&m), Run::default());
    }

    #[test]
    fn a_request_never_has_more_tokens_than_was_thought() {
        let about = About::new("a", Place::Here, 100_000, 1_000, Level::Hard);
        let messages = [Message::User("ä".repeat(1_000))];
        let r = Request { system: "s", tools: &[], messages: &messages, max_output: None };
        assert!(Size::of(&r).most_tokens(&about) >= 2_001);
        let messages = [Message::User("a".repeat(1_000_000))];
        let size = Size::of(&Request { messages: &messages, ..r });
        assert_eq!(size.most_tokens(&about), 100_000);
        assert!(!size.fits(&about, false));
    }
}
