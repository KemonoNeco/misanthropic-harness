//! The database of a store. So far it is SQLite, in a file, or PostgreSQL. Each statement is written once, for both, apart
//! from the search. Once every program uses PostgreSQL, SQLite goes and most of this with it.

use super::words::{self, Term};
use misan_database::{Database, Work};
use rusqlite::types::{Assign, Null};
use rusqlite::{Connection, ToSql, Transaction, TransactionBehavior};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

pub(crate) enum Db {
    Lite(Mutex<Connection>),
    Postgres(Database),
}

#[derive(Debug)]
pub(crate) enum Wrong {
    /// The session was deleted.
    Gone,
    Damaged(String),
    Lite(rusqlite::Error),
    Postgres(misan_database::Error),
}

impl std::fmt::Display for Wrong {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Wrong::Gone => f.write_str("The session is no longer in the store."),
            Wrong::Damaged(why) => f.write_str(why),
            Wrong::Lite(e) => e.fmt(f),
            Wrong::Postgres(e) => e.fmt(f),
        }
    }
}

impl Wrong {
    /// Whether it is about what was to be saved, so that all else still can be: not a full disk, for example.
    pub fn is_of_data(&self) -> bool {
        match self {
            Wrong::Damaged(_) => true,
            // At the end stands the code: bad data, against a rule of the table, or too much of something.
            Wrong::Postgres(misan_database::Error::Refused(why)) => {
                let code = why.rsplit_once('(').map_or("", |(_, code)| code);
                ["22", "23", "54"].iter().any(|c| code.starts_with(c)) && code.len() == 6
            }
            _ => false,
        }
    }
}

impl From<rusqlite::Error> for Wrong {
    fn from(e: rusqlite::Error) -> Self {
        Wrong::Lite(e)
    }
}

impl From<misan_database::Error> for Wrong {
    fn from(e: misan_database::Error) -> Self {
        Wrong::Postgres(e)
    }
}

/// A value for `$1` and so on.
#[derive(Clone, Copy)]
pub(crate) enum Value<'a> {
    Text(&'a str),
    Maybe(Option<&'a str>),
    Number(i64),
    Flag(bool),
    /// For [`Step::one_of`].
    All(&'a [String]),
}

impl<'a> From<&'a str> for Value<'a> {
    fn from(v: &'a str) -> Self {
        Value::Text(v)
    }
}

impl<'a> From<&'a String> for Value<'a> {
    fn from(v: &'a String) -> Self {
        Value::Text(v)
    }
}

impl<'a> From<Option<&'a str>> for Value<'a> {
    fn from(v: Option<&'a str>) -> Self {
        Value::Maybe(v)
    }
}

impl From<i64> for Value<'_> {
    fn from(v: i64) -> Self {
        Value::Number(v)
    }
}

impl From<bool> for Value<'_> {
    fn from(v: bool) -> Self {
        Value::Flag(v)
    }
}

/// The values for a statement, in the order of their numbers.
macro_rules! values {
    ($($v:expr),* $(,)?) => { &[$($crate::store::db::Value::from($v)),*][..] };
}
pub(crate) use values;

impl ToSql for Value<'_> {
    fn to_sql(&self, a: Assign) -> rusqlite::Result<()> {
        match *self {
            Value::Text(t) | Value::Maybe(Some(t)) => t.to_sql(a),
            Value::Maybe(None) => Null.to_sql(a),
            Value::Number(n) => n.to_sql(a),
            Value::Flag(b) => b.to_sql(a),
            Value::All(all) => super::json(&all).to_sql(a),
        }
    }
}

/// PostgreSQL has no place for the character 0 in a text.
fn whole(t: &str) -> String {
    t.replace('\0', "\u{fffd}")
}

fn for_postgres(v: &Value) -> Box<dyn misan_database::ToSql + Sync> {
    match *v {
        Value::Text(t) => Box::new(whole(t)),
        Value::Maybe(t) => Box::new(t.map(whole)),
        Value::Number(n) => Box::new(n),
        Value::Flag(b) => Box::new(b),
        Value::All(all) => Box::new(all.to_vec()),
    }
}

/// A line of what was asked for.
pub(crate) enum Row<'a> {
    Lite(&'a rusqlite::Row<'a>),
    Postgres(&'a misan_database::Row),
}

macro_rules! column {
    ($name:ident, $type:ty) => {
        pub fn $name(&self, at: usize) -> Result<$type, Wrong> {
            match self {
                Row::Lite(r) => Ok(r.get(at)?),
                Row::Postgres(r) => r.try_get(at).map_err(|e| Wrong::Damaged(e.to_string())),
            }
        }
    };
}

impl Row<'_> {
    column!(text, String);
    column!(maybe, Option<String>);
    column!(number, i64);
    column!(flag, bool);
}

/// One step: all of it is saved, or nothing.
pub(crate) enum Step<'a, 'w> {
    Lite(&'a Connection),
    Postgres(&'a mut Work<'w>),
}

/// SQLite writes `$1` as `?1`.
fn for_lite(sql: &str) -> String {
    sql.replace('$', "?")
}

impl Step<'_, '_> {
    /// Changes something, and says how many rows.
    pub fn run(&mut self, sql: &str, values: &[Value]) -> Result<u64, Wrong> {
        match self {
            Step::Lite(db) => Ok(db.prepare_cached(&for_lite(sql))?.execute(rusqlite::params_from_iter(values))? as u64),
            Step::Postgres(w) => {
                let values: Vec<_> = values.iter().map(for_postgres).collect();
                Ok(w.run(sql, &values.iter().map(|v| &**v).collect::<Vec<_>>())?)
            }
        }
    }

    pub fn rows<T>(&mut self, sql: &str, values: &[Value], mut read: impl FnMut(&Row) -> Result<T, Wrong>) -> Result<Vec<T>, Wrong> {
        match self {
            Step::Lite(db) => {
                let mut q = db.prepare_cached(&for_lite(sql))?;
                let mut rows = q.query(rusqlite::params_from_iter(values))?;
                let mut all = vec![];
                while let Some(r) = rows.next()? {
                    all.push(read(&Row::Lite(r))?);
                }
                Ok(all)
            }
            Step::Postgres(w) => {
                let values: Vec<_> = values.iter().map(for_postgres).collect();
                let rows = w.rows(sql, &values.iter().map(|v| &**v).collect::<Vec<_>>())?;
                rows.iter().map(|r| read(&Row::Postgres(r))).collect()
            }
        }
    }

    /// The first row, if there is one.
    pub fn row<T>(&mut self, sql: &str, values: &[Value], read: impl FnMut(&Row) -> Result<T, Wrong>) -> Result<Option<T>, Wrong> {
        self.rows(sql, values, read).map(|all| all.into_iter().next())
    }

    pub fn is_postgres(&self) -> bool {
        matches!(self, Step::Postgres(_))
    }

    /// How to ask whether a column is one of [`Value::All`].
    pub fn one_of(&self, value: &str) -> String {
        if self.is_postgres() { format!("= ANY({value})") } else { format!("IN (SELECT value FROM json_each({value}))") }
    }

    /// Lets nobody else do what has the same name until this step is done. In SQLite, nobody writes meanwhile anyway.
    pub fn alone(&mut self, name: &str) -> Result<(), Wrong> {
        if self.is_postgres() {
            self.rows("SELECT 1 FROM (SELECT pg_advisory_xact_lock(hashtextextended($1, 0))) l", values![name], |_| Ok(()))?;
        }
        Ok(())
    }

    /// Lets the search find an event by these words.
    pub fn index(&mut self, session: &str, event: i64, text: &str) -> Result<(), Wrong> {
        if !self.is_postgres() {
            return self.run("INSERT INTO words(rowid, text) VALUES($1, $2)", values![event, text]).map(|_| ());
        }
        let parts = words::vectors(text);
        for (n, found) in parts.iter().enumerate() {
            // The whole text only once.
            let text = (n == 0).then_some(text);
            let sql = "INSERT INTO words(session, event, part, text, found) VALUES($1, $2, $3, $4, $5::text::tsvector)";
            self.run(sql, values![session, event, n as i64, text, found])?;
        }
        if parts.is_empty() {
            self.run("INSERT INTO words(session, event, part, text, found) VALUES($1, $2, 0, $3, '')", values![session, event, text])?;
        }
        Ok(())
    }

    /// How to ask whether a line of `words` belongs to the event `e`. With its session, only one part of the table is looked at.
    pub fn of_event(&self, words: &str) -> String {
        if self.is_postgres() {
            format!("{words}.event = e.id AND {words}.session = e.session")
        } else {
            format!("{words}.rowid = e.id")
        }
    }

    /// The places of these words, the best first. `which` limits them to some events `e` in sessions `s`, with its values from
    /// `$4` on. Each comes with the columns `of` it, then the text around the words, then the whole text.
    pub fn find<T>(
        &mut self, terms: &[Term], every: bool, (of, which): (&str, &str), values: &[Value], (most, around): (usize, usize),
        mut read: impl FnMut(&Row, String, String) -> Result<T, Wrong>,
    ) -> Result<Vec<T>, Wrong> {
        let columns = of.split(',').count();
        let Step::Postgres(w) = self else {
            let sql = format!(
                "SELECT {of}, snippet(words, 0, '', '', ' … ', $3), words.text
                 FROM words JOIN events e ON e.id = words.rowid JOIN sessions s ON s.id = e.session
                 WHERE words MATCH $1 AND {which} ORDER BY words.rank LIMIT $2"
            );
            let query = terms.iter().map(Term::quoted).collect::<Vec<_>>().join(if every { " " } else { " OR " });
            let all: Vec<_> = values![&query, most as i64, around as i64].iter().chain(values).copied().collect();
            return self.rows(&sql, &all, |r| read(r, r.text(columns)?, r.text(columns + 1)?));
        };
        let queries: Vec<String> = terms.iter().filter_map(Term::query).collect();
        if queries.is_empty() {
            return Ok(vec![]);
        }
        // PostgreSQL would read a part with few texts from start to end, since it doesn't count that the long ones lie elsewhere.
        w.batch("SET LOCAL enable_seqscan = off")?;
        // Rare words say more than common ones.
        let sql = "SELECT (SELECT count(*) FROM words WHERE found @@ q::tsquery)::float8,
                          (SELECT greatest(sum(greatest(reltuples, 0)), 1)::float8 FROM pg_class
                           WHERE oid IN (SELECT inhrelid FROM pg_inherits WHERE inhparent = 'words'::regclass))
                   FROM unnest($1::text[]) WITH ORDINALITY t(q, n) ORDER BY n";
        let counts = w.rows(sql, &[&queries])?.iter().map(|r| (r.get(0), r.get(1))).collect::<Vec<(f64, f64)>>();
        let weights: Vec<f64> = counts.iter().map(|(n, all)| (1.0 + (all.max(*n) - n + 0.5) / (n + 0.5)).ln()).collect();
        // The words may be in different parts of a long text.
        let one = |n: usize| format!("SELECT DISTINCT session, event FROM words WHERE found @@ ($1::text[])[{n}]::tsquery");
        let held = (1..=queries.len()).map(one).collect::<Vec<_>>().join(if every { " INTERSECT " } else { " UNION " });
        let sql = format!(
            "WITH f AS MATERIALIZED ({held})
             SELECT {of}, (SELECT text FROM words WHERE event = e.id AND session = e.session AND part = 0)
             FROM f JOIN events e ON e.id = f.event AND e.session = f.session JOIN sessions s ON s.id = e.session WHERE {which}
             ORDER BY (SELECT sum(best) FROM (SELECT weight * max(ts_rank(w.found, q::tsquery, 1)) AS best
                       FROM words w, unnest($1::text[], $2::float8[]) WITH ORDINALITY t(q, weight, n)
                       WHERE w.event = e.id AND w.session = e.session GROUP BY n, weight) r) DESC, e.id DESC LIMIT $3"
        );
        let most = most as i64;
        let values: Vec<_> = values.iter().map(for_postgres).collect();
        let mut all: Vec<&(dyn misan_database::ToSql + Sync)> = vec![&queries, &weights, &most];
        all.extend(values.iter().map(|v| &**v));
        let rows = w.rows(&sql, &all)?;
        let one = |r: &misan_database::Row| {
            let r = Row::Postgres(r);
            let whole = r.text(columns)?;
            read(&r, words::snippet(&whole, terms, around), whole)
        };
        rows.iter().map(one).collect()
    }
}

impl Db {
    pub fn lite(&self) -> Option<MutexGuard<'_, Connection>> {
        match self {
            Db::Lite(db) => Some(db.lock().unwrap_or_else(PoisonError::into_inner)),
            Db::Postgres(_) => None,
        }
    }

    /// Does this in one step. It can run twice if the line to PostgreSQL breaks off, also after it was saved, so doing it twice
    /// must give the same as doing it once.
    pub fn work<T>(&self, mut work: impl FnMut(&mut Step) -> Result<T, Wrong>) -> Result<T, Wrong> {
        match self {
            Db::Postgres(db) => db.work(|w| work(&mut Step::Postgres(w))),
            Db::Lite(db) => {
                let mut db = db.lock().unwrap_or_else(PoisonError::into_inner);
                let t: Transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let done = work(&mut Step::Lite(&t))?;
                t.commit()?;
                Ok(done)
            }
        }
    }

    /// The same for whoever can't wait: see [`Database::work_until`]. SQLite, which goes soon, has its own limit.
    pub fn work_until<T>(&self, until: Instant, mut work: impl FnMut(&mut Step) -> Result<T, Wrong>) -> Result<T, Wrong> {
        match self {
            Db::Postgres(db) => db.work_until(until, |w| work(&mut Step::Postgres(w))),
            Db::Lite(_) => self.work(work),
        }
    }

    /// Only reads.
    pub fn look<T>(&self, mut look: impl FnMut(&mut Step) -> Result<T, Wrong>) -> Result<T, Wrong> {
        match self {
            Db::Postgres(db) => db.look(|w| look(&mut Step::Postgres(w))),
            Db::Lite(db) => look(&mut Step::Lite(&db.lock().unwrap_or_else(PoisonError::into_inner))),
        }
    }
}
