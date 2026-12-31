//! What there was to see when somebody decided about a call: the text that a model would get which judges it ([`crate::review`]), with what the
//! user wrote, the calls before it and the files that it would use. The [history of decisions](crate::decisions) alone has only the call, and
//! what a script held at that moment can't be found out later.
//!
//! It is kept beside the decision, for these alone:
//! - **What the user decided themselves.** Whether a model had warned them is noted too, since that can sway an answer.
//! - **A sample by chance of what a model allowed.** Nobody else ever looks at those, so a mistake among them would never be found. The user can
//!   go through a few when they like, with `/decisions check`. Nothing waits for that.
//!
//! Later, a small model can learn from it which calls are dangerous. Like the history, it allows nothing, no agent has a tool for it, and it is
//! deleted with its session.

use crate::store::db::{values, Row, Step, Wrong};
use crate::store::{failed, millis, time, Store};
use serde::{Deserialize, Serialize};
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

/// Split by session as the decisions are, for the same reason.
pub(crate) const TABLE: &str = "
    CREATE TABLE seen(
        decision BIGINT NOT NULL, session TEXT NOT NULL, at BIGINT NOT NULL, text TEXT NOT NULL,
        -- How many of a million such calls are kept. Nothing for what the user decided, of which all are.
        chance BIGINT,
        warned TEXT, checked TEXT CHECK (checked IN ('right', 'wrong')), checked_at BIGINT, checked_why TEXT,
        PRIMARY KEY(decision, session)
    ) PARTITION BY HASH(session);
    DO $$ BEGIN
        FOR n IN 0..15 LOOP
            EXECUTE format('CREATE TABLE seen_%1$s PARTITION OF seen FOR VALUES WITH (MODULUS 16, REMAINDER %1$s)', n);
        END LOOP;
    END $$;
    ALTER TABLE seen ALTER text SET STATISTICS 0, ALTER warned SET STATISTICS 0, ALTER checked_why SET STATISTICS 0;
";

/// The share of what models allow that is kept, unless a program sets another one.
pub const SHARE: f64 = 0.02;
const MILLION: f64 = 1_000_000.0;

/// Whether this one is in a sample of this share.
pub fn chosen(share: f64) -> bool {
    static N: AtomicU64 = AtomicU64::new(0);
    let random = RandomState::new().hash_one(N.fetch_add(1, Ordering::Relaxed)) >> 11;
    (random as f64) / ((1u64 << 53) as f64) < share
}

/// The same as the guard notes it, on its way to the store.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Seen {
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chance: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    warned: Option<String>,
}

impl Seen {
    /// By the user, whom a model had `warned` with this.
    pub fn by_user(text: String, warned: Option<String>) -> Seen {
        Seen { text, chance: None, warned }
    }
    /// By a model, in a sample of this share.
    pub fn sampled(text: String, share: f64) -> Seen {
        Seen { text, chance: Some((share * MILLION).round() as i64), warned: None }
    }
    pub fn insert(&self, t: &mut Step, session: &str, decision: i64, at: i64) -> Result<(), Wrong> {
        let sql = "INSERT INTO seen(decision, session, at, text, chance, warned) VALUES($1, $2, $3, $4, $5, $6)";
        t.run(sql, values![decision, session, at, &self.text, self.chance, self.warned.as_deref()]).map(drop)
    }
}

/// What the user says of a decision afterwards.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Check {
    Right,
    Wrong,
}

impl Check {
    pub fn name(self) -> &'static str {
        match self {
            Check::Right => "right",
            Check::Wrong => "wrong",
        }
    }
}

/// What is kept beside a decision.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    /// The number of the [`crate::decisions::Decision`].
    pub decision: i64,
    pub text: String,
    /// The share of such calls that is kept, for one from the sample. Nothing for what the user decided.
    pub share: Option<f64>,
    /// What a model had said that left the call to the user.
    pub warned: Option<String>,
    /// What the user said of it later, when, and why if they told.
    pub checked: Option<(Check, SystemTime, Option<String>)>,
}

fn kept(r: &Row) -> Result<Kept, Wrong> {
    let checked = match r.maybe(4)?.as_deref() {
        None => None,
        Some(how) => {
            let how = [Check::Right, Check::Wrong].into_iter().find(|c| c.name() == how).ok_or_else(|| Wrong::Damaged(format!("{how} is no check")))?;
            Some((how, time(r.maybe_number(5)?.unwrap_or(0)), r.maybe(6)?))
        }
    };
    Ok(Kept { decision: r.number(0)?, text: r.text(1)?, share: r.maybe_number(2)?.map(|n| n as f64 / MILLION), warned: r.maybe(3)?, checked })
}

impl Store {
    /// What there was to see for this decision, if it was kept.
    pub fn seen(&self, decision: i64) -> io::Result<Option<Kept>> {
        let sql = "SELECT decision, text, chance, warned, checked, checked_at, checked_why FROM seen WHERE decision = $1";
        self.db().look(|t| t.row(sql, values![decision], kept)).map_err(failed)
    }

    /// One by chance of the sample that the user has not looked at, and how many there are.
    pub fn to_check(&self) -> io::Result<(Option<i64>, i64)> {
        let open = "FROM seen WHERE chance IS NOT NULL AND checked IS NULL";
        let all = self.db().look(|t| {
            let one = t.row(&format!("SELECT decision {open} ORDER BY random() LIMIT 1"), values![], |r| r.number(0))?;
            Ok((one, t.row(&format!("SELECT count(*) {open}"), values![], |r| r.number(0))?.unwrap_or(0)))
        });
        all.map_err(failed)
    }

    /// Notes what the user says of a decision. They can change their mind. False if nothing is kept for it. For the user alone: no tool of an
    /// agent may lead here.
    pub fn check(&self, decision: i64, how: Check, why: Option<&str>) -> io::Result<bool> {
        let sql = "UPDATE seen SET checked = $2, checked_at = $3, checked_why = $4 WHERE decision = $1";
        let done = self.db().work(|t| t.run(sql, values![decision, how.name(), millis(SystemTime::now()), why]));
        Ok(done.map_err(failed)? > 0)
    }
}
