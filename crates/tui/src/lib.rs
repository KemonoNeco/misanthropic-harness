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

mod app;
mod ask;
mod link;
mod terminal;
mod text;
mod view;

#[doc(hidden)]
pub use text::clean;

use app::App;
use link::{News, Wish};
use misan_harness::agent::Agent;
use misan_harness::session::{self, Config};
use ratatui::backend::Backend;
use ratatui::Terminal;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use terminal::Pressed;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// Time between two pictures. A fast model sends far more pieces than anyone can see.
const FRAME: Duration = Duration::from_millis(16);
/// How long an agent gets to end its turn when the window closes.
const LAST_WORDS: Duration = Duration::from_secs(3);

/// What is left when the window was closed.
#[derive(Clone, Debug, PartialEq)]
pub struct Closed {
    /// The id to go on with, if the session was saved. One in which nothing was said is not.
    pub session: Option<String>,
    /// The worktree that the agent was still in. Nothing removes it.
    pub worktree: Option<PathBuf>,
}

/// Starts the session in a window, and returns once the user closes it.
///
/// The window answers for the user, so it takes the place of [`Config::approver`]. Nothing else of the configuration
/// changes. Without a terminal this fails before the session starts. It needs a Tokio runtime, best one with several
/// threads, so that the window stays quick while the agent works.
pub async fn run(mut config: Config) -> io::Result<Closed> {
    terminal::check()?;
    let (to, news) = link::connect(&mut config);
    let project = config.settings.project().file_name().unwrap_or_default().to_string_lossy().into();
    let agent = session::start(config).await?;
    let (mut terminal, _open, keys) = terminal::open()?;
    drive(&mut terminal, keys, to, news, agent, project).await
}

async fn drive<B: Backend>(
    terminal: &mut Terminal<B>,
    mut keys: UnboundedReceiver<Pressed>,
    to: UnboundedSender<News>,
    mut news: UnboundedReceiver<News>,
    agent: Agent,
    project: String,
) -> io::Result<Closed> {
    let session = agent.is_saved().map(|_| agent.address().session().to_string());
    let (wishes, wished) = unbounded_channel::<Wish>();
    let mut app = App::new(&agent, project, wishes);
    let steer = agent.steer();
    let mut work = tokio::spawn(link::work(agent, wished, to));
    let mut lost = None;
    let result = loop {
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
            Some(n) = news.recv() => app.hear(n),
            // It only ends by itself when something in it broke.
            r = &mut work => {
                lost = Some(r);
                break Err(io::Error::other("The agent stopped unexpectedly."));
            }
            () = tokio::time::sleep(wait) => {}
        }
        tokio::time::sleep(FRAME.saturating_sub(drawn.elapsed())).await;
        for _ in 0..10_000 {
            let Ok(n) = news.try_recv() else { break };
            app.hear(n);
        }
        while let Ok(k) = keys.try_recv() {
            app.press(k, Instant::now());
        }
    };
    if lost.is_some() {
        return result.map(|()| Closed { session, worktree: None });
    }
    let session = session.filter(|_| app.spoken());
    // Questions that are open count as not answered.
    drop(app);
    drop(news);
    for id in steer.unread() {
        steer.take_back(id);
    }
    steer.stop();
    let worktree = match tokio::time::timeout(LAST_WORDS, &mut work).await {
        Ok(done) => done.ok().flatten(),
        Err(_) => {
            work.abort();
            // It lets go of its programs and its store before this returns.
            let _ = work.await;
            None
        }
    };
    result.map(|()| Closed { session, worktree })
}

#[cfg(test)]
mod tests;
