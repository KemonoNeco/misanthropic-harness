use crate::home::SETTINGS;
use misan_harness::plugin::{Plugin, Registry};
use std::io;
use std::path::PathBuf;

/// The program that changes settings, by itself and with the folder where it lies. Words that only name it are no harm.
const RUNS: [&str; 4] = ["misan-engine *", "misan-engine.exe *", "*/misan-engine *", "*/misan-engine.exe *"];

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
}

impl Plugin for Engine {
    fn name(&self) -> &str {
        "engine"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.close(&self.folder.join(SETTINGS));
        for command in RUNS {
            to.deny(&format!("Bash({command})"));
            to.deny(&format!("PowerShell({command})"));
        }
        Ok(())
    }
}
