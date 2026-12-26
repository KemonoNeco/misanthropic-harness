//! Shows how a program gives agents a folder besides the project, in which they change files without a question.

use misan_harness::plugin::{Look, Plugin, Registry};
use misan_harness::settings::{display, Below};
use misan_harness::tools::Access;
use std::io;
use std::path::PathBuf;

/// A folder for drafts that belong to no project. It comes from the user's settings, never from an agent.
pub struct Sketches(pub PathBuf);

impl Plugin for Sketches {
    fn name(&self) -> &str {
        "sketches"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let folder = to.settings().may_grant(&self.0).map_err(io::Error::other)?;
        // A folder with keys further down is none for drafts. Neither is one with too much to look at.
        if to.settings().keys_below(&folder, 1_000) != Below::Nothing {
            return Err(io::Error::other(format!("{} may hold keys or passwords.", display(&folder))));
        }
        to.instructions(&format!("Drafts go into {}. Those whose name begins with final are done.", display(&folder)));
        to.settings().folders().add(folder.clone());
        let drafts = folder.clone();
        let is_final = move |p: &PathBuf| p.starts_with(&folder) && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("final"));
        to.asks(move |look: &Look| match look.access {
            Access::Change(files) if files.real().iter().any(&is_final) => Some("This draft is marked as final.".into()),
            // It does not say what it changes there.
            Access::Within(f) if f.real().iter().any(|f| f.starts_with(&drafts) || drafts.starts_with(f)) => Some("Some of these drafts may be final.".into()),
            _ => None,
        });
        Ok(())
    }
}
