//! The tidy-up: puts away what nobody used, and lets the agent work what it noticed into its character. All of it can be taken
//! back at once.

use crate::learned::{seconds, Change, Learned, SELF};
use crate::review::{alone, by_itself, Done, Failed, Reviewed, Reviews, STATE};
use crate::{drafts, prompts, skills, topics, voice, Alone, Growth, Mode};
use misan_harness::session::Config;
use misan_harness::store::Store;
use std::path::Path;
use std::time::{Duration, SystemTime};

const DAY: u64 = 24 * 60 * 60;

/// Whether the model may see what was taken from this conversation. Of one that is gone, nobody knows where it was.
pub(crate) fn may_see(how: &Reviews, store: Option<&Store>, session: &str) -> bool {
    how.folders.is_none() || store.and_then(|s| s.get(session).ok()).is_some_and(|s| how.may_see(&s.project))
}

/// The topics that enough conversations speak for, if the model may see all of these.
fn ready(learned: &Learned, growth: &Growth, how: &Reviews, store: Option<&Store>) -> Vec<topics::Topic> {
    if !growth.character {
        return vec![];
    }
    let is_ready = |t: &topics::Topic| t.balance() >= growth.limits.conversations as i64 && t.sessions().all(|s| may_see(how, store, s));
    topics::load(learned).into_iter().filter(is_ready).collect()
}

/// Since when a tidy-up is due, if it is. The store tells which topics the model may see.
pub fn tidy_due(store: &Store, agents: &Path, agent: &str, growth: &Growth, how: &Reviews, now: SystemTime) -> Option<SystemTime> {
    let learned = Learned::new(&agents.join(agent), 0);
    let state: Reviewed = learned.kept(STATE);
    if state.began == 0 {
        return None;
    }
    let ready = !ready(&learned, growth, how, Some(store)).is_empty();
    // Those that were left by a model that had not passed, or from before it was trusted.
    let waits = how.passed && drafts::of(&learned).iter().any(|d| d.id > state.drafts && d.is_on(growth.character, growth.skills) && d.may_go_to(&how.folders));
    let days = seconds(now).saturating_sub(state.last_tidy.max(state.began)) / DAY;
    (ready || waits || state.since_tidy >= how.tidy_after || (state.since_tidy > 0 && days >= how.tidy_days)).then(|| {
        // Only something new makes it another one, so that one that keeps failing can be told from the next.
        let newest = state.seen.values().map(|(_, at)| *at).max().unwrap_or(0);
        SystemTime::UNIX_EPOCH + Duration::from_secs(newest.max(state.last_tidy).max(state.began))
    })
}

/// Tidies up. The configuration is one for a session with this agent. If `how` names folders, it needs the store to know which
/// topics and drafts come from there.
pub async fn tidy_up(mut c: Config, growth: &Growth, how: &Reviews) -> Result<Done, Failed> {
    let (Some(agents), Some(agent)) = (c.agents.clone(), c.agent.clone()) else {
        return Err("A tidy-up needs the folder with the agents, and one of them.".to_string().into());
    };
    let learned = Learned::new(&agents.join(agent), c.utc_offset.unwrap_or(0));
    let now = SystemTime::now();
    let first = learned.journal().last().map_or(0, |c| c.id);
    let store = c.store.clone();
    let topics = ready(&learned, growth, how, store.as_ref());
    // Any of its changes can hold what it read in any of the topics.
    let project = |s: &str| store.as_ref().and_then(|t| t.get(s).ok()).map_or(String::new(), |s| s.project);
    let mut projects: Vec<_> = topics.iter().flat_map(|t| t.sessions()).map(project).collect();
    projects.sort();
    projects.dedup();
    let mode = Mode::TidyUp { batch: format!("tidy-{}-{first}", seconds(now)), drafts: !how.passed, projects };
    put_away(&learned, growth, &mode, seconds(now))?;

    let had: Vec<u64> = drafts::of(&learned).iter().map(|d| d.id).collect();
    let mut done = Done::default();
    let task = task(&learned, growth, how, &topics);
    if let Some(task) = task {
        // Its own work, not a conversation about a project.
        (c.store, c.memory, c.over) = (None, None, None);
        done = alone(c, Alone { growth: growth.clone(), mode: mode.clone() }, how, "tidy-up", prompts::tidy_up(growth), task).await?;
    }
    // Drafts that it put into effect are gone. If it was cut short, it looked at none after the last of them. Without any, all count as looked
    // at, or it would try the same again and again.
    let looked_at = {
        let left: Vec<u64> = drafts::of(&learned).iter().map(|d| d.id).collect();
        let dealt_with = had.iter().filter(|id| !left.contains(id)).max();
        dealt_with.filter(|_| done.cut_short).or(had.iter().max()).copied().unwrap_or(0)
    };
    // A topic that was left out, or waits in a draft, has to come up again before it counts.
    let drafts = drafts::of(&learned);
    let is_drafted = |t: &topics::Topic| {
        let names = |d: &drafts::Draft| d.input["topics"].as_array().is_some_and(|all| all.iter().any(|n| *n == *t.name));
        drafts.iter().any(|d| !d.skill && names(d))
    };
    let mut left = ready(&learned, growth, how, store.as_ref());
    left.retain(|t| topics.iter().any(|o| o.name == t.name));
    let (drafted, open): (Vec<_>, Vec<_>) = left.into_iter().partition(is_drafted);
    if done.cut_short && !open.is_empty() {
        let names: Vec<_> = open.iter().map(|t| t.name.as_str()).collect();
        return Err(format!("The tidy-up ended before it had looked at these topics: {}. {}", names.join(", "), done.said).into());
    }
    let marks = drafted.into_iter().map(|t| (t, "drafted", "Waits in a draft."));
    for (mut t, mark, reason) in marks.chain(open.into_iter().map(|t| (t, "passed over", "Looked at, and left as it is."))) {
        t.done(&learned.today(), "tidy-up", mark);
        learned.change(vec![(topics::file(&t.name), Some(t.text()))], &by_itself(&mode, reason))?;
    }
    learned.keep(STATE, |r: &mut Reviewed| {
        (r.since_tidy, r.last_tidy) = (0, seconds(now));
        if how.passed {
            r.drafts = r.drafts.max(looked_at);
        }
    })?;
    done.changes = learned.journal().iter().filter(|c| c.id > first).map(|c| c.id).collect();
    Ok(done)
}

/// Puts skills away that nobody used, and topics without news. The journal keeps them.
fn put_away(learned: &Learned, growth: &Growth, mode: &Mode, now: u64) -> Result<(), String> {
    let journal = learned.journal();
    let last = |file: &str| journal.iter().rev().find(|c: &&Change| c.file == file).map(|c| c.at);
    let old = |at: u64, days: u64| now.saturating_sub(at) / DAY >= days;
    let mut files = vec![];
    if growth.skills {
        let uses = skills::uses_of(learned);
        for name in skills::names(learned) {
            let file = skills::file(&name);
            // Without a change in the journal, the user wrote it.
            let Some(changed) = last(&file).filter(|_| !learned.is_the_users(&file)) else { continue };
            if old(uses.get(&name).map_or(0, |u| u.last).max(changed), growth.limits.skill_days) {
                files.push((file, None, format!("The skill {name} was not used for {} days.", growth.limits.skill_days)));
            }
        }
    }
    if growth.character {
        for t in topics::load(learned) {
            let file = topics::file(&t.name);
            if last(&file).is_some_and(|at| old(at, growth.limits.topic_days)) {
                files.push((file, None, format!("Nothing new on {} for {} days.", t.name, growth.limits.topic_days)));
            }
        }
    }
    for (file, text, reason) in files {
        learned.change(vec![(file, text)], &by_itself(mode, &reason))?;
    }
    Ok(())
}

/// What the agent has to look at. Nothing if there is too little to tidy.
fn task(learned: &Learned, growth: &Growth, how: &Reviews, ready: &[topics::Topic]) -> Option<String> {
    let mut text = prompts::TIDY_UP.to_string();
    let mut any = !ready.is_empty();
    if growth.character {
        text += &format!("\n\nThe character card as it is now:\n{}", learned.read(SELF).unwrap_or_else(|| "none yet".into()));
        if let Some(k) = learned.read(voice::KEEP) {
            text += &format!("\nThe user wants this to stay as it is:\n{k}");
        }
        let all: Vec<_> = ready.iter().map(|t| format!("{}: {}\n{}", t.name, t.about, t.new_lines().join("\n"))).collect();
        text += &format!("\n\nTopics that are ready:\n{}", if all.is_empty() { "none".into() } else { all.join("\n") });
    }
    if growth.skills {
        let notes = learned.names("learned/notes", Some(".md"));
        any |= notes.len() > 1;
        let notes: Vec<_> = notes.iter().filter_map(|n| Some(format!("- {n}: {}", learned.read(&voice::note_file(n))?.trim()))).collect();
        text += &format!("\n\nThe notes:\n{}", notes.join("\n"));
        let uses = skills::uses_of(learned);
        let names = skills::names(learned);
        any |= names.len() > 1;
        let count = |n: &String| uses.get(n).map_or((0, 0), |u| (u.count, u.since.iter().filter(|(_, c)| *c).count()));
        let lines: Vec<_> = names.iter().map(|n| (n, count(n))).map(|(n, (u, c))| format!("- {n}: used {u} times, corrected {c} times")).collect();
        text += &format!("\n\nThe learned skills:\n{}", lines.join("\n"));
    }
    if how.passed {
        let waiting: Vec<_> = drafts::of(learned).iter().filter(|d| d.is_on(growth.character, growth.skills) && d.may_go_to(&how.folders)).map(|d| format!("Draft {}, because of {}:\n{}", d.id, d.evidence, d.words())).collect();
        if !waiting.is_empty() {
            any = true;
            text += "\n\nDrafts by a weaker model, whose quotes were checked. Put those into effect that are right and useful, with what=draft. \
                If several are for the same note, only the last would stay, so write one note from them instead:\n";
            text += &waiting.join("\n");
        }
    }
    any.then_some(text)
}
