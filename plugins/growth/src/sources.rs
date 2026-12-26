//! What the agent learned that has held up, with every conversation that it came from. For a program that trains a model on it.
//! The journal tells where each part came from, also through skills that were joined and drafts that waited.

use crate::learned::{seconds, By, Change, Learned, SELF};
use crate::{skills, topics, voice};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::SystemTime;

const DAY: u64 = 24 * 60 * 60;

/// A skill or a trait as it is now.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// The name of the skill, or the first words of the trait.
    pub name: String,
    /// What the skill is for. Nothing for a trait.
    pub about: String,
    pub text: String,
    /// Every conversation that it came from. None if that is not known of all of it, or if the user wrote it by hand.
    pub sessions: Vec<String>,
    /// A review or a tidy-up wrote some of it, and its model can be another than that of these conversations.
    pub afterwards: bool,
    /// Seconds since 1970, from when on the text was as it is now.
    pub since: u64,
}

/// Where a text came from.
#[derive(Clone, Default)]
struct Came {
    sessions: BTreeSet<String>,
    unknown: bool,
    afterwards: bool,
    /// The observations that it rests on: the topic, the conversation, and whether that speaks for it.
    seen: BTreeSet<(String, String, bool)>,
}

impl Came {
    /// What one change added.
    fn of(c: &Change) -> Came {
        // What is brought back came from the changes before.
        if c.undoes.is_some() || matches!(c.by, By::User | By::Interrupted) {
            return Came::default();
        }
        let mut sessions: BTreeSet<String> = topics::sessions_in(&c.evidence).map(String::from).collect();
        let was_draft = c.draft.is_some() || c.evidence.contains(voice::AGREED);
        // A tidy-up has no conversation of its own, and without any evidence it joined what was there.
        let unknown = sessions.is_empty() && c.draft.is_none() && (was_draft || (c.by == By::TidyUp && !c.evidence.is_empty()));
        sessions.extend(c.draft.clone());
        if c.by != By::TidyUp {
            sessions.insert(c.session.clone());
        }
        let of = |(topic, line)| topics::side(line).map(|(s, f)| (String::from(topic), s.to_string(), f));
        let seen = topics::lines_in(&c.evidence).into_iter().filter_map(of).collect();
        Came { sessions, unknown, afterwards: was_draft || c.by != By::Talk, seen }
    }

    fn add(&mut self, other: Came) {
        self.sessions.extend(other.sessions);
        self.unknown |= other.unknown;
        self.afterwards |= other.afterwards;
        self.seen.extend(other.seen);
    }

    fn known(self) -> Vec<String> {
        if self.unknown { vec![] } else { self.sessions.into_iter().collect() }
    }
}

/// Everything that a file came from, with the skills that went into it.
fn of_file(journal: &[Change], file: &str, seen: &mut HashSet<String>) -> Came {
    let mut came = Came::default();
    if !seen.insert(file.into()) {
        return came;
    }
    for c in journal.iter().filter(|c| c.file == file) {
        came.add(Came::of(c));
        let went_in = |o: &&Change| o.after.is_none() && (&o.session, o.at, &o.reason, &o.batch) == (&c.session, c.at, &c.reason, &c.batch);
        for o in journal.iter().filter(went_in).filter(|_| c.after.is_some()) {
            came.add(of_file(journal, &o.file, seen));
        }
    }
    came
}

/// The learned skills that a proof showed to be better, or that were used since their last change without a correction. Not one that the user
/// changed by hand since, as that is no longer the text that was used.
pub fn proven_skills(learned: &Learned) -> Vec<Source> {
    let (journal, uses) = (learned.journal(), skills::uses_of(learned));
    let one = |name: String| {
        let file = skills::file(&name);
        let last = journal.iter().rev().find(|c| c.file == file);
        let text = learned.read(&file);
        if last.is_some_and(|c| c.after != text) {
            return None;
        }
        let all = text.filter(|t| uses.get(&name).is_some_and(|u| u.held_up(t)))?.replace("\r\n", "\n");
        let (head, text) = all.strip_prefix("---\n").and_then(|t| t.split_once("\n---\n")).unwrap_or(("", &all));
        let about = head.lines().find_map(|l| l.strip_prefix("description:")).unwrap_or_default().trim().to_string();
        let came = of_file(&journal, &file, &mut HashSet::new());
        let since = last.map_or(0, |c| c.at);
        Some(Source { name, about, text: text.trim().into(), afterwards: came.afterwards, sessions: came.known(), since })
    };
    skills::names(learned).into_iter().filter_map(one).collect()
}

fn lines(text: &str) -> Vec<&str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect()
}

/// What a topic says of each conversation: for or against. Also what stood there when a tidy-up put it away for its age, since nobody deleted
/// that.
fn left_of(learned: &Learned, journal: &[Change], topic: &str) -> HashSet<(String, bool)> {
    let file = topics::file(topic);
    let of_it: Vec<_> = journal.iter().filter(|c| c.file == file).collect();
    let was_put_away = |i: usize| {
        let back = of_it[i + 1..].iter().any(|c| c.undoes == Some(of_it[i].id));
        of_it[i].by == By::TidyUp && of_it[i].after.is_none() && !back
    };
    let before = (1..of_it.len()).filter(|i| was_put_away(*i)).filter_map(|i| of_it[i - 1].after.clone());
    let texts: Vec<_> = before.chain(learned.read(&file)).collect();
    texts.iter().flat_map(|t| t.lines()).filter_map(topics::side).map(|(s, f)| (s.to_string(), f)).collect()
}

/// Each line of the character that has been the same for so many days. One that took the place of another also came from where that
/// one did. What the user wrote by hand since the last change in the journal is not among them, and neither is what rests on an observation that
/// was deleted.
pub fn stable_traits(learned: &Learned, days: u64, now: SystemTime) -> Vec<Source> {
    let journal = learned.journal();
    let mut known: HashMap<&str, (Came, u64)> = HashMap::new();
    let mut before: Vec<&str> = vec![];
    for c in journal.iter().filter(|c| c.file == SELF) {
        let after = lines(c.after.as_deref().unwrap_or_default());
        let mut new = Came::of(c);
        let brought_back = c.undoes.is_some() || c.by == By::Interrupted;
        for gone in before.iter().filter(|l| !after.contains(l) && !brought_back) {
            new.add(known[gone].0.clone());
        }
        for l in after.iter().filter(|l| !before.contains(l)) {
            let of_it = known.entry(l).or_default();
            of_it.0.add(new.clone());
            of_it.1 = c.at;
        }
        before = after;
    }
    let text = learned.read(SELF).unwrap_or_default();
    let mut left: HashMap<String, HashSet<(String, bool)>> = HashMap::new();
    let mut is_there = |(topic, session, side): &(String, String, bool)| {
        left.entry(topic.clone()).or_insert_with(|| left_of(learned, &journal, topic)).contains(&(session.clone(), *side))
    };
    let mut all = vec![];
    for l in lines(&text).into_iter().filter(|l| before.contains(l)) {
        let (came, since) = known[l].clone();
        if seconds(now).saturating_sub(since) >= days * DAY && came.seen.iter().all(&mut is_there) {
            let name = l.split_whitespace().take(5).collect::<Vec<_>>().join(" ");
            all.push(Source { name, about: String::new(), text: l.into(), afterwards: came.afterwards, sessions: came.known(), since });
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learned::Why;
    use std::time::Duration;

    fn why(by: By, session: &str, evidence: &str) -> Why {
        Why { by, reason: format!("by {session}"), evidence: evidence.into(), session: session.into(), others: false, batch: None, draft: None }
    }

    fn learned() -> (tempfile::TempDir, Learned) {
        let dir = tempfile::tempdir().unwrap();
        let l = Learned::new(dir.path(), 0);
        (dir, l)
    }

    #[test]
    fn a_trait_names_every_conversation_that_it_came_from() {
        let (_dir, l) = learned();
        let set = |text: &str, why: &Why| l.change(vec![(SELF.into(), Some(text.into()))], why).unwrap();
        set("I am Ada.\n\nI joke.\n", &why(By::Talk, "a", ""));
        let keep = |lines: Option<&str>, by| {
            let text = lines.map(|l| format!("About: shorter\n{l}\n"));
            l.change(vec![(topics::file("short"), text)], &why(by, "", "")).unwrap()
        };
        let (one, two) = ("- 2026-12-01 | b | work | for | \"shorter\"", "- 2026-12-02 | c | talk | against | \"more\"");
        keep(Some(&format!("{one}\n{two}")), By::Review);
        let topic = "short:\n- 2026-12-01 | b | work | for | \"shorter\"\n- 2026-12-02 | c | talk | against | \"more\"";
        set("I am Ada.\n\nI joke.\n\nI am brief.\n", &why(By::TidyUp, "hidden", topic));
        // It takes the place of another line.
        set("I am Ada.\n\nI joke dryly.\n\nI am brief.\n", &why(By::Review, "d", "\"drier\""));
        let draft = Why { draft: Some("e".into()), ..why(By::Talk, "f", "\"kinder\" The user agreed: \"yes, keep it\"") };
        set("I am Ada.\n\nI joke dryly.\n\nI am brief.\n\nI am kind.\n", &draft);
        // From before drafts were noted, and by hand.
        let old = set("I am Ada.\n\nI joke dryly.\n\nI am brief.\n\nI am kind.\n\nI ask.\n", &why(By::Talk, "g", "\"ask\" The user agreed: \"ok, do\""));
        std::fs::write(l.path(SELF), l.read(SELF).unwrap() + "\nBy hand.\n").unwrap();

        let later = SystemTime::now() + Duration::from_secs(31 * DAY);
        let of = |all: &[Source]| all.iter().map(|s| (s.text.clone(), s.sessions.concat(), s.afterwards)).collect::<Vec<_>>();
        let want = [("I am Ada.", "a", false), ("I joke dryly.", "ad", true), ("I am brief.", "bc", true), ("I am kind.", "ef", true), ("I ask.", "", true)];
        let want: Vec<_> = want.map(|(t, s, a)| (t.to_string(), s.to_string(), a)).into();
        assert_eq!(of(&stable_traits(&l, 30, later)), want);
        assert!(stable_traits(&l, 30, SystemTime::now()).is_empty(), "none is old enough");
        // One that comes back still came from where it did.
        set("I am Ada.\n", &why(By::Talk, "h", "\"less\""));
        l.undo(old[0].id, true, &why(By::Talk, "i", "")).unwrap();
        assert_eq!(of(&stable_traits(&l, 30, later)), want);

        // What a tidy-up put away for its age still counts, also once the topic is there anew.
        let texts = || stable_traits(&l, 30, later).into_iter().map(|s| s.text).collect::<Vec<_>>();
        let away = keep(None, By::TidyUp);
        assert!(texts().contains(&"I am brief.".to_string()));
        keep(Some("- 2027-04-01 | z | talk | for | \"brief\""), By::Review);
        assert!(texts().contains(&"I am brief.".to_string()));
        l.undo(away[0].id, false, &why(By::Talk, "k", "")).unwrap();
        assert!(texts().contains(&"I am brief.".to_string()));
        // If the user deletes one of the observations, the trait is no example any more, and neither is a line that took its place.
        let file = l.path(&topics::file("short"));
        std::fs::write(&file, format!("About: shorter\n{one}\n")).unwrap();
        assert!(!texts().contains(&"I am brief.".to_string()) && texts().len() == want.len() - 1);
        let new = l.read(SELF).unwrap().replace("I am brief.", "I am very brief.");
        set(&new, &why(By::Review, "m", "\"briefer\""));
        assert!(!texts().iter().any(|t| t.contains("brief")), "{:?}", texts());
        std::fs::remove_file(&file).unwrap();
        assert!(!texts().iter().any(|t| t.contains("brief")));
    }

    #[test]
    fn a_skill_that_held_up_names_the_conversations_of_all_that_went_into_it() {
        let (_dir, l) = learned();
        let text = |n: &str| Some(format!("---\ndescription: {n} to clients\n---\n## Steps\nWrite {n}.\n"));
        let set = |files: Vec<(&str, Option<String>)>, why: &Why| {
            l.change(files.into_iter().map(|(n, t)| (skills::file(n), t)).collect(), why).unwrap();
        };
        set(vec![("letters", text("letters"))], &why(By::Talk, "a", "\"no\""));
        set(vec![("mails", text("mails"))], &why(By::Review, "b", "\"no\""));
        set(vec![("mails", text("short mails")), ("letters", None)], &why(By::TidyUp, "hidden", ""));
        set(vec![("notes", text("notes"))], &why(By::Talk, "c", "\"no\""));
        assert!(proven_skills(&l).is_empty(), "nobody used them");
        let used = |n: &str, corrected: bool| {
            l.keep("uses", |all: &mut std::collections::BTreeMap<String, skills::Uses>| all.entry(n.into()).or_default().since.push(("x".into(), corrected))).unwrap()
        };
        used("mails", false);
        used("notes", true);
        let all = proven_skills(&l);
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].name.as_str(), all[0].about.as_str(), all[0].text.as_str()), ("mails", "short mails to clients", "## Steps\nWrite short mails."));
        assert_eq!((all[0].sessions.concat().as_str(), all[0].afterwards), ("ab", true));
        used("mails", true);
        assert!(proven_skills(&l).is_empty());
        crate::proven(&l, "mails").unwrap();
        assert_eq!(proven_skills(&l).len(), 1);

        // What was counted for a text that failed its proof says nothing about the one that comes back.
        let file = l.path(&skills::file("letters"));
        set(vec![("letters", text("letters"))], &why(By::Talk, "d", ""));
        let old = std::fs::read(&file).ok();
        set(vec![("letters", text("long letters"))], &why(By::Talk, "e", ""));
        used("letters", false);
        let new = std::fs::read(&file).ok();
        crate::proof_failed(&l, &[crate::Tried { file: file.clone(), old, new }]).unwrap();
        assert!(l.read(&skills::file("letters")) == text("letters") && proven_skills(&l).len() == 1);
        used("letters", false);
        assert_eq!(proven_skills(&l).len(), 2);
        // Nor does it for what the user made of it by hand.
        std::fs::write(&file, text("my letters").unwrap()).unwrap();
        assert_eq!(proven_skills(&l).len(), 1);
    }
}
