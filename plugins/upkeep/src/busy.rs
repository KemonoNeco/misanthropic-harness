//! Whether the user waits for an answer, here or in another program.

use crate::state::{lock_file, Held};
use std::collections::HashMap;
use std::fs::TryLockError;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio::time::Instant;

/// A conversation without any sign for so long is taken for over. A turn that ends with an error, or that the user stopped,
/// does not say so.
const SILENCE: Duration = Duration::from_secs(30 * 60);
/// The same after an answer or a failed request. Another plugin may have sent the agent back to work, or it tries again, and
/// nothing says so before its next step.
pub(crate) const AFTER: Duration = Duration::from_secs(60);

/// What someone waits for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Wait {
    /// The program says so, with a name of its own.
    Program(String),
    /// A turn of the session with this id. Two can go on with the same saved session, so each has a number too.
    Session(String, u64),
    /// A reply of a model.
    Reply(u64),
}

pub(crate) struct Busy {
    now: Mutex<Waits>,
    is: watch::Sender<bool>,
    path: PathBuf,
}

#[derive(Default)]
struct Waits {
    /// Until when each counts without another sign.
    all: HashMap<Wait, Instant>,
    /// Shared by all programs with one, so that the one that works can see it.
    sign: Option<Held>,
    /// Takes the sign away in time, also in a program that does no jobs itself.
    ends: Option<AbortHandle>,
}

impl Busy {
    pub fn new(path: PathBuf) -> Busy {
        Busy { now: Mutex::default(), is: watch::Sender::new(false), path }
    }

    fn lock(&self) -> MutexGuard<'_, Waits> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn start(self: &Arc<Self>, wait: Wait) {
        let mut now = self.lock();
        now.all.insert(wait, Instant::now() + SILENCE);
        self.is.send_if_modified(|is| !std::mem::replace(is, true));
        if now.sign.is_none() {
            now.sign = self.sign();
        }
        if now.ends.as_ref().is_none_or(AbortHandle::is_finished) {
            now.ends = Handle::try_current().ok().map(|here| here.spawn(end_in_time(self)).abort_handle());
        }
    }

    /// Ends those that this says yes to.
    pub fn end(&self, which: impl Fn(&Wait) -> bool) {
        let mut now = self.lock();
        now.all.retain(|wait, _| !which(wait));
        self.settle(&mut now);
    }

    /// Ends those that this says yes to in a minute, unless there is another sign.
    pub fn end_soon(&self, which: impl Fn(&Wait) -> bool) {
        let soon = Instant::now() + AFTER;
        self.lock().all.iter_mut().filter(|(wait, _)| which(wait)).for_each(|(_, until)| *until = soon);
        // Those who sleep until then have to look again.
        self.is.send_modify(|_| {});
    }

    /// Forgets what is over, and returns when the next one is.
    fn settle(&self, now: &mut Waits) -> Option<Instant> {
        now.all.retain(|_, until| *until > Instant::now());
        if now.all.is_empty() {
            now.sign = None;
        }
        self.is.send_if_modified(|is| std::mem::replace(is, !now.all.is_empty()) == now.all.is_empty());
        now.all.values().min().copied()
    }

    /// Without it, only other programs don't see that the user waits here, so it is not worth an error.
    fn sign(&self) -> Option<Held> {
        let file = lock_file(&self.path).ok()?;
        // Another program can be looking right now, which takes far less than a millisecond.
        for _ in 0..20 {
            match file.try_lock_shared() {
                Ok(()) => return Some(Held(file)),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
                Err(TryLockError::Error(_)) => return None,
            }
        }
        None
    }

    /// Whether the user waits in any program. Two that ask at once would take each other for that, so only the one that has the
    /// right to work asks.
    pub fn elsewhere(&self) -> bool {
        let Ok(file) = lock_file(&self.path) else { return false };
        match file.try_lock() {
            Ok(()) => drop(Held(file)),
            Err(why) => return matches!(why, TryLockError::WouldBlock),
        }
        false
    }

    /// Returns once the user waits in this program.
    pub async fn starts(&self) {
        let mut is = self.is.subscribe();
        self.settle(&mut self.lock());
        // Fails only without a sender, which this has.
        let _ = is.wait_for(|is| *is).await;
    }

    /// Returns once nobody waits in this program.
    pub async fn quiet(&self) {
        let mut is = self.is.subscribe();
        loop {
            let next = self.settle(&mut self.lock());
            let Some(next) = next else { return };
            change(&mut is, next).await;
        }
    }
}

/// Returns at this time, or earlier if something else changed.
async fn change(is: &mut watch::Receiver<bool>, next: Instant) {
    tokio::select! {
        _ = is.changed() => {}
        _ = tokio::time::sleep_until(next) => {}
    }
}

/// Settles until nobody waits. Does not keep the locks of an upkeep that is gone.
fn end_in_time(busy: &Arc<Busy>) -> impl Future<Output = ()> + Send + 'static {
    let (mut is, busy) = (busy.is.subscribe(), Arc::downgrade(busy));
    async move {
        loop {
            let next = {
                let Some(busy) = busy.upgrade() else { return };
                let mut now = busy.lock();
                let next = busy.settle(&mut now);
                if next.is_none() {
                    now.ends = None;
                }
                next
            };
            let Some(next) = next else { return };
            change(&mut is, next).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> Wait {
        Wait::Program(name.into())
    }

    #[tokio::test(start_paused = true)]
    async fn it_is_quiet_once_every_conversation_ended_or_gave_no_sign_for_half_an_hour() {
        let dir = tempfile::tempdir().unwrap();
        let (busy, other) = (Arc::new(Busy::new(dir.path().join("b"))), Busy::new(dir.path().join("b")));
        let start = Instant::now();
        busy.quiet().await;
        busy.start(named("a"));
        busy.starts().await;
        assert!(other.elsewhere());
        tokio::time::advance(SILENCE / 2).await;
        busy.start(named("b"));
        busy.end(|w| *w == named("b"));
        assert!(other.elsewhere());
        busy.quiet().await;
        assert!(start.elapsed() >= SILENCE && start.elapsed() < SILENCE + Duration::from_secs(1));
        assert!(!other.elsewhere());
        busy.start(named("a"));
        busy.end(|w| *w == named("a"));
        busy.quiet().await;
        assert!(!other.elsewhere() && start.elapsed() < SILENCE + Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn the_sign_for_other_programs_ends_in_time_without_anyone_asking() {
        let dir = tempfile::tempdir().unwrap();
        let (busy, other) = (Arc::new(Busy::new(dir.path().join("b"))), Busy::new(dir.path().join("b")));
        let second = Duration::from_secs(1);
        // The second round checks that it is watched again after it ended.
        for _ in 0..2 {
            busy.start(named("a"));
            tokio::time::sleep(SILENCE - second).await;
            assert!(other.elsewhere());
            tokio::time::sleep(2 * second).await;
            assert!(!other.elsewhere());
        }
        busy.start(named("a"));
        tokio::time::sleep(second).await;
        busy.end_soon(|_| true);
        tokio::time::sleep(AFTER - second).await;
        assert!(other.elsewhere());
        tokio::time::sleep(2 * second).await;
        assert!(!other.elsewhere());
        // Another sign keeps it.
        busy.start(named("a"));
        busy.end_soon(|_| true);
        busy.start(named("a"));
        tokio::time::sleep(2 * AFTER).await;
        assert!(other.elsewhere());
        drop(busy);
        assert!(!other.elsewhere());
    }

    /// A program that starts has every open file too for a moment, and with it the lock of one that was only closed.
    #[cfg(unix)]
    #[test]
    fn a_program_that_starts_meanwhile_does_not_look_like_a_user_who_waits() {
        let dir = tempfile::tempdir().unwrap();
        let busy = Busy::new(dir.path().join("b"));
        let over = std::sync::atomic::AtomicBool::new(false);
        let seen = std::thread::scope(|all| {
            all.spawn(|| {
                while !over.load(std::sync::atomic::Ordering::Relaxed) {
                    std::process::Command::new("true").status().unwrap();
                }
            });
            let end = std::time::Instant::now() + Duration::from_secs(2);
            let mut seen = 0;
            while std::time::Instant::now() < end {
                seen += u32::from(busy.elsewhere());
            }
            over.store(true, std::sync::atomic::Ordering::Relaxed);
            seen
        });
        assert_eq!(seen, 0);
    }
}
