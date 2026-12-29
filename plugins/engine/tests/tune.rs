//! Tuning on computers that are made up, so that it is known which settings are really faster.

use futures::future::BoxFuture;
use misan_plugin_engine::bench::LONGEST;
use misan_plugin_engine::plan::{Tries, Try};
use misan_plugin_engine::servers::{Aim, Options};
use misan_plugin_engine::tune::*;
use std::collections::BTreeMap;
use std::time::Duration;

/// Numbers that look random and are the same in every run.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }
    /// Around 0, two thirds of them within 1.
    fn bell(&mut self) -> f64 {
        (-2.0 * (1.0 - self.next()).ln()).sqrt() * (std::f64::consts::TAU * self.next()).cos()
    }
}

struct Pc {
    dice: Dice,
    now: Duration,
    /// How fast each setting makes reading and writing, as a factor.
    factors: BTreeMap<String, (f64, f64)>,
    /// How fast each setting makes writing in each of the passes, beside that.
    uneven: BTreeMap<String, [f64; 3]>,
    /// How much single passes and whole starts differ from each other.
    noise: f64,
    start_noise: f64,
    /// How fast it is in each pass of a start with any settings, since they don't do the same work.
    passes: [f64; 3],
    /// How much faster it gets in an hour.
    drift: f64,
    takes: Duration,
    /// How much longer each start takes than the one before, as a factor, and how long a start with some settings takes besides.
    slows: f64,
    longer: BTreeMap<String, Duration>,
    /// What a look costs, and the end of a server.
    look_takes: Duration,
    end_takes: Duration,
    /// Until when it is busy, and what is free.
    busy_until: Duration,
    free: u64,
    /// What is free from some time on, in all and on the cards.
    free_from: Vec<(Duration, u64, Option<u64>)>,
    /// Settings that end in this way. One that takes too long uses all the time that it gets.
    breaks: BTreeMap<String, Broke>,
    /// All that was started, and when.
    log: Vec<(Options, Duration)>,
    looked_free: bool,
    /// How many tokens it says a conversation can have.
    context: Option<u64>,
    stop_after: usize,
    /// How fast each start writes, over and over. Empty if the settings say it.
    script: Vec<f64>,
    /// How much memory each start takes, over and over. 0 if that is not known.
    takes_mb: Vec<u64>,
    /// For a server that fits itself to the card and leaves 1 GB of it free: what it takes at least and at most. With less than
    /// the least, a part of it is on the processor. How long a conversation can be depends on what it took.
    fits: Option<(u64, u64)>,
    /// How many tokens an agent's round reads and writes.
    round: (f64, f64),
    told: Vec<String>,
}

impl Pc {
    fn new(seed: u64) -> Pc {
        Pc {
            dice: Dice(seed),
            now: Duration::from_secs(1000),
            factors: BTreeMap::new(),
            uneven: BTreeMap::new(),
            noise: 0.0,
            start_noise: 0.0,
            passes: [1.0; 3],
            drift: 0.0,
            takes: Duration::from_secs(30),
            slows: 1.0,
            longer: BTreeMap::new(),
            look_takes: Duration::ZERO,
            end_takes: Duration::ZERO,
            busy_until: Duration::ZERO,
            free: 30_000,
            free_from: vec![],
            breaks: BTreeMap::new(),
            log: vec![],
            looked_free: false, context: None,
            stop_after: usize::MAX,
            script: vec![],
            takes_mb: vec![20_000],
            fits: None,
            round: (3000.0, 500.0),
            told: vec![],
        }
    }
    fn faster(mut self, setting: &str, read: f64, write: f64) -> Pc {
        self.factors.insert(setting.into(), (read, write));
        self
    }
    fn breaking(mut self, setting: &str, how: Broke) -> Pc {
        self.breaks.insert(setting.into(), how);
        self
    }
    /// In all and on the cards.
    fn free_now(&self) -> (u64, Option<u64>) {
        self.free_from.iter().rfind(|(from, ..)| *from <= self.now).map_or((self.free, None), |(_, all, card)| (*all, *card))
    }
}

fn names(o: &Options) -> Vec<String> {
    o.iter().map(|(n, v)| format!("{n}={v}")).collect()
}

impl Lab for Pc {
    fn now(&self) -> Duration {
        self.now
    }
    fn look(&mut self) -> BoxFuture<'_, Look> {
        self.now += self.look_takes;
        let busy = (self.now < self.busy_until).then(|| "a game runs".into());
        self.looked_free = busy.is_none();
        let (free, card_free_mb) = self.free_now();
        Box::pin(async move { Look { busy, free_mb: Some(free), card_free_mb } })
    }
    fn wait(&mut self, time: Duration) -> BoxFuture<'_, bool> {
        self.now += time;
        Box::pin(async { true })
    }
    fn measure<'a>(&'a mut self, options: &'a Options, most: Duration) -> BoxFuture<'a, Result<Measured, Broke>> {
        assert!(std::mem::take(&mut self.looked_free), "it started without a look whether the computer is free");
        assert!(most > ASIDE, "it started a server only to end it");
        // Whether it is too short for all of the server, and what that takes.
        let on_card = self.fits.zip(self.free_now().1).map(|((least, most), free)| (free < least + 1024, (free - 1024).clamp(least, most)));
        self.log.push((options.clone(), self.now));
        let result = (|| {
            if self.log.len() > self.stop_after {
                return Err(Broke::Stopped);
            }
            let breaks = names(options).iter().find_map(|n| self.breaks.get(n)).cloned();
            let longer: Duration = names(options).iter().filter_map(|n| self.longer.get(n)).sum();
            let takes = self.takes.mul_f64(self.slows.powi(self.log.len() as i32 - 1)) + longer;
            // The real lab keeps this for itself, too.
            if breaks == Some(Broke::TooLong) || takes > most.saturating_sub(ASIDE) {
                self.now += most;
                return Err(Broke::TooLong);
            }
            self.now += takes + self.end_takes;
            if let Some(b) = breaks {
                return Err(b);
            }
            let (mut read, mut write) = (1000.0, 50.0);
            for (r, w) in names(options).iter().filter_map(|n| self.factors.get(n)) {
                (read, write) = (read * r, write * w);
            }
            if !self.script.is_empty() {
                write = self.script[(self.log.len() - 1) % self.script.len()];
            }
            if on_card.is_some_and(|(short, _)| short) {
                (read, write) = (read / 2.0, write / 2.0);
            }
            let all = (1.0 + self.start_noise * self.dice.bell()) * (1.0 + self.drift * self.now.as_secs_f64() / 3600.0);
            let uneven = |pass: usize| names(options).iter().filter_map(|n| self.uneven.get(n)).map(|all| all[pass]).product::<f64>();
            let mut sample = |pass: usize| {
                let work = self.passes[pass];
                let write = write * uneven(pass);
                let mut one = |x: f64| x * work * all * (1.0 + self.noise * self.dice.bell());
                let (read, write) = (one(read), one(write));
                Speeds { read, write, turn: 3600.0 / (self.round.0 / read + self.round.1 / write) }
            };
            let samples = (0..3).map(&mut sample).collect();
            let took = on_card.map_or(self.takes_mb[(self.log.len() - 1) % self.takes_mb.len()], |(_, took)| took);
            Ok(Measured { samples, memory_mb: Some(took).filter(|mb| *mb > 0), context: self.context.or(on_card.map(|(_, took)| took)), ..Measured::default() })
        })();
        Box::pin(async move { result })
    }
    fn tell(&mut self, text: &str) {
        self.told.push(text.into());
    }
}

fn options(all: &[(&str, &str)]) -> Options {
    all.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
}

fn tries(all: &[(&str, &str, Aim)]) -> Tries {
    Tries { all: all.iter().map(|(o, v, aim)| Try { option: o.to_string(), value: v.to_string(), aim: *aim, with: Options::new() }).collect(), not: vec![] }
}

const FIVE: [(&str, &str, Aim); 5] =
    [("a", "1", Aim::Write), ("b", "1", Aim::Read), ("c", "1", Aim::Write), ("d", "1", Aim::Turn), ("e", "1", Aim::Read)];

/// So much memory, all of which can be on the cards.
fn need(mb: u64) -> Need {
    Need { mb, on_cards: 1.0 }
}

fn run(pc: &mut Pc, effort: Effort, now: &Options, t: &Tries) -> Report {
    futures::executor::block_on(tune(pc, effort, now, t, Some(need(20_000))))
}

/// Q6.
#[test]
fn it_starts_from_your_settings_changes_one_at_a_time_and_measures_old_and_new_in_turn() {
    let yours = options(&[("ctx-size", "32768")]);
    let mut pc = Pc::new(1).faster("a=1", 1.0, 1.2);
    let r = run(&mut pc, Effort::QUICK, &yours, &tries(&[("a", "1", Aim::Write), ("b", "1", Aim::Read)]));
    assert_eq!((r.outcome, r.changes), (Outcome::Faster, options(&[("a", "1")])));
    let log: Vec<_> = pc.log.iter().map(|(o, _)| names(o)[..names(o).len() - 1].join(" ")).collect();
    assert!(pc.log.iter().all(|(o, _)| o["ctx-size"] == "32768"));
    // Yours, a twice, yours. Then b with a, which is no faster than a alone, and what won against yours.
    assert_eq!(log, ["", "a=1", "a=1", "", "a=1 b=1", "", "a=1", "a=1", ""]);
    let mut thorough = Pc::new(1);
    run(&mut thorough, Effort::THOROUGH, &yours, &tries(&[("a", "1", Aim::Write)]));
    assert!(thorough.log.windows(2).all(|w| w[0].0 != w[1].0 || names(&w[0].0).len() == 2));
}

/// Q7.
#[test]
fn a_winner_gains_enough_beyond_noise_and_drift_and_costs_little_elsewhere() {
    let one = tries(&[("a", "1", Aim::Write)]);
    let outcome = |pc: &mut Pc, effort| run(pc, effort, &Options::new(), &one).outcome;
    for effort in [Effort::QUICK, Effort::THOROUGH] {
        assert_eq!(outcome(&mut Pc::new(1).faster("a=1", 1.0, 1.035), effort), Outcome::Faster);
        assert_eq!(outcome(&mut Pc::new(1).faster("a=1", 1.0, 1.025), effort), Outcome::AlreadyFastest);
        assert_eq!(outcome(&mut Pc::new(1).faster("a=1", 0.985, 1.2), effort), Outcome::Faster);
        assert_eq!(outcome(&mut Pc::new(1).faster("a=1", 0.975, 1.2), effort), Outcome::AlreadyFastest);
        // 4% are not enough where single passes differ by 3%.
        let noisy = |seed| {
            let mut pc = Pc::new(seed).faster("a=1", 1.0, 1.04);
            pc.noise = 0.03;
            outcome(&mut pc, effort) == Outcome::Faster
        };
        let won = (0..200).filter(|seed| noisy(*seed)).count();
        assert!(won <= 10, "{won} of 200");
        // A computer that gets faster all the time makes no setting a winner.
        let mut drifts = Pc::new(1);
        drifts.drift = 3.0;
        assert_eq!(outcome(&mut drifts, effort), Outcome::AlreadyFastest);
    }
    // Old, new, new, old, new, new, old, new: 4 of 5 rounds are enough, and 3 are not.
    let scripted = |script: [f64; 8]| {
        let mut pc = Pc::new(1);
        pc.script = script.to_vec();
        outcome(&mut pc, Effort::THOROUGH)
    };
    assert_eq!(scripted([50.0, 60.0, 60.0, 50.0, 49.0, 60.0, 50.0, 60.0]), Outcome::Faster);
    assert_eq!(scripted([50.0, 60.0, 49.0, 50.0, 49.0, 60.0, 50.0, 60.0]), Outcome::AlreadyFastest);
    // In a quick tune, both rounds count.
    let mut pc = Pc::new(1);
    pc.script = vec![50.0, 60.0, 49.0, 50.0];
    assert_eq!(outcome(&mut pc, Effort::QUICK), Outcome::AlreadyFastest);
    assert_eq!((Effort::QUICK.limit.as_secs(), Effort::THOROUGH.limit.as_secs()), (1200, 7200));
}

/// Q7, for the check of all that won.
#[test]
fn winners_are_checked_by_the_speed_that_all_of_them_were_meant_to_raise() {
    // A round of an agent is mostly writing here, so reading twice as fast hardly shows in it.
    let pc = || {
        let mut pc = Pc::new(1).faster("a=1", 1.5, 1.0).faster("a=2", 2.0, 1.0).faster("b=1", 1.0, 1.2);
        pc.round = (200.0, 2000.0);
        pc
    };
    let (small, large, other) = (("a", "1", Aim::Read), ("a", "2", Aim::Read), ("b", "1", Aim::Write));
    for effort in [Effort::QUICK, Effort::THOROUGH] {
        let r = run(&mut pc(), effort, &Options::new(), &tries(&[small, large]));
        assert_eq!((&r.outcome, &r.changes), (&Outcome::Faster, &options(&[("a", "2")])), "{r}");
        assert!((r.compared[2].rounds[0] - 2.0).abs() < 0.001, "{r}");
        // Settings for different speeds have to make the whole round faster.
        let r = run(&mut pc(), effort, &Options::new(), &tries(&[small, large, other]));
        assert_eq!((&r.outcome, &r.changes), (&Outcome::Faster, &options(&[("a", "2"), ("b", "1")])), "{r}");
        assert!((r.compared[3].rounds[0] - 1.2).abs() < 0.01, "{r}");
    }
    // Three values in turn, each of which costs 1% of the reading. All of it counts, and not what the last one cost.
    let mut pc = Pc::new(1).faster("a=1", 0.99, 1.1).faster("a=2", 0.98, 1.21).faster("a=3", 0.97, 1.331);
    let r = run(&mut pc, Effort::QUICK, &Options::new(), &tries(&[("a", "1", Aim::Write), ("a", "2", Aim::Write), ("a", "3", Aim::Write)]));
    assert!(r.outcome == Outcome::AlreadyFastest && r.compared[2].won && r.compared[3].why.contains("another speed lost 3.0%"), "{r}");
}

/// Q6, for settings that need another one along with them.
#[test]
fn what_has_to_be_set_along_is_set_unless_you_set_it() {
    let with = |all: &[(&str, &str)], mut t: Try| {
        t.with = options(all);
        t
    };
    let mut t = tries(&[("a", "1", Aim::Write), ("a", "2", Aim::Write), ("b", "1", Aim::Write)]);
    t.all = t.all.into_iter().map(|one| with(&[("x", "4"), ("y", "5")], one)).collect();
    // `b` loses, so it leaves no trace.
    t.all[2].with.insert("z".into(), "6".into());
    let mut pc = Pc::new(1).faster("a=1", 1.0, 1.2).faster("a=2", 1.0, 1.5);
    let r = run(&mut pc, Effort::QUICK, &options(&[("y", "9")]), &t);
    assert_eq!((&r.outcome, &r.changes), (&Outcome::Faster, &options(&[("a", "2"), ("x", "4")])), "{r}");
    let tried: Vec<_> = pc.log.iter().filter(|(o, _)| o.contains_key("a")).collect();
    assert!(tried.iter().all(|(o, _)| o["x"] == "4") && pc.log.iter().all(|(o, _)| o["y"] == "9"));
    assert!(pc.log.iter().any(|(o, _)| names(o) == ["a=2", "b=1", "x=4", "y=9", "z=6"]));
    // What won before stays as well.
    let mut first = Pc::new(1).faster("x=8", 1.0, 1.2).faster("a=1", 1.0, 1.2);
    let mut t = tries(&[("x", "8", Aim::Write), ("a", "1", Aim::Write)]);
    t.all[1].with = options(&[("x", "4")]);
    assert_eq!(run(&mut first, Effort::QUICK, &Options::new(), &t).changes, options(&[("a", "1"), ("x", "8")]));
}

/// Q7 and Q23: what a tune says about the speed is later compared with a recheck.
#[test]
fn the_speeds_before_and_after_come_from_all_rounds_of_the_last_check() {
    let mut pc = Pc::new(1);
    // Old, new, new, old, new, new, old, new, for the setting and once more for the check. The last start is a slow one.
    pc.script = vec![50.0, 60.0, 60.0, 50.0, 60.0, 60.0, 50.0, 30.0];
    pc.takes_mb = vec![18_000, 20_000, 20_000, 18_000, 20_000, 20_000, 18_000, 29_000];
    let r = run(&mut pc, Effort::THOROUGH, &Options::new(), &tries(&[("a", "1", Aim::Write)]));
    let (before, after) = (r.before.clone().unwrap(), r.after.clone().unwrap());
    let all = (r.outcome.clone(), before.speeds().write.round(), after.speeds().write.round(), before.memory_mb, after.memory_mb);
    assert_eq!(all, (Outcome::Faster, 50.0, 60.0, Some(18_000), Some(20_000)), "{r}");
    assert!(r.gain.is_some_and(|g| (g - (after.speeds().turn / before.speeds().turn - 1.0)).abs() < 0.001 && g > 0.1), "{:?}", r.gain);
    let mut slow = Pc::new(1);
    slow.script = vec![35.0];
    let verdict = futures::executor::block_on(recheck(&mut slow, &Options::new(), &after, None)).0;
    assert!(matches!(&verdict, Recheck::TuneAgain(why) if why.contains("writes at 58%")), "{verdict:?}");
}

/// Q8, and that it is no use of a tuner that finds nothing. Also where the passes of a start do very different work.
#[test]
fn identical_settings_seldom_win_and_faster_ones_mostly_do() {
    let (same, other) = ([1.0; 3], [0.8, 1.0, 1.3]);
    for (effort, noise, start_noise, passes, least) in [
        (Effort::QUICK, 0.03, 0.0, same, 800),
        (Effort::QUICK, 0.03, 0.03, same, 600),
        (Effort::QUICK, 0.01, 0.0, same, 970),
        (Effort::QUICK, 0.03, 0.0, other, 800),
        (Effort::QUICK, 0.01, 0.0, other, 970),
        (Effort::THOROUGH, 0.03, 0.0, same, 850),
        (Effort::THOROUGH, 0.03, 0.03, same, 600),
        (Effort::THOROUGH, 0.01, 0.0, same, 990),
        (Effort::THOROUGH, 0.03, 0.0, other, 850),
    ] {
        // Alike in what they are for, so that a check of several winners is judged by that.
        let alike = FIVE.map(|(option, value, _)| (option, value, Aim::Read));
        let (mut lucky, mut lucky_alike, mut found) = (0, 0, 0);
        for seed in 0..1000 {
            let pc = |seed| Pc { noise, start_noise, passes, ..Pc::new(seed) };
            let won = |tries: &Tries| (run(&mut pc(seed), effort, &Options::new(), tries).outcome == Outcome::Faster) as u32;
            lucky += won(&tries(&FIVE));
            lucky_alike += won(&tries(&alike));
            let r = run(&mut pc(seed + 5000).faster("a=1", 1.0, 1.25), effort, &Options::new(), &tries(&FIVE[..1]));
            found += (r.changes == options(&[("a", "1")])) as u32;
        }
        println!("{effort:?} {noise} {start_noise} {passes:?}: {lucky} and {lucky_alike} of 1000 by luck, {found} of 1000 found");
        assert!(lucky <= 50 && lucky_alike <= 50 && found >= least, "{lucky} and {lucky_alike} of 1000 won by luck, {found} of 1000 were found");
    }
}

/// Q7 and Q8: guessing ahead helps where a model repeats itself, so it speeds up some passes more than others. That is no noise
/// of the computer, and must not hide what it or another setting gains.
#[test]
fn a_setting_that_helps_some_passes_more_than_others_is_no_noise() {
    let (guesses, even) = (("a", "1", Aim::Write), ("b", "1", Aim::Write));
    for uneven in [[1.035, 1.391, 1.297], [1.10, 1.15, 1.60]] {
        for order in [[guesses, even], [even, guesses]] {
            for effort in [Effort::QUICK, Effort::THOROUGH] {
                let mut pc = Pc::new(1).faster("b=1", 1.0, 1.1);
                pc.uneven.insert("a=1".into(), uneven);
                let r = run(&mut pc, effort, &Options::new(), &tries(&order));
                assert_eq!((r.outcome.clone(), r.changes.clone()), (Outcome::Faster, options(&[("a", "1"), ("b", "1")])), "{r}");
                assert!(r.compared.iter().all(|c| c.needed == GAIN), "{r}");
            }
        }
    }
}

/// Q9.
#[test]
fn each_ending_has_a_result_of_its_own_and_only_one_recommends() {
    let one = tries(&[("a", "1", Aim::Write)]);
    let yours = options(&[("x", "1")]);
    let mut busy = Pc::new(1);
    busy.busy_until = Duration::MAX;
    assert_eq!(run(&mut busy, Effort::QUICK, &yours, &one).outcome, Outcome::TooBusy("a game runs".into()));
    assert!(busy.log.is_empty());

    let mut broken = Pc::new(1);
    broken.breaks.insert("x=1".into(), Broke::Failed("The model file is broken.".into()));
    assert!(matches!(run(&mut broken, Effort::QUICK, &yours, &one).outcome, Outcome::Failed(why) if why.contains("The model file is broken.")));

    // Even after something won.
    for after in [0, 2, 5, 7] {
        let mut stopped = Pc::new(1).faster("a=1", 1.0, 1.5);
        stopped.stop_after = after;
        let r = run(&mut stopped, Effort::QUICK, &yours, &one);
        assert_eq!((r.outcome, r.changes, r.after), (Outcome::Stopped, Options::new(), None));
    }

    // If the only setting could not be compared, nobody knows whether yours are the fastest.
    let mut unknown = Pc::new(1);
    unknown.breaks.insert("a=1".into(), Broke::Failed("It does not know this value.".into()));
    let r = run(&mut unknown, Effort::QUICK, &yours, &one);
    assert!(matches!(r.outcome, Outcome::Failed(_)) && r.not_tried == ["a 1: It does not know this value."], "{r}");
    // But the others are still tried.
    let mut one_broken = Pc::new(1).faster("b=1", 1.5, 1.0);
    one_broken.breaks = unknown.breaks;
    assert_eq!(run(&mut one_broken, Effort::QUICK, &yours, &tries(&FIVE)).changes, options(&[("b", "1")]));
}

/// Q11.
#[test]
fn it_waits_for_memory_and_a_quiet_computer_and_ends_at_the_first_crash_for_lack_of_memory() {
    let mut full = Pc::new(1);
    full.free = 19_000;
    let r = run(&mut full, Effort::QUICK, &Options::new(), &tries(&FIVE));
    assert!(matches!(&r.outcome, Outcome::Failed(why) if why.contains("20000 MB of memory are needed and only 19000 MB are free")), "{r}");
    assert!(full.log.is_empty());

    let mut busy = Pc::new(1);
    busy.busy_until = busy.now + Duration::from_secs(300);
    let r = run(&mut busy, Effort::QUICK, &Options::new(), &tries(&FIVE[..1]));
    assert!(r.outcome == Outcome::AlreadyFastest && r.waited == 300 && busy.log[0].1 >= busy.busy_until);

    let mut crashes = Pc::new(1).faster("a=1", 1.0, 1.5).faster("c=1", 1.0, 1.5);
    crashes.breaks.insert("b=1".into(), Broke::NoMemory("CUDA error: out of memory".into()));
    let r = run(&mut crashes, Effort::QUICK, &Options::new(), &tries(&FIVE));
    assert!(!crashes.log.iter().any(|(o, _)| o.contains_key("c") || o.contains_key("d") || o.contains_key("e")));
    // What won before that counts, and was checked once more.
    assert_eq!((r.outcome, r.changes), (Outcome::Faster, options(&[("a", "1")])));
    assert!(r.not_tried[0].contains("out of memory") && r.not_tried.len() == 4, "{:?}", r.not_tried);
}

/// Q11, when another program takes memory while it tunes.
#[test]
fn it_waits_when_memory_is_taken_between_two_starts() {
    let went = |needed: Option<u64>, took, all: &[(u64, u64, Option<u64>)]| {
        let mut pc = Pc::new(1).faster("a=1", 1.0, 1.5);
        pc.takes_mb = vec![took];
        pc.free_from = all.iter().map(|(at, free, card)| (Duration::from_secs(1000 + at), *free, *card)).collect();
        let r = futures::executor::block_on(tune(&mut pc, Effort::QUICK, &Options::new(), &tries(&FIVE[..1]), needed.map(need)));
        (r, pc)
    };
    // There is always enough beside the card.
    let card = |short| [(0, 90_000, Some(23_000)), (50, 67_000 + short, Some(short)), (400, 90_000, Some(23_000))];
    let all = [(0, 30_000, None), (50, 12_000, None), (400, 30_000, None)];
    for (needed, took, memory, why) in [
        // What it took, 1 GB that it leaves free, and a little that comes and goes.
        (Some(20_000), 20_000, card(100), "21536 MB of memory on the graphics card are needed and only 100 MB are free"),
        (Some(9_000), 20_000, card(21_000), "21536 MB of memory on the graphics card are needed and only 21000 MB are free"),
        (Some(20_000), 9_000, card(21_000), "21536 MB of memory on the graphics card are needed and only 21000 MB are free"),
        (None, 20_000, card(21_000), "21536 MB of memory on the graphics card are needed and only 21000 MB are free"),
        // More than the card holds was never on it.
        (Some(60_000), 20_000, card(100), "22488 MB of memory on the graphics card are needed and only 100 MB are free"),
        // Nobody knows what it took.
        (None, 0, card(100), "22488 MB of memory on the graphics card are needed and only 100 MB are free"),
        (Some(20_000), 0, card(22_000), "22488 MB of memory on the graphics card are needed and only 22000 MB are free"),
        (Some(20_000), 20_000, all, "20512 MB of memory are needed and only 12000 MB are free"),
        (Some(9_000), 20_000, all, "20512 MB of memory are needed and only 12000 MB are free"),
        (Some(20_000), 0, all, "20000 MB of memory are needed and only 12000 MB are free"),
        (None, 0, all, "29488 MB of memory are needed and only 12000 MB are free"),
    ] {
        let (r, pc) = went(needed, took, &memory);
        assert!(pc.told.contains(&format!("Waiting: {why}.")), "{why}: {:?}", pc.told);
        assert_eq!((&r.outcome, r.waited), (&Outcome::Faster, 340), "{r}");
        assert!(pc.log.len() > 5 && pc.log.iter().all(|(_, at)| !(1050..1400).contains(&at.as_secs())));
    }
    // What does not come back is said.
    let (r, pc) = went(Some(20_000), 20_000, &card(100)[..2]);
    assert!(matches!(r.outcome, Outcome::Failed(_)) && r.not_tried[0].contains("on the graphics card are needed"), "{r}");
    assert!(pc.log.len() == 2 && r.waited == 600);
    // A little less, or still enough for all of it, or a card that was too small from the start, is no reason to wait.
    for (needed, took, memory) in [
        (None, 20_000, [(0, 90_000, Some(23_000)), (50, 89_600, Some(22_600))]),
        (Some(20_000), 20_000, [(0, 90_000, Some(23_000)), (50, 88_600, Some(21_600))]),
        (Some(5_500), 6_000, [(0, 90_000, Some(23_000)), (50, 85_000, Some(18_000))]),
        (None, 6_000, [(0, 90_000, Some(23_000)), (50, 85_000, Some(18_000))]),
        (Some(20_000), 20_000, [(0, 90_000, Some(8_000)), (50, 89_600, Some(7_600))]),
        (Some(20_000), 20_000, [(0, 90_000, Some(23_000)), (50, 90_000, None)]),
        // Beside the cards, other programs take and give back more than a little all the time.
        (Some(20_000), 0, [(0, 90_000, None), (50, 85_000, None)]),
    ] {
        let (r, _) = went(needed, took, &memory);
        assert_eq!((&r.outcome, r.waited), (&Outcome::Faster, 0), "{r}");
    }
}

/// Q11: memory that does not come back is waited for once. The settings after that would only wait for the same.
#[test]
fn a_tune_waits_for_memory_in_vain_only_once() {
    let taken = |from: u64, back: u64| {
        let mut pc = Pc::new(1).faster("a=1", 1.0, 1.5);
        let at = |at: u64, card: u64| (Duration::from_secs(1000 + at), 67_000 + card, Some(card));
        pc.free_from = vec![at(0, 23_000), at(from, 3_000), at(back, 23_000)];
        let r = run(&mut pc, Effort::QUICK, &Options::new(), &tries(&FIVE));
        (r, pc)
    };
    let why = "a 1: It waited for memory in vain, since 21536 MB of memory on the graphics card are needed and only 3000 MB are free.";
    let (r, pc) = taken(10, 100_000);
    assert!(matches!(r.outcome, Outcome::Failed(_)) && r.not_tried[0] == why, "{r}");
    assert_eq!((r.waited, pc.log.len(), r.not_tried.len()), (600, 1, 5), "{r}");
    assert!(r.not_tried[1..].iter().all(|n| n.ends_with("The search had ended.")), "{r}");
    // What won before counts. It is checked once more, for which it waits again.
    let (r, _) = taken(110, 1000);
    assert_eq!((&r.outcome, &r.changes, r.not_tried.len()), (&Outcome::Faster, &options(&[("a", "1")]), 4), "{r}");
    assert!((600..1000).contains(&r.waited), "{r}");
    let (r, _) = taken(110, 100_000);
    assert!(matches!(&r.outcome, Outcome::Failed(why) if why.contains("What won could not be checked once more")), "{r}");
    assert_eq!(r.waited, 1200);
}

/// Q11: a server that keeps the model off the card needs the other memory, and no more of the card than others leave it.
#[test]
fn memory_on_a_card_that_the_settings_do_not_use_is_neither_counted_nor_waited_for() {
    let went = |on_cards, all: [(u64, u64, u64); 2]| {
        let mut pc = Pc::new(1).faster("a=1", 1.0, 1.5);
        pc.free_from = all.map(|(at, free, card)| (Duration::from_secs(1000 + at), free, Some(card))).to_vec();
        let r = futures::executor::block_on(tune(&mut pc, Effort::QUICK, &Options::new(), &tries(&FIVE[..1]), Some(Need { mb: 20_000, on_cards })));
        (r, pc)
    };
    // 23000 MB of it are on the card, and only 17000 MB beside it.
    let (r, pc) = went(0.0, [(0, 40_000, 23_000), (50, 40_000, 23_000)]);
    let why = "20000 MB of memory that these settings can use are needed and only 17000 MB are free.";
    assert!(matches!(&r.outcome, Outcome::Failed(said) if said.contains(why)) && pc.log.is_empty(), "{r}");
    // A quarter of it fits on the card, and the rest beside it.
    assert_eq!(went(0.25, [(0, 40_000, 23_000), (50, 40_000, 23_000)]).0.outcome, Outcome::Faster);
    // Somebody takes the card, which makes no difference unless the model was there.
    let taken = [(0, 53_000, 23_000), (50, 33_000, 3_000)];
    let (off, on) = (went(0.0, taken).0, went(1.0, taken).0);
    assert_eq!((off.outcome, off.waited), (Outcome::Faster, 0));
    assert_eq!(on.waited, 600);
    // Not even the gigabyte that a server leaves there is needed.
    let small = went(0.0, [(0, 31_700, 1_700), (50, 31_000, 1_000)]).0;
    assert_eq!((small.outcome, small.waited), (Outcome::Faster, 0));
}

/// Q11, for a server that fits itself to the card. It takes more than was worked out before, so on a card with less room it would
/// give a shorter conversation, or put a part of the model on the processor.
#[test]
fn a_server_that_fits_itself_to_the_card_always_gets_the_same_room() {
    for (needed, fits, short) in [(9_000, (9_000, 100_000), 12_000), (20_000, (20_800, 20_800), 20_100)] {
        let mut pc = Pc::new(1).faster("a=1", 1.0, 1.5);
        let from = |at: u64, card: u64| (Duration::from_secs(1000 + at), 67_000 + card, Some(card));
        (pc.fits, pc.free_from) = (Some(fits), vec![from(0, 23_000), from(20, short), from(320, 23_000)]);
        let r = futures::executor::block_on(tune(&mut pc, Effort::QUICK, &Options::new(), &tries(&FIVE[..1]), Some(need(needed))));
        assert_eq!((&r.outcome, r.waited), (&Outcome::Faster, 290), "{r}");
    }
}

/// Q12, for the part that needs no real models.
#[test]
fn it_stays_within_its_time_however_long_a_start_takes() {
    for seconds in [1, 20, 60, 100, 140, 200, 500, 1300, 100_000] {
        for effort in [Effort::QUICK, Effort::THOROUGH] {
            let mut pc = Pc::new(seconds).faster("a=1", 1.0, 1.5);
            pc.takes = Duration::from_secs(seconds);
            // The time in which it waits does not count.
            pc.busy_until = pc.now + Duration::from_secs(400);
            let began = pc.now;
            let r = run(&mut pc, effort, &Options::new(), &tries(&FIVE));
            assert!(pc.now - began <= effort.limit + Duration::from_secs(r.waited), "{seconds}: {r}");
            assert_eq!(r.waited, 400);
            // Nothing is left out without a word.
            assert!(r.compared.len() + r.not_tried.len() >= 5 || r.before.is_none(), "{r}");
            if seconds <= 60 {
                assert_eq!(r.outcome, Outcome::Faster);
            }
        }
    }
}

/// Q12, and that what won so far still counts.
#[test]
fn a_start_that_never_ends_costs_nothing_that_won_before() {
    for effort in [Effort::QUICK, Effort::THOROUGH] {
        for (seconds, look) in [(1, 0), (1, 3), (30, 0), (30, 15), (60, 1)] {
            let mut pc = Pc::new(1).faster("a=1", 1.0, 1.5).breaking("b=1", Broke::TooLong);
            (pc.takes, pc.look_takes) = (Duration::from_secs(seconds), Duration::from_secs(look));
            let began = pc.now;
            let r = run(&mut pc, effort, &Options::new(), &tries(&FIVE));
            assert_eq!((&r.outcome, &r.changes), (&Outcome::Faster, &options(&[("a", "1")])), "{seconds} {look}: {r}");
            assert!(r.not_tried[0].contains("b 1: There was no time left") && r.not_tried.len() == 4, "{r}");
            assert!(pc.now - began <= effort.limit, "{seconds} {look}: {r}");
        }
    }
    // One that fails late says nothing about how long the others take.
    let mut pc = Pc::new(1).faster("c=1", 1.0, 1.5).breaking("b=1", Broke::Failed("It does not know this value.".into()));
    pc.longer.insert("b=1".into(), Duration::from_secs(300));
    assert_eq!(run(&mut pc, Effort::QUICK, &Options::new(), &tries(&FIVE)).changes, options(&[("c", "1")]));
}

/// Q12: the time that is kept for the last check is for starts as long as those before.
#[test]
fn a_winner_that_starts_too_slowly_to_be_checked_costs_nothing_that_won_before() {
    let tuned = |effort, seconds, slow: u64, all: &[(&str, &str, Aim)]| {
        let mut pc = Pc::new(1).faster("a=1", 1.0, 1.5).faster("e=1", 1.5, 1.0);
        pc.takes = Duration::from_secs(seconds);
        pc.longer.insert("e=1".into(), Duration::from_secs(slow));
        let began = pc.now;
        let r = run(&mut pc, effort, &Options::new(), &tries(all));
        assert!(pc.now - began <= effort.limit, "{r}");
        r
    };
    let (only_a, both) = (options(&[("a", "1")]), options(&[("a", "1"), ("e", "1")]));
    for (effort, seconds, slow) in [(Effort::QUICK, 66, 66), (Effort::QUICK, 66, 75), (Effort::THOROUGH, 190, 130)] {
        let r = tuned(effort, seconds, slow, &FIVE);
        assert_eq!((&r.outcome, &r.changes), (&Outcome::Faster, &only_a), "{r}");
        let left_out: Vec<_> = r.not_tried.iter().filter(|n| n.starts_with("e 1: It was faster, but it takes so long to start")).collect();
        assert_eq!(left_out.len(), 1, "{r}");
        // What was measured is still shown.
        assert!(r.compared.iter().any(|c| c.option == "e" && c.won), "{r}");
    }
    // With enough time it counts, also if its starts take longer.
    for (effort, seconds, slow) in [(Effort::QUICK, 66, 0), (Effort::QUICK, 66, 15), (Effort::QUICK, 30, 60), (Effort::THOROUGH, 66, 100)] {
        let r = tuned(effort, seconds, slow, &FIVE);
        assert_eq!((&r.outcome, &r.changes), (&Outcome::Faster, &both), "{r}");
    }
    for (seconds, slow) in [1, 20, 50, 66, 90].into_iter().flat_map(|seconds| (0..700).step_by(9).map(move |slow| (seconds, slow))) {
        for effort in [Effort::QUICK, Effort::THOROUGH] {
            let r = tuned(effort, seconds, slow, &FIVE);
            assert!(r.outcome == Outcome::Faster && r.changes.contains_key("a"), "{seconds} {slow}: {r}");
        }
    }
    // If nothing won before, the check costs nothing, so it is at least begun.
    let r = tuned(Effort::QUICK, 66, 100, &FIVE[4..]);
    assert_eq!((&r.outcome, &r.changes), (&Outcome::Faster, &options(&[("e", "1")])), "{r}");
    let r = tuned(Effort::QUICK, 66, 200, &FIVE[4..]);
    assert!(matches!(&r.outcome, Outcome::Failed(why) if why.contains("could not be checked once more: There was no time left")), "{r}");
}

/// Q12: only waiting is left out of the limit, and not what a look costs.
#[test]
fn slow_looks_count_and_are_not_called_waiting() {
    for effort in [Effort::QUICK, Effort::THOROUGH] {
        let all = [(1, 2, 1.0), (30, 2, 1.0), (30, 10, 1.2), (60, 15, 1.15), (100, 5, 1.1), (290, 15, 1.0), (340, 15, 1.3), (590, 15, 1.0)];
        for (seconds, look, slows) in all {
            let mut pc = Pc::new(1).faster("a=1", 1.0, 1.5);
            (pc.takes, pc.look_takes, pc.slows) = (Duration::from_secs(seconds), Duration::from_secs(look), slows);
            let began = pc.now;
            let r = run(&mut pc, effort, &Options::new(), &tries(&FIVE));
            assert!(pc.now - began <= effort.limit && r.waited == 0, "{seconds} {look} {slows}: took {:?}, {r}", pc.now - began);
            assert_eq!(r.seconds, (pc.now - began).as_secs());
        }
    }
    // While it waits, a look is a part of that. The first is not, since it did not wait before.
    let mut pc = Pc::new(1);
    (pc.look_takes, pc.busy_until) = (Duration::from_secs(2), pc.now + Duration::from_secs(100));
    let r = run(&mut pc, Effort::QUICK, &Options::new(), &tries(&FIVE[..1]));
    assert_eq!(r.waited, 108);
    // Yours take 95 seconds with all, so 495 of the 1200 are kept for the last check. The first start with `a` leaves 5 or 30 of
    // the rest. Nobody looks again if there is no time for it, and nothing starts if the look took the rest.
    for (longer, seconds) in [(510, 95 + 605), (485, 95 + 580 + 15)] {
        let mut pc = Pc::new(1).faster("a=1", 1.0, 1.5);
        (pc.takes, pc.look_takes, pc.end_takes) = (Duration::from_secs(60), Duration::from_secs(15), ASIDE);
        pc.longer.insert("a=1".into(), Duration::from_secs(longer));
        let r = run(&mut pc, Effort::QUICK, &Options::new(), &tries(&FIVE[..1]));
        assert_eq!((r.seconds, pc.log.len(), &r.not_tried[..]), (seconds, 2, &["a 1: There was no time left.".to_string()][..]), "{r}");
    }
}

/// Q23, for the part that needs no real models.
#[test]
fn a_recheck_wants_most_of_the_speed_and_never_starts_a_tune() {
    let saved = |pc: &mut Pc| {
        futures::executor::block_on(async {
            pc.look().await;
            pc.measure(&Options::new(), Duration::MAX).await.unwrap()
        })
    };
    let check = |mut pc: Pc, saved: &Measured| {
        let r = futures::executor::block_on(recheck(&mut pc, &Options::new(), saved, None));
        (r.0, pc.log.len())
    };
    let before = saved(&mut Pc::new(1));
    let slower = |by: f64| {
        let mut m = before.clone();
        m.samples.iter_mut().for_each(|s| s.write /= by);
        m
    };
    assert_eq!(check(Pc::new(1), &slower(0.96)), (Recheck::Keep, 1));
    // Twice, since one slow start proves nothing.
    assert!(matches!(check(Pc::new(1), &slower(0.94)), (Recheck::TuneAgain(why), 2) if why.contains("writes at 94%")));
    let less = |mb| Measured { memory_mb: Some(mb), ..before.clone() };
    assert_eq!(check(Pc::new(1), &less(19_100)).0, Recheck::Keep);
    assert!(matches!(check(Pc::new(1), &less(19_000)).0, Recheck::TuneAgain(why) if why.contains("20000 MB")));
    assert_eq!(check(Pc::new(1), &Measured { memory_mb: None, ..before.clone() }).0, Recheck::Keep);
    // As fast as before, but with less room for a conversation.
    let holds = |tokens| Measured { context: Some(tokens), ..before.clone() };
    let mut now = Pc::new(1);
    now.context = Some(16_384);
    assert!(matches!(check(now, &holds(32_768)), (Recheck::TuneAgain(why), 2) if why.contains("only have 16384 tokens, and could have 32768")));
    let mut now = Pc::new(1);
    now.context = Some(32_000);
    assert_eq!(check(now, &holds(32_768)).0, Recheck::Keep);
    let mut busy = Pc::new(1);
    busy.busy_until = Duration::MAX;
    assert_eq!(check(busy, &before), (Recheck::TooBusy("a game runs".into()), 0));
}

/// Q23: one slow start proves nothing, however long it takes.
#[test]
fn a_recheck_has_time_for_two_full_starts() {
    let saved = Measured { samples: vec![Speeds { read: 1000.0, write: 50.0, turn: 100.0 }], ..Measured::default() };
    for seconds in [30, 620, 1160, LONGEST.as_secs() - 60] {
        for second in [50.0, 40.0] {
            let mut pc = Pc::new(1);
            (pc.takes, pc.look_takes, pc.end_takes) = (Duration::from_secs(seconds), Duration::from_secs(15), ASIDE);
            pc.script = vec![45.0, second];
            let (began, verdict) = (pc.now, futures::executor::block_on(recheck(&mut pc, &Options::new(), &saved, None)).0);
            match verdict {
                Recheck::Keep => assert_eq!(second, 50.0),
                Recheck::TuneAgain(why) => assert!(second == 40.0 && why.contains("writes at 80%"), "{seconds}: {why}"),
                other => panic!("{other:?}"),
            }
            assert!(pc.log.len() == 2 && pc.now - began <= 2 * LONGEST);
        }
    }
    // One that never ends is not waited for twice.
    let mut hangs = Pc::new(1).breaking("a=1", Broke::TooLong);
    let (began, verdict) = (hangs.now, futures::executor::block_on(recheck(&mut hangs, &options(&[("a", "1")]), &saved, None)).0);
    assert!(matches!(verdict, Recheck::TuneAgain(_)) && hangs.log.len() == 1 && hangs.now - began <= LONGEST);
}

/// Q23: a new tune is only worth it if the settings got worse. What kept them from being measured would keep a tune from it, too.
#[test]
fn a_recheck_that_could_not_measure_does_not_blame_the_settings() {
    let yours = options(&[("a", "1")]);
    let saved = |write| Measured { samples: vec![Speeds { read: 1000.0, write, turn: 100.0 }], memory_mb: Some(20_000), ..Measured::default() };
    let check = |mut pc: Pc, write| {
        let r = futures::executor::block_on(recheck(&mut pc, &yours, &saved(write), Some(need(20_000))));
        (r.0, r.1.is_some(), pc.log.len())
    };
    let mut full = Pc::new(1);
    full.free = 5_000;
    let (verdict, _, starts) = check(full, 50.0);
    assert!(matches!(&verdict, Recheck::Failed(why) if why.contains("only 5000 MB are free")) && starts == 0, "{verdict:?}");
    let port = "Something answers at port 8080 already.";
    let (verdict, ..) = check(Pc::new(1).breaking("a=1", Broke::Failed(port.into())), 50.0);
    assert!(matches!(&verdict, Recheck::Failed(why) if why.contains(port)), "{verdict:?}");
    // Also if one start was slow, and the second could not be done.
    let mut taken = Pc::new(1);
    taken.free_from = vec![(Duration::ZERO, 30_000, Some(23_000)), (Duration::from_secs(1010), 10_000, Some(3_000))];
    let (verdict, measured, starts) = check(taken, 90.0);
    assert!(matches!(&verdict, Recheck::Failed(why) if why.contains("only 3000 MB are free")) && measured && starts == 1, "{verdict:?}");
    // These are about the settings.
    let (verdict, ..) = check(Pc::new(1).breaking("a=1", Broke::NoMemory("CUDA error: out of memory".into())), 50.0);
    assert!(matches!(&verdict, Recheck::TuneAgain(why) if why.contains("CUDA error")), "{verdict:?}");
    let (verdict, ..) = check(Pc::new(1).breaking("a=1", Broke::TooLong), 50.0);
    assert!(matches!(&verdict, Recheck::TuneAgain(why) if why.contains("no time left")), "{verdict:?}");
}
