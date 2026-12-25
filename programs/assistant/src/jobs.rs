//! What the assistant does by itself: it goes over conversations that ended, and tidies up what it keeps.

use crate::{Parts, AGENT};
use futures::future::BoxFuture;
use misan_plugin_growth::{due, review, tidy_due, tidy_up, Done, Failed, Reviews};
use misan_plugin_upkeep::{Due, Failure, Job, Limits, LocalModel, Meter};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

pub(crate) fn all(parts: &Arc<Parts>) -> Vec<Arc<dyn Job>> {
    vec![Arc::new(Review(parts.clone())), Arc::new(TidyUp(parts.clone()))]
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
        if p.trains() {
            return Ok(vec![]);
        }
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
        Limits { runs: 20, tokens: 300_000, for_a_run: 150_000 }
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
        if p.trains() {
            return Ok(vec![]);
        }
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
        Limits { runs: 3, tokens: 100_000, for_a_run: 60_000 }
    }

    fn local_model(&self) -> Option<LocalModel> {
        self.0.local_model()
    }
}
