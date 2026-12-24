//! The screen on which the user chooses a server. Like the app it owns no terminal.

use acp_cli_core::servers::{Catalog, Notes, Server, Target, now};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::ago;
use crate::composer::Composer;
use crate::item::shorten;
use crate::theme::Theme;

/// What the user wants. The host carries it out and calls [`Servers::show`] or [`Servers::fail`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    Connect(Server),
    /// `old` is the name it had, or `None` for a new one.
    Save {
        old: Option<String>,
        server: Server,
        /// Connect to it then.
        connect: bool,
    },
    Remove(String),
    /// `None` for no default.
    Default(Option<String>),
    Quit,
}

struct Form {
    old: Option<String>,
    name: Composer,
    target: Composer,
    /// Whether the second field is being written.
    second: bool,
}

pub struct Servers {
    theme: Theme,
    catalog: Catalog,
    /// Programs on this machine, offered while nothing is saved.
    found: Vec<Server>,
    query: String,
    searching: bool,
    selected: usize,
    form: Option<Form>,
    /// The server that would be removed.
    removing: Option<String>,
    message: Option<String>,
    /// Where the list is on the screen, and its first entry there.
    list: (Rect, usize),
}

impl Servers {
    #[must_use]
    pub fn new(theme: Theme, catalog: Catalog, found: Vec<Server>) -> Self {
        Self {
            theme,
            catalog,
            found,
            query: String::new(),
            searching: false,
            selected: 0,
            form: None,
            removing: None,
            message: None,
            list: (Rect::ZERO, 0),
        }
    }

    /// Show what is saved now.
    pub fn show(&mut self, catalog: Catalog) {
        let name = self.current().map(|(s, _)| s.name.clone());
        self.catalog = catalog;
        self.form = None;
        self.selected = self.shown().iter().position(|(s, _)| Some(&s.name) == name.as_ref()).unwrap_or(0);
    }

    /// Say why something did not work.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.message = Some(message.into());
    }

    /// The servers in the list, each with what is known about it.
    fn shown(&self) -> Vec<(&Server, Option<&Notes>)> {
        if self.catalog.servers.is_empty() {
            return self.found.iter().map(|s| (s, None)).collect();
        }
        let query = self.query.to_lowercase();
        let fits = |s: &Server| format!("{} {}", s.name, s.target).to_lowercase().contains(&query);
        self.catalog.servers.iter().filter(|(s, _)| fits(s)).map(|(s, n)| (s, Some(n))).collect()
    }

    fn current(&self) -> Option<(&Server, Option<&Notes>)> {
        self.shown().get(self.selected).copied()
    }

    pub fn handle(&mut self, event: &Event) -> Option<Intent> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(*key),
            Event::Paste(text) => {
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                match &mut self.form {
                    Some(form) => form.field().paste(&text, &self.theme),
                    None if self.searching => self.query.push_str(&acp_cli_core::text::clean(&text)),
                    None => {}
                }
                None
            }
            Event::Mouse(mouse) if self.form.is_none() && self.removing.is_none() => match mouse.kind {
                MouseEventKind::ScrollUp => self.step(false),
                MouseEventKind::ScrollDown => self.step(true),
                MouseEventKind::Down(MouseButton::Left) => {
                    let (area, first) = self.list;
                    if !area.contains((mouse.column, mouse.row).into()) {
                        return None;
                    }
                    self.selected = first + usize::from(mouse.row - area.y);
                    self.open()
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn step(&mut self, down: bool) -> Option<Intent> {
        // The last line adds a server.
        let count = self.shown().len() + 1;
        self.selected = (self.selected + if down { 1 } else { count - 1 }) % count;
        None
    }

    fn open(&mut self) -> Option<Intent> {
        let Some((server, notes)) = self.current() else {
            self.edit(None);
            return None;
        };
        Some(match notes {
            Some(_) => Intent::Connect(server.clone()),
            None => Intent::Save { old: None, server: server.clone(), connect: true },
        })
    }

    fn edit(&mut self, server: Option<&Server>) {
        let mut form =
            Form { old: None, name: Composer::default(), target: Composer::default(), second: server.is_some() };
        if let Some(server) = server {
            form.old = Some(server.name.clone());
            form.name.set(&server.name);
            form.target.set(&server.target.to_string());
        }
        self.form = Some(form);
    }

    fn key(&mut self, key: KeyEvent) -> Option<Intent> {
        let control = key.modifiers == KeyModifiers::CONTROL;
        self.message = None;
        if control && key.code == KeyCode::Char('c') {
            return Some(Intent::Quit);
        }
        if self.form.is_some() {
            return self.form_key(key);
        }
        if let Some(name) = self.removing.take() {
            return (key.code == KeyCode::Char('y')).then_some(Intent::Remove(name));
        }
        match key.code {
            KeyCode::Up => return self.step(false),
            KeyCode::Down => return self.step(true),
            KeyCode::Enter => return self.open(),
            _ => {}
        }
        if self.searching {
            match key.code {
                KeyCode::Esc => {
                    self.searching = false;
                    self.query.clear();
                }
                KeyCode::Backspace => drop(self.query.pop()),
                KeyCode::Char(c) if !control => self.query.push(c),
                _ => return None,
            }
            self.selected = 0;
            return None;
        }
        let saved = self.current().filter(|(_, notes)| notes.is_some()).map(|(s, _)| s.clone());
        match (key.code, saved) {
            (KeyCode::Char('k'), _) => self.step(false),
            (KeyCode::Char('j'), _) => self.step(true),
            (KeyCode::Esc | KeyCode::Char('q'), _) => Some(Intent::Quit),
            (KeyCode::Char('d'), _) if control => Some(Intent::Quit),
            (KeyCode::Char('/'), _) if !self.catalog.servers.is_empty() => {
                self.searching = true;
                None
            }
            (KeyCode::Char('a'), _) => {
                self.edit(None);
                None
            }
            (KeyCode::Char('e'), Some(server)) => {
                self.edit(Some(&server));
                None
            }
            (KeyCode::Char('x') | KeyCode::Delete, Some(server)) => {
                self.removing = Some(server.name);
                None
            }
            (KeyCode::Char('d'), Some(server)) => {
                let is_default = self.catalog.default.as_ref() == Some(&server.name);
                Some(Intent::Default((!is_default).then_some(server.name)))
            }
            _ => None,
        }
    }

    fn form_key(&mut self, key: KeyEvent) -> Option<Intent> {
        let form = self.form.as_mut()?;
        match key.code {
            KeyCode::Esc => self.form = None,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down => form.second = !form.second,
            KeyCode::Enter if !form.second && form.target.is_empty() => form.second = true,
            KeyCode::Enter => match Target::parse(form.target.text().trim()) {
                Ok(target) => {
                    let server = Server { name: form.name.text().trim().to_owned(), target };
                    return Some(Intent::Save { old: form.old.clone(), server, connect: false });
                }
                Err(problem) => self.message = Some(problem),
            },
            // These start new lines elsewhere.
            KeyCode::Char('j' | 'm') if key.modifiers == KeyModifiers::CONTROL => {}
            _ => drop(form.field().key(key)),
        }
        None
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        if area.width < 8 || area.height < 5 {
            return;
        }
        let area = Rect { x: area.x + 1, width: area.width - 2, ..area };
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let cursor = if self.form.is_some() { self.draw_form(area, frame) } else { self.draw_list(area, frame) };
        let theme = &self.theme;
        let title = match &self.form {
            Some(Form { old: Some(name), .. }) => format!("Change {name}"),
            Some(_) => "Add a server".into(),
            None => "Connect to".into(),
        };
        let hint = match (&self.form, &self.removing) {
            (Some(_), _) => "Enter save · Tab other field · Esc back",
            (None, Some(_)) => "y remove · any other key keeps it",
            (None, None) if self.searching => "Enter connect · Esc show all",
            (None, None) if self.catalog.servers.is_empty() => "Enter choose · a add · q quit",
            (None, None) => "Enter connect · a add · e edit · d default · x remove · / filter · q quit",
        };
        let message = match (&self.message, &self.removing) {
            (Some(message), _) => Line::styled(message.clone(), theme.bad),
            (None, Some(name)) => Line::styled(format!("Remove {name}? Its sessions are not touched"), theme.warning),
            (None, None) => Line::default(),
        };
        let mut rows = Vec::new();
        crate::rows::wrap(&message, &[], usize::from(area.width), &mut rows);
        let buf = frame.buffer_mut();
        let mut put = |y: u16, mut line: Line<'static>| {
            shorten(&mut line, usize::from(area.width));
            buf.set_line(area.x, y, &line, area.width);
        };
        put(area.y, Line::styled(title, bold));
        put(area.bottom() - 1, Line::styled(hint, theme.dim));
        let rows = rows.into_iter().take(usize::from(MESSAGE));
        for (row, y) in rows.zip(area.bottom() - 1 - MESSAGE.min(area.height - 3)..area.bottom() - 1) {
            put(y, row.line);
        }
        if let Some(cursor) = cursor {
            frame.set_cursor_position(cursor);
        }
    }

    fn draw_list(&mut self, area: Rect, frame: &mut Frame) -> Option<(u16, u16)> {
        let theme = self.theme;
        let buf = frame.buffer_mut();
        let height = area.height.saturating_sub(4 + MESSAGE).max(1);
        let place = Rect { y: area.y + 2, height, ..area };
        let top = Rect { y: area.y + 1, height: 1, ..area };
        if self.searching {
            buf.set_stringn(top.x, top.y, format!("/{}▏", self.query), usize::from(top.width), theme.accent);
        } else if self.catalog.servers.is_empty() {
            let text = if self.found.is_empty() { "Nothing is saved yet" } else { "Found on this machine" };
            buf.set_stringn(top.x, top.y, text, usize::from(top.width), theme.dim);
        }
        let shown = self.shown();
        let count = shown.len() + 1;
        let selected = self.selected.min(count - 1);
        let first = (selected + 1).saturating_sub(usize::from(height));
        let width = |text: &str| Line::raw(text).width();
        let names = shown.iter().map(|(s, _)| width(&s.name)).max().unwrap_or(0).min(24);
        let targets = shown.iter().map(|(s, _)| width(&s.target.to_string())).max().unwrap_or(0).min(44);
        let time = now();
        for (at, y) in (first..count).zip(place.y..place.bottom()) {
            let is_selected = at == selected;
            let mut line = Line::raw(if is_selected { "› " } else { "  " });
            let mut column = |text: String, size: usize, style: Style| {
                let mut cell = Line::styled(acp_cli_core::text::reveal(&text), style);
                shorten(&mut cell, size);
                let pad = size - cell.width() + 2;
                line.push_span(cell.spans.pop().unwrap_or_default().style(style));
                line.push_span(Span::raw(" ".repeat(pad)));
            };
            let name = if is_selected { theme.accent } else { Style::new() };
            if let Some((server, notes)) = shown.get(at) {
                column(server.name.clone(), names, name);
                column(server.target.to_string(), targets, theme.dim);
                let mut parts = Vec::new();
                if self.catalog.default.as_ref() == Some(&server.name) {
                    parts.push("default".to_owned());
                }
                if let Some(notes) = notes {
                    parts.extend(if notes.needs_login { Some("login needed".into()) } else { notes.account.clone() });
                    parts.extend(notes.used.map(|at| ago(time, at)));
                }
                column(parts.join(" · "), usize::from(area.width), theme.dim);
            } else {
                column("+ Add a server".into(), 24, name);
            }
            shorten(&mut line, usize::from(area.width));
            if is_selected {
                buf.set_style(Rect { y, height: 1, ..area }, theme.user);
            }
            buf.set_line(area.x, y, &line, area.width);
        }
        self.selected = selected;
        self.list = (Rect { height: height.min(u16::try_from(count - first).unwrap_or(height)), ..place }, first);
        None
    }

    fn draw_form(&mut self, area: Rect, frame: &mut Frame) -> Option<(u16, u16)> {
        let theme = self.theme;
        let form = self.form.as_mut()?;
        let buf = frame.buffer_mut();
        let mut cursor = None;
        let fields = [(&mut form.name, "Name", ""), (&mut form.target, "Command or address", "codex-acp")];
        for (n, (field, label, hint)) in fields.into_iter().enumerate() {
            let y = area.y + 2 + u16::try_from(n * 3).unwrap_or(0);
            if y + 1 >= area.bottom() {
                break;
            }
            buf.set_stringn(area.x, y, label, usize::from(area.width), theme.dim);
            let at = field.draw(Rect { y: y + 1, height: 1, ..area }, buf, &theme, hint);
            if form.second == (n == 1) {
                cursor = at;
            }
        }
        cursor
    }
}

/// Rows for a message.
const MESSAGE: u16 = 3;

impl Form {
    fn field(&mut self) -> &mut Composer {
        if self.second { &mut self.target } else { &mut self.name }
    }
}
