//! Finds settings that make a server faster, by measuring old and new ones in turn. It only recommends: nothing here can
//! change what is set, and it knows nothing about any server.

use crate::bench::LONGEST;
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
/// A server that fits itself to a card leaves so much of it free.
const LEAVES_MB: u64 = 1_024;
/// What the end of a server and the looks at memory may take beside the measuring. A lab takes it off the time that a start has.
pub const ASIDE: Duration = Duration::from_secs(20);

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

/// How far these lie from each other, as a part of their middle. One alone says nothing about that.
pub(crate) fn spread(all: &[f64]) -> Option<f64> {
    let n = all.len() as f64;
    let mean = all.iter().sum::<f64>() / n;
    let sum: f64 = all.iter().map(|x| (x / mean - 1.0).powi(2)).sum();
    (all.len() > 1).then(|| (sum / (n - 1.0)).sqrt())
}

impl Measured {
    pub fn speeds(&self) -> Speeds {
        let of = |aim| median(self.samples.iter().map(|s| s.of(aim)));
        Speeds { read: of(Aim::Read), write: of(Aim::Write), turn: of(Aim::Turn) }
    }

    /// How much faster this is than `old`. The passes don't do the same work, so each is compared with the same one of the other.
    fn by(&self, old: &Measured, aim: Aim) -> f64 {
        median(self.passes_by(old, aim))
    }

    /// The same for each pass.
    pub(crate) fn passes_by(&self, old: &Measured, aim: Aim) -> Vec<f64> {
        self.samples.iter().zip(&old.samples).map(|(new, old)| new.of(aim) / old.of(aim)).collect()
    }

    /// How far the samples lie from each other, as a part of their middle: the largest of the three speeds. The passes don't do the
    /// same work, so a part of that is no noise of the computer.
    pub fn noise(&self) -> f64 {
        let of = |aim| spread(&self.samples.iter().map(|s| s.of(aim)).collect::<Vec<_>>());
        SPEEDS.into_iter().filter_map(of).fold(0.0, f64::max)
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
    /// On the cards alone. All that they have if the driver does not say it, and `None` if there are none or they are not known.
    pub card_free_mb: Option<u64>,
}

/// How much memory a start needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Need {
    /// On the cards and beside them. It is an estimate that is rather too low.
    pub mb: u64,
    /// How much of it can be on the cards, from 0 to 1. Settings can keep a part of the model off them.
    pub on_cards: f64,
}

impl Look {
    /// How much is free for a server that takes `mb`, if no more than this part of it can be on the cards.
    pub fn free_for(&self, mb: u64, on_cards: f64) -> Option<u64> {
        if on_cards >= 1.0 {
            return self.free_mb;
        }
        let useless = self.card_free_mb.unwrap_or(0).saturating_sub((mb as f64 * on_cards) as u64);
        self.free_mb.map(|free| free.saturating_sub(useless))
    }
}

/// The computer on which it is measured, or one that a test makes up.
pub trait Lab: Send {
    /// A clock that never goes back.
    fn now(&self) -> Duration;
    fn look(&mut self) -> BoxFuture<'_, Look>;
    /// Returns false if the user stopped it meanwhile.
    fn wait(&mut self, time: Duration) -> BoxFuture<'_, bool>;
    /// Starts the server with these settings, sends the test requests and ends it. Takes no longer than `most`, and can keep
    /// `ASIDE` of that for all but the measuring.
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

    /// What a comparison takes, if the old and the new settings need so long for a start. Between two rounds, the old ones are
    /// measured once for both. A start can take a little longer than those before it.
    fn takes(&self, old: Duration, new: Duration) -> Duration {
        (old * (self.rounds / 2 + 1) as u32 + new * self.rounds as u32) * 5 / 4 + ASIDE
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
    /// With the settings from the start, and with the recommended ones. After a gain, each sample is one round of the last check.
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
    /// Nor here, since memory was waited for in vain. That says nothing about the settings.
    NoRoom(String),
}

/// New by old for each speed, in the order of `SPEEDS` and for each round.
type Pairs = Vec<[f64; 3]>;

struct Tuning<'a> {
    lab: &'a mut dyn Lab,
    effort: Effort,
    started: Duration,
    waited: Duration,
    /// The longest start that gave a result, with the look before it.
    longest: Duration,
    /// Time that no start may use, since what won so far has to be checked once more.
    keep: Duration,
    need: Option<Need>,
    /// How much the first start took, on the cards and beside them.
    took_mb: Option<u64>,
    /// What was free before the first start.
    had: Option<Look>,
    /// The noise of this computer, from all comparisons so far: sums of squares and what they are worth, for each speed.
    noise: [(f64, f64); 3],
    last_old: Option<Measured>,
}

const SPEEDS: [Aim; 3] = [Aim::Read, Aim::Write, Aim::Turn];

fn minutes(time: Duration) -> String {
    let seconds = time.as_secs();
    if seconds < 90 { format!("{seconds} seconds") } else { format!("{} minutes", (seconds + 30) / 60) }
}

impl<'a> Tuning<'a> {
    fn new(lab: &'a mut dyn Lab, effort: Effort, need: Option<Need>) -> Tuning<'a> {
        let started = lab.now();
        Tuning {
            lab,
            effort,
            started,
            waited: Duration::ZERO,
            longest: Duration::ZERO,
            keep: Duration::ZERO,
            need,
            took_mb: None,
            had: None,
            noise: Default::default(),
            last_old: None,
        }
    }

    fn spent(&self) -> Duration {
        self.lab.now().saturating_sub(self.started).saturating_sub(self.waited)
    }

    fn left(&self) -> Duration {
        self.effort.limit.saturating_sub(self.spent())
    }

    /// What is missing of the memory that a start needs.
    fn short(&self, look: &Look) -> Option<String> {
        let lacks = |enough: Option<u64>, had: Option<u64>, free: Option<u64>, what: &str| {
            // It fit once with what was free then, so no more is needed than that.
            let need = enough.into_iter().chain(had.map(|h| h.saturating_sub(SLACK_MB))).min()?;
            free.filter(|free| *free < need).map(|free| format!("{need} MB of {what} are needed and only {free} MB are free"))
        };
        // What it took is known better than what it should need.
        let (need, on_cards) = (self.need.map(|n| n.mb), self.need.map_or(1.0, |n| n.on_cards));
        let enough = self.took_mb.map(|took| took.max(need.unwrap_or(0)) + SLACK_MB);
        // Other memory can't make up for a full card, since the server would only get slower. With less than it had, a server that
        // fits itself to the card also gets another context. How much of it goes on the cards is not known before the first start.
        let on_card = enough.map(|mb| (mb as f64 * on_cards) as u64 + LEAVES_MB);
        // Settings that keep all of it off the cards need nothing there.
        let had_card = self.had.as_ref().filter(|_| on_cards > 0.0).and_then(|had| had.card_free_mb);
        let card = had_card.and_then(|had| lacks(on_card, Some(had), look.card_free_mb, "memory on the graphics card"));
        let enough = enough.or(need);
        let free = |look: &Look| look.free_for(enough.unwrap_or(u64::MAX), on_cards);
        let what = if on_cards < 1.0 { "memory that these settings can use" } else { "memory" };
        card.or_else(|| lacks(enough, self.had.as_ref().and_then(free), free(look), what))
    }

    /// Waits until nothing else works and there is enough memory. The time does not count from the look on that found it busy.
    async fn quiet(&mut self) -> Result<(), End> {
        let mut since = None;
        let result = self.quiet_now(&mut since).await;
        self.waited += since.map_or(Duration::ZERO, |since| self.lab.now().saturating_sub(since));
        result
    }

    /// `since` is when it began to wait, if it has to.
    async fn quiet_now(&mut self, since: &mut Option<Duration>) -> Result<(), End> {
        loop {
            let look = self.lab.look().await;
            if look.free_mb.is_none() {
                return Err(End::Outcome(Outcome::Failed("How much memory is free could not be found out, so nothing was started.".into())));
            }
            let Some(why) = look.busy.clone().or_else(|| self.short(&look)) else {
                self.had.get_or_insert(look);
                return Ok(());
            };
            let now = self.lab.now();
            if since.is_none() {
                self.lab.tell(&format!("Waiting: {why}."));
            }
            if now >= *since.get_or_insert(now) + MOST_WAIT {
                return Err(match look.busy {
                    Some(why) => End::Outcome(Outcome::TooBusy(why)),
                    None => End::NoRoom(format!("It waited for memory in vain, since {why}.")),
                });
            }
            if !self.lab.wait(STEP).await {
                return Err(End::Outcome(Outcome::Stopped));
            }
        }
    }

    /// How long a start may take. With no more than `ASIDE`, nothing would be left to measure in.
    fn most(&self) -> Result<Duration, End> {
        let most = self.left().saturating_sub(self.keep);
        if most > ASIDE { Ok(most) } else { Err(End::Enough("There was no time left.".into())) }
    }

    async fn measure(&mut self, options: &Options) -> Result<Measured, End> {
        let began = self.spent();
        // Even the look could take longer than what is left. If it took the rest, nothing is started only to be ended at once.
        self.most()?;
        self.quiet().await?;
        let most = self.most()?;
        let m = match self.lab.measure(options, most).await {
            Ok(m) => m,
            Err(Broke::NoMemory(why)) => return Err(End::Enough(format!("The server ran out of memory, so nothing more was tried. {why}"))),
            Err(Broke::Failed(why)) => return Err(End::Skip(why)),
            Err(Broke::TooLong) => return Err(End::Enough("There was no time left.".into())),
            Err(Broke::Stopped) => return Err(End::Outcome(Outcome::Stopped)),
        };
        if m.samples.is_empty() || !m.samples.iter().all(Speeds::sound) {
            return Err(End::Skip("The server did not say how fast it was.".into()));
        }
        self.longest = self.longest.max(self.spent().saturating_sub(began));
        self.took_mb = self.took_mb.or(m.memory_mb);
        Ok(m)
    }

    /// Learns the noise of this computer from several starts with the same settings. The passes of a start don't do the same work,
    /// so each is compared with the same pass of the other starts. What makes one of them slower each time is no noise. Neither is
    /// what a setting does to some passes more than to others, which other settings would show.
    fn learn(&mut self, starts: &[Measured]) {
        // One start can stand for two rounds, but it is only worth one.
        let mut starts: Vec<&Measured> = starts.iter().collect();
        starts.dedup();
        let passes = starts.iter().map(|m| m.samples.len()).min().unwrap_or(0);
        if starts.len() < 2 || passes < 2 {
            return;
        }
        for (aim, all) in SPEEDS.into_iter().zip(&mut self.noise) {
            let mean = |all: &mut dyn Iterator<Item = f64>, n: usize| all.sum::<f64>() / n as f64;
            // Each start as parts of its own middle, since the computer can slowly get faster or slower.
            let starts: Vec<Vec<f64>> = starts.iter().map(|m| {
                let speeds: Vec<f64> = m.samples[..passes].iter().map(|s| s.of(aim)).collect();
                let middle = mean(&mut speeds.iter().copied(), passes);
                speeds.into_iter().map(|s| s / middle).collect()
            }).collect();
            for pass in 0..passes {
                let usual = mean(&mut starts.iter().map(|s| s[pass]), starts.len());
                all.0 += starts.iter().map(|s| (s[pass] - usual).powi(2)).sum::<f64>();
            }
            all.1 += ((starts.len() - 1) * (passes - 1)) as f64;
        }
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
    ///
    /// Also returns what the old and the new settings gave in each round.
    async fn compare(&mut self, old: &Options, new: &Options, try_: &Try, pairs: &mut Pairs) -> Result<(Compared, [Vec<Measured>; 2]), End> {
        let aim = try_.aim;
        let (mut olds, mut news): (Vec<Measured>, Vec<Measured>) = (vec![], vec![]);
        let mut result = Compared { option: try_.option.clone(), value: try_.value.clone(), rounds: vec![], needed: GAIN, won: false, why: String::new() };
        for round in 0..self.effort.rounds {
            if round % 2 == 0 {
                if self.last_old.is_none() {
                    self.last_old = Some(self.measure(old).await?);
                }
                olds.extend(self.last_old.clone());
                news.push(self.measure(new).await?);
            } else {
                news.push(self.measure(new).await?);
                // It has to be known even if the next start fails.
                self.last_old = None;
                self.last_old = Some(self.measure(old).await?);
                olds.extend(self.last_old.clone());
            }
            let (o, n) = (&olds[round], &news[round]);
            if !same_room(o.context, n.context) {
                let shown = |n: Option<u64>| n.map_or("a number of tokens that is not known".into(), |n| format!("{n} tokens"));
                let (old, new) = (shown(o.context), shown(n.context));
                return Err(End::Skip(format!("A conversation can have {new} with it and {old} without, so the two can't be compared.")));
            }
            pairs.push(SPEEDS.map(|a| n.by(o, a)));
            result.rounds.push(n.by(o, aim));
            let lost = result.rounds.iter().filter(|r| **r <= 1.0).count();
            if result.rounds[round] < 1.0 - CLEARLY_SLOWER || lost > self.effort.rounds - self.effort.wins {
                break;
            }
        }
        self.learn(&olds);
        self.learn(&news);
        // The old settings did not change, so what they gained or lost is the computer's.
        let drift = match (olds.first(), olds.last()) {
            (Some(a), Some(b)) => (b.by(a, aim) - 1.0).abs(),
            _ => 0.0,
        };
        result.needed = GAIN.max(2.0 * self.noise(aim)).max(2.0 * drift);
        let gain = median(result.rounds.iter().copied()) - 1.0;
        let wins = result.rounds.iter().filter(|r| **r > 1.0).count();
        let others = (0..SPEEDS.len()).filter(|i| SPEEDS[*i] != aim);
        let loss = others.map(|i| median(pairs.iter().map(|p| p[i])) - 1.0).fold(0.0, f64::min);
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
        Ok((result, [olds, news]))
    }
}

/// What the rounds of a comparison gave with the same settings, as one result. The last start alone could have been a slow one.
fn together(rounds: &[Measured]) -> Measured {
    let middle = |of: fn(&Measured) -> Option<f64>| Some(median(rounds.iter().filter_map(of))).filter(|m| !m.is_nan());
    Measured {
        samples: rounds.iter().map(Measured::speeds).collect(),
        memory_mb: middle(|m| m.memory_mb.map(|mb| mb as f64)).map(|mb| mb as u64),
        context: rounds.last().and_then(|m| m.context),
        cached: middle(|m| m.cached),
        cached_after: middle(|m| m.cached_after),
    }
}

/// Looks for faster settings than `now`. `need` is how much memory a start needs, if it can be worked out.
pub async fn tune(lab: &mut dyn Lab, effort: Effort, now: &Options, tries: &Tries, need: Option<Need>) -> Report {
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
    let mut t = Tuning::new(lab, effort, need);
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
        Err(End::Skip(why) | End::Enough(why) | End::NoRoom(why)) => return Outcome::Failed(format!("Your settings could not be measured: {why}")),
    };
    report.before = Some(first.clone());
    t.last_old = Some(first);
    let mut best = start.clone();
    // Of all that won, and the rounds of the first. They compared the same as the last check only if nothing else won.
    let (mut aims, mut rounds) = (vec![], Pairs::new());
    for (i, try_) in tries.all.iter().enumerate() {
        let name = crate::plan::shown(&try_.option, &try_.value);
        // The second half is for the last check.
        let (usual, needed) = (t.longest, t.effort.takes(t.longest, t.longest));
        if t.left() < 2 * needed {
            let rest = tries.all[i..].iter().map(|r| format!("{}: There was no time left for it.", crate::plan::shown(&r.option, &r.value)));
            report.not_tried.extend(rest);
            break;
        }
        t.keep = needed;
        t.lab.tell(&format!("Trying {name} ({} of {}).", i + 1, tries.all.len()));
        let mut new = best.clone();
        for (name, value) in &try_.with {
            new.entry(name.clone()).or_insert_with(|| value.clone());
        }
        new.insert(try_.option.clone(), try_.value.clone());
        let mut pairs = vec![];
        match t.compare(&best, &new, try_, &mut pairs).await {
            Ok((compared, [_, mut news])) => {
                t.lab.tell(&compared.why);
                // Its own starts can take longer than all before, for which time was kept. It must not cost what won before it.
                if compared.won && !aims.is_empty() && t.left() < t.effort.takes(usual, t.longest) {
                    let why = "It was faster, but it takes so long to start that no time was left to check it with what won before.";
                    t.lab.tell(why);
                    report.not_tried.push(format!("{name}: {why}"));
                } else if compared.won {
                    best = new;
                    t.last_old = news.pop();
                    // A second value of the same setting was compared with the first, not with yours.
                    rounds = if aims.is_empty() { pairs } else { vec![] };
                    aims.push(try_.aim);
                }
                report.compared.push(compared);
            }
            Err(End::Outcome(o)) => return o,
            Err(End::Skip(why)) => {
                t.lab.tell(&why);
                report.not_tried.push(format!("{name}: {why}"));
            }
            Err(End::Enough(why) | End::NoRoom(why)) => {
                t.lab.tell(&why);
                report.not_tried.push(format!("{name}: {why}"));
                report.not_tried.extend(tries.all[i + 1..].iter().map(|r| format!("{}: The search had ended.", crate::plan::shown(&r.option, &r.value))));
                break;
            }
        }
    }
    let Some(&first) = aims.first() else {
        return if report.compared.is_empty() { Outcome::Failed("No setting could be compared.".into()) } else { Outcome::AlreadyFastest };
    };
    // All together once more against the settings from the start. Gains don't always add up, and one of many can win by luck.
    t.lab.tell("Checking what won against your settings once more.");
    (t.last_old, t.keep) = (None, Duration::ZERO);
    // A round of an agent is mostly writing, so it shows little of what several settings gained in reading.
    let aim = if aims.iter().all(|a| *a == first) { first } else { Aim::Turn };
    let all = Try { option: "all changes together".into(), value: String::new(), aim, with: Options::new() };
    match t.compare(start, &best, &all, &mut rounds).await {
        Ok((compared, both)) => {
            t.lab.tell(&compared.why);
            let won = compared.won;
            report.compared.push(compared);
            if !won {
                return Outcome::AlreadyFastest;
            }
            let [before, after] = both.map(|rounds| together(&rounds));
            report.gain = Some(after.speeds().turn / before.speeds().turn - 1.0);
            report.changes = best.into_iter().filter(|(name, value)| start.get(name) != Some(value)).collect();
            report.before = Some(before);
            report.after = Some(after);
            Outcome::Faster
        }
        Err(End::Outcome(o)) => o,
        Err(End::Skip(why) | End::Enough(why) | End::NoRoom(why)) => Outcome::Failed(format!("What won could not be checked once more: {why}")),
    }
}

/// What a recheck says about settings that were measured before.
#[derive(Clone, Debug, PartialEq)]
pub enum Recheck {
    Keep,
    /// They got worse or don't work any more, so a new tune is worth it. It is not started.
    TuneAgain(String),
    TooBusy(String),
    /// They could not be measured, which says nothing about them.
    Failed(String),
    Stopped,
}

/// Measures the settings again, and compares that with what was saved. Asks twice before it says that something got worse, since
/// one slow start proves nothing.
pub async fn recheck(lab: &mut dyn Lab, options: &Options, saved: &Measured, need: Option<Need>) -> (Recheck, Option<Measured>) {
    let mut t = Tuning::new(lab, Effort { limit: 2 * LONGEST, ..Effort::QUICK }, need);
    let mut last = None;
    let mut verdict = Recheck::Keep;
    // What the first start has to leave for the second. Else a slow first one would be the only one.
    for keep in [LONGEST, Duration::ZERO] {
        t.keep = keep;
        let m = match t.measure(options).await {
            Ok(m) => m,
            Err(End::Outcome(Outcome::Stopped)) => return (Recheck::Stopped, last),
            Err(End::Outcome(Outcome::TooBusy(why))) => return (Recheck::TooBusy(why), last),
            Err(End::Outcome(Outcome::Failed(why))) => return (Recheck::Failed(why), last),
            Err(End::Outcome(_)) => return (Recheck::Failed("It ended for no known reason.".into()), last),
            // A tune would end in the same way.
            Err(End::Skip(why) | End::NoRoom(why)) => return (Recheck::Failed(format!("The settings could not be measured: {why}")), last),
            Err(End::Enough(why)) => return (Recheck::TuneAgain(format!("The settings could not be measured any more: {why}")), last),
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

/// Whether a conversation can have about as many tokens, so that speeds can be compared. Where nobody sets the number, a server makes as
/// much room as is free at the start, and that is never quite the same.
pub fn same_room(a: Option<u64>, b: Option<u64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.min(b) as f64 >= KEEPS * a.max(b) as f64,
        (a, b) => a == b,
    }
}

fn worse(saved: &Measured, now: &Measured) -> Option<String> {
    let (a, b) = (saved.speeds(), now.speeds());
    let names = [(Aim::Read, "reads"), (Aim::Write, "writes"), (Aim::Turn, "does a round of an agent")];
    let slower = names.into_iter().find(|(aim, _)| b.of(*aim) < KEEPS * a.of(*aim));
    if let Some((aim, name)) = slower {
        return Some(format!("The model {name} at {:.0}% of the saved speed.", 100.0 * b.of(aim) / a.of(aim)));
    }
    // It is as fast, but gives the agent less room. A little less comes from what else held memory at the start.
    if let Some((a, b)) = saved.context.zip(now.context).filter(|(a, b)| (*b as f64) < KEEPS * *a as f64) {
        return Some(format!("A conversation can only have {b} tokens, and could have {a}."));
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
