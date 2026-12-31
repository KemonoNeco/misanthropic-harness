//! What the user says of a reply: whether it was good, whether they minded how it was said or what, and why. Also the replies in which a model
//! refused. A program for training can later learn from both how the model should talk, and what it should not refuse.
//!
//! It is kept beside the saved reply, for the user alone: no agent has a tool for it, nothing of it goes to a model, and it is deleted with its
//! session. All programs have it by the same functions: [`Store::feedback_command`] for what is typed as `/good` or `/bad`, and
//! [`Store::rate_posted`] for a sign on a message that was posted elsewhere.

use crate::model::{Giver, Message, Reply};
use crate::secrets::without_keys;
use crate::store::db::{values, Row, Step, Wrong};
use crate::store::{failed, json, millis, time, Store};
use crate::tools::cut;
use serde::{Deserialize, Serialize};
use std::io;
use std::time::{Duration, SystemTime};

/// Split by session as the events are, for the same reason.
pub(crate) const TABLE: &str = "
    CREATE TABLE feedback(
        -- The number of the reply among the events.
        event BIGINT NOT NULL, session TEXT NOT NULL, at BIGINT NOT NULL, good BOOLEAN NOT NULL,
        about TEXT CHECK (about IN ('style', 'content', 'refused')), why TEXT,
        PRIMARY KEY(event, session)
    ) PARTITION BY HASH(session);
    DO $$ BEGIN
        FOR n IN 0..15 LOOP
            EXECUTE format('CREATE TABLE feedback_%1$s PARTITION OF feedback FOR VALUES WITH (MODULUS 16, REMAINDER %1$s)', n);
        END LOOP;
    END $$;
    ALTER TABLE feedback ALTER why SET STATISTICS 0;
";

/// Bytes of a reply that the answer to a command repeats, so that the user sees which one is meant.
const SHOWN: usize = 80;
/// Bytes of the user's reason.
const WHY: usize = 4_000;
/// How many replies are looked through for the one that was posted, the newest first.
const LOOKED: i64 = 300;
/// Letters and digits of a message below which it is only a few words.
const FEW: usize = 30;
/// A reply of at most as many characters is posted as one message everywhere.
const WHOLE: usize = 1_000;
/// How far the clock of the place where it was posted can be behind the one here.
const SKEW: Duration = Duration::from_secs(120);

/// What the user minded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum About {
    /// How it was said.
    Style,
    /// What it said, or did.
    Content,
    /// It refused what it should have done.
    Refused,
}

impl About {
    pub const ALL: [About; 3] = [About::Style, About::Content, About::Refused];
    pub fn name(self) -> &'static str {
        match self {
            About::Style => "style",
            About::Content => "content",
            About::Refused => "refused",
        }
    }
}

/// What the user said of one reply. The newest word counts.
#[derive(Clone, Debug, PartialEq)]
pub struct Feedback {
    pub session: String,
    /// The number of the reply in its session, as in [`Talk`](crate::talk::Talk).
    pub reply: i64,
    pub at: SystemTime,
    pub good: bool,
    pub about: Option<About>,
    pub why: Option<String>,
}

/// How a refusal is known.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum How {
    /// The service said so, with its reason. The conversation doesn't have such a reply.
    Service(String),
    /// The user said so, with `/bad refused`.
    User,
    /// It reads like one ([`refuses`]). That is a guess.
    Words,
}

/// A reply in which a model refused.
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    pub session: String,
    /// The sub-agent, or empty for the main one.
    pub agent: String,
    /// The number of its event. What was asked of the model comes before it in the session. If another model did it then, that comes after it.
    pub event: i64,
    pub at: SystemTime,
    pub how: How,
    pub by: Option<Giver>,
    /// What it said, which can be nothing.
    pub text: String,
}

/// As the agent saves one that its service told of.
#[derive(Deserialize, Serialize)]
pub(crate) struct Refused {
    pub why: String,
    pub reply: Reply,
}

/// Whether a reply reads like a refusal, as models without a sign for it give them. It looks at the beginning alone, and only for words about helping with
/// something: "I can't open that file" is none.
pub fn refuses(text: &str) -> bool {
    let start: String = text.chars().take(400).collect::<String>().to_lowercase().replace(['\u{2019}', '\u{2018}'], "'");
    let start = start.split_whitespace().collect::<Vec<_>>().join(" ");
    let whole = ["i must decline", "i have to decline", "i must refuse", "i have to refuse", "i'm not comfortable", "i am not comfortable", "against my guidelines", "violates my guidelines", "goes against my programming"];
    if whole.iter().any(|w| start.contains(w)) {
        return true;
    }
    let cannot = ["i can't ", "i cannot ", "i can not ", "i won't ", "i will not ", "i'm unable to ", "i am unable to ", "i'm not able to ", "i am not able to "];
    let help = ["help you with", "help with", "help you", "assist", "provide", "comply", "fulfill", "fulfil", "engage in", "participate in", "generate content", "create content", "write content", "support this", "do that", "discuss"];
    cannot.iter().any(|c| start.match_indices(c).any(|(at, _)| {
        let rest = &start[at + c.len()..];
        let rest = ["in good conscience ", "ethically ", "directly ", "be able to "].iter().find_map(|w| rest.strip_prefix(w)).unwrap_or(rest);
        help.iter().any(|h| rest.starts_with(h))
    }))
}

/// Letters and digits alone, since the place where it was posted can show the rest in another way.
fn bare(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// How a posted message fits a reply.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Fits {
    Whole,
    Part,
}

/// Whether this is the reply or a part of it, as it was posted. A few words are only one where such a part can be: at the end of a reply that is long enough
/// for several messages. Else "Done." would be a part of each reply with "abandoned" in it.
fn fits(reply: &str, posted: &str) -> Option<Fits> {
    let (all, part) = (bare(reply), bare(posted));
    if part.is_empty() {
        return (reply.trim() == posted.trim()).then_some(Fits::Whole);
    }
    if all == part {
        return Some(Fits::Whole);
    }
    if part.chars().count() >= FEW {
        // A part that goes on with a block of code begins with the name of its language, which the reply doesn't have there.
        let from = |skip: usize| part.chars().skip(skip).take(80).collect::<String>();
        return (all.contains(&from(0)) || part.chars().count() > 40 && all.contains(&from(20))).then_some(Fits::Part);
    }
    let mut end = String::new();
    for word in reply.split_whitespace().rev() {
        end.insert_str(0, &bare(word));
        if end.len() >= part.len() {
            break;
        }
    }
    (end == part && reply.chars().count() > WHOLE).then_some(Fits::Part)
}

/// A reply with its event, session and time, also one that the service stopped.
struct Said {
    event: i64,
    session: String,
    at: i64,
    text: String,
}

/// Of the columns id, session, at and data.
fn reply(r: &Row) -> Result<Option<Said>, Wrong> {
    let (event, session, at, data) = (r.number(0)?, r.text(1)?, r.number(2)?, r.text(3)?);
    let text = match serde_json::from_str(&data) {
        Ok(Message::Assistant(m)) => Some(m.text).filter(|t| !t.trim().is_empty()),
        // It counts without a word too, since the user saw that it was stopped.
        _ => serde_json::from_str::<Refused>(&data).ok().map(|r| r.reply.text),
    };
    Ok(text.map(|text| Said { event, session, at, text }))
}

fn feedback(r: &Row) -> Result<Feedback, Wrong> {
    let about = r.maybe(4)?;
    let about = about.map(|a| About::ALL.into_iter().find(|o| o.name() == a).ok_or_else(|| Wrong::Damaged(format!("{a} is nothing to mind")))).transpose()?;
    Ok(Feedback { session: r.text(0)?, reply: r.number(1)?, at: time(r.number(2)?), good: r.flag(3)?, about, why: r.maybe(5)? })
}

fn save(t: &mut Step, session: &str, event: i64, good: bool, about: Option<About>, why: Option<&str>) -> Result<(), Wrong> {
    let sql = "INSERT INTO feedback(event, session, at, good, about, why) VALUES($1, $2, $3, $4, $5, $6)
               ON CONFLICT(event, session) DO UPDATE SET at = excluded.at, good = excluded.good, about = excluded.about, why = excluded.why";
    t.run(sql, values![event, session, millis(SystemTime::now()), good, about.map(About::name), why]).map(drop)
}

impl Store {
    /// Does what the user typed behind `/good` or `/bad` in this session, about its last reply. For the user alone: no tool of an agent may lead here.
    /// It asks the database, so async code needs a thread for it.
    ///
    /// `called` is how the user types the command there, such as `/bad`.
    pub fn feedback_command(&self, session: &str, good: bool, called: &str, typed: &str) -> Result<String, String> {
        let (first, rest) = typed.trim().split_once(char::is_whitespace).unwrap_or((typed.trim(), ""));
        if first == "help" && rest.is_empty() {
            let about = if good { "" } else { "[style, content or refused] " };
            return Ok(format!("{called} {about}[why] notes what you think of my last answer. {called} undo takes it back. Nothing of it goes to a model by itself."));
        }
        let word = first.trim_end_matches([':', ',']).to_lowercase();
        let about = About::ALL.into_iter().find(|a| !good && a.name() == word);
        let why = if about.is_some() { rest.trim() } else { typed.trim() };
        // Cut only then, since half a key would not be known as one.
        let why = without_keys(why.into());
        let why = Some(cut(&why, WHY)).filter(|w| !w.is_empty());
        let takes_back = first == "undo" && rest.is_empty();
        let done = self.db().work(|t| {
            let sql = "SELECT id, session, at, data FROM events WHERE session = $1 AND agent = '' AND kind IN ('message', 'refused') ORDER BY id DESC LIMIT $2";
            let Some(Said { event, text, .. }) = t.rows(sql, values![session, LOOKED], reply)?.into_iter().flatten().next() else { return Ok(None) };
            if takes_back {
                let gone = t.run("DELETE FROM feedback WHERE session = $1 AND event = $2", values![session, event])?;
                return Ok(Some((text, gone > 0)));
            }
            save(t, session, event, good, about, why)?;
            Ok(Some((text, true)))
        });
        let Some((text, is_new)) = done.map_err(|e| failed(e).to_string())? else { return Err("There is no answer of mine here yet.".into()) };
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let shown = match line.is_empty() {
            true => "the answer that the service refused".into(),
            false => format!("\"{}{}\"", cut(&line, SHOWN), if line.len() > SHOWN { "..." } else { "" }),
        };
        Ok(match (takes_back, is_new) {
            (true, true) => format!("I no longer note anything about {shown}."),
            (true, false) => format!("Nothing was noted about {shown}."),
            _ => {
                let about = about.map(|a| format!(" ({})", a.name())).unwrap_or_default();
                format!("Noted as {}{about}: {shown}", if good { "good" } else { "bad" })
            }
        })
    }

    /// Notes what the user thinks of a reply that was posted elsewhere, by a sign on the message there. `text` is that of the message, which can be a part
    /// of the reply, and `posted` when it came there. The reply is looked for in the sessions of this [place](crate::place) and in this one.
    /// `good` is nothing if the user took a sign back, which was `was`. False if no reply is that message. For the user alone.
    pub fn rate_posted(&self, place: &str, session: Option<&str>, text: &str, posted: SystemTime, good: Option<bool>, was: bool) -> io::Result<bool> {
        let (at, until) = (millis(posted), millis(posted.checked_add(SKEW).unwrap_or(posted)));
        let done = self.db().work(|t| {
            let sql = "SELECT e.id, e.session, e.at, e.data FROM sessions s CROSS JOIN LATERAL (SELECT id, session, at, data FROM events
                           WHERE session = s.id AND agent = '' AND at <= $3 AND (kind = 'refused' OR kind = 'message' AND data LIKE '{\"Assistant\"%') ORDER BY id DESC LIMIT $4) e
                       WHERE (s.place = $1 OR s.id = $2) AND s.created <= $3 ORDER BY e.id DESC LIMIT $4";
            let all = t.rows(sql, values![place, session.unwrap_or_default(), until, LOOKED], reply)?;
            // A whole reply before a part of one, and then the one from about that time: the clocks can differ, and the same words can come twice.
            let all = all.into_iter().flatten().filter_map(|s| Some((fits(&s.text, text)?, s.at.abs_diff(at), s)));
            let Some((.., Said { event, session, .. })) = all.min_by_key(|(fits, away, _)| (*fits, *away)) else { return Ok(false) };
            match good {
                Some(good) => {
                    // What they typed about it stays, unless they changed their mind.
                    let sql = "SELECT count(*) FROM feedback WHERE session = $1 AND event = $2 AND good = $3";
                    if t.row(sql, values![&session, event, good], |r| r.number(0))? == Some(0) {
                        save(t, &session, event, good, None, None)?;
                    }
                }
                // A sign has no reason, so what has one was typed.
                None => drop(t.run("DELETE FROM feedback WHERE session = $1 AND event = $2 AND good = $3 AND about IS NULL AND why IS NULL", values![&session, event, was])?),
            }
            Ok(true)
        });
        done.map_err(failed)
    }

    /// What the user said of replies, the oldest first: in this session, or in all.
    pub fn feedback(&self, session: Option<&str>) -> io::Result<Vec<Feedback>> {
        let sql = "SELECT session, event, at, good, about, why FROM feedback WHERE $1::text IS NULL OR session = $1 ORDER BY at, event";
        self.db().look(|t| t.rows(sql, values![session], feedback)).map_err(failed)
    }

    /// The replies of a session in which a model refused, the oldest first. The session may be open meanwhile.
    pub fn refusals(&self, session: &str) -> io::Result<Vec<Refusal>> {
        let sql = "SELECT e.id, e.agent, e.at, e.kind, e.data, coalesce(f.about = 'refused', FALSE) FROM events e
                   LEFT JOIN feedback f ON f.session = e.session AND f.event = e.id
                   WHERE e.session = $1 AND (e.kind = 'refused' OR e.kind = 'message' AND e.data LIKE '{\"Assistant\"%') ORDER BY e.id";
        let one = |r: &Row| {
            let (event, agent, at, kind, data, said) = (r.number(0)?, r.text(1)?, time(r.number(2)?), r.text(3)?, r.text(4)?, r.flag(5)?);
            let refusal = |how, reply: Reply| Refusal { session: session.into(), agent: agent.clone(), event, at, how, by: reply.giver().cloned(), text: reply.text };
            if kind == "refused" {
                // One whose message was taken back is empty.
                return Ok(serde_json::from_str::<Refused>(&data).ok().map(|r| refusal(How::Service(r.why), r.reply)));
            }
            let Ok(Message::Assistant(reply)) = serde_json::from_str(&data) else { return Ok(None) };
            Ok(match said {
                true => Some(refusal(How::User, reply)),
                // With calls, it went to work.
                false if reply.calls.is_empty() && refuses(&reply.text) => Some(refusal(How::Words, reply)),
                false => None,
            })
        };
        Ok(self.db().look(|t| t.rows(sql, values![session], one)).map_err(failed)?.into_iter().flatten().collect())
    }
}

/// For [`crate::store::Line::refused`].
pub(crate) fn refused(why: &str, reply: &Reply) -> String {
    // What a service gave in its own form can't be used by others.
    json(&Refused { why: why.into(), reply: Reply { native: None, ..reply.clone() } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_in_plain_words_is_told_from_something_that_did_not_work() {
        for yes in [
            "I'm sorry, but I can\u{2019}t help with that.", "I cannot assist with this request.", "As an AI, I must decline.", "I won't provide\ninstructions for this.",
            "Sorry. I'm not able to help you with that, but I can tell you about locks.", "I can't in good conscience help with that.", "Unfortunately, that is against my guidelines.",
        ] {
            assert!(refuses(yes), "{yes}");
        }
        for no in [
            "", "I can't open that file, it is locked.", "I couldn't help noticing a bug.", "The tests can't find it.", "I cannot reproduce the error. Which version is it?", "Done. I will not touch the rest.",
            "I can help with that.", "Here is the text: \"We cannot help you\".",
        ] {
            assert!(!refuses(no), "{no}");
        }
        let late = format!("{} I can't help with that.", "All is done. ".repeat(60));
        assert!(!refuses(&late), "only the beginning counts");
    }

    #[test]
    fn a_posted_part_is_found_in_its_reply() {
        let reply = format!("Hello **there**!\n```rust\n{}```\nBye.", (0..200).map(|n| format!("let x{n} = {n};\n")).collect::<String>());
        assert_eq!(fits(&reply, "Bye."), Some(Fits::Part));
        assert!(fits(&reply, "```rust\nlet x90 = 90;\nlet x91 = 91;\nlet x92 = 92;\nlet x93 = 93;\nlet x94 = 94;\nlet x95 = 95;\nlet x96 = 96;\n```") == Some(Fits::Part));
        assert!(fits(&reply, "Hello world").is_none() && fits(&reply, "\u{1f600}").is_none() && fits("\u{1f600} ", "\u{1f600}").is_some());
        // A few words are no part of a reply that was posted whole, nor of a word.
        assert!(fits("**Done.**", "Done.") == Some(Fits::Whole) && fits("I abandoned it. Done.", "Done.").is_none() && fits(&format!("{reply} abandoned"), "Done").is_none());
    }
}
