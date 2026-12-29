//! The database of one home: its conversations, and what its programs share, such as the count of what models cost and the folders
//! that are cleared. The program starts it once. All else in the home are files.

use misan_database::{real, Database, Place};
use misan_harness::settings::display;
use misan_harness::store::Store;
use std::io;
use std::path::{Path, PathBuf};

/// Its server runs as long as this or a copy of the two is there, and ends with the last program that uses it.
pub struct Base {
    pub(crate) home: PathBuf,
    pub(crate) store: Store,
    /// On a line of its own, so that a long save doesn't hold up a request that only wants to count.
    pub(crate) shared: Database,
}

fn sessions(home: &Path) -> PathBuf {
    home.join("sessions")
}

impl Base {
    /// Starts the server of this home if it doesn't run yet. The first time, this fetches PostgreSQL and takes over what an earlier
    /// version saved, and `tell` hears of it. `database` is the folder for it if the user named one, which is remembered. Neither it
    /// nor the sessions can lie in one of the `projects`, which the agent works in.
    pub fn start(home: &Path, database: Option<&Path>, projects: &[&Path], tell: &dyn Fn(&str)) -> io::Result<Base> {
        let (saved, server) = misan_import::folders(&sessions(home), database)?;
        // A session refuses that too, but only once all is set up there.
        for project in projects {
            let project = real(project)?;
            if let Some(f) = [&saved, &server].into_iter().find(|f| f.starts_with(&project)) {
                let why = format!("What the assistant saves must not lie in the folder that it works in, but {} does.", display(f));
                return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
            }
        }
        let opened = misan_import::open(&sessions(home), database, tell)?;
        Ok(Base { home: home.into(), store: opened.store, shared: Database::open(opened.place)? })
    }

    /// With a database that runs already. For tests.
    #[doc(hidden)]
    pub fn at(home: &Path, place: Place) -> io::Result<Base> {
        Ok(Base { home: home.into(), store: Store::in_database(&sessions(home), place.clone())?, shared: Database::open(place)? })
    }

    /// Whether the database of this home was set up already. Makes nothing.
    pub fn is_there(home: &Path, database: Option<&Path>) -> io::Result<bool> {
        Ok(misan_import::folders(&sessions(home), database)?.1.join("data").is_dir())
    }

    /// Whether an earlier version saved conversations here, whether they were taken over or not.
    pub fn has_old(home: &Path) -> bool {
        sessions(home).join("sessions.db").is_file()
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// What the programs of this home share.
    pub fn shared(&self) -> &Database {
        &self.shared
    }
}
