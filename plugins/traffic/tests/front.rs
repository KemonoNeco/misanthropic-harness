//! The side of the proxy that connects to nothing itself: what reaches the one who answers, and what ends before.

use futures::future::BoxFuture;
use misan_plugin_traffic::proxy::{Answers, Asked, Front, Reply};
use rustls::pki_types::{pem::PemObject, CertificateDer, ServerName};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};

#[derive(Default)]
struct Shop(Mutex<Vec<String>>);

impl Answers for Shop {
    fn begins(&self, address: &str) -> Result<(), String> {
        if address == "https://shop.example:443/" { Ok(()) } else { Err(format!("no way to {address}")) }
    }
    fn answer(&self, asked: Asked) -> BoxFuture<'_, Reply> {
        let headers: Vec<_> = asked.headers.keys().map(|k| k.as_str()).collect();
        self.0.lock().unwrap().push(format!("{} {} [{}] {}", asked.method, asked.address, headers.join(" "), String::from_utf8_lossy(&asked.body)));
        Box::pin(async { Reply::text(200, "hello") })
    }
}

struct Rig {
    front: Arc<Front>,
    shop: Arc<Shop>,
}

impl Rig {
    fn new() -> Rig {
        Rig { front: Arc::new(Front::new(10).unwrap()), shop: Arc::default() }
    }

    fn line(&self) -> DuplexStream {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        tokio::spawn(self.front.clone().serve(theirs, self.shop.clone()));
        ours
    }

    fn heard(&self) -> Vec<String> {
        std::mem::take(&mut self.shop.0.lock().unwrap())
    }

    /// The first line of the answer to this in a tunnel, with this name in the encryption.
    async fn inside(&self, name: &str, text: &str) -> Option<String> {
        let mut line = self.line();
        assert!(first(&mut line, "CONNECT shop.example:443 HTTP/1.1\r\n\r\n").await?.contains("200"));
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from_pem_slice(self.front.authority().as_bytes()).unwrap()).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
        let config = Arc::new(config.with_root_certificates(roots).with_no_client_auth());
        let mut line = tokio_rustls::TlsConnector::from(config).connect(ServerName::try_from(name.to_string()).unwrap(), line).await.ok()?;
        first(&mut line, text).await
    }
}

async fn first(line: &mut (impl AsyncRead + AsyncWrite + Unpin), text: &str) -> Option<String> {
    line.write_all(text.as_bytes()).await.ok()?;
    let mut all = vec![0; 4096];
    let n = tokio::time::timeout(Duration::from_secs(10), line.read(&mut all)).await.expect("no answer").ok()?;
    let said = String::from_utf8_lossy(&all[..n]);
    said.lines().next().map(String::from)
}

#[tokio::test]
async fn whole_requests_are_handed_over_with_the_server_that_they_name() {
    let r = Rig::new();
    let text = "POST http://shop.example/a?b=1 HTTP/1.1\r\nHost: shop.example:80\r\nX-A: 1\r\nX-Hop: 1\r\nConnection: X-Hop\r\nContent-Length: 2\r\n\r\nhi";
    assert_eq!(first(&mut r.line(), text).await.unwrap(), "HTTP/1.1 200 OK");
    assert_eq!(r.inside("shop.example", "GET /in HTTP/1.1\r\nHost: shop.example\r\n\r\n").await.unwrap(), "HTTP/1.1 200 OK");
    assert_eq!(r.heard(), ["POST http://shop.example:80/a?b=1 [x-a] hi", "GET https://shop.example:443/in [] "]);
}

#[tokio::test]
async fn what_names_another_server_or_can_not_be_read_ends() {
    let r = Rig::new();
    for (text, status) in [
        ("CONNECT other.example:443 HTTP/1.1\r\n\r\n", "403"),
        ("CONNECT shop.example:22 HTTP/1.1\r\n\r\n", "403"),
        ("GET http://shop.example/ HTTP/1.1\r\nHost: other.example\r\n\r\n", "403"),
        ("GET http://shop.example/ HTTP/1.1\r\nHost: shop.example:81\r\n\r\n", "403"),
        ("GET http://shop.example/ HTTP/1.1\r\nHost: shop.example\r\nHost: other.example\r\n\r\n", "403"),
        ("GET / HTTP/1.1\r\nHost: shop.example\r\n\r\n", "400"),
        ("GET ftp://shop.example/ HTTP/1.1\r\nHost: shop.example\r\n\r\n", "400"),
        ("POST http://shop.example/ HTTP/1.1\r\nHost: shop.example\r\nContent-Length: 11\r\n\r\n12345678901", "413"),
    ] {
        let said = first(&mut r.line(), text).await.unwrap();
        assert!(said.contains(status), "{text:?} gave {said}");
    }
    // In a tunnel: another name in the encryption, another host, a whole address, a second tunnel, and no encryption at all.
    assert_eq!(r.inside("other.example", "GET / HTTP/1.1\r\nHost: shop.example\r\n\r\n").await, None);
    for text in [
        "GET / HTTP/1.1\r\nHost: other.example\r\n\r\n",
        "GET http://other.example/ HTTP/1.1\r\nHost: other.example\r\n\r\n",
        "CONNECT other.example:443 HTTP/1.1\r\nHost: other.example:443\r\n\r\n",
    ] {
        let said = r.inside("shop.example", text).await.unwrap();
        assert!(said.contains("403") || said.contains("400"), "{said}");
    }
    let mut line = r.line();
    first(&mut line, "CONNECT shop.example:443 HTTP/1.1\r\n\r\n").await.unwrap();
    let said = first(&mut line, "GET /raw HTTP/1.1\r\nHost: shop.example\r\n\r\n").await;
    assert!(!said.is_some_and(|s| s.contains("HTTP")));
    assert_eq!(r.heard(), Vec::<String>::new());
}
