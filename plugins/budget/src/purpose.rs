//! What was spent for one purpose, such as a goal, inside the limit of the month. Each purpose has a text of its own in the database, so
//! an earlier version, which knows nothing of purposes, can't lose it, and one that is damaged only stops its own purpose.

use crate::count::{keep, json, Open, Used};
use crate::price::Money;
use misan_database::Error;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The longest name, in bytes. PostgreSQL has no room for much longer ones.
const LONGEST: usize = 500;
/// How the limit of the purpose itself is called, beside those of months.
const ITS_OWN: &str = "its own";
/// How long a request that is under way holds its room as one that may give some back. After that, whoever sent it is likely gone.
const HOUR: u64 = 60 * 60;

/// What was spent for a purpose so far, in all months.
#[derive(Clone, Debug, PartialEq)]
pub struct Purpose {
    pub name: String,
    /// Nothing if the user said that only the limit of the month holds.
    pub limit: Option<Money>,
    pub models: BTreeMap<String, Used>,
    /// The last request that was asked for didn't go out, since too little is left here or for the month, and no request that is still
    /// under way can change that. Another limit takes this back.
    pub ran_out: bool,
    /// The limit of the month, if that and not its own is the one that ran out, such as `2026-12 of $50.00`.
    pub by_month: Option<String>,
}

impl Purpose {
    /// What counts against the limit, with the highest price of requests that are under way.
    pub fn spent(&self) -> Money {
        spent(&self.models)
    }

    /// What is left here, if it has a limit of its own. For the month it can be less.
    pub fn left(&self) -> Option<Money> {
        self.limit.map(|l| l.minus(self.spent()))
    }
}

impl fmt::Display for Purpose {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.spent())?;
        match self.limit {
            Some(limit) => write!(f, " of {limit}")?,
            None => write!(f, ", with no limit but that of the month")?,
        }
        crate::count::list(&self.models, f)?;
        self.by_month.iter().try_for_each(|month| write!(f, "\nToo little is left of the limit of the month for its next request: {month}"))
    }
}

pub(crate) fn spent(models: &BTreeMap<String, Used>) -> Money {
    models.values().map(|u| u.cost.plus(u.at_most)).sum()
}

/// As it is in the database. No field may be missing, since a sum that got lost would give the whole limit once more.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Purse {
    /// Nothing is what the user has to say, so it counts only if it stands there.
    #[serde(deserialize_with = "is_there")]
    pub limit: Option<Money>,
    #[serde(deserialize_with = "with_costs")]
    pub models: BTreeMap<String, Used>,
    /// With the numbers that they have in the count of the month.
    pub open: BTreeMap<u64, Open>,
    /// The highest number so far.
    pub last: u64,
    /// What the user heard: for a limit that it is used up, and with [`TOO_LARGE`] that it is too small for some requests.
    told: BTreeSet<String>,
    /// The limit for which the last request had too little left.
    ran_out: Option<String>,
    /// The lowest price of a request that went out.
    least: Option<Money>,
}

const TOO_LARGE: &str = ", for a large request";

/// What the user has to hear of a request that didn't go out.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) enum News {
    Nothing,
    /// Others that cost less still go out.
    TooLarge,
    Gone,
}

/// What a month's limit is called. Another limit for the same month is another one.
pub(crate) fn of_month(month: &str, limit: Money) -> String {
    format!("{month} of {limit}")
}

/// Whether a request that began then holds its room for good. One from the future comes from a clock that is wrong.
pub(crate) fn is_stuck(since: u64, now: u64) -> bool {
    since.abs_diff(now) > HOUR
}

/// Elsewhere what is missing counts as nothing, and here that would give money once more.
fn with_costs<'de, D: Deserializer<'de>>(from: D) -> Result<BTreeMap<String, Used>, D::Error> {
    use serde::de::Error;
    let all = BTreeMap::<String, serde_json::Value>::deserialize(from)?;
    let one = |(name, used): (String, serde_json::Value)| {
        if let Some(missing) = ["cost", "at_most", "requests", "unknown"].iter().find(|f| used.get(**f).is_none()) {
            return Err(D::Error::custom(format!("{missing} of {name} is missing")));
        }
        Ok((name, serde_json::from_value(used).map_err(D::Error::custom)?))
    };
    all.into_iter().map(one).collect()
}

fn is_there<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Money>, D::Error> {
    Option::deserialize(from)
}

impl Purse {
    pub fn new(limit: Option<Money>) -> Purse {
        Purse { limit, models: BTreeMap::new(), open: BTreeMap::new(), last: 0, told: BTreeSet::new(), ran_out: None, least: None }
    }

    pub fn read(text: &str) -> Result<Purse, Error> {
        serde_json::from_str(text).map_err(|e| Error::Other(format!("What the database has as the count for this purpose can't be read: {e}.")))
    }

    pub fn text(&self) -> Result<String, Error> {
        json(self)
    }

    pub fn set(&mut self, limit: Option<Money>) {
        if self.limit != limit {
            self.limit = limit;
            self.told.retain(|t| !t.starts_with(ITS_OWN));
            self.ran_out = self.ran_out.take().filter(|r| r != ITS_OWN);
        }
    }

    pub fn used(&mut self, o: &Open) -> &mut Used {
        crate::count::used(&mut self.models, &o.model, &o.at)
    }

    /// All that another one has, which is closed by that.
    pub fn takes(&mut self, other: &mut Purse) {
        other.close_old(u64::MAX);
        for (model, more) in std::mem::take(&mut other.models) {
            crate::count::add_all(crate::count::used(&mut self.models, &model, &more.at), &more);
        }
        self.last = self.last.max(other.last);
        other.set(Some(Money::default()));
    }

    /// Those that are open since before this count at their highest price for good.
    pub fn close_old(&mut self, before: u64) {
        let old: Vec<_> = self.open.iter().filter(|(_, o)| o.since < before).map(|(id, _)| *id).collect();
        for o in old.iter().filter_map(|id| self.open.remove(id)).collect::<Vec<_>>() {
            keep(self.used(&o), o.price);
        }
    }

    /// A request with this price didn't go out, since too little is left of the month, or here. It counts as told only if somebody hears it.
    pub fn is_out(&mut self, price: Money, month: Option<String>, hears: bool) -> News {
        let limit = month.unwrap_or_else(|| ITS_OWN.into());
        self.ran_out = Some(limit.clone());
        if !hears || self.told.contains(&limit) {
            return News::Nothing;
        }
        // Not even as much is left as went out before for one of them.
        if self.least.is_some_and(|l| price <= l) {
            self.told.insert(limit);
            return News::Gone;
        }
        if self.told.insert(limit + TOO_LARGE) { News::TooLarge } else { News::Nothing }
    }

    pub fn goes_out(&mut self, price: Money) {
        self.ran_out = None;
        self.least = Some(self.least.map_or(price, |l| l.min(price)));
    }

    /// `month` is what the limit of this month is called.
    pub fn show(self, name: &str, month: &str) -> Purpose {
        let mut models = self.models;
        self.open.values().for_each(|o| keep(crate::count::used(&mut models, &o.model, &o.at), o.price));
        let out = self.ran_out.filter(|r| r == ITS_OWN || r == month);
        Purpose { name: name.into(), limit: self.limit, models, ran_out: out.is_some(), by_month: out.filter(|r| r != ITS_OWN) }
    }
}

/// The name of its text in the database.
pub(crate) fn text_name(purpose: &str) -> Result<String, String> {
    if purpose.trim().is_empty() || purpose.len() > LONGEST || purpose.contains('\0') {
        return Err(format!("A purpose needs a name of at most {LONGEST} bytes."));
    }
    Ok(format!("budget for {purpose}"))
}
