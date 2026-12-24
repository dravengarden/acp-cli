//! How an entry of the transcript looks.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use acp_cli_core::model::{Item, Level, ToolCall, ToolContent, ToolKind, ToolStatus};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use similar::{ChangeTag, TextDiff};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use xai_grok_markdown::{MarkdownRenderView, StreamingMarkdownRenderer, adapt_color, polarity_safe_syntax};

use crate::rows::{Link, Row, wrap};
use crate::theme::{Theme, color, syntax};

/// Rows of output shown before it is opened.
const OUTPUT: usize = 5;
/// Rows of a diff shown before it is opened.
const DIFF: usize = 30;
/// Rows of one part of a tool call shown at most.
const OPEN: usize = 2_000;
/// Above this many bytes a file is shown without syntax colors.
const COLORED: usize = 256 * 1024;

/// What an entry looks like depends on this besides its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub width: usize,
    pub open: bool,
    /// Without any limit. It is also open then.
    pub whole: bool,
    /// It is the last entry and the server is working.
    pub live: bool,
}

/// An entry that is ready to be drawn.
#[derive(Default)]
pub struct Rendered {
    pub rows: Vec<Row>,
    stream: Option<Stream>,
}

/// A message that still grows. Only its unfinished end is rendered again.
struct Stream {
    renderer: StreamingMarkdownRenderer,
    /// Bytes of the message that the renderer has.
    taken: usize,
    /// Lines that no longer change, and the rows they take.
    lines: usize,
    rows: usize,
}

impl Rendered {
    pub fn update(&mut self, item: &Item, look: Look, same_look: bool, theme: &Theme) {
        if let Item::Assistant { text } = item
            && look.live
        {
            if !same_look
                || self.stream.as_ref().is_none_or(|s| s.taken > text.len() || !text.is_char_boundary(s.taken))
            {
                self.rows.clear();
                self.stream = Some(Stream { renderer: renderer(look.width, theme), taken: 0, lines: 0, rows: 0 });
            }
            if let Some(stream) = &mut self.stream {
                stream.grow(text, look.width, &mut self.rows);
            }
            return;
        }
        self.stream = None;
        self.rows.clear();
        match item {
            Item::Assistant { text } => markdown(text, look.width, theme, &mut self.rows),
            Item::User { text } => user(text, look.width, theme, &mut self.rows),
            Item::Thought { text } => thought(text, look, theme, &mut self.rows),
            Item::Tool(call) => tool(call, look, theme, &mut self.rows),
            Item::Notice { level, text } => {
                let (mark, style) = match level {
                    Level::Info => ("· ", theme.dim),
                    Level::Warning => ("! ", theme.warning),
                    Level::Error => ("✗ ", theme.bad),
                };
                plain(text, look.width, style, (mark, "  "), style, &mut self.rows);
            }
        }
    }
}

fn renderer(width: usize, theme: &Theme) -> StreamingMarkdownRenderer {
    let mut renderer = StreamingMarkdownRenderer::new(theme.markdown, true);
    renderer.set_max_table_width(Some(width.saturating_sub(2)));
    renderer
}

impl Look {
    /// Rows of one part at most, if it is not open or if it is.
    fn limit(self, closed: usize) -> usize {
        match self {
            Self { whole: true, .. } => usize::MAX,
            Self { open: true, .. } => OPEN,
            _ => closed,
        }
    }
}

impl Stream {
    fn grow(&mut self, text: &str, width: usize, rows: &mut Vec<Row>) {
        self.renderer.push_and_render(&text[self.taken..], Some(syntax()));
        self.taken = text.len();
        rows.truncate(self.rows);
        let frozen = self.renderer.frozen_lines_count();
        let view = self.renderer.view();
        lines(&view, self.lines..frozen, width, rows);
        (self.lines, self.rows) = (frozen, rows.len());
        lines(&view, frozen..view.lines.len(), width, rows);
        // Empty lines at the end come and go while it grows.
        while rows.len() > self.rows && rows.last().is_some_and(|r| r.line.width() <= r.skip) {
            rows.pop();
        }
    }
}

fn markdown(text: &str, width: usize, theme: &Theme, rows: &mut Vec<Row>) {
    let mut renderer = renderer(width, theme);
    renderer.push(text);
    let view = renderer.finish(Some(syntax()));
    lines(&view, 0..view.lines.len(), width, rows);
    while rows.last().is_some_and(|r| r.line.width() <= r.skip) {
        rows.pop();
    }
}

fn lines(view: &MarkdownRenderView<'_>, range: std::ops::Range<usize>, width: usize, rows: &mut Vec<Row>) {
    let mut next = view.hyperlinks.partition_point(|l| l.line_index < range.start);
    for at in range {
        let mut links: Vec<Link> = Vec::new();
        while let Some(l) = view.hyperlinks.get(next).filter(|l| l.line_index == at) {
            links.push((l.column_range.clone(), Arc::from(l.url.as_str())));
            next += 1;
        }
        let from = rows.len();
        wrap(&view.lines[at], &links, width.saturating_sub(2), rows);
        for row in &mut rows[from..] {
            row.prefix(Span::raw("  "));
        }
    }
}

/// Text as it is, with one mark before the first row and another before the others.
fn plain(
    text: &str,
    width: usize,
    style: Style,
    marks: (&'static str, &'static str),
    mark: Style,
    rows: &mut Vec<Row>,
) {
    let from = rows.len();
    for line in text.trim_end_matches('\n').split('\n') {
        wrap(&Line::styled(line.to_owned(), style), &[], width.saturating_sub(2), rows);
    }
    for (n, row) in rows[from..].iter_mut().enumerate() {
        row.prefix(Span::styled(if n == 0 { marks.0 } else { marks.1 }, mark));
    }
}

fn user(text: &str, width: usize, theme: &Theme, rows: &mut Vec<Row>) {
    plain(text, width, Style::new(), ("› ", "  "), theme.accent.add_modifier(Modifier::BOLD), rows);
    for row in rows {
        row.fill = theme.user;
    }
}

fn thought(text: &str, look: Look, theme: &Theme, rows: &mut Vec<Row>) {
    let style = theme.dim.add_modifier(Modifier::ITALIC);
    let text = text.trim();
    if look.open {
        return plain(text, look.width, style, ("∴ ", "  "), theme.dim, rows);
    }
    // Rendering all of a long thought for a few rows would be waste.
    let mut tail = text.len().saturating_sub(look.width * 12);
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    if look.live {
        plain(&text[tail..], look.width, style, ("∴ ", "  "), theme.dim, rows);
        let hidden = rows.len().saturating_sub(3);
        rows.drain(..hidden);
        return;
    }
    let first = text.lines().next().unwrap_or_default().trim_matches(['*', '#', ' ']);
    let more = first.len() < text.len();
    plain(first, look.width, style, ("∴ ", "  "), theme.dim, rows);
    if rows.len() > 1 || more {
        rows.truncate(1);
        let row = &mut rows[0];
        shorten(&mut row.line, look.width.saturating_sub(2));
        row.line.push_span(Span::styled(" …", theme.dim));
    }
}

/// Cut a line at the end.
pub(crate) fn shorten(line: &mut Line<'static>, width: usize) {
    let mut left = width;
    for at in 0..line.spans.len() {
        let mut end = 0;
        for g in line.spans[at].content.graphemes(true) {
            if g.width() > left {
                line.spans[at].content.to_mut().truncate(end);
                line.spans.truncate(at + 1);
                return;
            }
            left -= g.width();
            end += g.len();
        }
    }
}

/// What was read is rarely interesting, unlike what a command says or an edit changes.
fn is_quiet(call: &ToolCall) -> bool {
    matches!(call.kind, ToolKind::Read | ToolKind::Search | ToolKind::Fetch) && call.status != ToolStatus::Failed
}

/// Whether an entry takes only a line or two, so that several can stand together.
pub(crate) fn is_brief(item: &Item) -> bool {
    matches!(item, Item::Tool(call) if call.content.is_empty() || is_quiet(call))
}

fn tool(call: &ToolCall, look: Look, theme: &Theme, rows: &mut Vec<Row>) {
    let (mark, style) = match call.status {
        ToolStatus::Pending => ("○ ", theme.dim),
        ToolStatus::Running => ("● ", theme.accent),
        ToolStatus::Paused => ("◌ ", theme.warning),
        ToolStatus::Done => ("● ", theme.good),
        ToolStatus::Failed => ("✗ ", theme.bad),
        ToolStatus::Cancelled => ("⊘ ", theme.dim),
    };
    let title = if call.title.is_empty() { "Tool call" } else { &call.title };
    let title = if call.kind == ToolKind::Execute { format!("$ {title}") } else { title.to_owned() };
    let bold = Style::new().add_modifier(Modifier::BOLD);
    plain(&title, look.width, bold, (mark, "  "), style, rows);
    if !look.open && rows.len() > 3 {
        rows.truncate(3);
        rows[2].line.push_span(Span::styled("…", theme.dim));
    }
    rows[0].spinner = call.status == ToolStatus::Running;

    let quiet = is_quiet(call);
    for content in &call.content {
        match content {
            ToolContent::Diff { path, old, new } => diff(path, old.as_deref().unwrap_or(""), new, look, theme, rows),
            ToolContent::Text { text } if look.open => {
                let from = rows.len();
                markdown(text, look.width.saturating_sub(2), theme, rows);
                rows[from..].iter_mut().for_each(|r| r.prefix(Span::raw("  ")));
            }
            ToolContent::Patch { text } => patch(text, look, theme, rows),
            ToolContent::Text { text } | ToolContent::Output { text, .. } if quiet && !look.open => {
                let count = text.lines().count();
                if count > 0 {
                    rows.push(note(&format!("{count} {}", if count == 1 { "line" } else { "lines" }), theme));
                }
            }
            ToolContent::Text { text } if text.contains("```") => {
                let fences = |l: &&str| !l.trim_start().starts_with("```");
                output(&text.lines().filter(fences).collect::<Vec<_>>().join("\n"), look, theme, rows);
            }
            ToolContent::Text { text } => output(text, look, theme, rows),
            ToolContent::Output { text, end, .. } => {
                output(text, look, theme, rows);
                rows.extend(end.as_ref().map(|end| note(end, theme)));
            }
        }
    }
}

fn note(text: &str, theme: &Theme) -> Row {
    let mut row = Row::new(Span::styled(format!("    {text}"), theme.dim));
    row.skip = row.line.width();
    row
}

/// The end of an output, because that is where a command tells how it went.
fn output(text: &str, look: Look, theme: &Theme, rows: &mut Vec<Row>) {
    let text = text.trim_end();
    if text.is_empty() {
        return;
    }
    let limit = look.limit(OUTPUT);
    let mut last: Vec<&str> = text.rsplit('\n').take(limit).collect();
    last.reverse();
    let shown = last.iter().map(|l| l.len() + 1).sum::<usize>();
    let hidden = if shown > text.len() { 0 } else { 1 + text[..text.len() - shown].matches('\n').count() };
    if hidden > 0 {
        rows.push(note(&format!("… {hidden} more {}", if hidden == 1 { "line" } else { "lines" }), theme));
    }
    let width = look.width.saturating_sub(4);
    for line in last {
        let from = rows.len();
        // One line can be a whole file. Its colors take room in the text, but not on the screen.
        let (chars, columns) = match look {
            Look { whole: true, .. } => (usize::MAX, usize::MAX),
            Look { open: true, .. } => (100_000, 20_000),
            _ => (width * 10, width * 2),
        };
        let end = line.char_indices().nth(chars).map_or(line.len(), |(at, _)| at);
        let mut shown = crate::ansi::line(&line[..end], theme.dim);
        let cut = shown.width() > columns;
        shorten(&mut shown, columns);
        if cut || end < line.len() {
            shown.push_span("…");
        }
        wrap(&shown, &[], width, rows);
        rows[from..].iter_mut().for_each(|r| r.prefix(Span::raw("    ")));
    }
}

fn diff(path: &str, old: &str, new: &str, look: Look, theme: &Theme, rows: &mut Vec<Row>) {
    let diff = TextDiff::configure().timeout(Duration::from_millis(100)).diff_lines(old, new);
    let groups = diff.grouped_ops(3);
    let count = |tag| groups.iter().flatten().flat_map(|op| diff.iter_changes(op)).filter(|c| c.tag() == tag).count();
    let digits = digits(old.lines().count().max(new.lines().count()));
    rows.push(summary(path, count(ChangeTag::Insert), count(ChangeTag::Delete), theme));
    let (old_colors, new_colors) = (highlight(path, old, theme), highlight(path, new, theme));
    let limit = rows.len().saturating_add(look.limit(DIFF));
    for (n, group) in groups.iter().enumerate() {
        if n > 0 {
            rows.push(note("⋮", theme));
        }
        for change in group.iter().flat_map(|op| diff.iter_changes(op)) {
            if rows.len() >= limit {
                return rows.push(note("… more changes", theme));
            }
            let (sign, at, colors) = match change.tag() {
                ChangeTag::Insert => ('+', change.new_index(), &new_colors),
                ChangeTag::Delete => ('-', change.old_index(), &old_colors),
                ChangeTag::Equal => (' ', change.new_index(), &new_colors),
            };
            let at = at.unwrap_or_default();
            let line = colors
                .get(at)
                .cloned()
                .unwrap_or_else(|| Line::from(change.value().trim_end_matches(['\r', '\n']).to_owned()));
            changed(sign, at + 1, digits, &line, look.width, theme, rows);
        }
    }
}

fn patch(text: &str, look: Look, theme: &Theme, rows: &mut Vec<Row>) {
    let files = crate::patch::read(text);
    if files.is_empty() {
        return output(text, look, theme, rows);
    }
    let limit = rows.len().saturating_add(look.limit(DIFF));
    for file in files {
        let count = |sign| file.hunks.iter().flat_map(|h| &h.lines).filter(|(s, _)| *s == sign).count();
        let path = file.new.or(file.old).unwrap_or_default();
        let name = match (file.old, file.new) {
            (Some(old), Some(new)) if old != new => format!("{old} → {new}"),
            _ => path.to_owned(),
        };
        rows.push(summary(&name, count('+'), count('-'), theme));
        let digits = digits(file.hunks.last().map_or(0, |h| h.old.max(h.new) + h.lines.len()));
        for (n, hunk) in file.hunks.iter().enumerate() {
            if n > 0 {
                rows.push(note("⋮", theme));
            }
            // Only a part of the file is known, but that is mostly enough to color it.
            let side = |without: char| {
                let lines = hunk.lines.iter().filter(|(sign, _)| *sign != without);
                highlight(path, &lines.fold(String::new(), |all, (_, line)| all + line + "\n"), theme)
            };
            let (old_colors, new_colors) = (side('+'), side('-'));
            let (mut old, mut new) = (0, 0);
            for (sign, line) in &hunk.lines {
                if rows.len() >= limit {
                    return rows.push(note("… more changes", theme));
                }
                let (colors, at, number) =
                    if *sign == '-' { (&old_colors, old, hunk.old + old) } else { (&new_colors, new, hunk.new + new) };
                let line = colors.get(at).cloned().unwrap_or_else(|| Line::raw((*line).to_owned()));
                changed(*sign, number, digits, &line, look.width, theme, rows);
                old += usize::from(*sign != '+');
                new += usize::from(*sign != '-');
            }
        }
    }
}

fn digits(number: usize) -> usize {
    number.max(1).ilog10() as usize + 1
}

/// The line above the changes to a file.
fn summary(path: &str, added: usize, removed: usize, theme: &Theme) -> Row {
    Row::new(Line::from(vec![
        Span::raw("    "),
        Span::styled(path.to_owned(), theme.dim),
        Span::styled(format!(" +{added}"), theme.good),
        Span::styled(format!(" -{removed}"), theme.bad),
    ]))
}

/// One line of a file with its number.
fn changed(
    sign: char,
    number: usize,
    digits: usize,
    line: &Line<'static>,
    width: usize,
    theme: &Theme,
    rows: &mut Vec<Row>,
) {
    let (fill, style) = match sign {
        '+' => (theme.added, theme.good),
        '-' => (theme.removed, theme.bad),
        _ => (Style::new(), theme.dim),
    };
    let mark = format!("    {number:>digits$} {sign} ");
    let blank = " ".repeat(mark.len());
    let from = rows.len();
    wrap(line, &[], width.saturating_sub(mark.len()), rows);
    for (n, row) in rows[from..].iter_mut().enumerate() {
        row.prefix(Span::styled(if n == 0 { mark.clone() } else { blank.clone() }, style));
        row.fill = fill;
    }
}

/// The lines of a file in the colors of its language. Empty if that is unknown.
fn highlight(path: &str, text: &str, theme: &Theme) -> Vec<Line<'static>> {
    if text.len() > COLORED {
        return Vec::new();
    }
    let syntax = syntax();
    let Some(mut highlighter) = syntax.highlight_lines_by_file_path(Path::new(path)) else { return Vec::new() };
    let mut lines = Vec::new();
    for line in text.split_inclusive('\n') {
        let Ok(parts) = highlighter.highlight_line(line, &syntax.syntax_set) else { return Vec::new() };
        let spans = parts.into_iter().map(|(style, text)| {
            let c = style.foreground;
            // Comments are too dark to be read on a tint.
            if !polarity_safe_syntax() && c.r.max(c.g).max(c.b) < 0xa0 {
                return Span::styled(text.trim_end_matches(['\r', '\n']).to_owned(), theme.dim);
            }
            let fg = adapt_color(anstyle::RgbColor(c.r, c.g, c.b).into());
            let style = fg.map_or_else(Style::new, |c| Style::new().fg(color(c)));
            Span::styled(text.trim_end_matches(['\r', '\n']).to_owned(), style)
        });
        lines.push(spans.collect());
    }
    lines
}
