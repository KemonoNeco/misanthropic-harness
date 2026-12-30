//! Connections that have not shown the password yet. Others on this computer can open some too, and must neither use up all open files
//! nor keep commands from getting through. So each has only a short time, and if there are too many, the oldest goes.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::sleep;

const WAITS: Duration = Duration::from_secs(10);
const MOST: usize = 64;

#[derive(Clone, Default)]
pub struct Strangers(Arc<Mutex<VecDeque<Arc<Notify>>>>);

/// The place of one connection, for as long as it is a stranger.
pub struct Place {
    all: Strangers,
    ends: Arc<Notify>,
}

impl Strangers {
    fn all(&self) -> MutexGuard<'_, VecDeque<Arc<Notify>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn place(&self) -> Place {
        let ends = Arc::new(Notify::new());
        let mut all = self.all();
        all.push_back(ends.clone());
        if all.len() > MOST {
            all.pop_front().into_iter().for_each(|oldest| oldest.notify_one());
        }
        Place { all: self.clone(), ends }
    }
}

impl Place {
    /// It showed the password.
    pub fn is_known(&self) {
        self.all.all().retain(|p| !Arc::ptr_eq(p, &self.ends));
    }

    /// Waits until this connection has to go, which never comes once it is known.
    pub async fn is_over(&self) {
        tokio::select! {
            _ = self.ends.notified() => return,
            _ = sleep(WAITS) => {}
        }
        if self.all.all().iter().any(|p| Arc::ptr_eq(p, &self.ends)) {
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
