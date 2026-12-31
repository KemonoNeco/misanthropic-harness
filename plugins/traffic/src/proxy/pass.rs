//! Takes the requests of programs and passes them on.

use super::certificates::{Certificates, Fault};
use super::exchange::{Open, Outcome, Tee, Way};
use super::strangers::Place;
use super::{Ear, Gate, News, To, Wanted};
use base64::prelude::{Engine, BASE64_STANDARD};
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::body::Incoming;
use hyper::client::conn::http1::{self as client, SendRequest};
use hyper::header::{HeaderMap, HeaderName, HeaderValue, CONNECTION, CONTENT_TYPE, EXPECT, HOST, PROXY_AUTHENTICATE, PROXY_AUTHORIZATION, TRANSFER_ENCODING, UPGRADE};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::AlertDescription;
use std::collections::HashSet;
use std::convert::Infallible;
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::rustls::server::Acceptor;
use tokio_rustls::LazyConfigAcceptor;
use url::Url;

/// How long one address of a server gets to answer.
const CONNECTS: Duration = Duration::from_secs(10);
/// How long a program or server gets to start encrypting.
const ENCRYPTS: Duration = Duration::from_secs(30);
/// After this, a program waits for the server to speak first, which neither HTTP nor TLS does.
const SPEAKS: Duration = Duration::from_secs(3);
/// A program that did not take our certificate is gone sooner than this. One that only opened a connection to have it ready stays.
const LEAVES: Duration = Duration::from_secs(5);
/// Why a host passes unread, for the user.
const DECLINED: &str = "for a program that does not take the certificate of the proxy";
/// How long a program may take to send the head of a request.
const IDLE: Duration = Duration::from_secs(300);
/// More headers than any program sends.
const HEADERS: usize = 2000;
/// How a TLS connection begins.
const HELLO: u8 = 0x16;
/// Only between two neighbours, so not passed on.
const HOPS: [&str; 7] = ["connection", "keep-alive", "proxy-connection", "proxy-authenticate", "te", "transfer-encoding", "upgrade"];

type Body = BoxBody<Bytes, hyper::Error>;
/// An error ends the connection, as a server would that broke it off.
type Answer = Result<Response<Body>, Broke>;

#[derive(Debug)]
struct Broke(String);

impl std::fmt::Display for Broke {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Broke {}

pub struct Pass {
    ear: Arc<dyn Ear>,
    gate: Option<Arc<dyn Gate>>,
    certificates: Certificates,
    /// What the header with the password has to say.
    key: String,
    /// Hosts for which a program did not take our certificate.
    unread: Mutex<HashSet<(String, u16)>>,
    room: Arc<AtomicUsize>,
    leaves_silently: bool,
}

/// A server that a program names.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Target {
    /// In small letters, an IPv6 address in brackets.
    host: String,
    pub(super) port: u16,
    /// The name that the certificate has to be for, if the connection is encrypted.
    name: Option<String>,
    /// The same if the program said it.
    sni: Option<String>,
}

impl Target {
    /// By the rules for addresses, so that each spelling of a host becomes the same one.
    pub(super) fn new(host: &str, port: u16) -> Option<Target> {
        let url = Url::parse(&format!("http://{host}:{port}/")).ok()?;
        let whole = url.path() == "/" && url.username().is_empty() && url.password().is_none();
        let host = url.host_str().filter(|_| whole)?.trim_end_matches('.').to_string();
        (!host.is_empty() && port > 0).then_some(Target { host, port, name: None, sni: None })
    }

    pub(super) fn plain(&self) -> &str {
        self.host.trim_start_matches('[').trim_end_matches(']')
    }

    pub(super) fn at(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    fn address(&self, path: &str) -> String {
        let (scheme, usual) = if self.name.is_some() { ("https", 443) } else { ("http", 80) };
        let port = if self.port == usual { String::new() } else { format!(":{}", self.port) };
        format!("{scheme}://{}{port}{path}", self.host)
    }
}

/// A connection to a server that can take one more request.
struct Line {
    target: Target,
    at: SocketAddr,
    to: SendRequest<Tee<Incoming>>,
}

/// The connection that a program's own one led to last.
type Last = Arc<tokio::sync::Mutex<Option<Line>>>;

/// Anything that bytes go over in both directions.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Stream for T {}

pub(super) fn says(status: StatusCode, text: &str) -> Response<Body> {
    let body = Full::new(Bytes::from(format!("{text}\n"))).map_err(|never: Infallible| match never {});
    let mut r = Response::new(body.boxed());
    *r.status_mut() = status;
    r.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    r
}

fn empty() -> Body {
    Full::new(Bytes::new()).map_err(|never: Infallible| match never {}).boxed()
}

/// Takes as long for each wrong text of the same length, so that the time tells nothing.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

/// Whether the program asks for a WebSocket, or the server agrees to one.
fn is_socket(h: &HeaderMap) -> bool {
    let has = |name: HeaderName, word: &str| {
        h.get_all(name).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).any(|w| w.trim().eq_ignore_ascii_case(word))
    };
    has(CONNECTION, "upgrade") && has(UPGRADE, "websocket")
}

/// Leaves out what is only for us, above all the password.
fn without_hops(h: &mut HeaderMap, keeps_socket: bool) {
    let named = h.get_all(CONNECTION).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(','));
    let named: Vec<_> = named.filter_map(|w| w.trim().parse::<HeaderName>().ok()).filter(|n| n != HOST).collect();
    HOPS.iter().for_each(|n| drop(h.remove(*n)));
    named.into_iter().for_each(|n| drop(h.remove(n)));
    h.remove(PROXY_AUTHORIZATION);
    // Hyper asks for the body by itself.
    h.remove(EXPECT);
    if keeps_socket {
        h.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
        h.insert(UPGRADE, HeaderValue::from_static("websocket"));
    }
}

impl Pass {
    pub fn new(ear: Arc<dyn Ear>, gate: Option<Arc<dyn Gate>>, certificates: Certificates, key: &str, leaves_silently: bool) -> Pass {
        let key = format!("Basic {}", BASE64_STANDARD.encode(key));
        Pass { ear, gate, certificates, key, unread: Mutex::default(), room: Arc::default(), leaves_silently }
    }

    fn open(&self, method: &str, address: String) -> Arc<Open> {
        Open::new(self.ear.clone(), self.room.clone(), method, address)
    }

    /// Serves one connection of a program.
    /// `place` ends it unless the program showed the password.
    pub async fn serve(self: Arc<Self>, stream: TokioIo<impl Stream>, place: Place) {
        let (last, place, this) = (Last::default(), Arc::new(place), self.clone());
        let stranger = place.clone();
        let answer = service_fn(move |q| {
            let knows = this.knows(&q);
            if knows {
                place.is_known();
            }
            this.clone().front(q, last.clone(), knows)
        });
        let serves = as_server(IDLE).serve_connection(stream, answer).with_upgrades();
        // What it said is read first, since that can be the password.
        tokio::select! { biased; done = serves => self.ended(done, None), _ = stranger.is_over() => {} }
    }

    fn knows(&self, q: &Request<Incoming>) -> bool {
        q.headers().get_all(PROXY_AUTHORIZATION).iter().any(|v| same(v.as_bytes(), self.key.as_bytes()))
    }

    /// Each request was told by itself, except for one that could not even be read.
    fn ended(&self, how: Result<(), hyper::Error>, target: Option<&Target>) {
        if !how.is_err_and(|e| e.is_parse() && !e.is_incomplete_message()) {
            return;
        }
        // Without its head, nobody knows where it wanted to go, nor whether it had the password. So it isn't recorded, but told.
        let Some(target) = target else { return self.ear.news(News::NotUnderstood("some host".into())) };
        self.open("", target.address("")).became(Outcome::Failed("It is no HTTP that can be read here, so it was turned away.".into()));
        self.ear.news(News::NotUnderstood(target.at()));
    }

    async fn front(self: Arc<Self>, q: Request<Incoming>, last: Last, knows: bool) -> Answer {
        if let Some(list) = self.certificates.list(q.uri().path()).filter(|_| q.method() == Method::GET && q.uri().host().is_none()) {
            // The system asks for it, which knows no password, and it says nothing about anyone.
            let mut r = Response::new(Full::new(Bytes::copy_from_slice(list)).map_err(|never: Infallible| match never {}).boxed());
            r.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/pkix-crl"));
            r.headers_mut().insert(CONNECTION, HeaderValue::from_static("close"));
            return Ok(r);
        }
        if !knows {
            let mut no = says(StatusCode::PROXY_AUTHENTICATION_REQUIRED, "This proxy only serves the commands of one session.");
            // Else somebody could keep it open without a password.
            no.headers_mut().insert(CONNECTION, HeaderValue::from_static("close"));
            no.headers_mut().insert(PROXY_AUTHENTICATE, HeaderValue::from_static("Basic realm=\"misan\""));
            return Ok(no);
        }
        let wrong = |text| Ok(says(StatusCode::BAD_REQUEST, text));
        let (host, port) = (q.uri().host().unwrap_or_default(), q.uri().port_u16());
        if q.method() == Method::CONNECT {
            let Some(target) = port.and_then(|p| Target::new(host, p)) else { return wrong("CONNECT needs a host and a port.") };
            return Ok(self.connect(q, target).await);
        }
        if q.uri().scheme_str() != Some("http") {
            return wrong("This is a proxy. It takes whole addresses that start with http://, and CONNECT for all others.");
        }
        let Some(target) = Target::new(host, port.unwrap_or(80)) else { return wrong("The host in this address can't be read.") };
        self.forward(q, target, last).await
    }

    async fn may(&self, wanted: Wanted) -> Result<To, String> {
        match &self.gate {
            Some(gate) => gate.may(&wanted).await,
            None => Ok(To::Named),
        }
    }

    async fn dial(target: &Target, to: To) -> Result<(TcpStream, SocketAddr), String> {
        let all = match to {
            To::At(all) => all,
            To::Answer(_) => vec![],
            To::Named => match timeout(ENCRYPTS, tokio::net::lookup_host((target.plain(), target.port))).await {
                Ok(Ok(all)) => all.collect(),
                _ => return Err(format!("The name {} could not be looked up.", target.host)),
            },
        };
        let mut why = format!("There is no address for {}.", target.host);
        for at in all {
            match timeout(CONNECTS, TcpStream::connect(at)).await {
                Ok(Ok(s)) => {
                    let _ = s.set_nodelay(true);
                    return Ok((s, at));
                }
                Ok(Err(e)) => why = format!("{} can't be reached: {:?}.", target.at(), e.kind()),
                Err(_) => why = format!("{} does not answer.", target.at()),
            }
        }
        Err(why)
    }

    /// Whether something may pass that nobody can look into. If not, the user is told. `what` says it for them.
    fn may_pass_unread(&self, wanted: &Wanted, what: &'static str, open: &Open) -> Result<(), String> {
        if self.gate.as_ref().is_none_or(|g| g.may_pass_unread(wanted)) {
            return Ok(());
        }
        let why = format!("nothing may pass unread here, and this was {what}");
        self.ear.news(News::Ended(format!("{}:{}", wanted.host, wanted.port), what));
        open.became(Outcome::Refused(why.clone()));
        Err(why)
    }

    /// A server that we can't come to terms with is left to the program. Behind a gate it just fails.
    /// Only one whose certificate was good for this host just now. That makes it harder to bring this about from somewhere on the way, but
    /// not impossible for somebody who lets one connection through and not the next. From then on, all depends on the check of the
    /// program itself, as without us.
    async fn needs_unread(&self, target: &Target, why: &str, at: SocketAddr, mut good: bool) {
        // It passes by the host that the program asked for, so the certificate has to be for that one.
        good &= target.name.as_deref().is_none_or(|n| n == target.plain());
        if self.gate.is_none() && !good {
            if let Ok(Ok(stream)) = timeout(CONNECTS, TcpStream::connect(at)).await {
                good = timeout(CONNECTS, self.certificates.is_good(target.plain(), stream)).await.unwrap_or(false);
            }
        }
        if self.gate.is_none() && good {
            self.unread.lock().unwrap_or_else(PoisonError::into_inner).insert((target.host.clone(), target.port));
            self.ear.news(News::NeedsUnread(target.at(), why.into()));
        } else if self.gate.is_none() {
            self.ear.news(News::NotReached(target.at(), why.into()));
        }
    }

    /// Asks the gate about a connection of which only the start is known. Gives why there is none, as the program gets it.
    async fn may_connect(&self, target: &Target, unread: Option<&'static str>, open: &Open) -> Result<To, Box<Response<Body>>> {
        let (sni, names, is_readable) = (None, vec![], unread.is_none());
        let (host, port) = (target.host.clone(), target.port);
        let wanted = Wanted { host, port, method: "CONNECT".into(), scheme: None, sni, address: target.at(), names, is_readable };
        if let Some(what) = unread {
            if let Err(why) = self.may_pass_unread(&wanted, what, open) {
                return Err(Box::new(says(StatusCode::FORBIDDEN, &format!("Not allowed: {why}"))));
            }
        }
        match self.may(wanted).await {
            Ok(To::Answer(r)) => {
                open.became(Outcome::Answered);
                let mut r = r.map(|b| Full::new(b).map_err(|never: Infallible| match never {}).boxed());
                // Anything else would count as the connection.
                if !(r.status().is_client_error() || r.status().is_server_error()) {
                    *r.status_mut() = StatusCode::FORBIDDEN;
                }
                Err(Box::new(r))
            }
            Ok(to) => Ok(to),
            Err(why) => {
                open.became(Outcome::Refused(why.clone()));
                Err(Box::new(says(StatusCode::FORBIDDEN, &format!("Not allowed: {why}"))))
            }
        }
    }

    fn passes_unread(&self, target: &Target) -> bool {
        self.unread.lock().unwrap_or_else(PoisonError::into_inner).contains(&(target.host.clone(), target.port))
    }

    /// The program wants a connection of its own to a server, nearly always an encrypted one.
    async fn connect(self: Arc<Self>, q: Request<Incoming>, target: Target) -> Response<Body> {
        let open = self.open("CONNECT", target.at());
        // If this ends before it is over, such as when the program goes away.
        open.became(Outcome::Failed("It broke off.".into()));
        let is_unread = self.passes_unread(&target);
        let to = match self.may_connect(&target, is_unread.then_some(DECLINED), &open).await {
            Ok(to) => to,
            Err(no) => return *no,
        };
        // With a gate, only a request that it lets through leads to a server. Without one, the program hears at once if there is none.
        let mut server = None;
        if self.gate.is_none() || is_unread {
            match Self::dial(&target, to).await {
                Ok((stream, at)) => server = Some((stream, at)),
                Err(why) => {
                    open.became(Outcome::Failed(why.clone()));
                    return says(StatusCode::BAD_GATEWAY, &why);
                }
            }
        }
        tokio::spawn(async move {
            let Ok(program) = hyper::upgrade::on(q).await else { return };
            let program = TokioIo::new(program);
            match server {
                Some((server, _)) if is_unread => {
                    open.became(Outcome::Unreadable("This host passes unread, since a program or the server did not come to terms with the recording.".into()));
                    pump(program, server, &open).await;
                }
                server => self.inside(program, target, server, open).await,
            }
        });
        Response::new(empty())
    }

    /// Looks at how the program begins, and reads what follows if that can be read. Without a `server`, one is connected to for the first
    /// request.
    async fn inside(self: Arc<Self>, mut program: impl Stream, target: Target, server: Option<(TcpStream, SocketAddr)>, open: Arc<Open>) {
        let mut first = [0; 1];
        let begun = match timeout(SPEAKS, program.read(&mut first)).await {
            Ok(Ok(0) | Err(_)) => return,
            Ok(Ok(_)) => &first[..],
            Err(_) => &[],
        };
        let (read, write) = tokio::io::split(program);
        let program = tokio::io::join(Cursor::new(begun.to_vec()).chain(read), write);
        if begun != [HELLO] {
            let server = match server {
                Some((server, _)) => server,
                None => {
                    // It is another question now that nobody can look into it.
                    let Ok(to) = self.may_connect(&target, Some("neither HTTP nor TLS"), &open).await else { return };
                    match Self::dial(&target, to).await {
                        Ok((server, _)) => server,
                        Err(why) => return open.became(Outcome::Failed(why)),
                    }
                }
            };
            open.became(Outcome::Unreadable("It is not encrypted in the usual way, so it can be anything.".into()));
            return pump(program, server, &open).await;
        }
        let Ok(Ok(hello)) = timeout(ENCRYPTS, LazyConfigAcceptor::new(Acceptor::default(), program)).await else { return };
        // The program checks our certificate by this name, so the one of the server has to be for the same.
        let sni = hello.client_hello().server_name().map(str::to_lowercase);
        let name = sni.clone().unwrap_or_else(|| target.plain().to_string());
        let last = Last::default();
        let encrypted = Target { name: Some(name.clone()), sni, ..target.clone() };
        if let Some((server, at)) = server {
            let checked = match timeout(ENCRYPTS, self.certificates.connect(&name, server)).await {
                Ok(done) => done,
                Err(_) => Err(Fault::Other("it did not start to encrypt".into())),
            };
            match checked {
                Ok(server) => {
                    if let Ok(to) = shake(server).await {
                        *last.lock().await = Some(Line { target: encrypted.clone(), at, to });
                    }
                }
                Err(fault) => {
                    let (why, alert) = match fault {
                        Fault::Certificate(why) => {
                            self.ear.news(News::BadCertificate(target.at(), why.clone()));
                            (format!("The certificate of the server was refused: {why}."), 42)
                        }
                        Fault::Unlike(why, good) => {
                            self.needs_unread(&encrypted, &why, at, good).await;
                            (format!("There is no encrypted connection to the server: {why}."), 80)
                        }
                        Fault::Other(why) => (format!("There is no encrypted connection to the server: {why}."), 80),
                    };
                    open.became(Outcome::Failed(why));
                    // The program hears that it is about the certificate, or an error inside. Nothing it wanted to send went out.
                    let mut io = hello.io;
                    let _ = io.write_all(&[0x15, 3, 3, 0, 2, 2, alert]).await;
                    let _ = io.shutdown().await;
                    return;
                }
            }
        }
        let config = match self.certificates.of(&name) {
            Ok(config) => config,
            Err(why) => return open.became(Outcome::Failed(why)),
        };
        let program = match timeout(ENCRYPTS, hello.into_stream(config)).await {
            Ok(Ok(program)) => program,
            // Some say why, others just go. So it can also be one that was stopped at this moment, which costs only the record.
            Ok(Err(_)) => return self.declined(&target, &encrypted, &open),
            Err(_) => return,
        };
        let (mut program, mut first) = (program, [0; 1]);
        let begun = match self.leaves_silently {
            false => &[][..],
            true => match timeout(LEAVES, program.read(&mut first)).await {
                Ok(Ok(0) | Err(_)) => return self.declined(&target, &encrypted, &open),
                Ok(Ok(_)) => &first[..],
                Err(_) => &[],
            },
        };
        let (read, write) = tokio::io::split(program);
        let program = tokio::io::join(Cursor::new(begun.to_vec()).chain(read), write);
        // From here on, each request is told by itself.
        open.forget();
        let (this, goes_to) = (self.clone(), encrypted.clone());
        let answer = service_fn(move |q| {
            let (this, target, last) = (this.clone(), goes_to.clone(), last.clone());
            async move {
                if q.method() == Method::CONNECT {
                    return Ok(says(StatusCode::BAD_REQUEST, "A CONNECT inside of another one is not passed on."));
                }
                this.forward(q, target, last).await
            }
        });
        let done = as_server(IDLE).serve_connection(TokioIo::new(program), answer).with_upgrades().await;
        self.ended(done, Some(&encrypted));
    }

    /// A program did not take our certificate for this host.
    fn declined(&self, target: &Target, encrypted: &Target, open: &Open) {
        let (host, port, names, sni) = (target.host.clone(), target.port, vec![], encrypted.sni.clone());
        let wanted = Wanted { host, port, method: "CONNECT".into(), scheme: None, sni, address: target.at(), names, is_readable: false };
        if self.may_pass_unread(&wanted, DECLINED, open).is_err() {
            return;
        }
        // The certificate was good for that name, and nobody knows about this host.
        if encrypted.name.as_deref() != Some(target.plain()) {
            let why = "a program did not take the certificate of the recording, and asked by another name";
            self.ear.news(News::NotReached(target.at(), why.into()));
            return open.became(Outcome::Failed("A program did not take the certificate of the recording.".into()));
        }
        self.unread.lock().unwrap_or_else(PoisonError::into_inner).insert((target.host.clone(), target.port));
        self.ear.news(News::PassesUnread(target.at()));
        open.became(Outcome::Unreadable("A program did not take the certificate of the recording. The next try passes unread.".into()));
    }

    /// A new connection to a server for one request.
    async fn line(&self, target: &Target, to: To) -> Result<Line, Fault> {
        let (stream, at) = Self::dial(target, to).await.map_err(Fault::Other)?;
        let failed = |why| format!("There is no encrypted connection to the server: {why}.");
        let to = match &target.name {
            None => shake(stream).await,
            Some(name) => match timeout(ENCRYPTS, self.certificates.connect(name, stream)).await {
                Ok(Ok(stream)) => shake(stream).await,
                Ok(Err(Fault::Certificate(why))) => {
                    self.ear.news(News::BadCertificate(target.at(), why.clone()));
                    return Err(Fault::Certificate(format!("The certificate of the server was refused: {why}.")));
                }
                Ok(Err(Fault::Unlike(why, good))) => {
                    self.needs_unread(target, &why, at, good).await;
                    return Err(Fault::Other(failed(why)));
                }
                Ok(Err(Fault::Other(why))) => return Err(Fault::Other(failed(why))),
                Err(_) => return Err(Fault::Other(failed("it did not start to encrypt".into()))),
            },
        };
        let to = to.map_err(|_| Fault::Other(format!("The connection to {} broke off.", target.at())))?;
        Ok(Line { target: target.clone(), at, to })
    }

    /// Passes one request on, and its answer back.
    async fn forward(self: Arc<Self>, mut q: Request<Incoming>, target: Target, last: Last) -> Answer {
        let path = q.uri().path_and_query().map_or("/", |p| p.as_str()).to_string();
        let address = target.address(&path);
        let open = self.open(q.method().as_str(), address.clone());
        // If this ends before it is over, such as when the program goes away.
        open.became(Outcome::Failed("It broke off before there was an answer.".into()));
        let is_wanted = is_socket(q.headers());
        let is_chunked = q.headers().contains_key(TRANSFER_ENCODING);
        without_hops(q.headers_mut(), is_wanted);
        // Else the body of a GET would be left out.
        if is_chunked {
            q.headers_mut().insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        }
        let mut names: Vec<String> = q.headers().get_all(HOST).iter().map(|h| host_of(&String::from_utf8_lossy(h.as_bytes()))).collect();
        names.extend(target.name.clone());
        names.retain(|n| n != &target.host && n != target.plain());
        names.dedup();
        open.reads(Way::Sent, q.headers().clone());
        let scheme = Some(if target.name.is_some() { "https" } else { "http" });
        let (host, port, method, sni) = (target.host.clone(), target.port, q.method().to_string(), target.sni.clone());
        let wanted = Wanted { host, port, method, scheme, sni, address, names, is_readable: !is_wanted };
        if is_wanted {
            if let Err(why) = self.may_pass_unread(&wanted, "a WebSocket", &open) {
                return Ok(says(StatusCode::FORBIDDEN, &format!("Not allowed: {why}")));
            }
        }
        let to = match self.may(wanted).await {
            Ok(To::Answer(r)) => {
                open.became(Outcome::Answered);
                open.with(|p| p.status = Some(r.status().as_u16()));
                open.reads(Way::Got, r.headers().clone());
                let r = r.map(|b| Tee::new(Full::new(b), &open, Way::Got));
                return Ok(r.map(|b| b.map_err(|never: Infallible| match never {}).boxed()));
            }
            Ok(to) => to,
            Err(why) => {
                open.became(Outcome::Refused(why.clone()));
                return Ok(says(StatusCode::FORBIDDEN, &format!("Not allowed: {why}")));
            }
        };
        // To the server itself, not to a proxy.
        *q.uri_mut() = path.parse::<Uri>().unwrap_or_default();
        if q.headers().get(HOST).is_none() {
            let host = target.address("");
            let host = host.split_once("://").and_then(|(_, h)| h.parse().ok());
            host.into_iter().for_each(|h| drop(q.headers_mut().insert(HOST, h)));
        }
        let program = is_wanted.then(|| hyper::upgrade::on(&mut q));
        let mut q = q.map(|b| Tee::new(b, &open, Way::Sent));
        *q.version_mut() = hyper::Version::HTTP_11;
        // One request after the other, so nobody else waits for this.
        let mut line = last.lock().await;
        let may_go = |l: &Line| l.target == target && match &to { To::At(all) => all.contains(&l.at), _ => true };
        let mut used = line.take().filter(may_go);
        let (mut l, r) = loop {
            if let Some(l) = &mut used {
                if l.to.ready().await.is_err() {
                    used = None;
                }
            }
            let was_used = used.is_some();
            let mut l = match used.take() {
                Some(l) => l,
                None => match self.line(&target, to.clone()).await {
                    Ok(l) => l,
                    Err(Fault::Other(why) | Fault::Unlike(why, _)) => {
                        open.became(Outcome::Failed(why.clone()));
                        return Ok(says(StatusCode::BAD_GATEWAY, &why));
                    }
                    // Not as an answer, which many programs would take for that of the server.
                    Err(Fault::Certificate(why)) => {
                        open.became(Outcome::Failed(why.clone()));
                        return Err(Broke(why));
                    }
                },
            };
            match l.to.try_send_request(q).await {
                Ok(r) => break (l, r),
                // The server had closed the connection before anything of this went out.
                Err(mut e) if was_used && e.message().is_some() => q = e.take_message().expect("it was just there"),
                Err(e) => {
                    let e = e.into_error();
                    if target.name.is_some() && wants_certificate(&e) {
                        self.needs_unread(&target, "the server wants a certificate of the program", l.at, true).await;
                    }
                    open.became(Outcome::Failed("The server broke off the connection without an answer.".into()));
                    return Err(Broke(e.to_string()));
                }
            }
        };
        let mut r: Response<Incoming> = r;
        open.with(|p| (p.status, p.outcome) = (Some(r.status().as_u16()), Outcome::Read));
        if r.status() == StatusCode::SWITCHING_PROTOCOLS {
            let Some(program) = program.filter(|_| is_socket(r.headers())) else {
                open.became(Outcome::Failed("The server switched to something that nobody asked for.".into()));
                return Ok(says(StatusCode::BAD_GATEWAY, "The server switched to something that nobody asked for."));
            };
            open.became(Outcome::Unreadable("A WebSocket. Only how it began can be read.".into()));
            let server = hyper::upgrade::on(&mut r);
            without_hops(r.headers_mut(), true);
            open.half(Way::Sent, |h| h.body = None);
            open.half(Way::Got, |h| h.headers = r.headers().clone());
            tokio::spawn(async move {
                // Else the connection to the server would end here.
                let _line = l;
                let (Ok(program), Ok(server)) = futures::join!(program, server) else { return };
                pump(TokioIo::new(program), TokioIo::new(server), &open).await;
            });
            return Ok(r.map(|_| empty()));
        }
        without_hops(r.headers_mut(), false);
        open.reads(Way::Got, r.headers().clone());
        l.target = target;
        *line = Some(l);
        Ok(r.map(|b| Tee::new(b, &open, Way::Got).boxed()))
    }
}

/// The host in such a header, without its port. One that is no host stays as it is, so that it counts as another name.
fn host_of(header: &str) -> String {
    let is_host = header.chars().all(|c| c.is_ascii_alphanumeric() || "-_.[]:".contains(c));
    let url = Url::parse(&format!("http://{header}/")).ok().filter(|_| is_host);
    url.and_then(|u| Some(u.host_str()?.trim_end_matches('.').to_string())).unwrap_or_else(|| header.into())
}

fn as_server(waits: Duration) -> hyper::server::conn::http1::Builder {
    let mut b = hyper::server::conn::http1::Builder::new();
    b.preserve_header_case(true).max_headers(HEADERS).timer(TokioTimer::new()).header_read_timeout(waits);
    // Only what the server itself sent.
    b.auto_date_header(false);
    b
}

/// Whether the server wants a certificate of the program, which only that has. It can say so after the encryption has begun.
fn wants_certificate(e: &hyper::Error) -> bool {
    let alert = |e: &rustls::Error| matches!(e, rustls::Error::AlertReceived(AlertDescription::CertificateRequired | AlertDescription::HandshakeFailure | AlertDescription::BadCertificate));
    let mut why = std::error::Error::source(e);
    while let Some(e) = why {
        let inner = e.downcast_ref::<std::io::Error>().and_then(|e| e.get_ref()).and_then(|e| e.downcast_ref::<rustls::Error>());
        if inner.is_some_and(alert) {
            return true;
        }
        why = e.source();
    }
    false
}

/// Starts to speak HTTP with a server. It takes answers that are a little wrong, as most programs do.
async fn shake(stream: impl Stream) -> Result<SendRequest<Tee<Incoming>>, hyper::Error> {
    let (to, work) = client::Builder::new()
        .preserve_header_case(true)
        .max_headers(HEADERS)
        .allow_spaces_after_header_name_in_responses(true)
        .allow_obsolete_multiline_headers_in_responses(true)
        .ignore_invalid_headers_in_responses(true)
        .handshake(TokioIo::new(stream))
        .await?;
    tokio::spawn(work.with_upgrades());
    Ok(to)
}

/// Passes on what comes from either side until both are done, and only counts it.
async fn pump(program: impl Stream, server: impl Stream, open: &Open) {
    async fn one(mut from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin, open: &Open, way: Way) -> std::io::Result<()> {
        let mut piece = vec![0; 16 << 10];
        loop {
            let n = from.read(&mut piece).await?;
            if n == 0 {
                open.half(way, |h| h.whole = true);
                return to.shutdown().await;
            }
            to.write_all(&piece[..n]).await?;
            to.flush().await?;
            open.counts(way, n);
        }
    }
    let ((from_program, to_program), (from_server, to_server)) = (tokio::io::split(program), tokio::io::split(server));
    let _ = futures::future::try_join(one(from_program, to_server, open, Way::Sent), one(from_server, to_program, open, Way::Got)).await;
}
