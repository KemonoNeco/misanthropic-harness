//! What the window knows, and what keys and news do to it. How it looks is in `view`.

use crate::ask::{field, type_in, Open, QUIET};
use crate::command::{self, Command, Needs, Typed};
use crate::link::{Call, Left, News, Side, Wish};
use crate::menu::{Menu, Of, Row, Then};
use crate::terminal::Pressed;
use crossterm::event::{Event as Input, KeyCode, KeyModifiers};
use misan_harness::agent::{Agent, Compacting, Ended, Event};
use misan_harness::local::LocalOnly;
use misan_harness::model::Message;
use misan_harness::plugin::Who;
use misan_harness::settings::display;
use misan_harness::steer::{Steer, When};
use misan_harness::store::{Session, Which};
use ratatui::text::Line;
use ratatui_textarea::{CursorMove, TextArea};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc::UnboundedSender;

const KEYS: &str = "\
Enter  send, also while the agent works          Alt+Enter, Ctrl+J  new line
Esc    stop the agent                            Ctrl+P, Ctrl+N     earlier messages
Up, Down, mouse wheel, PgUp, PgDn  scroll        Ctrl+End           newest line
Ctrl+O show all output, or only its beginning    Ctrl+C             stop, clear, or twice to quit
Tab    complete a command";
/// What `/effort` calls the service's own choice.
pub const DEFAULT: &str = "default";
/// The most sessions to choose from.
const SESSIONS: usize = 200;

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

/// What only the loop around the window can do.
#[derive(Debug, PartialEq)]
pub enum Want {
    /// Another session: a saved one, or a new one.
    Session(Option<String>),
    Copy(String),
}

pub struct App {
    pub model: String,
    /// How much it thinks, if the user said so.
    pub effort: Option<String>,
    /// The model that the user chose here, for the sessions after this one.
    pub chosen: Option<String>,
    /// The switch for local models only, if the session is under it.
    pub local: Option<LocalOnly>,
    pub project: String,
    /// The id of the session, if it has a store.
    pub session: Option<String>,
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
    /// A question for a password closed. The keys that still come are meant for that, until none came for a while.
    hush: Option<Instant>,
    pub menu: Option<Menu>,
    /// The command under the cursor, of those that fit what is typed.
    pub hint: usize,
    pub wants: Option<Want>,
    /// Since when another session starts.
    pub starting: Option<Instant>,
    /// The conversation begins with a summary of what was said before.
    summed: bool,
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
    side: Side,
}

impl App {
    pub fn new(agent: &Agent, side: Side, wishes: UnboundedSender<Wish>) -> App {
        side.beside.iter().for_each(|b| b.shown());
        let mut app = App {
            model: agent.model().name().into(),
            effort: side.program.as_ref().and_then(|p| p.effort()),
            chosen: None,
            local: agent.local_only().cloned(),
            project: side.project.file_name().unwrap_or_default().to_string_lossy().into(),
            session: agent.is_saved().map(|_| agent.address().session().to_string()),
            items: vec![],
            writes: None,
            waiting: vec![],
            input: field("Ask for something, or /help"),
            sent: vec![],
            recalled: 0,
            open: None,
            hush: None,
            menu: None,
            hint: 0,
            wants: None,
            starting: None,
            summed: agent.is_summed_up(),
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
            side,
        };
        // The user did not write the summary.
        if app.summed {
            app.note("The part before this was summed up.");
        }
        app.earlier(&agent.messages()[app.summed as usize..]);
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

    /// Takes over what the user did in the session before this one.
    pub fn follows(&mut self, old: &mut App) {
        let mut sent = std::mem::take(&mut old.sent);
        sent.append(&mut self.sent);
        (self.sent, self.full) = (sent, old.full);
        (self.effort, self.chosen) = (old.effort.take(), old.chosen.take());
        self.input = std::mem::replace(&mut old.input, field(""));
        self.hush = if let Some(Open::Typing(_)) = old.open { Some(Instant::now() + QUIET) } else { old.hush };
    }

    /// Says that another session is here now. `before` tells of the last one whether it was saved, if anything was said in it.
    pub fn begins(&mut self, before: Option<bool>, left: &Left) {
        let new = if self.spoken() { "" } else { "A new session. " };
        match before {
            Some(true) => self.note(format!("{new}The one before is saved, and /resume leads back to it.")),
            Some(false) => self.note(format!("{new}The one before was not saved.")),
            None if !new.is_empty() => self.note(new.trim()),
            None => {}
        }
        match left {
            Left::Nothing => {}
            Left::In(folder) => self.note(format!("The agent of the one before was still in the worktree {}.", folder.display())),
            Left::Unsure => self.note("Git was still making or removing a worktree for the one before. If it is there, it stays in .claude/worktrees."),
        }
    }

    pub fn fails(&mut self, why: &str) {
        self.add(What::Error(why.into()));
    }

    pub fn add(&mut self, what: What) {
        self.items.push(Item { what, drawn: None });
    }

    pub fn note(&mut self, text: impl Into<String>) {
        self.add(What::Note(text.into()));
    }

    /// Whether the window has to be drawn again soon, also if nothing happens.
    pub fn moves(&self) -> bool {
        self.busy.is_some() || self.open.is_some() || self.starting.is_some()
    }

    /// Notices what ended by itself.
    pub fn tidy(&mut self) {
        if let Some(Open::Typing(_)) = self.open.take_if(|o| o.over()) {
            self.hush = Some(Instant::now() + QUIET);
        }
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
            News::Password(ask, to) => self.open = Some(Open::password(&ask, to, !self.input.is_empty(), Instant::now())),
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
            News::Compacted { how, size, limit } => {
                (self.busy, self.tokens) = (None, (size, limit));
                match how {
                    // The agent told this already.
                    Compacting::Done => self.summed = true,
                    Compacting::Nothing => self.note("There is nothing to sum up yet."),
                    Compacting::Stopped => self.note("Stopped. The conversation is as it was."),
                    Compacting::Failed => {
                        self.add(What::Error("The model gave no summary, so the conversation is as it was.".into()))
                    }
                }
            }
            News::Model { name, said, size, limit } => {
                (self.model, self.tokens) = (name, (size, limit));
                self.note(said);
            }
            News::Models(found) => self.choose_model(found),
            // Nothing is what the program says in another way.
            News::Said(Ok(text)) if text.is_empty() => {}
            News::Said(Ok(text)) => self.note(text),
            News::Said(Err(why)) => self.add(What::Error(why)),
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
            Event::Compacted { summary: true } => self.note("The conversation was summed up. The model goes on from the summary."),
            Event::Compacted { summary: false } => {
                self.note("The conversation was cut to make room. No model could sum it up.")
            }
            Event::NotSaved { why } => self.add(What::Error(format!("The session could not be saved: {why}"))),
            Event::KeptBack { plugin, why } => self.note(format!("{plugin} kept a message back: {why}")),
            Event::Plugin { text, .. } => self.note(text),
            Event::Noted { .. } => {}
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
        let stops = matches!(&event, Input::Key(k) if k.code == KeyCode::Char('c') && k.modifiers == KeyModifiers::CONTROL);
        if self.open.is_none() && !stops && self.hush.take_if(|t| now >= *t).is_none() && self.hush.is_some() {
            self.hush = Some(now + QUIET);
            return;
        }
        let key = match event {
            Input::Key(k) => k,
            Input::Paste(_) => {
                match &mut self.open {
                    Some(o) => o.press(event, now),
                    None => match (&mut self.menu, event) {
                        (Some(m), Input::Paste(text)) => m.write(&text),
                        (_, event) => self.type_in(event),
                    },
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
                // Whoever asked goes on without an answer.
                (Open::Picking(p), KeyCode::Esc) if p.may_skip() || p.is_of_others() => self.open = None,
                // There is no answer to give, so the turn ends.
                (Open::Picking(_), KeyCode::Esc) => {
                    // First, or whoever asked could go on before it.
                    self.steer.stop();
                    self.open = None;
                }
                // A pasted text is meant for something else. Within own words, its line breaks must not end them.
                (o, KeyCode::Char(_)) if pasted && !o.types() => {}
                (_, KeyCode::Enter | KeyCode::Tab) if pasted => {}
                (o, _) => o.press(event, now),
            }
            return;
        }
        if let Some(menu) = &mut self.menu {
            let then = if pasted && key.code == KeyCode::Enter { Then::Stays } else { menu.press(key) };
            let of = menu.of;
            if !matches!(then, Then::Stays) {
                self.menu = None;
            }
            if let Then::Chose(value) = then {
                self.chose(of, &value);
            }
            return;
        }
        let hints = self.hints().len();
        let page = self.height.saturating_sub(2).max(1) as isize;
        match key.code {
            KeyCode::Char('d') if ctrl && self.input.is_empty() => self.done = true,
            KeyCode::Esc if self.starting.is_some() => self.stay(),
            KeyCode::Esc if self.busy.is_some() => self.steer.stop(),
            KeyCode::Esc => {}
            KeyCode::Char('j') if ctrl => self.input.insert_newline(),
            KeyCode::Enter if pasted || !key.modifiers.is_empty() => self.input.insert_newline(),
            KeyCode::Enter => self.send(),
            KeyCode::Tab if pasted => self.input.insert_char('\t'),
            KeyCode::Tab if hints > 0 => self.complete(),
            KeyCode::Up if hints > 0 => self.hint = self.hint.checked_sub(1).unwrap_or(hints - 1),
            KeyCode::Down if hints > 0 => self.hint = (self.hint + 1) % hints,
            KeyCode::PageUp => self.scroll(-page),
            KeyCode::PageDown => self.scroll(page),
            KeyCode::End if ctrl => self.top = None,
            KeyCode::Home if ctrl => self.scroll(isize::MIN),
            KeyCode::Up if !self.tall => self.scroll(-1),
            KeyCode::Down if !self.tall => self.scroll(1),
            KeyCode::Char('p') if ctrl => self.recall(self.recalled + 1),
            KeyCode::Char('n') if ctrl => self.recall(self.recalled.saturating_sub(1)),
            _ => self.type_in(Input::Key(key)),
        }
    }

    fn type_in(&mut self, event: Input) {
        type_in(&mut self.input, event);
        self.hint = 0;
    }

    /// The user would rather go on with the session that there is.
    fn stay(&mut self) {
        self.starting = None;
        self.note("This session goes on.");
    }

    fn offers(&self, c: &Command) -> bool {
        let (program, store) = (self.side.program.is_some(), self.side.store.is_some());
        match c.needs {
            Needs::Nothing => true,
            Needs::Program => program,
            Needs::Store => store,
            Needs::Both => program && store,
            Needs::Folders => self.side.program.as_ref().is_some_and(|p| p.folders().is_some()),
        }
    }

    /// The commands that fit what is typed so far.
    pub fn hints(&self) -> Vec<Command> {
        let [line] = self.input.lines() else { return vec![] };
        let Some(start) = line.strip_prefix('/') else { return vec![] };
        self.commands().into_iter().filter(|c| c.name.starts_with(start)).collect()
    }

    /// The commands of the program.
    fn own(&self) -> Vec<Command> {
        self.side.program.as_ref().map_or(vec![], |p| p.commands())
    }

    fn commands(&self) -> Vec<Command> {
        let is_new = |c: &Command| command::ALL.iter().all(|o| o.name != c.name);
        command::ALL.iter().copied().chain(self.own().into_iter().filter(is_new)).filter(|c| self.offers(c)).collect()
    }

    fn complete(&mut self) {
        let Some(c) = self.hints().get(self.hint).copied() else { return };
        self.write(&format!("/{}{}", c.name, if c.takes.is_empty() { "" } else { " " }));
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
        if self.open.is_none() && self.menu.take().is_some() {
            return;
        }
        if self.starting.is_some() {
            return self.stay();
        }
        if self.open.is_some() || self.busy.is_some() {
            match self.open.take() {
                // Its no must still be heard, so the stop goes with it.
                Some(Open::Asking(a)) => a.stop(self.steer.clone()),
                // The session has nothing to do with it.
                Some(Open::Picking(p)) if p.is_of_others() => {}
                // Before the question closes, or whoever asked could go on.
                open => {
                    self.steer.stop();
                    if let Some(Open::Typing(_)) = open {
                        self.hush = Some(now + QUIET);
                    }
                }
            }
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
        self.summed || self.items.iter().any(|i| matches!(i.what, What::User(_)))
    }

    pub fn quits(&self) -> bool {
        self.quits.is_some()
    }

    fn write(&mut self, text: &str) {
        self.input = field("Ask for something, or /help");
        self.input.insert_str(text);
        self.input.move_cursor(CursorMove::Bottom);
        self.input.move_cursor(CursorMove::End);
        (self.recalled, self.hint) = (0, 0);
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
        if self.starting.is_some() {
            return;
        }
        match command::read(&text, &self.own()) {
            Typed::Known(c, rest) => {
                self.top = None;
                if self.command(&c, rest) {
                    self.write("");
                }
                return;
            }
            // Enter takes the one under the cursor, and once more runs it.
            Typed::Unknown(_) if !self.hints().is_empty() => return self.complete(),
            Typed::Unknown(name) => {
                self.top = None;
                return self.note(format!("There is no command /{name}. /help shows them all."));
            }
            Typed::Message => {}
        }
        let id = self.steer.say(When::Now, &text);
        self.sent.push(text.clone());
        self.waiting.push((id, text));
        self.write("");
        self.top = None;
    }

    /// Says whether it was taken. Else what the user typed stays, so that they can change it.
    fn command(&mut self, c: &Command, rest: &str) -> bool {
        if !self.offers(c) {
            self.note(match c.needs {
                Needs::Store | Needs::Both if self.side.store.is_none() => {
                    format!("/{} needs saved sessions, and this one is not saved.", c.name)
                }
                _ => format!("This program does not offer /{}.", c.name),
            });
            return true;
        }
        if c.takes.is_empty() && !rest.is_empty() {
            self.note(format!("Nothing can follow /{}.", c.name));
            return false;
        }
        match c.name {
            "help" => self.help(),
            "quit" => self.done = true,
            "status" => self.status(),
            "copy" => self.copy(),
            "rename" => return self.rename(rest),
            "good" | "bad" => self.rate(c.name == "good", rest),
            // Also while the agent works, since that is when it matters most.
            "folders" if rest.is_empty() => self.choose_folder(),
            "folders" => return self.take_folder(rest),
            name if command::ALL.iter().all(|o| o.name != name) => self.ask_program(name, rest),
            // Those change what the agent works with.
            _ if self.busy.is_some() || !self.waiting.is_empty() => {
                self.note("The agent is at work. Esc stops it.");
                return false;
            }
            "clear" => self.wants = Some(Want::Session(None)),
            "model" if rest.is_empty() => self.ask_for_models(),
            "model" => return self.set_model(rest),
            "effort" if rest.is_empty() => self.choose_effort(),
            "effort" => return self.set_effort(rest),
            "resume" if rest.is_empty() => self.choose_session(),
            "resume" => return self.resume(rest),
            _ if !self.spoken() => self.note("Nothing was said yet."),
            "branch" => self.branch(),
            "compact" => self.wish(Wish::Compact(rest.into())),
            "continue" => self.wish(Wish::GoOn),
            "undo" => self.wish(Wish::TakeBack),
            other => unreachable!("/{other} does nothing"),
        }
        true
    }

    fn wish(&self, w: Wish) {
        let _ = self.wishes.send(w);
    }

    fn help(&mut self) {
        let offered = self.commands();
        let line = |c: &Command| format!("{:<24}{}\n", format!("/{} {}", c.name, c.takes), c.about);
        self.note(format!("{}\n{KEYS}", offered.iter().map(line).collect::<String>()));
    }

    fn status(&mut self) {
        let (size, limit) = self.tokens;
        let full = match limit {
            u64::MAX => format!("about {size} tokens"),
            _ => format!("about {size} of {limit} tokens, then it is summed up"),
        };
        let session = match &self.session {
            Some(id) => format!("{id}, saved"),
            None => "not saved".into(),
        };
        let effort = self.effort.as_deref().unwrap_or(DEFAULT);
        let project = display(&self.side.project);
        let local = match self.local.as_ref().map(|l| l.also()) {
            None => String::new(),
            Some(also) if also.is_empty() => "\nLocal only    on: only models on this computer".into(),
            Some(also) => format!("\nLocal only    on: only models on this computer and {}", also.join(", ")),
        };
        self.note(format!(
            "Model         {}\nEffort        {effort}\nProject       {project}\nSession       {session}\nConversation  {full}{local}",
            self.model
        ));
    }

    fn copy(&mut self) {
        let last = self.items.iter().rev().find_map(|i| if let What::Text(t) = &i.what { Some(t.trim().to_string()) } else { None });
        match last {
            Some(text) => {
                self.wants = Some(Want::Copy(text));
                self.note("Sent the last answer to the clipboard. A few terminals don't allow that.");
            }
            None => self.note("There is no answer yet."),
        }
    }

    fn rename(&mut self, name: &str) -> bool {
        if name.is_empty() {
            self.note("Say which name: /rename name");
            return false;
        }
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        let (Some(store), Some(id)) = (&self.side.store, &self.session) else { return true };
        match store.rename(id, Some(&name)) {
            Ok(()) => self.note(format!("This session is now called {name}.")),
            Err(e) => self.add(What::Error(format!("The session could not be renamed: {e}"))),
        }
        true
    }

    /// Also while the agent works, about the last answer that is saved.
    fn rate(&mut self, good: bool, rest: &str) {
        let (Some(store), Some(id)) = (&self.side.store, &self.session) else { return self.note("Nothing was said yet.") };
        match store.feedback_command(id, good, if good { "/good" } else { "/bad" }, rest) {
            Ok(said) => self.note(said),
            Err(why) => self.note(why),
        }
    }

    /// The service answers in its own time, and the window goes on meanwhile.
    fn ask_for_models(&mut self) {
        let Some(program) = self.side.program.clone() else { return };
        let (to, local) = (self.side.to.clone(), self.local.clone());
        self.note("Asks the service for its models.");
        tokio::spawn(async move {
            let models = match local {
                Some(l) => l.hold(program.models()).await,
                None => program.models().await,
            };
            let _ = to.send(News::Models(models));
        });
    }

    /// Has the program do one of its own commands. That can take a while too.
    fn ask_program(&mut self, name: &str, rest: &str) {
        let Some(program) = self.side.program.clone() else { return };
        let (to, name, rest) = (self.side.to.clone(), name.to_string(), rest.to_string());
        tokio::spawn(async move {
            let _ = to.send(News::Said(program.command(&name, &rest).await));
        });
    }

    fn choose_model(&mut self, found: Result<Vec<String>, String>) {
        let names = match found {
            Err(why) => return self.add(What::Error(format!("The models could not be listed: {why}\n/model name uses one anyway."))),
            Ok(names) if names.is_empty() => return self.note("The service lists no models. /model name uses one anyway."),
            // A list that comes up in the middle of typing would take the keys.
            Ok(_) if self.busy.is_some() || self.starting.is_some() || self.menu.is_some() || !self.input.is_empty() => {
                return self.note("The models are listed now. /model shows them.");
            }
            Ok(names) => names,
        };
        let row = |name: String| {
            let detail = if name == self.model { "in use" } else { "" }.into();
            Row { label: name.clone(), value: name, detail }
        };
        let rows = names.into_iter().map(row).collect();
        self.menu = Some(Menu::new(Of::Models, "Which model?", rows, Some(&self.model)));
    }

    fn choose_effort(&mut self) {
        let Some(program) = &self.side.program else { return };
        let now = self.effort.as_deref().unwrap_or(DEFAULT);
        let row = |level: &str| {
            let mut detail = if level == DEFAULT { vec!["what the service chooses"] } else { vec![] };
            detail.extend((level == now).then_some("in use"));
            Row { value: level.into(), label: level.into(), detail: detail.join(", ") }
        };
        let rows = [DEFAULT].iter().chain(program.efforts()).map(|l| row(l)).collect();
        self.menu = Some(Menu::new(Of::Efforts, "How much should the model think?", rows, Some(now)));
    }

    fn choose_session(&mut self) {
        let Some(store) = &self.side.store else { return };
        let which = Which { project: Some(self.side.project.clone()), most: SESSIONS, ..Which::default() };
        let all = match store.list(&which) {
            Ok(all) => all,
            Err(e) => return self.add(What::Error(format!("The sessions could not be listed: {e}"))),
        };
        // Those in which nothing was said have nothing to go on with.
        let others = all.into_iter().filter(|s| Some(&s.id) != self.session.as_ref() && s.messages > 0);
        let rows: Vec<_> = others.map(row_of).collect();
        if rows.is_empty() {
            return self.note("There is no other session of this project.");
        }
        self.menu = Some(Menu::new(Of::Sessions, "Which session?", rows, None));
    }

    fn choose_folder(&mut self) {
        let all = self.side.program.as_ref().and_then(|p| p.folders()).unwrap_or_default();
        if all.is_empty() {
            return self.note("It changes files without asking in the project alone.");
        }
        let row = |f: PathBuf| Row { value: display(&f), label: display(&f), detail: String::new() };
        self.menu = Some(Menu::new(Of::Folders, "Take which folder back? Esc keeps them all", all.into_iter().map(row).collect(), None));
    }

    fn take_folder(&mut self, folder: &str) -> bool {
        let Some(program) = &self.side.program else { return true };
        match program.take_back(Path::new(folder)) {
            Ok(said) => {
                self.note(said);
                true
            }
            Err(why) => {
                self.add(What::Error(why));
                false
            }
        }
    }

    fn chose(&mut self, of: Of, value: &str) {
        if of == Of::Folders {
            self.take_folder(value);
            return;
        }
        // The agent may have begun to work on news from the background meanwhile.
        if self.busy.is_some() {
            return self.note("The agent is at work. Esc stops it.");
        }
        match of {
            Of::Models => self.set_model(value),
            Of::Efforts => self.set_effort(value),
            Of::Sessions => self.resume(value),
            Of::Folders => self.take_folder(value),
        };
    }

    fn set_model(&mut self, name: &str) -> bool {
        self.change(name, self.effort.clone(), format!("The model is now {name}."))
    }

    fn set_effort(&mut self, level: &str) -> bool {
        let Some(program) = &self.side.program else { return true };
        if level != DEFAULT && !program.efforts().contains(&level) {
            self.note(format!("There is no level {level}, only: {DEFAULT}, {}.", program.efforts().join(", ")));
            return false;
        }
        let effort = Some(level.to_string()).filter(|l| l != DEFAULT);
        self.change(&self.model.clone(), effort, format!("The effort is now {level}."))
    }

    fn change(&mut self, name: &str, effort: Option<String>, said: String) -> bool {
        let Some(program) = &self.side.program else { return true };
        match program.model(name, effort.as_deref()) {
            Ok(model) => {
                (self.chosen, self.effort) = (Some(name.into()), effort);
                self.wish(Wish::Model(model, said));
                true
            }
            Err(why) => {
                self.add(What::Error(why));
                false
            }
        }
    }

    fn resume(&mut self, id: &str) -> bool {
        if self.session.as_deref() == Some(id) {
            self.note("This is that session.");
            return false;
        }
        self.wants = Some(Want::Session(Some(id.into())));
        true
    }

    fn branch(&mut self) {
        let (Some(store), Some(id)) = (&self.side.store, &self.session) else { return };
        match store.branch(id) {
            Ok(new) => self.wants = Some(Want::Session(Some(new))),
            Err(e) => self.add(What::Error(format!("The session could not be copied: {e}"))),
        }
    }
}

fn row_of(s: Session) -> Row {
    let label = s.name.or(s.first).unwrap_or_else(|| s.id.clone());
    let passed = SystemTime::now().duration_since(s.updated).unwrap_or_default().as_secs();
    let ago = match passed {
        0..60 => "just now".into(),
        60..3_600 => format!("{} min ago", passed / 60),
        3_600..86_400 => format!("{} h ago", passed / 3_600),
        _ => format!("{} d ago", passed / 86_400),
    };
    Row { value: s.id, label, detail: format!("{ago}, {} messages", s.messages) }
}
