//! Questions that wait for the user.

use crate::link::{Answered, Stops};
use crate::text::clean;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use misan_harness::guard::{Answer, Choice, Question, Secret, SecretAsk, Why};
use misan_harness::steer::Steer;
use ratatui::style::Style;
use ratatui_textarea::TextArea;
use std::time::{Duration, Instant};
use tokio::sync::oneshot::Sender;

/// A question can come up while the user types a message, and those keys must not answer it. So it takes keys only after
/// none was pressed for this long.
pub const QUIET: Duration = Duration::from_millis(500);

/// A field for typing. AltGr counts as Ctrl and Alt on Windows, so signs such as `@` need care.
pub fn type_in(field: &mut TextArea, event: Event) {
    match event {
        Event::Paste(text) => drop(field.insert_str(text.replace("\r\n", "\n").replace('\r', "\n"))),
        Event::Key(KeyEvent { code: KeyCode::Char(c), modifiers, .. })
            if modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::ALT) && !c.is_ascii_alphanumeric() =>
        {
            field.insert_char(c)
        }
        e => drop(field.input(e)),
    }
}

pub fn field(hint: &str) -> TextArea<'static> {
    let mut field = TextArea::default();
    field.set_cursor_line_style(Style::default());
    field.set_wrap_mode(ratatui_textarea::WrapMode::WordOrGlyph);
    field.set_placeholder_text(hint);
    field
}

fn one_line(field: &TextArea) -> String {
    field.lines().join(" ").trim().to_string()
}

pub enum Open {
    Asking(Asking),
    Picking(Picking),
    Typing(Typing),
}

/// A password that the user types for a program. It is never drawn, not even how long it is.
pub struct Typing {
    /// The question above it, which is read like that about a call.
    pub about: Asking,
    text: String,
    /// Keys came before it took any, so the user may have typed the beginning in vain.
    pub missed: bool,
    /// The user was writing a message, and could go on with that without looking. So this begins only with an Enter.
    pub waits: bool,
    to: Option<Sender<Option<Secret>>>,
}

/// Whether the agent may make a call.
pub struct Asking {
    pub title: String,
    pub body: String,
    /// The first row that is shown, and the last one that could be. The view fills in how many there are.
    pub scroll: usize,
    pub most: usize,
    /// How many rows from the first on were on the screen without a gap, and how wide and how many at a time.
    pub shown: usize,
    pub width: usize,
    pub page: usize,
    /// The user could see all of it. Before that there is no yes.
    pub seen: bool,
    /// The reason for a no, while the user types it.
    pub reason: Option<TextArea<'static>>,
    to: Option<Sender<Answered>>,
    ready: Instant,
    /// It comes from work beside the session that the window shows.
    of_others: bool,
}

/// Something that only the user can decide.
pub struct Picking {
    pub choices: Vec<Choice>,
    pub at: usize,
    /// The option under the cursor. The one after the last is for the user's own words.
    pub on: usize,
    pub marked: Vec<bool>,
    pub own: TextArea<'static>,
    /// How many rows further up than the cursor needs it is shown, to read a long question.
    pub up: usize,
    pub page: usize,
    answers: Vec<String>,
    to: Option<Sender<Option<Vec<String>>>>,
    ready: Instant,
}

impl Open {
    pub fn asks(q: &Question, to: Sender<Answered>, now: Instant) -> Open {
        let title = match (q.tool.as_str(), q.why) {
            ("ExitPlanMode", _) => "Go on with this plan?",
            (_, Why::DeclinedBefore) => "Allow this now? You declined it before",
            (_, Why::AskRule) => "Allow this? One of your rules says to ask",
            (_, Why::ReviewerStuck) => "Allow this? The reviewer blocked too much",
            (_, Why::ReviewerAsks) => "Allow this? The reviewer leaves it to you",
            (_, Why::NoVerdict) => "Allow this? The reviewer gave no clear answer",
            _ => "Allow this?",
        };
        // The harness writes out what could hide a part of it.
        Open::Asking(Asking { of_others: q.by.is_some(), ..Asking::new(title, clean(&q.to_string()), Some(to), now) })
    }

    pub fn password(ask: &SecretAsk, to: Sender<Option<Secret>>, writes: bool, now: Instant) -> Open {
        let about = Asking::new("Type a password?", clean(&ask.to_string()), None, now);
        Open::Typing(Typing { about, text: String::new(), missed: false, waits: writes, to: Some(to) })
    }

    pub fn picks(choices: Vec<Choice>, to: Sender<Option<Vec<String>>>, now: Instant) -> Open {
        let marked = vec![false; choices.first().map_or(0, |c| c.options.len())];
        let own = field("In your own words");
        Open::Picking(Picking { choices, at: 0, on: 0, marked, own, up: 0, page: 1, answers: vec![], to: Some(to), ready: now + QUIET })
    }

    /// Whether it is over: answered, or nobody waits for the answer any more.
    pub fn over(&self) -> bool {
        match self {
            Open::Asking(a) => a.to.as_ref().is_none_or(Sender::is_closed),
            Open::Picking(p) => p.to.as_ref().is_none_or(Sender::is_closed),
            Open::Typing(t) => t.to.as_ref().is_none_or(Sender::is_closed),
        }
    }

    /// Whether the user types words into it now.
    pub fn types(&self) -> bool {
        match self {
            Open::Asking(a) => a.reason.is_some(),
            Open::Picking(p) => p.on == p.choice().options.len(),
            Open::Typing(_) => true,
        }
    }

    pub fn press(&mut self, event: Event, now: Instant) {
        let ready = match self {
            Open::Asking(a) => &mut a.ready,
            Open::Picking(p) => &mut p.ready,
            Open::Typing(t) => &mut t.about.ready,
        };
        if now < *ready {
            *ready = now + QUIET;
            if let Open::Typing(t) = self {
                t.missed = true;
            }
            return;
        }
        match self {
            Open::Asking(a) => a.press(event),
            Open::Picking(p) => p.press(event, now),
            Open::Typing(t) => t.press(event),
        }
    }
}

impl Typing {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn press(&mut self, event: Event) {
        let key = match event {
            // The end of the line is not a part of it.
            Event::Paste(text) if self.about.seen && !self.waits => return self.text.push_str(text.split(['\r', '\n']).next().unwrap_or_default()),
            Event::Key(k) => k,
            _ => return,
        };
        // AltGr counts as Ctrl and Alt on Windows.
        let alt_gr = key.modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let plain = alt_gr || !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => self.give(None),
            KeyCode::Enter if self.waits => self.waits = !self.about.seen,
            KeyCode::Enter if !self.text.is_empty() => {
                let text = std::mem::take(&mut self.text);
                self.give(Some(Secret::new(text)));
            }
            KeyCode::Backspace => drop(self.text.pop()),
            KeyCode::Char('u') if !plain => self.text.clear(),
            // Who asks for it stands in the question, so that has to be read first.
            KeyCode::Char(c) if plain && self.about.seen && !self.waits => self.text.push(c),
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => self.about.press(Event::Key(key)),
            _ => {}
        }
    }

    fn give(&mut self, secret: Option<Secret>) {
        if let Some(to) = self.to.take() {
            let _ = to.send(secret);
        }
    }
}

impl Asking {
    fn new(title: &str, body: String, to: Option<Sender<Answered>>, now: Instant) -> Asking {
        let (title, ready) = (title.into(), now + QUIET);
        Asking { title, body, scroll: 0, most: 0, shown: 0, width: 0, page: 1, seen: false, reason: None, to, ready, of_others: false }
    }

    fn answer(&mut self, answer: Answer) {
        self.give(Answered { answer, stops: None });
    }

    /// Says no and ends the turn, if it is that of the session that asked.
    pub fn stop(mut self, steer: Steer) {
        let stops = (!self.of_others).then(|| Stops(steer));
        self.give(Answered { answer: Answer::No, stops });
    }

    fn give(&mut self, a: Answered) {
        if let Some(to) = self.to.take() {
            let _ = to.send(a);
        }
    }

    /// Goes down, but never past rows that were not on the screen yet.
    fn down(&mut self, by: usize) {
        let last = if self.seen { self.most } else { self.most.min(self.shown) };
        self.scroll = (self.scroll + by).min(last);
    }

    fn press(&mut self, event: Event) {
        let code = match &event {
            Event::Key(k) => Some(k.code),
            _ => None,
        };
        if let Some(reason) = &mut self.reason {
            match code {
                Some(KeyCode::Esc) => self.reason = None,
                Some(KeyCode::Enter) => {
                    let text = one_line(reason);
                    self.answer(if text.is_empty() { Answer::No } else { Answer::NoBecause(text) });
                }
                _ => type_in(reason, event),
            }
            return;
        }
        // With Ctrl or Alt these letters mean something else.
        let plain = matches!(&event, Event::Key(k) if (k.modifiers - KeyModifiers::SHIFT).is_empty());
        match code {
            Some(KeyCode::Char('y' | 'Y')) if plain && self.seen => self.answer(Answer::Yes),
            Some(KeyCode::Char('n' | 'N')) if plain => self.answer(Answer::No),
            Some(KeyCode::Esc) => self.answer(Answer::No),
            Some(KeyCode::Char('r' | 'R')) if plain => self.reason = Some(field("Why not, or what to do instead")),
            Some(KeyCode::Up) => self.scroll = self.scroll.saturating_sub(1),
            Some(KeyCode::Down) => self.down(1),
            Some(KeyCode::PageUp) => self.scroll = self.scroll.saturating_sub(self.page),
            Some(KeyCode::PageDown | KeyCode::Char(' ')) => self.down(self.page),
            _ => {}
        }
    }
}

impl Picking {
    /// It comes from work beside the session that the window shows.
    pub fn is_of_others(&self) -> bool {
        self.choices.iter().any(|c| c.by.is_some())
    }

    pub fn choice(&self) -> &Choice {
        &self.choices[self.at]
    }

    pub fn may_skip(&self) -> bool {
        self.choices.iter().all(|c| c.may_skip)
    }

    fn press(&mut self, event: Event, now: Instant) {
        match &event {
            // The view keeps it within what there is.
            Event::Key(k) if k.code == KeyCode::PageUp => return self.up += self.page,
            Event::Key(k) if k.code == KeyCode::PageDown => return self.up = self.up.saturating_sub(self.page),
            _ => self.up = 0,
        }
        let last = self.choice().options.len();
        let multi = self.choice().multi_select;
        let typing = self.on == last;
        match &event {
            Event::Key(k) => match k.code {
                KeyCode::Up => self.on = self.on.saturating_sub(1),
                KeyCode::Down => self.on = (self.on + 1).min(last),
                KeyCode::Enter => self.pick(now),
                _ if typing => type_in(&mut self.own, event),
                KeyCode::Char(' ') if multi => self.marked[self.on] ^= true,
                KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) <= last => {
                    self.on = c as usize - '1' as usize;
                    if multi && self.on < last {
                        self.marked[self.on] ^= true;
                    }
                }
                _ => {}
            },
            Event::Paste(_) if typing => type_in(&mut self.own, event),
            _ => {}
        }
    }

    fn pick(&mut self, now: Instant) {
        let options = &self.choice().options;
        let own = Some(one_line(&self.own)).filter(|t| !t.is_empty());
        let mut picked: Vec<String> = vec![];
        if self.choice().multi_select {
            let marked = options.iter().zip(&self.marked).filter(|(_, m)| **m);
            picked.extend(marked.map(|(o, _)| o.label.clone()));
            picked.extend(own);
        } else if self.on == options.len() {
            picked.extend(own);
        }
        if picked.is_empty() {
            // Nothing is marked, so it is the one under the cursor. An empty line of own words is no answer.
            let Some(o) = options.get(self.on) else { return };
            picked.push(o.label.clone());
        }
        self.answers.push(picked.join(", "));
        if self.at + 1 == self.choices.len() {
            if let Some(to) = self.to.take() {
                let _ = to.send(Some(std::mem::take(&mut self.answers)));
            }
            return;
        }
        self.at += 1;
        // A key that is held down must not answer this one too.
        self.ready = now + QUIET;
        (self.on, self.own) = (0, field("In your own words"));
        self.marked = vec![false; self.choice().options.len()];
    }
}
