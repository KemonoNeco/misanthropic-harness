//! The container of one worker, from its first tool call to the end of the session.

use crate::engine::{Engine, Live, Ran, Turn, Way};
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
    left: Option<(Live, Marks)>,
}

/// That a command runs: what is to be looked at after it, the note of that for the next start of the program, and the folder for itself.
struct Marks {
    begun: Begun,
    note: PathBuf,
    _turn: Turn,
}

/// Looks at what the command made. Blocks. The text is kept for the next command in the folder, since nobody may be waiting for it any
/// more, in the file whose name is returned. Only then the note goes, so that a cut in between loses nothing.
fn look_after(engine: &Engine, settings: &Settings, marks: Marks) -> (String, Option<PathBuf>) {
    let folder = settings.project();
    let text = marks.begun.put_aside(settings, None);
    let told = (!text.is_empty()).then(|| engine.tell(folder, &format!("A command in {} was stopped.{text}", display(folder)))).transpose();
    match told.and_then(|told| std::fs::remove_file(&marks.note).map(|()| told)) {
        Ok(told) => (text, told),
        Err(e) => (format!("{text}\n\n[The note that this command ran could not be removed: {e}.]"), None),
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        let Some((live, marks)) = self.left.take() else { return };
        let (engine, settings) = (self.engine.clone(), self.settings.clone());
        std::thread::spawn(move || {
            // Until then it could go on making files, so nobody else gets the folder. If the program ends before, its next start does this.
            while live.end().is_err() {
                std::thread::sleep(Duration::from_secs(5));
            }
            look_after(&engine, &settings, marks);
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

    /// Waits until nothing else works in the container, and makes sure that it runs. If it had to be started or a command is to run,
    /// also until no other command runs in the folder, which then stays so as long as the turn is held.
    async fn alone(&self, settings: &Arc<Settings>, need: Need) -> Result<(RwLockWriteGuard<'_, Option<Live>>, Option<(Look, Turn)>), String> {
        let mut live = self.live.write().await;
        if live.as_ref().is_some_and(|l| !l.runs()) {
            *live = None;
        }
        let is_enough = match (&*live, need) {
            (None, _) | (_, Need::Command) => false,
            (_, Need::OneFile) => true,
            (Some(l), Need::AllFiles) => l.look.covers(&look_at(settings).await?),
        };
        if is_enough {
            return Ok((live, None));
        }
        if live.is_none() {
            self.engine.sweep().await;
        }
        let turn = self.engine.turn(settings.project()).await?;
        let look = look_at(settings).await?;
        if !live.as_ref().is_some_and(|l| l.look.covers(&look)) {
            *live = None;
            *live = Some(Live::start(&self.engine, &self.way, settings.project(), &look).await?);
            if self.had_one.swap(true, Ordering::Relaxed) {
                self.anew.store(true, Ordering::Relaxed);
            }
        }
        Ok((live, Some((look, turn))))
    }

    /// For what only reads. Several of them run at the same time.
    pub async fn reads(&self, settings: &Arc<Settings>, need: Need) -> Result<Holds<'_>, String> {
        let (live, _) = self.alone(settings, need).await?;
        Ok(Holds { engine: &self.engine, live: Either::Read(live.downgrade()) })
    }

    /// For what changes one file.
    pub async fn changes(&self, settings: &Arc<Settings>) -> Result<Holds<'_>, String> {
        let (live, _) = self.alone(settings, Need::OneFile).await?;
        Ok(Holds { engine: &self.engine, live: Either::Alone(live) })
    }

    /// Runs a command, and ends all that it started.
    pub async fn command(&self, settings: &Arc<Settings>, command: &str, most: Duration, room: (usize, usize)) -> Result<Done, String> {
        let (mut place, Some((look, turn))) = self.alone(settings, Need::Command).await? else { return Err("The folder is not free.".into()) };
        let mut more = String::new();
        if self.anew.swap(false, Ordering::Relaxed) {
            more += "\n\n[The container was made anew before this, so what was in /tmp is gone.]";
        }
        let name = place.as_ref().map(|l| l.name.clone()).ok_or("The container is gone.")?;
        let begun = Begun::new(settings.project(), &look, &name, SystemTime::now() + most + PATIENCE);
        let note = self.engine.begins(&begun).map_err(|e| format!("Nothing was run, since it could not be noted: {e}"))?;
        let live = place.take().ok_or("The container is gone.")?;
        let mut working = Working { engine: self.engine.clone(), settings: settings.clone(), left: Some((live, Marks { begun, note, _turn: turn })) };
        let Some((live, _)) = &working.left else { return Err("The container is gone.".into()) };
        // From its input, so that a long one has room, and it finds nothing there to read.
        let shell = if self.engine.has_bash.load(Ordering::Relaxed) { "bash" } else { "sh" };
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
        // Nothing may stop this in the middle, and no other call may change the folder meanwhile.
        let after = tokio::task::spawn_blocking(move || {
            // One that may still run something has to go before the folder is looked at.
            if let Err(e) = if cleared.is_ok() { Ok(()) } else { working.left.as_ref().map_or(Ok(()), |(live, _)| live.end()) } {
                // Dropped here, this goes on trying.
                return (None, format!("\n\n[The container could not be ended, so it may still work on the task folder: {e}. Tell the user.]"), None);
            }
            let Some((live, marks)) = working.left.take() else { return Default::default() };
            let (text, note) = look_after(&working.engine, &working.settings, marks);
            (cleared.is_ok().then_some(live), text, note)
        });
        let (live, text, note) = after.await.map_err(|_| "What the command made could not be looked at. Tell the user.")?;
        *place = live;
        // From here on nothing waits, so what is taken is also handed over.
        let _ = note.map(std::fs::remove_file);
        more += &text;
        let earlier = |(_, text): (String, String)| format!("\n\n[Earlier: {}]", text.trim());
        self.engine.told(settings.project().to_str(), |all| more.extend(all.into_iter().map(earlier)));
        match ran {
            Ok(ran) => Ok(Done { ran, more }),
            Err(e) => Err(e + &more),
        }
    }
}

/// What a call needs of the container.
#[derive(Clone, Copy, PartialEq)]
pub enum Need {
    /// Only a file whose name was checked already.
    OneFile,
    /// That it keeps closed what is to be closed in the folder as it is now. Else a file that somebody put there since could be seen.
    AllFiles,
    /// The same, and that nothing else changes the folder.
    Command,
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

