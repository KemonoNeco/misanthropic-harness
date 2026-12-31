//! The review of a conversation: a session that nobody sees and that is not saved goes over a digest of it, and keeps what
//! helps later. What was reviewed is kept in the agent's folder, so nothing is lost if the program ends.

use crate::learned::{seconds, Learned, Why, SELF};
use crate::{digest, prompts, signs, topics, Alone, Growth, Mode};
use futures::future::BoxFuture;
use misan_harness::agent::Ended;
use misan_harness::decisions::Decider;
use misan_harness::guard::{decided_by, Answer, Approver, Choice, Question};
use misan_harness::model::{ErrorKind, Heard, Model, ModelError, Reply, Request};
use misan_harness::place::{labels_in, Place};
use misan_harness::plugin::Look;
use misan_harness::record::{Entry, Recorder};
use misan_harness::session::{self, Config};
use misan_harness::store::{Session, Store, Which};
use misan_harness::talk::{ByOthers, Talk, What};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// Makes a place from the label of a conversation, and from whether other people wrote in it.
pub type Places = Arc<dyn Fn(&str, bool) -> Place + Send + Sync>;

/// How reviews and tidy-ups run.
#[derive(Clone)]
pub struct Reviews {
    /// The model has shown that it judges well. Without this, what it changes about the agent and its skills waits as a draft.
    pub passed: bool,
    /// With `passed`, that also holds for conversations with other people in them, whose words can then change the agent without a yes of the user.
    /// They still can't change the memory, and its character only changes for the user's own words.
    pub with_others: bool,
    /// Replies of the model.
    pub steps: u32,
    /// Tokens that one run may take, in and out. No further request goes out once they are used up.
    pub tokens: u64,
    /// Bytes of the digest.
    pub digest: usize,
    /// How long a conversation has to rest first.
    pub rest: Duration,
    /// The project folders whose conversations the model may see. All, if this is not set.
    pub folders: Option<Vec<PathBuf>>,
    /// Also goes over conversations in which only others spoke, and the user did not, such as in a chat with several people. What
    /// it changes about the agent and its skills is a draft, also with `passed`, unless `with_others` is set. It has no memory.
    pub others: bool,
    /// How the notices begin that hold messages by other people. The review reads those too, and no other text by others, such as pages and the
    /// output of commands. Then what it changes about the agent and its skills is a draft, also with `passed`, unless `with_others` is set. Of the
    /// memories it can only change the profile, which rests on the user's own words.
    pub people: Vec<String>,
    /// Whether what this tool returns are messages by other people too, such as one that reads a channel. Then the same holds for them.
    pub reads_people: fn(&str) -> bool,
    /// The folder for the record, in which these runs get a folder of their own called `review`.
    pub record: Option<PathBuf>,
    /// Makes the place of a conversation from its label, and from whether other people wrote in it. What a review keeps is learned there, and in a
    /// place that others read, it only sees what was learned there. Without this, conversations with a label count as private.
    pub place: Places,
    /// Reviews until a tidy-up is due, and days, if there was a review meanwhile.
    pub tidy_after: u32,
    pub tidy_days: u64,
    /// Adds up the tokens while they are spent, so that a run that is stopped halfway counts too.
    pub used: Arc<AtomicU64>,
}

impl Default for Reviews {
    fn default() -> Reviews {
        Reviews {
            passed: false,
            with_others: false,
            steps: 12,
            tokens: 150_000,
            // About 30,000 tokens.
            digest: 100_000,
            rest: Duration::from_secs(30 * 60),
            folders: None,
            others: false,
            people: vec![],
            reads_people: |_| false,
            record: None,
            place: Arc::new(|label, _| Place::private(label)),
            tidy_after: 20,
            tidy_days: 7,
            used: Arc::default(),
        }
    }
}

impl Reviews {
    /// Whether this makes a conversation worth going over.
    fn counts(&self, what: &What) -> bool {
        matches!(what, What::User(_)) || self.others && matches!(what, What::Agent(_))
    }

    /// Whether the model may see what was said in this project folder.
    pub fn may_see(&self, project: &str) -> bool {
        may_see(&self.folders, project)
    }
}

/// Whether a project folder is in one of these. Without a list, all are.
pub(crate) fn may_see(folders: &Option<Vec<PathBuf>>, project: &str) -> bool {
    folders.as_ref().is_none_or(|all| all.iter().any(|f| is_in(project, f)))
}

/// Why a run did not get done. What it should do is still due.
#[derive(Clone, Debug, PartialEq)]
pub struct Failed {
    pub why: String,
    /// The model could not be reached or was too busy, so that nothing is wrong with the work itself.
    pub is_passing: bool,
}

impl From<String> for Failed {
    fn from(why: String) -> Failed {
        Failed { why, is_passing: false }
    }
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

/// What a run came to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Done {
    pub tokens: u64,
    /// What the model said at the end.
    pub said: String,
    /// The numbers of its changes in the journal.
    pub changes: Vec<u64>,
    /// It was stopped before it was through, by one of its limits.
    pub cut_short: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Reviewed {
    /// When the plugin was first used, in seconds since 1970. What was said before is not gone over.
    pub began: u64,
    /// Of each conversation, the last message that was seen, and when that was saved.
    pub seen: BTreeMap<String, (i64, u64)>,
    pub since_tidy: u32,
    pub last_tidy: u64,
    /// The last draft that a model that has passed looked at.
    #[serde(default)]
    pub drafts: u64,
}

pub(crate) const STATE: &str = "reviewed";

/// Notes that conversations from now on are to be reviewed.
pub(crate) fn begin(learned: &Learned) {
    if learned.kept::<Reviewed>(STATE).began == 0 {
        let now = seconds(SystemTime::now());
        let _ = learned.keep(STATE, |r: &mut Reviewed| if r.began == 0 { r.began = now });
    }
}

/// The conversations of an agent that have something new and rested long enough, with when they were last saved. The oldest
/// come first.
pub fn due(store: &Store, agents: &Path, agent: &str, how: &Reviews, now: SystemTime) -> Result<Vec<(Session, SystemTime)>, String> {
    let state: Reviewed = Learned::new(&agents.join(agent), 0).kept(STATE);
    if state.began == 0 {
        return Ok(vec![]);
    }
    let which = |archived| Which { agent: Some(agent.into()), archived, ..Which::default() };
    let said = |e: std::io::Error| format!("The saved sessions can't be read: {e}.");
    let mut all = store.list(&which(false)).map_err(said)?;
    all.extend(store.list(&which(true)).map_err(said)?);
    all.retain(|s| {
        let rested = now.duration_since(s.updated).is_ok_and(|d| d >= how.rest);
        let seen = state.seen.get(&s.id);
        rested && how.may_see(&s.project) && s.messages > 0 && seconds(s.updated) >= state.began && seen.is_none_or(|(_, at)| seconds(s.updated) > *at)
    });
    all.sort_by_key(|s| s.updated);
    all.dedup_by(|a, b| a.id == b.id);
    let mut found = vec![];
    for s in all {
        let talk = store.talk(&s.id).map_err(said)?;
        let from = begins(&state, store, &s, talk.parts());
        // Saved again without a new word of the user, such as with a new name.
        if talk.parts().iter().any(|p| p.id > from && how.counts(&p.what)) {
            let at = s.updated;
            found.push((s, at));
        }
    }
    Ok(found)
}

/// The last message that is not to be gone over: one that was seen, one from before the plugin was used, or in a copy of a
/// conversation, one that is in the other too.
fn begins(state: &Reviewed, store: &Store, s: &Session, parts: &[misan_harness::talk::Part]) -> i64 {
    let seen = state.seen.get(&s.id).map(|(id, _)| *id);
    let is_copy = seen.is_none() && s.parent.as_ref().is_some_and(|p| store.get(p).is_ok());
    let old = |p: &&misan_harness::talk::Part| seconds(p.at) < state.began || is_copy && p.at <= s.created;
    seen.unwrap_or(-1).max(parts.iter().filter(old).map(|p| p.id).max().unwrap_or(-1))
}

/// Whether the folder of a project is this one or lies in it.
fn is_in(project: &str, folder: &Path) -> bool {
    let flat = |t: &str| {
        let t = t.trim_start_matches(r"\\?\").replace('\\', "/");
        let t = t.trim_end_matches('/').to_string();
        if cfg!(windows) { t.to_lowercase() } else { t }
    };
    let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.into());
    let (project, folder) = (flat(project), flat(&folder.to_string_lossy()));
    project == folder || project.strip_prefix(&folder).is_some_and(|r| r.starts_with('/'))
}

/// Says no to everything, since nobody is there.
struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async {
            decided_by(Decider::Nobody, "a review asks nobody");
            Answer::No
        })
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}

/// Counts tokens, and asks no more once they are used up.
pub(crate) struct Counted {
    model: Arc<dyn Model>,
    most: u64,
    used: AtomicU64,
    /// For whoever started it.
    all: Arc<AtomicU64>,
    /// A request did not go out, since there were too few tokens left for it.
    refused: AtomicBool,
}

impl Counted {
    fn add(&self, tokens: u64) {
        self.used.fetch_add(tokens, Ordering::SeqCst);
        self.all.fetch_add(tokens, Ordering::SeqCst);
    }
}

impl Model for Counted {
    fn name(&self) -> &str {
        self.model.name()
    }
    fn behind(&self) -> String {
        self.model.behind()
    }
    fn window(&self) -> Option<u64> {
        self.model.window()
    }
    fn is_local(&self) -> bool {
        self.model.is_local()
    }
    fn address(&self) -> Option<String> {
        self.model.address()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            // What the request holds counts before it goes out, with about 4 bytes for a token.
            let bytes = r.system.len() + r.messages.iter().map(|m| format!("{m:?}").len()).sum::<usize>();
            let used = self.used.load(Ordering::SeqCst);
            if used + bytes as u64 / 4 > self.most {
                self.refused.store(true, Ordering::SeqCst);
                return Err(ModelError::new(ErrorKind::Auth, format!("{} of {} tokens are used up", used, self.most)));
            }
            self.add(bytes as u64 / 4);
            let reply = match self.model.reply(r, heard).await {
                Ok(r) => r,
                Err(e) => {
                    // Nobody took them, so a day without a connection uses up nothing.
                    if e.may_pass() {
                        self.used.fetch_sub(bytes as u64 / 4, Ordering::SeqCst);
                        self.all.fetch_sub(bytes as u64 / 4, Ordering::SeqCst);
                    }
                    return Err(e);
                }
            };
            self.add((reply.usage.input + reply.usage.output).saturating_sub(bytes as u64 / 4));
            Ok(reply)
        })
    }
}

const TOOLS: [&str; 7] = ["MemoryRead", "MemorySave", "HistorySearch", "HistoryRead", "Skill", "SelfChange", "SkillSave"];

/// Runs a session that nobody sees with this task. `system` stands in for the prompt of the agent that talks.
pub(crate) async fn alone(mut c: Config, growth: Alone, how: &Reviews, name: &str, system: String, task: String) -> Result<Done, Failed> {
    let model = Arc::new(Counted { model: c.model, most: how.tokens, used: AtomicU64::new(0), all: how.used.clone(), refused: false.into() });
    c.model = model.clone();
    c.approver = Arc::new(Nobody);
    (c.reviewer, c.review, c.page_reader, c.summaries, c.judge) = (None, None, None, None, None);
    (c.search, c.screen, c.findings, c.resume) = (None, None, None, None);
    c.mcp.clear();
    c.lsp.clear();
    c.hold_back.clear();
    // Earlier conversations can be from other folders of the same repository, which this model may not see, or one that reads
    // its drafts later.
    let is_open = how.folders.is_none() && how.passed;
    c.tools = Some(TOOLS.iter().filter(|t| is_open || !t.starts_with("History")).map(|t| t.to_string()).collect());
    c.options.max_steps = how.steps;
    (c.layered, c.options.system) = (false, system);
    if let Some(folder) = &how.record {
        c.record = Recorder::to(&folder.join("review")).map_err(|e| format!("The record can't be written: {e}."))?;
    }
    c.record.write(|| Entry::Notice { text: format!("{name}: {task}") });
    c.plugins = vec![Arc::new(growth)];
    let mut agent = session::start(c).await.map_err(|e| format!("The {name} could not start: {e}."))?.hears_first(task);
    let end = agent.go_on(&mut |_| {}).await;
    let tokens = model.used.load(Ordering::SeqCst);
    let cut_short = !matches!(end, Ok(Ended::Answer(_)));
    let said = match end {
        Ok(Ended::Answer(t)) => t,
        // What it did until then is done, and to do it all again would cost the same again.
        Ok(Ended::StepLimit) => format!("It stopped after {} steps.", how.steps),
        Ok(Ended::EndedBy { why, .. }) => format!("It was stopped: {why}"),
        Err(_) if tokens > 0 && model.refused.load(Ordering::SeqCst) => "It stopped, since its tokens were used up.".into(),
        Ok(other) => return Err(format!("The {name} did not come to an end: {other:?}.").into()),
        Err(e) => return Err(Failed { is_passing: e.may_pass(), why: format!("The {name} failed: {e}.") }),
    };
    Ok(Done { tokens, said, changes: vec![], cut_short })
}

/// Goes over a conversation. The configuration is one as for a session with the same agent, project, store and memory, whose
/// model does the review. If this is dropped before it ends, the conversation stays due, and what was saved is not saved twice.
pub async fn review(mut c: Config, growth: &Growth, session: &str, how: &Reviews) -> Result<Done, Failed> {
    let (Some(store), Some(agents)) = (c.store.clone(), c.agents.clone()) else {
        return Err("A review needs the store and the folder with the agents.".to_string().into());
    };
    let said = |e: std::io::Error| format!("The session {session} can't be read: {e}.");
    let about = store.get(session).map_err(said)?;
    let Some(agent) = about.agent.clone() else { return Err(format!("The session {session} has no agent.").into()) };
    let offset = c.utc_offset.unwrap_or(0);
    let learned = Learned::new(&agents.join(&agent), offset);
    let talk = Arc::new(store.talk(session).map_err(said)?);
    let state: Reviewed = learned.kept(STATE);
    let from = begins(&state, &store, &about, talk.parts());
    // What was said before the plugin was used goes to no model, not even for the context.
    let first = talk.parts().iter().position(|p| seconds(p.at) >= state.began).unwrap_or(talk.parts().len());
    let parts = &talk.parts()[first..];
    let Some(newest) = parts.last().map(|p| p.id).filter(|id| *id > from) else { return Ok(Done::default()) };

    let new: Vec<_> = parts.iter().filter(|p| p.id > from).cloned().collect();
    let profile = c.memory.as_ref().and_then(|m| std::fs::read_to_string(m.join("user/profile.md")).ok()).unwrap_or_default();
    // Without the head of the file, which the memory writes.
    let profile = profile.replace("\r\n", "\n");
    let head = profile.strip_prefix("---\n").and_then(|t| t.split_once("\n---\n")).map_or("", |(h, _)| h);
    let profile_places = head.lines().find_map(|l| l.strip_prefix("place:")).map(labels_in).unwrap_or_default();
    let profile = profile.strip_prefix("---\n").and_then(|t| t.split_once("\n---\n")).map_or(profile.clone(), |(_, t)| t.to_string());
    let has_user = new.iter().any(|p| matches!(p.what, What::User(_)));
    let by_people = |o: &&ByOthers| seconds(o.at) >= state.began && o.id <= newest && match &o.tool {
        Some(t) => (how.reads_people)(t),
        None => how.people.iter().any(|p| o.head.starts_with(p.as_str())),
    };
    let others: Vec<_> = talk.by_others().iter().filter(by_people).cloned().collect();
    c.place = about.place.as_deref().map(|l| (how.place)(l, !others.is_empty()));
    let place = c.place.clone().filter(Place::is_shared);
    // One from elsewhere is not for here.
    let profile = if place.as_ref().is_some_and(|p| !p.is_open(&profile_places)) { String::new() } else { profile };
    let shared = place.is_some();
    let mode = Mode::Review { shared, from, others: !others.is_empty(), drafts: !how.passed || !how.with_others && (!has_user || !others.is_empty()), talk: talk.clone(), profile, project: about.project.clone() };
    let mut done = Done::default();
    if new.iter().any(|p| how.counts(&p.what)) {
        // A topic of another place would be told to one where others read.
        let is_open = |s: &str| place.as_ref().is_none_or(|p| store.get(s).ok().and_then(|s| s.place).is_some_and(|l| p.is_open(&[l])));
        let may_see = |s: &str| crate::tidy::may_see(how, Some(&store), s) && is_open(s);
        let task = task(growth, &learned, &new, &digest::digest(parts, &others, from, how.digest), offset, may_see);
        let system = prompts::review(growth, !others.is_empty(), shared);
        c.over = Some(session.into());
        if !has_user {
            // It counts at once, and nobody whose word counts was there.
            c.memory = None;
        }
        let before = learned.journal().last().map_or(0, |c| c.id);
        done = alone(c, Alone { growth: growth.clone(), mode }, how, "review", system, task).await?;
        done.changes = learned.journal().iter().filter(|c| c.id > before).map(|c| c.id).collect();
    }
    let updated = seconds(about.updated);
    learned.keep(STATE, |r: &mut Reviewed| {
        r.seen.insert(session.into(), (newest, updated));
        r.since_tidy += 1;
    })?;
    // Of sessions that were deleted, nothing needs to be known.
    let gone: Vec<_> = learned.kept::<Reviewed>(STATE).seen.into_keys().filter(|id| store.get(id).is_err()).collect();
    if !gone.is_empty() {
        learned.keep(STATE, |r: &mut Reviewed| r.seen.retain(|id, _| !gone.contains(id)))?;
    }
    Ok(done)
}

fn task(growth: &Growth, learned: &Learned, new: &[misan_harness::talk::Part], digest: &str, offset: i32, may_see: impl Fn(&str) -> bool) -> String {
    let mut text = prompts::REVIEW.to_string();
    if growth.character {
        let f = signs::Figures::of(new, offset);
        let figures: Vec<_> = signs::Figures::NAMES.iter().filter_map(|n| Some(format!("- {n}: {}", f.named(n)?))).collect();
        text += &format!("\n\nWhat the harness counted, for `figure`:\n{}", figures.join("\n"));
        let topics = topics::list(learned, may_see);
        let topics = if topics.is_empty() { "none yet".into() } else { topics };
        text += &format!("\n\nTopics so far:\n{topics}");
        if learned.read(SELF).is_none() {
            text += "\n\nThe agent has no character card yet. If the user asked for a character or for a change of it, begin the card from the files of the user on the agent, if there are any.";
        }
    }
    format!("{text}\n\nThe conversation, from {}:\n{digest}\n[End of the conversation]", learned.today())
}

/// What stands in double quotes in a line, if it says something.
fn quotes(line: &str) -> Vec<String> {
    let l = line.replace(['“', '”', '„'], "\"");
    l.split('"').skip(1).step_by(2).filter(|q| !signs::says_little(q)).map(String::from).collect()
}

/// What stands against a call in a review. New lines of the profile must rest on the user's own words.
/// With messages by `others` in it, all other memories stay as they are, since they count at once. Where others read the conversation (`shared`),
/// there is often no profile, so there they can be written, but each line has to rest on the user's words like one of the profile.
pub(crate) fn against(look: &Look, talk: &Talk, from: i64, profile: &str, others: bool, shared: bool) -> Option<String> {
    // The memory takes other ways to write it for the same name.
    let name = look.input["name"].as_str().unwrap_or_default().trim().to_lowercase();
    let name = name.strip_suffix(".md").unwrap_or(&name).replace(|c: char| !c.is_alphanumeric(), "");
    if look.tool == "MemorySave" && name != "profile" && others && shared {
        let (about, text) = (look.input["description"].as_str().unwrap_or_default(), look.input["text"].as_str().unwrap_or_default());
        let quoted = |l: &str| quotes(l).iter().any(|q| talk.user_said(q).is_some_and(|i| talk.parts()[i].id > from));
        let bad: Vec<_> = std::iter::once(about).chain(text.lines()).filter(|l| !signs::words(l).is_empty() && !quoted(l)).collect();
        return (!bad.is_empty()).then(|| format!(
            "Other people wrote in this conversation, so the description and each line of the text of a memory end with the user's own words from it in \
             double quotes. These have none that the user wrote:\n{}", bad.join("\n")
        ));
    }
    if look.tool == "MemorySave" && name != "profile" && others {
        return Some("Other people wrote in this conversation, so of the memories only profile can be changed here.".into());
    }
    if look.tool != "MemorySave" || name != "profile" {
        return None;
    }
    let flat = |l: &str| signs::words(l).join(" ");
    let old: Vec<_> = profile.lines().map(flat).collect();
    let text = look.input["text"].as_str().unwrap_or_default();
    let is_new = |l: &&str| !flat(l).is_empty() && !old.contains(&flat(l));
    // A line that was there can be put in other words, as long as it keeps what the user said.
    let held = |t: &str, q: &str| format!(" {} ", flat(t)).contains(&format!(" {} ", flat(q)));
    let rests = |l: &str| quotes(l).iter().any(|q| held(profile, q) || talk.user_said(q).is_some_and(|i| talk.parts()[i].id > from));
    let bad: Vec<_> = text.lines().filter(is_new).filter(|l| !rests(l)).collect();
    if !bad.is_empty() {
        return Some(format!(
            "Each new line of the profile ends with the user's own words from this conversation in double quotes. These have none that the \
             user wrote:\n{}\nCopy the words exactly, or leave the line out. Keep the lines that were there. Save what you only concluded as a plain note.",
            bad.join("\n")
        ));
    }
    // One can be out of date. More at once is a profile that was written anew from this conversation alone.
    // A shorter quote is as good, since the profile has little room.
    let now: Vec<_> = text.lines().flat_map(quotes).collect();
    let is_lost = |l: &&str| !quotes(l).is_empty() && !quotes(l).iter().any(|q| held(text, q)) && !now.iter().any(|q| held(l, q));
    let lost: Vec<_> = profile.lines().filter(is_lost).collect();
    (lost.len() > 1).then(|| format!("This would lose what the profile says already. Save it again with these lines too, which can be shorter and can have a shorter part of the same quote:\n{}", lost.join("\n")))
}

/// Notes a change that no model asked for.
pub(crate) fn by_itself(mode: &Mode, reason: &str) -> Why {
    let (reason, evidence, session) = (reason.into(), String::new(), String::new());
    Why { by: mode.by(), reason, evidence, session, others: false, batch: mode.batch(), draft: None, places: None, model: None }
}
