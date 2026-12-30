//! The thread that has the database. The one that talks with the client never waits for it for long.
//!
//! It lets go of the database soon after the last call. Clients end their servers within half a second, and one that is killed can't stop the
//! server of the database, which would then be left behind if nobody else uses it.

use crate::home::{Base, Home, LOCAL_ONLY, UNREAD};
use crate::look::{Answers, Done, No};
use crate::tools::Ask;
use misan_harness::decisions::{note_beside, Decider, Outcome, Outside};
use misan_harness::local::Reach;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

/// The rule that lets a change pass.
const CHANGES: &str = "changes are allowed in bridge/settings.json";
/// How long the database is kept after a call, for the next one.
const KEEP: Duration = Duration::from_secs(2);

/// Whether the database is in use, from before its server is started until after it is stopped. Whoever ends the program then leaves it behind.
pub static IS_AT_SERVER: AtomicBool = AtomicBool::new(false);

/// Also if the thread breaks down.
struct Gone;

impl Drop for Gone {
    fn drop(&mut self) {
        IS_AT_SERVER.store(false, Ordering::SeqCst);
    }
}

fn let_go(base: &mut Option<Base>) {
    *base = None;
    IS_AT_SERVER.store(false, Ordering::SeqCst);
}

pub struct Job {
    pub ask: Ask,
    pub tell: Sender<Done>,
}

pub struct Worker {
    pub jobs: Sender<Job>,
    pub thread: JoinHandle<()>,
}

/// An answer that gives nothing, with the reason for the record.
pub fn failed(text: &str, why: &str) -> Done {
    Done { text: text.into(), error: true, why: why.into() }
}

pub fn start(home: Home) -> std::io::Result<Worker> {
    let (jobs, get) = channel();
    let thread = std::thread::Builder::new().name("database".into()).spawn(move || run(&home, &get))?;
    Ok(Worker { jobs, thread })
}

fn run(home: &Home, get: &Receiver<Job>) {
    // Goes after the base.
    let _gone = Gone;
    let mut base: Option<Base> = None;
    loop {
        let job = match if base.is_some() { get.recv_timeout(KEEP) } else { get.recv().map_err(RecvTimeoutError::from) } {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                let_go(&mut base);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return let_go(&mut base),
        };
        let done = answer(home, &mut base, &job.ask);
        let refused = done.as_ref().err().and_then(|No(text, _)| home.rule(text));
        // If nobody waits any more, it is said in the next call.
        let _ = job.tell.send(done.unwrap_or_else(|No(text, why)| failed(&text, &why)));
        // The client need not wait for this, since nothing was done.
        if let Some(rule) = refused {
            let noted = open(home, &mut base).map_err(|e| e.to_string()).and_then(|there| note(home, there, &job.ask, Err(rule)));
            noted.unwrap_or_else(|e| eprintln!("misan-bridge: the history of decisions could not note a refusal: {e}"));
        }
    }
}

fn answer(home: &Home, base: &mut Option<Base>, ask: &Ask) -> Result<Done, No> {
    let reach = match home.reach() {
        Ok(Some(Reach::LocalOnly(_))) => {
            let text = LOCAL_ONLY;
            return Err(No(format!("{text} Only the user can lift that, {}", home.lifts()), text.into()));
        }
        Ok(reach) => reach,
        Err(e) => {
            let text = UNREAD;
            return Err(No(text.into(), format!("choices.json can't be read: {e}")));
        }
    };
    // Before the database is started for it.
    if ask.changes() && !home.may_change() {
        return Err(No(home.refused(), home.refused()));
    }
    let Some(there) = open(home, base)? else { return Err(No("The harness has not saved anything in this home yet.".into(), "no database".into())) };
    // Before it is done. If that fails, the work goes on, as it does in a session.
    if ask.changes() {
        note(home, Some(there), ask, Ok(CHANGES)).unwrap_or_else(|e| eprintln!("misan-bridge: the history of decisions could not note a change: {e}"));
    }
    Answers::new(home, there, reach).answer(ask)
}

/// Joins the database, if there is one.
fn open<'a>(home: &Home, base: &'a mut Option<Base>) -> Result<Option<&'a Base>, misan_database::Error> {
    if base.is_none() {
        IS_AT_SERVER.store(true, Ordering::SeqCst);
        let opened = Base::open(home);
        if !matches!(opened, Ok(Some(_))) {
            IS_AT_SERVER.store(false, Ordering::SeqCst);
        }
        *base = opened?;
    }
    Ok(base.as_ref())
}

/// Notes in the history of decisions which rule let this pass, or refused it. A client can be refused as often as it likes, so that counts up.
fn note(home: &Home, there: Option<&Base>, ask: &Ask, by: Result<&str, &str>) -> Result<(), String> {
    let Some(there) = there else { return Ok(()) };
    let (decided, (Ok(who) | Err(who))) = (if by.is_ok() { Outcome::Allowed } else { Outcome::Refused }, by);
    let (tool, input) = ask.shown(&|t| home.clean(t));
    let what = format!("bridge: {tool}");
    let line = Outside { decider: Decider::Rule, who, asked_by: Some(home.whom.program()), counts_up: by.is_err(), ..Outside::user(&what, &input, decided) };
    note_beside(&there.db, &line).map(drop).map_err(|e| e.to_string())
}
