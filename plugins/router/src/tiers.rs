//! The models to choose from, where they are and what they cost.

use misan_harness::model::{Model, Usage};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;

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
    pub fn is_free(&self) -> bool {
        *self == Price::default()
    }

    pub fn of(&self, u: Usage) -> Money {
        let cached = u.cached.min(u.input);
        let one = |tokens: u64, price: u64| Money(tokens.saturating_mul(price));
        one(u.input - cached, self.input).plus(one(cached, self.cached)).plus(one(u.output, self.output))
    }

    /// The most that a request with these tokens can cost.
    pub(crate) fn highest(&self, input: u64, output: u64) -> Money {
        let dearer = self.input.max(self.cached);
        Price { input: dearer, cached: dearer, output: self.output }.of(Usage { input, cached: 0, output })
    }
}

/// Where a model runs, and so who gets what is sent to it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// On this computer.
    Here,
    /// At this service.
    Service(String),
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Place::Here => f.write_str("this computer"),
            Place::Service(name) => f.write_str(name),
        }
    }
}

/// How hard a task is.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Easy,
    Medium,
    Hard,
}

/// What is known about a model. Prices and limits change, so they come from the program.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct About {
    /// What rules and the user call it, such as `flagship`. No two have the same.
    pub name: String,
    pub place: Place,
    #[serde(default)]
    pub price: Price,
    /// How many tokens the service lets it hold, with its reply. No request is thought to cost more than that many, so don't give
    /// less than it takes. If long requests cost more, `price` has to be that higher one.
    pub window: u64,
    /// The most tokens for a reply, reasoning included. A request that names no limit or a higher one goes out with this one.
    pub max_output: u32,
    /// The hardest tasks that it is good enough for.
    pub up_to: Level,
    /// Whether it can see pictures.
    #[serde(default)]
    pub sees: bool,
    /// Whether it can call tools.
    #[serde(default = "yes")]
    pub tools: bool,
    /// The most tokens that one picture takes.
    #[serde(default = "picture")]
    pub picture_tokens: u64,
    /// Whether to count a request at its highest price even if the service turned it away, with an error about the account, its
    /// limits or the request itself. Most services charge nothing for these, but only the user can know that.
    #[serde(default = "yes")]
    pub charges_refused: bool,
}

fn yes() -> bool {
    true
}

fn picture() -> u64 {
    10_000
}

impl About {
    pub fn new(name: &str, place: Place, window: u64, max_output: u32, up_to: Level) -> About {
        let (price, picture_tokens) = (Price::default(), picture());
        let (sees, tools, charges_refused) = (false, true, true);
        About { name: name.into(), place, price, window, max_output, up_to, sees, tools, picture_tokens, charges_refused }
    }
    pub fn price(mut self, price: Price) -> About {
        self.price = price;
        self
    }
    pub fn sees(mut self) -> About {
        self.sees = true;
        self
    }
}

/// A model that tasks can go to.
#[derive(Clone)]
pub struct Tier {
    pub about: About,
    pub model: Arc<dyn Model>,
}

impl Tier {
    /// The connection must keep to the limit of a request for the length of the reply, or its price can't be known before.
    pub fn new(about: About, model: Arc<dyn Model>) -> Tier {
        Tier { about, model }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_price_is_exact_for_a_single_token() {
        let price = Price { input: 3_000_000, cached: 300_000, output: 15_000_000 };
        let of = |input, cached, output| price.of(Usage { input, cached, output });
        assert_eq!(of(1_000_000, 0, 0), Money::dollars(3));
        assert_eq!(of(1_000_000, 1_000_000, 1_000_000), Money::micros(15_300_000));
        assert_eq!((0..1_000_000).map(|_| of(1, 0, 0)).sum::<Money>(), Money::dollars(3));
        // A service that says more came from the cache than there was does not make it free.
        assert_eq!(of(10, 1_000_000, 0), Money::micros(3));
        assert_eq!(Money::micros(1).to_string(), "$0.01");
        assert_eq!(Money::dollars(50).to_string(), "$50.00");
        assert_eq!(of(u64::MAX, 0, u64::MAX), Money(u64::MAX));
    }
}
