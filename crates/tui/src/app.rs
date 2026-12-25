//! What the window knows, and what keys and news do to it. How it looks is in `view`.

use crate::ask::{field, type_in, Open};
use crate::link::{Call, News, Wish};
use crate::terminal::Pressed;
use crossterm::event::{Event as Input, KeyCode, KeyModifiers};
use misan_harness::agent::{Agent, Ended, Event};
use misan_harness::guard::Answer;
use misan_harness::model::Message;
use misan_harness::plugin::Who;
use misan_harness::steer::{Steer, When};
use ratatui::text::Line;
use ratatui_textarea::{CursorMove, TextArea};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

const HELP: &str = "\
Enter  send, also while the agent works          Alt+Enter, Ctrl+J  new line
Esc    stop the agent                            Ctrl+P, Ctrl+N     earlier messages
Up, Down, mouse wheel, PgUp, PgDn  scroll        Ctrl+End           newest line
Ctrl+O show all output, or only its beginning    Ctrl+C             stop, clear, or twice to quit

/continue  go on after an error or a limit
/undo      take the last message back, if nothing answered it yet
/quit      close the window";

/// A key that is held down comes again within this time.
const HELD: Duration = Duration::from_millis(200);
/// How long a first Ctrl+C counts.
const TWICE: Duration = Duration::from_secs(2);

pub enum What {
    User(String),
    Text(String),
    Call { call: Call, state: State },
    Note(String),
    Error(String),
}

pub enum State {
    Runs,
    Done(String),
    Failed(String),
    Refused(String),
    /// The turn ended before it did.
    Left,
}

pub struct Item {
    pub what: What,
    /// How it was drawn last, until something about it changes.
    pub drawn: Option<Vec<Line<'static>>>,
}

pub struct App {
    pub model: String,
    pub project: String,
    pub items: Vec<Item>,
    /// The text that the reply under way adds to.
    writes: Option<usize>,
    /// Messages that the agent has not read yet.
    pub waiting: Vec<(u64, String)>,
    pub input: TextArea<'static>,
    sent: Vec<String>,
    /// Which of them is in the input, counted from the newest.
    recalled: usize,
    pub open: Option<Open>,
    pub busy: Option<Instant>,
    /// About how many tokens the conversation takes, and from how many on it is summed up.
    pub tokens: (u64, u64),
    /// Shows what tools gave in full.
    pub full: bool,
    /// The first row that is shown. `None` follows the newest.
    pub top: Option<usize>,
    /// The rows that there were and that fit when it was drawn last, and how wide they were.
    pub rows: usize,
    pub height: usize,
    pub width: usize,
    /// The input has more than one row on the screen.
    pub tall: bool,
    quits: Option<Instant>,
    /// The last Ctrl+C, whatever it did.
    interrupted: Option<Instant>,
    pub done: bool,
    steer: Steer,
    wishes: UnboundedSender<Wish>,
}

impl App {
    pub fn new(agent: &Agent, project: String, wishes: UnboundedSender<Wish>) -> App {
        let mut app = App {
            model: agent.model().name().into(),
            project,
            items: vec![],
            writes: None,
            waiting: vec![],
            input: field("Ask for something, or /help"),
            sent: vec![],
            recalled: 0,
            open: None,
            busy: None,
            tokens: (agent.size(), agent.limit()),
            full: false,
            top: None,
            rows: 0,
            height: 0,
            width: 0,
            tall: false,
            quits: None,
            interrupted: None,
            done: false,
            steer: agent.steer(),
            wishes,
        };
        app.earlier(agent.messages());
        app
    }

    /// Shows the conversation of a session that goes on.
    fn earlier(&mut self, messages: &[Message]) {
        let mut calls = vec![];
        for m in messages {
            match m {
                Message::User(t) => {
                    self.sent.push(t.clone());
                    self.add(What::User(t.clone()));
                }
                Message::Assistant(r) => {
                    if !r.text.trim().is_empty() {
                        self.add(What::Text(r.text.clone()));
                    }
                    calls = r.calls.clone();
                }
                Message::Results(results) => {
                    for (c, r) in std::mem::take(&mut calls).into_iter().zip(results) {
                        let call = Call { who: Who { id: 0, name: None }, tool: c.name, input: c.input };
                        let state = if r.error { State::Failed(r.text.clone()) } else { State::Done(r.text.clone()) };
                        self.add(What::Call { call, state });
                    }
                }
                // For the model, not the user.
                Message::Note(_) => {}
            }
        }
        if !self.items.is_empty() {
            self.add(What::Note("This session goes on.".into()));
        }
    }

    pub fn add(&mut self, what: What) {
        self.items.push(Item { what, drawn: None });
    }

    fn note(&mut self, text: impl Into<String>) {
        self.add(What::Note(text.into()));
    }

    /// Whether the window has to be drawn again soon, also if nothing happens.
    pub fn moves(&self) -> bool {
        self.busy.is_some() || self.open.is_some()
    }

    /// Notices what ended by itself.
    pub fn tidy(&mut self) {
        self.open.take_if(|o| o.over());
        self.quits.take_if(|q| q.elapsed() > TWICE);
        if !self.waiting.is_empty() {
            let unread = self.steer.unread();
            self.waiting.retain(|(id, _)| unread.contains(id));
        }
    }

    pub fn hear(&mut self, news: News) {
        match news {
            News::Began => self.busy = Some(Instant::now()),
            News::Heard(t) => match self.writes.and_then(|i| self.items.get_mut(i)) {
                Some(Item { what: What::Text(text), drawn }) => {
                    text.push_str(&t);
                    *drawn = None;
                }
                // Models often begin with an empty line.
                _ if t.trim().is_empty() => {}
                _ => {
                    self.writes = Some(self.items.len());
                    self.add(What::Text(t));
                }
            },
            News::Took(text) => {
                self.writes = None;
                self.add(What::User(text));
            }
            News::Started(call) => {
                self.replied(&call.who);
                self.add(What::Call { call, state: State::Runs });
            }
            News::Over { call, output, error, ran } => {
                self.replied(&call.who);
                let state = match (ran, error) {
                    (false, _) => State::Refused(output),
                    (true, true) => State::Failed(output),
                    (true, false) => State::Done(output),
                };
                let same = |i: &&mut Item| matches!(&i.what, What::Call { call: c, state: State::Runs } if *c == call);
                match self.items.iter_mut().rev().find(same) {
                    Some(i) => *i = Item { what: What::Call { call, state }, drawn: None },
                    None => self.add(What::Call { call, state }),
                }
            }
            News::Replied => self.writes = None,
            News::Event(e) => self.event(e),
            News::Ask(q, to) => self.open = Some(Open::asks(&q, to, Instant::now())),
            News::Choose(choices, to) => self.open = Some(Open::picks(choices, to, Instant::now())),
            News::Ended { how, size, limit } => {
                (self.busy, self.writes, self.tokens) = (None, None, (size, limit));
                // Agents in the background may still be at work, so only calls of this one are over.
                for i in &mut self.items {
                    if let What::Call { call, state: state @ State::Runs } = &mut i.what {
                        if call.who.name.is_none() {
                            (*state, i.drawn) = (State::Left, None);
                        }
                    }
                }
                self.ended(how);
            }
            News::TookBack(Some(text)) => {
                if let Some(i) = self.items.iter().rposition(|i| matches!(&i.what, What::User(t) if *t == text)) {
                    self.items.remove(i);
                }
                if self.input.is_empty() {
                    self.write(&text);
                }
                self.note("Took the message back.");
            }
            News::TookBack(None) => self.note("There is no message without an answer."),
        }
    }

    /// The reply is over once its calls begin.
    fn replied(&mut self, who: &Who) {
        if who.name.is_none() {
            self.writes = None;
        }
    }

    fn event(&mut self, e: Event) {
        match e {
            Event::Restarted { why, wait } => {
                // What was heard of it is void, and nothing else points to an item behind it.
                if let Some(i) = self.writes.take() {
                    self.items.remove(i);
                }
                let when = if wait.is_zero() { String::new() } else { format!(" in {} s", wait.as_secs_f32().ceil()) };
                self.note(format!("Asking again{when}: {why}"));
            }
            Event::Compacted { summary: true } => self.note("The conversation was summed up to make room."),
            Event::Compacted { summary: false } => {
                self.note("The conversation was cut to make room. No model could sum it up.")
            }
            Event::NotSaved { why } => self.add(What::Error(format!("The session could not be saved: {why}"))),
            Event::KeptBack { plugin, why } => self.note(format!("{plugin} kept a message back: {why}")),
        }
    }

    fn ended(&mut self, how: Result<Ended, misan_harness::model::ModelError>) {
        match how {
            Ok(Ended::Answer(_)) => {}
            Ok(Ended::Stopped) => self.note("Stopped."),
            Ok(Ended::Refused(why)) => self.add(What::Error(format!("The model or its service refused: {why}"))),
            Ok(Ended::CutOff) => self.note("The reply reached its longest length. /continue goes on."),
            Ok(Ended::StepLimit) => self.note("The turn reached its limit of steps. /continue goes on."),
            Ok(Ended::EndedBy { plugin, why }) => self.note(format!("{plugin} ended the turn: {why}")),
            Err(e) => self.add(What::Error(format!("{e}\n/continue tries again, /undo takes the message back."))),
        }
    }

    pub fn press(&mut self, Pressed { event, pasted }: Pressed, now: Instant) {
        let key = match event {
            Input::Key(k) => k,
            Input::Paste(_) => {
                match &mut self.open {
                    Some(o) => o.press(event, now),
                    None => type_in(&mut self.input, event),
                }
                return;
            }
            _ => return,
        };
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Char('c') if ctrl => return self.interrupt(now),
            KeyCode::Char('o') if ctrl => {
                self.full = !self.full;
                self.items.iter_mut().for_each(|i| i.drawn = None);
                self.top = None;
                return;
            }
            _ => {}
        }
        if let Some(open) = &mut self.open {
            match (open, key.code) {
                // There is no answer to give, so the turn ends.
                (Open::Picking(_), KeyCode::Esc) => {
                    self.open = None;
                    self.steer.stop();
                }
                // A pasted text is meant for something else. Within own words, its line breaks must not end them.
                (o, KeyCode::Char(_)) if pasted && !o.types() => {}
                (_, KeyCode::Enter | KeyCode::Tab) if pasted => {}
                (o, _) => o.press(event, now),
            }
            return;
        }
        let page = self.height.saturating_sub(2).max(1) as isize;
        match key.code {
            KeyCode::Char('d') if ctrl && self.input.is_empty() => self.done = true,
            KeyCode::Esc if self.busy.is_some() => self.steer.stop(),
            KeyCode::Esc => {}
            KeyCode::Char('j') if ctrl => self.input.insert_newline(),
            KeyCode::Enter if pasted || !key.modifiers.is_empty() => self.input.insert_newline(),
            KeyCode::Enter => self.send(),
            KeyCode::Tab if pasted => self.input.insert_char('\t'),
            KeyCode::PageUp => self.scroll(-page),
            KeyCode::PageDown => self.scroll(page),
            KeyCode::End if ctrl => self.top = None,
            KeyCode::Home if ctrl => self.scroll(isize::MIN),
            KeyCode::Up if !self.tall => self.scroll(-1),
            KeyCode::Down if !self.tall => self.scroll(1),
            KeyCode::Char('p') if ctrl => self.recall(self.recalled + 1),
            KeyCode::Char('n') if ctrl => self.recall(self.recalled.saturating_sub(1)),
            _ => type_in(&mut self.input, Input::Key(key)),
        }
    }

    fn scroll(&mut self, by: isize) {
        let last = self.rows.saturating_sub(self.height);
        let top = self.top.unwrap_or(last).saturating_add_signed(by);
        self.top = Some(top).filter(|t| *t < last);
    }

    /// Ctrl+C ends what is most urgent: a question, the turn, the message, and last the window.
    fn interrupt(&mut self, now: Instant) {
        if self.interrupted.replace(now).is_some_and(|last| now - last < HELD) {
            return;
        }
        if self.open.is_some() || self.busy.is_some() {
            if let Some(Open::Asking(mut a)) = self.open.take() {
                a.answer(Answer::No);
            }
            self.steer.stop();
        } else if !self.input.is_empty() {
            self.write("");
        } else if self.quits.is_some_and(|q| now - q < TWICE) {
            self.done = true;
        } else {
            self.quits = Some(now);
        }
    }

    /// Whether the user said something that the agent has.
    pub fn spoken(&self) -> bool {
        self.items.iter().any(|i| matches!(i.what, What::User(_)))
    }

    pub fn quits(&self) -> bool {
        self.quits.is_some()
    }

    fn write(&mut self, text: &str) {
        self.input = field("Ask for something, or /help");
        self.input.insert_str(text);
        self.input.move_cursor(CursorMove::Bottom);
        self.input.move_cursor(CursorMove::End);
        self.recalled = 0;
    }

    fn recall(&mut self, n: usize) {
        if n > self.sent.len() {
            return;
        }
        let text = n.checked_sub(1).map(|n| self.sent[self.sent.len() - 1 - n].clone());
        self.write(&text.unwrap_or_default());
        self.recalled = n;
    }

    fn send(&mut self) {
        // As the user wrote it, since tabs and the space before a line can matter. Only what is drawn is cleaned.
        let text = self.input.lines().join("\n").trim_end().trim_start_matches('\n').to_string();
        if text.is_empty() {
            return;
        }
        let command = text.trim();
        let is_command = command.strip_prefix('/').is_some_and(|c| !c.is_empty() && c.chars().all(|c| c.is_ascii_lowercase()));
        if is_command {
            if self.command(command) {
                self.write("");
            }
            return;
        }
        let id = self.steer.say(When::Now, &text);
        self.sent.push(text.clone());
        self.waiting.push((id, text));
        self.write("");
        self.top = None;
    }

    /// Says whether there is such a command.
    fn command(&mut self, name: &str) -> bool {
        self.top = None;
        let wish = match name {
            "/help" => {
                self.note(HELP);
                return true;
            }
            "/quit" | "/exit" => {
                self.done = true;
                return true;
            }
            "/continue" => Wish::GoOn,
            "/undo" => Wish::TakeBack,
            _ => {
                self.note(format!("There is no command {name}. /help shows them all."));
                return false;
            }
        };
        if self.busy.is_some() {
            self.note("The agent is at work. Esc stops it.");
        } else if self.spoken() {
            let _ = self.wishes.send(wish);
        } else {
            self.note("Nothing was said yet.");
        }
        true
    }
}
