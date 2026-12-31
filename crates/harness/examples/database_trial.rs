//! Tries on this computer whether the harness can bring its own PostgreSQL: it starts one, saves a session, ends, starts again and
//! finds the session, and leaves no process behind. It asks no model and touches no saved session of yours.
//!
//! `cargo run -p misan-harness --example database_trial`

use futures::future::BoxFuture;
use misan_database::{Place, Server};
use misan_harness::guard::{Answer, Approver, Choice, Question};
use misan_harness::model::{Heard, Model, ModelError, Reply, Request};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

struct Says;

impl Model for Says {
    fn name(&self) -> &str {
        "trial"
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async { Ok(Reply { text: "A walnut.".into(), ..Reply::default() }) })
    }
}

struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::No })
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}

type Done = Result<(), Box<dyn std::error::Error>>;

/// What one program does: the first saves a session, the second finds it.
async fn part(folder: &Path, is_first: bool) -> Done {
    let start = Instant::now();
    let server = Server::start(&folder.join("database"), &|t| println!("  {t}"))?;
    println!("  The database runs after {:.1?}.", start.elapsed());
    let store = Store::in_database(&folder.join("store"), Place::own(Arc::new(server)))?;
    if is_first {
        let project = folder.join("project");
        std::fs::create_dir_all(&project)?;
        let mut c = Config::new(Arc::new(Says), Settings::new(&project)?, Arc::new(Nobody));
        c.skills.clear();
        c.store = Some(store);
        let mut agent = session::start(c).await?;
        let start = Instant::now();
        agent.say("Größe of a nut?", &mut |_| {}).await?;
        println!("  A session is saved: {:?}, after {:.1?}.", agent.is_saved(), start.elapsed());
        return if agent.is_saved() == Some(true) { Ok(()) } else { Err("the session was not saved".into()) };
    }
    let all = store.list(&Which::default())?;
    let found = store.search("walnut", 10)?.len();
    println!("  Found {} session, which begins with {:?}. The search finds its answer {found} time.", all.len(), all[0].first);
    if (all.len(), found) == (1, 1) { Ok(()) } else { Err("the session was not found".into()) }
}

/// The processes that belong to the server in this folder.
fn left(folder: &Path) -> Vec<String> {
    // Its first process, which all others belong to.
    let file = std::fs::read_to_string(folder.join("database/data/postmaster.pid")).unwrap_or_default();
    let list = if cfg!(windows) {
        let what = "Get-CimInstance Win32_Process -Filter \"Name='postgres.exe'\" | ForEach-Object { \"$($_.ProcessId) $($_.ExecutablePath)\" }";
        Command::new("powershell").args(["-NoProfile", "-Command", what]).output()
    } else {
        Command::new("ps").args(["-A", "-o", "pid=", "-o", "args="]).output()
    };
    let list = list.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let here = folder.join("database").to_string_lossy().into_owned();
    let of_it = |l: &&str| l.contains("postgres") && l.contains(&here);
    list.lines().filter(of_it).map(String::from).chain(file.lines().next().map(|n| format!("process {n}"))).collect()
}

fn main() -> Done {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let mut args = std::env::args().skip(1);
    if let (Some(which), Some(folder)) = (args.next(), args.next()) {
        return runtime.block_on(part(Path::new(&folder), which == "first"));
    }
    let folder = std::env::temp_dir().join(format!("misan-database-trial-{}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let folder = folder.canonicalize()?;
    let shown = folder.to_string_lossy().replace(r"\\?\", "");
    println!("Everything lies in {shown}. The first start fetches PostgreSQL from GitHub.");
    let mut failed = vec![];
    for which in ["first", "second"] {
        println!("The {which} program:");
        let done = Command::new(std::env::current_exe()?).args([which, &shown]).status()?;
        if !done.success() {
            failed.push(format!("the {which} program failed ({done})"));
        }
        let left = left(Path::new(&shown));
        println!("  It ended. Processes that it left: {}", if left.is_empty() { "none".into() } else { left.join(", ") });
        if !left.is_empty() {
            failed.push(format!("the {which} program left a process"));
        }
    }
    if !failed.is_empty() {
        println!("It did NOT work: {}. The folder stays, with what the server said in the file `messages`.", failed.join(", "));
        std::process::exit(1);
    }
    std::fs::remove_dir_all(&folder)?;
    println!("It works. The folder is gone again.");
    Ok(())
}
