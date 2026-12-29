//! The container of one worker, from its first tool call to the end of the session.

use crate::engine::{Engine, Live, Ran, Way};
use crate::folder::{Begun, Look};
use misan_harness::settings::{display, Settings};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// How long a tool for files gets.
const PATIENCE: Duration = Duration::from_secs(60);
/// The most that such a tool takes in, a little over the largest file.
pub const MOST: usize = 17 << 20;

pub struct Inner {
    pub engine: Arc<Engine>,
    pub way: Way,
    /// Commands and changes hold it alone, so that nothing else runs or changes meanwhile.
    live: RwLock<Option<Live>>,
    /// Set when a container took the place of one whose `/tmp` is gone, until a command told that.
    anew: AtomicBool,
    had_one: AtomicBool,
}

/// A command from its start until its folder was looked at. If nobody waits for it any more, both are done without anyone waiting.
struct Working {
    engine: Arc<Engine>,
    settings: Arc<Settings>,
    /// Gone once it is over.
    left: Option<(Live, Begun, PathBuf)>,
}

impl Working {
    /// Looks at what the command made. Blocks.
    fn look(settings: &Settings, begun: &Begun, note: &Path) -> String {
        let text = begun.put_aside(settings, None);
        match std::fs::remove_file(note) {
            Ok(()) => text,
            Err(e) => format!("{text}\n\n[The note that this command ran could not be removed: {e}.]"),
        }
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        let Some((live, begun, note)) = self.left.take() else { return };
        let (engine, settings) = (self.engine.clone(), self.settings.clone());
        std::thread::spawn(move || {
            // Else it could go on making files. The note stays then, and the next start of the program looks again.
            if live.end().is_ok() {
                let text = Working::look(&settings, &begun, &note);
                if !text.is_empty() {
                    let _ = engine.tell(&format!("A command in {} was stopped.{text}", display(settings.project())));
                }
            }
        });
    }
}

/// What a command did, and what is to be said about it.
pub struct Done {
    pub ran: Ran,
    pub more: String,
}

impl Inner {
    pub fn new(engine: Arc<Engine>, way: Way) -> Inner {
        Inner { engine, way, live: RwLock::default(), anew: AtomicBool::new(false), had_one: AtomicBool::new(false) }
    }

    /// Waits until nothing else works in the container, and makes sure that it runs. With `all`, also that it keeps closed what is to be
    /// closed in the folder as it is now, which is returned. Else a file that somebody put there since could be seen.
    async fn alone(&self, settings: &Arc<Settings>, all: bool) -> Result<(RwLockWriteGuard<'_, Option<Live>>, Look), String> {
        let mut live = self.live.write().await;
        if live.as_ref().is_some_and(|l| !l.runs()) {
            *live = None;
        }
        if live.is_some() && !all {
            return Ok((live, Look::default()));
        }
        let look = look_at(settings).await?;
        if live.as_ref().is_some_and(|l| l.look.covers(&look)) {
            return Ok((live, look));
        }
        *live = None;
        self.engine.sweep().await;
        *live = Some(Live::start(&self.engine, &self.way, settings.project(), &look).await?);
        if self.had_one.swap(true, Ordering::Relaxed) {
            self.anew.store(true, Ordering::Relaxed);
        }
        Ok((live, look))
    }

    /// For what only reads. Several of them run at the same time.
    pub async fn reads(&self, settings: &Arc<Settings>, all: bool) -> Result<Holds<'_>, String> {
        let (live, _) = self.alone(settings, all).await?;
        Ok(Holds { engine: &self.engine, live: Either::Read(live.downgrade()) })
    }

    /// For what changes one file.
    pub async fn changes(&self, settings: &Arc<Settings>) -> Result<Holds<'_>, String> {
        let (live, _) = self.alone(settings, false).await?;
        Ok(Holds { engine: &self.engine, live: Either::Alone(live) })
    }

    /// Runs a command, and ends all that it started.
    pub async fn command(&self, settings: &Arc<Settings>, command: &str, most: Duration, room: (usize, usize)) -> Result<Done, String> {
        let (mut place, look) = self.alone(settings, true).await?;
        let mut more = self.engine.told().map(|t| format!("\n\n[{}]", t.trim())).unwrap_or_default();
        if self.anew.swap(false, Ordering::Relaxed) {
            more += "\n\n[The container was made anew before this, so what was in /tmp is gone.]";
        }
        let begun = Begun::new(settings.project(), &look, SystemTime::now() + most + PATIENCE);
        let note = self.engine.begins(&begun).map_err(|e| format!("Nothing was run, since it could not be noted: {e}"))?;
        let live = place.take().ok_or("The container is gone.")?;
        let mut working = Working { engine: self.engine.clone(), settings: settings.clone(), left: Some((live, begun, note)) };
        let Some((live, ..)) = &working.left else { return Err("The container is gone.".into()) };
        // From its input, so that a long one has room, and it finds nothing there to read.
        let shell = if self.engine.has_bash { "bash" } else { "sh" };
        const TAKE: &str =
            "exec \"$1\" -c 'MISAN_COMMAND=$(cat); exec </dev/null; eval \"unset MISAN_COMMAND; $MISAN_COMMAND\"' \"$1\"";
        let ran = live.run(&self.engine, TAKE, &[shell], command.as_bytes(), most, room).await;
        let runs = live.runs();
        let cleared = match &ran {
            Ok(Ran { code: Some(_), .. }) if runs => live.clear(&self.engine).await,
            _ => Err(String::new()),
        };
        match (&ran, &cleared) {
            (_, Ok(true)) => more += "\n\n[What it left running was stopped.]",
            (Ok(Ran { code: Some(_), .. }), Err(_)) if !runs => {
                more += "\n\n[The container ended meanwhile, for example since it had no memory left. The next call gets a new one.]"
            }
            _ => {}
        }
        let Some((live, begun, note)) = working.left.take() else { return Err("The container is gone.".into()) };
        let rules = settings.clone();
        // Nothing may stop this in the middle, and no other call may change the folder meanwhile.
        let after = tokio::task::spawn_blocking(move || {
            // One that may still run something has to go before the folder is looked at.
            let ended = if cleared.is_ok() { Ok(()) } else { live.end() };
            let text = match ended {
                Ok(()) => Working::look(&rules, &begun, &note),
                Err(e) => format!("\n\n[The container could not be ended, so it may still work on the task folder: {e}. Tell the user.]"),
            };
            (cleared.is_ok().then_some(live), text)
        });
        let (live, text) = after.await.map_err(|_| "What the command made could not be looked at. Tell the user.")?;
        *place = live;
        Ok(Done { ran: ran?, more: more + &text })
    }
}

async fn look_at(settings: &Arc<Settings>) -> Result<Look, String> {
    let settings = settings.clone();
    let look = tokio::task::spawn_blocking(move || Look::at(settings.project(), &settings)).await;
    look.map_err(|_| "The task folder could not be looked at.".into())
}

enum Either<'a> {
    Read(RwLockReadGuard<'a, Option<Live>>),
    Alone(RwLockWriteGuard<'a, Option<Live>>),
}

/// The container while a tool for files works in it.
pub struct Holds<'a> {
    engine: &'a Engine,
    live: Either<'a>,
}

impl Holds<'_> {
    fn live(&self) -> Option<&Live> {
        match &self.live {
            Either::Read(l) => l.as_ref(),
            Either::Alone(l) => l.as_ref(),
        }
    }

    /// Whether something empty is in the place of this file, which would be taken for the file itself.
    pub fn hides(&self, path: &Path) -> bool {
        self.live().is_some_and(|l| path.ancestors().any(|a| l.look.hidden.contains_key(a)))
    }

    pub async fn run(&self, script: &str, args: &[&str], input: &[u8]) -> Result<Ran, String> {
        let live = self.live().ok_or("The container is gone.")?;
        let ran = live.run(self.engine, script, args, input, PATIENCE, (MOST, 0)).await?;
        if ran.code.is_none() {
            return Err(format!("It took longer than {} seconds.", PATIENCE.as_secs()));
        }
        Ok(ran)
    }
}

