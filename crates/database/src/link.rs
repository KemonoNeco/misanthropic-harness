//! One line to the server. A thread of its own keeps it going, so whoever uses it can wait for an answer anywhere, also in
//! the middle of async work, as with a database in a file.

use futures::future::poll_fn;
use std::future::Future;
use std::net::Ipv4Addr;
use std::pin::{pin, Pin};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_postgres::error::SqlState;
use tokio_postgres::tls::NoTlsStream;
use tokio_postgres::{AsyncMessage, CancelToken, Client, Config, Connection, NoTls, Notification};

/// How long a connection may take.
const CONNECT: Duration = Duration::from_secs(10);

/// Why there is no connection.
#[derive(Debug)]
pub(crate) enum Fault {
    /// The server is there, but starts or stops just now.
    Busy(String),
    /// It is there, and the password doesn't fit.
    Refused(String),
    /// It has the password, but works on another folder.
    Elsewhere,
    /// It has the password, and which folder it works on can't be found out. Another try won't change that.
    Unclear(String),
    Other(String),
}

impl Fault {
    pub(crate) fn why(self) -> String {
        match self {
            Fault::Busy(why) | Fault::Refused(why) | Fault::Unclear(why) | Fault::Other(why) => why,
            Fault::Elsewhere => "The server on the port of the database is that of another folder.".into(),
        }
    }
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

/// Connects, and passes on wake-ups to `wakes`. The line ends with the client. With `is_ours`, it is one to our own server, which
/// has to prove that it is that.
pub(crate) fn connect(config: &Config, is_ours: bool, wakes: Option<Sender<Notification>>) -> Result<Client, Fault> {
    let (tell, hear) = std::sync::mpsc::channel();
    let mut config = config.clone();
    config.connect_timeout(CONNECT);
    let run = move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(r) => r,
            Err(e) => return drop(tell.send(Err(Fault::Other(e.to_string())))),
        };
        if is_ours {
            runtime.block_on(keep(ours(&config), tell, wakes));
        } else {
            runtime.block_on(keep(async { config.connect(NoTls).await.map_err(fault) }, tell, wakes));
        }
    };
    let thread = std::thread::Builder::new().name("database".into()).spawn(run);
    thread.map_err(|e| Fault::Other(e.to_string()))?;
    hear.recv().unwrap_or_else(|_| Err(Fault::Other("The connection broke off.".into())))
}

fn fault(e: tokio_postgres::Error) -> Fault {
    match e.code() {
        Some(&SqlState::CANNOT_CONNECT_NOW) => Fault::Busy(text(&e)),
        Some(&SqlState::INVALID_PASSWORD) => Fault::Refused(text(&e)),
        _ => Fault::Other(text(&e)),
    }
}

/// Makes the line, hands over the client, and keeps the line going.
async fn keep<S: AsyncRead + AsyncWrite + Unpin>(
    line: impl Future<Output = Result<(Client, Connection<S, NoTlsStream>), Fault>>,
    tell: Sender<Result<Client, Fault>>,
    wakes: Option<Sender<Notification>>,
) {
    let mut line = match tokio::time::timeout(CONNECT * 2, line).await {
        Ok(Ok((client, line))) => {
            if tell.send(Ok(client)).is_err() {
                return;
            }
            line
        }
        Ok(Err(e)) => return drop(tell.send(Err(e))),
        Err(_) => return drop(tell.send(Err(Fault::Other("The server doesn't answer.".into())))),
    };
    while let Some(Ok(message)) = poll_fn(|cx| line.poll_message(cx)).await {
        if let (AsyncMessage::Notification(n), Some(to)) = (message, &wakes) {
            let _ = to.send(n);
        }
    }
}

async fn ours(config: &Config) -> Result<(Client, Connection<Checked, NoTlsStream>), Fault> {
    let other = |e: std::io::Error| Fault::Other(e.to_string());
    let port = config.get_ports().first().copied().unwrap_or_default();
    let line = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.map_err(other)?;
    line.set_nodelay(true).map_err(other)?;
    config.connect_raw(Checked { line, read: 0 }, NoTls).await.map_err(fault)
}

/// A line that breaks off unless the server first asks for the proof that we know the password (SCRAM), or says why it can't talk
/// now. Once our server is gone, anyone on this computer can listen on its port. They could ask for the password itself, or
/// want none, and the library would do as they say. With SCRAM it is never sent, and the server has to know it too.
struct Checked {
    line: TcpStream,
    /// How much of the first message has come. The library acts on it only once it is whole, so each byte can be checked when
    /// it comes.
    read: usize,
}

impl Checked {
    /// The kind of the message, its length (which the library checks), and what is asked for.
    const FIRST: [Option<u8>; 9] = [Some(b'R'), None, None, None, None, Some(0), Some(0), Some(0), Some(10)];

    fn check(&mut self, new: &[u8]) -> std::io::Result<()> {
        if self.read == 0 && new.first() == Some(&b'E') {
            // An error. The library ends the line with it.
            self.read = Self::FIRST.len();
        }
        let left = &Self::FIRST[self.read..];
        if left.iter().zip(new).any(|(want, is)| want.is_some_and(|w| w != *is)) {
            return Err(std::io::Error::other("Another program listens on the port of the database."));
        }
        self.read += left.len().min(new.len());
        Ok(())
    }
}

impl AsyncRead for Checked {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, to: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = to.filled().len();
        let done = Pin::new(&mut self.line).poll_read(cx, to);
        if let Poll::Ready(Ok(())) = done {
            self.check(&to.filled()[before..])?;
        }
        done
    }
}

impl AsyncWrite for Checked {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, from: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.line).poll_write(cx, from)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.line).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.line).poll_shutdown(cx)
    }
}

/// Breaks off what this line does just now. A line to our own server doesn't know its port, so that is named here.
pub(crate) fn cancel(token: CancelToken, ours: Option<u16>) {
    let work = async {
        match ours {
            Some(port) => token.cancel_query_raw(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.ok()?, NoTls).await.ok(),
            None => token.cancel_query(NoTls).await.ok(),
        }
    };
    let run = || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
        runtime.block_on(async { tokio::time::timeout(CONNECT, work).await.ok() })
    };
    std::thread::scope(|s| drop(s.spawn(run).join()));
}
