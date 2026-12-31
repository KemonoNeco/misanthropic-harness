//! Where a conversation takes place, for an agent that many places share, such as a window, a chat with its user and a channel that others
//! read too. What it saves carries the label of the place where it learned it. In a place that others can read, it recalls only what it
//! learned there, unless its user asks for the rest.
//!
//! A label is a name with colons, from the outer place to the inner one, such as `window`, `discord:dm:5` or `discord:server:7:5` for
//! what the person 5 said in the server 7. The harness knows none of these names: the program gives them.

pub use crate::memory::bring as bring_memories;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Stands for the label of what has none, such as what was saved before there were any. It counts as learned in private.
pub const BEFORE: &str = "before";
/// Under this key a session keeps the labels of what it was told from other places.
pub(crate) const KEY: &str = "recalled";
/// Results that hold something of other places begin with this. Searches find none of their text.
const HEAD: &str = "From other places, since your user asked. Others may read what you write here, so tell only what answers that.";

/// Where a session takes place. Without one, nothing gets a label and everything is recalled.
#[derive(Clone)]
pub struct Place {
    at: String,
    is_shared: bool,
    by: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    asks: Arc<dyn Fn() -> bool + Send + Sync>,
    /// The labels of what was recalled here from elsewhere. Whatever is saved after that may hold some of it.
    recalled: Arc<Mutex<BTreeSet<String>>>,
}

/// A label without what would end it or begin another.
fn clean(label: &str) -> String {
    label.chars().filter(|c| !c.is_control() && !matches!(c, ',' | '"' | ' ')).take(200).collect()
}

impl Place {
    /// One that only the user reads. Everything is recalled there.
    pub fn private(label: &str) -> Place {
        Place { at: clean(label), is_shared: false, by: Arc::new(|| None), asks: Arc::new(|| true), recalled: Arc::default() }
    }

    /// One that others can read. `by` gives who speaks now, which ends the label of what is saved. `asks` says whether it is the user of the
    /// agent who asks for what it does now, in words of their own.
    pub fn shared(
        label: &str,
        by: impl Fn() -> Option<String> + Send + Sync + 'static,
        asks: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Place {
        Place { at: clean(label), is_shared: true, by: Arc::new(by), asks: Arc::new(asks), recalled: Arc::default() }
    }

    /// The label, without who speaks.
    pub fn label(&self) -> &str {
        &self.at
    }

    /// Whether others can read what is said here, so that only what was learned here is recalled unasked.
    pub fn is_shared(&self) -> bool {
        self.is_shared
    }

    fn recalled(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.recalled.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The labels for what is saved now: that of the place with who speaks, and those of what was recalled here from elsewhere.
    pub fn labels(&self) -> Vec<String> {
        let by = (self.by)().map(|b| clean(&b)).filter(|b| !b.is_empty());
        let own = by.map_or_else(|| self.at.clone(), |b| format!("{}:{b}", self.at));
        std::iter::once(own).chain(self.recalled().iter().cloned()).collect()
    }

    /// Whether something with these labels is recalled here unasked. All of them have to be of this place.
    pub fn is_open(&self, labels: &[String]) -> bool {
        let here = |l: &String| l.strip_prefix(&self.at).is_some_and(|rest| rest.is_empty() || rest.starts_with(':'));
        !self.is_shared || (!labels.is_empty() && labels.iter().all(here))
    }

    /// Whether the rest may be looked at now. The error is for the model.
    pub fn may_look_elsewhere(&self) -> Result<(), String> {
        if !self.is_shared || (self.asks)() {
            return Ok(());
        }
        Err("Others can read this conversation, so what you learned elsewhere is only for when your user asks for it here themselves.".into())
    }

    /// Notes that these labels stand for what the agent is told now, and marks the text if it is from elsewhere.
    pub fn tells(&self, labels: &[String], text: String) -> String {
        if self.is_open(labels) {
            return text;
        }
        self.has_recalled(labels.iter().cloned().chain(labels.is_empty().then(|| BEFORE.to_string())).filter(|l| !self.is_open(std::slice::from_ref(l))));
        if is_told(&text) { text } else { format!("{HEAD}\n\n{text}") }
    }

    /// Takes over what a saved session was told.
    pub(crate) fn has_recalled(&self, labels: impl IntoIterator<Item = String>) {
        self.recalled().extend(labels);
    }

    pub(crate) fn was_told(&self) -> Vec<String> {
        self.recalled().iter().cloned().collect()
    }
}

/// Whether a result holds something from other places.
pub(crate) fn is_told(text: &str) -> bool {
    text.starts_with(HEAD)
}

/// The labels in a line of a file.
pub fn labels_in(line: &str) -> Vec<String> {
    line.split(',').map(clean).filter(|l| !l.is_empty()).collect()
}

/// These labels and more, each once.
pub fn with_labels(mut labels: Vec<String>, more: impl IntoIterator<Item = String>) -> Vec<String> {
    more.into_iter().for_each(|l| if !labels.contains(&l) { labels.push(l) });
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(line: &str) -> Vec<String> {
        labels_in(line)
    }

    #[test]
    fn a_shared_place_is_open_for_what_was_learned_there_alone() {
        let server = Place::shared("discord:server:7", || Some("5".into()), || false);
        for open in ["discord:server:7", "discord:server:7:5", "discord:server:7:9, discord:server:7"] {
            assert!(server.is_open(&all(open)), "{open}");
        }
        for closed in ["", "before", "window", "discord:dm:5", "discord:server:77", "discord:server:77:5", "discord:server", "discord:server:7:5, discord:dm:5"] {
            assert!(!server.is_open(&all(closed)), "{closed}");
        }
        assert!(server.may_look_elsewhere().is_err());
        let window = Place::private("window");
        assert!(window.is_open(&all("discord:dm:5")) && window.is_open(&[]) && window.may_look_elsewhere().is_ok());
    }

    #[test]
    fn what_was_recalled_from_elsewhere_labels_all_that_is_saved_after_it() {
        let server = Place::shared("s:7", || Some("5, window".into()), || true);
        assert_eq!(server.labels(), ["s:7:5window"], "who speaks can't add a label");
        assert_eq!(server.tells(&all("s:7:2"), "a".into()), "a");
        assert_eq!(server.labels().len(), 1);
        let told = server.tells(&all("s:7:2, dm:5"), "b".into());
        assert!(is_told(&told) && told.ends_with("\n\nb"), "{told}");
        assert!(is_told(&server.tells(&[], "c".into())));
        assert_eq!(server.labels(), ["s:7:5window", "before", "dm:5"]);
        assert!(!server.is_open(&server.labels()), "so it is not recalled here unasked");
        assert_eq!(with_labels(all("a,b"), all("b,c")), ["a", "b", "c"]);
    }
}
