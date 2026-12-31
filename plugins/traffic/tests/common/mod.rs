//! Servers with certificates of every kind, and curl as a program that uses the proxy.
#![allow(dead_code)]

use base64::prelude::{Engine, BASE64_STANDARD};
use misan_plugin_traffic::proxy::{Ear, News, Options, Passed, Proxy};
use rcgen::{date_time_ymd, BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// An authority that a test trusts, or doesn't.
pub struct Authority {
    issuer: Issuer<'static, KeyPair>,
    pub root: CertificateDer<'static>,
}

impl Authority {
    pub fn new() -> Authority {
        let mut p = CertificateParams::new(vec![]).unwrap();
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        p.distinguished_name.push(DnType::CommonName, "an authority");
        let key = KeyPair::generate().unwrap();
        let root = p.self_signed(&key).unwrap().der().clone();
        Authority { issuer: Issuer::new(p, key), root }
    }

    /// A certificate for this name that ends in this year.
    pub fn server(&self, name: &str, ends: i32) -> Arc<ServerConfig> {
        let mut p = CertificateParams::new(vec![name.to_string()]).unwrap();
        (p.not_before, p.not_after) = (date_time_ymd(2020, 1, 1), date_time_ymd(ends, 1, 1));
        let key = KeyPair::generate().unwrap();
        config(p.signed_by(&key, &self.issuer).unwrap().der().clone(), key)
    }
}

/// A certificate that nobody vouches for.
pub fn self_signed(name: &str) -> Arc<ServerConfig> {
    let key = KeyPair::generate().unwrap();
    config(CertificateParams::new(vec![name.to_string()]).unwrap().self_signed(&key).unwrap().der().clone(), key)
}

fn config(certificate: CertificateDer<'static>, key: KeyPair) -> Arc<ServerConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let c = ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
    Arc::new(c.with_no_client_auth().with_single_cert(vec![certificate], key).unwrap())
}

/// A server on this computer. It ends each connection after one answer, unless that says `keep-alive`.
pub struct Server {
    pub at: SocketAddr,
    pub connections: Arc<AtomicUsize>,
    /// What it got, whole.
    pub requests: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Server {
    pub fn plain(answer: impl Fn(&[u8]) -> Vec<u8> + Send + Sync + 'static) -> Server {
        Server::start(None, answer)
    }

    pub fn tls(config: Arc<ServerConfig>, answer: impl Fn(&[u8]) -> Vec<u8> + Send + Sync + 'static) -> Server {
        Server::start(Some(config), answer)
    }

    fn start(tls: Option<Arc<ServerConfig>>, answer: impl Fn(&[u8]) -> Vec<u8> + Send + Sync + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let s = Server { at: listener.local_addr().unwrap(), connections: Arc::default(), requests: Arc::default() };
        let (connections, requests, answer) = (s.connections.clone(), s.requests.clone(), Arc::new(answer));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                connections.fetch_add(1, Ordering::SeqCst);
                let (tls, requests, answer) = (tls.clone(), requests.clone(), answer.clone());
                std::thread::spawn(move || match tls {
                    None => talk(stream, &requests, &*answer),
                    Some(c) => talk(StreamOwned::new(ServerConnection::new(c).unwrap(), stream), &requests, &*answer),
                });
            }
        });
        s
    }

    pub fn port(&self) -> u16 {
        self.at.port()
    }

    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// The requests as text.
    pub fn heard(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().map(|r| String::from_utf8_lossy(r).into_owned()).collect()
    }
}

fn talk(mut s: impl Read + Write, requests: &Mutex<Vec<Vec<u8>>>, answer: &dyn Fn(&[u8]) -> Vec<u8>) {
    loop {
        let Some(request) = request(&mut s) else { return };
        requests.lock().unwrap().push(request.clone());
        let a = answer(&request);
        if s.write_all(&a).and_then(|()| s.flush()).is_err() || !String::from_utf8_lossy(&a).contains("keep-alive") {
            return;
        }
    }
}

fn request(s: &mut impl Read) -> Option<Vec<u8>> {
    let (mut all, mut piece) = (vec![], [0; 4096]);
    loop {
        let text = String::from_utf8_lossy(&all).to_lowercase();
        if let Some(head) = text.find("\r\n\r\n") {
            let length = text[..head].split("content-length: ").nth(1).and_then(|r| r.lines().next()?.trim().parse().ok()).unwrap_or(0);
            // An answer that comes before the end of a request can be lost.
            let is_whole = !text[..head].contains("transfer-encoding: chunked") || all.ends_with(b"0\r\n\r\n");
            if is_whole && all.len() >= head + 4 + length {
                return Some(all);
            }
        }
        match s.read(&mut piece) {
            Ok(n @ 1..) => all.extend_from_slice(&piece[..n]),
            _ => return None,
        }
    }
}

/// An answer with this body.
pub fn answer(kind: &str, more: &str, body: &[u8]) -> Vec<u8> {
    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{more}\r\n", body.len());
    [head.as_bytes(), body].concat()
}

pub fn hello(_: &[u8]) -> Vec<u8> {
    answer("text/plain", "", b"hello")
}

/// Remembers all that it hears.
#[derive(Default)]
pub struct Heard {
    pub passed: Mutex<Vec<Passed>>,
    pub news: Mutex<Vec<News>>,
}

impl Ear for Heard {
    fn passed(&self, passed: Passed) {
        self.passed.lock().unwrap().push(passed);
    }
    fn news(&self, news: News) {
        self.news.lock().unwrap().push(news);
    }
}

impl Heard {
    /// Waits for so many exchanges, since the last piece of an answer can be there before its end is told.
    pub fn all(&self, count: usize) -> Vec<Passed> {
        until(|| self.passed.lock().unwrap().len() >= count);
        let all = self.passed.lock().unwrap().clone();
        assert_eq!(all.len(), count, "{all:#?}");
        all
    }

    pub fn news(&self) -> Vec<News> {
        self.news.lock().unwrap().clone()
    }
}

/// Waits for this, for a while.
pub fn until(is: impl Fn() -> bool) {
    let start = Instant::now();
    while !is() && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A proxy that trusts this authority, and a file with its own certificate.
pub struct Way {
    pub proxy: Proxy,
    pub heard: Arc<Heard>,
    pub file: tempfile::NamedTempFile,
}

impl Way {
    pub fn new(trusted: &[&Authority], change: impl FnOnce(&mut Options)) -> Way {
        let heard = Arc::new(Heard::default());
        let mut options = Options { ear: heard.clone(), gate: None, roots: trusted.iter().map(|a| a.root.clone()).collect(), leaves_silently: cfg!(windows) };
        change(&mut options);
        let proxy = Proxy::start(options).unwrap();
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(proxy.authority().as_bytes()).unwrap();
        Way { proxy, heard, file }
    }

    pub fn curl(&self, args: &[&str]) -> Output {
        run_curl(&self.proxy.address(), self.file.path().to_str().unwrap(), args)
    }
}

/// A file with nothing in it.
pub const NOTHING: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// With other authorities than that of the proxy. Those of a test have no list of certificates that were called back, and the curl of Windows
/// wants one.
pub fn curl(proxy: &str, authorities: &str, args: &[&str]) -> Output {
    let more: &[&str] = if cfg!(windows) { &["--ssl-no-revoke"] } else { &[] };
    run_curl(proxy, authorities, &[more, args].concat())
}

fn run_curl(proxy: &str, authorities: &str, args: &[&str]) -> Output {
    static HTTP2: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| text(&Command::new("curl").arg("--version").output().unwrap().stdout).contains("HTTP2"));
    // The one of Windows can't speak it, and ends if it is asked to.
    let args = args.iter().filter(|a| **a != "--http2" || *HTTP2);
    let mut c = Command::new("curl");
    for (name, _) in std::env::vars_os().filter(|(n, _)| n.to_string_lossy().to_lowercase().ends_with("_proxy")) {
        c.env_remove(name);
    }
    c.args(["-sS", "--max-time", "20", "--proxy", proxy, "--cacert", authorities]).args(args);
    c.output().unwrap()
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Speaks with the proxy by hand, with its password.
pub fn by_hand(proxy: &Proxy, first: &str) -> TcpStream {
    let address = proxy.address();
    let key = address.trim_start_matches("http://").split('@').next().unwrap();
    let mut s = TcpStream::connect(proxy.at()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let key = BASE64_STANDARD.encode(key);
    s.write_all(first.replace("\r\n\r\n", &format!("\r\nProxy-Authorization: Basic {key}\r\n\r\n")).as_bytes()).unwrap();
    s
}

/// The start of an answer, up to the empty line.
pub fn head(s: &mut impl Read) -> String {
    let (mut all, mut one) = (vec![], [0; 1]);
    while !all.ends_with(b"\r\n\r\n") && matches!(s.read(&mut one), Ok(1)) {
        all.push(one[0]);
    }
    text(&all)
}

/// Starts to encrypt as a program that trusts the proxy, says nothing, and gives the certificate that it got.
pub fn encrypts(s: &mut TcpStream, way: &Way) -> Vec<u8> {
    use rustls::pki_types::pem::PemObject;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from_pem_slice(way.proxy.authority().as_bytes()).unwrap()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let c = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
    let c = c.with_root_certificates(roots).with_no_client_auth();
    let mut tls = rustls::ClientConnection::new(Arc::new(c), "localhost".try_into().unwrap()).unwrap();
    while tls.is_handshaking() || tls.wants_write() {
        tls.complete_io(s).unwrap();
    }
    tls.peer_certificates().unwrap()[0].to_vec()
}
