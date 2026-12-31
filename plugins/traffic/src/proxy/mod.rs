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
mod strangers;

pub use certificates::pem;
pub use exchange::{Outcome, Passed};
pub use front::{Answers, Asked, Front, Reply};

use certificates::Certificates;
use base64::prelude::{Engine, BASE64_STANDARD};
use bytes::Bytes;
use futures::future::BoxFuture;
use hyper::Response;
use hyper_util::rt::TokioIo;
use pass::{Pass, Stream};
use rustls::pki_types::CertificateDer;
use strangers::Strangers;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};

/// What a program wants to send, before anything of it goes out.
#[derive(Clone, Debug, PartialEq)]
pub struct Wanted {
    /// The computer that would be connected to, in small letters, an IPv6 address in brackets.
    pub host: String,
    pub port: u16,
    /// `CONNECT` for a connection of its own, of which nothing else is known yet. Each request on it is asked about again.
    pub method: String,
    /// `http` or `https`. Nothing for `CONNECT`, since that can become anything.
    pub scheme: Option<&'static str>,
    /// The name that the program gave while it started to encrypt, if it did. The certificate is checked for this one.
    pub sni: Option<String>,
    /// The whole address, with all that is in it, so it can hold a key. For `CONNECT`, only the host and port.
    pub address: String,
    /// Other names for the server that the request itself gives, in its `Host` header or while it started to encrypt. A server can have
    /// several sites, so this one could be meant for another than `host`.
    pub names: Vec<String>,
    /// Whether what follows can be read. If not, this is all that is ever asked about this connection, whatever goes over it. It only comes
    /// to that if the gate [lets it](Gate::may_pass_unread).
    pub is_readable: bool,
}

/// Where a request may go.
#[derive(Clone, Debug)]
pub enum To {
    /// Where the name leads, as this computer looks it up.
    Named,
    /// Only to one of these, tried in this order. The name isn't looked up again, so it can't lead elsewhere meanwhile.
    At(Vec<SocketAddr>),
    /// Nowhere. The program gets this answer. For `CONNECT` it has to be an error, so any other becomes 403.
    Answer(Box<Response<Bytes>>),
}

/// Decides about each request, before its name is looked up or anything is connected for it.
///
/// With a gate, no server is connected to for a `CONNECT` alone, only for the first request on it that may go out. So the program has its
/// encrypted connection before the certificate of the server was checked. If that turns out to be bad, the connection breaks off, and
/// nothing of the request was sent. If the gate panics, nothing goes out either.
pub trait Gate: Send + Sync {
    /// The error says why not. The program that asked gets it as text.
    fn may<'a>(&'a self, wanted: &'a Wanted) -> BoxFuture<'a, Result<To, String>>;

    /// Whether this may pass although nobody can look into what follows: a WebSocket, a host whose program does not take our certificate,
    /// and what is neither HTTP nor TLS. Without another word it may not. Else a program could get out of the gate's sight on purpose, by
    /// refusing our certificate once. If it may, [`may`](Self::may) is asked too.
    fn may_pass_unread(&self, _wanted: &Wanted) -> bool {
        false
    }
}

/// Something that the user should know.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// A program did not take our certificate, so this host and port pass unread from now on.
    PassesUnread(String),
    /// The server wants something that only the program itself can do, such as another protocol or a certificate of the program. So this
    /// host and port pass unread from now on, and why.
    NeedsUnread(String, String),
    /// We can't come to terms with this host, and it doesn't pass unread either, since nobody knows whether its certificate is good. And why.
    NotReached(String, String),
    /// A program sent something to this host that is no HTTP as we know it, so it was turned away.
    NotUnderstood(String),
    /// Something for this host was ended, since the gate lets nothing pass unread, and what it was.
    Ended(String, &'static str),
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
    /// Whether a program that encrypts and then leaves without a word did not take our certificate. With the encryption of Windows,
    /// programs look at the certificate only then, and say nothing of it.
    pub leaves_silently: bool,
}

/// The running proxy. It ends when this is dropped, with all connections.
pub struct Proxy {
    at: SocketAddr,
    password: String,
    authority: String,
    stop: Option<oneshot::Sender<()>>,
    more: mpsc::UnboundedSender<Box<dyn Stream>>,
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
        let password = password()?;
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let at = listener.local_addr()?;
        let certificates = Certificates::new(o.roots, Some(at)).map_err(io::Error::other)?;
        let authority = certificates.authority().to_string();
        // On a thread of its own, so that it answers while the program is busy.
        let run = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let ((stop, stopped), (more, brought)) = (oneshot::channel(), mpsc::unbounded_channel());
        let pass = Arc::new(Pass::new(o.ear, o.gate, certificates, &format!("{USER}:{password}"), o.leaves_silently));
        let work = move || {
            run.block_on(async {
                tokio::select! { _ = stopped => {}, _ = accept(listener, brought, pass) => {} }
            });
            // Not waiting for a name that is just being looked up.
            run.shutdown_background();
        };
        let thread = std::thread::Builder::new().name("traffic proxy".into()).spawn(work)?;
        Ok(Proxy { at, password, authority, stop: Some(stop), more, thread: Some(thread) })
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
        self.address_by(&self.at.to_string())
    }

    /// The password as programs send it, which some of them show.
    pub fn key(&self) -> String {
        BASE64_STANDARD.encode(format!("{USER}:{}", self.password))
    }

    /// The same for programs that get here by another host and port, whose connections are then given to [`serve`](Self::serve).
    pub fn address_by(&self, at: &str) -> String {
        format!("http://{USER}:{}@{at}", self.password)
    }

    /// Serves a connection that came another way, such as through the input and output of a program. It needs the password like any other.
    /// The runtime that the stream belongs to has to go on.
    pub fn serve(&self, stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static) {
        // If the proxy has stopped, the stream is dropped, which ends it.
        let _ = self.more.send(Box::new(stream));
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

async fn accept(listener: std::net::TcpListener, mut brought: mpsc::UnboundedReceiver<Box<dyn Stream>>, pass: Arc<Pass>) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
    let strangers = Strangers::default();
    loop {
        let came = tokio::select! {
            came = listener.accept() => came,
            Some(stream) = brought.recv() => {
                tokio::spawn(pass.clone().serve(TokioIo::new(stream), strangers.place().await));
                continue;
            }
        };
        let Ok((stream, _)) = came else {
            // Too many open files, perhaps.
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let _ = stream.set_nodelay(true);
        tokio::spawn(pass.clone().serve(TokioIo::new(stream), strangers.place().await));
    }
}
