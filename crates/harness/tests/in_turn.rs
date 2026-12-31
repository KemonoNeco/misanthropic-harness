//! Two judges, of which the second one gets what the first is unsure about.

mod common;
#[path = "common/stores.rs"]
mod stores;
#[path = "common/history.rs"]
mod history;
use futures::future::BoxFuture;
use history::*;
use misan_harness::decisions::{Decider, Outcome};
use misan_harness::guard::{Answer, Case, Reviewer, Verdict};
use misan_harness::review::InTurn;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::Arc;

struct Says(&'static str, Option<Verdict>, AtomicU32);

impl Reviewer for Says {
    fn review<'a>(&'a self, _: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        self.2.fetch_add(1, Relaxed);
        let verdict = match &self.1 {
            Some(Verdict::Allow) => Some(Verdict::Allow),
            Some(Verdict::Block(why)) => Some(Verdict::Block(why.clone())),
            Some(Verdict::Ask(why)) => Some(Verdict::Ask(why.clone())),
            Some(Verdict::Failed(why)) => Some(Verdict::Failed(why.clone())),
            None => None,
        };
        Box::pin(async { verdict })
    }
    fn model(&self) -> String {
        self.0.into()
    }
}

/// Each line: what the two say, whether the second one is asked, whether the user is and what they read, and who is in the history.
#[tokio::test]
async fn the_second_one_gets_only_what_the_first_is_unsure_about_and_the_user_the_rest() {
    use Decider::{Model, Person};
    use Outcome::{Allowed, NoVerdict, PassedOn, Refused};
    let ask = || Some(Verdict::Ask("what is it?".into()));
    let away = || Some(Verdict::Failed("it is away".into()));
    let block = || Some(Verdict::Block("it deletes".into()));
    let by_user = (Person, Refused, "user");
    let all: Vec<(_, _, bool, Option<&str>, Vec<(Decider, Outcome, &str)>)> = vec![
        (Some(Verdict::Allow), block(), false, None, vec![(Model, Allowed, "small")]),
        (block(), Some(Verdict::Allow), false, None, vec![(Model, Refused, "small")]),
        (ask(), Some(Verdict::Allow), true, None, vec![(Model, PassedOn, "small"), (Model, Allowed, "large")]),
        (None, Some(Verdict::Allow), true, None, vec![(Model, NoVerdict, "small"), (Model, Allowed, "large")]),
        (away(), block(), true, Some("large is against it: it deletes"), vec![(Model, NoVerdict, "small"), (Model, PassedOn, "large"), by_user]),
        (ask(), ask(), true, Some("what is it?"), vec![(Model, PassedOn, "small"), (Model, PassedOn, "large"), by_user]),
        // The user still hears what the first one saw in it.
        (ask(), away(), true, Some("what is it? (large could not judge it: it is away)"), vec![(Model, NoVerdict, "large"), (Model, PassedOn, "small"), by_user]),
        (None, None, true, Some(""), vec![(Model, NoVerdict, "small"), (Model, NoVerdict, "large"), by_user]),
    ];
    for (n, (first, then, goes_on, asked, right)) in all.into_iter().enumerate() {
        let p = place();
        p.user.will(Answer::No);
        let (first, then) = (Arc::new(Says("small", first, AtomicU32::new(0))), Arc::new(Says("large", then, AtomicU32::new(0))));
        drop(p.does(vec![bash("echo a")], |c| c.reviewer = Some(Arc::new(InTurn::new(first, then.clone())))).await);
        assert_eq!(then.2.load(Relaxed), u32::from(goes_on), "{n}");
        let questions = p.user.asked.lock().unwrap();
        assert_eq!(questions.len(), usize::from(asked.is_some()), "{n}");
        if let Some(why) = asked {
            assert!(questions[0].says.as_deref().unwrap_or_default().contains(why), "{n}: {:?}", questions[0].says);
        }
        let all = p.all();
        let who: Vec<_> = all.iter().map(|d| (d.decider, d.decided, d.who.as_str())).collect();
        assert_eq!(who, right, "{n}");
        assert!(all.iter().all(|d| d.call == all[0].call), "all are of one call");
    }
}
