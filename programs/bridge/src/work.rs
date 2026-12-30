//! The thread that has the database. The one that talks with the client never waits for it for long.
//!
//! It lets go of the database soon after the last call. Clients end their servers within half a second, and one that is killed can't stop the
//! server of the database, which would then be left behind if nobody else uses it.

use crate::home::{Base, Home};
use crate::look::{Answers, Done, No};
use crate::tools::Ask;
use misan_harness::local::Reach;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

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
        let done = answer(home, &mut base, &job.ask).unwrap_or_else(|No(text, why)| failed(&text, &why));
        // If nobody waits any more, it is said in the next call.
        let _ = job.tell.send(done);
    }
}

fn answer(home: &Home, base: &mut Option<Base>, ask: &Ask) -> Result<Done, No> {
    let reach = match home.reach() {
        Ok(Some(Reach::LocalOnly(_))) => {
            let text = "The user set the harness to local models only, so nothing is shown or changed from here.";
            return Err(No(format!("{text} Only the user can lift that, {}", home.lifts()), text.into()));
        }
        Ok(reach) => reach,
        Err(e) => {
            let text = "Whether the user set the harness to local models only can't be read, so nothing is shown or changed from here.";
            return Err(No(text.into(), format!("choices.json can't be read: {e}")));
        }
    };
    // Before the database is started for it.
    if ask.changes() && !home.may_change() {
        return Err(No(home.refused(), home.refused()));
    }
    if base.is_none() {
        IS_AT_SERVER.store(true, Ordering::SeqCst);
        let opened = Base::open(home);
        if !matches!(opened, Ok(Some(_))) {
            IS_AT_SERVER.store(false, Ordering::SeqCst);
        }
        *base = opened?;
    }
    let Some(there) = base else { return Err(No("The harness has not saved anything in this home yet.".into(), "no database".into())) };
    Answers::new(home, there, reach).answer(ask)
}
