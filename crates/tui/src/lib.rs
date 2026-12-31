//! A window in the terminal for a session: the conversation, what the tools do, the questions of the guard, and a place to
//! type.
//!
//! The harness knows nothing of this crate. A program chooses with one line whether there is a window:
//!
//! ```no_run
//! # use misan_harness::session::{self, Config};
//! # async fn start(config: Config, window: bool) -> std::io::Result<()> {
//! if window {
//!     misan_tui::run(config).await?;
//! } else {
//!     let agent = session::start(config).await?;
//!     // Drive it yourself.
//! }
//! # Ok(())
//! # }
//! ```
//!
//! A program that never wants one leaves the crate out, and with it everything that draws.

mod apart;
mod app;
mod ask;
mod command;
mod link;
mod menu;
pub mod own;
pub mod requests;
mod terminal;
mod text;
mod view;

pub use apart::{Apart, AtTerminal};
pub use command::Command;
#[doc(hidden)]
pub use text::clean;

use app::{App, Want};
use futures::future::BoxFuture;
use link::{Left, News, Side, Wish};
use misan_harness::agent::{Agent, Ended};
use misan_harness::guard::Approver;
use misan_harness::local::Reach;
use misan_harness::model::Model;
use misan_harness::session::{self, Config};
use misan_harness::steer::Steer;
use ratatui::backend::Backend;
use ratatui::Terminal;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use terminal::Pressed;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use tokio::task::JoinHandle;

/// Whether whoever started this wants it to go on without a terminal, as `nohup` does.
#[cfg(unix)]
fn outlives_the_terminal() -> bool {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    match status.lines().find_map(|l| l.strip_prefix("SigIgn:")).and_then(|n| u64::from_str_radix(n.trim(), 16).ok()) {
        Some(ignored) => ignored & 1 == 1,
        // Elsewhere, nobody says so. `nohup` always leads what is printed away from the terminal.
        None => !io::IsTerminal::is_terminal(&io::stdout()),
    }
}

/// Returns once the system wants this program to end, or its terminal was closed. Whoever calls this ends in good order then, since
/// nothing else ends it by these signals any more. Without it, a database server of its own would go on. On Windows, it never returns.
#[doc(hidden)]
pub async fn told_to_end() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut hangup = if outlives_the_terminal() { None } else { signal(SignalKind::hangup()).ok() };
        let mut terminate = signal(SignalKind::terminate()).ok();
        std::future::poll_fn(|c| {
            let mut came = |s: &mut Option<tokio::signal::unix::Signal>| s.as_mut().is_some_and(|s| s.poll_recv(c).is_ready());
            if came(&mut hangup) || came(&mut terminate) { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
        })
        .await
    }
    #[cfg(not(unix))]
    std::future::pending().await
}

/// Time between two pictures. A fast model sends far more pieces than anyone can see.
const FRAME: Duration = Duration::from_millis(16);
/// How long an agent gets to end its turn when the window closes.
const LAST_WORDS: Duration = Duration::from_secs(3);

/// How long the program waits for what still runs once all is over.
const ENDS: Duration = Duration::from_secs(15);

/// The last session ended while git still made or removed a worktree. For those before it, the window said so.
static IS_UNSURE: AtomicBool = AtomicBool::new(false);

/// Ends the program's runtime. That waits for tools that were stopped but can't break off in the middle, such as git with a worktree, and
/// says so if it takes a while. Whether a worktree is left is always told. Nothing else is waited for much longer than for the last step of a
/// conversation, such as a database that doesn't answer.
pub fn finish(runtime: tokio::runtime::Runtime) {
    let (done, is_done) = std::sync::mpsc::channel::<()>();
    let says = std::thread::spawn(move || {
        if IS_UNSURE.load(Ordering::SeqCst) {
            eprintln!("Git was still making or removing a worktree. If it is there, it stays in .claude/worktrees. This waits until git is done.");
        } else if is_done.recv_timeout(LAST_WORDS) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            eprintln!("A tool still ends its work.");
        }
    });
    match IS_UNSURE.load(Ordering::SeqCst) {
        true => drop(runtime),
        false => runtime.shutdown_timeout(ENDS),
    }
    drop(done);
    let _ = says.join();
}

/// What is left when the window was closed.
#[derive(Clone, Debug, PartialEq)]
pub struct Closed {
    /// The id to go on with, if the session was saved. One in which nothing was said is not.
    pub session: Option<String>,
    /// The worktrees that the agents of the sessions were still in. Nothing removes them.
    pub worktrees: Vec<PathBuf>,
}

/// Whether the user wants a [browser](misan_harness::tools::browser) for the agent, as they say it with `--browser`.
pub fn browser(text: &str) -> Result<bool, String> {
    match text {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("--browser is on or off, not {text:?}.")),
    }
}

/// What a program does for the commands that need more than the session: `/clear`, `/resume`, `/branch`, `/model`, `/effort` and
/// `/folders`. Only it knows how its sessions and its models are made.
pub trait Program: Send + Sync {
    /// The configuration of another session: the saved one with this id, or a new one.
    fn config(&self, resume: Option<&str>) -> Result<Config, String>;

    /// The model of this name. `effort` is one of [`Program::efforts`], or nothing for what the service chooses.
    fn model(&self, name: &str, effort: Option<&str>) -> Result<Arc<dyn Model>, String>;

    /// The names of the models that there are.
    fn models(&self) -> BoxFuture<'_, Result<Vec<String>, String>>;

    /// How much a model can be told to think, the least first.
    fn efforts(&self) -> &[&str] {
        &[]
    }

    /// How much the first model thinks, if the program chose that.
    fn effort(&self) -> Option<String> {
        None
    }

    /// Commands of its own, besides those of the window.
    fn commands(&self) -> Vec<Command> {
        vec![]
    }

    /// Does one of them, with what the user typed after its name. The user gets to read the text, and the agent doesn't. Runs beside the
    /// agent, also while that is at work.
    fn command(&self, name: &str, _rest: &str) -> BoxFuture<'_, Result<String, String>> {
        let said = format!("This program does not offer /{name}.");
        Box::pin(async { Err(said) })
    }

    /// The folders besides the project in which agents change files without a question. Nothing if the program doesn't tell, and
    /// then there is no `/folders`.
    fn folders(&self) -> Option<Vec<PathBuf>> {
        None
    }

    /// Takes one of these folders back, also while an agent works. Gives what to tell the user.
    fn take_back(&self, _folder: &Path) -> Result<String, String> {
        Err("This program can't take a folder back.".into())
    }

    /// Something that the program has to say by itself, such as what came of work beside the session. This returns once there is something, and
    /// loses nothing if it is dropped before that. The user gets to read the text, and the agent doesn't.
    fn news(&self) -> BoxFuture<'_, String> {
        Box::pin(std::future::pending())
    }

    /// What goes along with the session of the last [`Program::config`]. Asked for once, right before that one starts.
    fn beside(&self) -> Arc<dyn Beside> {
        Arc::new(Nothing)
    }
}

/// What a program wants to know of one session or to put around its parts, such as to measure them. The window makes some of
/// them itself, so the configuration can't hold them.
pub trait Beside: Send + Sync {
    /// The way to the user, which is the window.
    fn user(&self, user: Arc<dyn Approver>) -> Arc<dyn Approver> {
        user
    }
    /// A model that the user chose with `/model` or `/effort`.
    fn model(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        model
    }
    /// The window shows this session from here on. One that could not start never comes to that.
    fn shown(&self) {}
    /// A turn is over. Not called if the model could not be reached.
    fn ended(&self, _: &Ended) {}
}

struct Nothing;
impl Beside for Nothing {}

/// Starts the session in a window, and returns once the user closes it.
///
/// The window answers for the user, so it takes the place of [`Config::approver`]. Nothing else of the configuration
/// changes. Without a terminal this fails before the session starts. It needs a Tokio runtime, best one with several
/// threads, so that the window stays quick while the agent works.
pub async fn run(config: Config) -> io::Result<Closed> {
    open(config, None).await
}

/// The same with all commands, some of which need the program.
pub async fn run_with(config: Config, program: Arc<dyn Program>) -> io::Result<Closed> {
    open(config, Some(program)).await
}

async fn open(config: Config, program: Option<Arc<dyn Program>>) -> io::Result<Closed> {
    terminal::check()?;
    let ready = begin(config, program).await?;
    let (mut terminal, _open, keys) = terminal::open()?;
    drive(&mut terminal, keys, ready).await
}

/// A session that no window shows yet.
struct Ready {
    agent: Agent,
    side: Side,
    news: UnboundedReceiver<News>,
}

async fn begin(mut config: Config, program: Option<Arc<dyn Program>>) -> io::Result<Ready> {
    let (side, news) = link::connect(&mut config, program);
    Ok(Ready { agent: session::start(config).await?, side, news })
}

/// A session in the window.
struct Running {
    work: JoinHandle<Left>,
    steer: Steer,
    news: UnboundedReceiver<News>,
}

impl Running {
    fn new(Ready { agent, side, news }: Ready) -> (App, Running) {
        let (wishes, wished) = unbounded_channel::<Wish>();
        let app = App::new(&agent, side.clone(), wishes);
        let steer = agent.steer();
        (app, Running { work: tokio::spawn(link::work(agent, wished, side)), steer, news })
    }

    /// Ends the agent.
    async fn end(self, app: App) -> Left {
        let Running { mut work, steer, news } = self;
        for id in steer.unread() {
            steer.take_back(id);
        }
        // Before the questions go. An agent that hears that nobody answers would begin its next call.
        steer.stop();
        drop(app);
        drop(news);
        match tokio::time::timeout(LAST_WORDS, &mut work).await {
            Ok(done) => done.unwrap_or_default(),
            Err(_) => {
                work.abort();
                // It lets go of its programs and its store before this returns.
                let _ = work.await;
                Left::Nothing
            }
        }
    }
}

/// Starts another session beside the one that runs, so that this one goes on if that fails.
fn another(app: &App, program: Arc<dyn Program>, resume: Option<String>) -> BoxFuture<'static, io::Result<Ready>> {
    let (chosen, effort) = (app.chosen.clone(), app.effort.clone());
    let local = app.local.clone();
    Box::pin(async move {
        let mut config = program.config(resume.as_deref()).map_err(io::Error::other)?;
        // A new session in the place of one that only knows local models is no way around that. A saved one has its own.
        if let (None, None, Some(l)) = (&resume, &config.reach, local) {
            config.reach = Some(Reach::LocalOnly(l));
        }
        // Made anew, since the program can have tied the first one to that session.
        if let Some(name) = chosen {
            config.model = program.beside().model(program.model(&name, effort.as_deref()).map_err(io::Error::other)?);
        }
        begin(config, Some(program)).await
    })
}

async fn drive<B: Backend>(terminal: &mut Terminal<B>, mut keys: UnboundedReceiver<Pressed>, ready: Ready) -> io::Result<Closed> {
    let program = ready.side.program.clone();
    let (mut app, mut running) = Running::new(ready);
    let mut starting: Option<BoxFuture<'static, io::Result<Ready>>> = None;
    let mut says = program.as_ref().map(|p| p.news());
    // The other session once it is there.
    let mut ready: Option<io::Result<Ready>> = None;
    let mut worktrees = vec![];
    let mut lost = false;
    let mut told = std::pin::pin!(told_to_end());
    let result = loop {
        match (app.wants.take(), &program) {
            (Some(Want::Copy(text)), _) => {
                if let Err(e) = terminal::copy(&text) {
                    app.note(format!("The terminal did not take it: {e}"));
                }
            }
            (Some(Want::Session(resume)), Some(p)) => {
                app.starting = Some(Instant::now());
                starting = Some(another(&app, p.clone(), resume));
            }
            _ => {}
        }
        // The user can call it off.
        starting.take_if(|_| app.starting.is_none());
        ready.take_if(|_| app.starting.is_none());
        app.tidy();
        if let Err(e) = terminal.draw(|f| app.draw(f)) {
            break Err(io::Error::other(e.to_string()));
        }
        if app.done {
            break Ok(());
        }
        let drawn = Instant::now();
        let wait = Duration::from_millis(if app.moves() { 100 } else { 1_000 });
        tokio::select! {
            key = keys.recv() => match key {
                Some(k) => app.press(k, Instant::now()),
                // The terminal is gone.
                None => break Ok(()),
            },
            Some(n) = running.news.recv() => app.hear(n),
            text = async { says.as_mut().expect("only asked when it is there").await }, if says.is_some() => {
                app.note(text);
                says = program.as_ref().map(|p| p.news());
            }
            // It only ends by itself when something in it broke.
            _ = &mut running.work => {
                lost = true;
                break Err(io::Error::other("The agent stopped unexpectedly."));
            }
            r = async { starting.as_mut().expect("only asked when it is there").await }, if starting.is_some() && ready.is_none() => ready = Some(r),
            () = &mut told => break Ok(()),
            () = tokio::time::sleep(wait) => {}
        }
        // Not while the user types a password: the rest of it would go to the new session, as a message.
        if let Some(r) = ready.take_if(|_| !matches!(app.open, Some(ask::Open::Typing(_)))) {
            (starting, app.starting) = (None, None);
            match r {
                Ok(r) => {
                    let (mut new, now_running) = Running::new(r);
                    new.follows(&mut app);
                    let before = app.spoken().then_some(app.session.is_some());
                    let old = std::mem::replace(&mut app, new);
                    let left = std::mem::replace(&mut running, now_running).end(old).await;
                    app.begins(before, &left);
                    if let Left::In(folder) = left {
                        worktrees.push(folder);
                    }
                }
                Err(e) => app.fails(&format!("The other session could not start, so this one goes on: {e}")),
            }
        }
        tokio::time::sleep(FRAME.saturating_sub(drawn.elapsed())).await;
        for _ in 0..10_000 {
            let Ok(n) = running.news.try_recv() else { break };
            app.hear(n);
        }
        while let Ok(k) = keys.try_recv() {
            app.press(k, Instant::now());
        }
    };
    let session = app.session.clone();
    if lost {
        return result.map(|()| Closed { session, worktrees });
    }
    let session = session.filter(|_| app.spoken());
    match running.end(app).await {
        Left::Nothing => {}
        Left::In(folder) => worktrees.push(folder),
        Left::Unsure => IS_UNSURE.store(true, Ordering::SeqCst),
    }
    result.map(|()| Closed { session, worktrees })
}

#[cfg(test)]
mod tests;
