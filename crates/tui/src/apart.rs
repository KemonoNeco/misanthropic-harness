//! The way to the user for work beside the session in the window, and for a program that has no window.

use crate::text::clean;
use crate::Beside;
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Choice, Question, Secret, SecretAsk};
use std::io::{IsTerminal, Read, Write};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

type Way = Option<Arc<dyn Approver>>;

/// For work that goes on whatever session the window shows. Its questions go to the one that is open, and what it says is a line in there. Put
/// [`Apart::beside`] beside each session ([`Program::beside`](crate::Program::beside)), and give what [`Apart::next`] gives to
/// [`Program::news`](crate::Program::news).
pub struct Apart {
    user: Mutex<Way>,
    to: UnboundedSender<String>,
    said: tokio::sync::Mutex<UnboundedReceiver<String>>,
}

impl Default for Apart {
    fn default() -> Apart {
        let (to, said) = unbounded_channel();
        Apart { user: Mutex::default(), to, said: said.into() }
    }
}

impl Apart {
    /// Questions go to this user from here on.
    pub fn shows(&self, user: Arc<dyn Approver>) {
        *self.user.lock().unwrap_or_else(PoisonError::into_inner) = Some(user);
    }

    /// For one session: once the window shows it, questions go there.
    pub fn beside(self: &Arc<Self>) -> Arc<dyn Beside> {
        Arc::new(Of(self.clone(), Mutex::default()))
    }

    pub fn say(&self, text: &str) {
        let _ = self.to.send(text.into());
    }

    /// The next thing that was said, once there is one.
    pub async fn next(&self) -> String {
        match self.said.lock().await.recv().await {
            Some(text) => text,
            // Never, since this has a sender itself.
            None => std::future::pending().await,
        }
    }

    fn now(&self) -> Way {
        self.user.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Whether another session took the place of the one that was asked, so that the question went with that.
    fn has_changed(&self, from: &Arc<dyn Approver>) -> bool {
        self.now().is_some_and(|now| !Arc::ptr_eq(&now, from))
    }
}

/// The user of a session waits here until the window shows that.
struct Of(Arc<Apart>, Mutex<Way>);

impl Beside for Of {
    fn user(&self, user: Arc<dyn Approver>) -> Arc<dyn Approver> {
        *self.1.lock().unwrap_or_else(PoisonError::into_inner) = Some(user.clone());
        user
    }
    fn shown(&self) {
        if let Some(user) = self.1.lock().unwrap_or_else(PoisonError::into_inner).take() {
            self.0.shows(user);
        }
    }
}

impl Approver for Apart {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            while let Some(user) = self.now() {
                let answer = user.ask(q).await;
                if answer != Answer::Nobody || !self.has_changed(&user) {
                    return answer;
                }
            }
            Answer::Nobody
        })
    }

    fn choose<'a>(&'a self, all: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async move {
            while let Some(user) = self.now() {
                let answer = user.choose(all).await;
                if answer.is_some() || !self.has_changed(&user) {
                    return answer;
                }
            }
            None
        })
    }

    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async move {
            while let Some(user) = self.now() {
                let typed = user.secret(ask).await;
                if typed.is_some() || !self.has_changed(&user) {
                    return typed;
                }
            }
            None
        })
    }
}

/// Asks in the terminal, line by line, for a program without a window. While the user types a password, the terminal shows nothing.
/// A text and how it is said.
type Later = (String, fn(&str));

/// Asks in the terminal, line by line, for a program without a window. While the user types a password, the terminal shows nothing.
pub struct AtTerminal {
    /// Nothing for a password that the user doesn't want to type.
    lines: tokio::sync::Mutex<UnboundedReceiver<Option<String>>>,
    /// What the keys are for now.
    now: Arc<AtomicU8>,
    /// While a question waits: what else there is to say, with how.
    held: Mutex<Option<Vec<Later>>>,
}

/// The keys make lines, which the terminal shows.
const SHOWN: u8 = 0;
/// The terminal shows nothing any more, and what it still held goes nowhere: it was typed before the user could know of the password.
const DROPPED: u8 = 1;
/// The terminal shows nothing, and gives each key at once and as it is.
const HIDDEN: u8 = 2;
/// How long the terminal takes at most to give what it still held.
const HELD: Duration = Duration::from_millis(200);

/// The terminal shows what is typed again, however the question ended.
struct Hidden<'a>(&'a AtomicU8);

impl Hidden<'_> {
    async fn new(now: &AtomicU8) -> std::io::Result<Hidden<'_>> {
        now.store(DROPPED, Ordering::SeqCst);
        let hidden = Hidden(now);
        crossterm::terminal::enable_raw_mode()?;
        tokio::time::sleep(HELD).await;
        now.store(HIDDEN, Ordering::SeqCst);
        Ok(hidden)
    }
}

impl Drop for Hidden<'_> {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        self.0.store(SHOWN, Ordering::SeqCst);
        eprintln!();
    }
}

/// Puts the keys together to lines.
#[derive(Default)]
struct Keys {
    typed: Vec<u8>,
    was: u8,
}

impl Keys {
    /// A line, once it is whole, or nothing as the line if the user breaks off a password.
    fn key(&mut self, key: u8, now: u8) -> Option<Option<String>> {
        // What was typed before the terminal hid it was about something else, and the other way round it is a part of a password.
        if std::mem::replace(&mut self.was, now) != now {
            self.typed.clear();
        }
        let is_hidden = now == HIDDEN;
        if now == DROPPED {
            return None;
        }
        match key {
            b'\n' => {}
            b'\r' if is_hidden => {}
            // Ctrl+C, Ctrl+D and Esc.
            3 | 4 | 27 if is_hidden => {
                self.typed.clear();
                return Some(None);
            }
            8 | 127 if is_hidden => {
                while self.typed.pop().is_some_and(|b| b & 0xc0 == 0x80) {}
                return None;
            }
            // Ctrl+U.
            21 if is_hidden => {
                self.typed.clear();
                return None;
            }
            _ => {
                self.typed.push(key);
                return None;
            }
        }
        Some(Some(String::from_utf8_lossy(&std::mem::take(&mut self.typed)).into_owned()))
    }
}

/// The question is over, so what waited for that is said.
struct Free<'a>(&'a AtTerminal);

impl Drop for Free<'_> {
    fn drop(&mut self) {
        let held = self.0.held.lock().unwrap_or_else(PoisonError::into_inner).take();
        held.into_iter().flatten().for_each(|(text, say)| say(&text));
    }
}

impl AtTerminal {
    /// Nothing if nobody sits there, such as in a script. It reads all that is typed from here on.
    pub fn new() -> Option<AtTerminal> {
        if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
            return None;
        }
        let (to, lines) = unbounded_channel();
        let terminal = AtTerminal::of(lines);
        let now = terminal.now.clone();
        std::thread::spawn(move || {
            let mut keys = Keys::default();
            for key in std::io::stdin().lock().bytes() {
                let Ok(key) = key else { return };
                if keys.key(key, now.load(Ordering::SeqCst)).is_some_and(|line| to.send(line).is_err()) {
                    return;
                }
            }
        });
        Some(terminal)
    }

    fn of(lines: UnboundedReceiver<Option<String>>) -> AtTerminal {
        AtTerminal { lines: lines.into(), now: Arc::default(), held: Mutex::default() }
    }

    /// Says this now, or once no question waits for its answer.
    pub fn when_free(&self, text: &str, say: fn(&str)) {
        match &mut *self.held.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(held) => held.push((text.into(), say)),
            None => say(text),
        }
    }

    /// Shows this, and gives the line that the user types after it. Nothing once nobody is there any more. What they typed before was about something else, and must not answer it.
    pub async fn line(&self, text: &str) -> Option<String> {
        let mut lines = self.lines.lock().await;
        *self.held.lock().unwrap_or_else(PoisonError::into_inner) = Some(vec![]);
        let _free = Free(self);
        while lines.try_recv().is_ok() {}
        eprint!("\n{} ", clean(text));
        let _ = std::io::stderr().flush();
        lines.recv().await.flatten().map(|l| l.trim().to_string())
    }
}

/// What a line says to a question for a yes. Only a clear yes is one.
fn read(line: Option<String>) -> Answer {
    match line {
        None => Answer::Nobody,
        Some(l) if ["y", "yes"].contains(&l.to_lowercase().as_str()) => Answer::Yes,
        Some(l) if ["", "n", "no"].contains(&l.to_lowercase().as_str()) => Answer::No,
        Some(l) => Answer::NoBecause(l),
    }
}

impl Approver for AtTerminal {
    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async move {
            // There a line that is waited for already would still show what is typed.
            if cfg!(windows) {
                return None;
            }
            let mut lines = self.lines.lock().await;
            *self.held.lock().unwrap_or_else(PoisonError::into_inner) = Some(vec![]);
            let _free = Free(self);
            eprintln!("\n{}", clean(&ask.to_string()));
            let _hidden = Hidden::new(&self.now).await.ok()?;
            // Typed before the question was there, so not for it.
            while lines.try_recv().is_ok() {}
            eprint!("Type the password and press Enter. Nothing is shown. Esc for no: ");
            let _ = std::io::stderr().flush();
            lines.recv().await.flatten().filter(|p| !p.is_empty()).map(Secret::new)
        })
    }
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async move { read(self.line(&format!("{q}\nAllow this? y for yes, Enter for no, or why not:")).await) })
    }

    fn choose<'a>(&'a self, all: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async move {
            let mut out = vec![];
            for c in all {
                let options: Vec<_> = c.options.iter().enumerate().map(|(i, o)| format!("  {}. {}", i + 1, o.label)).collect();
                let line = self.line(&format!("{}\n{}\nA number, or your own words:", c.question, options.join("\n"))).await?;
                let chosen = line.parse::<usize>().ok().and_then(|n| c.options.get(n.checked_sub(1)?)).map(|o| o.label.clone());
                out.push(chosen.unwrap_or(line));
            }
            Some(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use misan_harness::guard::Why;
    use std::time::Duration;

    struct Says(Answer, Duration);

    impl Approver for Says {
        fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
            Box::pin(async {
                tokio::time::sleep(self.1).await;
                self.0.clone()
            })
        }
    }

    #[tokio::test]
    async fn a_question_goes_on_in_the_session_that_took_the_place_of_the_one_it_was_asked_in() {
        let q = Question { by: Some("Worker (item 2)".into()), ..Question::new("Bash", serde_json::json!({"command": "ls"}), Why::NoReviewer) };
        assert!(q.to_string().starts_with("Worker (item 2) asks: Bash"), "{q}");
        let apart = Arc::new(Apart::default());
        assert_eq!(apart.ask(&q).await, Answer::Nobody);
        // The window went, and with it the question.
        apart.shows(Arc::new(Says(Answer::Nobody, Duration::from_millis(50))));
        let (a, q_) = (apart.clone(), q.clone());
        let asks = tokio::spawn(async move { a.ask(&q_).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        apart.shows(Arc::new(Says(Answer::Yes, Duration::ZERO)));
        assert_eq!(asks.await.unwrap(), Answer::Yes);
        // Nobody who is asked and doesn't answer is asked again and again.
        apart.shows(Arc::new(Says(Answer::Nobody, Duration::ZERO)));
        assert_eq!(apart.ask(&q).await, Answer::Nobody);
        apart.say("done");
        assert_eq!(apart.next().await, "done");
    }

    #[tokio::test]
    async fn nothing_is_said_between_a_question_and_its_answer_and_what_was_typed_before_is_none() {
        static SAID: Mutex<Vec<String>> = Mutex::new(vec![]);
        let say = |t: &str| SAID.lock().unwrap().push(t.into());
        let (to, lines) = unbounded_channel();
        let t = Arc::new(AtTerminal::of(lines));
        to.send(Some("y".to_string())).unwrap();
        t.when_free("before", say);
        let asks = tokio::spawn({ let t = t.clone(); async move { t.line("May it?").await } });
        tokio::time::sleep(Duration::from_millis(50)).await;
        t.when_free("Bash: ls. Allow this?", say);
        assert!(!asks.is_finished() && *SAID.lock().unwrap() == ["before"]);
        to.send(Some("n".to_string())).unwrap();
        assert_eq!(asks.await.unwrap().as_deref(), Some("n"));
        assert_eq!(*SAID.lock().unwrap(), ["before", "Bash: ls. Allow this?"]);
    }

    #[test]
    fn a_hidden_line_is_put_together_from_its_keys() {
        let mut k = Keys::default();
        let mut types = |text: &str, now| text.bytes().filter_map(|b| k.key(b, now)).collect::<Vec<_>>();
        assert_eq!(types("half", SHOWN), []);
        assert_eq!(types("one\r", DROPPED), []);
        // The half line is no part of the password, and what is typed after it doesn't answer the next question with a part of it.
        assert_eq!(types("wrong\u{15}Wal\u{e9}x\u{7f}\u{7f}\u{e9}t \r", HIDDEN), [Some("Wal\u{e9}t ".to_string())]);
        assert_eq!(types("abc\u{1b}", HIDDEN), [None]);
        assert_eq!(types("rest", HIDDEN), []);
        assert_eq!(types("y\n", SHOWN), [Some("y".to_string())]);
    }

    #[test]
    fn only_a_clear_yes_is_one() {
        let of = |t: &str| read(Some(t.into()));
        assert_eq!((of("y"), of("Yes"), of(""), of("n"), read(None)), (Answer::Yes, Answer::Yes, Answer::No, Answer::No, Answer::Nobody));
        assert_eq!(of("yes, but only in src"), Answer::NoBecause("yes, but only in src".into()));
    }
}
