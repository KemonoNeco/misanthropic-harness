//! Connections that have not shown the password yet. Others on this computer can open some too, and must neither use up all open files
//! nor keep commands from getting through. So each has only a short time, and if there are too many, the oldest goes.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::time::sleep;

const WAITS: Duration = Duration::from_secs(10);
const MOST: usize = 256;
/// A program shows the password sooner than this, so nobody goes before, as long as there is time to wait for it.
const YOUNG: Duration = Duration::from_millis(500);
/// How long the door may be held shut for that in all, and which part of the time that goes by it gets back. A build that starts hundreds of
/// programs at once needs it for a moment. Somebody who opens connections without end would use it to keep all others out.
const SHUT: Duration = Duration::from_secs(1);
const BACK: u32 = 20;
const STEP: Duration = Duration::from_millis(5);

/// Since when each is there, and how to end it.
struct All {
    line: VecDeque<(Instant, Arc<Notify>)>,
    left: Duration,
    /// When `left` was looked at last.
    then: Instant,
}

#[derive(Clone)]
pub struct Strangers(Arc<Mutex<All>>);

/// The place of one connection, for as long as it is a stranger.
pub struct Place {
    all: Strangers,
    ends: Arc<Notify>,
    known: AtomicBool,
}

impl Default for Strangers {
    fn default() -> Strangers {
        Strangers(Arc::new(Mutex::new(All { line: VecDeque::new(), left: SHUT, then: Instant::now() })))
    }
}

impl Strangers {
    fn all(&self) -> MutexGuard<'_, All> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub async fn place(&self) -> Place {
        loop {
            let waits = {
                let mut all = self.all();
                all.left = SHUT.min(all.left + all.then.elapsed() / BACK);
                all.then = Instant::now();
                let is_full = all.line.len() >= MOST;
                let waits = all.line.front().filter(|_| is_full).map_or(Duration::ZERO, |(since, _)| YOUNG.saturating_sub(since.elapsed()));
                if waits.is_zero() || all.left < STEP {
                    if is_full {
                        all.line.pop_front().into_iter().for_each(|(_, oldest)| oldest.notify_one());
                    }
                    let ends = Arc::new(Notify::new());
                    all.line.push_back((Instant::now(), ends.clone()));
                    return Place { all: self.clone(), ends, known: AtomicBool::new(false) };
                }
                waits
            };
            // One that shows the password makes room at once.
            let since = Instant::now();
            sleep(waits.min(STEP)).await;
            let mut all = self.all();
            all.left = all.left.saturating_sub(since.elapsed());
        }
    }
}

impl Place {
    /// It showed the password.
    pub fn is_known(&self) {
        self.known.store(true, Ordering::Relaxed);
        self.all.all().line.retain(|(_, p)| !Arc::ptr_eq(p, &self.ends));
    }

    /// Waits until this connection has to go, which never comes once it is known.
    pub async fn is_over(&self) {
        tokio::select! {
            _ = self.ends.notified() => {}
            _ = sleep(WAITS) => {}
        }
        // It can have shown it just when its place was given away.
        if self.known.load(Ordering::Relaxed) {
            std::future::pending().await
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.is_known();
    }
}
