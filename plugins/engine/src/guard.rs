use misan_harness::plugin::{Look, Plugin, Registry, XEffect};
use misan_harness::settings::display;
use misan_harness::tools::Access;
use std::io;
use std::path::{Path, PathBuf};

use crate::home::Home;

/// The program that changes settings.
const PROGRAM: &str = "misan-engine";
const WHY: &str = "The settings of the model server, what was measured, and the server itself are the user's. No agent changes them, also not with a yes. \
    Tell the user what to do instead.";

/// Keeps every agent away from the settings of the model server, from what was measured, and from the program and the model that
/// are started. Without a `server.json`, there is only the folder to guard.
pub struct Engine {
    folder: PathBuf,
}

impl Engine {
    /// `folder` is where `misan-engine` keeps its files, see [`home::usual`](crate::home::usual).
    pub fn new(folder: impl Into<PathBuf>) -> Engine {
        Engine { folder: folder.into() }
    }

    /// What no agent may change.
    fn closed(&self) -> Vec<PathBuf> {
        let own = Home::new(&self.folder).settings().map(|s| s.own).ok();
        std::iter::once(self.folder.clone()).chain(own.into_iter().flat_map(|o| [o.program, o.model])).collect()
    }
}

/// So that spellings of one path look the same.
fn plain(text: &str) -> String {
    text.replace('\\', "/").replace("//", "/").to_lowercase()
}

/// Whether a command names this file, or a folder and something in it. Also if it went to the folder first.
fn names(command: &str, path: &Path) -> bool {
    let whole = plain(&display(path));
    let own = path.file_name().map(|n| plain(&n.to_string_lossy())).unwrap_or_default();
    command.contains(&whole) || (!own.is_empty() && command.split(|c: char| c.is_whitespace() || "/\"'=;&|<>()".contains(c)).any(|w| w == own))
}

fn within(path: &Path, closed: &Path) -> bool {
    let (path, closed) = (plain(&display(path)), plain(&display(closed)));
    // Also a folder around it, which would take it along.
    Path::new(&path).starts_with(&closed) || Path::new(&closed).starts_with(&path)
}

fn against(look: &Look, closed: &[PathBuf], folder: &Path) -> bool {
    match look.access {
        // What works in a fence names whole folders, and asks about each file in them by itself.
        Access::Change(paths) => paths.real().iter().any(|p| closed.iter().any(|c| within(p, c))),
        Access::Shell(command) => {
            let command = plain(command);
            // Files are changed in more ways than a guess from the text can find. To read the folder, there is a tool.
            let folder_named = command.contains(&plain(&display(folder))) || command.contains(".misan/engine");
            let changes = look.effects.iter().any(|e| matches!(e, XEffect::WeakenOwnGuard));
            command.contains(PROGRAM) || folder_named || (changes && closed.iter().any(|c| names(&command, c)))
        }
        _ => false,
    }
}

impl Plugin for Engine {
    fn name(&self) -> &str {
        "engine"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let closed = self.closed();
        closed.iter().for_each(|c| to.guard(c));
        // As the guard names them, which follows links.
        let real = |c: &PathBuf| std::fs::canonicalize(c).ok();
        let closed: Vec<_> = closed.iter().cloned().chain(closed.iter().filter_map(real)).collect();
        let folder = self.folder.clone();
        to.rule(move |look| against(look, &closed, &folder).then(|| WHY.into()));
        Ok(())
    }
}
