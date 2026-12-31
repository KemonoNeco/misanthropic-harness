//! The authority of one proxy, the certificates that it makes for programs, and the check of those of real servers.

use base64::prelude::{Engine, BASE64_STANDARD};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, CrlDistributionPoint, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
    KeyIdMethod, KeyPair, KeyUsagePurpose, SerialNumber,
};
use rustls::crypto::{aws_lc_rs, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme};
use rustls_platform_verifier::Verifier;
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tokio_rustls::TlsConnector;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long one that was made for a program is used. It is valid for longer.
const FRESH: Duration = DAY;
/// How many of them are kept.
const KEPT: usize = 500;
const HTTP1: &[u8] = b"http/1.1";

pub struct Certificates {
    authority: String,
    issuer: Issuer<'static, KeyPair>,
    /// Where programs find the list of certificates that were called back, and that list, which stays empty. Those that use the encryption
    /// of Windows, such as its curl, take no certificate without one.
    list: Option<(String, Vec<u8>)>,
    /// One for all names, since making one takes time and it never leaves the memory.
    key: KeyPair,
    made: Mutex<HashMap<String, (Instant, Arc<ServerConfig>)>>,
    provider: Arc<CryptoProvider>,
    checks: Arc<Verifier>,
    to_servers: ClientConfig,
}

/// The check of the system, unchanged, which also notes that it said yes.
#[derive(Debug)]
struct Notes {
    checks: Arc<Verifier>,
    good: Arc<AtomicBool>,
}

impl ServerCertVerifier for Notes {
    fn verify_server_cert(
        &self, own: &CertificateDer, others: &[CertificateDer], name: &ServerName, ocsp: &[u8], now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.checks.verify_server_cert(own, others, name, ocsp, now)
    }

    // These come last, and only show that the server has the key of the certificate.
    fn verify_tls12_signature(&self, message: &[u8], c: &CertificateDer, s: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.checks.verify_tls12_signature(message, c, s).inspect(|_| self.good.store(true, Ordering::SeqCst))
    }

    fn verify_tls13_signature(&self, message: &[u8], c: &CertificateDer, s: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.checks.verify_tls13_signature(message, c, s).inspect(|_| self.good.store(true, Ordering::SeqCst))
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.checks.supported_verify_schemes()
    }
}

/// A certificate as text, as programs read it from a file.
pub fn pem(certificate: &CertificateDer) -> String {
    let text = BASE64_STANDARD.encode(certificate);
    let lines: Vec<_> = text.as_bytes().chunks(64).map(String::from_utf8_lossy).collect();
    format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", lines.join("\n"))
}

/// Valid from yesterday, for clocks that differ, for so many days.
fn valid(p: &mut CertificateParams, days: u32) {
    let date = |at: SystemTime| {
        let day = misan_harness::layers::day(at, 0);
        let mut parts = day.split('-').map(|n| n.parse::<u16>().unwrap_or(1));
        let mut next = || parts.next().unwrap_or(1);
        rcgen::date_time_ymd(next().into(), next() as u8, next() as u8)
    };
    let now = SystemTime::now();
    (p.not_before, p.not_after) = (date(now - DAY), date(now + DAY * days));
}

fn named(p: &mut CertificateParams, name: &str) -> Result<(), String> {
    p.distinguished_name = DistinguishedName::new();
    p.distinguished_name.push(DnType::CommonName, name);
    let mut number = [0; 16];
    getrandom::fill(&mut number).map_err(|e| format!("no random numbers: {e}"))?;
    // A positive number, whatever the first bit was.
    number[0] = number[0] & 0x7f | 0x40;
    p.serial_number = Some(SerialNumber::from_slice(&number));
    Ok(())
}

impl Certificates {
    /// `roots` are trusted for servers, besides what this computer trusts. `at` is where this computer reaches the proxy, if it does.
    pub fn new(roots: Vec<CertificateDer<'static>>, at: Option<SocketAddr>) -> Result<Certificates, String> {
        let wrong = |e: rcgen::Error| format!("The certificates for recording can't be made: {e}");
        let provider = Arc::new(aws_lc_rs::default_provider());
        let mut p = CertificateParams::new(vec![]).map_err(wrong)?;
        named(&mut p, &format!("misan traffic {}", misan_database::random()))?;
        p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature, KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        valid(&mut p, 397);
        let list = CertificateRevocationListParams {
            this_update: p.not_before,
            next_update: p.not_after,
            crl_number: SerialNumber::from(1),
            issuing_distribution_point: None,
            revoked_certs: vec![],
            key_identifier_method: KeyIdMethod::Sha256,
        };
        let key = KeyPair::generate().map_err(wrong)?;
        let authority = pem(p.self_signed(&key).map_err(wrong)?.der());
        let checks = Verifier::new_with_extra_roots(roots, provider.clone()).map(Arc::new).map_err(|e| format!("The certificates of servers can't be checked: {e}"))?;
        let versions = ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().map_err(|e| e.to_string())?;
        // Not "dangerous": this is the check that the system has.
        let mut config = versions.dangerous().with_custom_certificate_verifier(checks.clone()).with_no_client_auth();
        config.alpn_protocols = vec![HTTP1.into()];
        let (issuer, own) = (Issuer::new(p, key), KeyPair::generate().map_err(wrong)?);
        let list = list.signed_by(&issuer).map_err(wrong)?.der().to_vec();
        // Windows keeps such lists by their address, and another proxy can have this port later.
        let list = at.map(|at| (format!("http://{at}/{}.crl", misan_database::random()), list));
        Ok(Certificates { authority, issuer, list, key: own, made: Mutex::default(), provider, checks, to_servers: config })
    }

    pub fn authority(&self) -> &str {
        &self.authority
    }

    /// The list of those that were called back, if this is its address.
    pub fn list(&self, path: &str) -> Option<&[u8]> {
        self.list.as_ref().filter(|(at, _)| at.rsplit_once('/').is_some_and(|(_, name)| path.strip_prefix('/') == Some(name))).map(|(_, list)| &list[..])
    }

    /// How to be the server of this name for a program that trusts our authority. Only for a name whose real server was checked.
    pub fn of(&self, name: &str) -> Result<Arc<ServerConfig>, String> {
        let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, config)) = made.get(name).filter(|(since, _)| since.elapsed() < FRESH) {
            return Ok(config.clone());
        }
        let wrong = |e: rcgen::Error| format!("no certificate can be made for {name}: {e}");
        let mut p = CertificateParams::new(vec![name.to_string()]).map_err(wrong)?;
        // The name itself can be too long for this field, and nothing reads it there any more.
        self::named(&mut p, "misan traffic")?;
        p.use_authority_key_identifier_extension = true;
        p.crl_distribution_points = self.list.iter().map(|(at, _)| CrlDistributionPoint { uris: vec![at.clone()] }).collect();
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        valid(&mut p, 30);
        let certificate = p.signed_by(&self.key, &self.issuer).map_err(wrong)?;
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(self.key.serialize_der()));
        let config = ServerConfig::builder_with_provider(self.provider.clone()).with_safe_default_protocol_versions();
        let config = config.and_then(|c| c.with_no_client_auth().with_single_cert(vec![certificate.der().clone()], key));
        let mut config = config.map_err(|e| e.to_string())?;
        config.alpn_protocols = vec![HTTP1.into()];
        let config = Arc::new(config);
        if made.len() >= KEPT {
            made.clear();
        }
        made.insert(name.into(), (Instant::now(), config.clone()));
        Ok(config)
    }

    /// Starts to encrypt towards a real server, once its certificate was found to be good for this name.
    pub async fn connect<S>(&self, name: &str, stream: S) -> Result<tokio_rustls::client::TlsStream<S>, Fault>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let server = ServerName::try_from(name.to_string()).map_err(|_| Fault::Other("its name can't stand in a certificate".into()))?;
        let good = Arc::new(AtomicBool::new(false));
        self.with(HTTP1, &good).connect(server, stream).await.map_err(|e| fault(&e, good.load(Ordering::SeqCst)))
    }

    /// Whether a server that did not come to terms with us has a good certificate for this name. Some only show it to those who speak
    /// HTTP/2. Nothing is sent to it.
    pub async fn is_good<S>(&self, name: &str, stream: S) -> bool
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let Ok(server) = ServerName::try_from(name.to_string()) else { return false };
        let good = Arc::new(AtomicBool::new(false));
        let _ = self.with(b"h2", &good).connect(server, stream).await;
        good.load(Ordering::SeqCst)
    }

    /// For one connection. `good` becomes true once the certificate passed the check.
    fn with(&self, protocol: &[u8], good: &Arc<AtomicBool>) -> TlsConnector {
        let mut config = self.to_servers.clone();
        config.alpn_protocols = vec![protocol.into()];
        config.dangerous().set_certificate_verifier(Arc::new(Notes { checks: self.checks.clone(), good: good.clone() }));
        Arc::new(config).into()
    }
}

/// Why there is no encrypted connection to a server.
pub enum Fault {
    Certificate(String),
    /// We can't come to terms with it, but the program itself perhaps can. Whether its certificate was found good before that.
    Unlike(String, bool),
    Other(String),
}

/// In our own words, since the server can write what it likes into its certificate.
fn fault(e: &io::Error, good: bool) -> Fault {
    use CertificateError::*;
    let why = match e.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) {
        Some(rustls::Error::InvalidCertificate(e)) => e,
        Some(rustls::Error::NoCertificatesPresented) => return Fault::Certificate("it has none".into()),
        Some(rustls::Error::AlertReceived(_)) => return Fault::Unlike("the server ended the start of the encryption".into(), good),
        Some(_) => return Fault::Unlike("the encryption could not start".into(), good),
        None => return Fault::Other(format!("the connection broke off while the encryption started ({:?})", e.kind())),
    };
    Fault::Certificate(match why {
        Expired | ExpiredContext { .. } => "it has expired".into(),
        NotValidYet | NotValidYetContext { .. } => "it is not valid yet".into(),
        NotValidForName | NotValidForNameContext { .. } => "it is for another name".into(),
        // The second: someone else gave themselves the name of one that is trusted.
        UnknownIssuer | BadSignature => "it comes from nobody that this computer trusts".into(),
        Revoked => "it was called back".into(),
        _ => "it is not valid".into(),
    })
}
