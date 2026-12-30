//! Takes the requests of programs and passes them on.

use super::certificates::{Certificates, Fault};
use super::exchange::{Open, Outcome, Tee, Way};
use super::{Ear, Gate, News, To, Wanted};
use base64::prelude::{Engine, BASE64_STANDARD};
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::body::Incoming;
use hyper::client::conn::http1::{self as client, SendRequest};
use hyper::header::{HeaderMap, HeaderName, HeaderValue, CONNECTION, CONTENT_TYPE, EXPECT, HOST, PROXY_AUTHENTICATE, PROXY_AUTHORIZATION, UPGRADE};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::TokioIo;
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
/// How a TLS connection begins.
const HELLO: u8 = 0x16;
/// Only between two neighbours, so not passed on.
const HOPS: [&str; 7] = ["connection", "keep-alive", "proxy-connection", "proxy-authenticate", "te", "transfer-encoding", "upgrade"];

type Body = BoxBody<Bytes, hyper::Error>;
/// An error ends the connection, as a server would that broke it off.
type Answer = Result<Response<Body>, hyper::Error>;

pub struct Pass {
    ear: Arc<dyn Ear>,
    gate: Option<Arc<dyn Gate>>,
    certificates: Certificates,
    /// What the header with the password has to say.
    key: String,
    /// Hosts for which a program did not take our certificate.
    unread: Mutex<HashSet<(String, u16)>>,
    room: Arc<AtomicUsize>,
}

/// A server that a program names.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Target {
    /// In small letters, an IPv6 address in brackets.
    host: String,
    pub(super) port: u16,
    /// The name that the certificate has to be for, if the connection is encrypted.
    name: Option<String>,
}

impl Target {
    /// By the rules for addresses, so that each spelling of a host becomes the same one.
    pub(super) fn new(host: &str, port: u16) -> Option<Target> {
        let url = Url::parse(&format!("http://{host}:{port}/")).ok()?;
        let whole = url.path() == "/" && url.username().is_empty() && url.password().is_none();
        let host = url.host_str().filter(|_| whole)?.trim_end_matches('.').to_string();
        (!host.is_empty() && port > 0).then_some(Target { host, port, name: None })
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

trait Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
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
    pub fn new(ear: Arc<dyn Ear>, gate: Option<Arc<dyn Gate>>, certificates: Certificates, key: &str) -> Pass {
        let key = format!("Basic {}", BASE64_STANDARD.encode(key));
        Pass { ear, gate, certificates, key, unread: Mutex::default(), room: Arc::default() }
    }

    fn open(&self, method: &str, address: String) -> Arc<Open> {
        Open::new(self.ear.clone(), self.room.clone(), method, address)
    }

    /// Serves one connection of a program.
    pub async fn serve(self: Arc<Self>, stream: TokioIo<TcpStream>) {
        let last = Last::default();
        let answer = service_fn(move |q| self.clone().front(q, last.clone()));
        let server = hyper::server::conn::http1::Builder::new().preserve_header_case(true).serve_connection(stream, answer);
        // How it ends is no matter: each request on it was told.
        let _ = server.with_upgrades().await;
    }

    async fn front(self: Arc<Self>, q: Request<Incoming>, last: Last) -> Answer {
        let knows = q.headers().get_all(PROXY_AUTHORIZATION).iter().any(|v| same(v.as_bytes(), self.key.as_bytes()));
        if !knows {
            let mut no = says(StatusCode::PROXY_AUTHENTICATION_REQUIRED, "This proxy only serves the commands of one session.");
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

    /// The program wants a connection of its own to a server, nearly always an encrypted one.
    async fn connect(self: Arc<Self>, q: Request<Incoming>, target: Target) -> Response<Body> {
        let wanted = Wanted { host: target.host.clone(), port: target.port, method: "CONNECT".into(), address: target.at(), names: vec![] };
        let open = self.open("CONNECT", target.at());
        // If this ends before it is over, such as when the program goes away.
        open.became(Outcome::Failed("It broke off.".into()));
        let to = match self.may(wanted).await {
            Ok(to) => to,
            Err(why) => {
                open.became(Outcome::Refused(why.clone()));
                return says(StatusCode::FORBIDDEN, &format!("Not allowed: {why}"));
            }
        };
        let (stream, at) = match Self::dial(&target, to).await {
            Ok(s) => s,
            Err(why) => {
                open.became(Outcome::Failed(why.clone()));
                return says(StatusCode::BAD_GATEWAY, &why);
            }
        };
        tokio::spawn(async move {
            let Ok(program) = hyper::upgrade::on(q).await else { return };
            self.inside(TokioIo::new(program), target, stream, at, open).await;
        });
        Response::new(empty())
    }

    /// Looks at how the program begins, and reads what follows if that can be read.
    async fn inside(self: Arc<Self>, mut program: impl Stream, target: Target, server: TcpStream, at: SocketAddr, open: Arc<Open>) {
        let place = (target.host.clone(), target.port);
        let is_unread = self.unread.lock().unwrap_or_else(PoisonError::into_inner).contains(&place);
        if is_unread {
            open.became(Outcome::Unreadable("A program did not take the certificate of the recording for this host.".into()));
            return pump(program, server, &open).await;
        }
        let mut first = [0; 1];
        let begun = match timeout(SPEAKS, program.read(&mut first)).await {
            Ok(Ok(0) | Err(_)) => return,
            Ok(Ok(_)) => &first[..],
            Err(_) => &[],
        };
        let (read, write) = tokio::io::split(program);
        let program = tokio::io::join(Cursor::new(begun.to_vec()).chain(read), write);
        if begun != [HELLO] {
            open.became(Outcome::Unreadable("It is not encrypted in the usual way, so it can be anything.".into()));
            return pump(program, server, &open).await;
        }
        let Ok(Ok(hello)) = timeout(ENCRYPTS, LazyConfigAcceptor::new(Acceptor::default(), program)).await else { return };
        // The program checks our certificate by this name, so the one of the server has to be for the same.
        let name = hello.client_hello().server_name().map_or_else(|| target.plain().to_string(), str::to_lowercase);
        let checked = match timeout(ENCRYPTS, self.certificates.connect(&name, server)).await {
            Ok(done) => done,
            Err(_) => Err(Fault::Other("it did not start to encrypt".into())),
        };
        let server = match checked {
            Ok(server) => server,
            Err(fault) => {
                let (why, alert) = match fault {
                    Fault::Certificate(why) => {
                        self.ear.news(News::BadCertificate(target.at(), why.clone()));
                        (format!("The certificate of the server was refused: {why}."), 42)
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
        };
        let config = match self.certificates.of(&name) {
            Ok(config) => config,
            Err(why) => return open.became(Outcome::Failed(why)),
        };
        let program = match timeout(ENCRYPTS, hello.into_stream(config)).await {
            Ok(Ok(program)) => program,
            // Some say why, others just go. So it can also be one that was stopped at this moment, which costs only the record.
            Ok(Err(_)) => {
                self.unread.lock().unwrap_or_else(PoisonError::into_inner).insert(place);
                self.ear.news(News::PassesUnread(target.at()));
                return open.became(Outcome::Unreadable("A program did not take the certificate of the recording. The next try passes unread.".into()));
            }
            Err(_) => return,
        };
        // From here on, each request is told by itself.
        open.forget();
        let target = Target { name: Some(name), ..target };
        let last = Last::default();
        if let Ok(to) = shake(server).await {
            *last.lock().await = Some(Line { target: target.clone(), at, to });
        }
        let answer = service_fn(move |q| {
            let (this, target, last) = (self.clone(), target.clone(), last.clone());
            async move {
                if q.method() == Method::CONNECT {
                    return Ok(says(StatusCode::BAD_REQUEST, "A CONNECT inside of another one is not passed on."));
                }
                this.forward(q, target, last).await
            }
        });
        let server = hyper::server::conn::http1::Builder::new().preserve_header_case(true).serve_connection(TokioIo::new(program), answer);
        let _ = server.with_upgrades().await;
    }

    /// A new connection to a server for one request.
    async fn line(&self, target: &Target, to: To) -> Result<Line, String> {
        let (stream, at) = Self::dial(target, to).await?;
        let failed = |why| format!("There is no encrypted connection to the server: {why}.");
        let to = match &target.name {
            None => shake(stream).await,
            Some(name) => match timeout(ENCRYPTS, self.certificates.connect(name, stream)).await {
                Ok(Ok(stream)) => shake(stream).await,
                Ok(Err(Fault::Certificate(why))) => {
                    self.ear.news(News::BadCertificate(target.at(), why.clone()));
                    return Err(format!("The certificate of the server was refused: {why}."));
                }
                Ok(Err(Fault::Other(why))) => return Err(failed(why)),
                Err(_) => return Err(failed("it did not start to encrypt".into())),
            },
        };
        let to = to.map_err(|_| format!("The connection to {} broke off.", target.at()))?;
        Ok(Line { target: target.clone(), at, to })
    }

    /// Passes one request on, and its answer back.
    async fn forward(self: Arc<Self>, mut q: Request<Incoming>, target: Target, last: Last) -> Answer {
        let path = q.uri().path_and_query().map_or("/", |p| p.as_str()).to_string();
        let address = target.address(&path);
        let open = self.open(q.method().as_str(), address.clone());
        let is_wanted = is_socket(q.headers());
        without_hops(q.headers_mut(), is_wanted);
        let mut names: Vec<String> = q.headers().get_all(HOST).iter().map(|h| host_of(&String::from_utf8_lossy(h.as_bytes()))).collect();
        names.extend(target.name.clone());
        names.retain(|n| n != &target.host && n != target.plain());
        names.dedup();
        open.reads(Way::Sent, q.headers().clone());
        let wanted = Wanted { host: target.host.clone(), port: target.port, method: q.method().to_string(), address, names };
        let to = match self.may(wanted).await {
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
        let may_go = |l: &Line| l.target == target && match &to { To::Named => true, To::At(all) => all.contains(&l.at) };
        let mut used = line.take().filter(may_go);
        let (mut l, r) = loop {
            if let Some(l) = &mut used {
                if l.to.ready().await.is_err() {
                    used = None;
                }
            }
            let mut l = match used.take() {
                Some(l) => l,
                None => match self.line(&target, to.clone()).await {
                    Ok(l) => l,
                    Err(why) => {
                        open.became(Outcome::Failed(why.clone()));
                        return Ok(says(StatusCode::BAD_GATEWAY, &why));
                    }
                },
            };
            match l.to.try_send_request(q).await {
                Ok(r) => break (l, r),
                // The server had closed the connection before anything of this went out.
                Err(mut e) if e.message().is_some() => q = e.take_message().expect("it was just there"),
                Err(e) => {
                    open.became(Outcome::Failed("The server broke off the connection without an answer.".into()));
                    return Err(e.into_error());
                }
            }
        };
        let mut r: Response<Incoming> = r;
        open.with(|p| p.status = Some(r.status().as_u16()));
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

/// The host in such a header, without its port.
fn host_of(header: &str) -> String {
    let url = Url::parse(&format!("http://{}/", header.trim()));
    url.ok().and_then(|u| Some(u.host_str()?.trim_end_matches('.').to_string())).unwrap_or_else(|| header.into())
}

/// Starts to speak HTTP with a server.
async fn shake(stream: impl Stream) -> Result<SendRequest<Tee<Incoming>>, hyper::Error> {
    let (to, work) = client::Builder::new().preserve_header_case(true).handshake(TokioIo::new(stream)).await?;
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
