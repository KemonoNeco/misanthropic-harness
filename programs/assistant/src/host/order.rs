//! The order of the messages in each thread. A place is taken as soon as a message arrives, before anything is awaited, and nobody waits for one
//! in order to reach an agent that is at work.

use super::lock;
use misan_harness::steer::{Steer, When};
use misan_harness::tools::jobs::Notices;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// The messages of all threads that no agent has heard yet.
#[derive(Default)]
pub(super) struct Lines {
    all: Mutex<Vec<Waits>>,
    next: AtomicU64,
    changed: Notify,
}

struct Waits {
    number: u64,
    thread: u64,
    by_owner: bool,
    /// Its turn has begun, and what came with it is still loading.
    loads: bool,
    /// What the owner wrote after it, and whether an agent at work got that already. It has to stay the newest word.
    later: Vec<(String, bool)>,
}

/// The place of a message, from [`Host::line_up`](super::Host::line_up). It is given up once this is dropped.
pub struct Place {
    lines: Arc<Lines>,
    number: u64,
}

impl Drop for Place {
    fn drop(&mut self) {
        lock(&self.lines.all).retain(|w| w.number != self.number);
        self.lines.changed.notify_waiters();
    }
}

/// How often whoever waits looks by themselves.
const LOOK: Duration = Duration::from_millis(500);

/// The way to the agent of a thread.
pub(super) enum Reach {
    Works(Steer),
    Idle,
    /// Its conversation is just being opened.
    Opens,
}

/// What became of a message that is to reach an agent at work.
enum Went {
    There,
    /// No agent works there.
    Idle,
    /// One before it is about to begin a turn.
    Soon,
}

impl Lines {
    pub fn line_up(self: &Arc<Lines>, thread: u64, by_owner: bool) -> Place {
        // The number under the lock, so that nobody sees a higher one first.
        let mut all = lock(&self.all);
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        all.push(Waits { number, thread, by_owner, loads: false, later: vec![] });
        Place { lines: self.clone(), number }
    }

    /// Does this while nothing is handed over to any agent.
    pub fn alone<T>(&self, work: impl FnOnce() -> T) -> T {
        let _all = lock(&self.all);
        work()
    }

    /// Hands over what the owner wrote. `to` gives the way to the agent if it is at work.
    fn hand_over(&self, place: &Place, text: &str, to: impl FnOnce() -> Reach) -> Went {
        let mut all = lock(&self.all);
        let Some(thread) = all.iter().find(|w| w.number == place.number).map(|w| w.thread) else { return Went::Idle };
        let is_before = |w: &Waits| w.thread == thread && w.number < place.number;
        let steer = match to() {
            Reach::Works(steer) => steer,
            Reach::Idle if !all.iter().any(is_before) => return Went::Idle,
            _ => return Went::Soon,
        };
        // Before one whose files load, it would be the older word.
        let loads = all.iter().any(|w| is_before(w) && w.by_owner && w.loads);
        for (n, w) in all.iter_mut().filter(|w| is_before(w) && w.by_owner).enumerate() {
            // Behind the first of several, it is told for the first time.
            w.later.push((text.into(), !loads || n > 0));
        }
        if !loads {
            steer.say(When::Now, text);
        }
        Went::There
    }

    /// The same, but waits while one before it is about to begin a turn, which can then take it.
    pub async fn reach(&self, place: &Place, text: &str, to: impl Fn() -> Reach) -> bool {
        loop {
            let mut changed = std::pin::pin!(self.changed.notified());
            // From here on, no change is missed.
            changed.as_mut().enable();
            match self.hand_over(place, text, &to) {
                Went::There => return true,
                Went::Idle => return false,
                // Also without a sign, since a conversation that is opened by something else gives none.
                Went::Soon => drop(tokio::time::timeout(LOOK, changed).await),
            }
        }
    }
}

impl Place {
    /// Waits until all that came before it in this thread had their turn or are gone.
    pub async fn is_first(&self) {
        loop {
            let mut changed = std::pin::pin!(self.lines.changed.notified());
            changed.as_mut().enable();
            {
                let all = lock(&self.lines.all);
                let Some(me) = all.iter().find(|w| w.number == self.number) else { return };
                if !all.iter().any(|w| w.thread == me.thread && w.number < me.number) {
                    return;
                }
            }
            changed.await;
        }
    }

    /// Its turn began, and it only waits for what came with it.
    pub fn loads(&self) {
        lock(&self.lines.all).iter_mut().filter(|w| w.number == self.number).for_each(|w| w.loads = true);
        self.lines.changed.notify_waiters();
    }

    /// What the owner wrote after it up to now, for `use_it`, before anything can be added.
    pub fn later(&self, use_it: impl FnOnce(Vec<&str>)) {
        let all = lock(&self.lines.all);
        use_it(all.iter().filter(|w| w.number == self.number).flat_map(|w| &w.later).map(|(t, _)| t.as_str()).collect());
    }

    /// It is never heard. Gives what the owner wrote after it, in one step with giving up the place, so that nothing gets lost
    /// in between.
    pub fn given_up(self, use_it: impl FnOnce(Vec<String>)) {
        let mut all = lock(&self.lines.all);
        let at = all.iter().position(|w| w.number == self.number);
        use_it(at.map(|at| all.remove(at).later.into_iter().map(|(t, _)| t).collect()).unwrap_or_default());
    }

    /// The agent heard it, so what the owner wrote after it follows.
    pub fn heard(self, steer: &Steer, others: &Notices) {
        let mut all = lock(&self.lines.all);
        let Some(at) = all.iter().position(|w| w.number == self.number) else { return };
        let later = all.remove(at).later;
        if later.iter().any(|(_, again)| *again) {
            others.send("Your owner wrote what follows after this message. You can have heard it before, while you were at work, and it still counts.");
        }
        for (text, _) in later {
            steer.say(When::Now, &text);
        }
    }
}
