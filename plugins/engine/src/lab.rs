//! Starts the real server on this computer, measures it and ends it.

use crate::bench;
use crate::computer::{Card, Computer, Now};
use crate::servers::{also_reads, apart, Options, Server, Start};
use crate::tune::{Broke, Lab, Look, Measured};
use futures::future::BoxFuture;
use misan_harness::settings::{display, native};
use misan_harness::tools::shell::kill;
use process_wrap::tokio::*;
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

/// More use of a card or the processor than this means that something else works.
pub const BUSY: u64 = 25;
/// A desktop with its programs hardly holds more than this on a card.
const DESKTOP_MB: u64 = 3_072;
/// How much of what the server prints is kept, to say why it ended.
const PRINTED: usize = 256 * 1024;
/// How long the memory of a card may take to be free again after a server ended.
const SETTLE: Duration = Duration::from_secs(10);
/// What an end and the look at memory take beside the measuring.
const ASIDE: Duration = crate::tune::ASIDE;

/// What to start.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub program: PathBuf,
    pub model: PathBuf,
    pub port: u16,
    /// The names of options that take one dash.
    pub short: BTreeSet<String>,
}

/// Whether something ended it that a program can't resist. Linux does that to one that takes much memory once that runs out. Then nothing
/// is printed. A shell that started the server gives the number on, with 128 added.
fn killed(status: &ExitStatus) -> bool {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(status);
    #[cfg(not(unix))]
    let signal = None::<i32>;
    signal == Some(9) || (cfg!(unix) && status.code() == Some(128 + 9))
}

/// Kills the server with everything that it started when this is dropped.
pub(crate) struct Running(pub Box<dyn ChildWrapper>);

impl Drop for Running {
    fn drop(&mut self) {
        kill(self.0.as_mut());
    }
}

/// The last that the server printed.
#[derive(Clone, Default)]
struct Printed(Arc<Mutex<VecDeque<u8>>>);

impl Printed {
    fn read(&self, from: Option<impl AsyncRead + Unpin + Send + 'static>) {
        let to = self.0.clone();
        tokio::spawn(async move {
            let (Some(mut from), mut part) = (from, vec![0; 16 * 1024]) else { return };
            while let Ok(n @ 1..) = from.read(&mut part).await {
                let mut all = to.lock().unwrap_or_else(PoisonError::into_inner);
                all.extend(&part[..n]);
                let over = all.len().saturating_sub(PRINTED);
                all.drain(..over);
            }
        });
    }

    fn text(&self) -> String {
        let all: Vec<u8> = self.0.lock().unwrap_or_else(PoisonError::into_inner).iter().copied().collect();
        String::from_utf8_lossy(&all).into_owned()
    }

    fn last_lines(&self) -> String {
        let text = self.text();
        let lines: Vec<_> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        lines[lines.len().saturating_sub(8)..].join("\n")
    }
}

/// The command that starts the server with these settings. `own` gives it a group of its own, which can be killed as a whole.
pub fn command(server: &dyn Server, target: &Target, options: &Options, scratch: &Path) -> Result<CommandWrap, String> {
    std::fs::create_dir_all(scratch).map_err(|e| format!("The folder {} can't be made: {e}.", display(scratch)))?;
    let arguments = server.arguments(&Start { model: &target.model, port: target.port, options, short: &target.short, scratch })?;
    Ok(CommandWrap::with_new(native(&target.program), |c| {
        c.args(arguments).stdin(Stdio::null());
        apart(server, &target.program, c);
    }))
}

/// Where the files of one start lie. They go with it, and nothing else does that is beside them.
struct Scratch {
    folder: PathBuf,
    /// The folder around it, if that was only made for this.
    around: Option<PathBuf>,
}

impl Scratch {
    /// How each of them begins, so that no folder of the user is taken for one.
    const NAME: &str = "misan-engine-";

    /// Makes a new one in this folder. Only for someone who holds the lock of the home folder, since what is left of others goes.
    fn new(all: &Path) -> Result<Scratch, String> {
        let around = (!all.exists()).then(|| all.to_path_buf());
        std::fs::create_dir_all(all).map_err(|e| format!("The folder {} can't be made: {e}.", display(all)))?;
        for old in std::fs::read_dir(all).into_iter().flatten().flatten() {
            if old.file_name().to_string_lossy().starts_with(Scratch::NAME) && old.file_type().is_ok_and(|t| t.is_dir()) {
                let _ = std::fs::remove_dir_all(old.path());
            }
        }
        let names = (1..1000).map(|n| all.join(format!("{}{}-{n}", Scratch::NAME, std::process::id())));
        let folder = names.into_iter().find(|f| std::fs::create_dir(f).is_ok());
        let folder = folder.ok_or_else(|| format!("No folder can be made in {}.", display(all)))?;
        Ok(Scratch { folder, around })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
        // Only if nothing is in it.
        let _ = self.around.as_ref().map(std::fs::remove_dir);
    }
}

/// Says so if much of the memory of a card is taken before a start. A server that finds too little there puts a part of the model
/// beside the card, where it is far slower, and nothing in the result would tell. Each card counts by itself, since a full one is
/// easily missed beside empty ones.
///
/// What an own server held is free again by then, since [`RealLab::measured`] waits for that. If it takes even longer, this makes
/// the next start wait too.
///
/// The cards in `unused`, by number, are none of the server's business.
fn taken(cards: Option<&[Card]>, free_mb: Option<&[u64]>, unused: &[usize]) -> Option<String> {
    let cards = cards?;
    let free = free_mb.filter(|f| f.len() == cards.len())?;
    let (at, card, taken) = cards.iter().zip(free).enumerate().filter(|(i, _)| !unused.contains(i)).find_map(|(i, (card, free))| {
        let taken = card.memory_mb.checked_sub(*free)?;
        (taken > DESKTOP_MB.max(card.memory_mb / 4)).then_some((i, card, taken))
    })?;
    // Numbered as the driver does it, since two cards can have the same name.
    let which = if cards.len() > 1 { format!("graphics card {at} ({})", card.name) } else { "the graphics card".into() };
    Some(format!("{taken} of the {} MB on {which} are taken, for example by a model server that still runs", card.memory_mb))
}

/// Ends when the user wants to stop, and never if nobody can say so any more.
async fn stopped(mut stop: watch::Receiver<bool>) {
    if stop.wait_for(|s| *s).await.is_err() {
        std::future::pending::<()>().await
    }
}

type Tell<'a> = Box<dyn FnMut(&str) + Send + 'a>;

pub struct RealLab<'a> {
    pub server: &'a dyn Server,
    pub target: Target,
    pub computer: Computer,
    /// The cards that the server leaves alone with your settings, by number.
    pub unused: Vec<usize>,
    /// Each start gets a folder in this one, for files that the server needs while it runs.
    pub scratch: PathBuf,
    /// Becomes true when the user wants to stop.
    pub stop: watch::Receiver<bool>,
    tell: Mutex<Tell<'a>>,
    /// How much something else may work, in percent.
    pub busy: u64,
    began: Instant,
}

impl<'a> RealLab<'a> {
    pub fn new(server: &'a dyn Server, target: Target, computer: Computer, scratch: PathBuf, stop: watch::Receiver<bool>) -> RealLab<'a> {
        RealLab { server, target, computer, unused: vec![], scratch, stop, tell: Mutex::new(Box::new(|_| {})), busy: BUSY, began: Instant::now() }
    }

    /// Who hears how it goes on.
    pub fn telling(mut self, tell: impl FnMut(&str) + Send + 'a) -> RealLab<'a> {
        self.tell = Mutex::new(Box::new(tell));
        self
    }

    /// What belongs to the cards that the server may use, from a list of all.
    fn used<'b, T>(&'b self, all: &'b [T]) -> impl Iterator<Item = &'b T> + use<'a, 'b, T> {
        all.iter().enumerate().filter(|(i, _)| !self.unused.contains(i)).map(|(_, one)| one)
    }

    /// How much memory is free, in all and on the cards that the server may use.
    fn free(&self, now: &Now) -> (Option<u64>, Option<u64>) {
        let cards = self.computer.cards.as_ref().filter(|c| self.used(c).next().is_some());
        // If the driver does not say what is free, all of it is taken to be. Then only the rest can stop a start.
        let said = now.cards_free_mb.as_ref().map(|all| self.used(all).sum());
        let on_cards = said.or_else(|| Some(self.used(cards?).map(|c| c.memory_mb).sum()));
        (now.memory_free_mb.map(|mb| mb + on_cards.unwrap_or(0)), on_cards)
    }

    async fn started(&self, options: &Options, printed: &Printed, scratch: &Path) -> Result<(Running, Option<String>), Broke> {
        let options = &self.server.for_tests(options).map_err(Broke::Failed)?;
        let key = self.server.key(&self.target.model, options).map_err(Broke::Failed)?;
        let port = self.target.port;
        if std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2)).is_ok() {
            return Err(Broke::Failed(format!("Something answers at port {port} already. If that is your server, end it first.")));
        }
        let mut wrap = command(self.server, &self.target, options, scratch).map_err(Broke::Failed)?;
        wrap.command_mut().stdout(Stdio::piped()).stderr(Stdio::piped());
        wrap.wrap(KillOnDrop);
        #[cfg(windows)]
        wrap.wrap(CreationFlags(0x0800_0000)).wrap(JobObject);
        #[cfg(unix)]
        wrap.wrap(ProcessGroup::leader());
        let mut child = wrap.spawn().map_err(|e| Broke::Failed(format!("{} can't be started: {e}.", display(&self.target.program))))?;
        printed.read(child.stdout().take());
        printed.read(child.stderr().take());
        Ok((Running(child), key))
    }

    /// Why it did not answer, and how it ended if it did. It is only asked while nobody here has ended the server.
    fn why(&self, printed: &Printed, what: &str, ended: Option<std::io::Result<ExitStatus>>) -> Broke {
        let killed = ended.as_ref().is_some_and(|e| e.as_ref().is_ok_and(killed));
        let how = ended.map(|e| format!(" The server ended with {}.", e.map_or("an error".into(), |s| s.to_string()))).unwrap_or_default();
        let likely = if killed { " Something else ended it, most likely the system, since memory ran out." } else { "" };
        let text = format!("{what}{how}{likely} The last that it printed:\n{}", printed.last_lines());
        let text = text.trim_start().to_string();
        if killed || self.server.no_memory(&printed.text()) { Broke::NoMemory(text) } else { Broke::Failed(text) }
    }

    async fn run(&self, child: &mut Running, key: Option<&str>, printed: &Printed) -> Result<Measured, Broke> {
        let ended = async |child: &mut Running| {
            let status = child.0.inner_mut().wait().await;
            // What it printed last can still be on its way.
            tokio::time::sleep(Duration::from_millis(200)).await;
            self.why(printed, "", Some(status))
        };
        let ready = async {
            while !self.server.ready(self.target.port).await {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        tokio::select! {
            why = ended(child) => return Err(why),
            _ = ready => {}
        }
        if let Some(file) = self.server.read_too(&printed.text()) {
            return Err(Broke::Failed(also_reads(&file)));
        }
        tokio::select! {
            // A server that ran out of memory first breaks off the request, and then ends.
            biased;
            why = ended(child) => Err(why),
            got = bench::run(self.server, self.target.port, key) => match got {
                Ok(m) => Ok(m),
                Err(why) => {
                    let ended = tokio::time::timeout(Duration::from_secs(2), child.0.inner_mut().wait()).await.ok();
                    Err(self.why(printed, &why, ended))
                }
            },
        }
    }

    async fn measured(&mut self, options: &Options, most: Duration) -> Result<Measured, Broke> {
        let printed = Printed::default();
        let before = Now::look().await;
        // It goes after the server, wherever this ends.
        let scratch = Scratch::new(&self.scratch).map_err(Broke::Failed)?;
        let (mut child, key) = self.started(options, &printed, &scratch.folder).await?;
        let result = tokio::select! {
            _ = stopped(self.stop.clone()) => Err(Broke::Stopped),
            r = tokio::time::timeout(most.saturating_sub(ASIDE), self.run(&mut child, key.as_deref(), &printed)) => r.unwrap_or(Err(Broke::TooLong)),
        };
        if matches!(result, Err(Broke::Stopped)) {
            // First of all, since a look at the memory takes a while, and who is in a hurry ends this program meanwhile.
            return Err(Broke::Stopped);
        }
        let during = Now::look().await;
        drop(child);
        drop(scratch);
        let settles = Instant::now();
        while settles.elapsed() < SETTLE {
            let now = Now::look().await;
            if now.card_free_mb().zip(before.card_free_mb()).is_none_or(|(now, before)| now + 256 >= before) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let took = self.free(&before).0.zip(self.free(&during).0).map(|(before, during)| before.saturating_sub(during));
        // Without a word of the driver, only a part of it is known.
        let whole = before.cards_free_mb.is_some() || self.computer.cards.as_ref().is_some_and(Vec::is_empty);
        result.map(|m| Measured { memory_mb: took.filter(|mb| whole && *mb > 0), ..m })
    }
}

impl Lab for RealLab<'_> {
    fn now(&self) -> Duration {
        self.began.elapsed()
    }

    fn look(&mut self) -> BoxFuture<'_, Look> {
        Box::pin(async move {
            let now = Now::look().await;
            let busy = |what: &str, percent: Option<u64>| percent.filter(|p| *p > self.busy).map(|p| format!("the {what} is at {p}%"));
            let taken = taken(self.computer.cards.as_deref(), now.cards_free_mb.as_deref(), &self.unused);
            let percent = now.cards_percent.as_ref().and_then(|all| self.used(all).max().copied());
            let busy = busy("graphics card", percent).or(taken).or(busy("processor", now.processor_percent));
            let (free_mb, card_free_mb) = self.free(&now);
            Look { busy, free_mb, card_free_mb }
        })
    }

    fn wait(&mut self, time: Duration) -> BoxFuture<'_, bool> {
        let stop = self.stop.clone();
        Box::pin(async move { tokio::time::timeout(time, stopped(stop)).await.is_err() })
    }

    fn measure<'b>(&'b mut self, options: &'b Options, most: Duration) -> BoxFuture<'b, Result<Measured, Broke>> {
        Box::pin(self.measured(options, most))
    }

    fn tell(&mut self, text: &str) {
        (self.tell.get_mut().unwrap_or_else(PoisonError::into_inner))(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Q11.
    #[test]
    fn a_card_that_something_else_fills_is_busy_and_one_with_a_desktop_is_not() {
        let card = |gb: u64| Card { name: "Card".into(), memory_mb: gb * 1024, driver: "1".into() };
        let after = |cards: &[Card], held: &[u64]| taken(Some(cards), Some(&cards.iter().zip(held).map(|(c, h)| c.memory_mb - h).collect::<Vec<_>>()), &[]);
        assert_eq!(after(&[card(24)], &[20_000]).unwrap(), "20000 of the 24576 MB on the graphics card are taken, for example by a model server that still runs");
        assert!(after(&[card(8)], &[4_000]).is_some() && after(&[card(24), card(24)], &[20_000, 0]).is_some());
        // Screens, a browser and what the driver keeps.
        assert!(after(&[card(8)], &[2_500]).is_none() && after(&[card(24)], &[4_000]).is_none());
        // Without a card, or a word of its driver, there is nothing to say.
        assert!(taken(Some(&[]), None, &[]).is_none() && taken(None, Some(&[1]), &[]).is_none() && taken(Some(&[card(8)]), None, &[]).is_none());
    }

    /// Q11: a card that does not say what is free is taken to be free, and known to be a card.
    #[test]
    fn what_is_free_on_the_cards_is_told_apart_also_if_the_driver_does_not_say_it() {
        let target = Target { program: "p".into(), model: "m".into(), port: 1, short: BTreeSet::new() };
        let cards = vec![Card { name: "Card".into(), memory_mb: 8_192, driver: "1".into() }];
        let server = crate::servers::all().remove(0);
        let lab = |cards| RealLab::new(server.as_ref(), target.clone(), Computer { cards, ..Computer::default() }, "s".into(), watch::channel(false).1);
        let now = Now { memory_free_mb: Some(1_000), ..Now::default() };
        let said = Now { cards_free_mb: Some(vec![5_000]), ..now.clone() };
        assert_eq!(lab(Some(cards.clone())).free(&now), (Some(9_192), Some(8_192)));
        assert_eq!(lab(Some(cards.clone())).free(&said), (Some(6_000), Some(5_000)));
        assert_eq!((lab(Some(vec![])).free(&now), lab(None).free(&now)), ((Some(1_000), None), (Some(1_000), None)));
        // What is free on a card that the server leaves alone is of no use to it.
        let mut without = lab(Some(cards));
        without.unused = vec![0];
        assert_eq!((without.free(&now).0, without.free(&said).0), (Some(1_000), Some(1_000)));
    }

    /// Q11: beside large empty cards, a full one is a small part of all memory.
    #[test]
    fn each_of_several_cards_is_looked_at_and_the_full_one_is_named() {
        let card = |name: &str, gb: u64| Card { name: name.into(), memory_mb: gb * 1024, driver: "1".into() };
        let cards = [card("Large", 24), card("Small", 8), card("Large", 24)];
        let free = |held: [u64; 3]| [24_576 - held[0], 8_192 - held[1], 24_576 - held[2]];
        let after = |held| taken(Some(&cards), Some(&free(held)), &[]);
        assert_eq!(after([0, 7_000, 0]).unwrap(), "7000 of the 8192 MB on graphics card 1 (Small) are taken, for example by a model server that still runs");
        assert!(after([0, 0, 20_000]).unwrap().contains("on graphics card 2 (Large)"));
        // A desktop on each of them is no other program that works.
        assert!(after([4_000, 2_500, 4_000]).is_none());
        // Which number belongs to which card is not known if there are more or fewer.
        assert!(taken(Some(&cards), Some(&[0, 0]), &[]).is_none());
        // One that the server leaves alone may be full.
        assert!(taken(Some(&cards), Some(&free([0, 7_000, 0])), &[1]).is_none());
        assert!(taken(Some(&cards), Some(&free([0, 7_000, 20_000])), &[1]).unwrap().contains("card 2"));
    }

    /// The home folder can be any folder of the user, with a folder of the same name.
    #[test]
    fn what_a_start_needs_takes_no_folder_of_the_user_along() {
        let dir = tempfile::tempdir().unwrap();
        let all = dir.path().join("run");
        let one = Scratch::new(&all).unwrap();
        std::fs::write(one.folder.join("config.json"), "{}").unwrap();
        drop(one);
        assert!(!all.exists());

        std::fs::create_dir_all(all.join("mine")).unwrap();
        std::fs::write(all.join("mine/notes.txt"), "mine").unwrap();
        // This one is left from a measurement that was killed.
        std::fs::create_dir(all.join("misan-engine-1-1")).unwrap();
        drop(Scratch::new(&all).unwrap());
        assert_eq!(std::fs::read_dir(&all).unwrap().count(), 1);
        assert_eq!(std::fs::read_to_string(all.join("mine/notes.txt")).unwrap(), "mine");
        // Also an empty one stays that was there before.
        std::fs::remove_dir_all(all.join("mine")).unwrap();
        drop(Scratch::new(&all).unwrap());
        assert!(all.exists());
    }
}
