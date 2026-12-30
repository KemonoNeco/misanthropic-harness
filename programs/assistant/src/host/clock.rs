//! What the assistant does by itself, and when it looks for it.

use super::{Front, Host};
use std::sync::Arc;
use std::time::Duration;

/// How often to look for reminders and tasks that are due.
pub(super) const REMINDERS: Duration = Duration::from_secs(10);
/// The same for news in open conversations, such as that a background task ended.
const NEWS: Duration = Duration::from_secs(3);
/// The same for reviews, long tasks and what came of them. Someone who writes stops a review or holds it up. With longer waits, a lively place
/// would hardly ever get to one.
const ALONE: Duration = Duration::from_secs(60);

impl<F: Front> Host<F> {
    /// Does what is due, for as long as it is polled: reminders and tasks for a time, news of background work, reviews of conversations,
    /// long tasks, and telling the owner what came of those. While the model is `off` or paused, only plain reminders and news of plugins come.
    pub async fn run(self: Arc<Self>, off: impl Fn() -> bool + Send + Sync) {
        let pause = &self.setup.pause;
        let rests = || pause.is_on() || off();
        self.goals_that_wait().await;
        let reminders = async {
            loop {
                tokio::time::sleep(REMINDERS).await;
                for task in self.remind(jiff::Timestamp::now(), rests()).await {
                    let host = self.clone();
                    tokio::spawn(async move { host.work_on(task).await });
                }
            }
        };
        let news = async {
            loop {
                tokio::time::sleep(NEWS).await;
                self.tell_unsaved().await;
                if !rests() {
                    // Each on its own, since one can wait long for the owner.
                    for thread in self.at_work() {
                        let host = self.clone();
                        tokio::spawn(async move { host.news(thread).await });
                    }
                }
            }
        };
        let alone = async {
            loop {
                tokio::time::sleep(ALONE).await;
                self.tell_of_requests();
                if !rests() {
                    // A review that only waits would run into its time limit. One that is dropped is done over later.
                    tokio::select! {
                        _ = self.upkeep() => {}
                        () = pause.begins() => {}
                    }
                }
                self.tell_owner().await;
                if !rests() {
                    self.report().await;
                }
            }
        };
        tokio::join!(reminders, news, alone);
    }
}
