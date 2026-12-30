//! The thread that has the database. The one that talks with the client never waits for it for long.
//!
//! It lets go of the database soon after the last call. Clients end their servers within half a second, and one that is killed can't stop the
//! server of the database, which would then be left behind if nobody else uses it.

use crate::home::{Base, Home, REFUSED};
use crate::look::{Done, Looks, No};
use crate::tools::Ask;
use misan_harness::local::Reach;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

/// How long the database is kept after a call, for the next one.
const KEEP: Duration = Duration::from_secs(2);

/// Whether the server of the database may just be starting or stopping. Whoever ends the program then leaves it behind.
pub static IS_AT_SERVER: AtomicBool = AtomicBool::new(false);

fn at_server<T>(what: impl FnOnce() -> T) -> T {
    IS_AT_SERVER.store(true, Ordering::SeqCst);
    let done = what();
    IS_AT_SERVER.store(false, Ordering::SeqCst);
    done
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
    let mut base: Option<Base> = None;
    loop {
        let job = match if base.is_some() { get.recv_timeout(KEEP) } else { get.recv().map_err(RecvTimeoutError::from) } {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                at_server(|| base = None);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return at_server(|| drop(base)),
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
            return Err(No(text.into(), text.into()));
        }
        Ok(reach) => reach,
        Err(e) => {
            let text = "Whether the user set the harness to local models only can't be read, so nothing is shown or changed from here.";
            return Err(No(text.into(), format!("choices.json can't be read: {e}")));
        }
    };
    // Before the database is started for it.
    if ask.changes() && !home.may_change() {
        return Err(No(REFUSED.into(), REFUSED.into()));
    }
    if base.is_none() {
        *base = at_server(|| Base::open(home))?;
    }
    let Some(there) = base else { return Err(No("The harness has not saved anything in this home yet.".into(), "no database".into())) };
    Looks::new(home, there, reach).answer(ask)
}
