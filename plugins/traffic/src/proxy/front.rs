//! The side of the proxy that programs see, for whoever answers the requests himself. It never connects to anything: each request is
//! read as a whole and handed over, and what comes back is the answer. Nothing passes unread, so what is no HTTP or can't be opened ends.
//!
//! The certificate of the real server is for the one who answers to check, before he sends anything there.

use super::certificates::Certificates;
use super::pass::{says, Target};
use bytes::Bytes;
use futures::future::BoxFuture;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{HeaderMap, HeaderValue, CONTENT_LENGTH, EXPECT, HOST, PROXY_AUTHORIZATION, TRANSFER_ENCODING};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::convert::Infallible;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::rustls::server::Acceptor;
use tokio_rustls::LazyConfigAcceptor;

/// How long a program gets for each step before its request is there.
const WAITS: Duration = Duration::from_secs(30);
/// Between two neighbours only. An `Upgrade` stays, so that whoever answers can refuse it.
const HOPS: [&str; 6] = ["connection", "keep-alive", "proxy-connection", "proxy-authenticate", "te", "trailer"];

/// A connection that becomes one to this server.
type Tunnel = (hyper::upgrade::OnUpgrade, Target, Option<TcpStream>);

/// One request of a program.
#[derive(Clone, Debug)]
pub struct Asked {
    pub method: String,
    /// The whole address: where the program connected to, and the path. `Host` and the name in the encryption are the same, or it ended here.
    pub address: String,
    /// Without those between the program and this, and without the ones that follow from the address and the body.
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

/// What a program gets.
#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    /// A short text, such as why something was not sent.
    pub fn text(status: u16, text: &str) -> Reply {
        let headers = HeaderMap::from_iter([(hyper::header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))]);
        Reply { status, headers, body: format!("{text}\n").into_bytes() }
    }
}

/// Whoever answers in the place of the servers.
pub trait Answers: Send + Sync {
    /// Whether an encrypted connection to this server may begin, by its address such as `https://example.com:443/`. Asked before the
    /// program gets a certificate. The error says why not.
    fn begins(&self, address: &str) -> Result<(), String>;
    fn answer(&self, asked: Asked) -> BoxFuture<'_, Reply>;
    /// A connection of the one who answers for a CONNECT to this host, as the program wrote it, and port. What passes on it is read by
    /// nobody. The error is the status and the reason. By default there is none, and only what can be read passes.
    fn opens<'a>(&'a self, _host: &'a str, _port: u16) -> Option<BoxFuture<'a, Result<TcpStream, (u16, String)>>> {
        None
    }
}

/// Reads the requests of programs. Connections can come from anywhere, such as from a container.
pub struct Front {
    certificates: Certificates,
    /// The largest body that a program can send.
    most: usize,
}

impl Front {
    pub fn new(most: usize) -> io::Result<Front> {
        Ok(Front { certificates: Certificates::new(vec![], None).map_err(io::Error::other)?, most })
    }

    /// The certificate of the authority, as text. Programs have to trust it.
    pub fn authority(&self) -> &str {
        self.certificates.authority()
    }

    /// Serves one connection until its end.
    pub async fn serve<S>(self: Arc<Self>, stream: S, to: Arc<dyn Answers>)
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        // What follows a CONNECT is served in here too, not in a task of its own. So nothing goes on once nobody waits for this any more.
        let tunnel: Arc<Mutex<Option<Tunnel>>> = Arc::default();
        let (this, last, answers) = (self.clone(), tunnel.clone(), to.clone());
        let answer = service_fn(move |q| this.clone().front(q, answers.clone(), last.clone()));
        // How it ends is no matter.
        let _ = http1().serve_connection(TokioIo::new(stream), answer).with_upgrades().await;
        let next = tunnel.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some((program, target, server)) = next {
            let Ok(Ok(program)) = timeout(WAITS, program).await else { return };
            let mut program = TokioIo::new(program);
            match server {
                Some(mut server) => _ = tokio::io::copy_bidirectional(&mut program, &mut server).await,
                None => self.inside(program, target, to).await,
            }
        }
    }

    async fn front(self: Arc<Self>, q: Request<Incoming>, to: Arc<dyn Answers>, last: Arc<Mutex<Option<Tunnel>>>) -> Result<Response<Full<Bytes>>, Infallible> {
        let wrong = |text| Ok(plain(StatusCode::BAD_REQUEST, text));
        let (host, port) = (q.uri().host().unwrap_or_default().to_string(), q.uri().port_u16());
        if q.method() == Method::CONNECT {
            let Some(target) = port.and_then(|p| Target::new(&host, p)) else { return wrong("CONNECT needs a host and a port.") };
            if let Some(opens) = to.opens(&host, target.port) {
                return Ok(match opens.await {
                    Ok(server) => {
                        *last.lock().unwrap_or_else(PoisonError::into_inner) = Some((hyper::upgrade::on(q), target, Some(server)));
                        Response::new(Full::default())
                    }
                    Err((status, why)) => plain(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), &why),
                });
            }
            // As it was written, so that no other spelling of a host counts as the one that it stands for.
            if let Err(why) = to.begins(&format!("https://{host}:{}/", target.port)) {
                return Ok(plain(StatusCode::FORBIDDEN, &format!("Not allowed: {why}")));
            }
            *last.lock().unwrap_or_else(PoisonError::into_inner) = Some((hyper::upgrade::on(q), target, None));
            return Ok(Response::new(Full::default()));
        }
        if q.uri().scheme_str() != Some("http") {
            return wrong("This is a proxy. It takes whole addresses that start with http://, and CONNECT for all others.");
        }
        let start = format!("http://{host}:{}", port.unwrap_or(80));
        Ok(self.one(q, start, &*to).await)
    }

    /// Opens what is in a connection. Only encryption with the name of the server that it was asked for is taken.
    async fn inside(self: Arc<Self>, program: impl AsyncRead + AsyncWrite + Send + Unpin + 'static, target: Target, to: Arc<dyn Answers>) {
        let Ok(Ok(hello)) = timeout(WAITS, LazyConfigAcceptor::new(Acceptor::default(), program)).await else { return };
        let name = hello.client_hello().server_name().map(str::to_lowercase);
        // Without a name, it takes what the certificate says about the address.
        if name.is_some_and(|n| n != target.plain()) {
            return;
        }
        let Ok(config) = self.certificates.of(target.plain()) else { return };
        let Ok(Ok(program)) = timeout(WAITS, hello.into_stream(config)).await else { return };
        let start = format!("https://{}", target.at());
        let answer = service_fn(move |q: Request<Incoming>| {
            let (this, start, to) = (self.clone(), start.clone(), to.clone());
            async move {
                if q.method() == Method::CONNECT || q.uri().scheme().is_some() {
                    return Ok::<_, Infallible>(plain(StatusCode::BAD_REQUEST, "In here, a request names only a path."));
                }
                Ok(this.one(q, start, &*to).await)
            }
        });
        let _ = http1().serve_connection(TokioIo::new(program), answer).await;
    }

    async fn one(&self, q: Request<Incoming>, start: String, to: &dyn Answers) -> Response<Full<Bytes>> {
        let (mut head, body) = q.into_parts();
        let names: Vec<_> = head.headers.get_all(HOST).iter().map(HeaderValue::as_bytes).collect();
        if names.len() > 1 || names.iter().any(|n| !is_same(&String::from_utf8_lossy(n), &start)) {
            return plain(StatusCode::FORBIDDEN, "Not allowed: the Host header names another server than the one that is connected to.");
        }
        let body = match timeout(WAITS, Limited::new(body, self.most).collect()).await {
            Ok(Ok(body)) => body.to_bytes().to_vec(),
            Ok(Err(_)) => return plain(StatusCode::PAYLOAD_TOO_LARGE, &format!("What was sent is damaged or larger than {} bytes.", self.most)),
            Err(_) => return plain(StatusCode::REQUEST_TIMEOUT, "What was to be sent did not come."),
        };
        let named = head.headers.get_all("connection").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(','));
        let named: Vec<_> = named.map(|n| n.trim().to_lowercase()).filter(|n| n != "upgrade").collect();
        for n in named.iter().map(String::as_str).chain(HOPS) {
            head.headers.remove(n);
        }
        // Hyper asked for the body by itself.
        for n in [HOST, CONTENT_LENGTH, TRANSFER_ENCODING, PROXY_AUTHORIZATION, EXPECT] {
            head.headers.remove(n);
        }
        let path = head.uri.path_and_query().map_or("/", |p| p.as_str());
        let path = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
        let is_head = head.method == Method::HEAD;
        let asked = Asked { method: head.method.to_string(), address: format!("{start}{path}"), headers: head.headers, body };
        let reply = to.answer(asked).await;
        let size = reply.headers.get(CONTENT_LENGTH).filter(|_| is_head).cloned();
        let mut r = Response::new(Full::new(Bytes::from(if is_head { vec![] } else { reply.body })));
        *r.status_mut() = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY);
        *r.headers_mut() = reply.headers;
        for n in HOPS.into_iter().chain(["transfer-encoding", "content-length", "upgrade"]) {
            r.headers_mut().remove(n);
        }
        // For a HEAD, this says how much a GET would bring.
        size.into_iter().for_each(|s| drop(r.headers_mut().insert(CONTENT_LENGTH, s)));
        r
    }
}

fn http1() -> hyper::server::conn::http1::Builder {
    let mut b = hyper::server::conn::http1::Builder::new();
    b.preserve_header_case(true).timer(TokioTimer::new()).header_read_timeout(WAITS);
    b
}

fn plain(status: StatusCode, text: &str) -> Response<Full<Bytes>> {
    let (head, _) = says(status, "").into_parts();
    Response::from_parts(head, Full::new(Bytes::from(format!("{text}\n"))))
}

/// Whether a `Host` header names the server of this address, letter by letter but for the usual port and the case.
fn is_same(name: &str, start: &str) -> bool {
    let (scheme, place) = start.split_once("://").unwrap_or_default();
    let usual = if scheme == "https" { ":443" } else { ":80" };
    let bare = |t: &str| t.trim().to_lowercase().strip_suffix(usual).map_or_else(|| t.trim().to_lowercase(), String::from);
    bare(name) == bare(place)
}
