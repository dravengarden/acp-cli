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
    fn progress_lines_are_kept_apart() {
        assert_eq!(clean("10%\r20%\r\ndone\r"), "10%\n20%\ndone");
    }

    #[test]
    fn hidden_characters_are_shown() {
        assert_eq!(reveal("rm \u{202e}txt\u{200b}"), "rm <U+202E>txt<U+200B>");
    }
}
