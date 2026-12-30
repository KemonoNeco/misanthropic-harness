//! Keeps a limit on what a model costs in a month.
//!
//! ```no_run
//! # use misan_plugin_budget::{Budget, Paid, Price}; use misan_database::Database; use misan_harness::{model::Model, session::Config}; use std::{path::Path, sync::Arc};
//! # fn f(mut config: Config, model: Arc<dyn Model>, db: Database) -> std::io::Result<()> {
//! let price = Price { input: 5_000_000, cached: 500_000, output: 25_000_000 };
//! // One database and one limit for all programs of a home. The folder is where earlier versions kept the count.
//! let budget = Budget::open(&db, Path::new("/home/me/.misan/budget"), Budget::DEFAULT, 60)?;
//! // As the model of a session, or as one that an agent can name, and as a plugin.
//! let paid = Paid::new("cloud", "example.com", model, budget, price).holds(200_000).replies(32_000);
//! config.models.insert("cloud".into(), Arc::new(paid.clone()));
//! config.plugins.push(Arc::new(paid));
//! # Ok(()) }
//! ```
//!
//! The highest price of a request is taken before it goes out, and put right after it. At 80% of the limit the user hears of it.
//! What could pass the limit does not go out.
//!
//! Inside that limit, a purpose can have one of its own, such as a goal that several agents work for. [`Budget::limit_for`] sets it, and
//! each [`Paid`] that was given the name with [`Paid::for_purpose`] draws from it, in whatever session or program.

mod count;
mod price;
mod purpose;

pub use count::{Budget, Month, Used};
pub use price::{Money, Price};
pub use purpose::Purpose;

use crate::count::{No, Reserved};
use crate::purpose::News;
use futures::future::BoxFuture;
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::plugin::{Events, Plugin, Registry};
use serde_json::json;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

/// What the connections may add to each part, such as marks around a notice, and to the whole request.
const AROUND_PART: u64 = 300;
const AROUND_ALL: u64 = 2_000;
/// The most tokens that one picture takes.
const PICTURE: u64 = 10_000;

/// A model that costs money, for one session. It is also the plugin that tells the user what they should know of the costs, and
/// that keeps the agent from the count.
#[derive(Clone)]
pub struct Paid {
    name: String,
    service: String,
    model: Arc<dyn Model>,
    budget: Budget,
    purpose: Option<String>,
    price: Price,
    window: u64,
    max_output: u32,
    events: Arc<Mutex<Option<Events>>>,
}

impl Paid {
    /// `name` stands in the list of costs, with the service that the model is at.
    pub fn new(name: &str, service: &str, model: Arc<dyn Model>, budget: Budget, price: Price) -> Paid {
        let window = model.window().unwrap_or(1_000_000);
        Paid { name: name.into(), service: service.into(), model, budget, purpose: None, price, window, max_output: 8_192, events: Arc::default() }
    }

    /// How many tokens the service lets it hold, with its reply. No request is thought to cost more than that many, so don't give
    /// less than it takes.
    pub fn holds(mut self, tokens: u64) -> Paid {
        self.window = tokens;
        self
    }

    /// The most tokens for a reply, reasoning included. A request that names no limit or a higher one goes out with this one.
    pub fn replies(mut self, tokens: u32) -> Paid {
        self.max_output = tokens;
        self
    }

    /// All of its requests are for this purpose, and draw from the limit that [`Budget::limit_for`] set for it, as those of all others
    /// for it do. Without such a limit, nothing goes out. The names have to be the same letter by letter.
    pub fn for_purpose(mut self, name: &str) -> Paid {
        self.purpose = Some(name.into());
        self
    }

    fn events(&self) -> std::sync::MutexGuard<'_, Option<Events>> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, came: Result<Option<String>, String>) {
        let (text, what) = match came {
            Ok(None) => return,
            Ok(Some(text)) => (text, "warning"),
            Err(why) => (format!("What a request cost was not written down. {why}"), "error"),
        };
        if let Some(e) = &*self.events() {
            e.tell(&text, json!({"budget": what}));
        }
    }

    fn is_heard(&self) -> bool {
        self.events().as_ref().is_some_and(Events::is_heard)
    }

    fn reserve(&self, price: Money) -> Result<Reserved, No> {
        let hears = self.is_heard();
        let (warning, taken) = match &self.purpose {
            Some(p) => self.budget.reserve_for(p, hears, &self.name, &self.service, price),
            None => self.budget.reserve(hears, &self.name, &self.service, price),
        };
        self.tell(Ok(warning));
        if let (Err(No::Out { why, news }), Some(e)) = (&taken, &*self.events()) {
            let (begin, end, what) = match news {
                News::Nothing => return taken,
                News::Gone => ("No request goes out for this any more: ", "", "used up"),
                News::TooLarge => ("A request did not go out: ", " Smaller ones still go out as long as there is room for them.", "too large"),
            };
            e.tell(&format!("{begin}{why}{end}"), json!({"budget": what, "purpose": self.purpose}));
        }
        taken
    }

    async fn send(&self, r: Request<'_>, heard: &mut Heard<'_>) -> Result<Reply, ModelError> {
        // Asking again would not help, nor would a shorter conversation.
        let no = |why: String| ModelError::new(ErrorKind::NotAllowed, format!("Nothing was sent: {why}"));
        let most = r.max_output.map_or(self.max_output, |m| m.min(self.max_output));
        let r = Request { max_output: Some(most), ..r };
        let price = self.price.highest(most_tokens(&r).min(self.window), most.into());
        let paid = self.clone();
        // Tells the user there too. If the turn is stopped meanwhile, that still runs to its end, and what is told once is not lost.
        let taken = blocking(move || paid.reserve(price)).await.unwrap_or_else(|why| Err(No::Failed(why)));
        let mut taken = match taken {
            Ok(taken) => taken,
            Err(No::Limit { price, left }) => {
                let limit = self.budget.limit();
                return Err(no(format!("this request can cost {price}, and {left} are left of the {limit} for this month.")));
            }
            // Like a service that is busy, so whoever asks tries again after a while.
            Err(No::Busy(why)) => return Err(ModelError { unread: true, ..ModelError::new(ErrorKind::RateLimit, format!("Nothing was sent: {why}")) }),
            Err(No::Out { why, .. } | No::Failed(why)) => return Err(no(why)),
        };
        taken.sent();
        let hears = self.is_heard();
        let mut said = false;
        let mut hear = |t: &str| {
            said |= !t.is_empty();
            heard(t);
        };
        let reply = match self.model.reply(r, &mut hear).await {
            Ok(reply) => reply,
            Err(e) => {
                // Services charge nothing for what they turn away. Of anything else nobody knows, so the highest price stays.
                let free = matches!(e.kind, ErrorKind::Auth | ErrorKind::Credit | ErrorKind::RateLimit | ErrorKind::Rejected | ErrorKind::NotAllowed)
                    && !said;
                let work = move || if free { taken.free(); Ok(None) } else { taken.lost(hears) };
                self.tell(blocking(work).await.and_then(|r| r));
                return Err(e);
            }
        };
        let u = reply.usage;
        // A service that does not count leaves zeros.
        let counted = u.input > 0 && (u.output > 0 || (reply.text.is_empty() && reply.calls.is_empty()));
        let price = self.price;
        self.tell(blocking(move || if counted { taken.settle(hears, &price, u) } else { taken.lost(hears) }).await.and_then(|r| r));
        Ok(reply)
    }
}

/// More tokens than the request can have, since no token is shorter than a byte.
fn most_tokens(r: &Request) -> u64 {
    let (mut bytes, mut parts, mut pictures) = (r.system.len(), r.tools.len(), 0);
    for t in r.tools {
        bytes += t.name.len() + t.description.len() + t.schema.to_string().len();
    }
    for m in r.messages {
        parts += 1;
        match m {
            Message::User(t) | Message::Note(t) => bytes += t.len(),
            Message::Assistant(r) => {
                bytes += r.text.len() + r.native.as_ref().map_or(0, |n| n.value.to_string().len());
                parts += r.calls.len();
                bytes += r.calls.iter().map(|c| c.id.len() + c.name.len() + c.input.to_string().len()).sum::<usize>();
            }
            Message::Results(all) => {
                parts += all.len();
                pictures += all.iter().map(|r| r.images.len() as u64).sum::<u64>();
                bytes += all.iter().map(|r| r.id.len() + r.text.len()).sum::<usize>();
            }
        }
    }
    bytes as u64 + parts as u64 * AROUND_PART + AROUND_ALL + pictures * PICTURE
}

/// Runs work with the database on a thread for that.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(work).await.map_err(|e| format!("The work with the count failed: {e}."))
}

impl Model for Paid {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn behind(&self) -> String {
        self.model.behind()
    }

    fn window(&self) -> Option<u64> {
        Some(self.window)
    }

    fn is_local(&self) -> bool {
        self.model.is_local()
    }
    fn address(&self) -> Option<String> {
        self.model.address()
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(self.send(r, heard))
    }
}

impl Plugin for Paid {
    fn name(&self) -> &str {
        "budget"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        // What is not there yet counts by the folder that it will be in.
        let real = |p: &Path| p.ancestors().find_map(|a| Some(a.canonicalize().ok()?.join(p.strip_prefix(a).ok()?))).unwrap_or_else(|| p.into());
        let project = real(to.settings().project());
        if [Some(self.budget.old_folder()), self.budget.server()].into_iter().flatten().any(|f| real(f).starts_with(&project)) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "The folder of the budget must not lie in the project."));
        }
        // An agent that could change the count could spend what it likes. The password of the database is enough for that.
        to.guard(self.budget.old_folder());
        if let Some(server) = self.budget.server() {
            to.lock_away(server);
        }
        *self.events() = Some(to.events());
        Ok(())
    }
}
