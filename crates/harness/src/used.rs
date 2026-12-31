//! How many tokens a session took so far: the main agent, its sub-agents, and all models that the session asks beside them. It is
//! there while the session runs, whether or not there is a record, for whoever has to keep to a budget.

use crate::compact::{whole_bytes, BYTES_PER_TOKEN};
use crate::model::{ErrorKind, ModelError, Reply, Request};
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const WAITS: u8 = 1;
const SENT: u8 = 2;

tokio::task_local! {
    /// Of the request that is asked now.
    static WAY: Arc<AtomicU8>;
}

/// How far a request came. Without a word of the model, it is on its way from the start.
#[derive(Clone, Default)]
pub(crate) struct Way(Arc<AtomicU8>);

impl Way {
    pub fn follows<T>(&self, ask: impl Future<Output = T>) -> impl Future<Output = T> {
        WAY.scope(self.0.clone(), ask)
    }
    /// Whether it surely never went out, so that it took nothing.
    pub fn still_waits(&self) -> bool {
        self.0.load(Ordering::SeqCst) == WAITS
    }
}

/// For a model that keeps a request back for a while, such as until there is room for it. If the session is stopped before [`goes_out`], the
/// request is not counted. Say that in time, or tokens are missing.
pub fn waits() {
    let _ = WAY.try_with(|w| w.compare_exchange(0, WAITS, Ordering::SeqCst, Ordering::SeqCst));
}

/// The request goes to the service now, and counts whatever comes of it.
pub fn goes_out() {
    let _ = WAY.try_with(|w| w.store(SENT, Ordering::SeqCst));
}

/// The tokens of a session, input and output together. What a service had in its cache counts like the rest. All copies show the
/// same, and each request is in it as soon as it is over.
///
/// It begins at 0 whenever the session is started or goes on after a restart, so whoever needs the sum over both has to keep it.
/// What a plugin asks a model by itself is not in it, unless that is the session's [judge](crate::plugin::Registry::judge).
#[derive(Clone, Default)]
pub struct Used(Arc<Mutex<BTreeMap<String, u64>>>);

impl Used {
    fn all(&self) -> MutexGuard<'_, BTreeMap<String, u64>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn total(&self) -> u64 {
        self.all().values().fold(0, |all, n| all.saturating_add(*n))
    }

    /// The same for each role, with the names that the [`Summary`](crate::record::Summary) of a record has for them.
    pub fn by_role(&self) -> BTreeMap<String, u64> {
        self.all().clone()
    }

    /// Adds one request. `heard` says how many bytes of the reply arrived.
    pub(crate) fn add(&self, role: String, r: &Request, how: &Result<Reply, ModelError>, heard: usize) {
        let took = match how {
            Ok(reply) => {
                let u = reply.usage;
                let wrote = || tokens(reply.text.len() + reply.calls.iter().map(|c| c.name.len() + c.input.to_string().len()).sum::<usize>());
                // Services that don't count leave zeros, and those must not look as if they took nothing.
                let input = if u.input > 0 { u.input } else { of(r) };
                input.saturating_add(if u.output > 0 { u.output } else { wrote() })
            }
            Err(e) if heard == 0 && took_nothing(e) => return,
            // Nobody says what it took, so this errs towards more.
            Err(_) => of(r).saturating_add(tokens(heard)),
        };
        let mut all = self.all();
        let role = all.entry(role).or_default();
        *role = role.saturating_add(took);
    }
}

/// Whether a request that failed without a word surely took no tokens.
fn took_nothing(e: &ModelError) -> bool {
    e.unread || matches!(e.kind, ErrorKind::Auth | ErrorKind::Credit | ErrorKind::RateLimit | ErrorKind::Rejected | ErrorKind::NotAllowed)
}

fn tokens(bytes: usize) -> u64 {
    bytes.div_ceil(BYTES_PER_TOKEN) as u64
}

/// About how many tokens a request has.
fn of(r: &Request) -> u64 {
    let tools: usize = r.tools.iter().map(|t| t.name.len() + t.description.len() + t.schema.to_string().len()).sum();
    tokens(r.system.len() + tools + r.messages.iter().map(whole_bytes).sum::<usize>())
}
