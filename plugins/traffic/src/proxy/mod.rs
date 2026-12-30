//! A proxy on this computer that reads what commands send to the web and what comes back.
//!
//! - It only listens on 127.0.0.1, at a random port, and serves nobody without its random password.
//! - Before anything is connected, a [`Gate`] can refuse it, or say which address to connect to.
//! - It opens encrypted connections with an [authority](Proxy::authority) of its own, whose key never leaves the memory. Towards the
//!   real server the certificate is always checked first, and nothing turns that off. Only then does the program get ours.
//! - If a program does not take our certificate, that host passes unread from then on. The program checks the server itself then.
//! - HTTP/1.1 only. What follows on a WebSocket, and what is neither HTTP nor TLS, passes unread. Only its size is known.
//!
//! It is no fence. A program that ignores the variables that lead here is not seen at all.

mod certificates;
mod exchange;
mod front;
mod pass;

pub use certificates::pem;
pub use exchange::{Outcome, Passed};
pub use front::{Answers, Asked, Front, Reply};

use certificates::Certificates;
use futures::future::BoxFuture;
use hyper_util::rt::TokioIo;
use pass::Pass;
use rustls::pki_types::CertificateDer;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::oneshot;

/// What a program wants to send, before anything of it goes out.
#[derive(Clone, Debug, PartialEq)]
pub struct Wanted {
    /// The computer that would be connected to, in small letters, an IPv6 address in brackets.
    pub host: String,
    pub port: u16,
    /// `CONNECT` for a new encrypted connection, of which nothing else is known yet. Each request on it is asked about again.
    pub method: String,
    /// The whole address, with all that is in it, so it can hold a key. For `CONNECT`, only the host and port.
    pub address: String,
    /// Other names for the server that the request itself gives, in its `Host` header or while it starts to encrypt. A server can have
    /// several sites, so this one could be meant for another than `host`.
    pub names: Vec<String>,
}

/// Where a request may go.
#[derive(Clone, Debug, PartialEq)]
pub enum To {
    /// Where the name leads, as this computer looks it up.
    Named,
    /// Only to one of these, tried in this order. The name isn't looked up again, so it can't lead elsewhere meanwhile.
    At(Vec<SocketAddr>),
}

/// Decides about each request before it goes out: for `CONNECT` before anything is connected, for a request on such a connection before
/// a byte of it is sent. If it panics, nothing goes out.
pub trait Gate: Send + Sync {
    /// The error says why not. The program that asked gets it as text.
    fn may<'a>(&'a self, wanted: &'a Wanted) -> BoxFuture<'a, Result<To, String>>;
}

/// Something that the user should know.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// A program did not take our certificate, so this host and port pass unread from now on.
    PassesUnread(String),
    /// The certificate of this host was refused, and why.
    BadCertificate(String, String),
}

/// Hears what went through. It is called while others wait, so it must not take long.
pub trait Ear: Send + Sync {
    /// Raw, with all keys that are in it.
    fn passed(&self, passed: Passed);
    fn news(&self, news: News);
}

pub struct Options {
    pub ear: Arc<dyn Ear>,
    /// Without one, everything may go out.
    pub gate: Option<Arc<dyn Gate>>,
    /// Authorities to trust for servers, besides those that this computer trusts.
    pub roots: Vec<CertificateDer<'static>>,
}

/// The running proxy. It ends when this is dropped, with all connections.
pub struct Proxy {
    at: SocketAddr,
    password: String,
    authority: String,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

const USER: &str = "misan";

/// A password that nobody can guess.
fn password() -> io::Result<String> {
    let mut bytes = [0; 24];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(format!("no random numbers: {e}")))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl Proxy {
    pub fn start(o: Options) -> io::Result<Proxy> {
        let (password, certificates) = (password()?, Certificates::new(o.roots).map_err(io::Error::other)?);
        let authority = certificates.authority().to_string();
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let at = listener.local_addr()?;
        // On a thread of its own, so that it answers while the program is busy.
        let run = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let (stop, stopped) = oneshot::channel();
        let pass = Arc::new(Pass::new(o.ear, o.gate, certificates, &format!("{USER}:{password}")));
        let work = move || {
            run.block_on(async {
                tokio::select! { _ = stopped => {}, _ = accept(listener, pass) => {} }
            });
            // Not waiting for a name that is just being looked up.
            run.shutdown_background();
        };
        let thread = std::thread::Builder::new().name("traffic proxy".into()).spawn(work)?;
        Ok(Proxy { at, password, authority, stop: Some(stop), thread: Some(thread) })
    }

    /// The certificate of the authority, as text. Programs have to trust it.
    pub fn authority(&self) -> &str {
        &self.authority
    }

    pub fn at(&self) -> SocketAddr {
        self.at
    }

    /// The address for `HTTPS_PROXY` and the like, with the password.
    pub fn address(&self) -> String {
        format!("http://{USER}:{}@{}", self.password, self.at)
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

async fn accept(listener: std::net::TcpListener, pass: Arc<Pass>) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            // Too many open files, perhaps.
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let _ = stream.set_nodelay(true);
        tokio::spawn(pass.clone().serve(TokioIo::new(stream)));
    }
}
