//! Shows how a program gives agents a folder besides the project, in which they change files without a question.

use misan_harness::plugin::{Look, Plugin, Registry};
use misan_harness::settings::display;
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
        to.instructions(&format!("Drafts go into {}. Those whose name begins with final are done.", display(&folder)));
        to.settings().folders().add(folder.clone());
        let is_final = move |p: &PathBuf| p.starts_with(&folder) && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("final"));
        to.asks(move |look: &Look| match look.access {
            Access::Change(files) if files.real().iter().any(&is_final) => Some("This draft is marked as final.".into()),
            _ => None,
        });
        Ok(())
    }
}
