//! One run of a proof: a plain agent does the task with the text that the run is with, and reaches neither the rules for
//! grading nor the changed files. Nothing of the assistant itself takes part, since that would hold the new version already.

use misan_harness::agent::Ended;
use misan_harness::model::Model;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_outcomes::proof::{Commands, Proof};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

/// Does the next run without points. Only these commands can run, each exactly as it stands there. Nothing if all are done.
/// If the model can't be reached, the same run comes again.
pub async fn next(proof: &Path, model: Arc<dyn Model>, key: Option<(&str, &str)>, commands: Vec<String>) -> Result<Option<Trial>, String> {
    let said = |e: std::io::Error| e.to_string();
    let proof = Proof::open(proof).map_err(said)?;
    let Some(run) = proof.next().map_err(said)? else { return Ok(None) };
    let settings = proof.close(Settings::new(&run.work).map_err(said)?)?;
    if let Some((name, value)) = key {
        settings.hide_key(name, value);
    }
    let mut c = Config::new(model, settings, Arc::new(Commands(commands)));
    c.skills.clear();
    let mut texts = String::new();
    for file in run.text.iter().flatten() {
        let text = std::fs::read_to_string(file).map_err(said)?;
        texts += &format!("Work by these instructions:\n<instructions>\n{}\n</instructions>\n\n", text.trim());
    }
    let mut agent = session::start(c).await.map_err(said)?;
    let ended = agent.say(&format!("{texts}{}", run.task), &mut |_| {}).await.map_err(|e| e.to_string())?;
    let said = match ended {
        Ended::Answer(text) => text,
        other => format!("[It ended without an answer: {other:?}]"),
    };
    Ok(Some(Trial { rules: proof.rules(&run.id), run: run.id, work: run.work, said }))
}
