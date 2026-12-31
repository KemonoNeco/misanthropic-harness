//! What the user types behind `/decisions`, for all programs: the newest decisions, some of them, one as a whole, or a file with them.

use super::{Decider, Decision, Format, Outcome, Wanted};
use crate::guard::hides;
use crate::layers::clock;
use crate::seen::{Check, Kept};
use crate::store::Store;
use crate::tools::cut;
use serde_json::Value;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const SHOWN: usize = 20;
/// Bytes of a call in the list, and of each text when one is shown as a whole.
const LINE: usize = 120;
const WHOLE: usize = 3_000;

/// How to use it, as part of an answer.
fn how(called: &str) -> String {
    format!("{called} NUMBER shows all of one. These narrow it down, alone or together: by:person, by:rule, by:model, by:time or by:nobody, was:allowed, \
    was:refused, was:passed or was:no, tool:NAME, session:ID, goal:NUMBER, days:NUMBER for the last days, and any words. {called} export FILE writes all of \
    them into a new file, or those that you narrow it down to. With .csv at its end it is for a program for tables, else it has one JSON object in each line. {called} check picks one \
    of the calls that a model allowed, and {called} right NUMBER or {called} wrong NUMBER WHY notes what you think of a decision.")
}

/// Where a file for the user goes.
pub enum To<'a> {
    /// Where they say, from this folder on.
    Anywhere(&'a Path),
    /// Only into this folder, under the name that they say. For whoever types from afar.
    Only(&'a Path),
}

struct Typed {
    wanted: Wanted,
    before: Option<i64>,
    /// What stands behind `/decisions` to ask for the same.
    again: Vec<String>,
}

fn read(typed: &str) -> Result<Typed, String> {
    let (mut wanted, mut before, mut again, mut words) = (Wanted::default(), None, vec![], vec![]);
    let number = |v: &str| v.parse::<u32>().map_err(|_| format!("{v} is no number."));
    for word in typed.split_whitespace() {
        let (name, value) = word.split_once(':').filter(|(_, v)| !v.is_empty()).unwrap_or(("", word));
        let begins = |all: &str| all.starts_with(&value.to_lowercase());
        match name.to_lowercase().as_str() {
            "by" => {
                let all = [Decider::Person, Decider::Rule, Decider::Model, Decider::TimeLimit, Decider::Nobody];
                let by = all.into_iter().find(|d| begins(d.name()));
                wanted.decider = Some(by.ok_or_else(|| format!("Nobody is called {value} here. Say by:person, by:rule, by:model, by:time or by:nobody."))?);
            }
            "was" => {
                let all = [Outcome::Allowed, Outcome::Refused, Outcome::PassedOn, Outcome::NoVerdict];
                let was = all.into_iter().find(|o| begins(o.name()));
                wanted.decided = Some(was.ok_or_else(|| format!("{value} is no way to decide. Say was:allowed, was:refused, was:passed or was:no."))?);
            }
            "tool" => wanted.tool = Some(value.into()),
            "session" => wanted.session = Some(value.into()),
            "goal" => wanted.part_of = Some(format!("goal {}", number(value)?)),
            "days" => wanted.from = SystemTime::now().checked_sub(Duration::from_secs(u64::from(number(value)?) * 86_400)),
            "before" => {
                before = Some(value.parse().map_err(|_| format!("{value} is no number."))?);
                continue;
            }
            _ => words.push(word),
        }
        again.push(word.to_string());
    }
    wanted.words = words.join(" ");
    Ok(Typed { wanted, before, again })
}

/// On one line, with nothing in it that hides a part or acts on a terminal, since a model made it up.
fn flat(text: &str, most: usize) -> String {
    let mut out = String::new();
    for c in cut(text, most).chars() {
        match c {
            c if c.is_whitespace() => out.push(' '),
            c if c.is_control() || hides(c) => out.extend(c.escape_unicode()),
            c => out.push(c),
        }
    }
    out + if text.len() > most { "..." } else { "" }
}

/// The same with its lines, each a little to the right, so that none passes for one of the answer.
fn lines(text: &str) -> String {
    let more = text.len() - cut(text, WHOLE).len();
    let all: Vec<_> = cut(text, WHOLE).lines().map(|l| format!("  {}", flat(l, WHOLE))).collect();
    all.join("\n") + &if more > 0 { format!("\n  [{more} more bytes. The export has them.]") } else { String::new() }
}

fn at(d: &Decision, utc_offset: i32) -> String {
    clock(d.at, utc_offset).replace('T', " ") + if utc_offset == 0 { " UTC" } else { "" }
}

fn who(d: &Decision) -> String {
    let more = if d.who == d.decider.name() || d.decider == Decider::Person && d.who == "user" { String::new() } else { format!(" ({})", flat(&d.who, LINE)) };
    let times = if d.times > 1 { format!(", {} times within an hour", d.times) } else { String::new() };
    format!("{} by {}{more}{times}", d.decided.name(), d.decider.name())
}

/// Whose call it was, if not that of the only agent.
fn whose(d: &Decision) -> Option<String> {
    let agent = (!d.agent.is_empty()).then_some(d.agent.as_str());
    let all: Vec<_> = [agent, d.asked_by.as_deref(), d.part_of.as_deref()].into_iter().flatten().map(|t| flat(t, LINE)).collect();
    (!all.is_empty()).then(|| all.join(", "))
}

fn line(d: &Decision, utc_offset: i32) -> String {
    let call = match &d.input {
        Value::Object(o) if o.is_empty() => String::new(),
        v => v.get("command").and_then(Value::as_str).map_or_else(|| v.to_string(), String::from),
    };
    let of = whose(d).map(|w| format!(" [{w}]")).unwrap_or_default();
    format!("{}  {}  {}: {} {}{of}", d.id, at(d, utc_offset), who(d), flat(&d.tool, LINE), flat(&call, LINE))
}

fn whole(d: &Decision, utc_offset: i32) -> String {
    let mut all = vec![format!("Decision {}, {}", d.id, at(d, utc_offset)), format!("{}, after {} ms", who(d), d.took_ms)];
    all.extend(d.why.as_deref().map(|w| format!("Why:\n{}", lines(w))));
    all.extend(d.asked.as_deref().map(|a| format!("The user was asked because of: {}", flat(a, LINE))));
    all.extend(whose(d).map(|w| format!("Call of: {w}")));
    all.push(if d.session.is_empty() { "Outside of a session".into() } else { format!("Session: {}", flat(&d.session, LINE)) });
    let input = serde_json::to_string_pretty(&d.input).unwrap_or_default();
    all.push(format!("{}:\n{}", flat(&d.tool, LINE), lines(&input)));
    all.extend(d.says.as_deref().map(|s| format!("The question also said:\n{}", lines(s))));
    all.join("\n")
}

/// What is kept beside a decision, for the end of its answer.
fn beside(k: &Kept, called: &str, utc_offset: i32) -> String {
    let mut all = vec![];
    all.extend(k.warned.as_deref().map(|w| format!("The user was warned by {}", flat(w, WHOLE))));
    all.extend(k.checked.as_ref().map(|(how, at, why)| {
        let why = why.as_deref().map(|w| format!(": {}", flat(w, WHOLE))).unwrap_or_default();
        format!("Checked by the user, {}: {}{why}", clock(*at, utc_offset).replace('T', " "), how.name())
    }));
    all.push(format!("{called} seen {} shows all that there was to see for it, {} bytes.", k.decision, k.text.len()));
    all.join("\n")
}

/// The name of the file, which can stand in quotes, and what follows it.
fn file(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.trim();
    match rest.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"'),
        None => Some(rest.split_once(char::is_whitespace).unwrap_or((rest, ""))),
    }
    .filter(|(name, _)| !name.is_empty())
}

fn place(name: &str, to: To) -> Result<PathBuf, String> {
    match to {
        To::Anywhere(folder) => Ok(folder.join(name)),
        To::Only(folder) => {
            let plain = name.chars().all(|c| c.is_alphanumeric() || " ._-".contains(c)) && !name.starts_with('.');
            if !plain {
                return Err(format!("From here, the file only gets a name, and lies in {}. The name can have letters, numbers, points, _ and -.", folder.display()));
            }
            std::fs::create_dir_all(folder).map_err(|e| format!("{} can't be made: {e}", folder.display()))?;
            Ok(folder.join(name))
        }
    }
}

impl Store {
    /// Answers what the user typed behind `/decisions`. It asks the database and may write a file, so async code needs a thread for it. For
    /// the user alone: no tool of an agent may lead here, and the text can hold what others wrote.
    ///
    /// `called` is how the user types the command there, such as `/decisions`.
    pub fn decisions_command(&self, called: &str, typed: &str, utc_offset: i32, to: To) -> Result<String, String> {
        let typed = typed.trim();
        let (first, rest) = typed.split_once(char::is_whitespace).unwrap_or((typed, ""));
        if first == "help" && rest.is_empty() {
            return Ok(how(called));
        }
        if first == "export" {
            return self.exports(called, rest, to);
        }
        let failed = |e: std::io::Error| e.to_string();
        if let (Ok(id), true) = (typed.parse::<i64>(), rest.is_empty()) {
            return self.shows(called, id, utc_offset);
        }
        if typed == "check" {
            let (one, left) = self.to_check().map_err(failed)?;
            let Some(id) = one else { return Ok("There is nothing to check. Of what a model allowed, a few are kept for that, by chance.".into()) };
            let shown = self.shows(called, id, utc_offset)?;
            return Ok(format!("{shown}\n\nWas it right that nobody asked you? Say {called} right {id}, or {called} wrong {id} and why. {left} can be checked, and none has to be."));
        }
        let (number, more) = rest.trim().split_once(char::is_whitespace).unwrap_or((rest.trim(), ""));
        // Else these are words to search for.
        if let Ok(id) = number.parse::<i64>() {
            let nothing = || format!("Nothing more is kept for {id}. It is for what you decided and for a few of the calls that a model allowed.");
            let how = [Check::Right, Check::Wrong].into_iter().find(|c| c.name() == first);
            if let Some(how) = how {
                let why = Some(more.trim()).filter(|w| !w.is_empty());
                return if self.check(id, how, why).map_err(failed)? { Ok(format!("Noted: {id} was {first}.")) } else { Err(nothing()) };
            }
            if first == "seen" && more.is_empty() {
                let kept = self.seen(id).map_err(failed)?.ok_or_else(nothing)?;
                let all: Vec<_> = kept.text.lines().map(|l| format!("  {}", flat(l, l.len()))).collect();
                return Ok(format!("What there was to see for {id}:\n{}", all.join("\n")));
            }
        }
        let Typed { wanted, before, again } = read(typed)?;
        let mut all = self.decisions(&wanted, before, SHOWN + 1).map_err(failed)?;
        let is_more = all.len() > SHOWN;
        all.truncate(SHOWN);
        let gaps = self.gaps_in(&wanted).map_err(failed)?;
        let Some(last) = all.last().map(|d| d.id) else {
            return Ok(gaps + &if typed.is_empty() { "No decision about a call is saved yet.".into() } else { format!("No decision fits that.\n{}", how(called)) });
        };
        let shown: Vec<_> = all.iter().map(|d| line(d, utc_offset)).collect();
        let more = if is_more { format!("\nEarlier ones: {called} {}", [again, vec![format!("before:{last}")]].concat().join(" ")) } else { String::new() };
        let how = if typed.is_empty() { format!("\n{}", how(called)) } else { String::new() };
        Ok(format!("{gaps}Who decided about calls, the newest first:\n{}{more}{how}", shown.join("\n")))
    }

    fn shows(&self, called: &str, id: i64, utc_offset: i32) -> Result<String, String> {
        let failed = |e: std::io::Error| e.to_string();
        // The first one that is not higher.
        let found = self.decisions(&Wanted::default(), Some(id.saturating_add(1)), 1).map_err(failed)?;
        let d = found.first().filter(|d| d.id == id).ok_or_else(|| format!("There is no decision {id}. It may be gone with its session."))?;
        let kept = self.seen(id).map_err(failed)?;
        Ok(whole(d, utc_offset) + &kept.map(|k| format!("\n{}", beside(&k, called, utc_offset))).unwrap_or_default())
    }

    /// So that nobody takes what follows for complete.
    fn gaps_in(&self, wanted: &Wanted) -> std::io::Result<String> {
        let all = self.gaps(wanted)?;
        let more = all.len().saturating_sub(SHOWN);
        // The newest, as with the decisions.
        let mut text: String = all.iter().rev().take(SHOWN).map(|g| format!("{g}\n")).collect();
        if more > 0 {
            text += &format!("There are {more} earlier gaps. An export has all of them.\n");
        }
        Ok(text)
    }

    fn exports(&self, called: &str, rest: &str, to: To) -> Result<String, String> {
        let (name, rest) = file(rest).ok_or_else(|| format!("Say which file: {called} export FILE."))?;
        let Typed { wanted, before, .. } = read(rest)?;
        if before.is_some() {
            return Err("An export has all that fit, so before: has no use there.".into());
        }
        let path = place(name, to)?;
        let format = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv")) { Format::Csv } else { Format::JsonLines };
        // Never over another file, and only for this user.
        let mut new = std::fs::OpenOptions::new();
        new.create_new(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
        let made = new.open(&path).map_err(|e| format!("{} can't be written: {e}", path.display()))?;
        let mut out = BufWriter::new(made);
        let done = self.export_decisions(&wanted, &mut out, format).and_then(|n| {
            out.flush()?;
            out.get_ref().sync_all()?;
            Ok((n, self.gaps_in(&wanted)?))
        });
        drop(out);
        match done {
            Ok((n, gaps)) => Ok(format!("{n} decisions are in {}.\n{gaps}", path.display()).trim_end().into()),
            Err(e) => {
                let gone = std::fs::remove_file(&path).map_or_else(|e| format!("What was written so far is still in {}, since it can't be deleted: {e}", path.display()), |()| "There is no file.".into());
                Err(format!("The export broke off: {e}. {gone}"))
            }
        }
    }
}
