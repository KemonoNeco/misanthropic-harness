//! The real Windows desktop for the computer tool.

use super::computer::{Area, Button, Key, Picture, Screen};
use enigo::{Axis, Coordinate, Direction, Enigo, Keyboard as _, Mouse as _, Settings};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use xcap::Monitor;

pub struct Desktop(Mutex<Enigo>);

fn text(e: impl std::fmt::Display) -> String {
    let e = e.to_string();
    format!("{}.", e.trim_end_matches('.'))
}

impl Desktop {
    /// Call this early in the program, before it opens a window. It tells Windows that this program counts in real
    /// pixels, since pictures and mouse would not fit together otherwise.
    pub fn new() -> Result<Desktop, String> {
        // Fails when it was set before, for example by the program's manifest. The check below shows whether that fits.
        let _ = enigo::set_dpi_awareness();
        let hand = Enigo::new(&Settings::default()).map_err(text)?;
        let seen = hand.main_display().map_err(text)?;
        for m in Monitor::all().map_err(text)? {
            if m.is_primary().map_err(text)? {
                let real = (m.width().map_err(text)? as i32, m.height().map_err(text)? as i32);
                if real != seen {
                    return Err("This program must be set to per-monitor DPI awareness to use the desktop.".into());
                }
            }
        }
        Ok(Desktop(Mutex::new(hand)))
    }

    fn hand(&self) -> MutexGuard<'_, Enigo> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What `steer` needs of a mouse.
trait Pointer {
    fn send(&mut self, to: (i32, i32)) -> Result<(), String>;
    /// A moment, since Windows moves it later than it is sent.
    fn wait(&mut self);
    fn at(&mut self) -> Result<(i32, i32), String>;
}

impl Pointer for Enigo {
    fn send(&mut self, (x, y): (i32, i32)) -> Result<(), String> {
        self.move_mouse(x, y, Coordinate::Abs).map_err(text)
    }
    fn wait(&mut self) {
        std::thread::sleep(Duration::from_millis(10));
    }
    fn at(&mut self) -> Result<(i32, i32), String> {
        self.location().map_err(text)
    }
}

/// Moves the mouse to `want`. Rounding can make it miss by a pixel or two far from the main monitor, which is made up
/// for from the place sent last. A larger miss is left alone, since the user may be moving it.
fn steer(mouse: &mut impl Pointer, want: (i32, i32)) -> Result<(), String> {
    let mut sent = want;
    let mut at = (0, 0);
    mouse.send(sent)?;
    for _ in 0..20 {
        mouse.wait();
        at = mouse.at()?;
        let off = (want.0 - at.0, want.1 - at.1);
        if off == (0, 0) {
            return Ok(());
        }
        if off.0.abs() <= 2 && off.1.abs() <= 2 {
            sent = (sent.0 + off.0, sent.1 + off.1);
            mouse.send(sent)?;
        }
    }
    let ((x, y), at) = (want, format!("{}, {}", at.0, at.1));
    Err(format!("The mouse did not get to {x}, {y} on the desktop, it is at {at}. The user may be moving it."))
}

fn way(down: bool) -> Direction {
    if down { Direction::Press } else { Direction::Release }
}

/// Letters and digits have the same key number everywhere. Signs are where a US keyboard has them.
fn native(key: Key) -> enigo::Key {
    use enigo::Key as K;
    // The numbers of F1 to F24 follow each other.
    const F1: u32 = 0x70;
    match key {
        Key::Ctrl => K::Control,
        Key::Alt => K::Alt,
        Key::Shift => K::Shift,
        Key::Win => K::Meta,
        Key::Enter => K::Return,
        Key::Tab => K::Tab,
        Key::Escape => K::Escape,
        Key::Space => K::Space,
        Key::Backspace => K::Backspace,
        Key::Delete => K::Delete,
        Key::Insert => K::Insert,
        Key::Home => K::Home,
        Key::End => K::End,
        Key::PageUp => K::PageUp,
        Key::PageDown => K::PageDown,
        Key::Up => K::UpArrow,
        Key::Down => K::DownArrow,
        Key::Left => K::LeftArrow,
        Key::Right => K::RightArrow,
        Key::CapsLock => K::CapsLock,
        Key::PrintScreen => K::PrintScr,
        Key::Menu => K::Apps,
        Key::F(n) => K::Other(F1 + u32::from(n) - 1),
        Key::Char(c) => match c {
            '+' | '=' => K::OEMPlus,
            '-' => K::OEMMinus,
            ',' => K::OEMComma,
            '.' => K::OEMPeriod,
            ';' => K::OEM1,
            '/' => K::OEM2,
            '`' => K::OEM3,
            '[' => K::OEM4,
            '\\' => K::OEM5,
            ']' => K::OEM6,
            '\'' => K::OEM7,
            c => K::Other(c.to_ascii_uppercase().into()),
        },
    }
}

impl Screen for Desktop {
    fn capture(&self) -> Result<Picture, String> {
        let one = |m: &Monitor| {
            let area = Area { left: m.x()?, top: m.y()?, width: m.width()?, height: m.height()? };
            Ok::<_, xcap::XCapError>(Picture { area, pixels: m.capture_image()? })
        };
        let all = Monitor::all().map_err(text)?;
        Picture::join(all.iter().map(one).collect::<Result<_, _>>().map_err(text)?)
    }

    fn cursor(&self) -> Result<(i32, i32), String> {
        self.hand().location().map_err(text)
    }

    fn move_to(&self, x: i32, y: i32) -> Result<(), String> {
        steer(&mut *self.hand(), (x, y))
    }

    fn button(&self, button: Button, down: bool) -> Result<(), String> {
        let button = match button {
            Button::Left => enigo::Button::Left,
            Button::Right => enigo::Button::Right,
            Button::Middle => enigo::Button::Middle,
        };
        self.hand().button(button, way(down)).map_err(text)
    }

    fn scroll(&self, right: i32, down: i32) -> Result<(), String> {
        let mut hand = self.hand();
        for (n, axis) in [(right, Axis::Horizontal), (down, Axis::Vertical)] {
            if n != 0 {
                hand.scroll(n, axis).map_err(text)?;
            }
        }
        Ok(())
    }

    fn text(&self, typed: &str) -> Result<(), String> {
        self.hand().text(typed).map_err(text)
    }

    fn key(&self, key: Key, down: bool) -> Result<(), String> {
        self.hand().key(native(key), way(down)).map_err(text)
    }
}

/// Only against a pretend mouse.
#[cfg(test)]
mod tests {
    use super::*;

    /// A mouse whose position can be read only after a wait.
    struct Late {
        at: (i32, i32),
        sent: Option<(i32, i32)>,
        /// How far to the left of where it is sent it lands.
        short: i32,
        sends: u32,
        stuck: bool,
    }

    impl Pointer for Late {
        fn send(&mut self, to: (i32, i32)) -> Result<(), String> {
            (self.sent, self.sends) = (Some(to), self.sends + 1);
            Ok(())
        }
        fn wait(&mut self) {
            if let Some((x, y)) = self.sent.take().filter(|_| !self.stuck) {
                self.at = (x - self.short, y);
            }
        }
        fn at(&mut self) -> Result<(i32, i32), String> {
            Ok(self.at)
        }
    }

    fn late(from: i32, short: i32) -> Late {
        Late { at: (from, 0), sent: None, short, sends: 0, stuck: false }
    }

    #[test]
    fn the_mouse_gets_there_from_close_by_and_despite_rounding() {
        for from in [100, 498, 499, 500, 501, 502] {
            for short in [-1, 0, 1, 2] {
                let mut mouse = late(from, short);
                assert_eq!(steer(&mut mouse, (500, 0)), Ok(()), "from {from}, short {short}");
                // A correction that was not needed would still move it after the click.
                assert_eq!((mouse.at, mouse.sent), ((500, 0), None), "from {from}, short {short}");
                assert!(mouse.sends <= 2);
            }
        }
    }

    #[test]
    fn a_mouse_that_is_far_off_is_left_alone() {
        let mut mouse = Late { stuck: true, ..late(100, 0) };
        assert!(steer(&mut mouse, (500, 0)).unwrap_err().contains("at 100, 0"));
        assert_eq!(mouse.sends, 1);
    }
}
