//! Has a local model give way while something else, such as a game, needs the graphics card, and go on once the card is free.
//!
//! [`Pause`] says whether to wait. While it is on, a file is there, so that whatever runs the model can stop it and start it again.
//! Only on Windows with an NVIDIA card so far. Elsewhere nothing is ever paused.

mod card;

pub use card::{others, Looked, Use};

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

/// All others together have the card work this much. Videos and moving wallpapers stay far below.
const PERCENT: u32 = 40;
/// One program holds this much of its memory. A game does so in its menu, too. A browser stays below.
const MEMORY_MB: u64 = 1_500;
/// How often to look.
const EACH: Duration = Duration::from_secs(5);
/// The same while the card is busy, so that a game notices nothing of it.
const EACH_BUSY: Duration = Duration::from_secs(15);
/// So many looks in a row have to find it busy. A window that opens keeps the card busy for a moment, too.
const BUSY: u32 = 2;
/// So many have to find it free. A game that loads can leave the card alone for a while.
const FREE: u32 = 4;
/// So many looks in a row that can't tell are waited for. After that, nothing waits for a card that can't be read.
const UNKNOWN: u32 = 20;

/// Whether the card is needed by something else. All clones are the same one.
#[derive(Clone)]
pub struct Pause(Arc<watch::Sender<Option<String>>>);

impl Default for Pause {
    fn default() -> Pause {
        Pause(Arc::new(watch::Sender::new(None)))
    }
}

impl Pause {
    pub fn is_on(&self) -> bool {
        self.0.borrow().is_some()
    }

    /// The program that needs the card. Which one that is may be private.
    pub fn program(&self) -> Option<String> {
        self.0.borrow().clone()
    }

    pub fn set(&self, program: Option<String>) {
        self.0.send_replace(program);
    }

    /// Returns once the card is free, and says whether it had to wait for that.
    pub async fn wait(&self) -> bool {
        let waited = self.is_on();
        // The sender is in here, so it can't be gone.
        let _ = self.0.subscribe().wait_for(Option::is_none).await;
        waited
    }

    /// Returns once the card is needed by something else.
    pub async fn begins(&self) {
        let _ = self.0.subscribe().wait_for(Option::is_some).await;
    }

    /// Watches the card for ever. What the server of the model uses, which listens at this port, does not
    /// count, and neither does what this program started.
    pub async fn watch(&self, port: u16, file: PathBuf) {
        let mut seen = Seen::default();
        // From before a restart. The model stays off until it is known that the card is free.
        if file.exists() {
            self.set(Some("another program".into()));
        }
        let (mut told, mut unknown) = (false, 0);
        loop {
            let now = others(port).await;
            let what = match &now {
                None => Some("The use of the graphics card can't be read, so nothing waits for it."),
                Some(l) if !l.with_memory => Some("The memory of the graphics card can't be read, so only programs that have it work count."),
                _ => None,
            };
            if let Some(what) = what.filter(|_| !told) {
                eprintln!("{what}");
                told = true;
            }
            let busy = now.as_ref().and_then(|l| busy_with(&l.all));
            // Such a look does not say that the card is free.
            unknown = if busy.is_none() && what.is_some() { unknown + 1 } else { 0 };
            let change = if (1..UNKNOWN).contains(&unknown) { None } else { seen.look(self.is_on(), busy) };
            if let Some(Err(e)) = change.map(|c| self.change(c, &file)) {
                eprintln!("{}: {e}", file.display());
            }
            // Writing it can fail, and without it the model keeps the card.
            if self.is_on() && !file.exists() {
                if let Err(e) = mark(&file) {
                    eprintln!("{}: {e}", file.display());
                }
            }
            tokio::time::sleep(if self.is_on() { EACH_BUSY } else { EACH }).await;
        }
    }

    /// Requests are held back before the model stops, and let go after it may start.
    fn change(&self, program: Option<String>, file: &Path) -> io::Result<()> {
        if let Some(name) = program {
            println!("The graphics card is needed by {name}. The model waits.");
            self.set(Some(name));
            return mark(file);
        }
        match std::fs::remove_file(file) {
            // The model would stay off, so requests go on waiting, and it is tried again.
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        println!("The graphics card is free again.");
        self.set(None);
        Ok(())
    }
}

fn mark(file: &Path) -> io::Result<()> {
    std::fs::write(file, "Another program needs the graphics card. Without this file, the model may run.\n")
}

/// The program that uses the card most, if they use so much that the model should give way.
fn busy_with<'a>(all: impl IntoIterator<Item = &'a Use>) -> Option<String> {
    let all: Vec<&Use> = all.into_iter().collect();
    let most = all.iter().max_by_key(|u| u.memory_mb).filter(|u| u.memory_mb >= MEMORY_MB);
    let works = || all.iter().max_by_key(|u| u.percent).filter(|_| all.iter().map(|u| u.percent).sum::<u32>() >= PERCENT);
    most.or_else(works).map(|u| u.name.clone())
}

/// Looks in a row that say something else than what holds now.
#[derive(Default)]
struct Seen(u32);

impl Seen {
    /// Gives what holds from now on, if that changes.
    fn look(&mut self, on: bool, busy: Option<String>) -> Option<Option<String>> {
        if on == busy.is_some() {
            self.0 = 0;
            return None;
        }
        self.0 += 1;
        if self.0 < if on { FREE } else { BUSY } {
            return None;
        }
        self.0 = 0;
        Some(busy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uses(name: &str, percent: u32, memory_mb: u64) -> Use {
        Use { name: name.into(), percent, memory_mb }
    }

    #[test]
    fn a_game_needs_the_card_and_the_usual_windows_do_not() {
        let usual = || vec![uses("brave.exe", 6, 900), uses("wallpaper64.exe", 12, 170), uses("claude.exe", 5, 100)];
        assert_eq!(busy_with(&usual()), None);
        assert_eq!(busy_with([]), None);
        let with = |u| busy_with(&usual().into_iter().chain([u]).collect::<Vec<_>>());
        assert_eq!(with(uses("game.exe", 80, 700)).as_deref(), Some("game.exe"));
        // In its menu, or in the background.
        assert_eq!(with(uses("game.exe", 0, 4_000)).as_deref(), Some("game.exe"));
    }

    #[test]
    fn it_takes_several_looks_in_a_row() {
        let game = || Some("game.exe".to_string());
        let mut s = Seen::default();
        assert_eq!([s.look(false, game()), s.look(false, None), s.look(false, game())], [None, None, None]);
        assert_eq!(s.look(false, game()), Some(game()));
        for _ in 0..3 {
            assert_eq!(s.look(true, None), None);
        }
        // Back in the game, so it starts over.
        assert_eq!(s.look(true, game()), None);
        for _ in 0..3 {
            assert_eq!(s.look(true, None), None);
        }
        assert_eq!(s.look(true, None), Some(None));
    }

    #[tokio::test(start_paused = true)]
    async fn the_file_is_there_as_long_as_requests_wait() {
        let dir = tempfile::tempdir().unwrap();
        let (file, p) = (dir.path().join("busy"), Pause::default());
        assert!(!p.wait().await);
        p.change(Some("game.exe".into()), &file).unwrap();
        assert!(p.is_on() && file.exists());
        p.begins().await;
        let (other, waits) = (p.clone(), p.wait());
        tokio::pin!(waits);
        assert!(tokio::time::timeout(Duration::from_secs(3_600), &mut waits).await.is_err());
        other.change(None, &file).unwrap();
        assert!(waits.await && !p.is_on() && !file.exists());
        other.change(None, &file).unwrap();
    }
}
