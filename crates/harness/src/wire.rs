//! Tells the program about each web request that the harness makes itself, once it is over. Off unless the program sets
//! [`Config::wire`](crate::session::Config::wire).
//!
//! What is told is raw: it holds keys and cookies as they went out. Whoever keeps it has to take them out first. Of a request to a model,
//! only the address, the status, the sizes and the times are told, since [`requests`](crate::requests) keeps the rest.

use crate::model::Asker;
use crate::requests::address;
use reqwest::header::HeaderMap;
use reqwest::{Client, Request, Response};
use serde::Serialize;
use std::future::Future;
use std::ops::Deref;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Hears of web requests. It is called where the request was made, so it must not wait for anything.
pub trait Wire: Send + Sync {
    fn went(&self, exchange: Exchange);
}

impl std::fmt::Debug for dyn Wire {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Wire")
    }
}

/// Which part of the harness asked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Model,
    Page,
    Search,
    /// A web service that the user set up, asked by a tool.
    Service,
    /// A call to an MCP server. Its address is `mcp://server/tool`, and its bodies are the arguments and the answer.
    Mcp,
}

/// One direction of an exchange.
#[derive(Clone, Debug, Default)]
pub struct Half {
    /// Of what is sent, only those of this one request. A client adds a few that are the same for all of its requests.
    pub headers: HeaderMap,
    /// Nothing if it is not told, or was longer than [`MOST`].
    pub body: Option<Vec<u8>>,
    /// The bytes of the body.
    pub size: u64,
    /// Whether it was read to its end. A reply of a model is left once it is complete, which can be before that.
    pub whole: bool,
}

/// One request and what came back.
#[derive(Clone, Debug)]
pub struct Exchange {
    pub part: Part,
    /// The id of the session, if one asked.
    pub session: Option<Arc<str>>,
    pub at: SystemTime,
    pub took: Duration,
    pub method: String,
    pub address: String,
    /// Nothing if no answer came.
    pub status: Option<u16>,
    pub sent: Half,
    pub got: Half,
}

/// The longest body that is told.
pub const MOST: usize = 10 << 20;

/// An exchange under way. However it ends, it is told once.
pub(crate) struct Open {
    to: Arc<dyn Wire>,
    since: Instant,
    exchange: Option<Exchange>,
}

impl Open {
    /// Nothing if nobody wants to hear of it.
    fn new(part: Part, method: &str, address: impl FnOnce() -> String, sent: impl FnOnce() -> Half) -> Option<Open> {
        Open::by(Asker::now()?, part, method, address, sent)
    }

    fn by(asker: Asker, part: Part, method: &str, address: impl FnOnce() -> String, sent: impl FnOnce() -> Half) -> Option<Open> {
        let (to, session) = (asker.wire?, asker.session);
        let exchange = Exchange {
            part, session, at: SystemTime::now(), took: Duration::ZERO, method: method.into(), address: address(), status: None,
            sent: sent(), got: Half::default(),
        };
        Some(Open { to, since: Instant::now(), exchange: Some(exchange) })
    }

    /// A request to a model through a client of another kind. It is told once this is dropped.
    #[cfg(feature = "claude")]
    pub fn to_model(asker: Asker, method: &str, url: &str, size: usize) -> Option<Open> {
        Open::by(asker, Part::Model, method, || address(url), || Half { size: size as u64, whole: true, ..Half::default() })
    }

    pub fn answered(&mut self, status: u16) {
        self.exchange.iter_mut().for_each(|e| e.status = Some(status));
    }

    pub fn hears(&mut self, bytes: &[u8]) {
        let Some(got) = self.exchange.as_mut().map(|e| &mut e.got) else { return };
        got.size += bytes.len() as u64;
        match &mut got.body {
            Some(body) if body.len() + bytes.len() <= MOST => body.extend_from_slice(bytes),
            body => *body = None,
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        if let Some(mut e) = self.exchange.take() {
            e.took = self.since.elapsed();
            self.to.went(e);
        }
    }
}

/// An answer, of which each piece is told once it was read.
pub struct Answer {
    r: Response,
    open: Option<Open>,
}

impl Deref for Answer {
    type Target = Response;
    fn deref(&self) -> &Response {
        &self.r
    }
}

impl Answer {
    /// The next piece of the body.
    pub async fn chunk(&mut self) -> reqwest::Result<Option<impl Deref<Target = [u8]> + use<>>> {
        let piece = self.r.chunk().await?;
        if let Some(open) = &mut self.open {
            match &piece {
                Some(bytes) => open.hears(bytes),
                None => open.exchange.iter_mut().for_each(|e| e.got.whole = true),
            }
        }
        Ok(piece)
    }
}

/// Sends a request, and tells of it if somebody wants to hear.
pub async fn send(part: Part, client: &Client, request: Request) -> reqwest::Result<Answer> {
    let is_model = part == Part::Model;
    let url = || if is_model { address(request.url().as_str()) } else { request.url().to_string() };
    let sent = || {
        let body = request.body().and_then(|b| b.as_bytes()).unwrap_or_default();
        let half = Half { size: body.len() as u64, whole: true, ..Half::default() };
        match is_model {
            true => half,
            false => Half { headers: request.headers().clone(), body: (body.len() <= MOST).then(|| body.into()), ..half },
        }
    };
    let mut open = Open::new(part, request.method().as_str(), url, sent);
    let r = client.execute(request).await?;
    if let Some(open) = &mut open {
        open.answered(r.status().as_u16());
        if !is_model {
            open.exchange.iter_mut().for_each(|e| (e.got.headers, e.got.body) = (r.headers().clone(), Some(vec![])));
        }
    }
    Ok(Answer { r, open })
}

/// The same for what is no request of its own but a call to an MCP server.
pub(crate) async fn call<T: Serialize, E>(
    server: &str, what: &str, asked: &impl Serialize, work: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let sent = || {
        let body = serde_json::to_vec(asked).unwrap_or_default();
        Half { size: body.len() as u64, whole: true, body: (body.len() <= MOST).then_some(body), ..Half::default() }
    };
    let mut open = Open::new(Part::Mcp, "CALL", || format!("mcp://{server}/{what}"), sent);
    let done = work.await;
    if let (Some(open), Ok(v)) = (&mut open, &done) {
        open.exchange.iter_mut().for_each(|e| (e.got.body, e.got.whole) = (Some(vec![]), true));
        open.hears(&serde_json::to_vec(v).unwrap_or_default());
    }
    done
}
