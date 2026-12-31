//! Texts that several programs change together, such as a count of what was spent.

use crate::{random, Database, Error, Held, Work};
use std::sync::Arc;
use std::time::Duration;

const TABLES: &[&str] = &["
    CREATE TABLE shared(name TEXT PRIMARY KEY, data TEXT NOT NULL);
    CREATE TABLE answers(id TEXT PRIMARY KEY, answer TEXT NOT NULL, at TIMESTAMPTZ NOT NULL DEFAULT now());
"];
/// Beside the name in the lock for a new text. A lock of two small numbers is never one of [`Database::hold`], which has one large.
const NEW: i32 = 0x6d69_7361;
const DATA: &str = "SELECT data FROM shared WHERE name = $1";
const TAKE: &str = "SELECT data FROM shared WHERE name = $1 FOR UPDATE";
/// The locks of this database for the names in `holders`, by the parts of the number that [`Database::hold`] locks.
const LOCKS: &str = "pg_locks l WHERE l.locktype = 'advisory' AND l.granted AND l.objsubid = 1
    AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
    AND l.classid = ((hashtextextended(name, 0) >> 32) & 4294967295)::oid
    AND l.objid = (hashtextextended(name, 0) & 4294967295)::oid";

/// The new texts for [`Shared::change_two`], where `None` leaves one as it is, and an answer.
pub type Two = (Option<String>, Option<String>, String);

/// A text that several programs change, one at a time. Copies are the same text.
#[derive(Clone)]
pub struct Shared {
    db: Database,
    name: String,
}

impl Database {
    /// The text with this name. If there is none yet, `first` gives it, once for all programs. Whoever asks meanwhile waits, half a
    /// minute at most. If `first` fails, there is still none. Like all work, it can run again if the line breaks off.
    pub fn shared(&self, name: &str, mut first: impl FnMut() -> Result<String, Error>) -> Result<Shared, Error> {
        self.migrate("shared", TABLES)?;
        self.work(|w| {
            w.run("SELECT pg_advisory_xact_lock($1, hashtext($2))", &[&NEW, &name])?;
            if w.rows(DATA, &[&name])?.is_empty() {
                w.run("INSERT INTO shared VALUES($1, $2)", &[&name, &first()?])?;
            }
            Ok::<_, Error>(())
        })?;
        Ok(Shared { db: self.clone(), name: name.into() })
    }

    /// Whether anyone else who is alive holds a name that begins like this ([`Database::hold`]). What this database holds itself
    /// doesn't count, but what another one does, also in this program.
    pub fn held_elsewhere(&self, prefix: &str) -> Result<bool, Error> {
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM holders WHERE starts_with(name, $1)
                           AND EXISTS(SELECT 1 FROM {LOCKS} AND l.pid <> pg_backend_pid()))"
        );
        Ok(self.look(|w| w.rows(&sql, &[&prefix]))?[0].get(0))
    }

    /// Deletes the shared texts whose names begin like this, but for those whose name somebody holds. So a text for a short time
    /// also goes if its program was killed: hold its name first, and only then make it.
    pub fn forget_unheld(&self, prefix: &str) -> Result<(), Error> {
        self.migrate("shared", TABLES)?;
        let sql = format!("DELETE FROM shared WHERE starts_with(name, $1) AND NOT EXISTS(SELECT 1 FROM {LOCKS})");
        self.work(|w| w.run(&sql, &[&prefix])).map(|_| ())
    }
}

fn gone(name: &str) -> Error {
    Error::Other(format!("The database has nothing with the name {name:?} any more."))
}

fn data(w: &mut Work, name: &str) -> Result<String, Error> {
    w.rows(DATA, &[&name])?.first().map(|r| r.get(0)).ok_or_else(|| gone(name))
}

impl Shared {
    pub fn read(&self) -> Result<String, Error> {
        self.db.look(|w| data(w, &self.name))
    }

    /// The same for whoever can't wait longer than this ([`Database::look_within`]).
    pub fn read_within(&self, most: Duration) -> Result<String, Error> {
        let name = self.name.clone();
        self.db.look_within(most, move |w| data(w, &name))
    }

    /// Changes it while nobody else can. `step` gets the text, and gives the new one (`None` leaves it as it is) and an answer,
    /// which this returns. If the line breaks off, `step` can run again, but the change is made only once. Only with
    /// [`Error::Away`], it isn't known whether it was made.
    pub fn change(&self, step: impl FnMut(&str) -> Result<(Option<String>, String), Error>) -> Result<String, Error> {
        self.change_if(None, step)
    }

    /// The same as long as this name is still ours, else [`Error::Taken`]. It has to be held by the same [`Database`].
    pub fn change_while(
        &self, held: &Held, step: impl FnMut(&str) -> Result<(Option<String>, String), Error>,
    ) -> Result<String, Error> {
        if !Arc::ptr_eq(&held.db.0, &self.db.0) {
            return Err(Error::Other(format!("The name {:?} is held on another line to the database.", held.name)));
        }
        self.change_if(Some(held), step)
    }

    /// Changes this text and the one with the other name in one step: both changes are saved, or none. Else like
    /// [`Shared::change`]. `step` gets nothing for the other one if there is none, and then can't make it. All who change the same
    /// two have to begin with the same one, or they could wait for each other.
    pub fn change_two(
        &self, other: &str, mut step: impl FnMut(&str, Option<&str>) -> Result<Two, Error>,
    ) -> Result<String, Error> {
        if other == self.name {
            return Err(Error::Other(format!("{other:?} can't be both of the two texts.")));
        }
        self.once(None, |w, data| {
            let its = w.rows(TAKE, &[&other])?.first().map(|r| r.get::<_, String>(0));
            let (new, its_new, answer) = step(data, its.as_deref())?;
            if let Some(text) = &its_new {
                if w.run("UPDATE shared SET data = $2 WHERE name = $1", &[&other, text])? == 0 {
                    return Err(gone(other));
                }
            }
            Ok((new, its_new.is_some(), answer))
        })
    }

    fn change_if(
        &self, held: Option<&Held>, mut step: impl FnMut(&str) -> Result<(Option<String>, String), Error>,
    ) -> Result<String, Error> {
        self.once(held, |_, data| step(data).map(|(new, answer)| (new, false, answer)))
    }

    /// `step` also says whether it changed anything else.
    fn once(
        &self, held: Option<&Held>, mut step: impl FnMut(&mut Work, &str) -> Result<(Option<String>, bool, String), Error>,
    ) -> Result<String, Error> {
        // The same in each try, so that the second one finds what the first one saved.
        let id = random();
        self.db.work(|w| {
            // First, since the first try can still be about to be saved. It has the row until then, so only after that it is certain
            // whether its number is there.
            let data = w.rows(TAKE, &[&self.name])?;
            if let Some(done) = w.rows("SELECT answer FROM answers WHERE id = $1", &[&id])?.first() {
                return Ok(done.get(0));
            }
            if let Some(held) = held {
                held.check(w)?;
            }
            let (new, more, answer) = step(w, data.first().ok_or_else(|| gone(&self.name))?.get(0))?;
            if let Some(new) = &new {
                w.run("UPDATE shared SET data = $2 WHERE name = $1", &[&self.name, new])?;
            }
            if new.is_some() || more {
                w.run("INSERT INTO answers(id, answer) VALUES($1, $2)", &[&id, &answer])?;
                // Without waiting for others, who delete the same ones.
                let old = "DELETE FROM answers WHERE id IN
                           (SELECT id FROM answers WHERE at < now() - INTERVAL '1 day' FOR UPDATE SKIP LOCKED)";
                w.run(old, &[])?;
            }
            Ok::<_, Error>(answer)
        })
    }
}
