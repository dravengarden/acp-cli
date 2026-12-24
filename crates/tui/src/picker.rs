//! A list to choose from, narrowed by typing.

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Widget};

use crate::item::shorten;
use crate::theme::Theme;

const ROWS: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    pub label: String,
    pub detail: String,
    /// What choosing it means.
    pub value: String,
}

#[derive(Debug, Default)]
pub struct Picker {
    entries: Vec<Entry>,
    /// Indexes of the entries that match, best first.
    found: Vec<usize>,
    selected: usize,
    /// The last places of the entries on the screen.
    area: Rect,
    first: usize,
}

impl Picker {
    #[must_use]
    pub fn new(entries: Vec<Entry>, query: &str) -> Self {
        let mut picker = Self { entries, ..Self::default() };
        picker.search(query);
        picker
    }

    pub fn search(&mut self, query: &str) {
        let mut found: Vec<_> =
            self.entries.iter().enumerate().filter_map(|(at, e)| Some((score(query, &e.label)?, at))).collect();
        // Without a query every entry is as good as another, and the order means something.
        if !query.trim().is_empty() {
            found.sort_by_key(|(score, at)| (std::cmp::Reverse(*score), *at));
        }
        self.found = found.into_iter().map(|(_, at)| at).collect();
        self.selected = 0;
    }

    pub fn select(&mut self, value: &str) {
        self.selected = self.found.iter().position(|at| self.entries[*at].value == value).unwrap_or_default();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.found.is_empty()
    }

    pub fn step(&mut self, down: bool) {
        let count = self.found.len().max(1);
        self.selected = (self.selected + if down { 1 } else { count - 1 }) % count;
    }

    #[must_use]
    pub fn current(&self) -> Option<&Entry> {
        self.found.get(self.selected).map(|at| &self.entries[*at])
    }

    /// Select what is at a place on the screen.
    pub fn click(&mut self, column: u16, row: u16) -> bool {
        let at = self.first + usize::from(row.saturating_sub(self.area.y));
        let hit = self.area.contains((column, row).into()) && at < self.found.len();
        if hit {
            self.selected = at;
        }
        hit
    }

    /// Draw it so that it ends at the bottom of the area.
    pub fn draw(&mut self, title: &str, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let rows = self.found.len().clamp(1, ROWS).min(usize::from(area.height.saturating_sub(1)));
        let Ok(height) = u16::try_from(rows + 1) else { return };
        if rows == 0 {
            return;
        }
        let area = Rect { y: area.bottom() - height, height, ..area };
        Clear.render(area, buf);
        let count = if self.found.len() > rows {
            format!("  {}/{}", self.selected + 1, self.found.len())
        } else {
            String::new()
        };
        let rule = "─".repeat(usize::from(area.width));
        buf.set_string(area.x, area.y, rule, theme.dim);
        buf.set_stringn(
            area.x + 2,
            area.y,
            format!(" {title}{count} "),
            usize::from(area.width.saturating_sub(4)),
            theme.accent,
        );

        self.area = Rect { y: area.y + 1, height: height - 1, ..area };
        self.first = window(self.selected, self.first, rows).start;
        if self.found.is_empty() {
            buf.set_string(area.x + 2, area.y + 1, "Nothing found", theme.dim);
        }
        let shown = &self.found[self.first.min(self.found.len())..];
        let label =
            shown.iter().take(rows).map(|at| Line::raw(&*self.entries[*at].label).width()).max().unwrap_or(0).min(48);
        for (n, (at, y)) in shown.iter().zip(self.area.y..self.area.bottom()).enumerate() {
            let entry = &self.entries[*at];
            let selected = self.first + n == self.selected;
            let style = if selected { theme.accent } else { ratatui::style::Style::new() };
            let mut line =
                Line::from(vec![Span::raw(if selected { "› " } else { "  " }), Span::raw(entry.label.clone())])
                    .style(style);
            if !entry.detail.is_empty() {
                let pad = (label + 4).saturating_sub(line.width()).max(2);
                line.push_span(Span::raw(" ".repeat(pad)));
                line.push_span(Span::styled(entry.detail.clone(), theme.dim));
            }
            shorten(&mut line, usize::from(area.width));
            if selected {
                buf.set_style(Rect { y, height: 1, ..area }, theme.user);
            }
            buf.set_line(area.x, y, &line, area.width);
        }
    }
}

/// The part of a list that shows the selected entry and moves as little as possible.
fn window(selected: usize, first: usize, rows: usize) -> Range<usize> {
    let first = first.min(selected).max((selected + 1).saturating_sub(rows));
    first..first + rows
}

/// How well a text matches the characters of a query in order. `None` if it does not.
fn score(query: &str, text: &str) -> Option<i64> {
    let mut wanted = query.chars().flat_map(char::to_lowercase).filter(|c| !c.is_whitespace()).peekable();
    let (mut score, mut before, mut run) = (0_i64, '/', 0_i64);
    let mut last_segment = 0;
    for (at, c) in text.chars().enumerate() {
        let Some(want) = wanted.peek() else { break };
        if c.to_lowercase().next() == Some(*want) {
            wanted.next();
            run += 1;
            let starts = !before.is_alphanumeric() || (before.is_lowercase() && c.is_uppercase());
            score += run * 4 + if starts { 10 } else { 0 };
        } else {
            run = 0;
        }
        if c == '/' {
            last_segment = at;
        }
        before = c;
    }
    let length = i64::try_from(text.chars().count()).unwrap_or(i64::MAX / 2);
    // A match in the file name beats one in a directory.
    let name = text.chars().skip(last_segment).collect::<String>().to_lowercase();
    let in_name = !query.is_empty() && name.contains(&query.to_lowercase());
    wanted.peek().is_none().then_some(score * 8 - length + if in_name { 200 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(query: &str, labels: &[&str]) -> Vec<String> {
        let entries = labels.iter().map(|l| Entry { label: (*l).into(), ..Entry::default() }).collect();
        let picker = Picker::new(entries, query);
        picker.found.iter().map(|at| picker.entries[*at].label.clone()).collect()
    }

    #[test]
    fn better_matches_come_first() {
        let files = ["crates/state/tests/main.rs", "src/state.rs", "docs/estate.md", "Cargo.toml"];
        assert_eq!(found("state", &files)[0], "src/state.rs");
        assert_eq!(found("ct", &files)[0], "Cargo.toml");
        assert!(found("xyz", &files).is_empty());
    }

    #[test]
    fn without_a_query_the_order_stays() {
        assert_eq!(found("", &["long one", "a", "c"]), ["long one", "a", "c"]);
    }
}
