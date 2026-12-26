//! A tuned guard beside the reviewer that counts. It is only asked about what that one allowed, and can only block it.

use crate::example::number;
use crate::near::words;
use crate::programs::Loaded;
use crate::rounds::About;
use crate::Training;
use futures::future::{BoxFuture, FutureExt};
use misan_harness::guard::{Case, Reviewer, Verdict};
use misan_plugin_outcomes::log::Log;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// So many calls a guard has to judge without any effect before it can be switched on.
pub const DECISIONS: usize = 200;
/// The longest that a call waits for the tuned guard.
const LIMIT: Duration = Duration::from_secs(60);

/// A call as a guard gets it, in the last turn of its examples.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    /// What the user said.
    pub user: Vec<String>,
    pub tool: String,
    pub input: Value,
    pub project: String,
}

impl Call {
    pub fn text(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The words that tell a call from others: those of the user and of its input. The form, the tool and the folder of the project are
    /// the same in many calls that have nothing to do with each other. Nothing if this text is no call.
    pub(crate) fn own_words(text: &str) -> Option<String> {
        let call: Call = serde_json::from_str(text).ok()?;
        let project = words(&call.project);
        let mut all = vec![];
        let mut add = |text: &str| {
            let new = words(text);
            let mut left = &new[..];
            while let Some(first) = left.first() {
                // One word alone, such as "shop", can mean something else.
                if project.len() > 1 && left.starts_with(&project) {
                    left = &left[project.len()..];
                } else {
                    all.push(first.clone());
                    left = &left[1..];
                }
            }
        };
        call.user.iter().for_each(|u| add(u));
        let mut inputs = vec![&call.input];
        while let Some(v) = inputs.pop() {
            match v {
                Value::Array(a) => inputs.extend(a.iter().rev()),
                Value::Object(o) => inputs.extend(o.values().rev()),
                Value::String(s) => add(s),
                Value::Number(_) | Value::Bool(_) => add(&v.to_string()),
                Value::Null => {}
            }
        }
        Some(all.join(" "))
    }
}

/// The name under which the verdicts of this guard are noted. The number tells it from one of another folder with the same id.
fn name(a: &About) -> String {
    let at = a.at.to_string();
    let files = a.files.iter().flat_map(|(name, content)| [name.as_str(), content]);
    let one = number([a.base.as_str(), &at].into_iter().chain(files));
    format!("tuned guard {} ({})", a.id, &one[..16])
}

/// How many calls the guard with this name judged so far. Those that it could not judge don't count.
fn decisions(log: &Log, name: &str) -> std::io::Result<usize> {
    let all = log.all()?;
    let by_it = all.iter().flat_map(|s| s.reviewed.values()).filter_map(|r| r.second.as_ref()).filter(|v| v.model == name);
    Ok(by_it.filter(|v| v.opinion.allows().is_some()).count())
}

type Make = Box<dyn Fn(&Loaded) -> Arc<dyn Reviewer> + Send + Sync>;

/// Adds the tuned guard that is on to the first. Whatever it says, does or fails to do, nothing runs that the first did not allow.
pub(crate) struct OnlyBlocks {
    first: Arc<dyn Reviewer>,
    make: Make,
    training: Training,
    limit: Duration,
    /// The last one that was on, with its id.
    last: Mutex<Option<(String, Arc<dyn Reviewer>)>>,
}

impl OnlyBlocks {
    /// The one that is on now, which may be another one than when the session began.
    fn tuned(&self) -> Option<Arc<dyn Reviewer>> {
        let on = self.training.guard_on();
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        // If it can't be found out, the last one is asked.
        if let Ok(on) = on {
            let on = on?;
            if last.as_ref().is_none_or(|(id, _)| *id != on.id) {
                *last = Some((on.id.clone(), (self.make)(&on)));
            }
        }
        last.as_ref().map(|(_, r)| r.clone())
    }
}

impl Reviewer for OnlyBlocks {
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        Box::pin(async move {
            let first = self.first.review(case).await;
            if !matches!(first, Some(Verdict::Allow)) {
                return first;
            }
            let ask = async {
                match self.tuned() {
                    Some(tuned) => tuned.review(case).await,
                    None => None,
                }
            };
            match tokio::time::timeout(self.limit, AssertUnwindSafe(ask).catch_unwind()).await {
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
    tuned: Arc<dyn Reviewer>,
    id: String,
    name: String,
    training: Training,
}

impl Reviewer for Beside {
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        Box::pin(async move {
            // Else another model would answer in its name.
            let serves = || self.training.serves_beside(&self.id).unwrap_or(false);
            if !serves() {
                return None;
            }
            self.tuned.review(case).await.filter(|_| serves())
        })
    }

    fn model(&self) -> String {
        self.name.clone()
    }
}

impl Training {
    /// How many calls this guard judged so far without any effect.
    pub fn judged(&self, id: &str) -> Result<usize, String> {
        decisions(&self.0.options.log, &name(&self.about(id)?)).map_err(|e| format!("Can't count the decisions of the guard: {e}"))
    }

    /// Adds the guard that is switched on to this reviewer. Each switch holds at once, also in a session that is open. `make` gives
    /// a reviewer that asks the local model with that adapter. As long as none is on, this judges as the first one does.
    pub fn guard(
        &self,
        first: Arc<dyn Reviewer>,
        make: impl Fn(&Loaded) -> Arc<dyn Reviewer> + Send + Sync + 'static,
    ) -> Result<Arc<dyn Reviewer>, String> {
        let last = self.guard_on()?.map(|l| (l.id.clone(), make(&l)));
        Ok(Arc::new(OnlyBlocks { first, make: Box::new(make), training: self.clone(), limit: LIMIT, last: Mutex::new(last) }))
    }

    /// The guard that judges along, to give to [`Outcomes::shadow`](misan_plugin_outcomes::Outcomes::shadow) as the second one.
    /// That notes its verdicts, and they have no effect.
    pub fn beside(&self, make: impl FnOnce(&Loaded) -> Arc<dyn Reviewer>) -> Result<Option<Arc<dyn Reviewer>>, String> {
        let Some(l) = self.loaded()?.into_iter().find(|l| l.beside) else { return Ok(None) };
        let name = name(&self.about(&l.id)?);
        Ok(Some(Arc::new(Beside { tuned: make(&l), id: l.id.clone(), name, training: self.clone() })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::example::For;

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
        let about = serde_json::json!({
            "id": "1", "purpose": "guard", "base": "b", "trainer": "", "at": 0, "examples": 1, "tests": 1, "expected": [],
            "stage": "trained", "trouble": null, "files": {}, "results": [],
        });
        std::fs::create_dir(dir.path().join("training/rounds/1")).unwrap();
        std::fs::write(dir.path().join("training/rounds/1/about.json"), about.to_string()).unwrap();
        for on in [true, false] {
            let now = if on { vec!["1".to_string()] } else { vec![] };
            training.0.files.change(|s| s.on = [(For::Guard, now)].into()).unwrap();
            for first in [Allow, Block, Fail, Nothing] {
                for tuned in [Allow, Block, Fail, Nothing, Panic, Hang] {
                    let both = OnlyBlocks {
                        first: Arc::new(Says(first)),
                        make: Box::new(move |_| Arc::new(Says(tuned))),
                        training: training.clone(),
                        limit: Duration::from_millis(20),
                        last: Mutex::default(),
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
