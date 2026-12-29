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
    /// A file of the server itself sets it, which the plan leaves as it is too.
    Given,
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
    let blocks = |b: &str, name: &str| facts.program.means(b, name) && !facts.program.same(b, o.option);
    o.blocked_by.iter().find_map(|b| {
        if let Some((name, value)) = facts.program.set(b, yours) {
            return blocks(b, name).then(|| format!("Your setting {} keeps it from being used.", shown(name, value)));
        }
        let (name, value) = facts.program.in_file(b).and_then(|(name, value)| Some((name, value?)))?;
        blocks(b, name).then(|| format!("The setting {} in the {} keeps it from being used.", shown(name, value), facts.program.given.file))
    })
}

/// What a file of the server itself says about an option, as the start of a sentence.
fn said_there(facts: &Facts, name: &str, value: Option<&str>) -> String {
    let file = facts.program.given.file;
    value.map_or_else(|| format!("{name} was taken out of the {file}"), |v| format!("The {file} sets {}", shown(name, v)))
}

/// Why a plan and a tune leave this setting alone.
fn stays(server: &dyn Server, facts: &Facts, name: &str, value: Option<&str>) -> String {
    let harm = value.and_then(|v| harmful(server, facts, name, v)).map(|why| format!(" But it does harm: {why}")).unwrap_or_default();
    format!("{}, so it stays{}.{harm}", said_there(facts, name, value), if value.is_some() { "" } else { " out" })
}

/// What to add where a setting of the user also stands in a file of the server, which it wins over.
fn also_there(facts: &Facts, option: &str, yours: &str) -> String {
    match facts.program.in_file(option) {
        Some((_, Some(value))) if value == yours => format!(" The {} sets it too.", facts.program.given.file),
        Some((name, value)) => format!(" {}, but yours wins.", said_there(facts, name, value)),
        None => String::new(),
    }
}

fn harmful(server: &dyn Server, facts: &Facts, option: &str, value: &str) -> Option<&'static str> {
    server.harms().iter().find(|h| h.is(&facts.program, option, value)).map(|h| h.why)
}

/// An option as people read it, without its value if that is a key.
pub fn shown(option: &str, value: &str) -> String {
    match value {
        "" => option.into(),
        _ if is_key(option) => format!("{option} {HIDDEN}"),
        _ => format!("{option} {value}"),
    }
}

/// Why something that was tuned still counts: tuning would still try it, or it came along with a setting that is still there and that
/// tuning would still try. The error says why it does not count any more. `set` is all that the server gets.
fn tuned(server: &dyn Server, facts: &Facts, now: &Now, set: &Options, option: &str, value: &str) -> Result<String, String> {
    let p = &facts.program;
    let all = server.optimizations();
    let tried = |o: &Optimization, value: &str| (o.tries)(facts, set).iter().any(|t| t == value);
    if all.iter().any(|o| o.option == option && tried(o, value)) {
        return Ok("Tuning found it faster on this computer, and you applied it.".into());
    }
    let Some(with) = all.iter().find(|o| server.along(o.option, facts).get(option).is_some_and(|v| v == value)) else {
        return Err(format!("Tuning once found {} faster, but would not try it with this model and computer. ", shown(option, value)));
    };
    // The other setting needs it with any value, whoever chose that. But a value that tuning found counts only as long as it would try it.
    let elsewhere = p.set(with.option, &now.yours).is_some() || p.in_file(with.option).is_some_and(|(_, v)| v.is_some());
    let counts = match p.set(with.option, &now.tuned) {
        _ if elsewhere => !(with.tries)(facts, set).is_empty(),
        Some((_, value)) => tried(with, value),
        None => return Err(format!("It was only set along with {}, which is not set any more. ", with.option)),
    };
    if counts {
        Ok(format!("It was set along with {}, so that nothing else changes with that.", with.option))
    } else {
        Err(format!("It was only set along with {}, which tuning would not try with this model and computer. ", with.option))
    }
}

/// What a plan says about a setting that only a measurement can judge.
fn to_measure(facts: &Facts, set: &Options, o: &Optimization) -> String {
    let how = match (o.answers, (o.tries)(facts, set).is_empty()) {
        (_, true) => "and no value is known that could be better on this one.".into(),
        (Answers::CanChange, _) => format!("and it can change answers. Tuning tries it with --also {}.", o.option),
        _ => "so tuning tries it.".into(),
    };
    format!("What it brings depends on the computer, {how}")
}

pub fn plan(server: &dyn Server, facts: &Facts, now: &Now) -> Plan {
    let yours = &now.yours;
    let mut plan = Plan { lines: vec![], options: yours.clone() };
    for o in server.optimizations() {
        let mut line = |value: Option<&str>, state, why: String| plan.lines.push(Line { option: o.option.into(), value: value.map(String::from), state, why });
        let out = ruled_out(o, facts, yours);
        let choice = (o.choose)(facts, &plan.options);
        if let Some((name, value)) = facts.program.set(o.option, yours) {
            let why = match (&out, &choice) {
                // The same value under another name is what the plan would choose.
                (None, Choice::Use { value: other, why }) if other != value || !facts.program.means(name, o.option) => {
                    format!("You set {}, which keeps {} from being used. {why}", shown(name, value), shown(o.option, other))
                }
                _ => format!("You set {}.", shown(name, value)),
            };
            line(Some(value), State::Yours, why + &also_there(facts, o.option, value));
            continue;
        }
        if let Some((name, value)) = facts.program.in_file(o.option) {
            line(value, State::Given, stays(server, facts, name, value));
            continue;
        }
        if now.taken_out.iter().any(|t| facts.program.same(t, o.option)) {
            line(None, State::Declined, "You took it out after it was set, so it stays out.".into());
            continue;
        }
        let found = facts.program.set(o.option, &now.tuned).map(|(_, value)| value);
        let tuned = found.map(|value| (value, tuned(server, facts, now, &plan.options, o.option, value)));
        let past = tuned.as_ref().and_then(|(_, why)| why.clone().err()).unwrap_or_default();
        let choice = match (choice, tuned) {
            (_, Some((value, Ok(why)))) => Choice::set(value, why),
            (Choice::Use { value, .. }, _) if o.answers == Answers::CanChange => {
                Choice::leave(format!("{} could help, but it can change answers. Set it yourself if you agree with that.", shown(o.option, &value)))
            }
            (choice, _) => choice,
        };
        match (out, choice) {
            (Some(why), _) | (None, Choice::Leave { why }) => line(None, State::Declined, past + &why),
            (None, Choice::Measure) => line(None, State::Declined, past + &to_measure(facts, &plan.options, o)),
            (None, Choice::Use { value, .. }) if harmful(server, facts, o.option, &value).is_some() => {
                line(None, State::Declined, harmful(server, facts, o.option, &value).unwrap_or_default().into());
            }
            (None, Choice::Use { value, why }) => {
                line(Some(&value), State::Chosen, past + &why);
                plan.options.insert(o.option.into(), value);
            }
        }
    }
    for (name, value) in yours {
        let known = server.optimizations().iter().any(|o| facts.program.same(o.option, name));
        let harm = harmful(server, facts, name, value);
        if known && harm.is_none() {
            continue;
        }
        let why = match harm {
            Some(why) => format!("You set it, so it stays. But it does harm: {why}"),
            None if !facts.program.has(name) => "You set it, but this build of the server does not have it, so the server will not start.".into(),
            None => "You set it.".into(),
        };
        // The line above says it already for a setting that the harness knows.
        let also = if known { String::new() } else { also_there(facts, name, value) };
        plan.lines.push(Line { option: name.clone(), value: Some(value.clone()), state: State::Yours, why: why + &also });
    }
    for (name, value) in &facts.program.given.options {
        let known = server.optimizations().iter().any(|o| facts.program.same(o.option, name));
        if !known && facts.program.set(name, yours).is_none() {
            let why = stays(server, facts, name, value.as_deref());
            plan.lines.push(Line { option: name.clone(), value: value.clone(), state: State::Given, why });
        }
    }
    plan
}

/// What tuning may try from these settings. `also` names the settings that can change answers and that you agreed to try.
pub fn tries(server: &dyn Server, facts: &Facts, now: &Now, also: &[String]) -> Tries {
    let yours = &now.yours;
    // The server is tuned with what the plan chose, too.
    let set = &plan(server, facts, now).options;
    let mut tries = Tries::default();
    for o in server.optimizations() {
        let mut not = |value: Option<&str>, state, why: String| tries.not.push(Line { option: o.option.into(), value: value.map(String::from), state, why });
        if let Some(why) = ruled_out(o, facts, yours) {
            not(None, State::Declined, why);
            continue;
        }
        let values = if o.aim == Aim::Nothing { vec![] } else { (o.tries)(facts, set) };
        if values.is_empty() {
            let why = match (o.choose)(facts, set) {
                Choice::Use { why, .. } | Choice::Leave { why } => why,
                Choice::Measure => to_measure(facts, set, o),
            };
            not(None, State::Declined, format!("There is nothing to try. {why}"));
            continue;
        }
        if let Some((name, value)) = facts.program.set(o.option, yours) {
            not(Some(value), State::Yours, format!("You set {}, so nothing else is tried.", shown(name, value)));
            continue;
        }
        if let Some((name, value)) = facts.program.in_file(o.option) {
            not(value, State::Given, format!("{}, so nothing else is tried.", said_there(facts, name, value)));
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
            let set = [yours, &now.tuned].iter().any(|all| facts.program.set(name, all).is_some()) || facts.program.in_file(name).is_some();
            facts.program.has(name) && !set && !now.taken_out.iter().any(|t| facts.program.same(t, name))
        };
        let with: Options = server.along(o.option, facts).into_iter().filter(|(name, _)| unset(name)).collect();
        for value in values {
            if let Some(why) = harmful(server, facts, o.option, &value) {
                not(Some(&value), State::Declined, format!("It is known to do harm: {why}"));
            } else if facts.program.value(o.option, &now.tuned) != Some(&value) {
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
            State::Given => "given",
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
