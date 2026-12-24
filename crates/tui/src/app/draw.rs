//! What the interface looks like.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use acp_cli_core::model::{Activity, Link, SettingRole, Stop, ToolStatus};
use acp_cli_core::state::{Delivery, Session};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Widget};

use super::{App, TICK, content, in_one_line, shown};
use crate::item::shorten;
use crate::keys::Does;
use crate::view::Content;
use crate::vim::Vim;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

impl App {
    /// The lines above the composer, and the rows of what is written or asked.
    fn parts(&self, width: u16, height: u16, spinner: &'static str, now: Instant) -> (Vec<Line<'static>>, u16, u16) {
        let mut work = self.work(width, spinner, now);
        work.extend(self.message(width));
        // Without a screen of its own the transcript may need no row.
        let others = if self.printed.is_some() { 2 } else { 4 };
        let most = height.saturating_sub(others).max(1);
        // In the last rows of a terminal it may take as much as it could on a whole screen.
        let screen = self.printed.as_ref().map_or(height, |p| p.screen);
        let input = match (self.client.question(), &self.card) {
            (Some((_, q)), Some(card)) => {
                card.height(q, width, &self.theme).min(screen.saturating_sub(4).max(1) * 2 / 3).min(most)
            }
            _ => self.composer.height(width).min((screen / 3).max(1)).min(most),
        };
        let rows = u16::try_from(work.len()).unwrap_or(0).min(most.saturating_sub(input));
        (work, rows, input)
    }

    /// Rows that it needs if it has no screen of its own.
    pub(crate) fn wanted(&mut self, width: u16, now: Instant) -> u16 {
        let screen = self.printed.as_ref().map_or(24, |p| p.screen);
        let (_, work, input) = self.parts(width, screen, " ", now);
        let below = input + 2;
        let live = content!(self).map_or(0, |content| {
            let empty = usize::from(content.transcript.is_empty());
            self.view.wanted(content, width, usize::from(screen)).max(empty)
        });
        let above = work.saturating_add(u16::try_from(live).unwrap_or(screen));
        let message = u16::try_from(self.message(width).len()).unwrap_or(0);
        let list = if self.popup.is_some() { 9 + message } else { 0 };
        let help = if self.help.is_some() { u16::try_from(self.help_rows().len() + 3).unwrap_or(screen) } else { 0 };
        above.max(list).saturating_add(below).max(help).clamp(1, screen.max(1))
    }

    pub fn draw(&mut self, frame: &mut Frame, now: Instant) {
        let area = frame.area();
        let buf = frame.buffer_mut();
        let waits = self.client.question().is_some();
        if let (Some(viewer), Some(content)) = (&mut self.viewer, content!(self)) {
            let cursor = viewer.draw(content, area, buf, waits, now);
            if let Some(cursor) = cursor {
                frame.set_cursor_position(cursor);
            }
            return;
        }
        if area.width < 8 || area.height < if self.printed.is_some() { 2 } else { 4 } {
            return buf.set_style(area, self.theme.dim);
        }
        let tick = now.saturating_duration_since(self.started).as_millis() / TICK.as_millis();
        let spinner = SPINNER[usize::try_from(tick % 10).unwrap_or_default()];
        let status = area.height > 6 || self.printed.is_some();
        let (work, work_rows, input) = self.parts(area.width, area.height, spinner, now);
        let areas = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(work_rows),
            Constraint::Length(1),
            Constraint::Length(input),
            Constraint::Length(u16::from(status)),
        ])
        .split(area);
        let (view, work_area, rule, input, bottom) = (areas[0], areas[1], areas[2], areas[3], areas[4]);

        self.draw_view(view, buf, spinner);
        for (line, y) in work.iter().zip(work_area.y..work_area.bottom()) {
            buf.set_line(work_area.x, y, line, work_area.width);
        }
        buf.set_string(rule.x, rule.y, "─".repeat(usize::from(rule.width)), self.theme.dim);
        // A list covers what is above, but not a message, which may be about it.
        let message = u16::try_from(self.message(area.width).len()).unwrap_or(0).min(work_rows);
        let above = Rect { height: rule.y - area.y - message, ..area };
        let mut cursor = self.draw_input(input, above, buf);
        if status {
            self.status(bottom, buf);
        }
        if self.help.is_some() {
            self.draw_help(area, buf);
            cursor = None;
        }
        if let Some(cursor) = cursor {
            frame.set_cursor_position(cursor);
        }
    }

    fn draw_view(&mut self, area: Rect, buf: &mut Buffer, spinner: &'static str) {
        let Some(content) = content!(self) else { return };
        self.view.draw(content, area, buf, spinner);
        if content.transcript.is_empty() && area.height > 0 {
            let hint = Line::styled("  Ask something. / shows the commands, ? the keys.", self.theme.dim);
            buf.set_line(area.x, area.y, &hint, area.width);
        } else if !self.view.follows() && area.height > 1 {
            let text = format!(" ↓ {} ", hint(&self.keys().name(Does::Latest), "for the latest"));
            let width = u16::try_from(Line::raw(&*text).width()).unwrap_or(0).min(area.width);
            let style = self.theme.accent.patch(self.theme.user);
            buf.set_stringn(area.right() - width, area.bottom() - 1, text, usize::from(width), style);
        }
    }

    /// Draw the question or the composer, with a list above it, and return the place of the cursor.
    fn draw_input(&mut self, area: Rect, above: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        if let (Some(card), Some((session, question))) = (&mut self.card, self.client.question()) {
            let child = session.filter(|s| s.parent.is_some());
            let from = child.map(|s| s.title.as_deref().unwrap_or("a subagent"));
            return card.draw(question, from, area, buf, &self.theme);
        }
        let busy = self.client.session().is_some_and(Session::is_busy);
        let hint = match (self.client.is_ready(), busy) {
            (false, _) => "Write already. It can be sent when the connection is there",
            (true, true) => "Write the next prompt",
            (true, false) => "Ask the agent",
        };
        let cursor = self.composer.draw(area, buf, &self.theme, hint);
        if let Some((popup, picker)) = &mut self.popup {
            let title = popup.title(self.files.is_some(), self.client.capabilities().delete);
            picker.draw(&title, above, buf, &self.theme);
        }
        cursor
    }

    /// What is wrong with the connection.
    fn connection(&self, width: u16, spinner: &'static str) -> Vec<Line<'static>> {
        let theme = &self.theme;
        let mut lines = Vec::new();
        let mut state = |mark: &'static str, style: Style, text: String, hint: &str| {
            lines.push(Line::from(vec![
                Span::styled(format!("{mark} "), style),
                Span::raw(text),
                Span::styled(hint.to_owned(), theme.dim),
            ]));
        };
        match self.client.link() {
            Link::Connecting => state(spinner, theme.accent, "Connecting".into(), ""),
            Link::Reconnecting { attempt } => {
                state(
                    spinner,
                    theme.warning,
                    format!("Connection lost. Trying again, attempt {attempt}"),
                    "  /reconnect to do so now",
                );
            }
            Link::NeedsLogin => {
                let hint = if self.card.is_none() { "  /reconnect to do so" } else { "" };
                state("!", theme.warning, "The server wants you to log in".into(), hint);
            }
            Link::Incompatible { reason } | Link::Failed { reason } => {
                let text = acp_cli_core::text::reveal(reason);
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                // The end may be cut off, so that what to do has a line of its own.
                for (n, text) in in_rows(&text, width).into_iter().enumerate() {
                    state(if n == 0 { "✗" } else { " " }, theme.bad, text, "");
                }
                state(" ", theme.dim, String::new(), "/reconnect tries again");
            }
            Link::Ready if self.client.session().is_none() && self.popup.is_none() => {
                state(
                    "·",
                    theme.dim,
                    String::new(),
                    "No session is open. /resume shows the earlier ones, /new starts one",
                );
            }
            Link::Ready => {}
        }
        lines
    }

    /// A message that is too long for the last row.
    fn message(&self, width: u16) -> Vec<Line<'static>> {
        let toast = self.toast.as_ref().filter(|t| is_long(&t.text, width));
        let rows = toast.map(|t| in_rows(&t.text, width)).unwrap_or_default();
        let mark = |n| Span::styled(if n == 0 { "! " } else { "  " }, self.theme.warning);
        rows.into_iter().enumerate().map(|(n, text)| Line::from(vec![mark(n), Span::raw(text)])).collect()
    }

    /// What is going on, between the transcript and the composer.
    fn work(&self, width: u16, spinner: &'static str, now: Instant) -> Vec<Line<'static>> {
        let theme = &self.theme;
        let mut lines = self.connection(width, spinner);
        let mut state = |mark: &'static str, style: Style, text: String, hint: &str| {
            lines.push(Line::from(vec![
                Span::styled(format!("{mark} "), style),
                Span::raw(text),
                Span::styled(hint.to_owned(), theme.dim),
            ]));
        };
        let Some(session) = self.client.session() else { return lines };
        let elapsed = self.working_since.map(|since| clock(now.saturating_duration_since(since))).unwrap_or_default();
        match &session.activity {
            Activity::Running => {
                let step = session.plan.iter().find(|s| s.status == ToolStatus::Running).map_or("Working", |s| &s.text);
                state(spinner, theme.accent, step.to_owned(), &format!("  {elapsed} · Esc to stop"));
            }
            Activity::Waiting if self.card.is_none() => {
                state("?", theme.warning, "Waiting for you".into(), &format!("  {elapsed}"));
            }
            Activity::Idle { stop: Some(Stop::Failed(reason)) } => state("✗", theme.bad, reason.clone(), ""),
            Activity::Idle { stop: Some(Stop::Cancelled) } => state("⊘", theme.dim, "Stopped".into(), ""),
            Activity::Idle { .. } | Activity::Waiting | Activity::Unknown => {}
        }
        if session.is_busy() && session.plan.len() > 1 {
            let current = session.plan.iter().position(|s| s.status == ToolStatus::Running).unwrap_or(0);
            let first = current.saturating_sub(2).min(session.plan.len().saturating_sub(5));
            for step in session.plan.iter().skip(first).take(5) {
                let (mark, style) = match step.status {
                    ToolStatus::Done => ("✓", theme.dim),
                    ToolStatus::Running => ("▸", theme.accent),
                    ToolStatus::Failed => ("✗", theme.bad),
                    _ => ("·", theme.dim),
                };
                lines.push(Line::from(vec![
                    Span::styled(format!("  {mark} "), style),
                    Span::styled(step.text.clone(), style),
                ]));
            }
        }
        if let Some(child) = self.watched.as_ref().and_then(|_| shown(&self.client, self.watched.as_ref())) {
            let name = child.title.as_deref().unwrap_or("a subagent");
            lines.push(Line::from(vec![
                Span::styled("↳ ", theme.accent),
                Span::raw(format!("You see {name}")),
                Span::styled("  Esc to go back", theme.dim),
            ]));
        }
        let running: Vec<_> = self.client.children().iter().filter(|s| s.is_busy()).collect();
        if let Some(first) = running.first() {
            let name = first.title.as_deref().unwrap_or("a subagent");
            let more = if running.len() > 1 { format!(" and {} more", running.len() - 1) } else { String::new() };
            lines.push(Line::styled(format!("  ↳ {name}{more}  /agents"), theme.dim));
        }
        let mut hinted = false;
        let offers = [(Does::Resend, "again"), (Does::EditPrompt, "edit")];
        let offers = offers.map(|(does, what)| hint(&self.keys().name(does), what)).join(" · ");
        for o in self.client.outbox() {
            let text = in_one_line(&o.text);
            let (mark, style, note) = match &o.delivery {
                Delivery::Visible => continue,
                Delivery::Sent if session.is_busy() => ("⧗ ", theme.dim, "queued: ".to_owned()),
                Delivery::Sent => ("↑ ", theme.dim, String::new()),
                Delivery::Unknown => ("? ", theme.warning, "may not have arrived: ".to_owned()),
                Delivery::Refused(reason) => ("✗ ", theme.bad, format!("not sent ({reason}): ")),
            };
            let mut line =
                Line::from(vec![Span::styled(mark, style), Span::styled(note, style), Span::styled(text, theme.dim)]);
            let wants_hint = !hinted && !matches!(o.delivery, Delivery::Sent);
            shorten(&mut line, usize::from(width).saturating_sub(if wants_hint { offers.len() + 3 } else { 0 }));
            if wants_hint {
                line.push_span(Span::styled(format!("  {offers}"), theme.accent));
                hinted = true;
            }
            lines.push(line);
            if lines.len() > 12 {
                break;
            }
        }
        lines
    }

    fn status(&self, area: Rect, buf: &mut Buffer) {
        let theme = &self.theme;
        let mut left = self.client.server().to_owned();
        if let Some(session) = self.client.session() {
            let mut parts = vec![std::mem::take(&mut left)];
            parts.extend(session.settings.iter().filter(|s| s.role != SettingRole::Other).map(|s| {
                s.values.iter().find(|v| v.id == s.value).map_or_else(|| s.value.clone(), |v| v.name.clone())
            }));
            if let Some(usage) = session.usage.filter(|u| u.size > 0) {
                let _ = write!(left, "{}% context", usage.used.saturating_mul(100) / usage.size);
                parts.push(std::mem::take(&mut left));
            }
            // It may be long, and is what can be cut off.
            parts.push(session.cwd.clone());
            parts.retain(|p| !p.is_empty());
            left = parts.join(" · ");
        }
        let (right, style) = match &self.toast {
            _ if self.leaving.is_some() && self.stops_work() => {
                ("Ctrl+C or Ctrl+D again to stop the work and quit".to_owned(), theme.warning)
            }
            _ if self.leaving.is_some() => ("Ctrl+C again to quit".to_owned(), theme.warning),
            Some(toast) if !is_long(&toast.text, area.width) => (toast.text.clone(), theme.accent),
            _ if self.composer.has_stash() => (format!("draft put away  {}", self.keys().name(Does::Stash)), theme.dim),
            _ if self.view.all_open() => (format!("all open  {}", self.keys().name(Does::OpenAll)), theme.dim),
            _ => ("? keys".to_owned(), theme.dim),
        };
        let mut right = Line::styled(right, style);
        shorten(&mut right, usize::from(area.width).saturating_sub(4));
        let width = u16::try_from(right.width()).unwrap_or(0);
        let mode = if self.vim.as_ref().is_some_and(Vim::is_normal) { "NORMAL · " } else { "" };
        let mut left = Line::from(vec![Span::styled(format!("  {mode}"), theme.accent), Span::styled(left, theme.dim)]);
        shorten(&mut left, usize::from(area.width.saturating_sub(width + 3)));
        buf.set_line(area.x, area.y, &left, area.width);
        buf.set_line(area.right().saturating_sub(width + 1).max(area.x), area.y, &right, width);
    }

    /// Every key, and what it does.
    fn help_rows(&self) -> Vec<(String, &'static str)> {
        let row = |key: &str, what| (key.to_owned(), what);
        let mut rows = vec![
            row("Enter", "Send. While the agent works, the server holds the prompt until it can take it"),
            row("Esc, Ctrl+C", "Stop the work. Ctrl+C clears the draft first"),
            row("Esc twice", "Go back to an earlier message, if the server can"),
            row("/  @", "Commands, files"),
        ];
        rows.extend(self.keys().help());
        rows.push(row("Drag, double click", "Select and copy. With Shift the terminal selects"));
        rows
    }

    fn draw_help(&mut self, area: Rect, buf: &mut Buffer) {
        let help = self.help_rows();
        let keys = help.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0) + 4;
        let height = u16::try_from(help.len() + 2).unwrap_or(u16::MAX).min(area.height);
        let rows = usize::from(height.saturating_sub(2));
        let hidden = help.len().saturating_sub(rows);
        let first = self.help.unwrap_or(0).min(hidden);
        self.help = Some(first);
        let area = Rect { y: area.bottom() - height, height, ..area };
        Clear.render(area, buf);
        buf.set_string(area.x, area.y, "─".repeat(usize::from(area.width)), self.theme.dim);
        buf.set_stringn(area.x + 2, area.y, " Keys ", usize::from(area.width.saturating_sub(2)), self.theme.accent);
        for ((key, what), y) in help.iter().skip(first).take(rows).zip(area.y + 1..) {
            let mut line = Line::from(vec![
                Span::styled(format!("  {key:<keys$}"), Style::new().add_modifier(Modifier::BOLD)),
                Span::raw(*what),
            ]);
            shorten(&mut line, usize::from(area.width));
            buf.set_line(area.x, y, &line, area.width);
        }
        let last = if hidden > 0 { "↑ ↓ show the rest, any other key closes this" } else { "Any key closes this" };
        buf.set_stringn(area.x + 2, area.bottom() - 1, last, usize::from(area.width.saturating_sub(2)), self.theme.dim);
    }
}

/// Whether a text does not fit into the last row beside what is always there.
fn is_long(text: &str, width: u16) -> bool {
    Line::raw(text).width() > usize::from(width / 2)
}

/// The start of a text in rows that leave room for a mark.
fn in_rows(text: &str, width: u16) -> Vec<String> {
    let mut rows = Vec::new();
    crate::rows::wrap(&Line::raw(text), &[], usize::from(width.saturating_sub(2)), &mut rows);
    rows.iter().take(4).map(|row| row.line.to_string()).collect()
}

/// A key with what it is for, or only that if there is no key.
fn hint(key: &str, what: &str) -> String {
    if key.is_empty() { what.to_owned() } else { format!("{key} {what}") }
}

fn clock(time: Duration) -> String {
    let s = time.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
}
