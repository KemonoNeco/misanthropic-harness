//! A reviewer around the one that counts. It passes that one's verdict on as it is, and then lets a second one judge the
//! same call in the background, so that the two can be compared. The second changes nothing, whatever it says or does.

use crate::back::{beside, within};
use crate::log::{now, Opinion, Reviewed, Verdict};
use crate::worker::Event;
use crate::{At, Inner};
use futures::future::BoxFuture;
use misan_harness::guard::{self, Case, Reviewer};
use misan_harness::model::Asker;
use misan_harness::seen::chosen;
use misan_harness::settings::display;
use misan_harness::tools::cut;
use serde_json::Value;
use std::hash::{BuildHasher, RandomState};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// A reviewer that has no effect on the session.
pub(crate) struct Beside {
    reviewer: Arc<dyn Reviewer>,
    /// Asked for once in advance, so that the agent never waits for it.
    name: String,
    away: bool,
}

impl Beside {
    pub fn new(reviewer: Arc<dyn Reviewer>, at: At) -> Beside {
        Beside { name: name(&reviewer).unwrap_or_default(), reviewer, away: at == At::Away }
    }
}

/// Nothing if there is a bug in it.
fn name(of: &Arc<dyn Reviewer>) -> Option<String> {
    std::panic::catch_unwind(AssertUnwindSafe(|| of.model())).ok()
}

pub(crate) struct Shadow {
    pub first: Arc<dyn Reviewer>,
    pub second: Option<Beside>,
    pub to: Arc<Inner>,
    pub busy: Arc<AtomicUsize>,
}

/// Bytes of each text in the arguments of a call that are kept.
const TEXT: usize = 2_000;

/// The arguments as JSON, with long texts cut.
pub(crate) fn shorten(v: &Value) -> String {
    fn short(v: &Value) -> Value {
        match v {
            Value::String(s) if s.len() > TEXT => {
                let start = cut(s, TEXT);
                format!("{start}\n[{} bytes were left out here]", s.len() - start.len()).into()
            }
            Value::Array(a) => a.iter().map(short).collect(),
            Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), short(v))).collect::<serde_json::Map<_, _>>().into(),
            v => v.clone(),
        }
    }
    short(v).to_string()
}

fn opinion(v: Option<guard::Verdict>) -> Opinion {
    match v {
        Some(guard::Verdict::Allow) => Opinion::Allow,
        Some(guard::Verdict::Block(why)) => Opinion::Block(why),
        Some(guard::Verdict::Ask(why)) => Opinion::Ask(why),
        Some(guard::Verdict::Failed(why)) => Opinion::Failed(why),
        None => Opinion::Unclear,
    }
}

/// A place among those that may work at once. It is free again when this goes, also after a panic.
struct Place(Arc<AtomicUsize>);

impl Place {
    fn take(busy: &Arc<AtomicUsize>, most: usize) -> Option<Place> {
        let one_more = |n: usize| (n < most).then_some(n + 1);
        busy.try_update(Ordering::AcqRel, Ordering::Acquire, one_more).ok().map(|_| Place(busy.clone()))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// `asker` keeps and counts what this takes where the session does that, and holds it to the session's switch for local models only.
fn judge(by: &Arc<dyn Reviewer>, case: &Case, limit: Duration, asker: Asker) -> Opinion {
    match within(limit * by.looks(case), asker.asks(by.review(case))) {
        Ok(v) => opinion(v),
        Err(why) => Opinion::Failed(why),
    }
}

impl Shadow {
    /// Starts what happens beside the session. This only looks and hands over.
    fn also(&self, case: &Case, first: &Option<guard::Verdict>, by: Option<String>) {
        let o = &self.to.options;
        let allowed = matches!(first, Some(guard::Verdict::Allow));
        let sampled = allowed && chosen(o.spot_share);
        let may = |b: &&Beside| !b.away || o.cleared.holds(&case.project);
        let second = self.second.as_ref().filter(may);
        let spot = o.spot.as_ref().filter(may).filter(|_| sampled);
        if second.is_none() && !sampled {
            return;
        }
        let place = Place::take(&self.busy, o.at_once);
        let waits = if place.is_some() { Opinion::Asked } else { Opinion::TooMany };
        let asked = |b: &Beside| Verdict { model: b.name.clone(), opinion: waits.clone() };
        let r = Reviewed {
            id: format!("{:016x}", RandomState::new().hash_one(now())),
            at: now(),
            project: display(&case.project),
            tool: case.tool.clone(),
            input: String::new(),
            says: case.says.clone(),
            first: Verdict { model: by.unwrap_or_else(|| self.first.model()), opinion: opinion(first.clone()) },
            second: second.map(asked),
            spot: spot.map(asked),
            sampled,
        };
        let input = Arc::new(case.input.clone());
        self.to.tell(|| Event::Reviewed(Box::new(r.clone()), input.clone()));
        let Some(place) = place.filter(|_| second.is_some() || spot.is_some()) else { return };
        let (second, spot) = (second.map(|b| b.reviewer.clone()), spot.map(|b| b.reviewer.clone()));
        let (case, limit, to) = (case.clone(), o.review_limit, Arc::downgrade(&self.to));
        // Taken here, since the thread beside does not belong to the session.
        let askers = (Asker::beside("second reviewer"), Asker::beside("spot check"));
        beside(move || {
            let _place = place;
            finish((r, input), &case, (second, spot), askers, limit, &to);
        });
    }
}

type Two = (Option<Arc<dyn Reviewer>>, Option<Arc<dyn Reviewer>>);

/// Asks the others and writes down what they said. It holds the plugin only weakly, so that one that hangs does not keep it.
fn finish(
    (mut r, input): (Reviewed, Arc<Value>), case: &Case, (second, spot): Two, askers: (Asker, Asker), limit: Duration, to: &Weak<Inner>,
) {
    let ask = |by: Option<Arc<dyn Reviewer>>, v: &mut Option<Verdict>, asker| {
        if let (Some(by), Some(v)) = (by, v) {
            v.opinion = judge(&by, case, limit, asker);
            // Another model may have stepped in.
            v.model = name(&by).unwrap_or(std::mem::take(&mut v.model));
        }
    };
    ask(second, &mut r.second, askers.0);
    ask(spot, &mut r.spot, askers.1);
    if let Some(to) = to.upgrade() {
        to.tell(|| Event::Reviewed(Box::new(r), input));
    }
}

impl Reviewer for Shadow {
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<guard::Verdict>> {
        Box::pin(async move {
            // Of two that judge in turn, it is the one that had the last word. The history of decisions still has to hear of it.
            let (verdict, by) = guard::who_decided(self.first.review(case)).await;
            if let Some((decider, who)) = &by {
                guard::decided_by(*decider, who);
            }
            self.also(case, &verdict, by.map(|(_, who)| who));
            verdict
        })
    }

    fn model(&self) -> String {
        self.first.model()
    }
}
