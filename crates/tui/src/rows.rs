//! Lines cut to the width of the screen.

use std::borrow::Cow;
use std::num::NonZeroU16;
use std::ops::Range;
use std::sync::Arc;

use acp_cli_core::text::clean;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Columns of a line that lead somewhere.
pub type Link = (Range<usize>, Arc<str>);

/// One row on the screen.
#[derive(Debug, Clone, Default)]
pub struct Row {
    pub line: Line<'static>,
    /// Columns at the start that are decoration and not part of the text.
    pub skip: usize,
    /// It continues the row above, so that copying joins the two.
    pub soft: bool,
    /// The first column shows that work is going on.
    pub spinner: bool,
    /// Style for the whole width.
    pub fill: Style,
    pub links: Vec<Link>,
}

impl Row {
    #[must_use]
    pub fn new(line: impl Into<Line<'static>>) -> Self {
        Self { line: line.into(), ..Self::default() }
    }

    /// The text between two columns, without decoration.
    #[must_use]
    pub fn text(&self, columns: Range<usize>) -> String {
        let (mut out, mut x) = (String::new(), 0);
        for g in self.line.spans.iter().flat_map(|s| s.content.graphemes(true)) {
            if x >= self.skip && columns.contains(&x) {
                out.push_str(g);
            }
            x += g.width();
        }
        out
    }

    /// Draw it into an area of one row. `links` marks them for the terminal, so that it can open them.
    pub(crate) fn draw(&self, area: Rect, buf: &mut Buffer, links: bool) {
        buf.set_style(area, self.fill);
        buf.set_line(area.x, area.y, &self.line, area.width);
        for (columns, to) in self.links.iter().filter(|(_, to)| links && is_web(to)) {
            let mut x = columns.start;
            while x < columns.end.min(usize::from(area.width)) {
                let Some(cell) = u16::try_from(x).ok().and_then(|x| buf.cell_mut((area.x + x, area.y))) else { break };
                let width = u16::try_from(cell.symbol().width()).unwrap_or(1).max(1);
                // Each cell has it, because the terminal may be sent any part of a row.
                let symbol = format!("{}{}{CLOSE}", open_link(to), cell.symbol());
                cell.set_symbol(&symbol);
                if let Some(width) = NonZeroU16::new(width) {
                    cell.set_diff_option(CellDiffOption::ForcedWidth(width));
                }
                x += usize::from(width);
            }
        }
    }

    /// Put something before the text.
    pub(crate) fn prefix(&mut self, prefix: Span<'static>) {
        let width = prefix.width();
        self.line.spans.insert(0, prefix);
        self.skip += width;
        for (columns, _) in &mut self.links {
            *columns = columns.start + width..columns.end + width;
        }
    }
}

/// Ends a link for the terminal.
pub const CLOSE: &str = "\u{1b}]8;;\u{1b}\\";

/// Starts a link for the terminal. Parts with the same name belong together, also over several rows.
pub fn open_link(to: &str) -> String {
    let name = to.bytes().fold(5381_u32, |hash, b| hash.wrapping_mul(33) ^ u32::from(b));
    format!("\u{1b}]8;id={name:x};{to}\u{1b}\\")
}

/// Whether the terminal may get it. It must not contain anything that ends the sequence.
pub fn is_web(to: &str) -> bool {
    let is_web = ["https://", "http://"].iter().any(|s| to.get(..s.len()).is_some_and(|a| a.eq_ignore_ascii_case(s)));
    is_web && to.len() <= 2_000 && to.bytes().all(|b| b.is_ascii_graphic())
}

struct Cell<'a> {
    text: &'a str,
    width: usize,
    style: Style,
    link: Option<usize>,
}

impl Cell<'_> {
    fn is_space(&self) -> bool {
        self.text == " "
    }
}

/// Whether a line may be cut between two cells. Chinese and Japanese have no spaces, but some of their punctuation must not
/// start or end a line.
fn may_cut(a: &Cell, b: &Cell) -> bool {
    const NOT_FIRST: &str = "，。、；：？！）】》」』〉”’…—～·,.;:?!)]}%";
    const NOT_LAST: &str = "（【《「『〈“‘([{";
    if a.is_space() {
        return !b.is_space();
    }
    (a.width > 1 || b.width > 1) && !b.is_space() && !NOT_FIRST.contains(b.text) && !NOT_LAST.contains(a.text)
}

/// Where the text of a line starts after its indentation and list marker, as cells.
fn hang(cells: &[Cell]) -> usize {
    let spaces = cells.iter().take_while(|c| c.is_space()).count();
    let rest = &cells[spaces..];
    let digits = rest.iter().take_while(|c| c.text.chars().all(|c| c.is_ascii_digit())).count();
    let marker = match rest.get(digits).map(|c| c.text) {
        Some("." | ")") if (1..=4).contains(&digits) => digits + 1,
        Some("-" | "*" | "+" | "•" | "◦" | "▪" | "│" | "☐" | "☑" | "✓") if digits == 0 => 1,
        _ => return spaces,
    };
    if rest.get(marker).is_some_and(Cell::is_space) { spaces + marker + 1 } else { spaces }
}

/// Cut a line into rows. Everything but tabs stays in the rows, so joining them gives the line back.
pub fn wrap(line: &Line<'_>, links: &[Link], width: usize, out: &mut Vec<Row>) {
    let width = width.max(1);
    let base = line.style;
    // Markdown can write a control character as an entity, so that it was not there when the text came in.
    if line.spans.iter().any(|s| matches!(clean(&s.content), Cow::Owned(_))) {
        let spans = line.spans.iter().map(|s| Span::styled(clean(&s.content).into_owned(), s.style));
        return wrap(&Line::from(spans.collect::<Vec<_>>()).style(base), links, width, out);
    }
    let has_tab = line.spans.iter().any(|s| s.content.contains('\t'));
    if !has_tab && line.width() <= width {
        let spans =
            line.spans.iter().map(|s| Span::styled(s.content.clone().into_owned(), s.style)).collect::<Vec<_>>();
        out.push(Row { line: Line::from(spans).style(base), links: links.to_vec(), ..Row::default() });
        return;
    }

    let mut cells: Vec<Cell> = Vec::new();
    let mut column = 0;
    for span in &line.spans {
        for text in span.content.graphemes(true) {
            let target = links.iter().position(|(columns, _)| columns.contains(&column));
            if text == "\t" {
                for _ in 0..4 - column % 4 {
                    cells.push(Cell { text: " ", width: 1, style: span.style, link: target });
                    column += 1;
                }
                continue;
            }
            cells.push(Cell { text, width: text.width(), style: span.style, link: target });
            column += text.width();
        }
    }

    let hanging = hang(&cells);
    let hanging_width = cells[..hanging].iter().map(|c| c.width).sum::<usize>();
    let hanging = if hanging_width * 2 > width { 0 } else { hanging };
    let (mut start, mut cut, mut x) = (0, 0, 0);
    for at in 0..cells.len() {
        if at > start && may_cut(&cells[at - 1], &cells[at]) {
            cut = at;
        }
        // Spaces at the end may stand outside.
        if x + cells[at].width > width && !cells[at].is_space() && at > start {
            // A cut inside the indentation would repeat it forever.
            let end = if cut > start && (start > 0 || cut > hanging) { cut } else { at };
            out.push(row(&cells, start..end, hanging, links, base));
            (start, cut) = (end, end);
            x = hanging_width * usize::from(hanging > 0) + cells[end..at].iter().map(|c| c.width).sum::<usize>();
        }
        x += cells[at].width;
    }
    out.push(row(&cells, start..cells.len(), hanging, links, base));
}

fn row(cells: &[Cell], range: Range<usize>, hanging: usize, links: &[Link], base: Style) -> Row {
    let soft = range.start > 0;
    let mut row = Row { soft, ..Row::default() };
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut x = 0;
    if soft && hanging > 0 {
        // The mark of a quotation goes on, that of a list does not.
        let indent: String =
            cells[..hanging].iter().map(|c| if c.text == "│" { "│".into() } else { " ".repeat(c.width) }).collect();
        x = indent.width();
        spans.push(Span::styled(indent, cells[0].style));
        row.skip = x;
    }
    let indents = spans.len();
    for cell in &cells[range] {
        let own = spans.len() > indents;
        match spans.last_mut() {
            Some(last) if own && last.style == cell.style => {
                last.content.to_mut().push_str(cell.text);
            }
            _ => spans.push(Span::styled(cell.text.to_owned(), cell.style)),
        }
        if let Some(link) = cell.link {
            match row.links.last_mut() {
                Some((columns, to)) if columns.end == x && Arc::ptr_eq(to, &links[link].1) => columns.end += cell.width,
                _ => row.links.push((x..x + cell.width, links[link].1.clone())),
            }
        }
        x += cell.width;
    }
    row.line = Line::from(spans).style(base);
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(text: &str, width: usize) -> Vec<String> {
        let mut rows = Vec::new();
        wrap(&Line::from(text.to_owned()), &[], width, &mut rows);
        let joined: String = rows.iter().map(|r| r.text(0..usize::MAX)).collect();
        assert_eq!(joined, text.replace('\t', "    "), "nothing is lost");
        rows.iter().map(|r| r.line.to_string().trim_end().to_owned()).collect()
    }

    #[test]
    fn words_stay_whole() {
        assert_eq!(cut("one two three four", 9), ["one two", "three", "four"]);
        assert_eq!(cut("a verylongword", 6), ["a", "verylo", "ngword"]);
    }

    #[test]
    fn chinese_is_cut_anywhere_but_before_its_punctuation() {
        assert_eq!(cut("问候语少了一个逗号", 8), ["问候语少", "了一个逗", "号"]);
        assert_eq!(cut("问候语少，了", 8), ["问候语", "少，了"]);
        assert_eq!(cut("用 cargo test 运行", 10), ["用 cargo", "test 运行"]);
    }

    #[test]
    fn lists_hang() {
        assert_eq!(cut("1. one two three", 9), ["1. one", "   two", "   three"]);
        assert_eq!(cut("  - ab cd ef", 8), ["  - ab", "    cd", "    ef"]);
    }

    #[test]
    fn wide_characters_fit_in_one_column() {
        assert_eq!(cut("问题", 1), ["问", "题"]);
    }

    #[test]
    fn what_controls_the_terminal_is_removed() {
        let mut rows = Vec::new();
        wrap(&Line::from("a\u{1b}]52;c;cHduZWQ=\u{7}b\u{1b}"), &[], 80, &mut rows);
        assert_eq!(rows[0].line.to_string(), "ab");
    }

    #[test]
    fn links_follow_their_text() {
        let mut rows = Vec::new();
        let to: Arc<str> = "https://example.com".into();
        wrap(&Line::from("see the long guide now"), &[(4..18, to)], 12, &mut rows);
        let shown: Vec<_> = rows.iter().flat_map(|r| r.links.iter().map(|(c, _)| r.text(c.clone()))).collect();
        assert_eq!(shown, ["the long ", "guide"]);
    }
}
