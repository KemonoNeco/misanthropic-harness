//! The database of one home: its conversations, and what its programs share, such as the count of what models cost and the folders
//! that are cleared. The program starts it once. All else in the home are files.
//!
//! So the two only mean something together: memories lie in files, and the database knows from which folders they come. With another
//! database, or an old copy of the right one, they would go to a service without a question, and the limit of the month could be spent
//! once more. So both have the same id, which is another one after each start. If they differ, nothing starts until the user said that
//! it goes on with this database: [`Base::accept`]. If another one takes its place while a program runs, that program does nothing with it.

use crate::Choices;
use misan_database::{real, Database, Error, Place};
use misan_harness::settings::display;
use misan_harness::store::Store;
use serde::{Deserialize, Serialize};
use std::fs::{File, TryLockError};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The file in the home with its id, and the name of that in the database.
pub(crate) const ID: &str = "database-id";
/// Whoever uses the home shares this lock, so that nobody gives it another database meanwhile.
const USED: &str = "database.lock";

/// What the database has.
#[derive(Default, Deserialize, Serialize)]
struct Id {
    now: String,
    /// The id of the home when this one was given, since a program can be stopped before the home has it too. Nothing as long as no home
    /// ever had one from here.
    before: Option<String>,
}

/// Its server runs as long as this or a copy of the two is there, and ends with the last program that uses it.
pub struct Base {
    pub(crate) home: PathBuf,
    pub(crate) store: Store,
    /// On a line of its own, so that a long save doesn't hold up a request that only wants to count.
    pub(crate) shared: Database,
    /// None in tests.
    pub(crate) used: Option<Arc<Used>>,
}

/// Says that a program uses the home, for as long as this is there.
pub(crate) struct Used(File);

impl Drop for Used {
    fn drop(&mut self) {
        // To close the file is not enough: a program that is being started right now has it too for a moment.
        let _ = self.0.unlock();
    }
}

fn sessions(home: &Path) -> PathBuf {
    home.join("sessions")
}

/// The folder that the user named for the database. If they named none, the last one has to be there, unless they accept a new one in
/// its place.
fn named(home: &Path, database: Option<&Path>, accept: bool) -> io::Result<Option<PathBuf>> {
    let gone = misan_import::last(&sessions(home))?.filter(|l| database.is_none() && !misan_import::has_data(l));
    match gone {
        Some(gone) if !accept => {
            let why = format!(
                "The database of the sessions in {} was in {}, and isn't there any more. Bring it back, or name the folder where it is now \
                 with --database. Only if it is gone for good, start once with --accept-database. That makes a new and empty one there, \
                 says what that means, and ends.",
                display(&sessions(home)), display(&gone)
            );
            Err(io::Error::new(io::ErrorKind::NotFound, why))
        }
        gone => Ok(database.map(Path::to_path_buf).or(gone)),
    }
}

impl Base {
    /// Starts the server of this home if it doesn't run yet. The first time, this fetches PostgreSQL and takes over what an earlier
    /// version saved, and `tell` hears of it. `database` is the folder for it if the user named one, which is remembered. Neither it
    /// nor the sessions can lie in one of the `projects`, which the agent works in. If the home had another database so far, that is an
    /// error, and nothing changes.
    pub fn start(home: &Path, database: Option<&Path>, projects: &[&Path], tell: &dyn Fn(&str)) -> io::Result<Base> {
        Base::begin(home, database, projects, false, tell)
    }

    /// The same if the user said that the home goes on with this database, whatever it had so far. Then no folder counts as cleared for
    /// a service any more, and what is in the home goes to none until the user clears that. `tell` says so.
    pub fn accept(home: &Path, database: Option<&Path>, projects: &[&Path], tell: &dyn Fn(&str)) -> io::Result<Base> {
        Base::begin(home, database, projects, true, tell)
    }

    fn begin(home: &Path, database: Option<&Path>, projects: &[&Path], accept: bool, tell: &dyn Fn(&str)) -> io::Result<Base> {
        let database = &named(home, database, accept)?;
        let database = database.as_deref();
        let (saved, server) = misan_import::folders(&sessions(home), database)?;
        // A session refuses that too, but only once all is set up there.
        for project in projects {
            let project = real(project)?;
            if let Some(f) = [&saved, &server].into_iter().find(|f| f.starts_with(&project)) {
                let why = format!("What the assistant saves must not lie in the folder that it works in, but {} does.", display(f));
                return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
            }
        }
        // Before a new one is made there.
        if !accept && !misan_import::has_data(&server) && id(home)?.is_some() {
            return Err(another(home, &server));
        }
        let (mut shared, mut used) = (None, None);
        let opened = misan_import::open_if(&sessions(home), database, tell, |opened| {
            let db = Database::open(opened.place.clone())?;
            used = Some(Arc::new(meet(home, &db, &server, accept, tell)?));
            shared = Some(db);
            Ok(())
        })?;
        let shared = shared.ok_or_else(|| io::Error::other("The database was not opened."))?;
        Ok(Base { home: home.into(), store: opened.store, shared, used })
    }

    /// With a database that runs already. For tests.
    #[doc(hidden)]
    pub fn at(home: &Path, place: Place) -> io::Result<Base> {
        Ok(Base { home: home.into(), store: Store::in_database(&sessions(home), place.clone())?, shared: Database::open(place)?, used: None })
    }

    /// Whether the database of this home was set up already, also if it is gone. Makes nothing.
    pub fn is_there(home: &Path, database: Option<&Path>) -> io::Result<bool> {
        let database = named(home, database, false)?;
        Ok(misan_import::has_data(&misan_import::folders(&sessions(home), database.as_deref())?.1) || id(home)?.is_some())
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

/// The id of the home, or nothing if it never had a database.
fn id(home: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(home.join(ID)) {
        // One that is empty is damaged, and fits to none.
        Ok(text) => Ok(Some(text.trim().to_string()).map(|t| if t.is_empty() { "?".into() } else { t })),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Makes sure that the two belong together, and gives both a new id if no other program uses the home. So an old copy of the database
/// has an old one. The result says that the home is in use.
fn meet(home: &Path, db: &Database, server: &Path, accept: bool, tell: &dyn Fn(&str)) -> io::Result<Used> {
    let _one_by_one = Choices::alone(home)?;
    let used = Used(File::options().create(true).truncate(false).write(true).open(home.join(USED))?);
    let is_alone = match used.0.try_lock() {
        Ok(()) => true,
        Err(TryLockError::WouldBlock) => false,
        Err(TryLockError::Error(e)) => return Err(e),
    };
    let ours = id(home)?;
    let shared = db.shared(ID, || json(&Id::default()))?;
    let its: Id = serde_json::from_str(&shared.read()?)?;
    let belongs = match &ours {
        Some(ours) => *ours == its.now || its.before.as_ref() == Some(ours),
        None => its.before.is_none(),
    };
    if !belongs {
        if !accept {
            return Err(another(home, server));
        }
        if !is_alone {
            let why = "Another program still uses this home with the database that it had so far. Close it first.";
            return Err(io::Error::new(io::ErrorKind::WouldBlock, why));
        }
        // First, since this has to be done again if it breaks off before the ids are the same.
        Choices::lists_in(home, db)?.start_over(home)?;
    }
    // An earlier version kept no list of what it read, or it is gone. If it comes back, all in it counts too.
    if ours.is_none() && knows(home)? && !home.join("clearance/book.json").exists() {
        Choices::lists_in(home, db)?.distrust(home)?;
    }
    if accept {
        tell(&match belongs {
            true if ours.is_none() => format!("This home had no database so far. Now it has the one in {}.", display(server)),
            true => format!("The database in {} is the one of this home already, so nothing changed.", display(server)),
            false => format!(
                "From now on, {} is the database of this home. No folder is cleared for a service any more. What the assistant learned so \
                 far goes to none until you clear {} for it, since nothing says where that came from. What models cost this month is \
                 counted on from what this database has, which is $0.00 in a new one.",
                display(server), display(home)
            ),
        });
    }
    if is_alone {
        let new = format!("{:016x}{:016x}", RandomState::new().hash_one(0), RandomState::new().hash_one(1));
        let save = |before: Option<&str>| {
            let text = json(&Id { now: new.clone(), before: before.map(String::from) })?;
            shared.change(|_| Ok((Some(text.clone()), String::new())))
        };
        save(ours.as_deref())?;
        write(home, &new)?;
        if ours.is_none() {
            save(Some(""))?;
        }
        used.0.unlock()?;
    }
    // Nobody took it meanwhile, since they come one by one.
    used.0.lock_shared()?;
    // It is given anew only while no program uses the home.
    db.place().stays(ID, &shared.read()?);
    Ok(used)
}

/// Whether anything was learned here, which is a text in one of these folders.
fn knows(home: &Path) -> io::Result<bool> {
    let mut folders = vec![home.join("memory"), home.join("agents")];
    while let Some(folder) = folders.pop() {
        let all = match std::fs::read_dir(&folder) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            all => all?,
        };
        for e in all {
            let e = e?;
            if e.path().extension().is_some_and(|e| e == "md") {
                return Ok(true);
            }
            if e.file_type()?.is_dir() {
                folders.push(e.path());
            }
        }
    }
    Ok(false)
}

fn json(id: &Id) -> Result<String, Error> {
    serde_json::to_string(id).map_err(|e| Error::Other(e.to_string()))
}

/// In one step that lasts, since the home would fit to no database with half of it.
fn write(home: &Path, id: &str) -> io::Result<()> {
    let new = home.join(format!("{ID}.new"));
    let mut file = File::create(&new)?;
    file.write_all(id.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(new, home.join(ID))
}

fn another(home: &Path, server: &Path) -> io::Error {
    let what = if misan_import::has_data(server) { "is not the one that this home had so far, or it is an old copy of it" } else { "isn't there" };
    let before = misan_import::folders(&sessions(home), None).ok().map(|(_, b)| b).filter(|b| b != server && misan_import::has_data(b));
    let was = before.map(|b| format!(" That one is in {}.", display(&b))).unwrap_or_default();
    let why = format!(
        "The database in {} {what}.{was} Only the right one knows from which folders the assistant learned what it knows, which ones you \
         cleared for which service, and what was spent this month. So nothing starts, and nothing was changed. If you still have the \
         right one, bring it back, or name its folder with --database. If you want to go on with this one all the same, start once with \
         --accept-database, which says what that means and ends.",
        display(server)
    );
    io::Error::new(io::ErrorKind::InvalidData, why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_home_is_free_again_at_once() {
        let home = misan_testkit::home();
        let start = || Base::start(home.path(), None, &[], &|_| ()).unwrap();
        let base = start();
        let first = id(home.path()).unwrap();
        // As a program that is being started right then would have it.
        let _child = base.used.as_ref().unwrap().0.try_clone().unwrap();
        drop(base);
        let _base = start();
        assert_ne!(id(home.path()).unwrap(), first, "it counted as used by another program");
    }
}
