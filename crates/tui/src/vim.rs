//! The keys of Vim, as far as they are of use for a prompt.

use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;
use xai_ratatui_textarea::TextArea;

#[derive(Debug, Default)]
pub struct Vim {
    normal: bool,
    /// Digits before a command.
    count: usize,
    /// `d`, `c` or `y`, which wait for what they are about, or `g` or `r`.
    waiting: Option<char>,
    /// The count before that.
    outer: usize,
    /// What was deleted or copied last, and whether it is whole lines.
    kept: (String, bool),
}

/// Bytes that are put at once.
const LONGEST: usize = 1 << 20;

/// What became of a key.
#[derive(Debug, PartialEq, Eq)]
pub enum Handled {
    Yes,
    /// It means what it does without Vim.
    No,
}

/// Where a movement leads.
struct Motion {
    to: usize,
    /// An operator takes the character there, too.
    inclusive: bool,
    /// An operator takes whole lines.
    lines: bool,
}

impl Vim {
    #[must_use]
    pub fn is_normal(&self) -> bool {
        self.normal
    }

    /// Write again, as at the start.
    pub fn insert(&mut self) {
        *self = Self { kept: std::mem::take(&mut self.kept), ..Self::default() };
    }

    pub fn key(&mut self, key: KeyEvent, editor: &mut TextArea) -> Handled {
        let shift = key.modifiers == KeyModifiers::SHIFT || key.modifiers.is_empty();
        if !self.normal {
            if key.code != KeyCode::Esc || !key.modifiers.is_empty() {
                return Handled::No;
            }
            self.normal = true;
            let (text, at) = (&*seen(editor), editor.cursor());
            let line = start_of_line(text, at);
            editor.set_cursor(left(text, at).max(line));
            return Handled::Yes;
        }
        match key.code {
            KeyCode::Char('r') if key.modifiers == KeyModifiers::CONTROL => {
                editor.redo();
                Handled::Yes
            }
            KeyCode::Char(c) if shift => {
                self.command(c, editor);
                Handled::Yes
            }
            // The first one takes back a command that was started, the next one is for the others.
            KeyCode::Esc if self.waiting.is_some() || self.count > 0 => {
                (self.waiting, self.count, self.outer) = (None, 0, 0);
                Handled::Yes
            }
            KeyCode::Backspace => {
                editor.set_cursor(left(&seen(editor), editor.cursor()));
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    fn command(&mut self, c: char, editor: &mut TextArea) {
        if let Some('r') = self.waiting {
            self.waiting = None;
            let count = std::mem::take(&mut self.count).max(1);
            let at = editor.cursor();
            let text = seen(editor);
            let line = &text[at..end_of_line(&text, at)];
            let end = line.grapheme_indices(true).nth(count - 1).map(|(n, g)| at + n + g.len());
            if let Some(end) = end {
                editor.replace_range(at..end, &c.to_string().repeat(count));
                editor.set_cursor(at + c.len_utf8() * (count - 1));
            }
            return;
        }
        if let Some(digit) = c.to_digit(10).filter(|d| *d > 0 || self.count > 0) {
            // More than this is a mistake.
            self.count = (self.count * 10 + digit as usize).min(10_000);
            return;
        }
        let count = std::mem::take(&mut self.count);
        match (self.waiting.take(), c) {
            (None, 'd' | 'c' | 'y' | 'g' | 'r') => {
                (self.waiting, self.outer) = (Some(c), count);
                if c == 'r' {
                    self.count = count;
                }
            }
            (Some('g'), 'g') => editor.set_cursor(line_start(&seen(editor), self.outer.max(1) - 1)),
            (Some(operator @ ('d' | 'c' | 'y')), c) => {
                let times = count.max(1) * std::mem::take(&mut self.outer).max(1);
                self.operate(operator, c, times, count > 0, editor);
            }
            (Some(_), _) => {}
            (None, c) => self.simple(c, count, editor),
        }
    }

    fn operate(&mut self, operator: char, c: char, times: usize, counted: bool, editor: &mut TextArea) {
        let (text, at) = (&*seen(editor), editor.cursor());
        let motion = match c {
            c if c == operator => {
                let to = repeat(times - 1, at, |at| next_line(text, at).unwrap_or(at));
                Motion { to, inclusive: false, lines: true }
            }
            // It changes the word and not the space behind it.
            'w' if operator == 'c' && text[at..].starts_with(|c: char| !c.is_whitespace()) => {
                Motion { to: repeat(times, at, |at| end_of_word(text, at)), inclusive: true, lines: false }
            }
            c => match motion(text, at, c, times, counted) {
                Some(motion) => motion,
                None => return,
            },
        };
        let range = range(text, at, &motion);
        self.apply(operator, range, motion.lines, editor);
    }

    fn apply(&mut self, operator: char, range: Range<usize>, lines: bool, editor: &mut TextArea) {
        let text = &*seen(editor);
        self.kept = (editor.text()[range.clone()].trim_end_matches(if lines { '\n' } else { '\0' }).to_owned(), lines);
        match operator {
            'y' => editor.set_cursor(range.start),
            'd' if lines => {
                // The break before it goes if there is none behind it.
                let last = range.end == text.len() && !text[range.clone()].ends_with('\n');
                let start = if last { range.start.saturating_sub(1) } else { range.start };
                editor.replace_range(start..range.end, "");
                // More may be gone, because a mark goes as a whole.
                editor.set_cursor(start);
                let to = start_of_line(&seen(editor), editor.cursor());
                editor.set_cursor(to);
            }
            _ => {
                let end = if lines && text[range.clone()].ends_with('\n') { range.end - 1 } else { range.end };
                editor.replace_range(range.start..end, "");
                editor.set_cursor(range.start);
            }
        }
        self.normal = operator != 'c';
        self.stay(editor);
    }

    fn simple(&mut self, c: char, count: usize, editor: &mut TextArea) {
        let times = count.max(1);
        let (text, at) = (&*seen(editor), editor.cursor());
        let (start, end) = (start_of_line(text, at), end_of_line(text, at));
        match c {
            'i' => self.normal = false,
            'a' => {
                forward(editor, right(text, at).min(end));
                self.normal = false;
            }
            'I' => {
                editor.set_cursor(first_word(text, at));
                self.normal = false;
            }
            'A' => {
                editor.set_cursor(end);
                self.normal = false;
            }
            'o' | 'O' => {
                let (place, cursor) = if c == 'o' { (end, end + 1) } else { (start, start) };
                editor.replace_range(place..place, "\n");
                editor.set_cursor(cursor);
                self.normal = false;
            }
            'x' | 's' => {
                let to = repeat(times, at, |at| right(text, at)).min(end);
                self.apply(if c == 'x' { 'd' } else { 'c' }, at..to, false, editor);
            }
            'X' => {
                let from = repeat(times, at, |at| left(text, at)).max(start);
                self.apply('d', from..at, false, editor);
            }
            'D' => self.apply('d', at..end, false, editor),
            'C' => self.apply('c', at..end, false, editor),
            'Y' => self.operate('y', 'y', times, false, editor),
            'S' => self.operate('c', 'c', times, false, editor),
            'u' => {
                for _ in 0..times {
                    editor.undo();
                }
                self.stay(editor);
            }
            'p' | 'P' => self.put(c == 'p', times, editor),
            c => {
                if let Some(motion) = motion(text, at, c, times, count > 0) {
                    if motion.to > at {
                        forward(editor, motion.to);
                    } else {
                        editor.set_cursor(motion.to);
                    }
                    self.stay(editor);
                }
            }
        }
    }

    fn put(&self, after: bool, times: usize, editor: &mut TextArea) {
        let (kept, lines) = &self.kept;
        if kept.is_empty() && !lines {
            return;
        }
        // More than this is a mistake.
        let times = times.min(1 + LONGEST / (kept.len() + 1));
        let (text, at) = (&*seen(editor), editor.cursor());
        let end = end_of_line(text, at);
        if *lines {
            let all = vec![kept.as_str(); times].join("\n");
            if after {
                editor.replace_range(end..end, &format!("\n{all}"));
                editor.set_cursor(end + 1);
            } else {
                let start = start_of_line(text, at);
                editor.replace_range(start..start, &format!("{all}\n"));
                editor.set_cursor(start);
            }
        } else {
            let place = if after { right(text, at).min(end) } else { at };
            let all = kept.repeat(times);
            editor.replace_range(place..place, &all);
            editor.set_cursor(left(&seen(editor), place + all.len()));
        }
    }

    /// The cursor stands on a character and not behind the line.
    fn stay(&self, editor: &mut TextArea) {
        let (text, at) = (&*seen(editor), editor.cursor());
        if self.normal && at == end_of_line(text, at) {
            editor.set_cursor(left(text, at).max(start_of_line(text, at)));
        }
    }
}

/// The text in which a mark, whatever it stands for, is a part of one line.
fn seen(editor: &TextArea) -> String {
    let mut text = editor.text().to_owned();
    for mark in editor.elements() {
        let range = mark.range.clone();
        if text[range.clone()].contains('\n') {
            let part = text[range.clone()].replace('\n', "x");
            text.replace_range(range, &part);
        }
    }
    text
}

/// Move on, also past a mark, inside which the cursor cannot be.
fn forward(editor: &mut TextArea, to: usize) {
    let at = editor.cursor();
    editor.set_cursor(to);
    if editor.cursor() <= at {
        let end = editor.elements().iter().map(|e| &e.range).find(|r| r.contains(&at)).map_or(at, |r| r.end);
        editor.set_cursor(end);
    }
}

fn motion(text: &str, at: usize, c: char, times: usize, counted: bool) -> Option<Motion> {
    let (start, end) = (start_of_line(text, at), end_of_line(text, at));
    let (to, inclusive, lines) = match c {
        'h' => (repeat(times, at, |at| left(text, at)).max(start), false, false),
        'l' | ' ' => (repeat(times, at, |at| right(text, at)).min(end), false, false),
        'w' => (repeat(times, at, |at| next_word(text, at)), false, false),
        'b' => (repeat(times, at, |at| word_before(text, at)), false, false),
        'e' => (repeat(times, at, |at| end_of_word(text, at)), true, false),
        '0' => (start, false, false),
        '^' => (first_word(text, at), false, false),
        '$' => (end, false, false),
        'j' | 'k' => {
            let column = text[start..at].graphemes(true).count();
            let step = |at| if c == 'j' { next_line(text, at) } else { start_of_line(text, at).checked_sub(1) };
            let line = start_of_line(text, repeat(times, at, |at| step(at).unwrap_or(at)));
            if line == start {
                return None;
            }
            let found = text[line..end_of_line(text, line)].grapheme_indices(true).nth(column);
            (found.map_or(end_of_line(text, line), |(n, _)| line + n), false, true)
        }
        'G' if counted => (line_start(text, times - 1), false, true),
        'G' => (start_of_line(text, text.len()), false, true),
        _ => return None,
    };
    Some(Motion { to, inclusive, lines })
}

/// What an operator is about.
fn range(text: &str, at: usize, motion: &Motion) -> Range<usize> {
    let (from, to) = (at.min(motion.to), at.max(motion.to));
    if motion.lines {
        let end = end_of_line(text, to);
        return start_of_line(text, from)..(end + 1).min(text.len());
    }
    let to = if motion.inclusive { right(text, to) } else { to };
    // A word at the end of a line does not reach into the next one.
    let end = end_of_line(text, from);
    from..if to > end && !motion.inclusive { end.max(from) } else { to }
}

fn repeat(times: usize, at: usize, step: impl Fn(usize) -> usize) -> usize {
    let mut at = at;
    for _ in 0..times {
        let next = step(at);
        if next == at {
            break;
        }
        at = next;
    }
    at
}

fn left(text: &str, at: usize) -> usize {
    text[..at].grapheme_indices(true).next_back().map_or(0, |(n, _)| n)
}

fn right(text: &str, at: usize) -> usize {
    text[at..].graphemes(true).next().map_or(at, |g| at + g.len())
}

fn start_of_line(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |n| n + 1)
}

fn end_of_line(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |n| at + n)
}

fn next_line(text: &str, at: usize) -> Option<usize> {
    Some(end_of_line(text, at) + 1).filter(|n| *n <= text.len())
}

/// Where a line begins, or the last one if there are fewer.
fn line_start(text: &str, line: usize) -> usize {
    repeat(line, 0, |at| next_line(text, at).unwrap_or(at))
}

fn first_word(text: &str, at: usize) -> usize {
    let (start, end) = (start_of_line(text, at), end_of_line(text, at));
    text[start..end].find(|c: char| !c.is_whitespace()).map_or(end, |n| start + n)
}

/// Spaces, words, and everything else.
fn kind(c: char) -> u8 {
    if c.is_whitespace() { 0 } else { 1 + u8::from(!(c.is_alphanumeric() || c == '_')) }
}

/// Behind the characters of the same kind as the first one.
fn skip(text: &str, at: usize, wanted: impl Fn(u8) -> bool) -> usize {
    text[at..].find(|c| !wanted(kind(c))).map_or(text.len(), |n| at + n)
}

fn next_word(text: &str, at: usize) -> usize {
    let Some(first) = text[at..].chars().next().map(kind) else { return at };
    let end = if first == 0 { at } else { skip(text, at, |k| k == first) };
    skip(text, end, |k| k == 0)
}

fn end_of_word(text: &str, at: usize) -> usize {
    let start = skip(text, right(text, at), |k| k == 0);
    let Some(first) = text[start..].chars().next().map(kind) else { return at };
    left(text, skip(text, start, |k| k == first))
}

fn word_before(text: &str, at: usize) -> usize {
    let before = text[..at].trim_end();
    let Some(last) = before.chars().next_back().map(kind) else { return 0 };
    before.char_indices().rev().take_while(|(_, c)| kind(*c) == last).last().map_or(0, |(n, _)| n)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Type keys in normal mode, starting where `|` is, and show the text with the cursor.
    fn run(text: &str, keys: &str) -> String {
        let (mut vim, mut editor) = (Vim { normal: true, ..Vim::default() }, TextArea::new());
        let at = text.find('|').unwrap();
        editor.set_text(&text.replace('|', ""));
        editor.set_cursor(at);
        for c in keys.chars() {
            let key = KeyEvent::new(if c == '~' { KeyCode::Esc } else { KeyCode::Char(c) }, KeyModifiers::NONE);
            if vim.key(key, &mut editor) == Handled::No {
                editor.input(key);
            }
        }
        let mut shown = editor.text().to_owned();
        shown.insert(editor.cursor(), '|');
        shown
    }

    #[test]
    fn movements() {
        for (text, keys, wanted) in [
            ("|one two", "w", "one |two"),
            ("|one two", "e", "on|e two"),
            ("|one, two", "ww", "one, |two"),
            ("one two|", "b", "one |two"),
            ("one t|wo", "bb", "|one two"),
            ("one t|wo", "0", "|one two"),
            ("|one two", "$", "one tw|o"),
            ("  on|e", "^", "  |one"),
            ("|a\nbcd\ne", "jl", "a\nb|cd\ne"),
            ("ab|c\nd\nefg", "jj", "abc\nd\n|efg"),
            ("|a\nb\nc", "G", "a\nb\n|c"),
            ("a\nb\n|c", "gg", "|a\nb\nc"),
            ("|a\nb\nc", "2G", "a\n|b\nc"),
            ("|abcdef", "3l", "abc|def"),
            ("问|候语", "h", "|问候语"),
        ] {
            assert_eq!(run(text, keys), wanted, "{text:?} {keys}");
        }
    }

    #[test]
    fn changes() {
        for (text, keys, wanted) in [
            ("|one two three", "dw", "|two three"),
            ("|one two three", "2dw", "|three"),
            ("|one two three", "d2w", "|three"),
            ("one |two", "dw", "one| "),
            ("|one two", "cwsix~", "si|x two"),
            ("one |two", "db", "|two"),
            ("|one two", "de", "| two"),
            ("one\n|two\nthree", "dd", "one\n|three"),
            ("one\n|two", "dd", "|one"),
            ("|one\ntwo\nthree", "dj", "|three"),
            ("|one\ntwo", "ccx~", "|x\ntwo"),
            ("o|ne two", "D", "|o"),
            ("o|ne", "x", "o|e"),
            ("|one", "rx", "|xne"),
            ("|one", "~2x", "|e"),
            ("|one\ntwo", "yyjp", "one\ntwo\n|one"),
            ("|one two", "ywP", "one| one two"),
            ("|ab", "xp", "b|a"),
            ("|one", "ddihi~", "h|i"),
            ("|one", "Oz~", "|z\none"),
            ("|one", "oz~", "one\n|z"),
            ("|one", "A!~", "one|!"),
            ("|one two", "dwu", "|one two"),
            ("|one", "dz", "|one"),
        ] {
            assert_eq!(run(text, keys), wanted, "{text:?} {keys}");
        }
    }

    #[test]
    fn a_mark_is_one_character() {
        let paste = "问\n".repeat(20);
        let start = |keys: &str| {
            let (mut vim, mut editor) = (Vim { normal: true, ..Vim::default() }, TextArea::new());
            editor.set_text("a\nb");
            editor.set_cursor(3);
            editor.insert_element(&paste, xai_ratatui_textarea::ElementKind(1), None);
            editor.insert_str("z\n中中中中中中中中中中中中中中中中中中中中中中中中中中中中中中");
            for c in keys.chars() {
                vim.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), &mut editor);
            }
            (editor.text().to_owned(), editor.cursor())
        };
        let chinese = "中".repeat(30);
        assert_eq!(start("k0dd"), (format!("a\n{chinese}"), 2));
        assert_eq!(start("k$dd"), (format!("a\n{chinese}"), 2));
        assert_eq!(start("k0l").1, 3);
        assert_eq!(start("k0ll").1, 3 + paste.len());
        assert_eq!(start("k0lx").0, format!("a\nbz\n{chinese}"));
        assert_eq!(start("9999d9999d").0, format!("a\nb{paste}z"));
    }
}
