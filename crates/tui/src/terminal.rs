//! Takes the terminal over, and gives it back.

use crossterm::clipboard::CopyToClipboard;
use crossterm::event::{poll, read, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::Print;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::io::{self, IsTerminal, Stdout};
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// Nobody presses two keys within this time, but a terminal that pastes does.
const AT_ONCE: Duration = Duration::from_millis(8);
/// How long the end waits for the thread that reads keys. Once the terminal is gone, crossterm never comes back from that. Then it goes on
/// until the program ends.
const LETS_GO: Duration = Duration::from_secs(1);

pub struct Pressed {
    pub event: Event,
    /// It came right before or after another key, so it is likely part of a pasted text. Terminals on Windows send that as
    /// single keys. An Enter in it must not send the message, and no key of it may answer a question.
    pub pasted: bool,
}

type Hook = Box<dyn Fn(&panic::PanicHookInfo) + Sync + Send>;

/// The terminal is the window's as long as this lives.
pub struct Open {
    stop: Arc<AtomicBool>,
    keys: Option<JoinHandle<()>>,
    hook: Option<Arc<Hook>>,
    /// What parts of the program said as they broke. Written at once, it would be drawn over.
    said: Arc<Mutex<Vec<String>>>,
}

/// Asks the terminal to put this on the clipboard, which also works from afar. It does not say whether it did.
pub fn copy(text: &str) -> io::Result<()> {
    execute!(io::stdout(), CopyToClipboard::to_clipboard_from(text))
}

pub fn check() -> io::Result<()> {
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::Unsupported, "The window needs a terminal, but input or output leads elsewhere."))
}

pub fn open() -> io::Result<(Terminal<CrosstermBackend<Stdout>>, Open, UnboundedReceiver<Pressed>)> {
    enable_raw_mode()?;
    let said = Arc::new(Mutex::new(vec![]));
    let hook = Arc::new(panic::take_hook());
    let to = said.clone();
    panic::set_hook(Box::new(move |info| to.lock().unwrap_or_else(PoisonError::into_inner).push(info.to_string())));
    let stop = Arc::new(AtomicBool::new(false));
    let mut open = Open { stop: stop.clone(), keys: None, hook: Some(hook), said };
    // The last ones make the wheel of the mouse send arrow keys, so that marking text still works as everywhere. How it was
    // is kept for the end, since many terminals do this anyway, and other programs count on it.
    execute!(io::stdout(), EnterAlternateScreen, Print("\u{1b}[?1007s\u{1b}[?1007h"))?;
    // Not every console knows this.
    let _ = execute!(io::stdout(), EnableBracketedPaste);
    let (to, keys) = unbounded_channel();
    open.keys = Some(std::thread::Builder::new().name("keys".into()).spawn(move || drop(listen(&stop, &to)))?);
    Ok((Terminal::new(CrosstermBackend::new(io::stdout()))?, open, keys))
}

impl Drop for Open {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.keys.take() {
            let since = Instant::now();
            while !t.is_finished() && since.elapsed() < LETS_GO {
                std::thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        let _ = execute!(io::stdout(), Print("\u{1b}[?1007r"), LeaveAlternateScreen, cursor::Show);
        let _ = disable_raw_mode();
        // The hook can't be changed while this thread breaks.
        if let Some(hook) = self.hook.take().filter(|_| !std::thread::panicking()) {
            panic::set_hook(Box::new(move |info| hook(info)));
        }
        for text in self.said.lock().unwrap_or_else(PoisonError::into_inner).drain(..) {
            eprintln!("{text}");
        }
    }
}

/// The keys with a character that are held down.
#[derive(Default)]
struct Down(Vec<char>);

impl Down {
    /// The event, if it stands for something the user did. That a key is let go counts for nothing, except on Windows for a
    /// character typed by its number with Alt: it comes only as Alt is let go.
    fn take(&mut self, event: Event) -> Option<Event> {
        let Event::Key(key) = &event else { return Some(event) };
        let c = if let KeyCode::Char(c) = key.code { Some(c) } else { None };
        if key.kind != KeyEventKind::Release {
            self.0.extend(c.filter(|c| !self.0.contains(c)));
            return Some(event);
        }
        let c = c?;
        if self.0.is_empty() {
            // Others can come from a key that was pressed in another window, or from the last digit of the number.
            return (!c.is_ascii()).then(|| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)));
        }
        // Without Shift or AltGr, which may be let go first, the same key has another character.
        self.0.remove(self.0.iter().position(|d| *d == c).unwrap_or(0));
        None
    }
}

/// Reads keys on a thread of its own, since waiting for one blocks.
fn listen(stop: &AtomicBool, to: &UnboundedSender<Pressed>) -> io::Result<()> {
    let (mut last, mut held, mut down) = (None::<Instant>, None, Down::default());
    while !stop.load(Ordering::Relaxed) {
        let event = match held.take() {
            Some(e) => e,
            None if !poll(Duration::from_millis(50))? => continue,
            None => match down.take(read()?) {
                Some(e) => e,
                None => continue,
            },
        };
        let Event::Key(_) = &event else {
            let _ = to.send(Pressed { event, pasted: false });
            continue;
        };
        let now = Instant::now();
        let mut pasted = last.is_some_and(|l| now - l < AT_ONCE);
        if !pasted {
            while poll((now + AT_ONCE).saturating_duration_since(Instant::now()))? {
                let Some(next) = down.take(read()?) else { continue };
                pasted = matches!(next, Event::Key(_));
                held = Some(next);
                break;
            }
        }
        last = Some(now);
        let _ = to.send(Pressed { event, pasted });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Presses are written as they are, releases after a `^`.
    fn typed(keys: &str) -> String {
        let (mut down, mut out, mut chars) = (Down::default(), String::new(), keys.chars());
        while let Some(c) = chars.next() {
            let (c, kind) = if c == '^' { (chars.next().unwrap(), KeyEventKind::Release) } else { (c, KeyEventKind::Press) };
            let key = KeyEvent::new_with_kind(KeyCode::Char(c), KeyModifiers::NONE, kind);
            if let Some(Event::Key(KeyEvent { code: KeyCode::Char(c), kind: KeyEventKind::Press, .. })) = down.take(Event::Key(key)) {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn a_character_is_typed_once_and_also_by_its_number() {
        assert_eq!(typed("a^aä^äaaa^a"), "aäaaa");
        assert_eq!(typed("a^a^äb^b"), "aäb");
        // Shift or AltGr was let go first, also with the next key already down.
        assert_eq!(typed("!^1Ä^ä!a^1^a€^e"), "!Ä!a€");
        // Pressed in another window.
        assert_eq!(typed("^y"), "");
    }
}
