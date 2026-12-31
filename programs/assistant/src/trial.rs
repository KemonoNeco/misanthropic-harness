//! One run of a proof: a plain agent does the task with the text that the run is with, and reaches neither the rules for
//! grading nor the changed files. Nothing of the assistant itself takes part, since that would hold the new version already. And the
//! end of a proof, which the assistant has to know of if it was about something that it learned.

use misan_database::{random, Database, Held};
use misan_harness::agent::Ended;
use misan_harness::model::{Asker, Model};
use misan_harness::session::{self, Config};
use misan_harness::settings::{display, Settings};
use misan_plugin_clearance::Clearance;
use misan_plugin_growth::learned::Learned;
use misan_plugin_growth::{proof_had_failed, proof_passed, Tried};
use misan_plugin_outcomes::proof::{Commands, Proof};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How the names of lists for one run begin in the database.
const RUN: &str = "proof-";

/// What is left to grade.
#[derive(Debug)]
pub struct Trial {
    pub run: String,
    pub work: PathBuf,
    /// The rules for grading it.
    pub rules: Option<PathBuf>,
    /// The agent's last answer, or how it ended without one.
    pub said: String,
}

/// What the user has to know before the tested agent may run these commands. A command that names the rules for grading is refused, but
/// nothing stops a program from reading them.
pub fn warns(commands: &[String]) -> Option<String> {
    let all: Vec<_> = commands.iter().map(|c| format!("\n  {c}")).collect();
    (!all.is_empty()).then(|| {
        format!(
            "Careful: the tested agent may run this:{}\nWhat it starts can read all that you can, the rules for grading too, such as a test or a \
             script that the agent wrote, and then its points say nothing. Name no command that a task can do without.",
            all.concat()
        )
    })
}

/// Does the next run without points. Only these commands can run, each exactly as it stands there. Nothing if all are done.
/// If the model can't be reached, the same run comes again.
///
/// With `cleared`, the model is at this service. It then only gets what is in folders that the user cleared for it. The folder of the proof has to
/// be one of them, and so have those of its tasks and files. For a text that the assistant learned, all that was read up to now has to, since it can
/// hold something of that. What the user takes back during a run counts from the next one.
pub async fn next(
    proof: &Path,
    model: Arc<dyn Model>,
    key: Option<(&str, &str)>,
    commands: Vec<String>,
    cleared: Option<(&Database, &Clearance, &str)>,
) -> Result<Option<Trial>, String> {
    next_in(None, proof, model, key, commands, cleared).await
}

/// The same for the assistant of this home, so that it can say how a folder is cleared there.
pub async fn next_in(
    home: Option<&Path>,
    proof: &Path,
    model: Arc<dyn Model>,
    key: Option<(&str, &str)>,
    commands: Vec<String>,
    cleared: Option<(&Database, &Clearance, &str)>,
) -> Result<Option<Trial>, String> {
    let said = |e: std::io::Error| e.to_string();
    let limits = cleared.map(|(db, c, service)| Limits::new(db, c, service, proof, home)).transpose()?;
    let proof = Proof::open(proof).map_err(said)?;
    let Some(run) = proof.next().map_err(said)? else { return Ok(None) };
    let settings = proof.close(Settings::new(&run.work).map_err(said)?)?;
    if let Some((name, value)) = key {
        settings.hide_key(name, value);
    }
    let mut c = Config::new(model, settings, Arc::new(Commands(commands)));
    c.skills.clear();
    // Whoever starts this says whether they are kept.
    c.requests = Asker::now().and_then(|a| a.requests);
    let mut texts = String::new();
    for file in run.text.iter().flatten() {
        let text = std::fs::read_to_string(file).map_err(said)?;
        texts += &format!("Work by these instructions:\n<instructions>\n{}\n</instructions>\n\n", text.trim());
    }
    if let Some(l) = &limits {
        c = l.list.session(false).guards(c, |_| Some(l.service.clone()));
    }
    let mut agent = session::start(c).await.map_err(said)?;
    let ended = agent.say(&format!("{texts}{}", run.task), &mut |_| {}).await.map_err(|e| e.to_string())?;
    let said = match ended {
        Ended::Answer(text) => text,
        other => format!("[It ended without an answer: {other:?}]"),
    };
    Ok(Some(Trial { rules: proof.rules(&run.id), run: run.id, work: run.work, said }))
}

/// What a service may see during a run. It is a list of its own, since the folders of the runs have no place in that of the
/// conversations.
struct Limits {
    db: Database,
    list: Clearance,
    name: String,
    /// As long as it is there, no other program takes the list for one that was left behind.
    held: Option<Held>,
    service: String,
}

impl Limits {
    fn new(db: &Database, all: &Clearance, service: &str, proof: &Path, home: Option<&Path>) -> Result<Limits, String> {
        let said = |e: std::io::Error| e.to_string();
        let real = |f: &Path| f.canonicalize().unwrap_or_else(|_| f.into());
        let sources = Proof::open(proof).map_err(said)?.sources();
        let mut needed: BTreeSet<_> = sources.iter().map(|f| real(f)).filter(|f| !all.is_own(f)).collect();
        // What the assistant learned may lie elsewhere, with a link to it.
        if sources.iter().any(|f| all.is_own(f) || all.is_own(&real(f))) {
            needed.extend(all.read().map_err(said)?);
        }
        // Also if the assistant keeps it, since the runs are in there.
        needed.insert(real(proof));
        if let Some(first) = all.not_cleared(service, &needed).map_err(said)?.first() {
            let how = home.map_or_else(|| format!("misan-assistant clear {service} \"{}\"", display(first)), |h| crate::to_clear(service, first, h));
            return Err(format!("{service} may not see what is in {}, which this proof needs. Allow it with: {how}", display(first)));
        }
        // Those of programs that were killed.
        db.forget_unheld(RUN).map_err(|e| e.to_string())?;
        let name = format!("{RUN}{}-{}", std::process::id(), random());
        let held = db.hold(&name).map_err(|e| e.to_string())?;
        let list = Clearance::open(db, &name, None, &[]).map_err(said)?;
        let limits = Limits { db: db.clone(), list, name, held, service: service.into() };
        let folders: Vec<_> = all.cleared().map_err(said)?.remove(service).into_iter().flatten().collect();
        limits.list.set(service, &folders).map_err(said)?;
        Ok(limits)
    }
}

impl Drop for Limits {
    fn drop(&mut self) {
        self.held = None;
        // If that fails, the next run does it.
        let _ = self.db.forget_unheld(&self.name);
    }
}

/// Decides a proof. The change is kept only if it did better, and else taken back, with a line in the journal if the assistant had learned
/// it. A learned skill that passed is listed as proven from then on. If the proof was decided elsewhere before, this notes the same.
pub fn finish(home: &Path, proof: &Path) -> Result<String, String> {
    let said = |e: std::io::Error| e.to_string();
    let proof = Proof::open(proof).map_err(said)?;
    let learned = Learned::new(&home.join("agents").join(crate::AGENT), crate::now().utc_offset);
    let files: Vec<_> = proof.versions().map_err(said)?.into_iter().map(|v| Tried { file: v.file, old: v.old, new: v.new }).collect();
    let outcome = match proof.outcome().map_err(said)? {
        Some(o) => {
            if !o.kept {
                proof_had_failed(&learned, &files)?;
            }
            o
        }
        // The proof first, since it looks whether each link still leads where it did.
        None => proof.finish(|| proof.put_back().and_then(|()| proof_had_failed(&learned, &files).map_err(std::io::Error::other))).map_err(said)?,
    };
    let ((before, now), (others_before, others_now)) = (outcome.aside, outcome.rest);
    let kept = if outcome.kept { "Kept" } else { "Undone" };
    let mut text = format!(
        "{kept}, since {}. Set aside: {before:.1} before, {now:.1} now. Others: {others_before:.1} before, {others_now:.1} now.",
        outcome.why
    );
    if outcome.kept {
        let names = proof_passed(&learned, &files)?;
        if !names.is_empty() {
            text += &format!(" From now on this is listed as proven: {}.", names.join(", "));
        }
    }
    Ok(text)
}
