//! Shows how a program lets two reviewers decide, and how it finds in the record which of their blocks the user took back.

use futures::future::BoxFuture;
use misan_harness::guard::{Case, Reviewer, Verdict};
use misan_harness::record::{By, Decided, Entry};
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::sync::Arc;

/// Lets a call run only if both have nothing against it. Put it into `Config::reviewer`.
pub struct Both {
    pub first: Arc<dyn Reviewer>,
    /// Only asked about what the first one allows, so it can't allow more than that one.
    pub second: Arc<dyn Reviewer>,
}

impl Reviewer for Both {
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        Box::pin(async move {
            match self.first.review(case).await {
                Some(Verdict::Allow) => self.second.review(case).await,
                // A block, or no verdict or one that leaves it to the user, who is asked then.
                other => other,
            }
        })
    }

    fn model(&self) -> String {
        format!("{} and {}", self.first.model(), self.second.model())
    }
}

/// The calls in this folder of records that the reviewer blocked and the user then allowed, each with the reason for the block. If
/// there are many, the reviewer is too strict.
pub fn overruled(record: &Path) -> io::Result<Vec<(String, String)>> {
    let mut found = vec![];
    for file in std::fs::read_dir(record)? {
        // Each session has a file of its own.
        let mut blocked = vec![];
        for line in BufReader::new(std::fs::File::open(file?.path())?).split(b'\n') {
            let Ok(Entry::Decision { by, decided, name, input, call, said, .. }) = serde_json::from_slice(&line?) else { continue };
            match (by, decided) {
                (By::Reviewer, Decided::Blocked) => blocked.push((call, said.unwrap_or_default())),
                (By::User, Decided::Allowed) => {
                    // The same call has the same number.
                    if let Some((_, why)) = blocked.iter().rev().find(|(c, _)| *c == call) {
                        found.push((format!("{name} {input}"), why.clone()));
                        blocked.retain(|(c, _)| *c != call);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(found)
}
