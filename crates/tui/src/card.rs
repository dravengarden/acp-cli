//! A question of the server. It takes the place of the composer until it is answered.

use std::time::{Duration, Instant};

use acp_cli_core::model::{Answer, ChoiceKind, Question, QuestionId};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::rows::{Row, wrap};
use crate::theme::Theme;

/// Keys are ignored for this long, because they were meant for the composer.
const GUARD: Duration = Duration::from_millis(400);

pub struct Card {
    id: QuestionId,
    since: Instant,
    selected: usize,
    /// First visible row of the detail.
    scroll: usize,
    /// Whether all of the detail has been on the screen.
    hidden: usize,
    /// Where the choices are on the screen.
    choices: Vec<(u16, u16)>,
}

impl Card {
    #[must_use]
    pub fn new(question: &Question, now: Instant) -> Self {
        Self { id: question.id.clone(), since: now, selected: 0, scroll: 0, hidden: 0, choices: Vec::new() }
    }

    #[must_use]
    pub fn id(&self) -> &QuestionId {
        &self.id
    }

    pub fn key(&mut self, key: KeyEvent, question: &Question, now: Instant) -> Option<Answer> {
        if now.saturating_duration_since(self.since) < GUARD {
            return None;
        }
        let count = question.choices.len();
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
            KeyCode::Char(c @ '1'..='9') if key.modifiers.is_empty() => usize::from(c as u8 - b'1'),
            _ => return None,
        };
        question.choices.get(at).map(|c| Answer::Choice(c.id.clone()))
    }

    pub fn click(&self, row: u16, question: &Question, now: Instant) -> Option<Answer> {
        if now.saturating_duration_since(self.since) < GUARD {
            return None;
        }
        let at = self.choices.iter().position(|(from, to)| (*from..*to).contains(&row))?;
        question.choices.get(at).map(|c| Answer::Choice(c.id.clone()))
    }

    fn detail(question: &Question, width: u16) -> Vec<Row> {
        let mut rows = Vec::new();
        for line in question.detail.iter().flat_map(|d| d.trim_end().split('\n')) {
            wrap(&Line::raw(line.to_owned()), &[], usize::from(width.saturating_sub(4)), &mut rows);
        }
        rows
    }

    fn labels(question: &Question, width: u16) -> Vec<Vec<Row>> {
        let label = |c: &acp_cli_core::model::Choice| {
            let mut rows = Vec::new();
            wrap(&Line::raw(c.label.clone()), &[], usize::from(width.saturating_sub(7)), &mut rows);
            rows
        };
        question.choices.iter().map(label).collect()
    }

    /// Rows it wants.
    #[must_use]
    pub fn height(question: &Question, width: u16) -> u16 {
        let detail = Self::detail(question, width).len();
        let choices = Self::labels(question, width).iter().map(Vec::len).sum::<usize>();
        let rows = 1 + detail + usize::from(detail > 0) + choices + 1;
        u16::try_from(rows).unwrap_or(u16::MAX)
    }

    pub fn draw(&mut self, question: &Question, from: Option<&str>, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let width = usize::from(area.width);
        let mut title = vec![Span::styled("? ", theme.warning.add_modifier(Modifier::BOLD))];
        title.push(Span::styled(question.title.clone(), Style::new().add_modifier(Modifier::BOLD)));
        if let Some(from) = from {
            title.push(Span::styled(format!("  from {from}"), theme.dim));
        }
        let detail = Self::detail(question, area.width);
        let labels = Self::labels(question, area.width);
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
        let needed = labels.iter().map(Vec::len).sum::<usize>() + 1 + usize::from(!detail.is_empty());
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
        self.choices.clear();
        for (n, (rows, choice)) in labels.into_iter().zip(&question.choices).enumerate() {
            let selected = n == self.selected;
            let style = match choice.kind {
                ChoiceKind::Reject | ChoiceKind::RejectAlways if selected => theme.bad,
                _ if selected => theme.accent,
                _ => Style::new(),
            };
            let from = y;
            for (at, mut row) in rows.into_iter().enumerate() {
                let mark = if at > 0 {
                    "     ".to_owned()
                } else {
                    format!("{} {}. ", if selected { "›" } else { " " }, n + 1)
                };
                row.prefix(Span::raw(mark));
                put(&mut y, &row.line.style(style), if selected { theme.user } else { Style::new() });
            }
            self.choices.push((from, y));
        }
        let mut hint = Line::styled("  1–9 or Enter to choose · Esc to stop", theme.dim);
        crate::item::shorten(&mut hint, width);
        put(&mut y, &hint, Style::new());
    }
}
