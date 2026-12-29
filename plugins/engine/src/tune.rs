//! Finds settings that make a server faster, by measuring old and new ones in turn. It only recommends: nothing here can
//! change what is set, and it knows nothing about any server.

use crate::plan::{Line, State, Tries, Try};
use crate::servers::{Aim, Options};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;

/// The least that a setting has to gain.
pub const GAIN: f64 = 0.03;
/// The most that it may lose on any other speed.
pub const LOSS: f64 = 0.02;
/// A setting that is so much slower in one round is not measured again.
const CLEARLY_SLOWER: f64 = 0.05;
/// The least that a recheck wants of the saved speed, and the most memory.
pub const KEEPS: f64 = 0.95;
pub const MEMORY: f64 = 1.05;
/// What is free on a computer changes by so much from one look to the next, so a smaller difference says nothing about a server.
/// For one that takes 5 GB or more, it is less than those 5%.
const UNSURE_MB: u64 = 256;
/// Between two looks at a busy computer, and how long it is waited for in one go.
const STEP: Duration = Duration::from_secs(10);
const MOST_WAIT: Duration = Duration::from_secs(10 * 60);
/// Free memory changes by so much while nothing happens.
const SLACK_MB: u64 = 512;

/// Speeds from one pass through the test requests. More is better in all.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Speeds {
    /// Tokens in a second.
    pub read: f64,
    pub write: f64,
    /// Rounds of an agent in an hour: a follow-up, an edit, a side task and what comes after it.
    pub turn: f64,
}

impl Speeds {
    pub fn of(&self, aim: Aim) -> f64 {
        match aim {
            Aim::Read => self.read,
            Aim::Write => self.write,
            Aim::Turn | Aim::Nothing => self.turn,
        }
    }

    fn sound(&self) -> bool {
        [self.read, self.write, self.turn].iter().all(|s| s.is_finite() && *s > 0.0)
    }
}

impl fmt::Display for Speeds {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "reads {:.1} tokens/s, writes {:.1} tokens/s, a round of an agent takes {:.1} s", self.read, self.write, 3600.0 / self.turn)
    }
}

/// What one start of the server gave.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Measured {
    pub samples: Vec<Speeds>,
    /// How much memory it took, on the cards and beside them. `None` if that could not be found out.
    pub memory_mb: Option<u64>,
    /// How many tokens a conversation can have with it. `None` if the server does not say.
    #[serde(default)]
    pub context: Option<u64>,
    /// How much of the conversation before came from the cache, from 0 to 1.
    pub cached: Option<f64>,
    /// The same after a side task.
    pub cached_after: Option<f64>,
}

/// The middle one, or what lies between the two in the middle.
pub fn median(all: impl IntoIterator<Item = f64>) -> f64 {
    let mut all: Vec<f64> = all.into_iter().collect();
    all.sort_by(f64::total_cmp);
    match all.len() {
        0 => f64::NAN,
        n if n % 2 == 1 => all[n / 2],
        n => (all[n / 2 - 1] + all[n / 2]) / 2.0,
    }
}

impl Measured {
    pub fn speeds(&self) -> Speeds {
        let of = |aim| median(self.samples.iter().map(|s| s.of(aim)));
        Speeds { read: of(Aim::Read), write: of(Aim::Write), turn: of(Aim::Turn) }
    }

    /// How far the samples lie from each other, as a part of their middle: the largest of the three speeds.
    pub fn noise(&self) -> f64 {
        [Aim::Read, Aim::Write, Aim::Turn].into_iter().map(|a| self.spread(a).0.sqrt()).fold(0.0, f64::max)
    }

    /// The variance of one speed, and how many samples it is worth.
    fn spread(&self, aim: Aim) -> (f64, f64) {
        let n = self.samples.len() as f64;
        if n < 2.0 {
            return (0.0, 0.0);
        }
        let mean = self.samples.iter().map(|s| s.of(aim)).sum::<f64>() / n;
        let sum: f64 = self.samples.iter().map(|s| (s.of(aim) / mean - 1.0).powi(2)).sum();
        (sum / (n - 1.0), n - 1.0)
    }
}

/// Why a start gave nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum Broke {
    NoMemory(String),
    /// Anything else that is wrong with these settings.
    Failed(String),
    TooLong,
    /// The user stopped it.
    Stopped,
}

/// What the computer looks like before a start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    /// What keeps it busy.
    pub busy: Option<String>,
    /// On the cards and beside them. `None` if it is not known.
    pub free_mb: Option<u64>,
    /// On the cards alone. `None` if it is not known or there are none.
    pub card_free_mb: Option<u64>,
}

/// The computer on which it is measured, or one that a test makes up.
pub trait Lab: Send {
    /// A clock that never goes back.
    fn now(&self) -> Duration;
    fn look(&mut self) -> BoxFuture<'_, Look>;
    /// Returns false if the user stopped it meanwhile.
    fn wait(&mut self, time: Duration) -> BoxFuture<'_, bool>;
    /// Starts the server with these settings, sends the test requests and ends it. Takes no longer than `most`.
    fn measure<'a>(&'a mut self, options: &'a Options, most: Duration) -> BoxFuture<'a, Result<Measured, Broke>>;
    /// Hears how it goes on.
    fn tell(&mut self, _: &str) {}
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Effort {
    pub limit: Duration,
    rounds: usize,
    wins: usize,
}

impl Effort {
    pub const QUICK: Effort = Effort { limit: Duration::from_secs(20 * 60), rounds: 2, wins: 2 };
    pub const THOROUGH: Effort = Effort { limit: Duration::from_secs(2 * 60 * 60), rounds: 5, wins: 4 };

    /// How many starts a comparison takes. Between two rounds, the old settings are measured once for both.
    fn starts(&self) -> u32 {
        (self.rounds + self.rounds / 2 + 1) as u32
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// The recommended settings are faster.
    Faster,
    AlreadyFastest,
    TooBusy(String),
    Failed(String),
    Stopped,
}

/// How one comparison came out.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Compared {
    pub option: String,
    pub value: String,
    /// New by old in each round, for the speed that the setting is meant to raise.
    pub rounds: Vec<f64>,
    /// How much it had to gain.
    pub needed: f64,
    pub won: bool,
    pub why: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Report {
    pub outcome: Outcome,
    /// What to change, only if the outcome is `Faster`.
    pub changes: Options,
    /// How much faster an agent's round got with all of them, as 0.12 for 12%.
    pub gain: Option<f64>,
    pub compared: Vec<Compared>,
    /// What was not tried, with the reason.
    pub not_tried: Vec<String>,
    /// With the settings from the start, and with the recommended ones.
    pub before: Option<Measured>,
    pub after: Option<Measured>,
    /// Without the time it waited, which stands beside it.
    pub seconds: u64,
    pub waited: u64,
}

/// Why it ended early.
enum End {
    Outcome(Outcome),
    /// Only this setting can't be compared.
    Skip(String),
    /// It is not tried any further, but what won so far counts.
    Enough(String),
}

struct Tuning<'a> {
    lab: &'a mut dyn Lab,
    effort: Effort,
    started: Duration,
    waited: Duration,
    longest: Duration,
    /// How much a start needs, as far as that is known.
    need_mb: Option<u64>,
    /// What was free before the first start.
    had_mb: Option<u64>,
    /// All samples so far, to know the noise of this computer: sums of squares and what they are worth, for each speed.
    noise: [(f64, f64); 3],
    last_old: Option<Measured>,
}

const SPEEDS: [Aim; 3] = [Aim::Read, Aim::Write, Aim::Turn];

fn minutes(time: Duration) -> String {
    let seconds = time.as_secs();
    if seconds < 90 { format!("{seconds} seconds") } else { format!("{} minutes", (seconds + 30) / 60) }
}

impl Tuning<'_> {
    fn spent(&self) -> Duration {
        self.lab.now().saturating_sub(self.started).saturating_sub(self.waited)
    }

    fn left(&self) -> Duration {
        self.effort.limit.saturating_sub(self.spent())
    }

    /// Waits until nothing else works and there is enough memory. This time does not count.
    async fn quiet(&mut self) -> Result<(), End> {
        let began = self.lab.now();
        let result = self.quiet_now().await;
        self.waited += self.lab.now().saturating_sub(began);
        result
    }

    async fn quiet_now(&mut self) -> Result<(), End> {
        let until = self.lab.now() + MOST_WAIT;
        let mut told = false;
        loop {
            let look = self.lab.look().await;
            // It fit once with what was free then, so no more is needed than that.
            let need = match (self.need_mb, self.had_mb) {
                (Some(need), Some(had)) => Some(need.min(had.saturating_sub(SLACK_MB))),
                (need, had) => need.or(had.map(|h| h.saturating_sub(SLACK_MB))),
            };
            let short = match (need, look.free_mb) {
                (_, None) => return Err(End::Outcome(Outcome::Failed("How much memory is free could not be found out, so nothing was started.".into()))),
                (Some(need), Some(free)) if free < need => Some(format!("{need} MB of memory are needed and only {free} MB are free")),
                _ => None,
            };
            let Some(why) = look.busy.clone().or(short.clone()) else {
                self.had_mb = self.had_mb.or(look.free_mb);
                return Ok(());
            };
            if self.lab.now() >= until {
                return Err(match look.busy {
                    Some(why) => End::Outcome(Outcome::TooBusy(why)),
                    None => End::Skip(format!("{why}.")),
                });
            }
            if !std::mem::replace(&mut told, true) {
                self.lab.tell(&format!("Waiting: {why}."));
            }
            if !self.lab.wait(STEP).await {
                return Err(End::Outcome(Outcome::Stopped));
            }
        }
    }

    async fn measure(&mut self, options: &Options) -> Result<Measured, End> {
        self.quiet().await?;
        let (began, most) = (self.lab.now(), self.left());
        let measured = self.lab.measure(options, most).await;
        self.longest = self.longest.max(self.lab.now().saturating_sub(began));
        let m = match measured {
            Ok(m) => m,
            Err(Broke::NoMemory(why)) => return Err(End::Enough(format!("The server ran out of memory, so nothing more was tried. {why}"))),
            Err(Broke::Failed(why)) => return Err(End::Skip(why)),
            Err(Broke::TooLong) => return Err(End::Enough("There was no time left.".into())),
            Err(Broke::Stopped) => return Err(End::Outcome(Outcome::Stopped)),
        };
        if m.samples.is_empty() || !m.samples.iter().all(Speeds::sound) {
            return Err(End::Skip("The server did not say how fast it was.".into()));
        }
        for (aim, all) in SPEEDS.into_iter().zip(&mut self.noise) {
            let (variance, worth) = m.spread(aim);
            *all = (all.0 + variance * worth, all.1 + worth);
        }
        Ok(m)
    }

    fn noise(&self, aim: Aim) -> f64 {
        let (sum, worth) = self.noise[SPEEDS.iter().position(|a| *a == aim).unwrap_or(2)];
        if worth > 0.0 { (sum / worth).sqrt() } else { 0.0 }
    }

    /// Measures old and new settings in turn. The order changes from round to round, so that a computer that slowly gets faster
    /// or slower favours neither.
    ///
    /// `pairs` holds rounds that compared the same settings before. They count for what other speeds lose, which is a small
    /// difference that a few rounds can miss or make up. This adds its own to them.
    async fn compare(&mut self, old: &Options, new: &Options, try_: &Try, pairs: &mut Vec<(Speeds, Speeds)>) -> Result<(Compared, Measured), End> {
        let aim = try_.aim;
        let (mut olds, mut news): (Vec<Speeds>, Vec<Speeds>) = (vec![], vec![]);
        let mut last_new = None;
        let mut result = Compared { option: try_.option.clone(), value: try_.value.clone(), rounds: vec![], needed: GAIN, won: false, why: String::new() };
        for round in 0..self.effort.rounds {
            if round % 2 == 0 {
                if self.last_old.is_none() {
                    self.last_old = Some(self.measure(old).await?);
                }
                olds.push(self.last_old.as_ref().map(Measured::speeds).unwrap_or_default());
                let m = self.measure(new).await?;
                news.push(m.speeds());
                last_new = Some(m);
            } else {
                let m = self.measure(new).await?;
                news.push(m.speeds());
                last_new = Some(m);
                // It has to be known even if the next start fails.
                self.last_old = None;
                let m = self.measure(old).await?;
                olds.push(m.speeds());
                self.last_old = Some(m);
            }
            let room = |m: &Option<Measured>| m.as_ref().and_then(|m| m.context);
            if room(&self.last_old) != room(&last_new) {
                let shown = |n: Option<u64>| n.map_or("a number of tokens that is not known".into(), |n| format!("{n} tokens"));
                let (old, new) = (shown(room(&self.last_old)), shown(room(&last_new)));
                return Err(End::Skip(format!("A conversation can have {new} with it and {old} without, so the two can't be compared.")));
            }
            let (o, n) = (olds[olds.len() - 1], news[news.len() - 1]);
            pairs.push((o, n));
            result.rounds.push(n.of(aim) / o.of(aim));
            let lost = result.rounds.iter().filter(|r| **r <= 1.0).count();
            if result.rounds[round] < 1.0 - CLEARLY_SLOWER || lost > self.effort.rounds - self.effort.wins {
                break;
            }
        }
        // The old settings did not change, so what they gained or lost is the computer's.
        let drift = match (olds.first(), olds.last()) {
            (Some(a), Some(b)) => (b.of(aim) / a.of(aim) - 1.0).abs(),
            _ => 0.0,
        };
        result.needed = GAIN.max(2.0 * self.noise(aim)).max(2.0 * drift);
        let gain = median(result.rounds.iter().copied()) - 1.0;
        let wins = result.rounds.iter().filter(|r| **r > 1.0).count();
        let loss = SPEEDS.into_iter().filter(|a| *a != aim).map(|a| median(pairs.iter().map(|(o, n)| n.of(a) / o.of(a))) - 1.0).fold(0.0, f64::min);
        let percent = |x: f64| format!("{:.1}%", x * 100.0);
        result.why = if result.rounds.len() < self.effort.rounds || wins < self.effort.wins {
            format!("It was not faster in enough rounds ({wins} of {}).", self.effort.rounds)
        } else if gain < result.needed {
            format!("It gained {}, but {} are needed on this computer to be sure.", percent(gain), percent(result.needed))
        } else if loss < -LOSS {
            format!("It gained {}, but another speed lost {}.", percent(gain), percent(-loss))
        } else {
            result.won = true;
            format!("It gained {} in {wins} of {} rounds.", percent(gain), self.effort.rounds)
        };
        Ok((result, last_new.unwrap_or_default()))
    }
}

/// Looks for faster settings than `now`. `need_mb` is how much memory a start needs, if it can be worked out.
pub async fn tune(lab: &mut dyn Lab, effort: Effort, now: &Options, tries: &Tries, need_mb: Option<u64>) -> Report {
    let not = |l: &Line| format!("{}{}: {}", l.option, l.value.as_ref().filter(|_| l.state != State::Chosen).map(|v| format!(" {v}")).unwrap_or_default(), l.why);
    let mut report = Report {
        outcome: Outcome::AlreadyFastest,
        changes: Options::new(),
        gain: None,
        compared: vec![],
        not_tried: tries.not.iter().map(not).collect(),
        before: None,
        after: None,
        seconds: 0,
        waited: 0,
    };
    let started = lab.now();
    let mut t = Tuning {
        lab,
        effort,
        started,
        waited: Duration::ZERO,
        longest: Duration::ZERO,
        need_mb,
        had_mb: None,
        noise: Default::default(),
        last_old: None,
    };
    let outcome = search(&mut t, now, tries, &mut report).await;
    report.seconds = t.spent().as_secs();
    report.waited = t.waited.as_secs();
    if outcome != Outcome::Faster {
        report.changes.clear();
        report.gain = None;
        report.after = None;
    }
    report.outcome = outcome;
    report
}

async fn search(t: &mut Tuning<'_>, start: &Options, tries: &Tries, report: &mut Report) -> Outcome {
    if tries.all.is_empty() {
        return Outcome::Failed("There is nothing to try.".into());
    }
    t.lab.tell("Measuring your settings.");
    let first = match t.measure(start).await {
        Ok(m) => m,
        Err(End::Outcome(o)) => return o,
        Err(End::Skip(why) | End::Enough(why)) => return Outcome::Failed(format!("Your settings could not be measured: {why}")),
    };
    report.before = Some(first.clone());
    t.last_old = Some(first);
    let (mut best, mut changed) = (start.clone(), Options::new());
    // The one setting that won, with its rounds, as long as there is only one.
    let mut only: Option<(Aim, Vec<(Speeds, Speeds)>)> = None;
    for (i, try_) in tries.all.iter().enumerate() {
        let name = crate::plan::shown(&try_.option, &try_.value);
        // A start more or less can take a little longer than all before it.
        let needed = (t.longest + t.longest / 4) * (2 * t.effort.starts());
        if t.left() < needed {
            let rest = tries.all[i..].iter().map(|r| format!("{}: There was no time left for it.", crate::plan::shown(&r.option, &r.value)));
            report.not_tried.extend(rest);
            break;
        }
        t.lab.tell(&format!("Trying {name} ({} of {}).", i + 1, tries.all.len()));
        let mut new = best.clone();
        new.insert(try_.option.clone(), try_.value.clone());
        let mut pairs = vec![];
        match t.compare(&best, &new, try_, &mut pairs).await {
            Ok((compared, measured)) => {
                t.lab.tell(&compared.why);
                if compared.won {
                    best = new;
                    changed.insert(try_.option.clone(), try_.value.clone());
                    t.last_old = Some(measured);
                    // A second value of the same setting was compared with the first, not with yours.
                    only = only.is_none().then_some((try_.aim, pairs)).filter(|_| changed.len() == 1);
                }
                report.compared.push(compared);
            }
            Err(End::Outcome(o)) => return o,
            Err(End::Skip(why)) => {
                t.lab.tell(&why);
                report.not_tried.push(format!("{name}: {why}"));
            }
            Err(End::Enough(why)) => {
                t.lab.tell(&why);
                report.not_tried.push(format!("{name}: {why}"));
                report.not_tried.extend(tries.all[i + 1..].iter().map(|r| format!("{}: The search had ended.", crate::plan::shown(&r.option, &r.value))));
                break;
            }
        }
    }
    if changed.is_empty() {
        return if report.compared.is_empty() { Outcome::Failed("No setting could be compared.".into()) } else { Outcome::AlreadyFastest };
    }
    // All together once more against the settings from the start. Gains don't always add up, and one of many can win by luck.
    t.lab.tell("Checking what won against your settings once more.");
    t.last_old = None;
    let (aim, mut pairs) = only.unwrap_or((Aim::Turn, vec![]));
    let all = Try { option: "all changes together".into(), value: String::new(), aim, with: Options::new() };
    match t.compare(start, &best, &all, &mut pairs).await {
        Ok((compared, after)) => {
            let before = t.last_old.clone().unwrap_or_default();
            t.lab.tell(&compared.why);
            let won = compared.won;
            report.compared.push(compared);
            if !won {
                return Outcome::AlreadyFastest;
            }
            report.gain = Some(after.speeds().turn / before.speeds().turn - 1.0);
            report.changes = changed;
            report.before = Some(before);
            report.after = Some(after);
            Outcome::Faster
        }
        Err(End::Outcome(o)) => o,
        Err(End::Skip(why) | End::Enough(why)) => Outcome::Failed(format!("What won could not be checked once more: {why}")),
    }
}

/// What a recheck says about settings that were measured before.
#[derive(Clone, Debug, PartialEq)]
pub enum Recheck {
    Keep,
    /// A new tune is worth it. It is not started.
    TuneAgain(String),
    TooBusy(String),
    Failed(String),
    Stopped,
}

/// Measures the settings again, and compares that with what was saved. Asks twice before it says that something got worse, since
/// one slow start proves nothing.
pub async fn recheck(lab: &mut dyn Lab, options: &Options, saved: &Measured, need_mb: Option<u64>) -> (Recheck, Option<Measured>) {
    let started = lab.now();
    let mut t = Tuning {
        lab,
        effort: Effort::QUICK,
        started,
        waited: Duration::ZERO,
        longest: Duration::ZERO,
        need_mb,
        had_mb: None,
        noise: Default::default(),
        last_old: None,
    };
    let mut last = None;
    let mut verdict = Recheck::Keep;
    for _ in 0..2 {
        let m = match t.measure(options).await {
            Ok(m) => m,
            Err(End::Outcome(Outcome::Stopped)) => return (Recheck::Stopped, last),
            Err(End::Outcome(Outcome::TooBusy(why))) => return (Recheck::TooBusy(why), last),
            Err(End::Outcome(Outcome::Failed(why))) => return (Recheck::Failed(why), last),
            Err(End::Outcome(_)) => return (Recheck::Failed("It ended for no known reason.".into()), last),
            Err(End::Skip(why) | End::Enough(why)) => return (Recheck::TuneAgain(format!("The settings could not be measured any more: {why}")), last),
        };
        let worse = worse(saved, &m);
        last = Some(m);
        match worse {
            None => return (Recheck::Keep, last),
            Some(why) => verdict = Recheck::TuneAgain(why),
        }
    }
    (verdict, last)
}

fn worse(saved: &Measured, now: &Measured) -> Option<String> {
    let (a, b) = (saved.speeds(), now.speeds());
    let names = [(Aim::Read, "reads"), (Aim::Write, "writes"), (Aim::Turn, "does a round of an agent")];
    let slower = names.into_iter().find(|(aim, _)| b.of(*aim) < KEEPS * a.of(*aim));
    if let Some((aim, name)) = slower {
        return Some(format!("The model {name} at {:.0}% of the saved speed.", 100.0 * b.of(aim) / a.of(aim)));
    }
    let (a, b) = (saved.memory_mb?, now.memory_mb?);
    (b as f64 > MEMORY * a as f64 && b > a + UNSURE_MB).then(|| format!("The server takes {b} MB of memory and took {a} MB."))
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for c in &self.compared {
            writeln!(f, "{}: {}", crate::plan::shown(&c.option, &c.value), c.why)?;
        }
        for n in &self.not_tried {
            writeln!(f, "Not tried: {n}")?;
        }
        writeln!(f, "It took {} and waited {}.", minutes(Duration::from_secs(self.seconds)), minutes(Duration::from_secs(self.waited)))?;
        match &self.outcome {
            Outcome::Faster => {
                let all: Vec<_> = self.changes.iter().map(|(n, v)| crate::plan::shown(n, v)).collect();
                if let (Some(a), Some(b)) = (&self.before, &self.after) {
                    writeln!(f, "Before: {}", a.speeds())?;
                    writeln!(f, "After:  {}", b.speeds())?;
                }
                write!(f, "Faster: {}", all.join(", "))
            }
            Outcome::AlreadyFastest => write!(f, "Already the fastest: nothing that was tried is faster than your settings."),
            Outcome::TooBusy(why) => write!(f, "The computer was too busy to measure: {why}."),
            Outcome::Failed(why) => write!(f, "Failed: {why}"),
            Outcome::Stopped => write!(f, "Stopped. Nothing was changed."),
        }
    }
}
