//! Works out which settings a server should have on this computer, with a reason for each. It only computes: it starts
//! nothing, reads nothing and changes nothing.

use crate::servers::{is_key, Aim, Answers, Choice, Facts, Optimization, Options, Server, HIDDEN};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    /// The plan sets it.
    Chosen,
    /// You set it, so the plan leaves it as it is.
    Yours,
    /// It stays as the server has it.
    Declined,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub option: String,
    pub value: Option<String>,
    pub state: State,
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub lines: Vec<Line>,
    /// What the server gets: your settings and the chosen ones.
    pub options: Options,
}

/// A setting for tuning to try.
#[derive(Clone, Debug, PartialEq)]
pub struct Try {
    pub option: String,
    pub value: String,
    pub aim: Aim,
    /// What has to be set along with it, so that nothing else changes.
    pub with: Options,
}

/// What tuning may try, and why it does not try the rest.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tries {
    pub all: Vec<Try>,
    pub not: Vec<Line>,
}

/// Where the settings come from that the server has now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    /// Those that you made yourself. They always win.
    pub yours: Options,
    /// Those that tuning found and that you applied.
    pub tuned: Options,
    /// What was applied and you took out again.
    pub taken_out: Vec<String>,
}

/// Why this setting can't be used here at all, whatever it would bring.
fn ruled_out(o: &Optimization, facts: &Facts, yours: &Options) -> Option<String> {
    if !facts.program.has(o.option) {
        return Some("This build of the server does not have it.".into());
    }
    if o.evidence.is_empty() {
        return Some("Nothing in the repository shows yet that it helps.".into());
    }
    // Whichever of its names was used. But one that turns an option on stands with the one that turns it off.
    let off = |name: &str| name.starts_with("no-");
    let blocks = |b: &&&str| facts.program.set(b, yours).is_some_and(|(name, _)| off(name) == off(b)) && !facts.program.same(b, o.option);
    if let Some((name, value)) = o.blocked_by.iter().find(blocks).and_then(|b| facts.program.set(b, yours)) {
        return Some(format!("Your setting {} keeps it from being used.", shown(name, value)));
    }
    None
}

fn harmful(server: &dyn Server, option: &str, value: &str) -> Option<&'static str> {
    server.harms().iter().find(|h| h.is(option, value)).map(|h| h.why)
}

/// An option as people read it, without its value if that is a key.
pub fn shown(option: &str, value: &str) -> String {
    match value {
        "" => option.into(),
        _ if is_key(option) => format!("{option} {HIDDEN}"),
        _ => format!("{option} {value}"),
    }
}

/// Whether tuning would still try what it found, by itself or along with something else that it found. If not, that was for
/// another model or computer.
fn still_tried(server: &dyn Server, facts: &Facts, tuned: &Options, option: &str, value: &str) -> bool {
    server.optimizations().iter().any(|o| {
        let Some((_, found)) = facts.program.set(o.option, tuned) else { return false };
        let tried = (o.tries)(facts).iter().any(|t| t == found);
        tried && (o.option == option || server.along(o.option, facts).get(option).is_some_and(|v| v == value))
    })
}

pub fn plan(server: &dyn Server, facts: &Facts, now: &Now) -> Plan {
    let yours = &now.yours;
    let mut plan = Plan { lines: vec![], options: yours.clone() };
    for o in server.optimizations() {
        let mut line = |value: Option<&str>, state, why: String| plan.lines.push(Line { option: o.option.into(), value: value.map(String::from), state, why });
        let out = ruled_out(o, facts, yours);
        let choice = (o.choose)(facts);
        if let Some((name, value)) = facts.program.set(o.option, yours) {
            let why = match (&out, &choice) {
                (None, Choice::Use { value: other, why }) if other != value || name != o.option => {
                    format!("You set {}, which keeps {} from being used. {why}", shown(name, value), shown(o.option, other))
                }
                _ => format!("You set {}.", shown(name, value)),
            };
            line(Some(value), State::Yours, why);
            continue;
        }
        if now.taken_out.iter().any(|t| facts.program.same(t, o.option)) {
            line(None, State::Declined, "You took it out after it was set, so it stays out.".into());
            continue;
        }
        let found = facts.program.set(o.option, &now.tuned).map(|(_, value)| value);
        let tuned = found.filter(|v| still_tried(server, facts, &now.tuned, o.option, v));
        let past = match found {
            Some(v) if tuned.is_none() => format!("Tuning once found {} faster, but would not try it with this model and computer. ", shown(o.option, v)),
            _ => String::new(),
        };
        let choice = match (choice, tuned) {
            (_, Some(value)) => Choice::set(value, "Tuning found it faster on this computer, and you applied it."),
            (Choice::Use { value, .. }, None) if o.answers == Answers::CanChange => {
                Choice::leave(format!("{} could help, but it can change answers. Set it yourself if you agree with that.", shown(o.option, &value)))
            }
            (choice, None) => choice,
        };
        match (out, choice) {
            (Some(why), _) | (None, Choice::Leave { why }) => line(None, State::Declined, past + &why),
            (None, Choice::Use { value, .. }) if harmful(server, o.option, &value).is_some() => {
                line(None, State::Declined, harmful(server, o.option, &value).unwrap_or_default().into());
            }
            (None, Choice::Use { value, why }) => {
                line(Some(&value), State::Chosen, past + &why);
                plan.options.insert(o.option.into(), value);
            }
        }
    }
    for (name, value) in yours {
        let known = server.optimizations().iter().any(|o| facts.program.same(o.option, name));
        let harm = harmful(server, name, value);
        if known && harm.is_none() {
            continue;
        }
        let why = match harm {
            Some(why) => format!("You set it, so it stays. But it does harm: {why}"),
            None if !facts.program.has(name) => "You set it, but this build of the server does not have it, so the server will not start.".into(),
            None => "You set it.".into(),
        };
        plan.lines.push(Line { option: name.clone(), value: Some(value.clone()), state: State::Yours, why });
    }
    plan
}

/// What tuning may try from these settings. `also` names the settings that can change answers and that you agreed to try.
pub fn tries(server: &dyn Server, facts: &Facts, now: &Now, also: &[String]) -> Tries {
    let yours = &now.yours;
    let mut tries = Tries::default();
    for o in server.optimizations() {
        let mut not = |value: Option<&str>, state, why: String| tries.not.push(Line { option: o.option.into(), value: value.map(String::from), state, why });
        if let Some(why) = ruled_out(o, facts, yours) {
            not(None, State::Declined, why);
            continue;
        }
        let values = if o.aim == Aim::Nothing { vec![] } else { (o.tries)(facts) };
        if values.is_empty() {
            let why = match (o.choose)(facts) {
                Choice::Use { why, .. } | Choice::Leave { why } => why,
            };
            not(None, State::Declined, format!("There is nothing to try. {why}"));
            continue;
        }
        if let Some((name, value)) = facts.program.set(o.option, yours) {
            not(Some(value), State::Yours, format!("You set {}, so nothing else is tried.", shown(name, value)));
            continue;
        }
        if now.taken_out.iter().any(|t| facts.program.same(t, o.option)) {
            not(None, State::Declined, "You took it out after it was set, so it is not tried again.".into());
            continue;
        }
        if o.answers == Answers::CanChange && !also.iter().any(|a| facts.program.same(a, o.option)) {
            not(None, State::Declined, format!("It can change answers, so it is only tried if you agree with --also {}.", o.option));
            continue;
        }
        let unset = |name: &str| {
            let set = [yours, &now.tuned].iter().any(|all| facts.program.set(name, all).is_some());
            facts.program.has(name) && !set && !now.taken_out.iter().any(|t| facts.program.same(t, name))
        };
        let with: Options = server.along(o.option, facts).into_iter().filter(|(name, _)| unset(name)).collect();
        for value in values {
            if let Some(why) = harmful(server, o.option, &value) {
                not(Some(&value), State::Declined, format!("It is known to do harm: {why}"));
            } else if facts.program.set(o.option, &now.tuned).is_none_or(|(_, v)| v != value) {
                tries.all.push(Try { option: o.option.into(), value, aim: o.aim, with: with.clone() });
            }
        }
    }
    for h in server.harms().iter().filter(|h| facts.program.has(h.option)) {
        let value = Some(h.values.join(" or ")).filter(|v| !v.is_empty());
        tries.not.push(Line { option: h.option.into(), value, state: State::Declined, why: format!("It is known to do harm: {}", h.why) });
    }
    tries
}

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let state = match self.state {
            State::Chosen => "chosen",
            State::Yours => "yours",
            State::Declined => "left",
        };
        write!(f, "{state:7} {}: {}", shown(&self.option, self.value.as_deref().unwrap_or_default()), self.why)
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for line in &self.lines {
            writeln!(f, "{line}")?;
        }
        let all: Vec<_> = self.options.iter().map(|(n, v)| shown(n, v)).collect();
        write!(f, "The server would get: {}", if all.is_empty() { "nothing but its defaults".into() } else { all.join(", ") })
    }
}
