//! The scrollable view of a transcript.
//!
//! The position is an entry and a line in it, not a distance from the start. So drawing and scrolling render only entries near
//! the screen, however long the session is, and text that arrives below does not move what is being read.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use acp_cli_core::model::{Item, ItemId};
use acp_cli_core::transcript::Transcript;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Span;

use crate::item::{Look, Rendered, is_brief};
use crate::rows::Row;
use crate::theme::Theme;

/// Entries that stay rendered away from the screen.
const KEEP: usize = 256;

/// What the view shows.
#[derive(Clone, Copy)]
pub struct Content<'a> {
    pub transcript: &'a Transcript,
    pub busy: bool,
    pub theme: &'a Theme,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Anchor {
    /// The end is visible and stays so.
    End,
    /// The first line of the screen.
    At { item: usize, line: usize, id: Option<ItemId> },
}

/// A place in the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    item: usize,
    row: usize,
    column: usize,
}

#[derive(Debug, Clone, Copy)]
struct Selection {
    from: Place,
    to: Place,
    /// The mouse has moved, so this is not a click.
    moved: bool,
}

struct Shown {
    revision: u64,
    /// The revision of the entry above, which decides about the gap.
    above: u64,
    look: Look,
    /// An empty line before it.
    gap: bool,
    content: Rendered,
}

impl Shown {
    fn height(&self) -> usize {
        self.content.rows.len() + usize::from(self.gap)
    }
}

/// What a click led to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    Nothing,
    Toggled,
    Selected(String),
    Link(Arc<str>),
}

pub struct View {
    anchor: Anchor,
    cache: HashMap<usize, Shown>,
    /// Whether entries are open, except for those in `toggled`.
    open: bool,
    toggled: HashSet<ItemId>,
    selection: Option<Selection>,
    /// Entries before this one are not shown.
    first: usize,
    /// The mouse button is held.
    dragging: bool,
    area: Rect,
    /// The entry and line of each row of the last frame.
    screen: Vec<(usize, usize)>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            anchor: Anchor::End,
            cache: HashMap::new(),
            open: false,
            toggled: HashSet::new(),
            selection: None,
            first: 0,
            dragging: false,
            area: Rect::ZERO,
            screen: Vec::new(),
        }
    }
}

impl View {
    /// Whether the end is visible.
    #[must_use]
    pub fn follows(&self) -> bool {
        self.anchor == Anchor::End
    }

    #[must_use]
    pub fn area(&self) -> Rect {
        self.area
    }

    /// Whether the mouse is held at the edge, so that scrolling goes on.
    #[must_use]
    pub fn dragging(&self) -> bool {
        self.dragging
    }

    fn shown(&mut self, content: Content, at: usize) -> &mut Shown {
        let t = content.transcript;
        let revision = t.revision(at).unwrap_or_default();
        let last = at + 1 == t.len();
        let open = self.open != t.id(at).is_some_and(|id| self.toggled.contains(id));
        let look = Look { width: usize::from(self.area.width), open, whole: false, live: last && content.busy };
        let shown = self.cache.entry(at).or_insert_with(|| Shown {
            revision: 0,
            above: 0,
            look,
            gap: false,
            content: Rendered::default(),
        });
        if (shown.revision, shown.look) != (revision, look) {
            if let Some(item) = t.get(at) {
                shown.content.update(&item, look, shown.look == look, content.theme);
            }
            (shown.revision, shown.look) = (revision, look);
        }
        let above = at.checked_sub(1).and_then(|at| t.revision(at)).unwrap_or_default();
        if shown.above != above {
            let tool = matches!(t.get(at).as_deref(), Some(Item::Tool(_)));
            shown.gap = !(tool && t.get(at - 1).is_some_and(|item| is_brief(&item)));
            shown.above = above;
        }
        shown
    }

    fn height(&mut self, content: Content, at: usize) -> usize {
        self.shown(content, at).height()
    }

    /// The first line on the screen when the end is visible.
    fn end(&mut self, content: Content) -> (usize, usize) {
        let mut left = usize::from(self.area.height);
        for item in (self.first..content.transcript.len()).rev() {
            let height = self.height(content, item);
            if height >= left {
                return (item, height - left);
            }
            left -= height;
        }
        (self.first, 0)
    }

    /// The first line on the screen. It adapts to a transcript that was replaced and a width that has changed.
    fn top(&mut self, content: Content) -> (usize, usize) {
        let Anchor::At { item, line, id } = self.anchor.clone() else { return self.end(content) };
        let t = content.transcript;
        let item = if t.id(item) == id.as_ref() { Some(item) } else { id.as_ref().and_then(|id| t.position(id)) };
        let Some(item) = item else {
            self.anchor = Anchor::End;
            return self.end(content);
        };
        (item, line.min(self.height(content, item).saturating_sub(1)))
    }

    fn set_top(&mut self, content: Content, (item, line): (usize, usize)) {
        self.anchor = Anchor::At { item, line, id: content.transcript.id(item).cloned() };
    }

    /// Scroll by a number of lines, down if it is positive.
    pub fn scroll(&mut self, content: Content, by: isize) {
        let (mut item, mut line) = self.top(content);
        let mut left = by.unsigned_abs();
        if by < 0 {
            while left > line {
                if item == 0 {
                    (line, left) = (0, 0);
                    break;
                }
                left -= line + 1;
                item -= 1;
                line = self.height(content, item).saturating_sub(1);
            }
            line -= left;
        } else {
            loop {
                let below = self.height(content, item).saturating_sub(line + 1);
                if left <= below {
                    line += left;
                    break;
                }
                if item + 1 >= content.transcript.len() {
                    self.anchor = Anchor::End;
                    return;
                }
                left -= below + 1;
                (item, line) = (item + 1, 0);
            }
        }
        self.set_top(content, (item, line));
    }

    pub fn page(&mut self, content: Content, down: bool) {
        let lines = isize::try_from(self.area.height.saturating_sub(2).max(1)).unwrap_or(1);
        self.scroll(content, if down { lines } else { -lines });
    }

    pub fn to_start(&mut self, content: Content) {
        self.set_top(content, (0, 0));
    }

    pub fn to_end(&mut self) {
        self.anchor = Anchor::End;
    }

    /// The last entry on the screen.
    #[must_use]
    pub fn last(&self) -> usize {
        self.screen.last().map_or(0, |(item, _)| *item)
    }

    /// Show only what comes after this many entries.
    pub fn skip(&mut self, entries: usize) {
        self.first = entries;
    }

    /// The rows of an entry as they are now, with the empty line before it.
    pub(crate) fn rows(&mut self, content: Content, at: usize, width: u16) -> Vec<Row> {
        self.area.width = width;
        let shown = self.shown(content, at);
        shown.gap.then(Row::default).into_iter().chain(shown.content.rows.iter().cloned()).collect()
    }

    /// Rows of all entries that are shown, or `most` if there are more.
    pub(crate) fn wanted(&mut self, content: Content, width: u16, most: usize) -> usize {
        self.area.width = width;
        let mut rows = 0;
        for at in (self.first..content.transcript.len()).rev() {
            rows += self.height(content, at);
            if rows >= most {
                return most;
            }
        }
        rows
    }

    /// Go to the previous or next message of the user.
    pub fn to_message(&mut self, content: Content, down: bool) {
        let t = content.transcript;
        let (top, line) = self.top(content);
        let is_user = |at: &usize| matches!(t.get(*at).as_deref(), Some(Item::User { .. }));
        let found = if down {
            if self.follows() {
                return;
            }
            (top + 1..t.len()).find(is_user)
        } else {
            let from = if line > 1 { top + 1 } else { top };
            (0..from.min(t.len())).rev().find(is_user)
        };
        match found {
            Some(item) => {
                // Without the empty line before it.
                let line = usize::from(self.shown(content, item).gap);
                self.set_top(content, (item, line));
            }
            None if down => self.to_end(),
            None => self.to_start(content),
        }
    }

    /// Open or close all entries.
    pub fn toggle_all(&mut self) {
        self.open = !self.open;
        self.toggled.clear();
        self.selection = None;
    }

    #[must_use]
    pub fn all_open(&self) -> bool {
        self.open
    }

    pub fn draw(&mut self, content: Content, area: Rect, buf: &mut Buffer, spinner: &'static str) {
        if area.width != self.area.width {
            self.selection = None;
            // Keep about the same text at the top.
            if let Anchor::At { item, line, .. } = &mut self.anchor
                && let Some(old) = self.cache.get(item).map(Shown::height)
            {
                let (at, line_then) = (*item, *line);
                self.area = area;
                let new = self.height(content, at);
                if let Anchor::At { line, .. } = &mut self.anchor {
                    *line = line_then * new / old.max(1);
                }
            }
        }
        self.area = area;
        let height = usize::from(area.height);
        let count = content.transcript.len();
        self.screen.clear();
        if height == 0 || count <= self.first {
            return;
        }
        let (mut item, mut line) = self.top(content);
        while self.screen.len() < height && item < count {
            let lines = self.height(content, item);
            self.screen.extend((line..lines).take(height - self.screen.len()).map(|line| (item, line)));
            (item, line) = (item + 1, 0);
        }
        let ends =
            self.screen.last().is_some_and(|(item, line)| item + 1 == count && line + 1 == self.cache[item].height());
        if self.screen.len() < height && !self.follows() || ends {
            let short = self.screen.len() < height;
            self.anchor = Anchor::End;
            if short && self.screen.first() != Some(&(self.first, 0)) {
                return self.draw(content, area, buf, spinner);
            }
        }

        let selected = self.selected();
        for (y, &(item, line)) in (area.y..).zip(&self.screen) {
            let shown = &self.cache[&item];
            let Some(at) = line.checked_sub(usize::from(shown.gap)) else { continue };
            let row = &shown.content.rows[at];
            row.draw(Rect { y, height: 1, ..area }, buf, content.theme.links);
            if row.spinner {
                let style = row.line.spans.first().map(|s| s.style).unwrap_or_default();
                buf.set_span(area.x, y, &Span::styled(spinner, style), 1);
            }
            if let Some(columns) = selected.as_ref().and_then(|s| columns(s, item, at)) {
                let width = row.line.width().min(usize::from(area.width));
                let (from, to) = (columns.start.max(row.skip).min(width), columns.end.min(width));
                if let (Ok(from), Ok(to)) = (u16::try_from(from), u16::try_from(to.max(from))) {
                    buf.set_style(Rect::new(area.x + from, y, to - from, 1), content.theme.selection);
                }
            }
        }

        if self.cache.len() > 2 * KEEP
            && let (Some(first), Some(last)) = (self.screen.first(), self.screen.last())
        {
            let keep = first.0.saturating_sub(KEEP / 2)..=last.0 + KEEP / 2;
            self.cache.retain(|at, _| keep.contains(at));
        }
    }

    // The mouse.

    fn place(&self, column: u16, y: u16) -> Option<Place> {
        let y = usize::from(y.clamp(self.area.y, self.area.bottom().saturating_sub(1)) - self.area.y);
        let &(item, line) = self.screen.get(y).or(self.screen.last())?;
        let gap = usize::from(self.cache.get(&item)?.gap);
        let column = usize::from(column.saturating_sub(self.area.x));
        // The empty line belongs to the start of the entry.
        Some(line.checked_sub(gap).map_or(Place { item, row: 0, column: 0 }, |row| Place { item, row, column }))
    }

    pub fn press(&mut self, column: u16, y: u16) {
        self.selection = self.place(column, y).map(|p| Selection { from: p, to: p, moved: false });
        self.dragging = self.selection.is_some();
    }

    /// The mouse moved with the button held, or time passed while it is outside. Returns whether something has changed.
    pub fn drag(&mut self, content: Content, column: u16, y: u16) -> bool {
        if !self.dragging {
            return false;
        }
        if y < self.area.y {
            self.scroll(content, -1);
        } else if y >= self.area.bottom() {
            self.scroll(content, 1);
        }
        let Some(place) = self.place(column, y) else { return false };
        let Some(s) = &mut self.selection else { return false };
        s.moved |= place != s.from;
        let changed = s.to != place;
        s.to = place;
        changed
    }

    /// The button was released.
    pub fn release(&mut self, content: Content) -> Click {
        self.dragging = false;
        let Some(s) = self.selection else { return Click::Nothing };
        if s.moved {
            let text = self.selected_text(content);
            return if text.is_empty() { Click::Nothing } else { Click::Selected(text) };
        }
        self.selection = None;
        let row = self.cache.get(&s.from.item).and_then(|c| c.content.rows.get(s.from.row));
        if let Some((_, to)) = row.and_then(|r| r.links.iter().find(|(columns, _)| columns.contains(&s.from.column))) {
            return Click::Link(to.clone());
        }
        if !matches!(content.transcript.get(s.from.item).as_deref(), Some(Item::Tool(_) | Item::Thought { .. })) {
            return Click::Nothing;
        }
        let Some(id) = content.transcript.id(s.from.item) else { return Click::Nothing };
        // The entry must not jump to the end of the screen when it grows.
        let top = self.top(content);
        self.set_top(content, top);
        if !self.toggled.remove(id) {
            self.toggled.insert(id.clone());
        }
        Click::Toggled
    }

    /// Select the word at a place.
    pub fn select_word(&mut self, content: Content, column: u16, y: u16) -> Click {
        self.dragging = false;
        let Some(place) = self.place(column, y) else { return Click::Nothing };
        let Some(row) = self.cache.get(&place.item).and_then(|c| c.content.rows.get(place.row)) else {
            return Click::Nothing;
        };
        let is_word = |column: usize| {
            let text = row.text(column..column + 1);
            text.chars().next().is_some_and(|c| c.is_alphanumeric() || "_-./~".contains(c))
        };
        if !is_word(place.column) {
            return Click::Nothing;
        }
        let start = (0..place.column).rev().take_while(|c| is_word(*c)).last().unwrap_or(place.column);
        let end = (place.column..row.line.width()).take_while(|c| is_word(*c)).last().unwrap_or(place.column);
        let (from, to) = (Place { column: start, ..place }, Place { column: end, ..place });
        self.selection = Some(Selection { from, to, moved: true });
        Click::Selected(self.selected_text(content))
    }

    /// Returns whether there was a selection.
    pub fn deselect(&mut self) -> bool {
        self.selection.take().is_some_and(|s| s.moved)
    }

    fn selected(&self) -> Option<Range<Place>> {
        let s = self.selection.filter(|s| s.moved)?;
        let (from, to) = (s.from.min(s.to), s.from.max(s.to));
        Some(from..Place { column: to.column + 1, ..to })
    }

    fn selected_text(&mut self, content: Content) -> String {
        let Some(selected) = self.selected() else { return String::new() };
        let mut out = String::new();
        for item in selected.start.item..=selected.end.item.min(content.transcript.len().saturating_sub(1)) {
            let shown = self.shown(content, item);
            if shown.gap && item > selected.start.item {
                out.push('\n');
            }
            for (at, row) in shown.content.rows.iter().enumerate() {
                let Some(columns) = columns(&selected, item, at) else { continue };
                if !row.soft && !out.is_empty() && (item, at) != (selected.start.item, selected.start.row) {
                    out.push('\n');
                }
                let text = row.text(columns);
                out.push_str(&text);
            }
        }
        let lines: Vec<&str> = out.split('\n').map(str::trim_end).collect();
        lines.join("\n").trim_matches('\n').to_owned()
    }
}

/// The selected columns of a row.
fn columns(selected: &Range<Place>, item: usize, row: usize) -> Option<Range<usize>> {
    let (from, to) = (selected.start, selected.end);
    if (item, row) < (from.item, from.row) || (item, row) > (to.item, to.row) {
        return None;
    }
    let start = if (item, row) == (from.item, from.row) { from.column } else { 0 };
    let end = if (item, row) == (to.item, to.row) { to.column } else { usize::MAX };
    Some(start..end)
}
