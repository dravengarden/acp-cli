//! The place where a prompt is written.

use acp_cli_core::model::Image;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::StatefulWidgetRef;
use std::ops::Range;
use xai_ratatui_textarea::{ElementKind, MouseAction, TextArea, TextAreaState};

use crate::theme::Theme;
use crate::vim::{Handled, Vim};

/// A paste with more lines or characters than this becomes one mark.
const PASTE: (usize, usize) = (8, 800);
/// Prompts that are remembered.
const HISTORY: usize = 500;

const PASTED: ElementKind = ElementKind(1);
const FILE: ElementKind = ElementKind(2);
const IMAGE: ElementKind = ElementKind(3);

pub struct Composer {
    editor: TextArea,
    state: TextAreaState,
    area: Rect,
    history: Vec<String>,
    /// The entry of the history that is shown.
    browsing: Option<usize>,
    /// What was written before browsing.
    draft: String,
    /// A draft that was put away.
    stash: Option<String>,
    /// Images with the marks that stand for them in the text.
    images: Vec<(String, Image)>,
    /// Images so far. Their numbers are never used again, because an old prompt may still have them.
    counted: usize,
    /// The text is one line and must not be readable.
    secret: bool,
}

impl Default for Composer {
    fn default() -> Self {
        let mut editor = TextArea::new();
        editor.show_scrollbar = false;
        let (state, area) = (TextAreaState::default(), Rect::ZERO);
        Self {
            editor,
            state,
            area,
            history: Vec::new(),
            browsing: None,
            draft: String::new(),
            stash: None,
            images: Vec::new(),
            counted: 0,
            secret: false,
        }
    }
}

impl Composer {
    /// For a text that must not be readable.
    #[must_use]
    pub fn secret() -> Self {
        Self { secret: true, ..Self::default() }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        self.editor.text()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.editor.is_empty()
    }

    #[must_use]
    pub fn has_stash(&self) -> bool {
        self.stash.is_some()
    }

    pub fn history(&self) -> impl DoubleEndedIterator<Item = &String> {
        self.history.iter()
    }

    /// Replace the text. This can be undone.
    pub fn set(&mut self, text: &str) {
        self.editor.set_text(text);
        self.editor.set_cursor(text.len());
        self.browsing = None;
    }

    /// Prompts of earlier times, the last one at the end.
    pub fn load(&mut self, mut history: Vec<String>) {
        history.drain(..history.len().saturating_sub(HISTORY));
        self.history = history;
    }

    /// Remove the text because it was sent, and return how it is remembered.
    pub fn take(&mut self) -> String {
        let text = without_images(self.editor.text().trim());
        self.remember(&text);
        let next = self.stash.take().unwrap_or_default();
        self.images.retain(|(mark, _)| next.contains(mark));
        // A draft that was removed is remembered with its marks, and their images are gone now.
        for old in self.history.iter_mut().filter(|old| image_mark(old).is_some()) {
            *old = without_images(old);
        }
        self.set(&next);
        self.editor.clear_history();
        text
    }

    /// Bring back a text that was not sent after all.
    pub fn put_back(&mut self, text: &str, images: Vec<Image>) {
        if !self.is_empty() {
            self.stash();
        }
        // The marks are in the same order as the images.
        let (mut out, mut rest) = (String::new(), text);
        let mut images = images.into_iter();
        while let Some(mark) = image_mark(rest) {
            out.push_str(&rest[..mark.start]);
            match images.next() {
                Some(image) => out.push_str(&self.keep(image)),
                None => out.push_str(&without_images(&rest[mark.clone()])),
            }
            rest = &rest[mark.end..];
        }
        out.push_str(rest);
        self.set(&out);
    }

    fn keep(&mut self, image: Image) -> String {
        self.counted += 1;
        let mark = format!("{IMAGE_MARK}{}]", self.counted);
        self.images.push((mark.clone(), image));
        mark
    }

    /// Add an image where the cursor is.
    pub fn attach(&mut self, image: Image, theme: &Theme) {
        self.browsing = None;
        self.editor.delete_selection();
        let mark = self.keep(image);
        let shown = Line::from(Span::styled(mark.clone(), theme.accent));
        self.editor.insert_element(&mark, IMAGE, Some(shown));
        self.editor.insert_str(" ");
    }

    /// The images whose marks are in the text, in the order of the marks.
    #[must_use]
    pub fn images(&self) -> Vec<Image> {
        let place = |(mark, image): &(String, Image)| Some((self.text().find(mark.as_str())?, image.clone()));
        let mut images: Vec<_> = self.images.iter().filter_map(place).collect();
        images.sort_by_key(|(at, _)| *at);
        images.into_iter().map(|(_, image)| image).collect()
    }

    /// Let the keys of Vim have a key. Returns whether it was for them.
    pub fn vim(&mut self, vim: &mut Vim, key: KeyEvent) -> bool {
        let before = self.editor.text().len();
        let handled = vim.key(key, &mut self.editor) == Handled::Yes;
        if self.editor.text().len() != before {
            self.browsing = None;
        }
        handled
    }

    fn remember(&mut self, text: &str) {
        if !text.is_empty() && self.history.last().is_none_or(|last| last != text) {
            self.history.push(text.to_owned());
            if self.history.len() > HISTORY {
                self.history.remove(0);
            }
        }
    }

    /// Remove the text, but keep it in the history.
    pub fn clear(&mut self) {
        let text = self.editor.text().to_owned();
        self.remember(&text);
        self.set("");
    }

    /// Put the draft away, or bring it back.
    pub fn stash(&mut self) {
        if self.is_empty() {
            if let Some(text) = self.stash.take() {
                self.set(&text);
            }
        } else {
            let text = self.editor.text().to_owned();
            // Two drafts become one, so that none is lost.
            self.stash = Some(self.stash.take().map_or(text.clone(), |old| format!("{text}\n{old}")));
            self.set("");
        }
    }

    pub fn paste(&mut self, text: &str, theme: &Theme) {
        // A terminal sends the lines of a paste with carriage returns.
        let text = acp_cli_core::text::clean(&text.replace("\r\n", "\n").replace('\r', "\n")).into_owned();
        self.browsing = None;
        self.editor.delete_selection();
        if self.secret {
            return self.editor.insert_str(&text.replace(char::is_whitespace, ""));
        }
        let (lines, chars) = (text.lines().count(), text.chars().count());
        if lines <= PASTE.0 && chars <= PASTE.1 {
            return self.editor.insert_str(&text);
        }
        let size = if lines > 1 { format!("{lines} lines") } else { format!("{chars} characters") };
        let mark = Line::from(Span::styled(format!("[Pasted {size}]"), theme.accent));
        self.editor.insert_element(&text, PASTED, Some(mark));
    }

    /// The word that starts with `@` and ends at the cursor, without the `@`.
    #[must_use]
    pub fn mention(&self) -> Option<(Range<usize>, &str)> {
        let before = &self.editor.text()[..self.editor.cursor()];
        let start = before
            .rfind(char::is_whitespace)
            .map_or(0, |at| at + before[at..].chars().next().map_or(1, char::len_utf8));
        // Completed mentions are elements.
        let inside = self.editor.elements().iter().any(|e| e.range.end > start);
        before[start..].strip_prefix('@').filter(|_| !inside).map(|word| (start..before.len(), word))
    }

    /// The first word if the text is only that and starts with `/`, without the `/`.
    #[must_use]
    pub fn command(&self) -> Option<&str> {
        self.editor.text().strip_prefix('/').filter(|c| !c.contains(|c: char| c.is_whitespace() || c == '/'))
    }

    /// Replace a mention by a path.
    pub fn complete(&mut self, range: Range<usize>, path: &str, theme: &Theme) {
        let text = format!("@{path}");
        let mark = Line::from(Span::styled(text.clone(), theme.accent));
        self.editor.replace_range_with_element(range, &text, FILE, Some(mark));
        self.editor.insert_str(" ");
    }

    pub fn newline(&mut self) {
        if self.secret {
            return;
        }
        self.browsing = None;
        self.editor.insert_str_replacing_selection("\n");
    }

    /// Enter after a backslash starts a new line, which works in every terminal.
    pub fn continues(&mut self) -> bool {
        let cursor = self.editor.cursor();
        let continues = self.editor.text()[..cursor].ends_with('\\');
        if continues {
            self.editor.replace_range(cursor - 1..cursor, "\n");
        }
        continues
    }

    /// Returns text to copy.
    pub fn key(&mut self, key: KeyEvent) -> Option<String> {
        let plain = key.modifiers.is_empty();
        let (at_start, at_end) = (self.editor.cursor() == 0, self.editor.cursor() == self.editor.text().len());
        match key.code {
            // Only where the key would do nothing else, so that it is safe to move around in a draft.
            KeyCode::Up if plain && (self.is_empty() || self.browsing.is_some() && (at_start || at_end)) => {
                self.browse(false);
            }
            KeyCode::Down if plain && self.browsing.is_some() && (at_start || at_end) => self.browse(true),
            _ => {
                let before = self.editor.text().len();
                self.editor.input(key);
                if self.editor.text().len() != before {
                    self.browsing = None;
                }
            }
        }
        self.editor.take_clipboard()
    }

    fn browse(&mut self, newer: bool) {
        let next = match (self.browsing, newer) {
            (None, false) => self.history.len().checked_sub(1),
            (Some(at), false) => Some(at.saturating_sub(1)),
            (Some(at), true) => Some(at + 1).filter(|at| *at < self.history.len()),
            (None, true) => return,
        };
        if self.browsing.is_none() {
            self.draft = self.editor.text().to_owned();
        }
        let text = match next {
            Some(at) => self.history[at].clone(),
            None if newer => std::mem::take(&mut self.draft),
            None => return,
        };
        self.set(&text);
        self.browsing = next;
    }

    /// Returns text to copy.
    pub fn mouse(&mut self, mouse: MouseEvent) -> Option<String> {
        let action = self.editor.handle_mouse(mouse, self.area, self.state);
        (action == MouseAction::SelectionFinished).then(|| self.editor.take_clipboard()).flatten()
    }

    #[must_use]
    pub fn contains(&self, column: u16, row: u16) -> bool {
        self.area.contains((column, row).into())
    }

    /// Rows it needs.
    #[must_use]
    pub fn height(&self, width: u16) -> u16 {
        if self.secret {
            return 1;
        }
        self.editor.desired_height(width.saturating_sub(2)).max(1)
    }

    /// Draw it and return the place of the cursor.
    pub fn draw(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, hint: &str) -> Option<(u16, u16)> {
        self.editor.selection_style = theme.selection;
        self.area = Rect { x: area.x + 2.min(area.width), width: area.width.saturating_sub(2), ..area };
        buf.set_stringn(area.x, area.y, "›", 1, theme.accent.add_modifier(Modifier::BOLD));
        if self.secret {
            // Its length is no secret, and shows that a paste has arrived.
            let width = usize::from(self.area.width.saturating_sub(1));
            let (all, before) = (self.text().chars().count(), self.text()[..self.editor.cursor()].chars().count());
            let first = before.saturating_sub(width);
            let shown = "•".repeat((all - first).min(width));
            let (x, _) = buf.set_stringn(self.area.x, area.y, shown, width, Style::new());
            let at = u16::try_from(before - first).unwrap_or(x);
            return Some((self.area.x + at, area.y));
        }
        if self.is_empty() {
            buf.set_stringn(self.area.x, area.y, hint, usize::from(self.area.width), theme.dim);
        } else {
            buf.set_style(self.area, Style::new());
            StatefulWidgetRef::render_ref(&&self.editor, self.area, buf, &mut self.state);
        }
        self.editor.cursor_pos_with_state(self.area, self.state)
    }
}

const IMAGE_MARK: &str = "[Image #";

/// The first mark of an image.
fn image_mark(text: &str) -> Option<Range<usize>> {
    text.match_indices(IMAGE_MARK).find_map(|(at, _)| {
        let number = at + IMAGE_MARK.len();
        let digits = text[number..].bytes().take_while(u8::is_ascii_digit).count();
        (digits > 0 && text[number + digits..].starts_with(']')).then(|| at..number + digits + 1)
    })
}

/// A text whose marks no longer stand for an image.
#[must_use]
pub fn without_images(text: &str) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some(mark) = image_mark(rest) {
        out.push_str(&rest[..mark.start]);
        out.push_str("[Earlier image");
        out.push_str(&rest[mark.start + "[Image".len()..mark.end]);
        rest = &rest[mark.end..];
    }
    out + rest
}

/// Whether a key asks for a new line instead of sending.
#[must_use]
pub fn is_newline(key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Enter => key.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL),
        KeyCode::Char('j') => key.modifiers == KeyModifiers::CONTROL,
        _ => false,
    }
}
