//! Keeps conversations short: they are summed up after so many replies, though the model could hold more.

use misan_harness::model::Message;
use misan_harness::plugin::{Hooks, Next, Plugin, Registry};
use std::io;

/// How many replies a conversation may have before it is summed up.
pub struct Short(pub usize);

impl Plugin for Short {
    fn name(&self) -> &str {
        "short"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.hooks(Short(self.0.max(1)));
        Ok(())
    }
}

impl Hooks for Short {
    // Only at every so many replies, so that a summary that fails is not tried again with each request.
    fn sums_up(&self, next: &Next) -> bool {
        let replies = next.messages.iter().filter(|m| matches!(m, Message::Assistant(_))).count();
        replies > 0 && replies % self.0 == 0
    }
}
