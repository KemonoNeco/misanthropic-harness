//! Work with the database, which can take minutes to say that it isn't there. Neither other async work nor the end of the program
//! waits for that long.

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the end of a program, or whoever isn't async, waits for it.
const ENDS: Duration = Duration::from_secs(2);

fn on_a_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<Receiver<T>> {
    let (tell, hear) = channel();
    // All that the work had is dropped before anyone hears of it, since the last one to go stops the server.
    std::thread::Builder::new().name("heartbeat".into()).spawn(move || drop(tell.send(work()))).ok().map(|_| hear)
}

/// Does this on a thread of its own. It goes on to its end, also if this is dropped, and what came of it is dropped then.
pub(crate) async fn aside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let hear = on_a_thread(work).ok_or("There is no thread for the work with the database.")?;
    let here = Arc::new(());
    let gone = Arc::downgrade(&here);
    let wait = move || {
        let mut since = None;
        loop {
            match hear.recv_timeout(Duration::from_millis(100)) {
                Ok(done) => return Some(done),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) if gone.strong_count() > 0 => {}
                Err(RecvTimeoutError::Timeout) if since.get_or_insert_with(Instant::now).elapsed() > ENDS => return None,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    };
    // The end of the runtime waits for this one, and not for the thread.
    let done = tokio::task::spawn_blocking(wait).await;
    drop(here);
    done.ok().flatten().ok_or_else(|| "it stopped unexpectedly".into())
}

/// The same for whoever isn't async. Nothing if it takes too long. It goes on by itself then.
pub(crate) fn beside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    on_a_thread(work)?.recv_timeout(ENDS).ok()
}
