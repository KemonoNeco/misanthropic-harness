//! Whether the user waits for an answer, here or in another program.

use misan_database::{random, Database, Error, Held};
use std::collections::HashMap;
use std::future::Future;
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
/// How the names begin that programs hold while their user waits, so that the one that works can see it.
const WAITS: &str = "upkeep waits ";
/// How often a program looks whether it still holds its name. If the server was gone, that holds nothing until the next use.
const LOOKS: Duration = Duration::from_secs(15);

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
    db: Database,
}

#[derive(Default)]
struct Waits {
    /// Until when each counts without another sign.
    all: HashMap<Wait, Instant>,
    sign: Option<Sign>,
    /// A thread puts up the sign or takes it away just now. No message of the user waits for the database.
    is_moving: bool,
    /// Takes the sign away in time, also in a program that does no jobs itself.
    ends: Option<AbortHandle>,
}

/// What other programs see while the user waits here.
struct Sign {
    held: Held,
    /// When it was surely there. By the real clock, since the server goes by that.
    seen: std::time::Instant,
}

impl Waits {
    fn sign_fits(&self) -> bool {
        match &self.sign {
            Some(sign) => !self.all.is_empty() && sign.seen.elapsed() < LOOKS,
            None => self.all.is_empty(),
        }
    }
}

impl Busy {
    pub fn new(db: Database) -> Busy {
        Busy { now: Mutex::default(), is: watch::Sender::new(false), db }
    }

    fn lock(&self) -> MutexGuard<'_, Waits> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn start(self: &Arc<Self>, wait: Wait) {
        let mut now = self.lock();
        now.all.insert(wait, Instant::now() + SILENCE);
        self.is.send_if_modified(|is| !std::mem::replace(is, true));
        self.show(&mut now);
        if now.ends.as_ref().is_none_or(AbortHandle::is_finished) {
            now.ends = Handle::try_current().ok().map(|here| here.spawn(end_in_time(self)).abort_handle());
        }
    }

    /// Ends those that this says yes to.
    pub fn end(self: &Arc<Self>, which: impl Fn(&Wait) -> bool) {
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
    fn settle(self: &Arc<Self>, now: &mut Waits) -> Option<Instant> {
        now.all.retain(|_, until| *until > Instant::now());
        self.show(now);
        self.is.send_if_modified(|is| std::mem::replace(is, !now.all.is_empty()) == now.all.is_empty());
        now.all.values().min().copied()
    }

    /// Has the sign put up, looked at or taken away if it doesn't fit any more.
    fn show(self: &Arc<Self>, now: &mut Waits) {
        if !now.is_moving && !now.sign_fits() {
            let busy = self.clone();
            // Without a thread, the next one who waits tries again.
            now.is_moving = std::thread::Builder::new().name("upkeep waits".into()).spawn(move || busy.move_sign()).is_ok();
        }
    }

    fn move_sign(&self) {
        loop {
            let (waits, old) = {
                let mut now = self.lock();
                if now.sign_fits() {
                    now.is_moving = false;
                    return;
                }
                (!now.all.is_empty(), now.sign.take())
            };
            if !waits {
                drop(old);
                continue;
            }
            let held = old.map(|s| s.held).filter(|h| self.db.look(|w| h.check(w)).is_ok());
            // With a new name each time, since the old one can still belong to a line that broke off.
            let held = held.or_else(|| self.db.hold(&format!("{WAITS}{}", random())).ok().flatten());
            let mut now = self.lock();
            now.sign = held.map(|held| Sign { held, seen: std::time::Instant::now() });
            // Without it, only other programs don't see that the user waits here, so it is not worth an error. While they can't
            // reach the database either, they do nothing. It is tried again soon.
            if now.sign.is_none() {
                now.is_moving = false;
                return;
            }
        }
    }

    /// Whether the user waits in another program.
    pub fn elsewhere(&self) -> Result<bool, Error> {
        self.db.held_elsewhere(WAITS)
    }

    /// Returns once the user waits in this program.
    pub async fn starts(self: &Arc<Self>) {
        let mut is = self.is.subscribe();
        self.settle(&mut self.lock());
        // Fails only without a sender, which this has.
        let _ = is.wait_for(|is| *is).await;
    }

    /// Returns once nobody waits in this program.
    pub async fn quiet(self: &Arc<Self>) {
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
            // Also looks whether the sign is still there.
            change(&mut is, next.min(Instant::now() + LOOKS)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two programs on the same database.
    fn two() -> (tempfile::TempDir, Arc<Busy>, Arc<Busy>) {
        let dir = tempfile::tempdir().unwrap();
        let place = misan_database::testing::place(&dir.path().join("b"));
        let new = || Arc::new(Busy::new(Database::open(place.clone()).unwrap()));
        (dir, new(), new())
    }

    /// The sign comes and goes on a thread, so this waits for that for a while. No other async work runs meanwhile.
    fn sees(other: &Busy, waits: bool) -> bool {
        let start = std::time::Instant::now();
        while other.elsewhere().unwrap() != waits {
            if start.elapsed() > Duration::from_secs(20) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // It stays so.
        std::thread::sleep(Duration::from_millis(50));
        other.elsewhere().unwrap() == waits
    }

    fn named(name: &str) -> Wait {
        Wait::Program(name.into())
    }

    #[tokio::test(start_paused = true)]
    async fn it_is_quiet_once_every_conversation_ended_or_gave_no_sign_for_half_an_hour() {
        let (_dir, busy, other) = two();
        let start = Instant::now();
        busy.quiet().await;
        busy.start(named("a"));
        busy.starts().await;
        assert!(sees(&other, true));
        tokio::time::advance(SILENCE / 2).await;
        busy.start(named("b"));
        busy.end(|w| *w == named("b"));
        assert!(sees(&other, true));
        busy.quiet().await;
        assert!(start.elapsed() >= SILENCE && start.elapsed() < SILENCE + Duration::from_secs(1));
        assert!(sees(&other, false));
        busy.start(named("a"));
        busy.end(|w| *w == named("a"));
        busy.quiet().await;
        assert!(sees(&other, false) && start.elapsed() < SILENCE + Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn the_sign_for_other_programs_ends_in_time_without_anyone_asking() {
        let (_dir, busy, other) = two();
        let second = Duration::from_secs(1);
        // The second round checks that it is watched again after it ended.
        for _ in 0..2 {
            busy.start(named("a"));
            tokio::time::sleep(SILENCE - second).await;
            assert!(sees(&other, true));
            tokio::time::sleep(2 * second).await;
            assert!(sees(&other, false));
        }
        busy.start(named("a"));
        tokio::time::sleep(second).await;
        busy.end_soon(|_| true);
        tokio::time::sleep(AFTER - second).await;
        assert!(sees(&other, true));
        tokio::time::sleep(2 * second).await;
        assert!(sees(&other, false));
        // Another sign keeps it.
        busy.start(named("a"));
        busy.end_soon(|_| true);
        busy.start(named("a"));
        tokio::time::sleep(2 * AFTER).await;
        assert!(sees(&other, true));
        drop(busy);
        assert!(sees(&other, false));
    }

    #[tokio::test]
    async fn a_message_does_not_wait_for_the_database_and_the_sign_comes_back_after_the_server_was_gone() {
        let mut own = misan_database::testing::Own::new("upkeep-waits");
        let busy = Arc::new(Busy::new(Database::open(own.place()).unwrap()));
        let other = Busy::new(Database::open(own.place()).unwrap());
        busy.start(named("a"));
        assert!(sees(&other, true));
        own.kill();
        // Starts it again, and the line of the first one is gone.
        assert!(!other.elsewhere().unwrap());
        busy.lock().sign.as_mut().unwrap().seen -= LOOKS;
        let start = std::time::Instant::now();
        busy.start(named("a"));
        busy.end(|w| *w == named("b"));
        assert!(start.elapsed() < Duration::from_millis(50), "{:?}", start.elapsed());
        assert!(sees(&other, true));
        busy.end(|_| true);
        assert!(sees(&other, false));
        drop((busy, other));
        own.stop();
    }
}
