//! The user's screen, mouse and keyboard, for any model that can see pictures.

use super::*;
use crate::guard::OneAtATime;
use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::{self, FilterType};
pub use image::RgbaImage;
use image::{DynamicImage, RgbImage};
use serde::Deserialize;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The longest side of a picture for the model. Services scale larger ones down, and then coordinates would be off.
const LONGEST: u32 = 1280;
/// How much a zoom may enlarge.
const ENLARGE: f64 = 4.0;
const MOST_PIXELS: u64 = 100_000_000;
const MOST_TEXT: usize = 10_000;
const MOST_SCROLL: i32 = 100;
const LONGEST_WAIT: f64 = 10.0;

/// A part of the desktop, in the units that the mouse counts in. The main monitor starts at 0, 0, so others can lie at
/// negative places.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

/// What the screen shows. There can be more or fewer pixels than the area has units.
#[derive(Clone)]
pub struct Picture {
    pub area: Area,
    pub pixels: RgbaImage,
}

impl Picture {
    /// One picture of several monitors, each at its place. Needs one pixel for each unit. Gaps stay black.
    pub fn join(mut monitors: Vec<Picture>) -> Result<Picture, String> {
        if monitors.len() == 1 {
            return Ok(monitors.remove(0));
        }
        let end = |start: i32, size: u32| i64::from(start) + i64::from(size);
        let (Some(left), Some(top), Some(right), Some(bottom)) = (
            monitors.iter().map(|m| m.area.left).min(),
            monitors.iter().map(|m| m.area.top).min(),
            monitors.iter().map(|m| end(m.area.left, m.area.width)).max(),
            monitors.iter().map(|m| end(m.area.top, m.area.height)).max(),
        ) else {
            return Err("There is no monitor.".into());
        };
        let (width, height) = ((right - i64::from(left)) as u64, (bottom - i64::from(top)) as u64);
        if width.saturating_mul(height) > MOST_PIXELS {
            return Err(format!("The desktop is too large for a picture: {width}x{height}."));
        }
        let area = Area { left, top, width: width as u32, height: height as u32 };
        let mut pixels = RgbaImage::new(area.width, area.height);
        for m in monitors {
            let (x, y) = (i64::from(m.area.left) - i64::from(left), i64::from(m.area.top) - i64::from(top));
            imageops::replace(&mut pixels, &m.pixels, x, y);
        }
        Ok(Picture { area, pixels })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Ctrl,
    Alt,
    Shift,
    Win,
    Enter,
    Tab,
    Escape,
    Space,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    CapsLock,
    PrintScreen,
    Menu,
    /// 1 to 24.
    F(u8),
    /// A lower-case letter from a to z, a digit, or one of [`SIGNS`].
    Char(char),
}

pub const SIGNS: &str = "+=-,./;'[]\\`";

/// A desktop that can be seen and used. Calls may block, and never come at the same time. Errors are for the model.
pub trait Screen: Send + Sync {
    /// All monitors in one picture.
    fn capture(&self) -> Result<Picture, String>;
    fn cursor(&self) -> Result<(i32, i32), String>;
    /// Must fail when the mouse did not get there, since a click follows.
    fn move_to(&self, x: i32, y: i32) -> Result<(), String>;
    fn button(&self, button: Button, down: bool) -> Result<(), String>;
    /// In steps of the mouse wheel. Negative is left and up.
    fn scroll(&self, right: i32, down: i32) -> Result<(), String>;
    /// Types text without control characters.
    fn text(&self, text: &str) -> Result<(), String>;
    fn key(&self, key: Key, down: bool) -> Result<(), String>;
}

type At = [i64; 2];

fn read(input: &Value) -> Result<Act, String> {
    let shapes = "A place is [x, y] in whole pixels, a region [left, top, right, bottom].";
    args("computer", input).map_err(|e| format!("{e} {shapes}"))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Act {
    // The brackets make unknown arguments an error here too.
    Screenshot {},
    LeftClick { coordinate: At },
    RightClick { coordinate: At },
    MiddleClick { coordinate: At },
    DoubleClick { coordinate: At },
    TripleClick { coordinate: At },
    MouseMove { coordinate: At },
    LeftClickDrag { start_coordinate: At, coordinate: At },
    Scroll { coordinate: At, scroll_direction: Way, scroll_amount: i32 },
    Type { text: String },
    Key { text: String },
    Wait { duration: f64 },
    Zoom { region: [i64; 4] },
    CursorPosition {},
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Way {
    Up,
    Down,
    Left,
    Right,
}

/// Where the last screenshot was taken, and its size for the model.
#[derive(Clone, Copy)]
struct Frame {
    area: Area,
    width: u32,
    height: u32,
}

impl Frame {
    /// The place on the desktop under the middle of a pixel.
    fn real(&self, [x, y]: At) -> Result<(i32, i32), String> {
        let (w, h) = (i64::from(self.width), i64::from(self.height));
        if !(0..w).contains(&x) || !(0..h).contains(&y) {
            return Err(format!(
                "The place {x}, {y} is outside the last screenshot, which is {w}x{h}. x can be 0 to {}, y 0 to {}.",
                w - 1,
                h - 1
            ));
        }
        let one = |start: i32, size: u32, at: i64, of: i64| {
            (i64::from(start) + (2 * at + 1) * i64::from(size) / (2 * of)) as i32
        };
        Ok((one(self.area.left, self.area.width, x, w), one(self.area.top, self.area.height, y, h)))
    }

    /// The pixel that shows this place, if the screenshot has it.
    fn shown(&self, (x, y): (i32, i32)) -> Option<(i64, i64)> {
        let one = |start: i32, size: u32, at: i32, of: u32| {
            let (at, size) = (i64::from(at) - i64::from(start), i64::from(size));
            (0..size).contains(&at).then(|| (2 * at + 1) * i64::from(of) / (2 * size))
        };
        let Area { left, top, width, height } = self.area;
        Some((one(left, width, x, self.width)?, one(top, height, y, self.height)?))
    }
}

/// Buttons and keys that are held down. They come up again whatever happens.
struct Down<'a> {
    screen: &'a dyn Screen,
    held: Vec<Part>,
}

#[derive(Clone, Copy)]
enum Part {
    Key(Key),
    Button(Button),
}

impl Down<'_> {
    fn set(&self, part: Part, down: bool) -> Result<(), String> {
        match part {
            Part::Key(k) => self.screen.key(k, down),
            Part::Button(b) => self.screen.button(b, down),
        }
    }
    fn press(&mut self, part: Part) -> Result<(), String> {
        // Listed first, since a press that reports an error may still have worked.
        self.held.push(part);
        self.set(part, true)
    }
    fn release(mut self) -> Result<(), String> {
        while let Some(part) = self.held.last() {
            self.set(*part, false)?;
            self.held.pop();
        }
        Ok(())
    }
}

impl Drop for Down<'_> {
    fn drop(&mut self) {
        for part in self.held.iter().rev() {
            let _ = self.set(*part, false);
        }
    }
}

/// Tells work on another thread that nobody waits for it any more.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn pause(time: Duration, gone: &AtomicBool) -> Result<(), String> {
    let end = Instant::now() + time;
    loop {
        if gone.load(Ordering::SeqCst) {
            return Err("The call was stopped.".into());
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(20)));
    }
}

/// A short time in which programs notice what happened.
const MOMENT: Duration = Duration::from_millis(10);

#[derive(Clone)]
struct Desk {
    screen: Arc<dyn Screen>,
    last: Arc<Mutex<Option<Frame>>>,
}

impl Desk {
    fn frame(&self) -> Result<Frame, String> {
        let last = *self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.ok_or_else(|| "Take a screenshot first, since coordinates count in the last one.".into())
    }

    /// Checks an action and puts it in words for the user.
    fn describe(&self, act: &Act) -> Result<String, String> {
        let place = |at: At| {
            let (x, y) = self.frame()?.real(at)?;
            Ok::<_, String>(format!("{}, {} in the last screenshot ({x}, {y} on the desktop)", at[0], at[1]))
        };
        let click = |name: &str, at: &At| Ok::<_, String>(format!("{name} at {}, then a screenshot", place(*at)?));
        match act {
            Act::Screenshot {} => Ok("screenshot of the whole desktop".into()),
            Act::LeftClick { coordinate } => click("left_click", coordinate),
            Act::RightClick { coordinate } => click("right_click", coordinate),
            Act::MiddleClick { coordinate } => click("middle_click", coordinate),
            Act::DoubleClick { coordinate } => click("double_click", coordinate),
            Act::TripleClick { coordinate } => click("triple_click", coordinate),
            Act::MouseMove { coordinate } => click("mouse_move", coordinate),
            Act::LeftClickDrag { start_coordinate, coordinate } => {
                click(&format!("left_click_drag from {} to a drop", place(*start_coordinate)?), coordinate)
            }
            Act::Scroll { coordinate, scroll_direction, scroll_amount } => {
                if !(1..=MOST_SCROLL).contains(scroll_amount) {
                    return Err(format!("scroll_amount must be 1 to {MOST_SCROLL}."));
                }
                let way = match scroll_direction {
                    Way::Up => "up",
                    Way::Down => "down",
                    Way::Left => "left",
                    Way::Right => "right",
                };
                click(&format!("scroll {way} {scroll_amount} steps"), coordinate)
            }
            Act::Type { text } => {
                if text.is_empty() {
                    return Err("text is empty, so there is nothing to type.".into());
                }
                if text.len() > MOST_TEXT {
                    return Err(format!("text has {} bytes. Type at most {MOST_TEXT} at a time.", text.len()));
                }
                if text.replace("\r\n", "\n").contains(|c: char| c.is_control() && !matches!(c, '\n' | '\t')) {
                    return Err("text holds a control character. Use the key action for keys such as escape.".into());
                }
                // The text comes last, so that nothing in it can pass for a part of the question.
                Ok(format!("type, then a screenshot. The text: {text}"))
            }
            Act::Key { text } => keys(text).map(|_| format!("key {}, then a screenshot", text.trim())),
            Act::Wait { duration } => {
                if !(0.0..=LONGEST_WAIT).contains(duration) {
                    return Err(format!("duration must be 0 to {LONGEST_WAIT} seconds. To wait longer, call it again."));
                }
                Ok(format!("wait {duration} seconds, then a screenshot"))
            }
            Act::Zoom { region: [a, b, c, d] } => {
                let f = self.frame()?;
                let fits = 0 <= *a && a < c && *c <= f.width.into() && 0 <= *b && b < d && *d <= f.height.into();
                if !fits {
                    let size = format!("{}x{}", f.width, f.height);
                    return Err(format!(
                        "region must be [left, top, right, bottom] inside the last screenshot, which is {size}."
                    ));
                }
                Ok(format!("zoom, a screenshot of the part from {a}, {b} to {c}, {d} in the last screenshot"))
            }
            Act::CursorPosition {} => self.frame().map(|_| "cursor_position, where the mouse is".into()),
        }
    }

    fn act(&self, act: &Act, settle: Duration, gone: &AtomicBool) -> Output {
        let done = match act {
            Act::Screenshot {} => return self.look("Screenshot").unwrap_or_else(Output::error),
            Act::Zoom { region } => return self.zoom(*region).unwrap_or_else(Output::error),
            Act::CursorPosition {} => return self.cursor().into(),
            Act::Wait { duration } => pause(Duration::from_secs_f64(*duration), gone),
            act => self.use_it(act, gone).and_then(|()| pause(settle, gone)),
        };
        if let Err(e) = done {
            return Output::error(format!("{e} A part may be done already. Take a screenshot before you try again."));
        }
        // An error here would look as if nothing had been done.
        self.look("Done. The screen now").unwrap_or_else(|e| {
            Output::ok(format!("The action was done, but there is no picture: {e} Take a screenshot before you go on."))
        })
    }

    fn use_it(&self, act: &Act, gone: &AtomicBool) -> Result<(), String> {
        // The work may have waited for a free thread, and nobody may want it any more.
        pause(Duration::ZERO, gone)?;
        let screen = &*self.screen;
        let go = |at: &At| {
            let (x, y) = self.frame()?.real(*at)?;
            screen.move_to(x, y)
        };
        let down = || Down { screen, held: vec![] };
        let click = |at: &At, button: Button, times: u32| {
            go(at)?;
            for _ in 0..times {
                pause(Duration::ZERO, gone)?;
                let mut hand = down();
                hand.press(Part::Button(button))?;
                hand.release()?;
            }
            Ok(())
        };
        let press = |keys: &[Key]| {
            let mut hand = down();
            keys.iter().try_for_each(|k| hand.press(Part::Key(*k)))?;
            hand.release()
        };
        match act {
            Act::LeftClick { coordinate } => click(coordinate, Button::Left, 1),
            Act::RightClick { coordinate } => click(coordinate, Button::Right, 1),
            Act::MiddleClick { coordinate } => click(coordinate, Button::Middle, 1),
            Act::DoubleClick { coordinate } => click(coordinate, Button::Left, 2),
            Act::TripleClick { coordinate } => click(coordinate, Button::Left, 3),
            Act::MouseMove { coordinate } => go(coordinate),
            Act::LeftClickDrag { start_coordinate: from, coordinate: to } => {
                go(from)?;
                let mut hand = down();
                hand.press(Part::Button(Button::Left))?;
                // Many programs only take it for a drag when they see the mouse move on the way.
                for at in [[(from[0] + to[0]) / 2, (from[1] + to[1]) / 2], *to] {
                    pause(MOMENT, gone)?;
                    go(&at)?;
                }
                pause(MOMENT, gone)?;
                hand.release()
            }
            Act::Scroll { coordinate, scroll_direction, scroll_amount: n } => {
                go(coordinate)?;
                match scroll_direction {
                    Way::Up => screen.scroll(0, -n),
                    Way::Down => screen.scroll(0, *n),
                    Way::Left => screen.scroll(-n, 0),
                    Way::Right => screen.scroll(*n, 0),
                }
            }
            Act::Type { text } => {
                // In small pieces, so that programs keep up and a stop takes effect soon.
                for part in text.replace("\r\n", "\n").split_inclusive(['\n', '\t']) {
                    let letters: Vec<char> = part.trim_end_matches(['\n', '\t']).chars().collect();
                    for piece in letters.chunks(50) {
                        pause(MOMENT, gone)?;
                        screen.text(&piece.iter().collect::<String>())?;
                    }
                    match part.chars().last() {
                        Some('\n') => press(&[Key::Enter])?,
                        Some('\t') => press(&[Key::Tab])?,
                        _ => {}
                    }
                    pause(Duration::ZERO, gone)?;
                }
                Ok(())
            }
            Act::Key { text } => press(&keys(text)?),
            Act::Screenshot {} | Act::Zoom { .. } | Act::CursorPosition {} | Act::Wait { .. } => Ok(()),
        }
    }

    fn capture(&self) -> Result<Picture, String> {
        let shot = self.screen.capture().map_err(|e| format!("The screen can't be seen. {e}"))?;
        let empty = [shot.area.width, shot.area.height, shot.pixels.width(), shot.pixels.height()].contains(&0);
        if empty { Err("The screen can't be seen. It has no size.".into()) } else { Ok(shot) }
    }

    fn look(&self, what: &str) -> Result<Output, String> {
        let seen = self.capture().and_then(|Picture { area, pixels }| {
            let scale = f64::from(LONGEST) / f64::from(pixels.width().max(pixels.height()));
            let picture = resize(pixels, scale.min(1.0));
            let (width, height) = picture.dimensions();
            Ok((Frame { area, width, height }, encode(&picture)?))
        });
        // Without a new picture, the model can't know what the old coordinates mean now.
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = seen.as_ref().ok().map(|(frame, _)| *frame);
        let (Frame { width, height, .. }, image) = seen?;
        Ok(Output { images: vec![image], ..Output::ok(format!("{what}, {width}x{height}.")) })
    }

    fn zoom(&self, [left, top, right, bottom]: [i64; 4]) -> Result<Output, String> {
        let frame = self.frame()?;
        let Picture { area, pixels } = self.capture()?;
        if area != frame.area {
            return Err("The monitors changed since the last screenshot. Take a new one first.".into());
        }
        let first = |at: i64, size: u32, of: u32| (at * i64::from(size) / i64::from(of)) as u32;
        let end = |at: i64, size: u32, of: u32| ((at * i64::from(size) + i64::from(of) - 1) / i64::from(of)) as u32;
        let (x, y) = (first(left, pixels.width(), frame.width), first(top, pixels.height(), frame.height));
        let (w, h) = (end(right, pixels.width(), frame.width) - x, end(bottom, pixels.height(), frame.height) - y);
        let part = imageops::crop_imm(&pixels, x, y, w, h).to_image();
        let picture = resize(part, (f64::from(LONGEST) / f64::from(w.max(h))).min(ENLARGE));
        let text = format!(
            "The part from {left}, {top} to {right}, {bottom}, larger. Coordinates still count in the last full \
             screenshot, {}x{}.",
            frame.width, frame.height
        );
        Ok(Output { images: vec![encode(&picture)?], ..Output::ok(text) })
    }

    fn cursor(&self) -> Result<String, String> {
        let (frame, at) = (self.frame()?, self.screen.cursor()?);
        Ok(match frame.shown(at) {
            Some((x, y)) => format!("The mouse is at {x}, {y}."),
            None => "The mouse is outside the last screenshot. Take a new one.".into(),
        })
    }
}

fn resize(pixels: RgbaImage, scale: f64) -> RgbImage {
    let rgb = DynamicImage::ImageRgba8(pixels).into_rgb8();
    if scale == 1.0 {
        return rgb;
    }
    let one = |n: u32| ((f64::from(n) * scale).round() as u32).max(1);
    imageops::resize(&rgb, one(rgb.width()), one(rgb.height()), FilterType::Triangle)
}

/// As PNG, which keeps text sharp, unless JPEG is less than half as large, as with photos.
fn encode(picture: &RgbImage) -> Result<Image, String> {
    let (mut png, mut jpeg) = (Vec::new(), Vec::new());
    picture
        .write_with_encoder(PngEncoder::new(&mut png))
        .and_then(|()| picture.write_with_encoder(JpegEncoder::new_with_quality(&mut jpeg, 80)))
        .map_err(|e| format!("The picture can't be encoded: {e}."))?;
    let (media, bytes) = if jpeg.len() < png.len() / 2 { ("image/jpeg", jpeg) } else { ("image/png", png) };
    Ok(Image { media: media.into(), data: base64::engine::general_purpose::STANDARD.encode(bytes).into() })
}

/// Reads a key combination such as `ctrl+s`. Modifiers come first, then at most one other key.
pub fn keys(text: &str) -> Result<Vec<Key>, String> {
    let text = text.trim();
    let mut names: Vec<&str> = text.split('+').map(str::trim).collect();
    // A plus at the end is the key itself.
    if text.ends_with("++") || text == "+" {
        names.truncate(names.len() - 2);
        names.push("+");
    }
    let mut all = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let key = key(name).ok_or_else(|| {
            format!(
                "There is no key {name:?}. Send one combination at a time, such as ctrl+s, alt+f4, win+r, enter, \
                 escape, page_down, up or f5. Use the type action for text."
            )
        })?;
        let modifier = matches!(key, Key::Ctrl | Key::Alt | Key::Shift | Key::Win);
        if (i + 1 < names.len() && !modifier) || all.contains(&key) {
            return Err(format!("{text:?} is not one combination. Put ctrl, alt, shift or win first, then one key."));
        }
        all.push(key);
    }
    match all[..] {
        [Key::Char(c)] if SIGNS.contains(c) => return Err(format!("Use the type action for the character {c:?}.")),
        [Key::Char(_)] if names[0].starts_with(|c: char| c.is_ascii_uppercase()) => all.insert(0, Key::Shift),
        _ => {}
    }
    Ok(all)
}

fn key(name: &str) -> Option<Key> {
    let mut letters = name.chars();
    if let (Some(c), None) = (letters.next(), letters.next()) {
        let c = c.to_ascii_lowercase();
        return (c.is_ascii_alphanumeric() || SIGNS.contains(c)).then_some(Key::Char(c));
    }
    let name = name.to_lowercase();
    let name = name.strip_suffix("_l").or(name.strip_suffix("_r")).unwrap_or(&name);
    let name = name.strip_prefix("kp_").unwrap_or(name).replace([' ', '_', '-'], "");
    Some(match name.as_str() {
        "ctrl" | "control" => Key::Ctrl,
        "alt" | "option" => Key::Alt,
        "shift" => Key::Shift,
        "win" | "windows" | "super" | "meta" | "cmd" | "command" => Key::Win,
        "enter" | "return" => Key::Enter,
        "tab" => Key::Tab,
        "esc" | "escape" => Key::Escape,
        "space" | "spacebar" => Key::Space,
        "backspace" => Key::Backspace,
        "del" | "delete" => Key::Delete,
        "ins" | "insert" => Key::Insert,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" | "prior" => Key::PageUp,
        "pagedown" | "pgdn" | "pgdown" | "next" => Key::PageDown,
        "up" | "arrowup" | "uparrow" => Key::Up,
        "down" | "arrowdown" | "downarrow" => Key::Down,
        "left" | "arrowleft" | "leftarrow" => Key::Left,
        "right" | "arrowright" | "rightarrow" => Key::Right,
        "capslock" => Key::CapsLock,
        "printscreen" | "prtsc" | "print" => Key::PrintScreen,
        "menu" | "contextmenu" | "apps" => Key::Menu,
        "plus" => Key::Char('+'),
        "minus" => Key::Char('-'),
        "equal" | "equals" => Key::Char('='),
        "comma" => Key::Char(','),
        "period" | "dot" => Key::Char('.'),
        "slash" => Key::Char('/'),
        "backslash" => Key::Char('\\'),
        "semicolon" => Key::Char(';'),
        _ => {
            let n = name.strip_prefix('f')?.parse().ok()?;
            return (1..=24).contains(&n).then_some(Key::F(n));
        }
    })
}

pub struct Computer {
    spec: Spec,
    desk: Desk,
    user: Arc<OneAtATime>,
    /// How long programs get to react before the screenshot after an action.
    pub settle: Duration,
}

impl Computer {
    /// `user` is the way that the session's questions take.
    pub fn new(screen: Arc<dyn Screen>, user: Arc<OneAtATime>) -> Computer {
        let text = "Sees and uses the user's desktop: screen, mouse and keyboard. Take a screenshot first. Coordinates \
                    are [x, y] in pixels of the last screenshot. The other actions return a new screenshot, so don't \
                    ask for one after them; only zoom, which enlarges small text, and cursor_position do not. \
                    Look at each screenshot to see whether the action worked.";
        let actions = [
            "screenshot", "left_click", "right_click", "middle_click", "double_click", "triple_click", "mouse_move",
            "left_click_drag", "scroll", "type", "key", "wait", "zoom", "cursor_position",
        ];
        let point = |text: &str| {
            json!({"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2, "description": text})
        };
        let schema = json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": actions},
                "coordinate": point("For clicks, mouse_move, scroll, and where a drag ends"),
                "start_coordinate": point("Where left_click_drag starts"),
                "scroll_direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                "scroll_amount": {"type": "integer", "description": "Steps of the mouse wheel, for example 5"},
                "text": {"type": "string", "description": "For type: the text. For key: a combination, such as ctrl+s"},
                "duration": {"type": "number", "description": "For wait: seconds, at most 10"},
                "region": {
                    "type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4,
                    "description": "For zoom: [left, top, right, bottom]"
                }
            },
            "required": ["action"],
            "additionalProperties": false
        });
        let desk = Desk { screen, last: Arc::default() };
        Computer { spec: Spec::new("computer", text, schema), desk, user, settle: Duration::from_millis(500) }
    }
}

impl Tool for Computer {
    fn spec(&self) -> &Spec {
        &self.spec
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let act = read(input)?;
        let says = Some(self.desk.describe(&act)?);
        let shows = !matches!(act, Act::Screenshot {} | Act::CursorPosition {});
        let name = input["action"].as_str().unwrap_or_default().to_string();
        // These press the left button too, so what forbids a left click or asks about it holds for them.
        let clicks = matches!(act, Act::DoubleClick { .. } | Act::TripleClick { .. } | Act::LeftClickDrag { .. });
        let click = clicks.then(|| "left_click".into());
        let names = std::iter::once(name).chain(click).chain(shows.then(|| "screenshot".into())).collect();
        // Nobody knows where typed text ends up, so it counts as leaving this computer.
        let sends = if let Act::Type { text } = act { Some(text) } else { None };
        Ok(Plan { says, in_full: true, sends, names, ..Access::Outside.into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (desk, user, settle) = (self.desk.clone(), self.user.clone(), self.settle);
        Box::pin(async move {
            let act = match read(job.input()) {
                Ok(a) => a,
                Err(e) => return Output::error(e),
            };
            let turn = user.quiet().await;
            let gone = Gone(Arc::default());
            let seen = gone.0.clone();
            blocking(move || {
                // Kept until the last key is up, even if nobody waits for the result any more.
                let _turn = turn;
                desk.act(&act, settle, &seen)
            })
            .await
        })
    }
}
