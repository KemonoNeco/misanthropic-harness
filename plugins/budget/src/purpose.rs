//! What was spent for one purpose, such as a goal, inside the limit of the month. Each purpose has a text of its own in the database, so
//! an earlier version, which knows nothing of purposes, can't lose it, and one that is damaged only stops its own purpose.

use crate::count::{keep, json, Open, Used};
use crate::price::Money;
use misan_database::Error;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The longest name, in bytes. PostgreSQL has no room for much longer ones.
const LONGEST: usize = 500;
/// What stands in `told` for the limit of the purpose itself, beside the names of months.
const ITS_OWN: &str = "its own";

/// What was spent for a purpose so far, in all months.
#[derive(Clone, Debug, PartialEq)]
pub struct Purpose {
    pub name: String,
    pub limit: Money,
    pub models: BTreeMap<String, Used>,
    /// The last request that was asked for didn't go out, since too little is left here or for the month, and no request that is still
    /// under way can change that. Another limit takes this back.
    pub ran_out: bool,
}

impl Purpose {
    /// What counts against the limit, with the highest price of requests that are under way.
    pub fn spent(&self) -> Money {
        spent(&self.models)
    }

    /// What is left here. For the month it can be less.
    pub fn left(&self) -> Money {
        self.limit.minus(self.spent())
    }
}

impl fmt::Display for Purpose {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}: {} of {}", self.name, self.spent(), self.limit)?;
        crate::count::list(&self.models, f)
    }
}

pub(crate) fn spent(models: &BTreeMap<String, Used>) -> Money {
    models.values().map(|u| u.cost.plus(u.at_most)).sum()
}

/// As it is in the database. No field may be missing, since a sum that got lost would give the whole limit once more.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Purse {
    pub limit: Money,
    pub models: BTreeMap<String, Used>,
    /// With the numbers that they have in the count of the month.
    pub open: BTreeMap<u64, Open>,
    /// The highest number so far.
    pub last: u64,
    /// Of which limits the user heard that too little is left.
    told: BTreeSet<String>,
    pub ran_out: bool,
}

impl Purse {
    pub fn new(limit: Money) -> Purse {
        Purse { limit, models: BTreeMap::new(), open: BTreeMap::new(), last: 0, told: BTreeSet::new(), ran_out: false }
    }

    pub fn read(text: &str) -> Result<Purse, Error> {
        serde_json::from_str(text).map_err(|e| Error::Other(format!("What the database has as the count for this purpose can't be read: {e}.")))
    }

    pub fn text(&self) -> Result<String, Error> {
        json(self)
    }

    pub fn set(&mut self, limit: Money) {
        if self.limit != limit {
            self.limit = limit;
            self.told.remove(ITS_OWN);
            self.ran_out = false;
        }
    }

    pub fn used(&mut self, o: &Open) -> &mut Used {
        crate::count::used(&mut self.models, &o.model, &o.at)
    }

    /// Those that are open since before this count at their highest price for good.
    pub fn close_old(&mut self, before: u64) {
        let old: Vec<_> = self.open.iter().filter(|(_, o)| o.since < before).map(|(id, _)| *id).collect();
        for o in old.iter().filter_map(|id| self.open.remove(id)).collect::<Vec<_>>() {
            keep(self.used(&o), o.price);
        }
    }

    pub fn is_out(&mut self, month: Option<&str>, hears: bool) -> bool {
        self.ran_out = true;
        // It counts as told only if somebody hears it.
        hears && self.told.insert(month.unwrap_or(ITS_OWN).into())
    }

    pub fn show(self, name: &str) -> Purpose {
        let mut models = self.models;
        self.open.values().for_each(|o| keep(crate::count::used(&mut models, &o.model, &o.at), o.price));
        Purpose { name: name.into(), limit: self.limit, models, ran_out: self.ran_out }
    }
}

/// The name of its text in the database.
pub(crate) fn text_name(purpose: &str) -> Result<String, String> {
    if purpose.trim().is_empty() || purpose.len() > LONGEST || purpose.contains('\0') {
        return Err(format!("A purpose needs a name of at most {LONGEST} bytes."));
    }
    Ok(format!("budget for {purpose}"))
}
