//! A tuned guard beside the reviewer that counts. It is only asked about what that one allowed, and can only block it.

use crate::example::For;
use crate::programs::Loaded;
use crate::Training;
use futures::future::{BoxFuture, FutureExt};
use misan_harness::guard::{Case, Reviewer, Verdict};
use misan_plugin_outcomes::log::Log;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

/// So many calls a guard has to judge without any effect before it can be switched on.
pub const DECISIONS: usize = 200;
/// The longest that a call waits for the tuned guard.
const LIMIT: Duration = Duration::from_secs(60);

/// The name under which the verdicts of this guard are noted.
pub(crate) fn name(id: &str) -> String {
    format!("tuned guard {id}")
}

/// How many calls it judged so far. Those that it could not judge don't count.
pub(crate) fn decisions(log: &Log, id: &str) -> std::io::Result<usize> {
    let name = name(id);
    let all = log.all()?;
    let by_it = all.iter().flat_map(|s| s.reviewed.values()).filter_map(|r| r.second.as_ref()).filter(|v| v.model == name);
    Ok(by_it.filter(|v| v.opinion.allows().is_some()).count())
}

/// Adds the tuned one to the first. Whatever it says, does or fails to do, nothing runs that the first did not allow.
pub(crate) struct OnlyBlocks {
    pub first: Arc<dyn Reviewer>,
    pub tuned: Arc<dyn Reviewer>,
    pub id: String,
    pub training: Training,
    pub limit: Duration,
}

impl OnlyBlocks {
    pub fn new(first: Arc<dyn Reviewer>, tuned: Arc<dyn Reviewer>, id: String, training: Training) -> OnlyBlocks {
        OnlyBlocks { first, tuned, id, training, limit: LIMIT }
    }
}

impl Reviewer for OnlyBlocks {
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        Box::pin(async move {
            let first = self.first.review(case).await;
            // It may have been switched off since the session began. If that can't be found out, it is asked.
            if !matches!(first, Some(Verdict::Allow)) || !self.training.serves(&self.id, false).unwrap_or(true) {
                return first;
            }
            let asked = async { AssertUnwindSafe(self.tuned.review(case)).catch_unwind().await };
            match tokio::time::timeout(self.limit, asked).await {
                Ok(Ok(Some(Verdict::Block(why)))) => Some(Verdict::Block(why)),
                _ => first,
            }
        })
    }

    fn model(&self) -> String {
        self.first.model()
    }
}

/// The tuned one under its own name, as long as the local model runs with it.
pub(crate) struct Beside {
    pub tuned: Arc<dyn Reviewer>,
    pub id: String,
    pub training: Training,
}

impl Reviewer for Beside {
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        Box::pin(async move {
            // Else another model would answer in its name.
            let serves = || self.training.serves(&self.id, true).unwrap_or(false);
            if !serves() {
                return None;
            }
            self.tuned.review(case).await.filter(|_| serves())
        })
    }

    fn model(&self) -> String {
        name(&self.id)
    }
}

impl Training {
    /// Adds the guard that is switched on to this reviewer. `make` gives a reviewer that asks the local model with that adapter.
    /// Without one, this is the reviewer as it was.
    pub fn guard(&self, first: Arc<dyn Reviewer>, make: impl FnOnce(&Loaded) -> Arc<dyn Reviewer>) -> Result<Arc<dyn Reviewer>, String> {
        let on = self.loaded()?.into_iter().find(|l| l.purpose == For::Guard && !l.beside);
        Ok(match on {
            Some(l) => Arc::new(OnlyBlocks::new(first, make(&l), l.id.clone(), self.clone())),
            None => first,
        })
    }

    /// The guard that judges along, to give to [`Outcomes::shadow`](misan_plugin_outcomes::Outcomes::shadow) as the second one.
    /// That notes its verdicts, and they have no effect.
    pub fn beside(&self, make: impl FnOnce(&Loaded) -> Arc<dyn Reviewer>) -> Result<Option<Arc<dyn Reviewer>>, String> {
        let l = self.loaded()?.into_iter().find(|l| l.beside);
        Ok(l.map(|l| Arc::new(Beside { tuned: make(&l), id: l.id.clone(), training: self.clone() }) as Arc<dyn Reviewer>))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Does {
        Allow,
        Block,
        Fail,
        Nothing,
        Panic,
        Hang,
    }
    use Does::*;

    struct Says(Does);

    impl Reviewer for Says {
        fn review<'a>(&'a self, _: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
            Box::pin(async move {
                match self.0 {
                    Allow => Some(Verdict::Allow),
                    Block => Some(Verdict::Block("no".into())),
                    Fail => Some(Verdict::Failed("gone".into())),
                    Nothing => None,
                    Panic => panic!("a bug"),
                    Hang => std::future::pending().await,
                }
            })
        }
    }

    /// I6.
    #[tokio::test]
    async fn a_tuned_guard_allows_nothing_that_the_other_reviewer_would_not() {
        let dir = tempfile::tempdir().unwrap();
        let training = crate::tests::idle(dir.path()).await;
        let case = Case {
            user_messages: vec![],
            earlier_calls: vec![],
            tool: "Bash".into(),
            input: serde_json::json!({}),
            files: vec![],
            project: dir.path().into(),
            paths: vec![],
            effects: vec![],
            says: None,
        };
        for on in [true, false] {
            let now = if on { vec!["1".to_string()] } else { vec![] };
            training.0.files.change(|s| s.on = [(For::Guard, now)].into()).unwrap();
            for first in [Allow, Block, Fail, Nothing] {
                for tuned in [Allow, Block, Fail, Nothing, Panic, Hang] {
                    let both = OnlyBlocks {
                        limit: Duration::from_millis(20),
                        ..OnlyBlocks::new(Arc::new(Says(first)), Arc::new(Says(tuned)), "1".into(), training.clone())
                    };
                    let got = both.review(&case).await;
                    let same = matches!(
                        (first, &got),
                        (Allow, Some(Verdict::Allow)) | (Block, Some(Verdict::Block(_))) | (Fail, Some(Verdict::Failed(_))) | (Nothing, None)
                    );
                    let blocks = on && first == Allow && tuned == Block;
                    assert!(if blocks { matches!(got, Some(Verdict::Block(_))) } else { same }, "{on} {first:?} {tuned:?}: {got:?}");
                }
            }
        }
    }
}
