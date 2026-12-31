//! The PostgreSQL database of a store, as its statements see it.

use super::words::{self, Term};
use misan_database::{Database, Work};

pub(crate) struct Db(pub Database);

#[derive(Debug)]
pub(crate) enum Wrong {
    /// The session was deleted.
    Gone,
    Damaged(String),
    Database(misan_database::Error),
}

impl std::fmt::Display for Wrong {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Wrong::Gone => f.write_str("The session is no longer in the store."),
            Wrong::Damaged(why) => f.write_str(why),
            Wrong::Database(e) => e.fmt(f),
        }
    }
}

impl Wrong {
    /// Whether it is about what was to be saved, so that all else still can be: not a full disk, for example.
    pub fn is_of_data(&self) -> bool {
        match self {
            Wrong::Damaged(_) => true,
            // At the end stands the code: bad data, against a rule of the table, or too much of something.
            Wrong::Database(misan_database::Error::Refused(why)) => {
                let code = why.rsplit_once('(').map_or("", |(_, code)| code);
                ["22", "23", "54"].iter().any(|c| code.starts_with(c)) && code.len() == 6
            }
            _ => false,
        }
    }
}

impl From<misan_database::Error> for Wrong {
    fn from(e: misan_database::Error) -> Self {
        Wrong::Database(e)
    }
}

/// A value for `$1` and so on.
#[derive(Clone, Copy)]
pub(crate) enum Value<'a> {
    Text(&'a str),
    Maybe(Option<&'a str>),
    Number(i64),
    MaybeNumber(Option<i64>),
    Flag(bool),
    /// For `= ANY($1)`.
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

impl From<Option<i64>> for Value<'_> {
    fn from(v: Option<i64>) -> Self {
        Value::MaybeNumber(v)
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

/// PostgreSQL has no place for the character 0 in a text.
fn whole(t: &str) -> String {
    t.replace('\0', "\u{fffd}")
}

fn bound(v: &Value) -> Box<dyn misan_database::ToSql + Sync> {
    match *v {
        Value::Text(t) => Box::new(whole(t)),
        Value::Maybe(t) => Box::new(t.map(whole)),
        Value::Number(n) => Box::new(n),
        Value::MaybeNumber(n) => Box::new(n),
        Value::Flag(b) => Box::new(b),
        Value::All(all) => Box::new(all.to_vec()),
    }
}

/// A line of what was asked for.
pub(crate) struct Row<'a>(&'a misan_database::Row);

macro_rules! column {
    ($name:ident, $type:ty) => {
        pub fn $name(&self, at: usize) -> Result<$type, Wrong> {
            self.0.try_get(at).map_err(|e| Wrong::Damaged(e.to_string()))
        }
    };
}

impl Row<'_> {
    column!(text, String);
    column!(maybe, Option<String>);
    column!(number, i64);
    column!(maybe_number, Option<i64>);
    column!(flag, bool);
}

/// One step: all of it is saved, or nothing.
pub(crate) struct Step<'a, 'w>(pub &'a mut Work<'w>);

impl Step<'_, '_> {
    /// Changes something, and says how many rows.
    pub fn run(&mut self, sql: &str, values: &[Value]) -> Result<u64, Wrong> {
        let values: Vec<_> = values.iter().map(bound).collect();
        Ok(self.0.run(sql, &values.iter().map(|v| &**v).collect::<Vec<_>>())?)
    }

    pub fn rows<T>(&mut self, sql: &str, values: &[Value], mut read: impl FnMut(&Row) -> Result<T, Wrong>) -> Result<Vec<T>, Wrong> {
        let values: Vec<_> = values.iter().map(bound).collect();
        let rows = self.0.rows(sql, &values.iter().map(|v| &**v).collect::<Vec<_>>())?;
        rows.iter().map(|r| read(&Row(r))).collect()
    }

    /// The first row, if there is one.
    pub fn row<T>(&mut self, sql: &str, values: &[Value], read: impl FnMut(&Row) -> Result<T, Wrong>) -> Result<Option<T>, Wrong> {
        self.rows(sql, values, read).map(|all| all.into_iter().next())
    }

    /// Lets nobody else do what has the same name until this step is done.
    pub fn alone(&mut self, name: &str) -> Result<(), Wrong> {
        let sql = "SELECT 1 FROM (SELECT pg_advisory_xact_lock(hashtextextended($1, 0))) l";
        self.rows(sql, values![name], |_| Ok(())).map(drop)
    }

    /// Lets the search find an event by these words.
    pub fn index(&mut self, session: &str, event: i64, text: &str) -> Result<(), Wrong> {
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

    /// The places of these words, the best first. `which` limits them to some events `e` in sessions `s`, with its values from
    /// `$4` on. Each comes with the columns `of` it, then the text around the words, then the whole text.
    pub fn find<T>(
        &mut self, terms: &[Term], every: bool, (of, which): (&str, &str), values: &[Value], (most, around): (usize, usize),
        mut read: impl FnMut(&Row, String, String) -> Result<T, Wrong>,
    ) -> Result<Vec<T>, Wrong> {
        let columns = of.split(',').count();
        let w = &mut *self.0;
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
        let values: Vec<_> = values.iter().map(bound).collect();
        let mut all: Vec<&(dyn misan_database::ToSql + Sync)> = vec![&queries, &weights, &most];
        all.extend(values.iter().map(|v| &**v));
        let rows = w.rows(&sql, &all)?;
        let one = |r: &misan_database::Row| {
            let r = Row(r);
            let whole = r.text(columns)?;
            read(&r, words::snippet(&whole, terms, around), whole)
        };
        rows.iter().map(one).collect()
    }
}

impl Db {
    /// Does this in one step. It can run twice if the line to the server breaks off, also after it was saved, so doing it twice must
    /// give the same as doing it once.
    pub fn work<T>(&self, mut work: impl FnMut(&mut Step) -> Result<T, Wrong>) -> Result<T, Wrong> {
        self.0.work(|w| work(&mut Step(w)))
    }

    /// Only reads.
    pub fn look<T>(&self, mut look: impl FnMut(&mut Step) -> Result<T, Wrong>) -> Result<T, Wrong> {
        self.0.look(|w| look(&mut Step(w)))
    }
}
