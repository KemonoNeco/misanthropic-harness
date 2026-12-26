//! A list to choose from, for commands. Typing makes it shorter.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Of {
    Models,
    Efforts,
    Sessions,
    /// Those that were granted, to take one back.
    Folders,
}

pub struct Row {
    /// What is chosen with it.
    pub value: String,
    pub label: String,
    pub detail: String,
}

pub struct Menu {
    pub of: Of,
    pub title: &'static str,
    rows: Vec<Row>,
    /// The one under the cursor, of those that match.
    pub on: usize,
    pub filter: String,
    /// How many fit. The view fills this in.
    pub page: usize,
}

pub enum Then {
    Stays,
    Closes,
    Chose(String),
}

impl Menu {
    pub fn new(of: Of, title: &'static str, rows: Vec<Row>, now: Option<&str>) -> Menu {
        let on = rows.iter().position(|r| Some(r.value.as_str()) == now).unwrap_or(0);
        Menu { of, title, rows, on, filter: String::new(), page: 1 }
    }

    pub fn matching(&self) -> Vec<&Row> {
        let words: Vec<_> = self.filter.to_lowercase().split_whitespace().map(String::from).collect();
        let fits = |r: &&Row| {
            let text = format!("{} {} {}", r.label, r.detail, r.value).to_lowercase();
            words.iter().all(|w| text.contains(w))
        };
        self.rows.iter().filter(fits).collect()
    }

    pub fn write(&mut self, text: &str) {
        self.filter.extend(text.chars().filter(|c| !c.is_control()));
        self.on = 0;
    }

    pub fn press(&mut self, key: KeyEvent) -> Then {
        let last = self.matching().len().saturating_sub(1);
        match key.code {
            KeyCode::Esc => return Then::Closes,
            KeyCode::Enter => {
                if let Some(r) = self.matching().get(self.on) {
                    return Then::Chose(r.value.clone());
                }
            }
            KeyCode::Up => self.on = self.on.saturating_sub(1),
            KeyCode::Down => self.on = (self.on + 1).min(last),
            KeyCode::PageUp => self.on = self.on.saturating_sub(self.page),
            KeyCode::PageDown => self.on = (self.on + self.page).min(last),
            KeyCode::Backspace => {
                self.filter.pop();
                self.on = 0;
            }
            // AltGr counts as both.
            KeyCode::Char(c) if (key.modifiers - KeyModifiers::SHIFT).is_empty() || key.modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                self.write(c.encode_utf8(&mut [0; 4]))
            }
            _ => {}
        }
        Then::Stays
    }
}
