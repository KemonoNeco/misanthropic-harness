//! What the assistant does by itself: it goes over conversations that ended, tidies up what it keeps, and works on long tasks.

use crate::{Part, Parts, AGENT};
use futures::future::BoxFuture;
use misan_harness::plugin::Plugin;
use misan_plugin_growth::{due, review, tidy_due, tidy_up, Done, Failed, Reviews};
use misan_plugin_heartbeat::round::{cannot, round, How};
use misan_plugin_upkeep::{Due, Failure, Job, Limits, LocalModel, Meter};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

pub(crate) fn all(parts: &Arc<Parts>) -> Vec<Arc<dyn Job>> {
    let mut all: Vec<Arc<dyn Job>> = vec![];
    if parts.choices.has(Part::Reviews) {
        all.extend([Arc::new(Review(parts.clone())) as Arc<dyn Job>, Arc::new(TidyUp(parts.clone()))]);
    }
    if parts.heartbeat.is_some() {
        all.push(Arc::new(Beat(parts.clone())));
    }
    all
}

/// A round of work on a long task, or on something that it finds useful.
struct Beat(Arc<Parts>);

impl Job for Beat {
    fn name(&self) -> &str {
        "heartbeat"
    }

    fn due(&self, now: SystemTime) -> Result<Vec<Due>, String> {
        let Some(beat) = &self.0.heartbeat else { return Ok(vec![]) };
        Ok(beat.due(now, crate::now().utc_offset)?.into_iter().map(|(key, since)| Due { key, since }).collect())
    }

    fn run<'a>(&'a self, key: &'a str, meter: &'a Meter) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async move {
            let p = &self.0;
            let Some(beat) = &p.heartbeat else { return Ok(()) };
            let made = beat.place(key, &p.project).and_then(|place| {
                let place = place.canonicalize().map_err(|e| format!("{}: {e}", place.display()))?;
                // One that keeps no state of files could not take back what it did there.
                let plugins = match p.choices.has(Part::Undo) {
                    true => p.kept().map(|k| [Some(Arc::new(k.undo) as Arc<dyn Plugin>), k.fence.ok().map(|f| Arc::new(f) as _)].into_iter().flatten().collect())?,
                    false => vec![],
                };
                if !p.may_see(&place) {
                    return Err(format!("The service of the model is not cleared for {}.", place.display()));
                }
                Ok((p.later(&place)?, plugins))
            });
            let (config, plugins) = made.map_err(|why| Failure::Failed(cannot(beat, key, why).why))?;
            let used = Arc::new(AtomicU64::new(0));
            let _spent = Spent(meter, used.clone());
            let how = How { steps: 40, tokens: meter.left(), used, plugins };
            round(config, beat, key, how).await.map_err(|e| if e.is_passing { Failure::NotNow(e.why) } else { Failure::Failed(e.why) })
        })
    }

    fn limits(&self) -> Limits {
        let (all, local) = (Limits { runs: 8, tokens: 400_000, for_a_run: 100_000 }, self.0.choices.is_local());
        // A single run needs an end, but a small model on this computer may take its time.
        self.0.limits(if local { Limits { for_a_run: 1_000_000, ..all } } else { all })
    }

    fn local_model(&self) -> Option<LocalModel> {
        self.0.local_model()
    }
}

/// Reports what a run spent, also if it is stopped halfway.
struct Spent<'a>(&'a Meter, Arc<AtomicU64>);

impl Drop for Spent<'_> {
    fn drop(&mut self) {
        self.0.spend(self.1.load(Ordering::SeqCst));
    }
}

/// Lets a run have no more tokens than are left for today.
fn within<'a>(meter: &'a Meter, how: &mut Reviews) -> Spent<'a> {
    how.tokens = how.tokens.min(meter.left());
    Spent(meter, how.used.clone())
}

fn ended(done: Result<Done, Failed>) -> Result<(), Failure> {
    match done {
        Ok(_) => Ok(()),
        Err(e) if e.is_passing => Err(Failure::NotNow(e.why)),
        Err(e) => Err(Failure::Failed(e.why)),
    }
}

struct Review(Arc<Parts>);

impl Job for Review {
    fn name(&self) -> &str {
        "review"
    }

    fn due(&self, now: SystemTime) -> Result<Vec<Due>, String> {
        let p = &self.0;
        let all = due(&p.store, &p.home.join("agents"), AGENT, &p.reviews(), now)?;
        Ok(all.into_iter().map(|(session, since)| Due { key: session.id, since }).collect())
    }

    fn run<'a>(&'a self, key: &'a str, meter: &'a Meter) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async move {
            let (p, mut how) = (&self.0, self.0.reviews());
            let _spent = within(meter, &mut how);
            let session = p.store.get(key).map_err(|e| Failure::Failed(e.to_string()))?;
            let config = p.later(Path::new(&session.project)).map_err(Failure::Failed)?;
            ended(review(config, &p.growth, key, &how).await)
        })
    }

    fn limits(&self) -> Limits {
        self.0.limits(Limits { runs: 20, tokens: 300_000, for_a_run: 150_000 })
    }

    fn local_model(&self) -> Option<LocalModel> {
        self.0.local_model()
    }
}

struct TidyUp(Arc<Parts>);

impl Job for TidyUp {
    fn name(&self) -> &str {
        "tidy-up"
    }

    fn due(&self, now: SystemTime) -> Result<Vec<Due>, String> {
        let p = &self.0;
        let since = tidy_due(&p.store, &p.home.join("agents"), AGENT, &p.growth, &p.reviews(), now);
        Ok(since.into_iter().map(|since| Due { key: AGENT.into(), since }).collect())
    }

    fn run<'a>(&'a self, _: &'a str, meter: &'a Meter) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async move {
            let (p, mut how) = (&self.0, self.0.reviews());
            let _spent = within(meter, &mut how);
            let config = p.later(&p.home.join("workspace")).map_err(Failure::Failed)?;
            ended(tidy_up(config, &p.growth, &how).await)
        })
    }

    fn limits(&self) -> Limits {
        self.0.limits(Limits { runs: 3, tokens: 100_000, for_a_run: 60_000 })
    }

    fn local_model(&self) -> Option<LocalModel> {
        self.0.local_model()
    }
}
