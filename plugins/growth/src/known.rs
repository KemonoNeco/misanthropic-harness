//! What the agent learned, for agents that work on something else, such as a goal of the user. They read its notes, its skills and its memory. They
//! change nothing of it, and get nothing of who it is and how it talks.

use crate::learned::{Learned, SELF};
use crate::{kinds, skills, voice, Growth, Here, Mode};
use misan_harness::features::Feature;
use misan_harness::plugin::{Plugin, Registry, Section, Skills};
use misan_harness::session::Config;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The plugin for a session of such an agent.
pub struct Known {
    growth: Growth,
    /// Of the agent that learned it.
    folder: PathBuf,
}

impl Growth {
    /// Gives a session what the agent in this folder learned, with the memory in the other one if there is one. Its service has to be one that
    /// may see all of that.
    pub fn shares(&self, folder: &Path, memory: Option<&Path>, c: &mut Config) {
        if let Some(memory) = memory {
            c.memory = Some(memory.into());
            c.off.retain(|f| *f != Feature::Memory);
            c.off.push(Feature::MemorySaving);
        }
        c.plugins.push(Arc::new(Known { growth: self.clone(), folder: folder.into() }));
    }
}

impl Plugin for Known {
    fn name(&self) -> &str {
        "learned"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let g = &self.growth;
        // Also where the session has none of its tools.
        to.guard(&self.folder.join(SELF));
        to.guard(&self.folder.join("learned"));
        if g.memory {
            kinds::all().into_iter().for_each(|k| to.memory_kind(k));
        }
        if !g.skills {
            return Ok(());
        }
        let here = Arc::new(Here {
            learned: Learned::new(&self.folder, to.utc_offset()),
            limits: g.limits.clone(),
            mode: Mode::Talk,
            character: false,
            skills: true,
            folders: g.folders.clone(),
            session: to.session().into(),
            utc_offset: to.utc_offset(),
            events: to.events(),
            shaped: Arc::default(),
            turned: Arc::default(),
            place: None,
            settings: to.settings().clone(),
            address: to.address(),
        });
        let h = here.clone();
        let from = "The agent that talks with the user wrote these notes in earlier work. They can be out of date.";
        to.section(Section::new("What works here", from, g.limits.notes_chars, move || voice::notes(&h)).for_all());
        let rank = move |name: &str| skills::rank(&here, name);
        to.skills(Skills::new(self.folder.join("learned/skills"), HEADING, g.limits.skill_list, rank));
        Ok(())
    }
}

const HEADING: &str = "The agent that talks with the user wrote these from earlier work. Load the one that fits before you start:";
