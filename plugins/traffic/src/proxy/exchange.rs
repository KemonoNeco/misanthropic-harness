//! What went through the proxy, put together while it passes.

use super::Ear;
use bytes::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use hyper::header::HeaderMap;
use misan_harness::wire::{Half, MOST};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{ready, Context, Poll};
use std::time::{Duration, Instant, SystemTime};

/// What became of a request.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// It went out and could be read.
    Read,
    /// It passed, but nobody could look into it. Only its sizes are known.
    Unreadable(String),
    /// The [`Gate`](super::Gate) said no. Nothing went out.
    Refused(String),
    /// The gate gave the answer. Nothing went out.
    Answered,
    /// No answer came.
    Failed(String),
}

/// One request of a program, raw, and what came back.
#[derive(Clone, Debug)]
pub struct Passed {
    pub at: SystemTime,
    pub took: Duration,
    pub method: String,
    pub address: String,
    pub status: Option<u16>,
    pub outcome: Outcome,
    pub sent: Half,
    pub got: Half,
}

/// All bodies on their way together may take this much memory. What is more passes too, but isn't kept.
const ROOM: usize = 128 << 20;

/// An exchange under way. It is told once nobody has it any more, however it ended.
pub struct Open {
    ear: Arc<dyn Ear>,
    since: Instant,
    passed: Mutex<Option<Passed>>,
    taken: AtomicUsize,
    room: Arc<AtomicUsize>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Way {
    Sent,
    Got,
}

impl Open {
    pub fn new(ear: Arc<dyn Ear>, room: Arc<AtomicUsize>, method: &str, address: String) -> Arc<Open> {
        let (at, took, method, outcome) = (SystemTime::now(), Duration::ZERO, method.into(), Outcome::Read);
        let passed = Passed { at, took, method, address, status: None, outcome, sent: Half::default(), got: Half::default() };
        Arc::new(Open { ear, since: Instant::now(), passed: Mutex::new(Some(passed)), taken: 0.into(), room })
    }

    fn lock(&self) -> MutexGuard<'_, Option<Passed>> {
        self.passed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn with(&self, change: impl FnOnce(&mut Passed)) {
        if let Some(p) = &mut *self.lock() {
            change(p);
        }
    }

    /// It isn't told, since each request in it is.
    pub fn forget(&self) {
        self.lock().take();
    }

    pub fn became(&self, outcome: Outcome) {
        self.with(|p| p.outcome = outcome);
    }

    /// From here on, the bodies of this way can be kept.
    pub fn reads(&self, way: Way, headers: HeaderMap) {
        self.half(way, |h| (h.headers, h.body) = (headers, Some(vec![])));
    }

    pub fn half(&self, way: Way, change: impl FnOnce(&mut Half)) {
        self.with(|p| change(if way == Way::Sent { &mut p.sent } else { &mut p.got }));
    }

    /// Counts bytes that nobody looks into.
    pub fn counts(&self, way: Way, bytes: usize) {
        self.half(way, |h| h.size += bytes as u64);
    }

    pub fn hears(&self, way: Way, bytes: &[u8]) {
        self.half(way, |h| {
            h.size += bytes.len() as u64;
            let Some(body) = &mut h.body else { return };
            if body.len() + bytes.len() <= MOST && self.room.fetch_add(bytes.len(), Ordering::Relaxed) + bytes.len() <= ROOM {
                self.taken.fetch_add(bytes.len(), Ordering::Relaxed);
                body.extend_from_slice(bytes);
            } else {
                if body.len() + bytes.len() <= MOST {
                    self.room.fetch_sub(bytes.len(), Ordering::Relaxed);
                }
                h.body = None;
            }
        });
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.room.fetch_sub(self.taken.load(Ordering::Relaxed), Ordering::Relaxed);
        if let Some(mut p) = self.lock().take() {
            p.took = self.since.elapsed();
            self.ear.passed(p);
        }
    }
}

/// A body on its way, of which a copy is kept.
pub struct Tee<B: Body> {
    body: B,
    open: Arc<Open>,
    way: Way,
}

impl<B: Body> Tee<B> {
    pub fn new(body: B, open: &Arc<Open>, way: Way) -> Tee<B> {
        Tee { body, open: open.clone(), way }
    }
}

impl<B: Body<Data = Bytes> + Unpin> Body for Tee<B> {
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, B::Error>>> {
        let frame = ready!(Pin::new(&mut self.body).poll_frame(cx));
        match &frame {
            Some(Ok(f)) => f.data_ref().into_iter().for_each(|d| self.open.hears(self.way, d)),
            None => self.open.half(self.way, |h| h.whole = true),
            Some(Err(_)) => {}
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl<B: Body> Drop for Tee<B> {
    fn drop(&mut self) {
        // One whose length was said is not asked once more after its last piece.
        if self.body.is_end_stream() {
            self.open.half(self.way, |h| h.whole = true);
        }
    }
}
