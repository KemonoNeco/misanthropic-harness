//! What a program can do with what the agent learned, without the agent: show it to the user, take a change back, and note how a proof
//! ended.

use crate::learned::{By, Learned, Why, SELF};
use crate::{says, skills, voice, Limits};
use std::path::{Path, PathBuf};

/// A change for the user to look at.
#[derive(Clone, Debug, PartialEq)]
pub struct Recent {
    /// With this number, it can be taken back.
    pub id: u64,
    /// On the user's clock.
    pub when: String,
    pub text: String,
}

/// The newest changes first. Those that are taken back together count as one.
pub fn recent(learned: &Learned) -> Vec<Recent> {
    let journal = learned.journal();
    let one = |(c, n): &(&crate::learned::Change, usize)| {
        let more = if *n > 1 { format!(" With {} more that were made together with it.", n - 1) } else { String::new() };
        Recent { id: c.id, when: c.when.clone(), text: says(c, c.undoes.is_some()) + &more }
    };
    voice::recent(&journal).iter().map(one).collect()
}

fn why(reason: String) -> Why {
    Why { by: By::Talk, reason, evidence: String::new(), session: String::new(), others: false, batch: None, draft: None }
}

/// Takes a change back at the user's own word, with all that were made together with it. Tells what was done.
pub fn take_back(learned: &Learned, limits: &Limits, id: u64) -> Result<String, String> {
    let (made, later) = voice::take_back(learned, limits, id, false, &why("You took it back.".into()))?;
    let mut text = made.iter().map(|c| says(c, true)).collect::<Vec<_>>().join("\n");
    if !later.is_empty() {
        let ids: Vec<_> = later.iter().map(|c| c.id.to_string()).collect();
        text += &format!("\nLater changes of the same files are gone too: {}. Taking back change {} brings them back.", ids.join(", "), made[0].id);
    }
    if made.iter().any(|c| c.file == SELF) {
        text += "\nIt counts from the next conversation on, or once this one is summed up.";
    }
    Ok(text)
}

/// A file that a proof was about, with its text before the change and with it. Nothing where there was no file.
#[derive(Clone, Debug, PartialEq)]
pub struct Tried {
    pub file: PathBuf,
    pub old: Option<Vec<u8>>,
    pub new: Option<Vec<u8>>,
}

/// The path of a file with links followed, also if it is gone.
fn real(path: &Path) -> PathBuf {
    let whole = path.ancestors().find_map(|a| Some((a, a.canonicalize().ok()?)));
    whole.and_then(|(a, real)| Some(real.join(path.strip_prefix(a).ok()?))).unwrap_or_else(|| path.into())
}

/// Its path in the agent's folder as the journal has it, if it is one of those texts.
fn known(learned: &Learned, file: &Path) -> Option<String> {
    let file = real(file);
    let parts: Vec<_> = file.strip_prefix(real(&learned.path(""))).ok()?.iter().map(|p| p.to_str()).collect::<Option<_>>()?;
    Some(parts.join("/")).filter(|f| f == SELF || (f.starts_with("learned/") && f.ends_with(".md")))
}

/// Notes that these files did better in a proof than what was there before. Gives the learned skills among them, which are listed as proven
/// from then on. One whose text is another by now is left out.
pub fn proof_passed(learned: &Learned, files: &[Tried]) -> Result<Vec<String>, String> {
    let mut all = vec![];
    for name in skills::names(learned) {
        let is_it = |t: &&Tried| known(learned, &t.file).is_some_and(|f| f == skills::file(&name));
        let Some(t) = files.iter().find(is_it) else { continue };
        if t.new.is_some() && learned.read(&skills::file(&name)).map(String::into_bytes) == t.new {
            skills::proven(learned, &name)?;
            all.push(name);
        }
    }
    Ok(all)
}

/// Those of the files that belong to what the agent learned, by their path there, with the old text and the tried one.
fn texts(learned: &Learned, files: &[Tried]) -> Vec<(String, Option<String>, Option<String>)> {
    let text = |b: &Option<Vec<u8>>| b.clone().map(String::from_utf8).transpose();
    let mut all = vec![];
    for t in files {
        if let (Some(f), Ok(old), Ok(new)) = (known(learned, &t.file), text(&t.old), text(&t.new)) {
            all.push((f, old, new));
        }
    }
    all
}

const FAILED: &str = "A proof did not show that the change helps.";

/// Puts those of the files back that belong to what the agent learned, since a proof did not show that the change helps. The journal notes
/// that it was tried, so that the old text does not pass for one by the user.
pub fn proof_failed(learned: &Learned, files: &[Tried]) -> Result<(), String> {
    noted(learned, || learned.put_back(texts(learned, files), &why(FAILED.into())))
}

/// Notes the same in the journal for files that were put back without it. Changes no file, and says nothing twice.
pub fn proof_had_failed(learned: &Learned, files: &[Tried]) -> Result<(), String> {
    noted(learned, || learned.was_put_back(texts(learned, files), &why(FAILED.into())))
}

/// The skills that this puts back have to show anew that they work, since what was counted since then belongs to the other text.
fn noted(learned: &Learned, back: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let last = learned.journal().last().map_or(0, |c| c.id);
    back()?;
    learned.journal().iter().filter(|c| c.id > last).filter_map(|c| skills::of_file(&c.file)).for_each(|n| skills::is_other_now(learned, n));
    Ok(())
}
