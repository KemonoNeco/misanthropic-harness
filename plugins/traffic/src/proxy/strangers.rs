//! Connections that have not shown the password yet. Others on this computer can open some too, and must neither use up all open files
//! nor keep commands from getting through. So each has only a short time, and if there are too many, the oldest goes.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::time::sleep;

const WAITS: Duration = Duration::from_secs(10);
const MOST: usize = 256;
/// A program shows the password sooner than this, so nobody goes before.
const YOUNG: Duration = Duration::from_millis(500);

/// Since when each is there, and how to end it.
type All = VecDeque<(Instant, Arc<Notify>)>;

#[derive(Clone, Default)]
pub struct Strangers(Arc<Mutex<All>>);

/// The place of one connection, for as long as it is a stranger.
pub struct Place {
    all: Strangers,
    ends: Arc<Notify>,
}

impl Strangers {
    fn all(&self) -> MutexGuard<'_, All> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub async fn place(&self) -> Place {
        loop {
            let waits = {
                let mut all = self.all();
                let waits = all.front().filter(|_| all.len() >= MOST).map_or(Duration::ZERO, |(since, _)| YOUNG.saturating_sub(since.elapsed()));
                if waits.is_zero() {
                    if all.len() >= MOST {
                        all.pop_front().into_iter().for_each(|(_, oldest)| oldest.notify_one());
                    }
                    let ends = Arc::new(Notify::new());
                    all.push_back((Instant::now(), ends.clone()));
                    return Place { all: self.clone(), ends };
                }
                waits
            };
            // One that shows the password makes room at once.
            sleep(waits.min(Duration::from_millis(5))).await;
        }
    }
}

impl Place {
    /// It showed the password.
    pub fn is_known(&self) {
        self.all.all().retain(|(_, p)| !Arc::ptr_eq(p, &self.ends));
    }

    /// Waits until this connection has to go, which never comes once it is known.
    pub async fn is_over(&self) {
        tokio::select! {
            _ = self.ends.notified() => return,
            _ = sleep(WAITS) => {}
        }
        if self.all.all().iter().any(|(_, p)| Arc::ptr_eq(p, &self.ends)) {
            return;
        }
        std::future::pending().await
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.is_known();
    }
}
