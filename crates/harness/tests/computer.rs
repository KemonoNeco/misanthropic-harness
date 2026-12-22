//! The computer tool, against a pretend screen. Nothing here looks at or touches the real one.
mod common;
use base64::Engine as _;
use common::*;
use misan_harness::agent::Ended;
use misan_harness::guard::*;
use misan_harness::model::ToolCall;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::tools::computer::*;
use misan_harness::tools::{Image, Output, Tool};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Writes down what it was told to do.
struct Pretend {
    monitors: Mutex<Vec<Picture>>,
    did: Mutex<Vec<String>>,
    at: Mutex<(i32, i32)>,
    /// Deeds that start with this text fail.
    fails: Mutex<Option<&'static str>>,
    captures: AtomicUsize,
    slow: Duration,
}

fn plain(left: i32, top: i32, width: u32, height: u32, color: [u8; 4]) -> Picture {
    let pixels = RgbaImage::from_pixel(width, height, image::Rgba(color));
    Picture { area: Area { left, top, width, height }, pixels }
}

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

impl Pretend {
    fn new(monitors: Vec<Picture>) -> Pretend {
        Pretend {
            monitors: Mutex::new(monitors),
            did: Mutex::default(),
            at: Mutex::default(),
            fails: Mutex::default(),
            captures: AtomicUsize::new(0),
            slow: Duration::ZERO,
        }
    }
    fn note(&self, what: String) -> Result<(), String> {
        std::thread::sleep(self.slow);
        let fails = self.fails.lock().unwrap().is_some_and(|f| what.starts_with(f));
        self.did.lock().unwrap().push(what);
        if fails { Err("It broke.".into()) } else { Ok(()) }
    }
    fn did(&self) -> MutexGuard<'_, Vec<String>> {
        self.did.lock().unwrap()
    }
    fn take(&self) -> String {
        std::mem::take(&mut *self.did()).join("; ")
    }
}

impl Screen for Pretend {
    fn capture(&self) -> Result<Picture, String> {
        self.captures.fetch_add(1, SeqCst);
        if *self.fails.lock().unwrap() == Some("capture") {
            return Err("The screen is locked.".into());
        }
        Picture::join(self.monitors.lock().unwrap().clone())
    }
    fn cursor(&self) -> Result<(i32, i32), String> {
        Ok(*self.at.lock().unwrap())
    }
    fn move_to(&self, x: i32, y: i32) -> Result<(), String> {
        *self.at.lock().unwrap() = (x, y);
        self.note(format!("move {x},{y}"))
    }
    fn button(&self, b: Button, down: bool) -> Result<(), String> {
        self.note(format!("{b:?} {}", if down { "down" } else { "up" }))
    }
    fn scroll(&self, right: i32, down: i32) -> Result<(), String> {
        self.note(format!("scroll {right},{down}"))
    }
    fn text(&self, text: &str) -> Result<(), String> {
        self.note(format!("text {text}"))
    }
    fn key(&self, k: Key, down: bool) -> Result<(), String> {
        self.note(format!("{k:?} {}", if down { "down" } else { "up" }))
    }
}

struct Desk {
    rig: Rig,
    screen: Arc<Pretend>,
    user: Arc<OneAtATime>,
    tool: Arc<dyn Tool>,
    n: u64,
}

impl Desk {
    /// A desk where every action is allowed.
    fn new(screen: Pretend) -> Desk {
        Desk::with(screen, |s| s.allow("computer").unwrap())
    }
    fn with(screen: Pretend, f: impl FnOnce(Settings) -> Settings) -> Desk {
        let (rig, screen) = (Rig::with(f), Arc::new(screen));
        let user = Arc::new(OneAtATime::new(rig.user.clone()));
        let mut tool = Computer::new(screen.clone(), user.clone());
        tool.settle = Duration::ZERO;
        Desk { rig, screen, user, tool: Arc::new(tool), n: 0 }
    }
    async fn clear(&mut self, input: Value) -> Result<Cleared, Refused> {
        self.n += 1;
        let call = ToolCall { id: format!("c{}", self.n), name: "computer".into(), input };
        self.rig.guard.clear(self.tool.clone(), &call, self.n).await
    }
    async fn call(&mut self, input: Value) -> Result<Output, Refused> {
        let done = self.clear(input).await?.run().await;
        Ok(self.rig.guard.finished(done))
    }
    /// For calls that have to work.
    async fn ok(&mut self, input: Value) -> Output {
        let out = self.call(input.clone()).await.unwrap_or_else(|e| panic!("{input}: {}", e.message));
        assert!(!out.error, "{input}: {}", out.text);
        out
    }
    /// The message for a call that is refused before the user is asked.
    async fn bad(&mut self, input: Value) -> String {
        let e = self.call(input.clone()).await.err().unwrap_or_else(|| panic!("{input} was accepted"));
        assert_eq!(e.kind, "arguments", "{input}: {}", e.message);
        e.message
    }
    async fn look(&mut self) -> Output {
        self.ok(json!({"action": "screenshot"})).await
    }
}

fn decode(i: &Image) -> image::RgbImage {
    let bytes = base64::engine::general_purpose::STANDARD.decode(i.data.as_bytes()).unwrap();
    let format = image::ImageFormat::from_mime_type(&i.media).unwrap();
    image::load_from_memory_with_format(&bytes, format).unwrap().to_rgb8()
}

fn small() -> Pretend {
    Pretend::new(vec![plain(0, 0, 200, 100, RED)])
}

#[tokio::test]
async fn a_screenshot_is_scaled_down_and_says_its_size() {
    let mut d = Desk::new(Pretend::new(vec![plain(0, 0, 2560, 1440, RED)]));
    let out = d.look().await;
    assert!(out.text.contains("1280x720"), "{}", out.text);
    let i = decode(&out.images[0]);
    assert_eq!((out.images.len(), i.dimensions(), i.get_pixel(5, 5).0), (1, (1280, 720), [255, 0, 0]));
    assert_eq!(out.images[0].media, "image/png");
    // A tall screen is limited too, and a small one is left as it is.
    let mut d = Desk::new(Pretend::new(vec![plain(0, 0, 1000, 2000, RED)]));
    assert_eq!(decode(&d.look().await.images[0]).dimensions(), (640, 1280));
    let mut d = Desk::new(small());
    assert_eq!(decode(&d.look().await.images[0]).dimensions(), (200, 100));
}

#[tokio::test]
async fn a_picture_that_png_makes_large_is_sent_as_jpeg() {
    let mut p = plain(0, 0, 300, 200, RED);
    let mut n = 1u32;
    for px in p.pixels.pixels_mut() {
        n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        px.0 = [(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8, 255];
    }
    let mut d = Desk::new(Pretend::new(vec![p]));
    let out = d.look().await;
    assert_eq!(out.images[0].media, "image/jpeg");
    assert_eq!(decode(&out.images[0]).dimensions(), (300, 200));
}

#[tokio::test]
async fn several_monitors_make_one_picture() {
    // The second monitor is left of the main one and starts higher up.
    let mut d = Desk::new(Pretend::new(vec![plain(0, 0, 100, 100, RED), plain(-50, -20, 50, 40, BLUE)]));
    let i = decode(&d.look().await.images[0]);
    assert_eq!(i.dimensions(), (150, 120));
    assert_eq!([i[(0, 0)].0, i[(50, 20)].0, i[(149, 119)].0, i[(60, 5)].0], [[0, 0, 255], [255, 0, 0], [255, 0, 0], [0; 3]]);
    d.ok(json!({"action": "mouse_move", "coordinate": [0, 0]})).await;
    d.ok(json!({"action": "mouse_move", "coordinate": [50, 20]})).await;
    assert_eq!(d.screen.take(), "move -50,-20; move 0,0");
}

#[tokio::test]
async fn coordinates_go_to_the_right_place_and_back() {
    // Two monitors with a negative origin, scaled to a third; then a screen whose mouse counts in other units.
    let two = vec![plain(-1920, -30, 1920, 108, RED), plain(0, 0, 1920, 108, BLUE)];
    let scaled = Picture { area: Area { left: -10, top: 0, width: 200, height: 100 }, ..plain(0, 0, 400, 200, RED) };
    for (monitors, size, points) in [
        (two, (1280, 46), [([0, 0], (-1919, -29)), ([640, 10], (1, 1)), ([1279, 45], (1918, 106))]),
        (vec![scaled], (400, 200), [([0, 0], (-10, 0)), ([201, 3], (90, 1)), ([399, 199], (189, 99))]),
        (vec![plain(7, -9, 200, 100, RED)], (200, 100), [([0, 0], (7, -9)), ([100, 50], (107, 41)), ([199, 99], (206, 90))]),
    ] {
        let mut d = Desk::new(Pretend::new(monitors));
        assert_eq!(decode(&d.look().await.images[0]).dimensions(), size);
        for (shown, real) in points {
            d.ok(json!({"action": "mouse_move", "coordinate": shown})).await;
            assert_eq!(*d.screen.at.lock().unwrap(), real, "{shown:?}");
        }
    }
}

#[tokio::test]
async fn the_cursor_position_counts_in_the_same_picture() {
    let mut d = Desk::new(Pretend::new(vec![plain(-1920, 0, 1920, 180, RED), plain(0, 0, 2560, 240, RED)]));
    assert!(d.bad(json!({"action": "cursor_position"})).await.contains("screenshot"));
    d.look().await;
    for at in [[0, 0], [1, 1], [17, 33], [640, 20], [1279, 67]] {
        d.ok(json!({"action": "mouse_move", "coordinate": at})).await;
        let out = d.ok(json!({"action": "cursor_position"})).await;
        assert!(out.text.contains(&format!("{}, {}", at[0], at[1])) && out.images.is_empty(), "{at:?}: {}", out.text);
    }
    *d.screen.at.lock().unwrap() = (9000, 0);
    assert!(d.call(json!({"action": "cursor_position"})).await.unwrap().text.contains("outside"));
}

#[tokio::test]
async fn a_click_needs_a_screenshot_and_a_place_inside_it() {
    let mut d = Desk::with(Pretend::new(vec![plain(0, 0, 2560, 160, RED)]), |s| s.allow("computer(screenshot)").unwrap());
    let click = |x: i64, y: i64| json!({"action": "left_click", "coordinate": [x, y]});
    assert!(d.bad(click(1, 1)).await.contains("screenshot"));
    d.look().await;
    for (x, y) in [(1280, 0), (0, 80), (-1, 5), (2000, 2000)] {
        let e = d.bad(click(x, y)).await;
        assert!(e.contains("1280x80"), "{e}");
    }
    let drag = json!({"action": "left_click_drag", "start_coordinate": [1, 1], "coordinate": [1, 80]});
    assert!(d.bad(drag).await.contains("1280x80"));
    assert_eq!((d.rig.user.count(), d.screen.take()), (0, String::new()), "neither asked nor done");
}

#[tokio::test]
async fn each_mouse_action_does_what_it_says_and_shows_the_screen_after() {
    let mut d = Desk::new(small());
    d.look().await;
    let twice = "move 5,6; Left down; Left up; Left down; Left up";
    for (name, did) in [
        ("left_click", "move 5,6; Left down; Left up"),
        ("right_click", "move 5,6; Right down; Right up"),
        ("middle_click", "move 5,6; Middle down; Middle up"),
        ("double_click", twice),
        ("triple_click", &format!("{twice}; Left down; Left up")),
        ("mouse_move", "move 5,6"),
    ] {
        let before = d.screen.captures.load(SeqCst);
        let out = d.ok(json!({"action": name, "coordinate": [5, 6]})).await;
        assert_eq!(d.screen.take(), did);
        assert_eq!((out.images.len(), d.screen.captures.load(SeqCst) - before), (1, 1));
    }
    for (way, did) in [("up", "0,-4"), ("down", "0,4"), ("left", "-4,0"), ("right", "4,0")] {
        d.ok(json!({"action": "scroll", "coordinate": [1, 2], "scroll_direction": way, "scroll_amount": 4})).await;
        assert_eq!(d.screen.take(), format!("move 1,2; scroll {did}"));
    }
    for n in [0, 1000] {
        let far = json!({"action": "scroll", "coordinate": [1, 2], "scroll_direction": "up", "scroll_amount": n});
        assert!(d.bad(far).await.contains("scroll_amount"));
    }
    d.ok(json!({"action": "left_click_drag", "start_coordinate": [10, 10], "coordinate": [20, 40]})).await;
    assert_eq!(d.screen.take(), "move 10,10; Left down; move 15,25; move 20,40; Left up");
}

#[tokio::test]
async fn text_is_typed_with_real_keys_for_new_lines_and_tabs() {
    let mut d = Desk::new(small());
    let out = d.ok(json!({"action": "type", "text": "Größe 🙂\r\n\tend"})).await;
    let enter = "Enter down; Enter up; Tab down; Tab up";
    assert_eq!(d.screen.take(), format!("text Größe 🙂; {enter}; text end"));
    assert_eq!(out.images.len(), 1, "works without a screenshot before it, and returns one");
    let long = "é".repeat(1000);
    d.ok(json!({"action": "type", "text": long})).await;
    let typed: String = d.screen.did().iter().map(|t| t.strip_prefix("text ").unwrap()).collect();
    assert_eq!(typed, long);
    d.screen.take();
    for text in ["", "a\u{8}", "\u{1b}[0m", "a\0b", &"x".repeat(20_000)] {
        d.bad(json!({"action": "type", "text": text})).await;
    }
    assert_eq!(d.screen.take(), "");
}

#[tokio::test]
async fn keys_are_pressed_together_and_let_go_in_reverse() {
    let mut d = Desk::new(small());
    d.ok(json!({"action": "key", "text": "ctrl+Shift+s"})).await;
    let down = "Ctrl down; Shift down; Char('s') down";
    assert_eq!(d.screen.take(), format!("{down}; Char('s') up; Shift up; Ctrl up"));
    for text in ["ctrl+hyper", "foo", "", "+ctrl+", "a+b", "s+ctrl", "ctrl+ctrl+s", "ctrl+s ctrl+v", "f25", "f0", "?", "é"] {
        let e = d.bad(json!({"action": "key", "text": text})).await;
        assert!(e.len() > 20, "{text}: {e}");
    }
    assert_eq!(d.screen.take(), "", "nothing was pressed");
}

#[test]
fn common_spellings_of_keys_are_known() {
    use Key::*;
    for (text, want) in [
        ("Return", vec![Enter]),
        ("KP_Enter", vec![Enter]),
        ("ESC", vec![Escape]),
        ("Page_Down", vec![PageDown]),
        ("page up", vec![PageUp]),
        ("ArrowLeft", vec![Left]),
        ("Control_L+a", vec![Ctrl, Char('a')]),
        ("control + C", vec![Ctrl, Char('c')]),
        ("super", vec![Win]),
        ("win+e", vec![Win, Char('e')]),
        ("alt+F4", vec![Alt, F(4)]),
        ("ctrl++", vec![Ctrl, Char('+')]),
        ("ctrl+plus", vec![Ctrl, Char('+')]),
        ("ctrl+-", vec![Ctrl, Char('-')]),
        ("ctrl+shift", vec![Ctrl, Shift]),
        ("S", vec![Shift, Char('s')]),
        ("s", vec![Char('s')]),
        ("ctrl+0", vec![Ctrl, Char('0')]),
        ("BackSpace", vec![Backspace]),
        ("spacebar", vec![Space]),
    ] {
        assert_eq!(keys(text), Ok(want), "{text}");
    }
}

#[tokio::test]
async fn keys_and_buttons_are_let_go_after_an_error() {
    let mut d = Desk::new(small());
    d.look().await;
    let combo = json!({"action": "key", "text": "ctrl+alt+x"});
    for (fails, input, ups) in [
        ("Char('x') down", combo.clone(), vec!["Char('x') up", "Alt up", "Ctrl up"]),
        ("Char('x') up", combo, vec!["Char('x') up", "Alt up", "Ctrl up"]),
        ("Left down", json!({"action": "double_click", "coordinate": [1, 1]}), vec!["Left up"]),
        ("move 9,9", json!({"action": "left_click_drag", "start_coordinate": [1, 1], "coordinate": [9, 9]}), vec!["Left up"]),
    ] {
        *d.screen.fails.lock().unwrap() = Some(fails);
        let out = d.call(input).await.unwrap();
        assert!(out.error && out.text.contains("It broke."), "{}", out.text);
        let did = d.screen.take();
        let after: Vec<_> = did.split("; ").skip_while(|e| *e != fails).filter(|e| e.ends_with("up")).collect();
        assert_eq!(after[after.len() - ups.len()..], ups, "{did}");
    }
}

#[tokio::test]
async fn waiting_has_a_limit_and_shows_the_screen_after() {
    let mut d = Desk::new(small());
    for n in [json!(11), json!(-1), json!(1e300)] {
        assert!(d.bad(json!({"action": "wait", "duration": n})).await.contains("10"));
    }
    let start = std::time::Instant::now();
    let out = d.ok(json!({"action": "wait", "duration": 0.2})).await;
    assert!(start.elapsed() >= Duration::from_millis(200));
    assert_eq!(out.images.len(), 1);
}

#[tokio::test]
async fn zoom_shows_a_part_in_full_detail_and_leaves_the_coordinates_alone() {
    let mut p = plain(-2560, 0, 2560, 240, RED);
    for (x, y) in (200..220).flat_map(|x| (100..110).map(move |y| (x, y))) {
        p.pixels.put_pixel(x, y, image::Rgba(BLUE));
    }
    let mut d = Desk::new(Pretend::new(vec![p]));
    assert!(d.bad(json!({"action": "zoom", "region": [0, 0, 5, 5]})).await.contains("screenshot"));
    d.look().await;
    let out = d.ok(json!({"action": "zoom", "region": [100, 50, 110, 55]})).await;
    let i = decode(&out.images[0]);
    assert_eq!(i.dimensions(), (80, 40), "20x10 real pixels, enlarged 4 times");
    assert!(i.pixels().all(|p| p.0 == [0, 0, 255]), "exactly the part asked for");
    let out = d.ok(json!({"action": "zoom", "region": [0, 0, 1280, 120]})).await;
    assert_eq!(decode(&out.images[0]).dimensions(), (1280, 120));
    d.ok(json!({"action": "mouse_move", "coordinate": [1279, 0]})).await;
    assert_eq!(d.screen.take(), "move -1,1");
    for r in [[5, 5, 5, 9], [9, 9, 5, 5], [0, 0, 1281, 5], [-1, 0, 5, 5]] {
        assert!(d.bad(json!({"action": "zoom", "region": r})).await.contains("region"));
    }
    // The old coordinates mean nothing once the monitors changed.
    *d.screen.monitors.lock().unwrap() = vec![plain(0, 0, 1920, 108, RED)];
    let out = d.call(json!({"action": "zoom", "region": [0, 0, 9, 9]})).await.unwrap();
    assert!(out.error && out.text.contains("screenshot"));
}

#[tokio::test]
async fn a_failed_screenshot_after_an_action_does_not_hide_that_it_was_done() {
    let mut d = Desk::new(small());
    d.look().await;
    *d.screen.fails.lock().unwrap() = Some("capture");
    let out = d.ok(json!({"action": "left_click", "coordinate": [1, 1]})).await;
    assert!(out.text.contains("done") && out.text.contains("locked") && out.images.is_empty(), "{}", out.text);
    assert!(d.bad(json!({"action": "left_click", "coordinate": [1, 1]})).await.contains("screenshot"));
    assert!(d.call(json!({"action": "screenshot"})).await.unwrap().error);
}

#[tokio::test]
async fn every_action_asks_in_plain_words() {
    let mut d = Desk::with(Pretend::new(vec![plain(-2560, 0, 2560, 160, RED)]), |s| s);
    for (input, words) in [
        (json!({"action": "screenshot"}), vec!["screenshot"]),
        (json!({"action": "left_click", "coordinate": [640, 9]}), vec!["left_click", "640, 9", "-1279, 19", "screenshot"]),
        (
            json!({"action": "left_click_drag", "start_coordinate": [1, 2], "coordinate": [3, 4]}),
            vec!["left_click_drag", "1, 2", "3, 4"],
        ),
        (
            json!({"action": "scroll", "coordinate": [1, 2], "scroll_direction": "down", "scroll_amount": 7}),
            vec!["scroll", "down", "7", "1, 2"],
        ),
        (json!({"action": "type", "text": "hello\nyou\u{202e}"}), vec!["type", "hello\nyou\\u{202e}", "screenshot"]),
        (json!({"action": "key", "text": "ctrl+s"}), vec!["key", "ctrl+s"]),
        (json!({"action": "wait", "duration": 0.5}), vec!["wait", "0.5"]),
        (json!({"action": "zoom", "region": [1, 2, 30, 40]}), vec!["zoom", "1, 2", "30, 40"]),
        (json!({"action": "cursor_position"}), vec!["cursor_position"]),
    ] {
        d.rig.user.will(Answer::Yes);
        d.ok(input.clone()).await;
        let q = d.rig.user.asked.lock().unwrap().pop().unwrap();
        let text = q.to_string();
        assert!(words.iter().all(|w| text.contains(w)) && !text.contains("\"action\""), "{text}");
        assert_eq!((q.why, q.input), (Why::NoReviewer, input));
    }
}

#[tokio::test]
async fn rules_can_name_an_action() {
    let click = || json!({"action": "left_click", "coordinate": [1, 1]});
    let typing = || json!({"action": "type", "text": "x"});
    let rules = |s: Settings| {
        let s = s.allow("computer(screenshot)").unwrap().allow("computer(left_click)").unwrap();
        s.allow("computer(mouse_*)").unwrap().deny("computer(type)").unwrap()
    };
    let mut d = Desk::with(small(), rules);
    d.look().await;
    d.ok(click()).await;
    d.ok(json!({"action": "mouse_move", "coordinate": [1, 1]})).await;
    assert_eq!(d.rig.user.count(), 0);
    assert_eq!(d.call(typing()).await.unwrap_err().kind, "deny rule");
    assert_eq!(d.rig.user.count(), 0);
    assert_eq!(d.call(json!({"action": "double_click", "coordinate": [1, 1]})).await.unwrap_err().kind, "declined");
    assert_eq!(d.rig.user.count(), 1, "what no rule allows is asked");
    let mut d = Desk::with(small(), |s| s.allow("computer").unwrap().ask("computer(left_click)").unwrap());
    d.look().await;
    d.ok(typing()).await;
    d.rig.user.will(Answer::Yes);
    d.ok(click()).await;
    assert_eq!(d.rig.user.asked.lock().unwrap()[0].why, Why::AskRule);
}

#[tokio::test]
async fn a_rule_against_screenshots_covers_every_action_that_returns_one() {
    let mut d = Desk::with(small(), |s| s.allow("computer").unwrap().deny("computer(screenshot)").unwrap());
    for input in [
        json!({"action": "screenshot"}),
        json!({"action": "type", "text": "x"}),
        json!({"action": "key", "text": "enter"}),
        json!({"action": "wait", "duration": 0}),
    ] {
        assert_eq!(d.call(input).await.unwrap_err().kind, "deny rule");
    }
    assert_eq!((d.screen.captures.load(SeqCst), d.screen.take()), (0, String::new()));
}

#[tokio::test]
async fn typing_a_key_asks_even_when_typing_is_allowed() {
    let mut d = Desk::new(small());
    let secret = format!("sk-{}", "a1b2".repeat(8));
    let e = d.call(json!({"action": "type", "text": format!("my key is {secret}")})).await.unwrap_err();
    assert_eq!((e.kind, d.screen.take()), ("declined", String::new()));
    let q = d.rig.user.asked.lock().unwrap().pop().unwrap();
    assert!(format!("{:?}", q.effects).contains("SharePrivateData") && q.to_string().contains(&secret));
    d.rig.user.will(Answer::Yes);
    d.ok(json!({"action": "type", "text": secret})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn actions_wait_for_each_other_and_for_open_questions() {
    let mut d = Desk::new(Pretend { slow: Duration::from_millis(5), ..small() });
    d.look().await;
    let click = |x: i32| json!({"action": "double_click", "coordinate": [x, x]});
    let (a, b) = (d.clear(click(1)).await.unwrap(), d.clear(click(2)).await.unwrap());
    tokio::join!(a.run(), b.run());
    let of = |x: i32| format!("move {x},{x}; Left down; Left up; Left down; Left up");
    let did = d.screen.take();
    assert!(did == format!("{}; {}", of(1), of(2)) || did == format!("{}; {}", of(2), of(1)), "{did}");
    // An open question could be on the screen, and a click must not be able to answer it.
    let open = d.user.quiet().await;
    let mut run = Box::pin(d.clear(click(3)).await.unwrap().run());
    assert!(tokio::time::timeout(Duration::from_millis(60), &mut run).await.is_err());
    assert_eq!(d.screen.take(), "");
    drop(open);
    run.await;
    assert_eq!(d.screen.take(), of(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_action_stops_when_nobody_waits_for_it_any_more() {
    let mut d = Desk::new(Pretend { slow: Duration::from_millis(20), ..small() });
    let mut run = Box::pin(d.clear(json!({"action": "type", "text": "x".repeat(9000)})).await.unwrap().run());
    while d.screen.did().is_empty() {
        assert!(tokio::time::timeout(Duration::from_millis(5), &mut run).await.is_err());
    }
    drop(run);
    // Free again as soon as the last step is over. All of it would be 180 steps.
    tokio::time::timeout(Duration::from_secs(10), d.user.quiet()).await.expect("still typing");
    let n = d.screen.did().len();
    assert!(n < 100, "{n}");
    let run = d.clear(json!({"action": "wait", "duration": 10})).await.unwrap().run();
    assert!(tokio::time::timeout(Duration::from_millis(50), run).await.is_err());
    tokio::time::timeout(Duration::from_secs(5), d.user.quiet()).await.expect("still waiting");
}

#[tokio::test]
async fn no_further_click_once_nobody_waits() {
    let mut d = Desk::new(Pretend { slow: Duration::from_millis(200), ..small() });
    d.look().await;
    let mut run = Box::pin(d.clear(json!({"action": "triple_click", "coordinate": [5, 6]})).await.unwrap().run());
    while !d.screen.did().iter().any(|t| t == "Left down") {
        assert!(tokio::time::timeout(Duration::from_millis(5), &mut run).await.is_err());
    }
    drop(run);
    tokio::time::timeout(Duration::from_secs(10), d.user.quiet()).await.expect("still clicking");
    assert_eq!(d.screen.take(), "move 5,6; Left down; Left up");
}

/// The work of an action can wait for a free thread, and be stopped before it begins.
#[test]
fn an_action_that_was_stopped_before_it_began_does_nothing() {
    let runtime = tokio::runtime::Builder::new_current_thread().max_blocking_threads(1).enable_all().build().unwrap();
    runtime.block_on(async {
        let mut d = Desk::new(small());
        d.look().await;
        for input in [
            json!({"action": "left_click", "coordinate": [1, 1]}),
            json!({"action": "mouse_move", "coordinate": [1, 1]}),
            json!({"action": "scroll", "coordinate": [1, 1], "scroll_direction": "up", "scroll_amount": 1}),
            json!({"action": "key", "text": "enter"}),
        ] {
            // The only thread for blocking work is taken.
            let (free, taken) = std::sync::mpsc::channel::<()>();
            let busy = tokio::task::spawn_blocking(move || taken.recv());
            let mut run = Box::pin(d.clear(input.clone()).await.unwrap().run());
            assert!(tokio::time::timeout(Duration::from_millis(20), &mut run).await.is_err());
            drop(run);
            drop(free);
            let _ = busy.await.unwrap();
            // Comes after the stopped work, since there is one thread.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert_eq!(d.screen.take(), "", "{input}");
        }
    });
}

#[tokio::test]
async fn a_rule_about_a_left_click_covers_every_action_that_presses_that_button() {
    let presses = [
        json!({"action": "double_click", "coordinate": [1, 1]}),
        json!({"action": "triple_click", "coordinate": [1, 1]}),
        json!({"action": "left_click_drag", "start_coordinate": [1, 1], "coordinate": [2, 2]}),
    ];
    let mut d = Desk::with(small(), |s| s.allow("computer").unwrap().deny("computer(left_click)").unwrap());
    d.look().await;
    for input in presses.clone() {
        assert_eq!(d.call(input).await.unwrap_err().kind, "deny rule");
    }
    d.ok(json!({"action": "right_click", "coordinate": [1, 1]})).await;
    let mut d = Desk::with(small(), |s| s.allow("computer").unwrap().ask("computer(left_click)").unwrap());
    d.look().await;
    for input in presses {
        d.rig.user.will(Answer::Yes);
        d.ok(input).await;
        assert_eq!(d.rig.user.asked.lock().unwrap().pop().unwrap().why, Why::AskRule);
    }
}

#[tokio::test]
async fn arguments_that_do_not_belong_to_the_action_are_refused() {
    let mut d = Desk::new(small());
    d.look().await;
    for (input, says) in [
        (json!({"action": "click", "coordinate": [1, 1]}), "left_click"),
        (json!({"action": "left_click"}), "coordinate"),
        (json!({"action": "left_click", "coordinate": [1]}), "[x, y]"),
        (json!({"action": "left_click", "coordinate": [1, 1], "text": "ctrl"}), "text"),
        (json!({"action": "screenshot", "region": [1, 1, 2, 2]}), "region"),
        (json!({}), "action"),
    ] {
        let e = d.bad(input).await;
        assert!(e.contains(says), "{e}");
    }
    let s = d.tool.spec();
    assert_eq!(s.schema["additionalProperties"], json!(false));
    let size = s.description.len() + s.schema.to_string().len();
    assert!(size < 2000, "{size} bytes go along with every request");
}

#[tokio::test]
async fn a_session_offers_the_tool_only_with_a_screen_and_only_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let load = json!({"query": "select:computer"});
    let shot = || ("computer", json!({"action": "screenshot"}));
    for with in [false, true] {
        let user = Arc::new(Script::default());
        user.will(Answer::Yes);
        let replies = vec![calls(&[("ToolSearch", load.clone())]), calls(&[shot()]), says("done")];
        let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
        let mut c = Config::new(model.clone(), Settings::new(dir.path()).unwrap(), user.clone());
        assert!(c.screen.is_none());
        if with {
            c.screen = Some(Arc::new(small()));
        }
        let mut agent = session::start(c).await.unwrap();
        assert_eq!(agent.say("go", &mut |_| {}).await.unwrap(), Ended::Answer("done".into()));
        let offered: Vec<_> = model.offered.lock().unwrap().iter().map(|o| o.contains(&"computer".to_string())).collect();
        assert_eq!(offered, [false, with, with]);
        let sent = model.sent.lock().unwrap();
        let misan_harness::model::Message::Results(r) = sent[2].last().unwrap() else { panic!() };
        assert_eq!((r[0].error, r[0].images.len(), user.count()), (!with, with as usize, with as usize));
    }
}
