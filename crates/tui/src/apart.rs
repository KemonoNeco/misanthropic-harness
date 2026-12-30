//! The way to the user for work beside the session in the window, and for a program that has no window.

use crate::text::clean;
use crate::Beside;
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Choice, Question, Secret, SecretAsk};
use std::io::{BufRead, IsTerminal, Write};
use std::sync::{Arc, Mutex, PoisonError};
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

/// Asks in the terminal, line by line, for a program without a window. Nobody types a password here, since the line would show it.
pub struct AtTerminal {
    lines: tokio::sync::Mutex<UnboundedReceiver<String>>,
    /// While a question waits: what else there is to say, with how.
    held: Mutex<Option<Vec<(String, fn(&str))>>>,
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
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { return };
                if to.send(line).is_err() {
                    return;
                }
            }
        });
        Some(AtTerminal::of(lines))
    }

    fn of(lines: UnboundedReceiver<String>) -> AtTerminal {
        AtTerminal { lines: lines.into(), held: Mutex::default() }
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
        lines.recv().await.map(|l| l.trim().to_string())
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
        let q = Question { tool: "Bash".into(), input: serde_json::json!({"command": "ls"}), effects: vec![], why: Why::NoReviewer, paths: vec![], says: None, heard_others: false, by: Some("Worker (item 2)".into()) };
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
        to.send("y".to_string()).unwrap();
        t.when_free("before", say);
        let asks = tokio::spawn({ let t = t.clone(); async move { t.line("May it?").await } });
        tokio::time::sleep(Duration::from_millis(50)).await;
        t.when_free("Bash: ls. Allow this?", say);
        assert!(!asks.is_finished() && *SAID.lock().unwrap() == ["before"]);
        to.send("n".to_string()).unwrap();
        assert_eq!(asks.await.unwrap().as_deref(), Some("n"));
        assert_eq!(*SAID.lock().unwrap(), ["before", "Bash: ls. Allow this?"]);
    }

    #[test]
    fn only_a_clear_yes_is_one() {
        let of = |t: &str| read(Some(t.into()));
        assert_eq!((of("y"), of("Yes"), of(""), of("n"), read(None)), (Answer::Yes, Answer::Yes, Answer::No, Answer::No, Answer::Nobody));
        assert_eq!(of("yes, but only in src"), Answer::NoBecause("yes, but only in src".into()));
    }
}
