//! Sessions as they move from one store to another, with all that is saved of them.

use super::db::{values, Row, Step, Value, Wrong};
use super::{agent_name, failed, kept, session, set, Session, Store, COLUMNS};
use crate::history;
use crate::store::json;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::Path;

/// Under this name, the store keeps the [`Room`] of each old store.
const ROOMS: &str = "numbers of old stores";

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

/// Which numbers the events of an old store have here. Each old store counts from 1, so those of a second one have to move. It
/// also gives the numbers of deleted events again, and then what is new gets others here. So the last of these that has a number
/// counts. No two have the same numbers here.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Room(Vec<Moved>);

/// The old numbers after the first of these, up to the second, moved by the third.
type Moved = (i64, i64, i64);

impl Room {
    fn upto(&self) -> i64 {
        self.0.iter().map(|(_, upto, _)| *upto).max().unwrap_or(0)
    }

    /// The highest number that it takes up here.
    fn end(&self) -> i64 {
        self.0.iter().map(|(_, upto, by)| upto + by).max().unwrap_or(0)
    }

    /// The number that an event of the old store has here.
    pub fn new_number(&self, old: i64) -> i64 {
        self.0.iter().rev().find(|(after, upto, _)| *after < old && old <= *upto).map_or(old, |(.., by)| old + by)
    }

    fn old_number(&self, new: i64) -> i64 {
        self.0.iter().find(|(after, upto, by)| after + by < new && new <= upto + by).map_or(new, |(.., by)| new - by)
    }

    /// Whether any event of this session has another number here.
    pub fn moves(&self, whole: &Whole) -> bool {
        whole.events.iter().any(|e| self.new_number(e.id) != e.id)
    }
}

/// What came of taking over a session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arrived {
    New,
    /// It was taken over before, and nothing was saved in the old store since.
    Before,
    /// It went on in the old store since, and only there. The rest arrived now.
    Rest,
    /// It went on in the old store since, but it also changed here, is open, or was deleted. Nothing was changed.
    Apart,
}

/// What is kept of each session that was taken over, also once it is deleted.
#[derive(Default, Deserialize, Serialize)]
struct Mark {
    /// When it was last saved in the old store, in milliseconds.
    updated: i64,
    #[serde(default)]
    room: Room,
}

fn mark_key(id: &str) -> String {
    format!("taken in {id}")
}

/// Nothing if the session was never taken over.
fn mark(t: &mut Step, id: &str) -> Result<Option<Mark>, Wrong> {
    let text = t.row("SELECT data FROM state WHERE session = '' AND key = $1", values![&mark_key(id)], |r| r.text(0))?;
    Ok(text.map(|t| serde_json::from_str(&t).unwrap_or_default()))
}

/// Gives the numbers of the events of a session as its old store had them. What plugins noted beside the store names those, and
/// newer events have higher ones in any case.
pub(super) fn old_numbers(t: &mut Step, id: &str) -> Result<impl Fn(i64) -> i64, Wrong> {
    let room = mark(t, id)?.unwrap_or_default().room;
    Ok(move |new| room.old_number(new))
}

fn add_events(t: &mut Step, session: &str, events: &[Part]) -> Result<(), Wrong> {
    for e in events {
        let sql = "INSERT INTO events(id, session, agent, at, kind, data) VALUES($1, $2, $3, $4, $5, $6)";
        t.run(sql, values![e.id, session, &e.agent, e.at, &e.kind, &e.data])?;
        if let Some(words) = &e.words {
            t.index(session, e.id, words)?;
        }
    }
    Ok(())
}

impl Whole {
    /// With other numbers for its events, also in the results of searches, which name others by them.
    fn moved(mut self, to: &dyn Fn(i64) -> i64) -> Whole {
        for e in &mut self.events {
            e.id = to(e.id);
            // Most hold none, and those stay byte for byte as they are.
            let Some(mut v) = e.data.contains(history::HEAD).then(|| serde_json::from_str(&e.data).ok()).flatten() else { continue };
            if history::renumber(&mut v, to) {
                e.data = v.to_string();
            }
        }
        self
    }

    /// Whether it has all of these events, and which come after them.
    fn after(&self, first: &[Part]) -> Option<&[Part]> {
        let read = |e: &Part| serde_json::from_str::<serde_json::Value>(&e.data).ok();
        // With other numbers and back again, the text can be written in another way.
        let is_same = |a: &Part, b: &Part| Part { data: String::new(), ..a.clone() } == Part { data: String::new(), ..b.clone() }
            && (a.data == b.data || a.data.contains(history::HEAD) && read(a).is_some_and(|v| Some(v) == read(b)));
        let (same, rest) = self.events.split_at_checked(first.len())?;
        same.iter().zip(first).all(|(a, b)| is_same(a, b)).then_some(rest)
    }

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
    let sql = "SELECT e.id, e.at, e.agent, e.kind, e.data, w.text FROM events e
               LEFT JOIN words w ON w.event = e.id AND w.session = e.session AND w.part = 0 WHERE e.session = $1 ORDER BY e.id";
    let part = |r: &Row| {
        Ok(Part { id: r.number(0)?, at: r.number(1)?, agent: r.text(2)?, kind: r.text(3)?, data: r.text(4)?, words: r.maybe(5)? })
    };
    let events = t.rows(sql, values![id], part)?;
    let states = t.rows("SELECT key, data FROM state WHERE session = $1", values![id], |r| Ok((r.text(0)?, r.text(1)?)))?;
    Ok(Some(Whole { session, events, states: states.into_iter().collect() }))
}

impl Store {
    pub fn whole(&self, id: &str) -> io::Result<Whole> {
        self.db().look(|t| read(t, id)).map_err(failed)?.ok_or_else(|| super::missing(id))
    }

    /// Whether anyone began to take over an old store of this name ([`Store::room_for`]).
    pub fn has_room_for(&self, name: &str) -> io::Result<bool> {
        Ok(self.kept_for_all()?.get(ROOMS).is_some_and(|all| all.contains_key(name)))
    }

    /// Which numbers the events of the old store of this name get here, from the numbers that those of each session have there and the
    /// `highest`. It is noted, so that all of its sessions get theirs by the same rule, also if taking them over breaks off. If nobody
    /// else has numbers here yet, they stay as they are. New events get higher ones from now on.
    pub fn room_for(&self, name: &str, events: &BTreeMap<String, BTreeSet<i64>>, highest: i64) -> io::Result<Room> {
        let sessions: Vec<_> = events.keys().cloned().collect();
        let find = |t: &mut Step| {
            t.alone("take in")?;
            let mut all = kept(t, ROOMS)?;
            let rooms: BTreeMap<_, Room> = all.iter().filter_map(|(n, r)| Some((n.clone(), serde_json::from_str(r).ok()?))).collect();
            let mut room = rooms.get(name).cloned().unwrap_or_default();
            // Numbers that were given again since, or another file has this name now. All from the first on are of new events.
            let again = if room == Room::default() { None } else { given_again(t, events, &room)? };
            let after = again.map_or(room.upto(), |first| first - 1);
            if highest <= after {
                return Ok(room);
            }
            let sequence = "pg_get_serial_sequence('events', 'id')::regclass";
            // Nobody saves an event meanwhile, else it could get a number in the middle of these.
            t.run("LOCK TABLE ONLY events IN SHARE ROW EXCLUSIVE MODE", &[])?;
            let given = t.row(&format!("SELECT coalesce(pg_sequence_last_value({sequence}), 0)"), &[], |r| r.number(0))?;
            // Those that came with a number of their own.
            let sql = "SELECT coalesce(max(id), 0) FROM events WHERE id > $2 AND NOT (session = ANY($1))";
            let others = t.row(sql, &[Value::All(&sessions), after.into()], |r| r.number(0))?;
            let ends = rooms.values().map(Room::end).max();
            let used = [given, others, ends].into_iter().flatten().max().unwrap_or(0);
            room.0.push((after, highest, (used - after).max(0)));
            t.row(&format!("SELECT setval({sequence}, $1)"), values![room.end()], |_| Ok(()))?;
            all.insert(name.into(), json(&room));
            set(t, "", ROOMS, &json(&all))?;
            Ok(room)
        };
        self.db().work(find).map_err(failed)
    }

    /// Saves a session that another store had, once: not if it is here already, nor if it was deleted here since. It is compared
    /// with what arrived, and then all of it is here, or nothing. If it can't be saved because of what is in it, the kind of the
    /// error is [`io::ErrorKind::InvalidData`].
    pub fn take_in(&self, whole: &Whole) -> io::Result<()> {
        self.take_over(whole, &Room::default()).map(drop)
    }

    /// The same for a session as it is in an old store, whose events get their numbers in this room. If it went on there after it
    /// was taken over, the rest is taken over too, as long as nothing changed here.
    pub fn take_over(&self, whole: &Whole, room: &Room) -> io::Result<Arrived> {
        let whole = whole.clone().plain();
        let come = |t: &mut Step| {
            // Its long output lies in the same folder as the old file.
            let how = add(t, &whole, room)?;
            if how == Arrived::New { self.note_folder(t, &whole.session.id).map(|()| how) } else { Ok(how) }
        };
        let arrived = self.db().work(come).map_err(failed)?;
        if arrived != Arrived::Rest {
            return Ok(arrived);
        }
        let Ok(_alone) = self.lock(&whole.session.id) else { return Ok(Arrived::Apart) };
        self.db().work(|t| add_rest(t, &whole, room)).map_err(failed)
    }

    /// Takes over all sessions of another store under this name, once each. Those without a label get this one. The other store stays as it is,
    /// but the files that recorded a session are then deleted with it here.
    /// Gives their numbers here, and how many are new.
    pub fn take_all(&self, other: &Store, name: &str, label: &str) -> io::Result<(Room, usize)> {
        let list = |archived| other.list(&super::Which { archived, ..Default::default() });
        let all: Vec<_> = list(false)?.into_iter().chain(list(true)?).map(|s| s.id).collect();
        // One after the other, since all of them at once can be a lot.
        let numbers = all.iter().map(|id| Ok((id.clone(), other.whole(id)?.events.iter().map(|e| e.id).collect()))).collect::<io::Result<BTreeMap<String, BTreeSet<i64>>>>()?;
        let highest = numbers.values().filter_map(|n| n.last()).max().copied().unwrap_or(0);
        let room = self.room_for(name, &numbers, highest)?;
        let mut new = 0;
        for id in &all {
            // First, so that they go with it here, even if this breaks off now.
            for file in other.records(id)? {
                self.note_record(id, Path::new(&file))?;
            }
            let mut whole = other.whole(id)?;
            whole.session.place.get_or_insert_with(|| label.into());
            new += usize::from(self.take_over(&whole, &room)? == Arrived::New);
        }
        Ok((room, new))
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

/// The first number of the old store whose event has its place here taken by one of another session.
fn given_again(t: &mut Step, events: &BTreeMap<String, BTreeSet<i64>>, room: &Room) -> Result<Option<i64>, Wrong> {
    let here = t.rows("SELECT id, session FROM events WHERE id <= $1", values![room.end()], |r| Ok((r.number(0)?, r.text(1)?)))?;
    let here: HashMap<_, _> = here.into_iter().collect();
    let is_taken = |session: &String, n: i64| here.get(&room.new_number(n)).is_some_and(|by| by != session);
    Ok(events.iter().filter_map(|(session, all)| all.iter().copied().find(|n| is_taken(session, *n))).min())
}

/// Adds a session that is not here yet. Says [`Arrived::Rest`] if it is, and has gone on in the old store since.
fn add(t: &mut Step, whole: &Whole, room: &Room) -> Result<Arrived, Wrong> {
    let (s, ms) = (&whole.session, super::millis);
    // Two programs can take over the same.
    t.alone("take in")?;
    if let Some(m) = mark(t, &s.id)? {
        return Ok(if m.updated == 0 || m.updated == ms(s.updated) { Arrived::Before } else { Arrived::Rest });
    }
    set(t, "", &mark_key(&s.id), &json(&Mark { updated: ms(s.updated), room: room.clone() }))?;
    let whole = &whole.clone().moved(&|n| room.new_number(n));
    if t.row("SELECT 1 FROM sessions WHERE id = $1", values![&s.id], |_| Ok(()))?.is_some() {
        return Ok(Arrived::Before);
    }
    let sql = format!("INSERT INTO sessions({COLUMNS}) VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)");
    let (parent, agent, name, first) = (s.parent.as_deref(), s.agent.as_deref(), s.name.as_deref(), s.first.as_deref());
    let (created, updated, messages) = (ms(s.created), ms(s.updated), s.messages as i64);
    t.run(&sql, values![&s.id, parent, agent, &s.project, name, created, updated, s.archived, messages, first, s.place.as_deref()])?;
    are_free(t, &s.id, &whole.events)?;
    add_events(t, &s.id, &whole.events)?;
    for (key, data) in &whole.states {
        set(t, &s.id, key, data)?;
    }
    arrived(t, whole, Arrived::New)
}

/// Adds what a session that was taken over got in the old store since. Whoever calls this has it locked.
fn add_rest(t: &mut Step, whole: &Whole, room: &Room) -> Result<Arrived, Wrong> {
    t.alone("take in")?;
    let (Some(m), Some(is)) = (mark(t, &whole.session.id)?, read(t, &whole.session.id)?) else { return Ok(Arrived::Apart) };
    let (s, updated) = (&whole.session, super::millis(whole.session.updated));
    if m.updated == updated {
        return Ok(Arrived::Before);
    }
    // Text that was taken back, here or there, makes a difference too, and must not come back. The numbers that these events once got
    // can since have been given again there, so they are compared by those of the old store.
    let known = is.clone().moved(&|n| m.room.old_number(n)).events;
    let Some(new) = whole.after(&known).filter(|_| super::millis(is.session.updated) == m.updated) else { return Ok(Arrived::Apart) };
    let new = Whole { events: new.to_vec(), ..whole.clone() }.moved(&|n| room.new_number(n)).events;
    are_free(t, &s.id, &new)?;
    add_events(t, &s.id, &new)?;
    for (key, data) in &whole.states {
        set(t, &s.id, key, data)?;
    }
    // Its name and its place in the list are as the user wants them here.
    let sql = "UPDATE sessions SET updated = $2, messages = $3, first = $4 WHERE id = $1";
    t.run(sql, values![&s.id, updated, s.messages as i64, s.first.as_deref()])?;
    set(t, "", &mark_key(&s.id), &json(&Mark { updated, room: room.clone() }))?;
    let session = Session { name: is.session.name, archived: is.session.archived, ..s.clone() };
    let states = is.states.into_iter().chain(whole.states.clone()).collect();
    let events = is.events.into_iter().chain(new).collect();
    arrived(t, &Whole { session, events, states }, Arrived::Rest)
}

fn are_free(t: &mut Step, session: &str, events: &[Part]) -> Result<(), Wrong> {
    let (from, to) = (events.first().map_or(0, |e| e.id), events.last().map_or(0, |e| e.id));
    let ids = t.rows("SELECT id FROM events WHERE id BETWEEN $1 AND $2", values![from, to], |r| r.number(0))?;
    if events.iter().any(|e| ids.contains(&e.id)) {
        return Err(Wrong::Damaged(format!("The numbers of the session {session} belong to others here.")));
    }
    Ok(())
}

fn arrived(t: &mut Step, whole: &Whole, how: Arrived) -> Result<Arrived, Wrong> {
    match read(t, &whole.session.id)? {
        Some(there) if there == *whole => Ok(how),
        _ => Err(Wrong::Damaged(format!("The session {} did not arrive as it was.", whole.session.id))),
    }
}
