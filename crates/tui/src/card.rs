//! A question of the server. It takes the place of the composer until it is answered.

use std::time::{Duration, Instant};

use acp_cli_core::credentials::Secret;
use acp_cli_core::model::{Answer, ChoiceKind, Field, FieldKind, FieldValue, Question, QuestionId, TextFormat};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::composer::{Composer, is_newline};
use crate::item::shorten;
use crate::rows::{Row, wrap};
use crate::theme::Theme;

/// Keys are ignored for this long, because they were meant for the composer.
const GUARD: Duration = Duration::from_millis(400);
/// Rows of a text that is being written.
const INPUT: u16 = 6;

/// What the user said about one field.
#[derive(Debug, Clone, Default)]
struct Reply {
    /// The options that are chosen.
    chosen: Vec<String>,
    /// An answer in the user's own words. The text of a text field, too.
    text: Option<String>,
}

/// What a line that can be chosen does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Act {
    /// Answer with this choice.
    Choice(String),
    /// This is the value of the field.
    One(String),
    /// This is or is not among the values of the field.
    Toggle(String),
    /// Write something else.
    Write,
    /// Go to the next field.
    Continue,
}

struct Entry {
    label: String,
    detail: Option<String>,
    act: Act,
    /// It rejects something.
    bad: bool,
}

pub struct Card {
    id: QuestionId,
    since: Instant,
    selected: usize,
    /// First visible row of the detail.
    scroll: usize,
    /// Rows of the detail below the visible ones.
    hidden: usize,
    /// Where the entries are on the screen.
    places: Vec<(u16, u16)>,
    /// The field that is asked for.
    at: usize,
    replies: Vec<Reply>,
    /// The text is being written.
    input: Option<Composer>,
    problem: Option<String>,
}

impl Card {
    #[must_use]
    pub fn new(question: &Question, now: Instant) -> Self {
        let mut card = Self {
            id: question.id.clone(),
            since: now,
            selected: 0,
            scroll: 0,
            hidden: 0,
            places: Vec::new(),
            at: 0,
            replies: question.fields.iter().map(reply).collect(),
            input: None,
            problem: None,
        };
        card.enter(question);
        card
    }

    #[must_use]
    pub fn id(&self) -> &QuestionId {
        &self.id
    }

    /// Show the field that is asked for now.
    fn enter(&mut self, question: &Question) {
        (self.scroll, self.selected, self.input, self.problem) = (0, 0, None, None);
        let (Some(field), Some(reply)) = (question.fields.get(self.at), self.replies.get(self.at)) else { return };
        match &field.kind {
            FieldKind::Text { format, .. } => self.write(*format == TextFormat::Secret),
            FieldKind::One { .. } | FieldKind::Many { .. } => {
                let is_it = |e: &Entry| match &e.act {
                    Act::One(id) => reply.chosen.contains(id),
                    Act::Write => reply.text.is_some() && reply.chosen.is_empty(),
                    _ => false,
                };
                self.selected = self.entries(question).iter().position(is_it).unwrap_or(0);
            }
        }
    }

    fn write(&mut self, secret: bool) {
        let mut input = if secret { Composer::secret() } else { Composer::default() };
        input.set(self.replies.get(self.at).and_then(|r| r.text.as_deref()).unwrap_or_default());
        self.input = Some(input);
    }

    fn entries(&self, question: &Question) -> Vec<Entry> {
        let Some((field, reply)) = question.fields.get(self.at).zip(self.replies.get(self.at)) else {
            let bad = |k| matches!(k, ChoiceKind::Reject | ChoiceKind::RejectAlways);
            let entry = |c: &acp_cli_core::model::Choice| Entry {
                label: c.label.clone(),
                detail: None,
                act: Act::Choice(c.id.clone()),
                bad: bad(c.kind),
            };
            return question.choices.iter().map(entry).collect();
        };
        let entry = |label: String, act| Entry { label, detail: None, act, bad: false };
        let (options, many) = match &field.kind {
            FieldKind::Text { .. } => return Vec::new(),
            FieldKind::One { options, .. } => (options, false),
            FieldKind::Many { options, .. } => (options, true),
        };
        let mark = |on: bool| if many { ["[ ] ", "[x] "][usize::from(on)] } else { "" };
        let mut entries: Vec<_> = options
            .iter()
            .map(|o| {
                let act = if many { Act::Toggle(o.id.clone()) } else { Act::One(o.id.clone()) };
                let label = format!("{}{}", mark(reply.chosen.contains(&o.id)), o.label);
                Entry { detail: o.detail.clone(), ..entry(label, act) }
            })
            .collect();
        if field.other.is_some() {
            let label = match &reply.text {
                Some(text) => format!("{}Other: {}", mark(true), text.split_whitespace().collect::<Vec<_>>().join(" ")),
                None => format!("{}Other …", mark(false)),
            };
            entries.push(entry(label, Act::Write));
        }
        if many {
            entries.push(entry("Continue".into(), Act::Continue));
        } else if !field.required {
            entries.push(entry("No answer".into(), Act::Continue));
        }
        entries
    }

    /// Returns the answer when it is complete.
    pub fn key(&mut self, key: KeyEvent, question: &Question, now: Instant) -> Option<Answer> {
        if now.saturating_duration_since(self.since) < GUARD {
            return None;
        }
        let control = key.modifiers == KeyModifiers::CONTROL;
        // A permission has a choice for that. Here it is the difference between "no" and "stop".
        if control && key.code == KeyCode::Char('x') && can_decline(question) {
            return Some(Answer::Declined);
        }
        if key.code == KeyCode::BackTab && self.at > 0 {
            self.keep_text();
            self.at -= 1;
            self.enter(question);
            return None;
        }
        let is_choice = self.is_choice(question);
        if let Some(input) = &mut self.input {
            match key.code {
                KeyCode::Esc if is_choice => self.input = None,
                KeyCode::Esc => return Some(Answer::Cancelled),
                _ if is_newline(key) => input.newline(),
                KeyCode::Enter | KeyCode::Tab => return self.written(question),
                _ => drop(input.key(key)),
            }
            self.problem = None;
            return None;
        }
        let entries = self.entries(question);
        let count = entries.len();
        let at = match key.code {
            KeyCode::Esc => return Some(Answer::Cancelled),
            KeyCode::Up | KeyCode::BackTab if count > 0 => {
                self.selected = (self.selected + count - 1) % count;
                return None;
            }
            KeyCode::Down | KeyCode::Tab if count > 0 => {
                self.selected = (self.selected + 1) % count;
                return None;
            }
            KeyCode::PageDown => {
                self.scroll += self.hidden.min(5);
                return None;
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(5);
                return None;
            }
            KeyCode::Enter => self.selected,
            KeyCode::Char(' ') if matches!(entries.get(self.selected), Some(Entry { act: Act::Toggle(_), .. })) => {
                self.selected
            }
            KeyCode::Char(c @ '1'..='9') if key.modifiers.is_empty() => usize::from(c as u8 - b'1'),
            _ => return None,
        };
        self.choose(at, entries, question)
    }

    pub fn click(&mut self, row: u16, question: &Question, now: Instant) -> Option<Answer> {
        if now.saturating_duration_since(self.since) < GUARD || self.input.is_some() {
            return None;
        }
        let at = self.places.iter().position(|(from, to)| (*from..*to).contains(&row))?;
        self.choose(at, self.entries(question), question)
    }

    pub fn paste(&mut self, text: &str, theme: &Theme) {
        if let Some(input) = &mut self.input {
            input.paste(text, theme);
        }
    }

    fn choose(&mut self, at: usize, entries: Vec<Entry>, question: &Question) -> Option<Answer> {
        let act = entries.into_iter().nth(at)?.act;
        self.selected = at;
        self.problem = None;
        let is_many = question.fields.get(self.at).is_some_and(|f| matches!(f.kind, FieldKind::Many { .. }));
        match act {
            Act::Choice(id) => return Some(Answer::Choice(id)),
            Act::Write => self.write(false),
            Act::One(id) => {
                self.replies[self.at] = Reply { chosen: vec![id], text: None };
                return self.next(question);
            }
            Act::Toggle(id) => {
                let chosen = &mut self.replies[self.at].chosen;
                match chosen.iter().position(|c| *c == id) {
                    Some(at) => drop(chosen.remove(at)),
                    None => chosen.push(id),
                }
            }
            Act::Continue => {
                if !is_many {
                    self.replies[self.at] = Reply::default();
                }
                return self.next(question);
            }
        }
        None
    }

    /// The text belongs to a field with options.
    fn is_choice(&self, question: &Question) -> bool {
        question.fields.get(self.at).is_some_and(|f| !matches!(f.kind, FieldKind::Text { .. }))
    }

    fn keep_text(&mut self) {
        if let (Some(input), Some(reply)) = (&self.input, self.replies.get_mut(self.at)) {
            reply.text = Some(input.text().trim().to_owned()).filter(|t| !t.is_empty());
        }
    }

    /// The user is done with writing.
    fn written(&mut self, question: &Question) -> Option<Answer> {
        self.keep_text();
        let field = question.fields.get(self.at)?;
        if matches!(field.kind, FieldKind::Many { .. }) {
            self.input = None;
            return None;
        }
        if self.is_choice(question) {
            let reply = &mut self.replies[self.at];
            if reply.text.is_none() {
                self.input = None;
                return None;
            }
            reply.chosen.clear();
            return self.next(question);
        }
        if let (Some(text), FieldKind::Text { format, .. }) = (&self.replies[self.at].text, &field.kind)
            && let Some(problem) = problem(text, *format)
        {
            self.problem = Some(problem);
            return None;
        }
        self.next(question)
    }

    fn next(&mut self, question: &Question) -> Option<Answer> {
        let (field, reply) = question.fields.get(self.at).zip(self.replies.get(self.at))?;
        let count = reply.chosen.len() + usize::from(reply.text.is_some());
        self.problem = match &field.kind {
            _ if field.required && count == 0 => Some("This needs an answer".into()),
            // Without any answer the field is left out, and then the numbers do not count.
            FieldKind::Many { least, .. } if count > 0 && count < *least => Some(format!("Choose at least {least}")),
            FieldKind::Many { most: Some(most), .. } if count > *most => Some(format!("Choose at most {most}")),
            _ => None,
        };
        if self.problem.is_some() {
            return None;
        }
        self.at += 1;
        if self.at < question.fields.len() {
            self.enter(question);
            return None;
        }
        let mut values = Vec::new();
        for (field, reply) in question.fields.iter().zip(&self.replies) {
            let chosen = reply.chosen.clone();
            match &field.kind {
                FieldKind::Many { .. } if !chosen.is_empty() => {
                    values.push((field.id.clone(), FieldValue::Many(chosen)));
                }
                FieldKind::One { .. } => {
                    values.extend(chosen.into_iter().map(|id| (field.id.clone(), FieldValue::One(id))));
                }
                _ => {}
            }
            let place =
                if matches!(field.kind, FieldKind::Text { .. }) { Some(&field.id) } else { field.other.as_ref() };
            values.extend(place.zip(reply.text.clone()).map(|(id, text)| (id.clone(), FieldValue::Text(text))));
        }
        Some(Answer::Form(values))
    }

    // Drawing.

    /// What is asked for: the detail of the question, and that of the field.
    fn detail(&self, question: &Question, width: u16) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut put = |text: &str, style: Style| {
            for line in text.trim_end().split('\n') {
                wrap(&Line::styled(line.to_owned(), style), &[], usize::from(width.saturating_sub(4)), &mut rows);
            }
        };
        question.detail.iter().for_each(|d| put(d, Style::new()));
        if let Some(field) = question.fields.get(self.at) {
            let number = match question.fields.len() {
                1 => String::new(),
                count => format!("{} of {count}  ", self.at + 1),
            };
            let optional = if field.required { "" } else { "  (optional)" };
            // Some agents ask the same thing twice.
            if field.label != question.title || !number.is_empty() {
                put(&format!("{number}{}{optional}", field.label), Style::new().add_modifier(Modifier::BOLD));
            }
            field.detail.iter().filter(|d| **d != field.label).for_each(|d| put(d, Style::new()));
        }
        rows
    }

    fn labels(entries: &[Entry], width: u16, theme: &Theme) -> Vec<Vec<Row>> {
        let label = |e: &Entry| {
            let mut line = Line::raw(e.label.clone());
            if let Some(detail) = &e.detail {
                line.push_span(Span::styled(format!("  {detail}"), theme.dim));
            }
            let mut rows = Vec::new();
            wrap(&line, &[], usize::from(width.saturating_sub(7)), &mut rows);
            rows
        };
        entries.iter().map(label).collect()
    }

    /// Rows it wants.
    #[must_use]
    pub fn height(&self, question: &Question, width: u16, theme: &Theme) -> u16 {
        let detail = self.detail(question, width).len();
        let body = match &self.input {
            Some(input) => usize::from(input.height(width.saturating_sub(2)).min(INPUT)),
            None => Self::labels(&self.entries(question), width, theme).iter().map(Vec::len).sum::<usize>(),
        };
        u16::try_from(1 + detail + usize::from(detail > 0) + body + 1).unwrap_or(u16::MAX)
    }

    /// Draw it and return the place of the cursor, if there is one.
    pub fn draw(
        &mut self,
        question: &Question,
        from: Option<&str>,
        area: Rect,
        buf: &mut Buffer,
        theme: &Theme,
    ) -> Option<(u16, u16)> {
        let mut title = vec![Span::styled("? ", theme.warning.add_modifier(Modifier::BOLD))];
        title.push(Span::styled(question.title.clone(), Style::new().add_modifier(Modifier::BOLD)));
        if let Some(from) = from {
            title.push(Span::styled(format!("  from {from}"), theme.dim));
        }
        let detail = self.detail(question, area.width);
        let entries = if self.input.is_some() { Vec::new() } else { self.entries(question) };
        let labels = Self::labels(&entries, area.width, theme);
        let (mut y, bottom) = (area.y, area.bottom());
        let mut put = |y: &mut u16, line: &Line, fill: Style| {
            if *y < bottom {
                buf.set_style(Rect { y: *y, height: 1, ..area }, fill);
                buf.set_line(area.x, *y, line, area.width);
                *y += 1;
            }
        };
        put(&mut y, &Line::from(title), Style::new());

        // The choices and the hint always stay visible; the detail scrolls.
        let input = self.input.as_ref().map_or(0, |i| i.height(area.width.saturating_sub(2)).min(INPUT));
        let body = usize::from(input) + labels.iter().map(Vec::len).sum::<usize>();
        let needed = body + 1 + usize::from(!detail.is_empty());
        let room = usize::from(bottom.saturating_sub(y)).saturating_sub(needed).max(1);
        let most = detail.len().saturating_sub(room);
        self.scroll = self.scroll.min(most);
        self.hidden = most - self.scroll;
        for row in detail.iter().skip(self.scroll).take(room) {
            let mut row = row.clone();
            row.prefix(Span::styled("  │ ", theme.dim));
            put(&mut y, &row.line, Style::new());
        }
        if !detail.is_empty() {
            let more = if self.hidden > 0 { format!("  … {} more rows, PgDn", self.hidden) } else { String::new() };
            put(&mut y, &Line::styled(more, theme.warning), Style::new());
        }
        self.places.clear();
        for (n, (rows, entry)) in labels.into_iter().zip(&entries).enumerate() {
            let selected = n == self.selected;
            let style = match selected {
                true if entry.bad => theme.bad,
                true => theme.accent,
                false => Style::new(),
            };
            let from = y;
            for (at, mut row) in rows.into_iter().enumerate() {
                let mark = match (at, n) {
                    (0, 0..9) => format!("{} {}. ", if selected { "›" } else { " " }, n + 1),
                    (0, _) => format!("{}    ", if selected { "›" } else { " " }),
                    _ => "     ".to_owned(),
                };
                row.prefix(Span::raw(mark));
                put(&mut y, &row.line.style(style), if selected { theme.user } else { Style::new() });
            }
            self.places.push((from, y));
        }
        let place = Rect { x: area.x + 2, y, width: area.width.saturating_sub(2), height: input.min(bottom - y) };
        y += place.height;
        let hint = match &self.problem {
            Some(problem) => Line::styled(format!("  {problem}"), theme.bad),
            None => Line::styled(self.hint(question), theme.dim),
        };
        let mut hint = hint;
        shorten(&mut hint, usize::from(area.width));
        put(&mut y, &hint, Style::new());
        self.input.as_mut().filter(|_| place.height > 0)?.draw(place, buf, theme, "")
    }

    fn hint(&self, question: &Question) -> String {
        let mut parts = Vec::new();
        parts.push(match (&self.input, question.fields.get(self.at).map(|f| &f.kind)) {
            (Some(_), _) => "Enter to continue",
            (None, Some(FieldKind::Many { .. })) => "1–9 or Enter to mark, then Continue",
            _ => "1–9 or Enter to choose",
        });
        if self.at > 0 {
            parts.push("Shift+Tab back");
        }
        if can_decline(question) {
            parts.push("Ctrl+X decline");
        }
        parts.push(if self.input.is_some() && self.is_choice(question) { "Esc back" } else { "Esc to stop" });
        format!("  {}", parts.join(" · "))
    }
}

fn can_decline(question: &Question) -> bool {
    !question.fields.is_empty() || question.link.is_some()
}

/// What the server suggests.
fn reply(field: &Field) -> Reply {
    match &field.kind {
        FieldKind::Text { default, .. } => {
            Reply { text: Some(default.clone()).filter(|d| !d.is_empty()), ..Reply::default() }
        }
        FieldKind::One { default, .. } => Reply { chosen: default.iter().cloned().collect(), text: None },
        FieldKind::Many { default, .. } => Reply { chosen: default.clone(), text: None },
    }
}

/// Why a text cannot be the value of a field.
fn problem(text: &str, format: TextFormat) -> Option<String> {
    let count = text.chars().count();
    match format {
        TextFormat::Any { least, .. } if count < least => Some(format!("Write at least {least} characters")),
        TextFormat::Any { most: Some(most), .. } if count > most => Some(format!("Write at most {most} characters")),
        TextFormat::Any { .. } => None,
        TextFormat::Secret => Secret::new(text).err(),
        TextFormat::Number => {
            (!text.parse::<f64>().is_ok_and(f64::is_finite)).then(|| "This has to be a number".to_owned())
        }
        TextFormat::Integer { least, most } => match text.parse::<i64>() {
            Err(_) => Some("This has to be a whole number".into()),
            Ok(n) if least.is_some_and(|l| n < l) => least.map(|l| format!("The least is {l}")),
            Ok(n) if most.is_some_and(|m| n > m) => most.map(|m| format!("The most is {m}")),
            Ok(_) => None,
        },
    }
}
