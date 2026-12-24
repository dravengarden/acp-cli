//! Cleaning of text that comes from a server.

use std::borrow::Cow;
use std::fmt::Write as _;

/// Remove everything that could control a terminal: escape sequences and control characters except newline and tab.
///
/// A sequence that is split between two pieces of a stream loses its escape character, so it is harmless, and at worst its
/// remaining letters stay visible.
#[must_use]
pub fn clean(text: &str) -> Cow<'_, str> {
    if !text.chars().any(is_control) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.peek() {
                Some('[') => {
                    chars.next();
                    skip_csi(&mut chars);
                }
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    chars.next();
                    skip_string(&mut chars);
                }
                Some('(' | ')' | '*' | '+' | '#' | '%') => {
                    chars.next();
                    chars.next();
                }
                Some(c) if ('0'..='~').contains(c) => {
                    chars.next();
                }
                _ => {}
            },
            '\u{9b}' => skip_csi(&mut chars),
            // A lone carriage return usually redraws a line. Keep what follows on a line of its own.
            '\r' => {
                if chars.peek().is_some_and(|c| *c != '\n') {
                    out.push('\n');
                }
            }
            c if is_control(c) => {}
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// Add to the output of a command. It is cleaned, but keeps the sequences that set colors, `ESC [ … m`, whole.
///
/// At its end there may be the start of a sequence, which the next piece completes. Whoever shows the text has to understand
/// or remove both.
pub fn append_output(out: &mut String, more: &str) {
    let mut from = out.len().saturating_sub(LONGEST_COLOR);
    while !out.is_char_boundary(from) {
        from += 1;
    }
    let started = out[from..].rfind('\u{1b}').map(|at| from + at).filter(|at| color(&out[*at..]) == Color::Started);
    let held = started.map(|at| out.split_off(at));
    let joined = held.map(|held| held + more);
    let mut rest = joined.as_deref().unwrap_or(more);
    let mut from = 0;
    while let Some(at) = rest[from..].find('\u{1b}').map(|at| from + at) {
        let len = match color(&rest[at..]) {
            Color::None => {
                from = at + 1;
                continue;
            }
            Color::Started => rest.len() - at,
            Color::Whole(len) => len,
        };
        let (before, after) = (&rest[..at], &rest[at + len..]);
        out.push_str(&clean(before));
        // `clean` keeps the lines of a progress display apart only if it sees what follows.
        if before.ends_with('\r') && !after.is_empty() && !after.starts_with(['\n', '\r']) {
            out.push('\n');
        }
        out.push_str(&rest[at..at + len]);
        (rest, from) = (after, 0);
    }
    out.push_str(&clean(rest));
}

/// No real sequence for a color is longer.
const LONGEST_COLOR: usize = 64;

#[derive(PartialEq, Eq)]
enum Color {
    None,
    /// The text ends before the sequence does.
    Started,
    /// Its length in bytes.
    Whole(usize),
}

/// What a text that begins with an escape character begins with.
fn color(text: &str) -> Color {
    let bytes = text.as_bytes();
    match bytes.get(1) {
        None => return Color::Started,
        Some(b'[') => {}
        Some(_) => return Color::None,
    }
    let parameters = bytes[2..].iter().take_while(|b| b.is_ascii_digit() || matches!(b, b';' | b':')).count();
    match bytes.get(2 + parameters) {
        _ if parameters > LONGEST_COLOR - 3 => Color::None,
        None => Color::Started,
        Some(b'm') => Color::Whole(parameters + 3),
        Some(_) => Color::None,
    }
}

/// Like [`clean`], for commands, paths and addresses a person decides about: characters that hide or reorder text become
/// visible as `<U+202E>`.
#[must_use]
pub fn reveal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in clean(text).chars() {
        if is_invisible(c) {
            let _ = write!(out, "<U+{:04X}>", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

fn is_control(c: char) -> bool {
    c.is_control() && c != '\n' && c != '\t'
}

fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
        | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

fn skip_csi(chars: &mut Chars<'_>) {
    while let Some(c) = chars.next_if(|c| (' '..='~').contains(c)) {
        if ('@'..='~').contains(&c) {
            return;
        }
    }
}

/// Up to the terminator, but not beyond the line: an unterminated sequence must not swallow a whole message.
fn skip_string(chars: &mut Chars<'_>) {
    while let Some(c) = chars.next_if(|c| *c != '\n') {
        match c {
            '\u{7}' | '\u{9c}' => return,
            '\u{1b}' => {
                chars.next_if_eq(&'\\');
                return;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_untouched() {
        assert!(matches!(clean("a\tb\n中文 👩‍👩‍👧"), Cow::Borrowed(_)));
    }

    #[test]
    fn control_sequences_disappear() {
        assert_eq!(clean("\u{1b}[31mred\u{1b}[0m"), "red");
        assert_eq!(clean("\u{1b}]52;c;cGF3bmVk\u{7}ok"), "ok");
        assert_eq!(clean("\u{1b}]0;title\u{1b}\\ok"), "ok");
        assert_eq!(clean("\u{9b}2Jok\u{8}\u{0}"), "ok");
        assert_eq!(clean("\u{1b}]unterminated\nnext"), "\nnext");
        assert_eq!(clean("\u{1b}(Bok\u{1b}c"), "ok");
    }

    #[test]
    fn no_escape_survives_a_split() {
        let whole = "a\u{1b}[2Jb\u{1b}]52;c;eA==\u{7}c";
        for at in 0..=whole.len() {
            if whole.is_char_boundary(at) {
                let joined = format!("{}{}", clean(&whole[..at]), clean(&whole[at..]));
                assert!(!joined.chars().any(is_control), "{joined:?}");
            }
        }
    }

    #[test]
    fn output_keeps_its_colors_and_nothing_else() {
        let whole = "a\u{1b}[1;32mok\u{1b}[0m\u{1b}[2J \u{1b}]52;c;eA==\u{7}\u{1b}[38:5:9mx\u{1b}[m中\u{1b}[31";
        let wanted = "a\u{1b}[1;32mok\u{1b}[0m \u{1b}[38:5:9mx\u{1b}[m中\u{1b}[31";
        let mut out = String::new();
        append_output(&mut out, whole);
        assert_eq!(out, wanted);
        // However it is split, nothing gets in that is not a color.
        for at in (0..=whole.len()).filter(|at| whole.is_char_boundary(*at)) {
            let mut out = String::new();
            append_output(&mut out, &whole[..at]);
            append_output(&mut out, &whole[at..]);
            for (at, _) in out.match_indices('\u{1b}') {
                assert!(color(&out[at..]) != Color::None, "{out:?}");
            }
            assert!(!out.replace('\u{1b}', "").chars().any(is_control), "{out:?}");
        }
        let mut out = String::new();
        append_output(&mut out, "10%\r\u{1b}[32m20%\u{1b}[0m\r\n");
        assert_eq!(out, "10%\n\u{1b}[32m20%\u{1b}[0m\n");
        let mut out = String::new();
        append_output(&mut out, &format!("\u{1b}[{}m", "1;".repeat(99)));
        assert!(!out.contains('\u{1b}'));
    }

    #[test]
    fn progress_lines_are_kept_apart() {
        assert_eq!(clean("10%\r20%\r\ndone\r"), "10%\n20%\ndone");
    }

    #[test]
    fn hidden_characters_are_shown() {
        assert_eq!(reveal("rm \u{202e}txt\u{200b}"), "rm <U+202E>txt<U+200B>");
    }
}
