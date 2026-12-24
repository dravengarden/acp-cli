//! The interface without a screen of its own: what is finished goes into the scrollback of the terminal, and the interface
//! has the rows below it.

use std::io::{self, Write};

use acp_cli_core::text::clean;
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{Print, PrintStyledContent};
use crossterm::terminal::{Clear, ClearType};
use ratatui::Viewport;
use ratatui::backend::IntoCrossterm as _;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::rows::{CLOSE, Row, is_web, open_link};

/// Where the interface is in the terminal.
#[derive(Debug, Default)]
pub struct Place {
    pub top: u16,
    pub height: u16,
    /// Columns and rows of the terminal when it was drawn last.
    pub size: (u16, u16),
}

impl Place {
    /// Start below the cursor. If the terminal does not say where that is, start with an empty screen.
    pub fn find(out: &mut impl Write) -> io::Result<Self> {
        let top = match crossterm::cursor::position() {
            Ok((0, row)) => row,
            Ok((_, row)) => {
                queue!(out, Print("\r\n"))?;
                (row + 1).min(crossterm::terminal::size()?.1.saturating_sub(1))
            }
            Err(_) => {
                queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
                0
            }
        };
        Ok(Self { top, height: 0, size: crossterm::terminal::size()? })
    }

    /// Until it has made room.
    pub fn viewport(&self) -> Viewport {
        Viewport::Fixed(Rect::new(0, self.top, self.size.0, 1))
    }

    /// Print rows where the interface is, and give it `height` rows below them. It has to be drawn again.
    pub fn make_room(&mut self, out: &mut impl Write, rows: &[Row], height: u16, links: bool) -> io::Result<Rect> {
        let (columns, screen) = self.size;
        queue!(out, MoveTo(0, self.top), Clear(ClearType::FromCursorDown))?;
        for row in rows {
            print(out, row, usize::from(columns), links)?;
        }
        // The terminal moves everything up when it gets a new line at its end.
        for _ in 1..height {
            queue!(out, Print("\r\n"))?;
        }
        let end = u16::try_from(rows.len()).unwrap_or(u16::MAX).saturating_add(self.top);
        self.top = end.min(screen.saturating_sub(1)).min(screen.saturating_sub(height));
        self.height = height;
        Ok(Rect::new(0, self.top, columns, height))
    }

    /// Take the interface away, so that something else can go on where it was.
    pub fn leave(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.height = 0;
        queue!(out, MoveTo(0, self.top), Clear(ClearType::FromCursorDown))
    }

    /// The rows are no longer where they were, because the terminal has another size.
    pub fn clear(&mut self, out: &mut impl Write, size: (u16, u16)) -> io::Result<()> {
        *self = Self { top: 0, height: 0, size };
        queue!(out, MoveTo(0, 0), Clear(ClearType::All))
    }
}

/// Exactly one row: what does not fit would make the terminal start another one, which nobody has counted.
fn print(out: &mut impl Write, row: &Row, columns: usize, links: bool) -> io::Result<()> {
    let fill = Style::new().patch(row.fill);
    if fill.bg.is_some() {
        // The background goes on to the edge without spaces that would be copied. A full line must not be cleared after it.
        let sequence = fill.into_crossterm().apply("\u{1b}[K").to_string();
        queue!(out, Print(sequence))?;
    }
    let link = |x: usize| row.links.iter().find(|(c, to)| links && c.contains(&x) && is_web(to)).map(|(_, to)| to);
    let mut x = 0;
    'row: for span in &row.line.spans {
        let style = fill.patch(row.line.style).patch(span.style).into_crossterm();
        let mut start = (0, link(x));
        for (at, g) in span.content.grapheme_indices(true) {
            if x + g.width() > columns {
                part(out, &span.content[start.0..at], style, start.1)?;
                break 'row;
            }
            let now = link(x);
            if now != start.1 {
                part(out, &span.content[start.0..at], style, start.1)?;
                start = (at, now);
            }
            x += g.width();
        }
        part(out, &span.content[start.0..], style, start.1)?;
    }
    queue!(out, Print("\r\n"))
}

fn part(
    out: &mut impl Write,
    text: &str,
    style: crossterm::style::ContentStyle,
    link: Option<&std::sync::Arc<str>>,
) -> io::Result<()> {
    // Nothing draws this into cells, which would drop what controls the terminal.
    let text = clean(text);
    if text.is_empty() {
        return Ok(());
    }
    if let Some(to) = link {
        queue!(out, Print(open_link(to)))?;
    }
    queue!(out, PrintStyledContent(style.apply(text)))?;
    if link.is_some() {
        queue!(out, Print(CLOSE))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(row: &Row, columns: u16) -> String {
        let mut place = Place { size: (columns, 10), ..Place::default() };
        let mut out = Vec::new();
        place.make_room(&mut out, std::slice::from_ref(row), 1, true).unwrap();
        assert_eq!(place.top, 1);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_row_cannot_control_the_terminal() {
        let out = printed(&Row::new("a\u{1b}]52;c;cHduZWQ=\u{7}\u{9b}2Jb"), 80);
        assert!(!out.contains("52;c") && !out.contains(['\u{7}', '\u{9b}']), "{out:?}");
    }

    #[test]
    fn a_row_stays_one_row() {
        assert!(printed(&Row::new("aaaaaaaa bbbbbbbbb  "), 18).contains("bbbbbbbbb"));
        assert!(!printed(&Row::new("aaaaaaaa bbbbbbbbb  "), 18).contains("bbbbbbbbb "));
        assert!(!printed(&Row::new("问候语"), 5).contains('语'));
    }
}
