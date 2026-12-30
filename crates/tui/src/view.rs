//! How the window looks.

use crate::app::{App, Item, State, What};
use crate::ask::{Asking, Open, Picking, Typing};
use crate::command::Command;
use crate::link::Call;
use crate::menu::Menu;
use crate::text::{clean, short, wrap};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use ratatui::Frame;
use serde_json::Value;

/// Rows of what a tool gave, unless the user wants all.
const SOME: usize = 6;
/// Even then not more than this, since each row is drawn anew when the window changes its width.
const MANY: usize = 2_000;
/// The most commands or choices that are shown at once.
const CHOICES: usize = 14;

fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

fn color(c: Color) -> Style {
    Style::new().fg(c)
}

/// Rows with a sign before the first, and the others below its text.
fn block(sign: &'static str, sign_style: Style, text: &str, style: Style, width: usize) -> Vec<Line<'static>> {
    let row = |(i, t): (usize, String)| {
        Line::from(vec![Span::styled(if i == 0 { sign } else { "  " }, sign_style), Span::styled(t, style)])
    };
    wrap(text, width.saturating_sub(2)).into_iter().enumerate().map(row).collect()
}

/// A reply, with its headings and code set apart.
fn reply(text: &str, width: usize) -> Vec<Line<'static>> {
    let (mut code, mut rows) = (false, vec![]);
    for line in clean(text).trim_matches('\n').lines() {
        let fence = line.trim_start().starts_with("```");
        let style = match () {
            () if fence => dim(),
            () if code => color(Color::Cyan),
            () if line.starts_with('#') => Style::new().add_modifier(Modifier::BOLD),
            () => Style::new(),
        };
        code ^= fence;
        rows.extend(wrap(line, width).into_iter().map(|r| Line::styled(r, style)));
    }
    rows
}

/// What a call is about: the argument that says most.
fn about(input: &Value) -> String {
    const MOST: [&str; 12] = ["command", "file_path", "notebook_path", "pattern", "url", "query", "skill", "subject", "description",
        "path", "message", "prompt"];
    let text = MOST.iter().find_map(|k| input[k].as_str()).or_else(|| input["questions"][0]["question"].as_str());
    text.map_or_else(|| if input.as_object().is_some_and(|o| o.is_empty()) { String::new() } else { input.to_string() }, String::from)
}

fn call(c: &Call, state: &State, full: bool, width: usize) -> Vec<Line<'static>> {
    let (sign, word, output) = match state {
        State::Runs => (color(Color::Yellow), "", ""),
        State::Done(t) => (color(Color::Green), "", t.as_str()),
        State::Failed(t) => (color(Color::Red), "", t.as_str()),
        State::Refused(t) => (color(Color::Red), " did not run", t.as_str()),
        State::Left => (dim(), " was stopped", ""),
    };
    let who = c.who.name.as_ref().map_or(String::new(), |n| format!("{} › ", clean(n)));
    let head = format!("{who}{}{word} ", clean(&c.tool));
    let about = clean(&about(&c.input));
    let mut rows = if full {
        block("● ", sign, &format!("{head}{about}"), Style::new(), width)
    } else {
        let room = width.saturating_sub(2 + head.chars().count());
        vec![Line::from(vec![Span::styled("● ", sign), Span::raw(head), Span::styled(short(&about, room), dim())])]
    };

    // An edit shows what it changes, and then what the tool gave.
    let mut below: Vec<(String, Style)> = vec![];
    if c.tool == "Edit" {
        for (key, sign, hue) in [("old_string", '-', Color::Red), ("new_string", '+', Color::Green)] {
            let text = clean(c.input[key].as_str().unwrap_or(""));
            below.extend(text.lines().map(|l| (format!("{sign} {l}"), color(hue))));
        }
    }
    let gave = clean(output);
    let style = if matches!(state, State::Done(_)) { dim() } else { color(Color::Red) };
    below.extend(gave.trim_end().lines().map(|l| (l.to_string(), style)));

    let most = rows.len() + if full { MANY } else { SOME };
    let all = below.len();
    for (n, (line, style)) in below.into_iter().enumerate() {
        if rows.len() >= most {
            let hint = if full { "" } else { ", Ctrl+O shows them" };
            rows.push(Line::styled(format!("  │ … {} more lines{hint}", all - n), dim()));
            break;
        }
        let parts = wrap(&line, width.saturating_sub(4));
        rows.extend(parts.into_iter().map(|t| Line::from(vec![Span::styled("  │ ", dim()), Span::styled(t, style)])));
    }
    rows
}

fn draw_item(i: &Item, full: bool, width: usize) -> Vec<Line<'static>> {
    let mut rows = match &i.what {
        What::User(t) => {
            let bold = Style::new().add_modifier(Modifier::BOLD);
            block("› ", color(Color::Cyan), &clean(t), bold, width)
        }
        What::Text(t) => reply(t, width),
        What::Call { call: c, state } => call(c, state, full, width),
        What::Note(t) => block("· ", dim(), &clean(t), dim(), width),
        What::Error(t) => block("! ", color(Color::Red), &clean(t), color(Color::Red), width),
    };
    rows.push(Line::default());
    rows
}

impl App {
    pub fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        if area.width < 10 || area.height < 5 {
            return;
        }
        let typed = wrap(&clean(&self.input.lines().join("\n")), area.width as usize - 5).len();
        self.tall = typed > 1;
        let input = (typed.min(area.height.into()) as u16).min(area.height / 3).max(1) + 2;
        let below = match &mut self.open {
            Some(Open::Asking(a)) => {
                let rows = wrap(&a.body, area.width as usize - 4).len() + if a.reason.is_some() { 2 } else { 0 };
                (rows.min(area.height.into()) as u16).saturating_add(4).min(area.height * 2 / 3)
            }
            Some(Open::Typing(t)) => {
                let rows = wrap(&t.about.body, area.width as usize - 4).len() + 2;
                (rows.min(area.height.into()) as u16).saturating_add(4).min(area.height * 2 / 3)
            }
            Some(Open::Picking(p)) => {
                let rows = picking(p, area.width as usize - 4).0.len();
                (rows.min(area.height.into()) as u16).saturating_add(4).min(area.height * 3 / 4)
            }
            None => match &self.menu {
                // The title, what is typed, and the choices.
                Some(m) => (m.matching().len().clamp(1, CHOICES) as u16 + 3).min(area.height * 2 / 3),
                None => input,
            },
        };
        let waiting = self.waiting.len().min(3) as u16;
        let hints = if self.open.is_none() && self.menu.is_none() { self.hints() } else { vec![] };
        self.hint = self.hint.min(hints.len().saturating_sub(1));
        let room = (hints.len().min(CHOICES) as u16).min(area.height / 2);
        let parts = [Constraint::Min(1), Constraint::Length(waiting), Constraint::Length(room), Constraint::Length(below), Constraint::Length(1)];
        let [talk, queue, list, below, status] = Layout::vertical(parts).areas(area);

        self.draw_talk(f, talk);
        let last = self.waiting.iter().rev().take(waiting as usize).rev();
        let last = last.map(|(_, t)| Line::styled(format!("› {}", short(&clean(t), (area.width as usize).saturating_sub(14))) + "  (waits)", dim()));
        f.render_widget(Paragraph::new(last.collect::<Vec<_>>()), queue);
        draw_hints(f, list, &hints, self.hint);
        match (&mut self.open, &mut self.menu) {
            (Some(Open::Asking(a)), _) => draw_asking(f, below, a, None),
            (Some(Open::Typing(t)), _) => draw_typing(f, below, t),
            (Some(Open::Picking(p)), _) => draw_picking(f, below, p),
            (None, Some(m)) => draw_menu(f, below, m),
            (None, None) => {
                let frame = Block::bordered().border_type(BorderType::Rounded).border_style(dim());
                f.render_widget(&frame, below);
                let inner = frame.inner(below);
                f.render_widget(&self.input, Rect { x: inner.x + 1, width: inner.width - 1, ..inner });
            }
        }
        self.draw_status(f, status);
    }

    fn draw_talk(&mut self, f: &mut Frame, area: Rect) {
        let (width, height) = (area.width as usize, area.height as usize);
        let all_new = self.width != width;
        for i in &mut self.items {
            if all_new || i.drawn.is_none() {
                i.drawn = Some(draw_item(i, self.full, width));
            }
        }
        let count = |i: &Item| i.drawn.as_ref().map_or(0, Vec::len);
        (self.width, self.height, self.rows) = (width, height, self.items.iter().map(count).sum());
        let last = self.rows.saturating_sub(height);
        // It follows again once the end is in sight.
        self.top.take_if(|t| *t >= last);
        let mut skip = self.top.unwrap_or(last);
        let mut shown = vec![];
        for rows in self.items.iter().filter_map(|i| i.drawn.as_ref()) {
            if skip >= rows.len() {
                skip -= rows.len();
                continue;
            }
            shown.extend(rows.iter().skip(skip).take(height - shown.len()).cloned());
            skip = 0;
            if shown.len() == height {
                break;
            }
        }
        f.render_widget(Paragraph::new(shown), area);
    }

    fn draw_status(&self, f: &mut Frame, area: Rect) {
        let left = match (self.busy, &self.open) {
            _ if self.quits() => "Ctrl+C again closes the window".into(),
            (_, Some(_)) => "Waits for your answer".into(),
            _ if self.starting.is_some() => "Starts the other session. Esc stays here".into(),
            (Some(since), _) => {
                let dots = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                let passed = since.elapsed();
                let dot = dots[(passed.as_millis() / 100) as usize % dots.len()];
                format!("{dot} Works, {} s. Esc stops it", passed.as_secs())
            }
            (None, None) => "Ready".into(),
        };
        let left = match self.top {
            Some(t) => format!("{left} · ↓ {} more rows", self.rows.saturating_sub(t + self.height)),
            None => left,
        };
        let (size, limit) = self.tokens;
        let mut right = format!("{} · {}", clean(&self.project), clean(&self.model));
        if let Some(e) = &self.effort {
            right += &format!(" ({e})");
        }
        if size > 0 && limit < u64::MAX {
            right += &format!(" · {}% full", (size * 100 / limit.max(1)).min(100));
        }
        let room = (area.width as usize).saturating_sub(left.chars().count() + 2);
        f.render_widget(Line::styled(left, dim()), area);
        f.render_widget(Line::styled(short(&right, room), dim()).right_aligned(), area);
    }
}

/// Which part of a list to show, so that the one under the cursor is in it.
fn part(on: usize, room: usize) -> usize {
    (on + 1).saturating_sub(room)
}

fn choice(on: bool, text: &str, more: &str, wide: usize, width: usize) -> Line<'static> {
    let style = if on { color(Color::Cyan) } else { Style::new() };
    let more = short(more, (width / 2).max(8));
    let text = short(text, wide.min(width.saturating_sub(more.chars().count() + 4)));
    let gap = " ".repeat(wide.saturating_sub(text.chars().count()) + 2);
    Line::from(vec![Span::styled(if on { "› " } else { "  " }, style), Span::styled(text, style), Span::raw(gap), Span::styled(more, dim())])
}

fn draw_hints(f: &mut Frame, area: Rect, hints: &[&Command], on: usize) {
    let (room, width) = (area.height as usize, area.width as usize);
    let rows = hints.iter().enumerate().skip(part(on, room)).take(room);
    let row = |(i, c): (usize, &&Command)| choice(i == on, format!("/{} {}", c.name, c.takes).trim_end(), c.about, 24, width);
    f.render_widget(Paragraph::new(rows.map(row).collect::<Vec<_>>()), area);
}

fn draw_menu(f: &mut Frame, area: Rect, m: &mut Menu) {
    let inside = panel(f, area, m.title, "Enter: choose   Esc: back   Type to search");
    m.page = (inside.height as usize).saturating_sub(1).max(1);
    let rows = m.matching();
    let width = inside.width as usize;
    let wide = rows.iter().map(|r| r.label.chars().count()).max().unwrap_or(0).min(width / 2);
    let shown = rows.iter().enumerate().skip(part(m.on, m.page)).take(m.page);
    let row = |(i, r): (usize, &&crate::menu::Row)| choice(i == m.on, &clean(&r.label), &clean(&r.detail), wide, width);
    let mut lines = vec![Line::styled(format!("Search: {}", short(&clean(&m.filter), width.saturating_sub(8))), dim())];
    lines.extend(shown.map(row));
    if rows.is_empty() {
        lines.push(Line::styled("  Nothing fits.", dim()));
    }
    f.render_widget(Paragraph::new(lines), inside);
}

/// The frame of a question, and the space inside.
fn panel(f: &mut Frame, area: Rect, title: &str, keys: &str) -> Rect {
    let frame = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(color(Color::Yellow))
        .title(format!(" {title} "))
        .title_bottom(format!(" {keys} "));
    let inner = frame.inner(area);
    f.render_widget(Clear, area);
    f.render_widget(frame, area);
    Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner }
}

fn draw_typing(f: &mut Frame, area: Rect, t: &mut Typing) {
    let row = match (t.about.seen, t.is_empty()) {
        (false, _) => "Read to the end first.",
        (true, _) if t.waits => "Password: press Enter to begin. You were writing a message.",
        (true, true) if t.missed => "Password: (nothing typed yet. Your first keys were not taken)",
        (true, true) => "Password: (nothing typed yet, and it is not shown)",
        (true, false) => "Password: (typed, and not shown)",
    };
    draw_asking(f, area, &mut t.about, Some(row));
}

/// `password` is the row under the question if it is about one.
fn draw_asking(f: &mut Frame, area: Rect, a: &mut Asking, password: Option<&'static str>) {
    let width = area.width as usize - 4;
    let rows = wrap(&a.body, width);
    let below = if a.reason.is_some() || password.is_some() { 2 } else { 0 };
    let height = (area.height as usize).saturating_sub(2 + below);
    if a.width != width {
        // The rows are others now, so what was seen of them has to be seen again.
        a.width = width;
        if !a.seen {
            (a.scroll, a.shown) = (0, 0);
        }
    }
    a.page = height.max(1);
    a.most = rows.len().saturating_sub(a.page);
    a.scroll = a.scroll.min(a.most);
    if a.scroll <= a.shown {
        a.shown = a.shown.max(a.scroll + height);
    }
    a.seen |= a.shown >= rows.len();
    let left = a.most - a.scroll;
    let keys = match (&a.reason, a.seen) {
        (_, false) if password.is_some() => format!("↓ {left} more rows. Read to the end to type   Esc: no password"),
        _ if password.is_some() => "Enter: give it to the program   Ctrl+U: anew   Esc: no password".into(),
        (Some(_), _) => "Enter: no, for this reason   Esc: back".into(),
        (None, true) if left > 0 => format!("y: yes   n: no   r: no, with a reason   ↓ {left} more rows"),
        (None, true) => "y: yes   n: no   r: no, with a reason".into(),
        (None, false) => format!("↓ {left} more rows. Read to the end to say yes   n: no   r: no, with a reason"),
    };
    let inside = panel(f, area, &a.title, &keys);
    let shown: Vec<_> = rows.into_iter().skip(a.scroll).take(height).map(Line::raw).collect();
    f.render_widget(Paragraph::new(shown), inside);
    if let Some(row) = password {
        f.render_widget(Paragraph::new(row), Rect { y: inside.bottom().saturating_sub(1), height: 1, ..inside });
    }
    if let Some(reason) = &a.reason {
        f.render_widget(reason, Rect { y: inside.bottom().saturating_sub(1), height: 1, ..inside });
    }
}

/// The rows of a question with options, and the first row of the one under the cursor.
fn picking(p: &Picking, width: usize) -> (Vec<Line<'static>>, usize) {
    let c = p.choice();
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut rows: Vec<_> = wrap(&clean(&c.question), width).into_iter().map(|t| Line::styled(t, bold)).collect();
    let mut at = 0;
    for (i, o) in c.options.iter().enumerate() {
        let on = p.on == i;
        if on {
            at = rows.len();
        }
        let mark = match (c.multi_select, p.marked[i]) {
            (true, true) => "[x] ",
            (true, false) => "[ ] ",
            _ => "",
        };
        let style = if on { color(Color::Cyan) } else { Style::new() };
        let sign = if on { "› " } else { "  " };
        rows.extend(block(sign, style, &format!("{}. {mark}{}", i + 1, clean(&o.label)), style, width));
        let more = [Some(&o.description), o.preview.as_ref().filter(|_| on)];
        for text in more.into_iter().flatten().filter(|t| !t.trim().is_empty()) {
            let rest = wrap(&clean(text), width.saturating_sub(5));
            rows.extend(rest.into_iter().map(|t| Line::styled(format!("     {t}"), dim())));
        }
    }
    if p.on == c.options.len() {
        at = rows.len();
    }
    (rows, at)
}

fn draw_picking(f: &mut Frame, area: Rect, p: &mut Picking) {
    let title = match p.choices.len() {
        1 => "A question".into(),
        n => format!("Question {} of {n}", p.at + 1),
    };
    let esc = if p.may_skip() { "skip" } else { "stop" };
    let keys = if p.choice().multi_select { "Space: mark   Enter: done   Esc: " } else { "Enter: choose   Esc: " };
    let (rows, at) = picking(p, area.width as usize - 4);
    let height = (area.height as usize).saturating_sub(3).max(1);
    let skip = (at + 3).saturating_sub(height).min(rows.len().saturating_sub(height));
    (p.page, p.up) = (height, p.up.min(skip));
    let skip = skip - p.up;
    let more = if skip > 0 { format!("   PgUp: {skip} rows above") } else { String::new() };
    let inside = panel(f, area, &title, &format!("{keys}{esc}{more}"));
    f.render_widget(Paragraph::new(rows.into_iter().skip(skip).take(height).collect::<Vec<_>>()), inside);
    let own = Rect { y: inside.bottom().saturating_sub(1), height: 1, ..inside };
    if p.on == p.choice().options.len() {
        f.render_widget(Line::styled("› ", color(Color::Cyan)), own);
        f.render_widget(&p.own, Rect { x: own.x + 2, width: own.width.saturating_sub(2), ..own });
    } else {
        let typed = p.own.lines().join(" ");
        let text = if typed.is_empty() { "In your own words".into() } else { typed };
        f.render_widget(Line::styled(format!("  {}. {}", p.choice().options.len() + 1, short(&text, 60)), dim()), own);
    }
}
