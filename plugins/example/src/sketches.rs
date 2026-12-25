//! Shows how a program gives agents a folder besides the project, in which they change files without a question.

use misan_harness::plugin::{Plugin, Registry};
use misan_harness::settings::display;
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
        to.instructions(&format!("Drafts go into {}.", display(&folder)));
        to.settings().folders().add(folder);
        Ok(())
    }
}
