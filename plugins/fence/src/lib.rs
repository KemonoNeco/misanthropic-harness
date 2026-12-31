//! Runs scripts inside a fence: they reach the one folder that they were given and what Windows itself needs, no network, and
//! no keys. So a script needs no question where the agent may change files anyway. Its changes can be taken back, since the plugin
//! `undo` keeps the state from before.
//!
//! So far only for Windows. Elsewhere there is no such tool, and commands ask as they always do.

#[cfg(any(windows, test))]
mod programs;
#[cfg(any(windows, test))]
mod rights;
#[cfg(windows)]
mod run;
#[cfg(windows)]
mod windows;

use misan_harness::plugin::{Plugin, Registry};
use misan_plugin_undo::Store;
use std::io;
use std::path::{Path, PathBuf};

/// The plugin.
#[derive(Clone)]
pub struct Fence {
    folder: PathBuf,
    #[cfg_attr(not(windows), allow(dead_code))] // There is no fence elsewhere yet.
    store: Store,
}

impl Fence {
    /// `folder` is for its own files, and should be outside all projects. If a program was cut off while a script ran, the rights that
    /// the script had are taken back here, and so is what it must not make.
    ///
    /// An error means that no script can be fenced here, and says why.
    pub fn new(folder: &Path, store: &Store) -> io::Result<Fence> {
        #[cfg(windows)]
        {
            std::fs::create_dir_all(folder)?;
            let fence = Fence { folder: folder.canonicalize()?, store: store.clone() };
            run::try_out(&fence.folder, store)?;
            Ok(fence)
        }
        #[cfg(not(windows))]
        {
            let _ = (folder, store);
            Err(io::Error::other("so far, scripts can only be fenced on Windows"))
        }
    }
}

impl Plugin for Fence {
    fn name(&self) -> &str {
        "fence"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        // Its lists say what rights have to be taken back.
        to.guard(&self.folder.join("own"));
        #[cfg(windows)]
        {
            if let Some(text) = run::told(&self.folder.join("own")).filter(|t| !t.is_empty()) {
                to.notices().send(text);
            }
            let drafts = self.folder.join("drafts").join(to.session());
            std::fs::create_dir_all(&drafts)?;
            to.settings().folders().add(drafts.clone());
            to.tool(run::Script::new(self.folder.join("own"), drafts, self.store.of(to.session())));
        }
        Ok(())
    }
}
