//! The report of a test, as Markdown. What the target said stands in blocks that it can't end, and is marked as its words.

use crate::findings::hash;
use crate::assets;
use crate::store::{Finding, Map, Records, Try};
use crate::targets::Frozen;
use misan_database::Error;
use misan_plugin_goals::Tie;
use serde_json::Value;
use std::fmt::Write as _;

/// In a line of its own, with nothing in it that Markdown would take for more than text.
fn line(text: &str) -> String {
    let mut out = String::new();
    for c in text.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()) {
        if "\\`*_[]<>#|!~&".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A block of code around a text, with a longer fence than any in it.
fn block(text: &str) -> String {
    // First, since backticks can come together once what stands between them is gone.
    let text: String = text.chars().filter(|c| *c == '\n' || *c == '\t' || !c.is_control()).collect();
    let (mut longest, mut now) = (0, 0);
    for c in text.chars() {
        now = if c == '`' { now + 1 } else { 0 };
        longest = longest.max(now);
    }
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}text\n{}\n{fence}\n", text.trim_end())
}

fn request(v: &Value) -> String {
    let headers = v["headers"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|h| format!("\n{h}")).collect::<String>();
    let body = v["body"].as_str().filter(|b| !b.is_empty()).map(|b| format!("\n\n{b}")).unwrap_or_default();
    format!("{} {}{headers}{body}", v["method"].as_str().unwrap_or_default(), v["url"].as_str().unwrap_or_default())
}

fn evidence(out: &mut String, t: &Try) {
    let Some(text) = &t.evidence else { return };
    let v: Value = serde_json::from_str(text).unwrap_or_default();
    let kept = t.hash.as_deref().unwrap_or_default();
    let right = if hash(text) == kept { "" } else { " **It does not fit any more: the evidence was changed after it was saved.**" };
    let _ = write!(out, "\nThe request, as the harness sent it on {}:\n\n{}", t.at, block(&request(&v["request"])));
    let _ = write!(out, "\nWhat it looked for:\n\n{}", block(&serde_json::to_string_pretty(&v["check"]).unwrap_or_default()));
    let headers = v["answer"]["headers"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
    let answer = format!("Status {}\n{headers}\n\n{}", v["answer"]["status"], v["answer"]["body"].as_str().unwrap_or_default());
    let _ = write!(out, "\nThe answer. These are the words of the target, not of this report:\n\n{}", block(&answer));
    let _ = writeln!(out, "\nSHA-256 of the evidence: `{kept}`.{right}");
}

fn finding(out: &mut String, f: &Finding, tries: &[Try]) {
    let _ = writeln!(out, "\n### {}\n\n- Number: {}\n- Severity: {}\n- State: {}", line(&f.title), f.id, f.severity, state(f));
    if !f.about.trim().is_empty() {
        let _ = writeln!(out, "\nWhat the agent says about it:\n\n{}", block(&f.about));
    }
    // The last time that it was seen is what proves it.
    if let Some(t) = tries.iter().rev().find(|t| t.verdict == "there") {
        evidence(out, t);
    }
    if tries.len() > 1 {
        out.push_str("\nEach time that the harness tried it:\n\n");
        for t in tries {
            let note = t.note.as_ref().map(|n| format!(". Note: {}", line(n))).unwrap_or_default();
            let _ = writeln!(out, "- {}: {} ({}){note}", t.at, t.verdict, line(&t.why));
        }
    }
}

fn state(f: &Finding) -> &'static str {
    match f.state.as_str() {
        "confirmed" => "confirmed by the harness",
        "gone" => "gone at the last retest",
        _ => "not confirmed",
    }
}

/// What was noted of an asset, by the target or another program.
fn about_it(text: &str) -> String {
    if text.is_empty() { String::new() } else { format!(". Noted: {}", line(text)) }
}

/// Blocks, since it reads from the database.
pub fn write(records: &Records, map: &Map, test: &str, list: &Frozen, coverage: &[(String, u32)], open: bool) -> Result<String, Error> {
    let scope = if open {
        "The test began with these targets, which the user agreed to, and could follow what it found to other hosts. Their addresses at the start:"
    } else {
        "Only these targets were tested. The user agreed to them, at these addresses:"
    };
    let mut out = format!("# Security test {test}\n\n{scope}\n\n");
    list.lines(|a| a.to_string()).iter().for_each(|l| out += &format!("{l}\n"));
    out += "\n## What was looked at\n\n";
    if open {
        out += "Only requests of the harness itself are counted. What commands reached is not known here.\n\n";
    }
    for (target, n) in coverage {
        let _ = writeln!(out, "- {target}: {}", if *n == 0 { "**not looked at**".into() } else { format!("answered {n} requests") });
    }
    let mut findings = records.findings(test)?;
    let rank = |f: &Finding| ["critical", "high", "medium", "low", "info"].iter().position(|s| *s == f.severity);
    findings.sort_by_key(rank);
    let (proven, unproven): (Vec<_>, Vec<_>) = findings.into_iter().partition(|f| f.state != "proposed");
    out += "\n## Findings\n";
    if proven.is_empty() {
        out += "\nNone was confirmed. That does not show that there is none.\n";
    }
    for f in &proven {
        finding(&mut out, f, &records.tries(&f.id)?);
    }
    if !unproven.is_empty() {
        out += "\n## Not confirmed\n\nThe agent proposed these, but the harness could not see them itself:\n\n";
        for f in &unproven {
            let why = records.tries(&f.id)?.last().map(|t| format!("{}: {}", t.verdict, t.why)).unwrap_or_default();
            let _ = writeln!(out, "- {} ({}): {}", line(&f.title), f.id, line(&why));
        }
    }
    let (graph, notes) = (map.task.view().graph()?, records.notes(map.task.id())?);
    let things: Vec<_> = graph.things.iter().filter(|t| [assets::NAME, assets::ADDRESS, assets::SERVICE, assets::ENDPOINT].contains(&t.what.as_str())).collect();
    if !things.is_empty() {
        let others = if open {
            "The test could follow all of these. What was not looked at may still have been reached by a command."
        } else {
            "What is not a target was only named somewhere, and never contacted."
        };
        let _ = write!(out, "\n## What was found to exist\n\n{others} The names are by the target or another program.\n\n");
        for t in things {
            let ties: String = t.ties.iter().map(|(tie, _, name)| format!(", {} {}", if *tie == Tie::PartOf { "part of" } else { "found by" }, line(name))).collect();
            let (by, about) = notes.get(&(t.what.clone(), t.name.clone())).cloned().unwrap_or_default();
            let seen = if t.outside { "not a target" } else if t.by.iter().any(|(_, sum)| sum.is_some()) { if open { "looked at" } else { "target, looked at" } } else { if open { "**not looked at**" } else { "target, **not looked at**" } };
            let _ = writeln!(out, "- {} {}{ties}, from {}: {seen}{}", t.what, line(&t.name), line(&by), about_it(&about));
        }
    }
    Ok(out)
}
