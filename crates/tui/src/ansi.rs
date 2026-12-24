//! Colors that the output of a command brings along.

use anstyle::{Ansi256Color, RgbColor};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use xai_grok_markdown::{ColorLevel, adapt_color, get_color_level};

use crate::theme::color;

/// Read the sequences that `acp_cli_core::text::append_output` leaves in a line. Nothing of them gets into the result.
pub fn line(text: &str, base: Style) -> Line<'static> {
    if !text.contains('\u{1b}') {
        return Line::styled(text.to_owned(), base);
    }
    let mut spans = Vec::new();
    let mut style = Style::new();
    for (n, part) in text.split('\u{1b}').enumerate() {
        let mut shown = part;
        if n > 0 {
            let end = part.find(|c: char| !matches!(c, '[' | ';' | ':') && !c.is_ascii_digit());
            // Without an end the rest has not arrived yet.
            let Some(end) = end else { continue };
            if part[end..].starts_with('m') && part.starts_with('[') {
                style = change(style, &part[1..end]);
                shown = &part[end + 1..];
            }
        }
        if !shown.is_empty() {
            spans.push(Span::styled(shown.to_owned(), style));
        }
    }
    Line::from(spans).style(base)
}

fn change(mut style: Style, parameters: &str) -> Style {
    // `38:2::1:2:3` and `38;2;1;2;3` say the same.
    let mut fields = parameters.split(';');
    while let Some(field) = fields.next() {
        let (code, rest) = field.split_once(':').map_or((field, None), |(code, rest)| (code, Some(rest)));
        let code: u8 = if code.is_empty() { 0 } else { code.parse().unwrap_or(u8::MAX) };
        style = match code {
            0 => Style::new(),
            1 => style.add_modifier(Modifier::BOLD),
            2 => style.add_modifier(Modifier::DIM),
            3 => style.add_modifier(Modifier::ITALIC),
            4 if rest == Some("0") => style.remove_modifier(Modifier::UNDERLINED),
            4 => style.add_modifier(Modifier::UNDERLINED),
            7 => style.add_modifier(Modifier::REVERSED),
            9 => style.add_modifier(Modifier::CROSSED_OUT),
            22 => style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style.remove_modifier(Modifier::ITALIC),
            24 => style.remove_modifier(Modifier::UNDERLINED),
            27 => style.remove_modifier(Modifier::REVERSED),
            29 => style.remove_modifier(Modifier::CROSSED_OUT),
            30..=37 => foreground(style, basic(code - 30)),
            90..=97 => foreground(style, basic(code - 82)),
            40..=47 => background(style, basic(code - 40)),
            100..=107 => background(style, basic(code - 92)),
            39 => Style { fg: None, ..style },
            49 => Style { bg: None, ..style },
            38 | 48 => {
                let found = match rest {
                    Some(rest) => {
                        let values: Vec<&str> = rest.split(':').collect();
                        // The color space may be given, and is mostly empty.
                        let skip = usize::from(values.len() > 4 && values[0] == "2");
                        extended(
                            &mut values.into_iter().enumerate().filter(|(n, _)| *n != skip || skip == 0).map(|v| v.1),
                        )
                    }
                    None => extended(&mut fields),
                };
                if code == 38 { foreground(style, found) } else { background(style, found) }
            }
            _ => style,
        };
    }
    style
}

fn foreground(style: Style, color: Option<Color>) -> Style {
    Style { fg: color.or(style.fg), ..style }
}

fn background(style: Style, color: Option<Color>) -> Style {
    Style { bg: color.or(style.bg), ..style }
}

/// One of the sixteen colors of the terminal.
fn basic(index: u8) -> Option<Color> {
    (get_color_level() != ColorLevel::None).then_some(Color::Indexed(index))
}

fn extended<'a>(values: &mut impl Iterator<Item = &'a str>) -> Option<Color> {
    let mut next = || values.next()?.parse::<u8>().ok();
    match next()? {
        5 => match next()? {
            index @ 0..16 => basic(index),
            index => adapt_color(Ansi256Color(index).into()).map(color),
        },
        2 => adapt_color(RgbColor(next()?, next()?, next()?).into()).map(color),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<(String, Style)> {
        line(text, Style::new()).spans.into_iter().map(|s| (s.content.into_owned(), s.style)).collect()
    }

    #[test]
    fn colors_become_styles() {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        assert_eq!(
            read("a\u{1b}[1mb\u{1b}[mc"),
            [("a".into(), Style::new()), ("b".into(), bold), ("c".into(), Style::new())]
        );
        if get_color_level() != ColorLevel::None {
            assert_eq!(read("\u{1b}[31mx")[0].1.fg, Some(Color::Indexed(1)));
            assert_eq!(read("\u{1b}[1;97;44mx")[0].1, bold.fg(Color::Indexed(15)).bg(Color::Indexed(4)));
            assert_eq!(read("\u{1b}[38;5;9;1mx")[0].1, bold.fg(Color::Indexed(9)));
            assert_eq!(read("\u{1b}[38:2::1:2:3mx"), read("\u{1b}[38;2;1;2;3mx"));
            assert_eq!(read("\u{1b}[31;39mx")[0].1, Style::new());
        }
    }

    #[test]
    fn nothing_of_a_sequence_is_shown() {
        for (text, wanted) in [("a\u{1b}", "a"), ("a\u{1b}[31", "a"), ("\u{1b}[99999mb", "b"), ("\u{1b}[38;5mb", "b")] {
            assert_eq!(line(text, Style::new()).to_string(), wanted);
        }
    }
}
