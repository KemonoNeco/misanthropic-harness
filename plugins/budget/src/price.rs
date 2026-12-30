//! Amounts of money, and what tokens cost.

use misan_harness::model::Usage;
use serde::{Deserialize, Serialize};
use std::fmt;

/// An amount in US dollars. It is counted in millionths of a millionth, so that the price of a single token is exact.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Money(u64);

impl Money {
    pub const fn micros(millionths: u64) -> Money {
        Money(millionths.saturating_mul(1_000_000))
    }
    pub const fn cents(cents: u64) -> Money {
        Money::micros(cents.saturating_mul(10_000))
    }
    pub const fn dollars(dollars: u64) -> Money {
        Money::cents(dollars.saturating_mul(100))
    }
    pub fn is_zero(self) -> bool {
        self.0 == 0
    }
    pub(crate) fn plus(self, other: Money) -> Money {
        Money(self.0.saturating_add(other.0))
    }
    pub(crate) fn minus(self, other: Money) -> Money {
        Money(self.0.saturating_sub(other.0))
    }
    /// Whether this is at least so many hundredths of the other.
    pub(crate) fn reaches(self, percent: u64, of: Money) -> bool {
        u128::from(self.0) * 100 >= u128::from(of.0) * u128::from(percent)
    }
}

impl std::iter::Sum for Money {
    fn sum<I: Iterator<Item = Money>>(all: I) -> Money {
        all.fold(Money::default(), Money::plus)
    }
}

/// In cents, rounded up, so that it never looks like less.
impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let cents = self.0.div_ceil(Money::cents(1).0);
        write!(f, "${}.{:02}", cents / 100, cents % 100)
    }
}

/// What a million tokens cost, in millionths of a dollar: $3 is 3,000,000. So this is also what one token costs, in the unit
/// of [`Money`].
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    /// For tokens that did not come from a cache. If the service charges more for writing to its cache and the connection
    /// makes use of that, take that higher price, since a reply does not tell such tokens apart.
    pub input: u64,
    /// For tokens from the cache.
    pub cached: u64,
    pub output: u64,
}

impl Price {
    /// Reads it as the user writes it, in dollars for a million tokens: `0.28,0.42` for input and output, or `0.28,0.03,0.42` with those from the
    /// cache between them. Rounded up, so that nothing costs more than it was thought to.
    pub fn dollars(text: &str) -> Result<Price, String> {
        let bad = || format!("{text:?} is no price. Say what a million tokens cost in dollars, such as 0.28,0.03,0.42 for input, from the cache, and output.");
        let all: Vec<f64> = text.split(',').map(|t| t.trim().trim_start_matches('$').parse()).collect::<Result<_, _>>().map_err(|_| bad())?;
        if all.iter().any(|d| !(0.0..10_000.0).contains(d)) {
            return Err(bad());
        }
        let one = |d: f64| (d * 1e6).ceil() as u64;
        match all[..] {
            [input, output] => Ok(Price { input: one(input), cached: one(input), output: one(output) }),
            [input, cached, output] => Ok(Price { input: one(input), cached: one(cached), output: one(output) }),
            _ => Err(bad()),
        }
    }

    /// What this costs. If it is not known how much came from the cache, none did, so that it never looks like less.
    pub fn of(&self, u: Usage) -> Money {
        let cached = u.cached.unwrap_or(0).min(u.input);
        let one = |tokens: u64, price: u64| Money(tokens.saturating_mul(price));
        one(u.input - cached, self.input).plus(one(cached, self.cached)).plus(one(u.output, self.output))
    }

    /// The most that a request with these tokens can cost.
    pub(crate) fn highest(&self, input: u64, output: u64) -> Money {
        let dearer = self.input.max(self.cached);
        Price { input: dearer, cached: dearer, output: self.output }.of(Usage { input, cached: None, output })
    }
}
