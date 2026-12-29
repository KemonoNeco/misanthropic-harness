//! One line to the server. A thread of its own keeps it going, so whoever uses it can wait for an answer anywhere, also in
//! the middle of async work, as with a database in a file.

use futures::future::poll_fn;
use std::future::Future;
use std::pin::pin;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;
use std::time::{Duration, Instant};
use tokio_postgres::error::SqlState;
use tokio_postgres::{AsyncMessage, CancelToken, Client, Config, NoTls, Notification};

/// How long a connection may take.
const CONNECT: Duration = Duration::from_secs(10);

/// Why there is no connection.
#[derive(Debug)]
pub(crate) enum Fault {
    /// The server is there, but starts or stops just now.
    Busy(String),
    Other(String),
}

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Waits for an answer on this thread. Nothing if it takes too long.
pub(crate) fn wait<T>(work: impl Future<Output = T>, most: Duration) -> Option<T> {
    let (mut work, end) = (pin!(work), Instant::now() + most);
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(done) = work.as_mut().poll(&mut cx) {
            return Some(done);
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        std::thread::park_timeout(left);
    }
}

/// What went wrong, without the values that were sent.
pub(crate) fn text(e: &tokio_postgres::Error) -> String {
    match e.as_db_error() {
        Some(d) => format!("{} ({})", d.message(), d.code().code()),
        None => {
            let why = std::iter::successors(Some(e as &dyn std::error::Error), |e| e.source());
            why.map(|e| e.to_string()).collect::<Vec<_>>().join(": ")
        }
    }
}

/// Connects, and passes on wake-ups to `wakes`. The line ends with the client.
pub(crate) fn connect(config: &Config, wakes: Option<Sender<Notification>>) -> Result<Client, Fault> {
    let (tell, hear) = std::sync::mpsc::channel();
    let mut config = config.clone();
    config.connect_timeout(CONNECT);
    let run = move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(r) => r,
            Err(e) => return drop(tell.send(Err(Fault::Other(e.to_string())))),
        };
        runtime.block_on(async {
            let mut line = match tokio::time::timeout(CONNECT * 2, config.connect(NoTls)).await {
                Ok(Ok((client, line))) => {
                    if tell.send(Ok(client)).is_err() {
                        return;
                    }
                    line
                }
                Ok(Err(e)) => {
                    let busy = e.code() == Some(&SqlState::CANNOT_CONNECT_NOW);
                    let fault = if busy { Fault::Busy(text(&e)) } else { Fault::Other(text(&e)) };
                    return drop(tell.send(Err(fault)));
                }
                Err(_) => return drop(tell.send(Err(Fault::Other("The server doesn't answer.".into())))),
            };
            while let Some(Ok(message)) = poll_fn(|cx| line.poll_message(cx)).await {
                if let (AsyncMessage::Notification(n), Some(to)) = (message, &wakes) {
                    let _ = to.send(n);
                }
            }
        });
    };
    let thread = std::thread::Builder::new().name("database".into()).spawn(run);
    thread.map_err(|e| Fault::Other(e.to_string()))?;
    hear.recv().unwrap_or_else(|_| Err(Fault::Other("The connection broke off.".into())))
}

/// Breaks off what this line does just now.
pub(crate) fn cancel(token: CancelToken) {
    let run = || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
        runtime.block_on(async { tokio::time::timeout(CONNECT, token.cancel_query(NoTls)).await.ok() })
    };
    std::thread::scope(|s| drop(s.spawn(run).join()));
}
