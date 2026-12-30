use crate::home::{SETTINGS, STARTED};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::settings::Settings;
use std::io;
use std::path::PathBuf;

/// The program that changes settings. A rule for a program also holds with the folder where it lies, and words that only name it are no
/// harm.
const RUNS: [&str; 4] = ["Bash(misan-engine *)", "Bash(misan-engine.exe *)", "PowerShell(misan-engine *)", "PowerShell(misan-engine.exe *)"];

/// Keeps every agent away from the settings of the model server, from what was measured, and from the program and the model that
/// are started, also where the user would say yes. The base knows how, see
/// [`Settings::close`](misan_harness::settings::Settings::close).
pub struct Engine {
    folder: PathBuf,
}

impl Engine {
    /// `folder` is where `misan-engine` keeps its files, see [`home::usual`](crate::home::usual).
    pub fn new(folder: impl Into<PathBuf>) -> Engine {
        Engine { folder: folder.into() }
    }

    /// The same for a program that makes its settings itself. It then holds for each session that is started with them, also for one
    /// with other plugins, such as work in the background.
    pub fn keeps_from(&self, mut settings: Settings) -> Result<Settings, String> {
        [SETTINGS, STARTED].iter().for_each(|file| settings.close(&self.folder.join(file)));
        RUNS.iter().try_fold(settings, |s, rule| s.deny(rule))
    }
}

impl Plugin for Engine {
    fn name(&self) -> &str {
        "engine"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        [SETTINGS, STARTED].iter().for_each(|file| to.close(&self.folder.join(file)));
        RUNS.iter().for_each(|rule| to.deny(rule));
        Ok(())
    }
}
