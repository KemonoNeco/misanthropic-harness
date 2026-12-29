//! Tuning on computers that are made up, so that it is known which settings are really faster.

use futures::future::BoxFuture;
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
    /// How much single passes and whole starts differ from each other.
    noise: f64,
    start_noise: f64,
    /// How much faster it gets in an hour.
    drift: f64,
    takes: Duration,
    /// Until when it is busy, and what is free.
    busy_until: Duration,
    free: u64,
    /// Settings that end in this way.
    breaks: BTreeMap<String, Broke>,
    /// All that was started, and when.
    log: Vec<(Options, Duration)>,
    looked_free: bool,
    stop_after: usize,
    /// How fast each start writes, over and over. Empty if the settings say it.
    script: Vec<f64>,
}

impl Pc {
    fn new(seed: u64) -> Pc {
        Pc {
            dice: Dice(seed),
            now: Duration::from_secs(1000),
            factors: BTreeMap::new(),
            noise: 0.0,
            start_noise: 0.0,
            drift: 0.0,
            takes: Duration::from_secs(30),
            busy_until: Duration::ZERO,
            free: 30_000,
            breaks: BTreeMap::new(),
            log: vec![],
            looked_free: false,
            stop_after: usize::MAX,
            script: vec![],
        }
    }
    fn faster(mut self, setting: &str, read: f64, write: f64) -> Pc {
        self.factors.insert(setting.into(), (read, write));
        self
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
        let busy = (self.now < self.busy_until).then(|| "a game runs".into());
        self.looked_free = busy.is_none();
        let free_mb = Some(self.free);
        Box::pin(async move { Look { busy, free_mb, card_free_mb: None } })
    }
    fn wait(&mut self, time: Duration) -> BoxFuture<'_, bool> {
        self.now += time;
        Box::pin(async { true })
    }
    fn measure<'a>(&'a mut self, options: &'a Options, most: Duration) -> BoxFuture<'a, Result<Measured, Broke>> {
        assert!(std::mem::take(&mut self.looked_free), "it started without a look whether the computer is free");
        self.log.push((options.clone(), self.now));
        let result = (|| {
            if self.log.len() > self.stop_after {
                return Err(Broke::Stopped);
            }
            if self.takes > most {
                self.now += most;
                return Err(Broke::TooLong);
            }
            self.now += self.takes;
            if let Some(b) = names(options).iter().find_map(|n| self.breaks.get(n)) {
                return Err(b.clone());
            }
            let (mut read, mut write) = (1000.0, 50.0);
            for (r, w) in names(options).iter().filter_map(|n| self.factors.get(n)) {
                (read, write) = (read * r, write * w);
            }
            if !self.script.is_empty() {
                write = self.script[(self.log.len() - 1) % self.script.len()];
            }
            let all = (1.0 + self.start_noise * self.dice.bell()) * (1.0 + self.drift * self.now.as_secs_f64() / 3600.0);
            let mut sample = || {
                let mut one = |x: f64| x * all * (1.0 + self.noise * self.dice.bell());
                let (read, write) = (one(read), one(write));
                Speeds { read, write, turn: 3600.0 / (3000.0 / read + 500.0 / write) }
            };
            Ok(Measured { samples: vec![sample(), sample(), sample()], memory_mb: Some(20_000), ..Measured::default() })
        })();
        Box::pin(async move { result })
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

fn run(pc: &mut Pc, effort: Effort, now: &Options, t: &Tries) -> Report {
    futures::executor::block_on(tune(pc, effort, now, t, Some(20_000)))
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

/// Q8, and that it is no use of a tuner that finds nothing.
#[test]
fn identical_settings_seldom_win_and_faster_ones_mostly_do() {
    for (effort, noise, start_noise, least) in [
        (Effort::QUICK, 0.03, 0.0, 800),
        (Effort::QUICK, 0.03, 0.03, 600),
        (Effort::QUICK, 0.01, 0.0, 970),
        (Effort::THOROUGH, 0.03, 0.0, 850),
        (Effort::THOROUGH, 0.03, 0.03, 600),
        (Effort::THOROUGH, 0.01, 0.0, 990),
    ] {
        let (mut lucky, mut found) = (0, 0);
        for seed in 0..1000 {
            let mut pc = Pc::new(seed);
            (pc.noise, pc.start_noise) = (noise, start_noise);
            lucky += (run(&mut pc, effort, &Options::new(), &tries(&FIVE)).outcome == Outcome::Faster) as u32;
            let mut pc = Pc::new(seed + 5000).faster("a=1", 1.0, 1.25);
            (pc.noise, pc.start_noise) = (noise, start_noise);
            let r = run(&mut pc, effort, &Options::new(), &tries(&FIVE[..1]));
            found += (r.changes == options(&[("a", "1")])) as u32;
        }
        println!("{effort:?} {noise} {start_noise}: {lucky} of 1000 by luck, {found} of 1000 found");
        assert!(lucky <= 50 && found >= least, "{lucky} of 1000 won by luck, {found} of 1000 were found");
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
    let mut busy = Pc::new(1);
    busy.busy_until = Duration::MAX;
    assert_eq!(check(busy, &before), (Recheck::TooBusy("a game runs".into()), 0));
}
