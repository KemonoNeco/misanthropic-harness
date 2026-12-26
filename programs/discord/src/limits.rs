//! How much those who are not the owner can use the bot, since each message costs the owner something.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub struct Limits {
    /// Messages of one person in an hour, and of all together in a day.
    per_hour: usize,
    per_day: usize,
    people: HashMap<u64, Person>,
    all: VecDeque<Instant>,
}

#[derive(Default)]
struct Person {
    times: VecDeque<Instant>,
    /// They were told that they have to wait. Once is enough, or the bot could be made to flood the channel.
    told: bool,
}

#[derive(Debug, PartialEq)]
pub enum May {
    Yes,
    /// With what to tell them, if they were not told yet.
    No(Option<&'static str>),
}

fn forget(times: &mut VecDeque<Instant>, now: Instant, after: Duration) {
    while times.front().is_some_and(|t| now.saturating_duration_since(*t) >= after) {
        times.pop_front();
    }
}

impl Limits {
    pub fn new(per_hour: usize, per_day: usize) -> Limits {
        Limits { per_hour, per_day, people: HashMap::new(), all: VecDeque::new() }
    }

    /// Counts a message if there is room for it.
    pub fn take(&mut self, who: u64, now: Instant) -> May {
        forget(&mut self.all, now, DAY);
        self.people.retain(|_, p| {
            forget(&mut p.times, now, HOUR);
            !p.times.is_empty() || p.told
        });
        let full = self.all.len() >= self.per_day;
        let person = self.people.entry(who).or_default();
        if full || person.times.len() >= self.per_hour {
            let why = if full { "I have reached my limit for today. Try again tomorrow." } else { "You have reached your limit for this hour. Try again later." };
            return May::No((!std::mem::replace(&mut person.told, true)).then_some(why));
        }
        person.told = false;
        person.times.push_back(now);
        self.all.push_back(now);
        May::Yes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_person_has_a_limit_and_is_told_once() {
        let (mut l, now) = (Limits::new(2, 100), Instant::now());
        assert_eq!((l.take(1, now), l.take(1, now)), (May::Yes, May::Yes));
        assert!(matches!(l.take(1, now), May::No(Some(_))));
        assert_eq!(l.take(1, now), May::No(None));
        assert_eq!(l.take(2, now), May::Yes);
        assert_eq!(l.take(1, now + HOUR), May::Yes);
    }

    #[test]
    fn all_together_have_one_too() {
        let (mut l, now) = (Limits::new(10, 2), Instant::now());
        assert_eq!((l.take(1, now), l.take(2, now)), (May::Yes, May::Yes));
        assert!(matches!(l.take(3, now + HOUR), May::No(Some(_))));
        assert_eq!(l.take(3, now + DAY), May::Yes);
    }
}
