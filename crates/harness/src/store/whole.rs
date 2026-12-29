//! Sessions as they move from one store to another, with all that is saved of them.

use super::db::{values, Row, Step, Wrong};
use super::{agent_name, failed, kept, session, set, Session, Store, COLUMNS};
use crate::store::json;
use std::collections::BTreeMap;
use std::io;

/// A session with all that is saved of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Whole {
    pub session: Session,
    pub events: Vec<Part>,
    /// What the agent, the tools and the plugins keep, by name.
    pub states: BTreeMap<String, String>,
}

/// One event of a session.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    /// Other events can name it by this.
    pub id: i64,
    /// The sub-agent, or empty.
    pub agent: String,
    /// In milliseconds.
    pub at: i64,
    pub kind: String,
    pub data: String,
    /// What the search finds of it.
    pub words: Option<String>,
}

impl Whole {
    /// As it is saved: PostgreSQL has no place for the character 0 in a text, nor for a very long name in an index.
    fn plain(mut self) -> Whole {
        let plain = |t: &mut String| {
            if t.contains('\0') {
                *t = t.replace('\0', "\u{fffd}");
            }
        };
        let s = &mut self.session;
        [&mut s.id, &mut s.project].into_iter().for_each(plain);
        [&mut s.parent, &mut s.agent, &mut s.name, &mut s.first].into_iter().flatten().for_each(plain);
        for e in &mut self.events {
            [&mut e.agent, &mut e.kind, &mut e.data].into_iter().chain(&mut e.words).for_each(plain);
            e.agent = agent_name(&e.agent);
        }
        self.states.values_mut().for_each(plain);
        self
    }
}

fn read(t: &mut Step, id: &str) -> Result<Option<Whole>, Wrong> {
    let Some(session) = t.row(&format!("SELECT {COLUMNS} FROM sessions WHERE id = $1"), values![id], session)? else { return Ok(None) };
    let first = if t.is_postgres() { "AND w.part = 0" } else { "" };
    let sql = format!(
        "SELECT e.id, e.at, e.agent, e.kind, e.data, w.text FROM events e LEFT JOIN words w ON {} {first}
         WHERE e.session = $1 ORDER BY e.id",
        t.of_event("w")
    );
    let part = |r: &Row| {
        Ok(Part { id: r.number(0)?, at: r.number(1)?, agent: r.text(2)?, kind: r.text(3)?, data: r.text(4)?, words: r.maybe(5)? })
    };
    let events = t.rows(&sql, values![id], part)?;
    let states = t.rows("SELECT key, data FROM state WHERE session = $1", values![id], |r| Ok((r.text(0)?, r.text(1)?)))?;
    Ok(Some(Whole { session, events, states: states.into_iter().collect() }))
}

impl Store {
    pub fn whole(&self, id: &str) -> io::Result<Whole> {
        self.db().look(|t| read(t, id)).map_err(failed)?.ok_or_else(|| super::missing(id))
    }

    /// New events get higher numbers than this from now on. Those of another store keep theirs when they are taken in, since
    /// saved searches name them, and say by that whose words they gave.
    pub fn leave_room(&self, highest: i64) -> io::Result<()> {
        let sql = "SELECT setval(pg_get_serial_sequence('events', 'id'),
                   GREATEST($1, nextval(pg_get_serial_sequence('events', 'id'))))";
        // SQLite always goes on after the highest.
        let leave = |t: &mut Step| if t.is_postgres() { t.row(sql, values![highest], |_| Ok(())).map(drop) } else { Ok(()) };
        self.db().work(leave).map_err(failed)
    }

    /// Saves a session that another store had, once: not if it is here already, nor if it was deleted here since. It is compared
    /// with what arrived, and then all of it is here, or nothing. If it can't be saved because of what is in it, the kind of the
    /// error is [`io::ErrorKind::InvalidData`].
    pub fn take_in(&self, whole: &Whole) -> io::Result<()> {
        let whole = whole.clone().plain();
        let (s, ms) = (&whole.session, super::millis);
        let add = |t: &mut Step| {
            // Two programs can take over the same, or different ones with the same numbers.
            t.alone("take in")?;
            let mark = format!("taken in {}", s.id);
            if t.row("SELECT 1 FROM state WHERE session = '' AND key = $1", values![&mark], |_| Ok(()))?.is_some() {
                return Ok(());
            }
            set(t, "", &mark, "true")?;
            if t.row("SELECT 1 FROM sessions WHERE id = $1", values![&s.id], |_| Ok(()))?.is_some() {
                return Ok(());
            }
            let sql = format!("INSERT INTO sessions({COLUMNS}) VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)");
            let (parent, agent, name, first) = (s.parent.as_deref(), s.agent.as_deref(), s.name.as_deref(), s.first.as_deref());
            let (created, updated, messages) = (ms(s.created), ms(s.updated), s.messages as i64);
            t.run(&sql, values![&s.id, parent, agent, &s.project, name, created, updated, s.archived, messages, first])?;
            let (from, to) = (whole.events.first().map_or(0, |e| e.id), whole.events.last().map_or(0, |e| e.id));
            let ids = t.rows("SELECT id FROM events WHERE id BETWEEN $1 AND $2", values![from, to], |r| r.number(0))?;
            if whole.events.iter().any(|e| ids.contains(&e.id)) {
                return Err(Wrong::Damaged(format!("The numbers of the session {} belong to newer ones here.", s.id)));
            }
            for e in &whole.events {
                let sql = "INSERT INTO events(id, session, agent, at, kind, data) VALUES($1, $2, $3, $4, $5, $6)";
                t.run(sql, values![e.id, &s.id, &e.agent, e.at, &e.kind, &e.data])?;
                if let Some(words) = &e.words {
                    t.index(&s.id, e.id, words)?;
                }
            }
            for (key, data) in &whole.states {
                set(t, &s.id, key, data)?;
            }
            match read(t, &s.id)? {
                Some(there) if there == whole => Ok(()),
                _ => Err(Wrong::Damaged(format!("The session {} did not arrive as it was.", s.id))),
            }
        };
        self.db().work(add).map_err(failed)
    }

    /// What is kept for all sessions, by its key and then by name.
    pub fn kept_for_all(&self) -> io::Result<BTreeMap<String, BTreeMap<String, String>>> {
        let all = self.db().look(|t| t.rows("SELECT key, data FROM state WHERE session = ''", &[], |r| Ok((r.text(0)?, r.text(1)?))));
        Ok(all.map_err(failed)?.into_iter().filter_map(|(k, t)| Some((k, serde_json::from_str(&t).ok()?))).collect())
    }

    /// Adds to what is kept for all sessions. What is there under the same name is newer, and stays.
    pub fn keep_for_all(&self, key: &str, older: BTreeMap<String, String>) -> io::Result<()> {
        let add = |t: &mut Step| {
            t.alone("kept for all sessions")?;
            let mut all = older.clone();
            all.extend(kept(t, key)?);
            set(t, "", key, &json(&all))
        };
        self.db().work(add).map_err(failed)
    }
}
