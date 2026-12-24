//! One entry of the transcript on the whole screen, without the limits it has among the others.

use std::ops::Range;
use std::time::{Duration, Instant};

use acp_cli_core::model::{Item, ToolContent};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Widget};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::item::{Look, Rendered, shorten};
use crate::rows::Row;
use crate::view::Content;

/// An entry that grows is rendered again after this time. It may be long.
const AGAIN: Duration = Duration::from_millis(250);

/// The parts of a match, one for each row it is in.
type Hit = Vec<(usize, Range<usize>)>;

pub struct Viewer {
    at: usize,
    rendered: Rendered,
    /// What the rows were made of.
    made: Option<(usize, u64, u16)>,
    since: Instant,
    /// The entry has changed since.
    stale: bool,
    top: usize,
    height: usize,
    query: String,
    /// The user writes the query.
    typing: bool,
    hits: Vec<Hit>,
    hit: usize,
    /// Show the first match of the entry when it is rendered, or the last one.
    arrive: Option<bool>,
}

/// What a key led to.
pub enum Did {
    Nothing,
    Close,
    Copy(String),
}

impl Viewer {
    #[must_use]
    pub fn new(at: usize, now: Instant) -> Self {
        Self {
            at,
            rendered: Rendered::default(),
            made: None,
            since: now,
            stale: false,
            top: 0,
            height: 1,
            query: String::new(),
            typing: false,
            hits: Vec::new(),
            hit: 0,
            arrive: None,
        }
    }

    /// When it has to be drawn again.
    #[must_use]
    pub fn wake(&self) -> Option<Instant> {
        self.stale.then(|| self.since + AGAIN)
    }

    pub fn key(&mut self, key: KeyEvent, content: Content) -> Did {
        let control = key.modifiers == KeyModifiers::CONTROL;
        if self.typing {
            match key.code {
                KeyCode::Esc => (self.typing, self.query) = (false, String::new()),
                KeyCode::Char('c') if control => (self.typing, self.query) = (false, String::new()),
                KeyCode::Enter => self.typing = false,
                KeyCode::Backspace => drop(self.query.pop()),
                KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                    self.query.push(c);
                }
                _ => return Did::Nothing,
            }
            self.search();
            self.show_hit();
            return Did::Nothing;
        }
        let page = self.height.saturating_sub(2).max(1);
        match key.code {
            // The first one only takes the marks away.
            KeyCode::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.search();
            }
            KeyCode::Esc | KeyCode::Char('q') => return Did::Close,
            KeyCode::Char('c') if control => return Did::Close,
            KeyCode::Char('y' | 'c') => return self.copy(content),
            KeyCode::Up | KeyCode::Char('k') => self.top = self.top.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Enter => self.top += 1,
            KeyCode::PageUp | KeyCode::Char('b') => self.top = self.top.saturating_sub(page),
            KeyCode::PageDown | KeyCode::Char('f' | ' ') => self.top += page,
            KeyCode::Home | KeyCode::Char('g') => self.top = 0,
            KeyCode::End | KeyCode::Char('G') => self.top = usize::MAX,
            KeyCode::Char('/') => (self.typing, self.query) = (true, String::new()),
            KeyCode::Char('n') if !self.query.is_empty() => self.next_hit(content, true),
            KeyCode::Char('N') if !self.query.is_empty() => self.next_hit(content, false),
            KeyCode::Left | KeyCode::Char('h' | '[') => self.go(self.at.checked_sub(1)),
            KeyCode::Right | KeyCode::Char('l' | ']') => {
                self.go(Some(self.at + 1).filter(|at| *at < content.transcript.len()));
            }
            _ => {}
        }
        self.top = self.top.min(self.rendered.rows.len().saturating_sub(self.height));
        Did::Nothing
    }

    pub fn scroll(&mut self, by: isize) {
        let most = self.rendered.rows.len().saturating_sub(self.height);
        self.top = self.top.saturating_add_signed(by).min(most);
    }

    fn go(&mut self, to: Option<usize>) {
        if let Some(at) = to {
            (self.at, self.top, self.made) = (at, 0, None);
        }
    }

    fn copy(&self, content: Content) -> Did {
        content.transcript.get(self.at).map_or(Did::Nothing, |item| Did::Copy(text(&item)))
    }

    fn search(&mut self) {
        self.hits = if self.query.is_empty() { Vec::new() } else { find(&self.rendered.rows, &self.query) };
        self.hit = self.hits.iter().position(|h| h[0].0 >= self.top).unwrap_or(0);
    }

    /// Go to the next match, which may be in another entry.
    fn next_hit(&mut self, content: Content, down: bool) {
        let next = if down { Some(self.hit + 1) } else { self.hit.checked_sub(1) };
        if let Some(next) = next.filter(|n| *n < self.hits.len()) {
            self.hit = next;
            return self.show_hit();
        }
        let (count, at) = (content.transcript.len(), self.at);
        let query = self.query.to_lowercase();
        let step = |n: usize| if down { (at + n) % count } else { (at + count - n) % count };
        // Every entry once, and at last this one again.
        let found = (1..=count).map(step).find(|at| {
            let item = content.transcript.get(*at);
            item.is_some_and(|item| text(&item).to_lowercase().contains(&query))
        });
        if let Some(at) = found {
            self.go(Some(at));
            self.arrive = Some(down);
        }
    }

    fn show_hit(&mut self) {
        let Some((row, _)) = self.hits.get(self.hit).and_then(|h| h.first()) else { return };
        if !(self.top..self.top + self.height).contains(row) {
            let most = self.rendered.rows.len().saturating_sub(self.height);
            self.top = row.saturating_sub(self.height / 3).min(most);
        }
    }

    fn render(&mut self, content: Content, width: u16, now: Instant) {
        self.at = self.at.min(content.transcript.len().saturating_sub(1));
        let revision = content.transcript.revision(self.at).unwrap_or_default();
        let wanted = (self.at, revision, width);
        self.stale = false;
        if self.made == Some(wanted) {
            return;
        }
        let same = self.made.is_some_and(|(at, _, w)| (at, w) == (self.at, width));
        if same && now.saturating_duration_since(self.since) < AGAIN {
            self.stale = true;
            return;
        }
        // Whoever reads the end wants to go on with it.
        let at_end = same && self.top > 0 && self.top + self.height >= self.rendered.rows.len();
        if let Some(item) = content.transcript.get(self.at) {
            let look = Look { width: usize::from(width), open: true, whole: true, live: false };
            self.rendered.update(&item, look, same, content.theme);
        }
        (self.made, self.since) = (Some(wanted), now);
        let most = self.rendered.rows.len().saturating_sub(self.height);
        self.top = if at_end { most } else { self.top.min(most) };
        let hit = self.hit;
        self.search();
        if same {
            self.hit = hit.min(self.hits.len().saturating_sub(1));
        }
        if let Some(first) = self.arrive.take() {
            self.hit = if first { 0 } else { self.hits.len().saturating_sub(1) };
            self.show_hit();
        }
    }

    /// Draw it and return the place of the cursor. `waits` says that the agent has a question.
    pub fn draw(
        &mut self,
        content: Content,
        area: Rect,
        buf: &mut Buffer,
        waits: bool,
        now: Instant,
    ) -> Option<(u16, u16)> {
        let theme = content.theme;
        Clear.render(area, buf);
        let body = Rect { y: area.y + 1, height: area.height.saturating_sub(2), ..area };
        self.height = usize::from(body.height).max(1);
        self.render(content, area.width, now);

        buf.set_string(area.x, area.y, "─".repeat(usize::from(area.width)), theme.dim);
        let title = format!(" {} of {} ", self.at + 1, content.transcript.len());
        buf.set_stringn(area.x + 2, area.y, title, usize::from(area.width.saturating_sub(4)), theme.accent);
        let shown = self.rendered.rows.iter().enumerate().skip(self.top);
        for ((_, row), y) in shown.zip(body.y..body.bottom()) {
            row.draw(Rect { y, height: 1, ..body }, buf, theme.links);
        }
        let first = self.hits.partition_point(|h| h.last().is_some_and(|(row, _)| *row < self.top));
        for (n, hit) in self.hits.iter().enumerate().skip(first) {
            if hit[0].0 >= self.top + self.height {
                break;
            }
            let style = if n == self.hit { theme.selection.patch(theme.accent) } else { theme.selection };
            for (row, columns) in hit {
                let Some(y) = row.checked_sub(self.top).filter(|y| *y < usize::from(body.height)) else { continue };
                let cell = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
                let (from, to) = (cell(columns.start).min(body.width), cell(columns.end).min(body.width));
                buf.set_style(Rect::new(body.x + from, body.y + cell(y), to - from, 1), style);
            }
        }

        let y = area.bottom().saturating_sub(1);
        if self.typing {
            let line = format!("  /{}", self.query);
            buf.set_stringn(area.x, y, &line, usize::from(area.width), theme.accent);
            let width = u16::try_from(line.width()).unwrap_or(u16::MAX);
            return Some((area.x + width.min(area.width.saturating_sub(1)), y));
        }
        let end = (self.top + self.height).min(self.rendered.rows.len());
        let mut parts = vec![format!("{end}/{}", self.rendered.rows.len())];
        match self.hits.len() {
            0 if self.query.is_empty() => parts.push("/ search".into()),
            0 => parts.push(format!("no {} here, n N in other entries", self.query)),
            all => parts.push(format!("{} of {all} matches, n N", self.hit + 1)),
        }
        parts.push("← → other entries · y copy · Esc back".into());
        let mut line = Line::styled(format!("  {}", parts.join(" · ")), theme.dim);
        if waits {
            line = Line::from(vec![Span::styled("  ? The agent has a question", theme.warning), Span::raw(" ")])
                .style(theme.dim);
            line.push_span(Span::raw("· Esc back"));
        }
        shorten(&mut line, usize::from(area.width));
        buf.set_line(area.x, y, &line, area.width);
        None
    }
}

/// Every place of a text, also where a line was cut. Upper and lower case are the same.
fn find(rows: &[Row], query: &str) -> Vec<Hit> {
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let wanted: Vec<char> = query.chars().map(fold).collect();
    let mut hits = Vec::new();
    // The characters of one line, each with its row and columns.
    let mut line: Vec<(char, usize, Range<usize>)> = Vec::new();
    // Where the last match in this line ends.
    let mut done = 0;
    for (at, row) in rows.iter().enumerate() {
        if !row.soft {
            line.clear();
            done = 0;
        }
        let before = line.len();
        let mut x = 0;
        for g in row.line.spans.iter().flat_map(|s| s.content.graphemes(true)) {
            let columns = x..x + g.width();
            x = columns.end;
            if columns.start >= row.skip {
                line.extend(g.chars().map(|c| (fold(c), at, columns.clone())));
            }
        }
        // What starts in a row above may end in this one.
        let mut from = before.saturating_sub(wanted.len() - 1).max(done);
        while from + wanted.len() <= line.len() {
            let found = &line[from..from + wanted.len()];
            if !found.iter().map(|(c, ..)| c).eq(&wanted) {
                from += 1;
                continue;
            }
            let mut hit: Hit = Vec::new();
            for (_, row, columns) in found {
                match hit.last_mut() {
                    Some((last, all)) if last == row => all.end = columns.end,
                    _ => hit.push((*row, columns.clone())),
                }
            }
            hits.push(hit);
            from += wanted.len();
            done = from;
        }
    }
    hits
}

/// The text of an entry, as the server sent it.
fn text(item: &Item) -> String {
    let call = match item {
        Item::User { text } | Item::Assistant { text } | Item::Thought { text } | Item::Notice { text, .. } => {
            return text.clone();
        }
        Item::Tool(call) => call,
    };
    let mut parts = Vec::new();
    for content in &call.content {
        parts.push(match content {
            ToolContent::Text { text } | ToolContent::Patch { text } => text.clone(),
            ToolContent::Output { text, .. } => {
                let plain = text.lines().map(|l| crate::ansi::line(l, ratatui::style::Style::new()).to_string());
                plain.collect::<Vec<_>>().join("\n")
            }
            ToolContent::Diff { new, .. } => new.clone(),
        });
    }
    if parts.is_empty() { call.title.clone() } else { parts.join("\n") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::wrap;

    #[test]
    fn a_match_goes_on_in_the_next_row() {
        let mut rows = Vec::new();
        wrap(&Line::raw("ab 中文 ABAB"), &[], 5, &mut rows);
        wrap(&Line::raw("ab"), &[], 5, &mut rows);
        let shown: Vec<String> = rows.iter().map(|r| r.line.to_string()).collect();
        assert_eq!(shown, ["ab 中", "文 ", "ABAB", "ab"]);
        assert_eq!(find(&rows, "中文"), [vec![(0, 3..5), (1, 0..2)]]);
        assert_eq!(find(&rows, "ab"), [vec![(0, 0..2)], vec![(2, 0..2)], vec![(2, 2..4)], vec![(3, 0..2)]]);
        assert!(find(&rows, "abc").is_empty());
    }
}
