//! The interface to one session. It owns no terminal: a host feeds it events and draws it where it likes.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use acp_cli_core::event::{Envelope, Event as ServerEvent, Request};
use acp_cli_core::model::{
    Activity, Answer, ChoiceKind, Item, Link, QuestionId, SessionEntry, SettingRole, Stop, SubmissionId, ToolStatus,
};
use acp_cli_core::servers::now as today;
use acp_cli_core::state::{Client, Delivery, Outgoing, Session};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Widget};

use crate::card::Card;
use crate::composer::{Composer, is_newline};
use crate::item::shorten;
use crate::picker::{Entry, Picker};
use crate::theme::Theme;
use crate::view::{Click, Content, View};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// How often the spinner moves.
const TICK: Duration = Duration::from_millis(100);
const TOAST: Duration = Duration::from_secs(3);
/// How long the user has to press the key that quits again.
const LEAVING: Duration = Duration::from_secs(2);
/// Lines per step of the mouse wheel.
const WHEEL: isize = 3;

const HELP: &[(&str, &str)] = &[
    ("Enter", "Send. While the agent works, the server holds the prompt until it can take it"),
    ("Shift+Enter, Ctrl+J, \\ Enter", "New line"),
    ("Esc, Ctrl+C", "Stop the work. Ctrl+C clears the draft first"),
    ("Ctrl+C twice, Ctrl+D", "Quit"),
    ("/  @", "Commands, files"),
    ("Shift+Tab", "Change the mode"),
    ("Up, Ctrl+R", "Earlier prompts, search in them"),
    ("Ctrl+G", "Write the prompt in $EDITOR"),
    ("Ctrl+S", "Put the draft away and bring it back"),
    ("PgUp, PgDn, wheel", "Scroll"),
    ("Ctrl+Home, Ctrl+End", "First and latest message"),
    ("Alt+Up, Alt+Down", "Previous and next message of yours"),
    ("Ctrl+O, click", "Open all tool calls, or one"),
    ("Drag, double click", "Select and copy. With Shift the terminal selects"),
    ("Alt+R, Alt+E", "Send a prompt again that did not arrive, or edit it"),
    ("Ctrl+L", "Draw everything again"),
];

/// Something the host has to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Send(Request),
    Copy(String),
    /// Let the user edit the text in another program and call [`App::edited`].
    Edit(String),
    /// Open the address in a browser. It is one the user has seen and agreed to.
    Browse(String),
    /// Let the user work with a program in the terminal and call [`App::ran`].
    Run {
        command: Vec<String>,
        environment: Vec<(String, String)>,
    },
    /// Leave this server and let the user choose another.
    Servers,
    /// List the files of the working directory and call [`App::files`].
    ListFiles,
    /// The agent needs attention while the user looks elsewhere.
    Notify(&'static str),
    /// Clear the screen and draw everything.
    Repaint,
    Quit,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The host can list files for `@`.
    pub files: bool,
    /// The host can show other servers.
    pub servers: bool,
}

enum Popup {
    Commands,
    Files,
    /// The others have a query of their own.
    History(String),
    Settings(String),
    Values {
        setting: String,
        query: String,
    },
    Sessions {
        query: String,
        /// The list is on its way.
        loading: bool,
    },
    /// The user wants something that stops the work.
    Leave(Leave),
}

#[derive(Clone)]
enum Leave {
    Quit,
    Servers,
    Open(Option<SessionEntry>),
}

struct Toast {
    text: String,
    until: Instant,
}

pub struct App {
    client: Client,
    theme: Theme,
    options: Options,
    view: View,
    composer: Composer,
    popup: Option<(Popup, Picker)>,
    /// The user closed the popup for this text.
    dismissed: String,
    card: Option<Card>,
    files: Option<Vec<String>>,
    help: bool,
    toast: Option<Toast>,
    /// Ctrl+C or Ctrl+D was pressed and would quit now.
    leaving: Option<Instant>,
    focused: bool,
    working_since: Option<Instant>,
    started: Instant,
    last_click: Option<(Instant, u16, u16)>,
    /// Where the mouse is held outside the view.
    drag: Option<(u16, u16)>,
}

/// The view needs the state, and both belong to the app.
macro_rules! content {
    ($self:ident) => {
        $self.client.session().map(|s| Content { transcript: &s.transcript, busy: s.is_busy(), theme: &$self.theme })
    };
}

impl App {
    #[must_use]
    pub fn new(theme: Theme, options: Options, now: Instant) -> Self {
        Self {
            client: Client::default(),
            theme,
            options,
            view: View::default(),
            composer: Composer::default(),
            popup: None,
            dismissed: String::new(),
            card: None,
            files: None,
            help: false,
            toast: None,
            leaving: None,
            focused: true,
            working_since: None,
            started: now,
            last_click: None,
            drag: None,
        }
    }

    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The text for the title of the terminal.
    #[must_use]
    pub fn title(&self) -> String {
        let session = self.client.session();
        let mark = match session.map(|s| &s.activity) {
            _ if self.client.question().is_some() => "? ",
            Some(Activity::Running) => "● ",
            _ => "",
        };
        let name = session.and_then(|s| s.title.as_deref()).filter(|t| !t.is_empty()).unwrap_or("acp-cli");
        let server = self.client.server();
        if server.is_empty() { format!("{mark}{name}") } else { format!("{mark}{name} · {server}") }
    }

    /// When it must be drawn again even if nothing happens.
    #[must_use]
    pub fn wake(&self, now: Instant) -> Option<Instant> {
        let animated = self.client.session().is_some_and(|s| s.activity == Activity::Running)
            || matches!(self.client.link(), Link::Connecting | Link::Reconnecting { .. })
            || self.drag.is_some();
        let since = now.saturating_duration_since(self.started).as_millis();
        let next = TICK.as_millis() - since % TICK.as_millis();
        let tick = animated.then(|| now + Duration::from_millis(u64::try_from(next).unwrap_or(100)));
        [tick, self.toast.as_ref().map(|t| t.until), self.leaving].into_iter().flatten().min()
    }

    /// Time has passed.
    pub fn tick(&mut self, now: Instant) {
        if self.toast.as_ref().is_some_and(|t| t.until <= now) {
            self.toast = None;
        }
        if self.leaving.is_some_and(|until| until <= now) {
            self.leaving = None;
        }
        if let Some((column, row)) = self.drag
            && let Some(content) = content!(self)
        {
            self.view.drag(content, column, row);
        }
    }

    /// Take in an event of the server.
    pub fn apply(&mut self, envelope: Envelope, now: Instant) -> Vec<Effect> {
        use acp_cli_core::state::Signal;

        let (mut effects, mut listed) = (Vec::new(), false);
        match &envelope.event {
            ServerEvent::Run { command, environment } => {
                effects.push(Effect::Run { command: command.clone(), environment: environment.clone() });
            }
            ServerEvent::Sessions { .. } => listed = true,
            _ => {}
        }
        let signal = self.client.apply(envelope);
        effects.extend(self.client.resend_safely().into_iter().map(Effect::Send));
        let running = self.client.session().is_some_and(Session::is_busy);
        self.working_since = if running { self.working_since.or(Some(now)) } else { None };
        let question = self.client.question().map(|(_, q)| q);
        if self.card.as_ref().map(Card::id) != question.map(|q| &q.id) {
            self.card = question.map(|q| Card::new(q, now));
            self.popup = None;
        }
        // Without a session the list is what the user came for.
        if listed && (self.client.session().is_none() || matches!(self.popup, Some((Popup::Sessions { .. }, _)))) {
            self.show_sessions();
        }
        if !self.focused {
            effects.extend(signal.map(|s| {
                Effect::Notify(match s {
                    Signal::Finished => "The agent is done",
                    Signal::Asked => "The agent has a question",
                })
            }));
        }
        effects
    }

    /// The files of the working directory.
    pub fn files(&mut self, files: Vec<String>) {
        self.files = Some(files);
        self.suggest();
    }

    /// The text from the external editor. `None` if it failed.
    pub fn edited(&mut self, text: Option<&str>, now: Instant) {
        match text {
            Some(text) => self.composer.set(text.trim_end()),
            None => self.toast("The editor failed. Your draft is unchanged", now),
        }
    }

    /// The program of [`Effect::Run`] has ended.
    #[must_use]
    pub fn ran(&mut self, succeeded: bool) -> Effect {
        Effect::Send(self.client.ran(succeeded))
    }

    pub fn toast(&mut self, text: impl Into<String>, now: Instant) {
        self.toast = Some(Toast { text: text.into(), until: now + TOAST });
    }

    /// Take in an event of the terminal.
    pub fn handle(&mut self, event: Event, now: Instant) -> Vec<Effect> {
        let mut effects = Vec::new();
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key, now, &mut effects),
            Event::Mouse(mouse) => self.mouse(mouse, now, &mut effects),
            Event::Paste(text) => {
                self.help = false;
                if let Some(card) = &mut self.card {
                    card.paste(&text, &self.theme);
                } else {
                    self.composer.paste(&text, &self.theme);
                    self.suggest();
                }
            }
            Event::FocusGained => self.focused = true,
            Event::FocusLost => self.focused = false,
            Event::Key(_) | Event::Resize(..) => {}
        }
        if matches!(self.popup, Some((Popup::Files, _))) && self.files.is_none() {
            effects.push(Effect::ListFiles);
        }
        effects
    }

    fn key(&mut self, key: KeyEvent, now: Instant, effects: &mut Vec<Effect>) {
        let control = key.modifiers == KeyModifiers::CONTROL;
        let alt = key.modifiers == KeyModifiers::ALT;
        self.view.deselect();
        let leaving = self.leaving.take().is_some();
        if std::mem::take(&mut self.help) && !(control && key.code == KeyCode::Char('c')) {
            return;
        }
        match key.code {
            KeyCode::Char('c') if control => return self.interrupt(leaving, now, effects),
            KeyCode::Char('d') if control && self.composer.is_empty() => {
                if leaving || !self.stops_work() {
                    return effects.push(Effect::Quit);
                }
                return self.leaving = Some(now + LEAVING);
            }
            KeyCode::Char('l') if control => return effects.push(Effect::Repaint),
            KeyCode::Char('o') if control => return self.view.toggle_all(),
            KeyCode::F(1) => return self.help = true,
            _ => {}
        }
        if self.popup.is_none() && self.scroll_key(key) {
            return;
        }
        if let (Some(card), Some((_, question))) = (&mut self.card, self.client.question()) {
            if let Some(answer) = card.key(key, question, now) {
                let id = question.id.clone();
                self.answer(&id, answer, now, effects);
            }
            return;
        }
        if self.popup_key(key, now, effects) {
            return;
        }
        match key.code {
            _ if is_newline(key) => self.composer.newline(),
            KeyCode::Enter if self.composer.continues() => {}
            KeyCode::Enter => return self.submit(now, effects),
            KeyCode::Esc => {
                if let Some(request) = self.client.cancel() {
                    effects.push(Effect::Send(request));
                }
                return;
            }
            KeyCode::BackTab => return self.open_modes(),
            KeyCode::Char('?') if self.composer.is_empty() => return self.help = true,
            KeyCode::Char('g') if control => return effects.push(Effect::Edit(self.composer.text().to_owned())),
            KeyCode::Char('s') if control => self.composer.stash(),
            KeyCode::Char('r') if control => return self.open_history(),
            KeyCode::Char('r') if alt && self.undelivered().is_some() => {
                let request = self.undelivered().and_then(|id| self.client.resend(&id));
                match request {
                    Some(request) => effects.push(Effect::Send(request)),
                    None => self.toast("Not connected yet", now),
                }
                return;
            }
            KeyCode::Char('e') if alt && self.undelivered().is_some() => {
                if let Some(text) = self.undelivered().and_then(|id| self.client.discard(&id)) {
                    if !self.composer.is_empty() {
                        self.composer.stash();
                    }
                    self.composer.set(&text);
                }
            }
            _ => {
                if let Some(text) = self.composer.key(key) {
                    self.copy(text, now, effects);
                }
            }
        }
        self.suggest();
    }

    /// The first prompt whose fate the user has to decide.
    fn undelivered(&self) -> Option<SubmissionId> {
        let open = |o: &&Outgoing| matches!(o.delivery, Delivery::Unknown | Delivery::Refused(_));
        self.client.outbox().iter().find(open).map(|o| o.submission.clone())
    }

    fn interrupt(&mut self, leaving: bool, now: Instant, effects: &mut Vec<Effect>) {
        if self.popup.take().is_some() {
            return;
        }
        if leaving {
            return effects.push(Effect::Quit);
        }
        if self.card.is_none() && !self.composer.is_empty() {
            return self.composer.clear();
        }
        if let Some(request) = self.client.cancel() {
            effects.push(Effect::Send(request));
        }
        self.leaving = Some(now + LEAVING);
    }

    fn scroll_key(&mut self, key: KeyEvent) -> bool {
        let Some(content) = content!(self) else { return false };
        let control = key.modifiers.contains(KeyModifiers::CONTROL) || self.composer.is_empty() || self.card.is_some();
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            // They move through the detail of a question.
            KeyCode::PageUp | KeyCode::PageDown if self.card.is_some() && !alt => return false,
            KeyCode::PageUp => self.view.page(content, false),
            KeyCode::PageDown => self.view.page(content, true),
            KeyCode::Home if control => self.view.to_start(content),
            KeyCode::End if control => self.view.to_end(),
            KeyCode::Up if alt => self.view.to_message(content, false),
            KeyCode::Down if alt => self.view.to_message(content, true),
            _ => return false,
        }
        true
    }

    fn mouse(&mut self, mouse: MouseEvent, now: Instant, effects: &mut Vec<Effect>) {
        let (column, row) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let down = mouse.kind == MouseEventKind::ScrollDown;
                if let Some((_, picker)) = &mut self.popup {
                    picker.step(down);
                } else if self.composer.contains(column, row) && self.card.is_none() {
                    self.composer.mouse(mouse);
                } else if let Some(content) = content!(self) {
                    self.view.scroll(content, if down { WHEEL } else { -WHEEL });
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.view.deselect();
                if std::mem::take(&mut self.help) {
                    return;
                }
                if let Some((_, picker)) = &mut self.popup {
                    if picker.click(column, row) {
                        self.choose(now, effects);
                    } else {
                        self.dismiss();
                    }
                    return;
                }
                let double = self.last_click.take().is_some_and(|(at, c, r)| {
                    (c, r) == (column, row) && now.saturating_duration_since(at) < Duration::from_millis(400)
                });
                if self.view.area().contains((column, row).into()) {
                    if double && let Some(content) = content!(self) {
                        let click = self.view.select_word(content, column, row);
                        return self.clicked(click, now, effects);
                    }
                    self.last_click = Some((now, column, row));
                    self.view.press(column, row);
                } else if let (Some(card), Some((_, question))) = (&mut self.card, self.client.question()) {
                    if let Some(answer) = card.click(row, question, now) {
                        let id = question.id.clone();
                        self.answer(&id, answer, now, effects);
                    }
                } else {
                    self.composer.mouse(mouse);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.view.dragging() => {
                let area = self.view.area();
                self.drag = (row < area.y || row >= area.bottom()).then_some((column, row));
                if let Some(content) = content!(self) {
                    self.view.drag(content, column, row);
                }
            }
            MouseEventKind::Up(MouseButton::Left) if self.view.dragging() => {
                self.drag = None;
                if let Some(content) = content!(self) {
                    let click = self.view.release(content);
                    self.clicked(click, now, effects);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) if self.card.is_none() => {
                if let Some(text) = self.composer.mouse(mouse) {
                    self.copy(text, now, effects);
                }
            }
            _ => {}
        }
    }

    fn clicked(&mut self, click: Click, now: Instant, effects: &mut Vec<Effect>) {
        match click {
            Click::Nothing | Click::Toggled => {}
            Click::Selected(text) => self.copy(text, now, effects),
            Click::Link(to) => {
                self.toast(format!("Copied {}", acp_cli_core::text::reveal(&to)), now);
                effects.push(Effect::Copy(to.to_string()));
            }
        }
    }

    fn copy(&mut self, text: String, now: Instant, effects: &mut Vec<Effect>) {
        let count = text.chars().count();
        self.toast(format!("Copied {count} {}", if count == 1 { "character" } else { "characters" }), now);
        effects.push(Effect::Copy(text));
    }

    fn answer(&mut self, id: &QuestionId, answer: Answer, now: Instant, effects: &mut Vec<Effect>) {
        let Some((session, question)) = self.client.question() else { return };
        // Whoever cancels a login does not mean the work.
        let stop = answer == Answer::Cancelled && session.is_some();
        let kind = question.choices.iter().find(|c| answer == Answer::Choice(c.id.clone())).map(|c| c.kind);
        let link = question.link.clone();
        let Some(request) = self.client.answer(id, answer) else { return self.toast("Not connected", now) };
        effects.push(Effect::Send(request));
        match (kind, link) {
            (Some(ChoiceKind::Open), Some(link)) => effects.push(Effect::Browse(link)),
            (Some(ChoiceKind::Copy), Some(link)) => self.copy(link, now, effects),
            _ => {}
        }
        if stop {
            effects.extend(self.client.cancel().map(Effect::Send));
        }
        self.card = self.client.question().map(|(_, q)| Card::new(q, now));
    }

    fn submit(&mut self, now: Instant, effects: &mut Vec<Effect>) {
        let text = self.composer.text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if let Some(name) = text.strip_prefix('/')
            && !self.commands().any(|c| c.name == name)
            && self.own_commands().iter().any(|c| c.label[1..] == *name)
        {
            self.composer.take();
            return self.run(name, now, effects);
        }
        let Some(request) = self.client.prompt(&text) else {
            let text = if self.client.link() == &Link::Ready && self.client.session().is_none() {
                "Open a session first: /resume or /new"
            } else {
                "Not connected. Your draft stays here"
            };
            return self.toast(text, now);
        };
        self.composer.take();
        self.view.to_end();
        effects.push(Effect::Send(request));
    }

    // Popups.

    fn commands(&self) -> impl Iterator<Item = &acp_cli_core::model::Command> {
        self.client.session().into_iter().flat_map(|s| &s.commands)
    }

    /// Commands that the client runs itself.
    fn own_commands(&self) -> Vec<Entry> {
        let entry = |name: &str, detail: String| {
            let label = format!("/{name}");
            Entry { value: label.clone(), label, detail }
        };
        let settings = self.client.session().into_iter().flat_map(|s| &s.settings);
        let mut all: Vec<_> = settings.map(|s| entry(&s.id, format!("Change {}", s.name))).collect();
        let failed = self.client.reconnect().is_some();
        let list = [
            (self.client.link() == &Link::Ready, "resume", "Open an earlier session"),
            (true, "new", "Start a new session"),
            (failed, "reconnect", "Try again to connect"),
            (self.client.log_in().is_some(), "login", "Log in, or as someone else"),
            (self.options.servers, "servers", "Choose another server"),
        ];
        all.extend(list.iter().filter(|(offered, ..)| *offered).map(|(_, name, detail)| entry(name, (*detail).into())));
        for (name, detail) in [
            ("settings", "Change a setting"),
            ("copy", "Copy the last answer"),
            ("help", "Show the keys"),
            ("quit", "Leave"),
        ] {
            all.push(entry(name, detail.into()));
        }
        all
    }

    fn run(&mut self, name: &str, now: Instant, effects: &mut Vec<Effect>) {
        match name {
            "quit" => self.leave(Leave::Quit, now, effects),
            "servers" if self.options.servers => self.leave(Leave::Servers, now, effects),
            "new" => self.leave(Leave::Open(None), now, effects),
            "resume" => match self.client.list_sessions() {
                Some(request) => {
                    effects.push(Effect::Send(request));
                    self.popup =
                        Some((Popup::Sessions { query: String::new(), loading: true }, Picker::new(Vec::new(), "")));
                }
                None => self.toast("Not connected", now),
            },
            "reconnect" => match self.client.reconnect() {
                Some(request) => effects.push(Effect::Send(request)),
                None => self.toast("Already connected", now),
            },
            "login" => match self.client.log_in() {
                Some(request) => effects.push(Effect::Send(request)),
                None => self.toast("Not possible now", now),
            },
            "help" => self.help = true,
            "settings" => self.open_settings(),
            "copy" => {
                let answer = self.client.session().and_then(|s| {
                    (0..s.transcript.len()).rev().find_map(|at| match s.transcript.get(at)?.into_owned() {
                        Item::Assistant { text } => Some(text),
                        _ => None,
                    })
                });
                match answer {
                    Some(text) => self.copy(text, now, effects),
                    None => self.toast("There is no answer yet", now),
                }
            }
            setting => self.open_values(setting),
        }
    }

    /// Whether the work ends when the connection does.
    fn stops_work(&self) -> bool {
        let sent = |o: &Outgoing| matches!(o.delivery, Delivery::Sent | Delivery::Visible);
        let busy = self.client.session().is_some_and(Session::is_busy) || self.client.outbox().iter().any(sent);
        self.client.capabilities().local && busy
    }

    /// Leave the session. If that stops work, the user has to confirm it.
    fn leave(&mut self, leave: Leave, now: Instant, effects: &mut Vec<Effect>) {
        if !self.stops_work() {
            return self.leave_now(leave, now, effects);
        }
        let entry =
            |label: &str, value: &str| Entry { label: label.into(), detail: String::new(), value: value.into() };
        let entries = vec![entry("Stay", ""), entry("Stop the work and leave", "leave")];
        self.popup = Some((Popup::Leave(leave), Picker::new(entries, "")));
    }

    fn leave_now(&mut self, leave: Leave, now: Instant, effects: &mut Vec<Effect>) {
        match leave {
            Leave::Quit => effects.push(Effect::Quit),
            Leave::Servers => effects.push(Effect::Servers),
            Leave::Open(session) => match self.client.open_session(session) {
                Some(request) => {
                    self.view = View::default();
                    effects.push(Effect::Send(request));
                }
                None => self.toast("Wait for the connection", now),
            },
        }
    }

    /// Show the sessions that were listed.
    fn show_sessions(&mut self) {
        let open = self.client.session().map(|s| (&s.id, s.cwd.as_str()));
        let time = today();
        let entry = |s: &SessionEntry| {
            let mut parts = Vec::new();
            if open.is_some_and(|(id, _)| *id == s.id) {
                parts.push("open now".to_owned());
            }
            parts.extend(s.updated.map(|at| ago(time, at)));
            if open.is_none_or(|(_, cwd)| cwd != s.cwd) {
                parts.push(acp_cli_core::text::reveal(&s.cwd));
            }
            let label =
                s.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| acp_cli_core::text::reveal(&s.id.0));
            Entry { label, detail: parts.join(" · "), value: s.id.to_string() }
        };
        let entries = self.client.sessions().into_iter().flatten().map(entry).collect();
        let query = match self.popup.take() {
            Some((Popup::Sessions { query, .. }, _)) => query,
            _ => String::new(),
        };
        let picker = Picker::new(entries, &query);
        self.popup = Some((Popup::Sessions { query, loading: false }, picker));
    }

    fn open_modes(&mut self) {
        let settings = self.client.session().into_iter().flat_map(|s| &s.settings);
        // Not the next mode at once, because that may be one in which the agent no longer asks.
        if let Some(id) = settings.into_iter().find(|s| s.role == SettingRole::Mode).map(|s| s.id.clone()) {
            self.open_values(&id);
        }
    }

    /// Open, update or close what the text in the composer asks for.
    fn suggest(&mut self) {
        if !matches!(self.popup, None | Some((Popup::Commands | Popup::Files, _))) {
            return;
        }
        self.popup = None;
        if self.composer.text() == self.dismissed && !self.dismissed.is_empty() {
            return;
        }
        self.dismissed.clear();
        if let Some(query) = self.composer.command() {
            let mut all: Vec<Entry> = self
                .commands()
                .map(|c| Entry {
                    label: format!("/{}", c.name),
                    detail: c.description.clone(),
                    value: format!("/{}", c.name),
                })
                .collect();
            for own in self.own_commands() {
                if !all.iter().any(|e| e.label == own.label) {
                    all.push(own);
                }
            }
            let picker = Picker::new(all, query);
            if !picker.is_empty() {
                self.popup = Some((Popup::Commands, picker));
            }
        } else if self.options.files
            && let Some((_, query)) = self.composer.mention()
        {
            let entry = |f: &String| Entry { label: f.clone(), detail: String::new(), value: f.clone() };
            let picker = Picker::new(self.files.iter().flatten().map(entry).collect(), query);
            if !picker.is_empty() || self.files.is_none() {
                self.popup = Some((Popup::Files, picker));
            }
        }
    }

    fn open_history(&mut self) {
        let mut entries: Vec<Entry> = Vec::new();
        for text in self.composer.history().rev() {
            let label = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !entries.iter().any(|e| e.value == *text) {
                entries.push(Entry { label, detail: String::new(), value: text.clone() });
            }
        }
        self.popup = Some((Popup::History(String::new()), Picker::new(entries, "")));
    }

    fn open_settings(&mut self) {
        let settings = self.client.session().into_iter().flat_map(|s| &s.settings);
        let entries = settings
            .map(|s| {
                let value = s.values.iter().find(|v| v.id == s.value).map_or(&s.value, |v| &v.name);
                Entry { label: s.name.clone(), detail: value.clone(), value: s.id.clone() }
            })
            .collect();
        self.popup = Some((Popup::Settings(String::new()), Picker::new(entries, "")));
    }

    fn open_values(&mut self, id: &str) {
        let Some(setting) = self.client.session().and_then(|s| s.settings.iter().find(|s| s.id == id)) else { return };
        let entry = |v: &acp_cli_core::model::SettingValue| {
            let current = (v.id == setting.value).then(|| "current".to_owned());
            let detail = current.into_iter().chain(v.detail.clone()).collect::<Vec<_>>().join(" · ");
            Entry { label: v.name.clone(), detail, value: v.id.clone() }
        };
        let mut picker = Picker::new(setting.values.iter().map(entry).collect(), "");
        picker.select(&setting.value);
        self.popup = Some((Popup::Values { setting: id.to_owned(), query: String::new() }, picker));
    }

    fn dismiss(&mut self) {
        if matches!(self.popup.take(), Some((Popup::Commands | Popup::Files, _))) {
            self.composer.text().clone_into(&mut self.dismissed);
        }
    }

    /// Returns whether the key was for the popup.
    fn popup_key(&mut self, key: KeyEvent, now: Instant, effects: &mut Vec<Effect>) -> bool {
        let Some((popup, picker)) = &mut self.popup else { return false };
        let control = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Esc => self.dismiss(),
            KeyCode::Up => picker.step(false),
            KeyCode::Down | KeyCode::BackTab => picker.step(true),
            KeyCode::Char('p') if control => picker.step(false),
            KeyCode::Char('n') if control => picker.step(true),
            KeyCode::Tab if matches!(popup, Popup::Commands) => {
                if let Some(entry) = picker.current() {
                    let text = format!("{} ", entry.value);
                    self.composer.set(&text);
                    self.popup = None;
                }
            }
            KeyCode::Enter | KeyCode::Tab if key.modifiers.is_empty() => {
                // Nothing to choose, so the key means what it always does.
                if picker.current().is_none() && matches!(popup, Popup::Files) {
                    self.popup = None;
                    return false;
                }
                self.choose(now, effects);
            }
            code => {
                let (Popup::History(query)
                | Popup::Settings(query)
                | Popup::Values { query, .. }
                | Popup::Sessions { query, .. }) = popup
                else {
                    return matches!(popup, Popup::Leave(_));
                };
                match code {
                    KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                        query.push(c);
                    }
                    KeyCode::Backspace => {
                        query.pop();
                    }
                    KeyCode::Char('r') if control => picker.step(true),
                    _ => return true,
                }
                if !control {
                    picker.search(query);
                }
            }
        }
        true
    }

    fn choose(&mut self, now: Instant, effects: &mut Vec<Effect>) {
        // It would be gone when the list arrives.
        if matches!(self.popup, Some((Popup::Sessions { loading: true, .. }, _))) {
            return;
        }
        let Some((popup, picker)) = self.popup.take() else { return };
        let Some(entry) = picker.current() else { return };
        match popup {
            Popup::Commands => {
                self.composer.set(&entry.value);
                self.submit(now, effects);
            }
            Popup::Files => {
                if let Some((range, _)) = self.composer.mention() {
                    self.composer.complete(range, &entry.value, &self.theme);
                }
            }
            Popup::History(_) => self.composer.set(&entry.value),
            Popup::Settings(_) => self.open_values(&entry.value),
            Popup::Values { setting, .. } => match self.client.set(&setting, &entry.value) {
                Some(request) => effects.push(Effect::Send(request)),
                None => self.toast("Not connected", now),
            },
            Popup::Sessions { .. } => {
                let mut sessions = self.client.sessions().into_iter().flatten();
                let chosen = sessions.find(|s| s.id.0 == entry.value).cloned();
                let is_open = self.client.session().is_some_and(|s| s.id.0 == entry.value);
                if let Some(session) = chosen.filter(|_| !is_open) {
                    self.leave(Leave::Open(Some(session)), now, effects);
                }
            }
            Popup::Leave(leave) if !entry.value.is_empty() => self.leave_now(leave, now, effects),
            Popup::Leave(_) => {}
        }
    }

    // Drawing.

    pub fn draw(&mut self, frame: &mut Frame, now: Instant) {
        let area = frame.area();
        let buf = frame.buffer_mut();
        if area.width < 8 || area.height < 4 {
            return buf.set_style(area, self.theme.dim);
        }
        let tick = now.saturating_duration_since(self.started).as_millis() / TICK.as_millis();
        let spinner = SPINNER[usize::try_from(tick % 10).unwrap_or_default()];
        let work = self.work(area.width, spinner, now);
        let status = area.height > 6;
        let question = self.client.question();
        let most = area.height.saturating_sub(4).max(1);
        let input = match (question, &self.card) {
            (Some((_, q)), Some(card)) => card.height(q, area.width, &self.theme).min(most * 2 / 3),
            _ => self.composer.height(area.width).min((area.height / 3).max(1)),
        };
        let work_rows = u16::try_from(work.len()).unwrap_or(0).min(most.saturating_sub(input));
        let areas = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(work_rows),
            Constraint::Length(1),
            Constraint::Length(input),
            Constraint::Length(u16::from(status)),
        ])
        .split(area);
        let (view, work_area, rule, input, bottom) = (areas[0], areas[1], areas[2], areas[3], areas[4]);

        if let Some(content) = content!(self) {
            self.view.draw(content, view, buf, spinner);
            if content.transcript.is_empty() {
                let hint = Line::styled("  Ask something. / shows the commands, ? the keys.", self.theme.dim);
                buf.set_line(view.x, view.y, &hint, view.width);
            } else if !self.view.follows() && view.height > 1 {
                let text = " ↓ Ctrl+End for the latest ";
                let width = u16::try_from(Line::raw(text).width()).unwrap_or(0).min(view.width);
                buf.set_stringn(
                    view.right() - width,
                    view.bottom() - 1,
                    text,
                    usize::from(width),
                    self.theme.accent.patch(self.theme.user),
                );
            }
        }
        for (line, y) in work.iter().zip(work_area.y..work_area.bottom()) {
            buf.set_line(work_area.x, y, line, work_area.width);
        }
        buf.set_string(rule.x, rule.y, "─".repeat(usize::from(rule.width)), self.theme.dim);
        let above = Rect { height: rule.y - area.y, ..area };

        let mut cursor;
        if let (Some(card), Some((session, question))) = (&mut self.card, self.client.question()) {
            let child = session.filter(|s| s.parent.is_some());
            let from = child.map(|s| s.title.as_deref().unwrap_or("a subagent"));
            cursor = card.draw(question, from, input, buf, &self.theme);
        } else {
            let busy = self.client.session().is_some_and(Session::is_busy);
            let hint = match (self.client.is_ready(), busy) {
                (false, _) => "Write already. It can be sent when the connection is there",
                (true, true) => "Write the next prompt",
                (true, false) => "Ask the agent",
            };
            cursor = self.composer.draw(input, buf, &self.theme, hint);
            if let Some((popup, picker)) = &mut self.popup {
                let title = match popup {
                    Popup::Commands => "Commands".into(),
                    Popup::Files if self.files.is_none() => "Looking for files …".into(),
                    Popup::Files => "Files".into(),
                    Popup::History(query) => format!("Earlier prompts: {query}▏"),
                    Popup::Settings(query) => format!("Settings: {query}▏"),
                    Popup::Values { setting, query } => format!("{setting}: {query}▏"),
                    Popup::Sessions { loading: true, .. } => "Looking for sessions …".into(),
                    Popup::Sessions { query, .. } => format!("Sessions: {query}▏"),
                    Popup::Leave(_) => "The agent is working, and leaving stops it".into(),
                };
                picker.draw(&title, above, buf, &self.theme);
            }
        }
        if status {
            self.status(bottom, buf);
        }
        if self.help {
            self.draw_help(area, buf);
            cursor = None;
        }
        if let Some(cursor) = cursor {
            frame.set_cursor_position(cursor);
        }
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
                let mut rows = Vec::new();
                crate::rows::wrap(&Line::raw(text), &[], usize::from(width.saturating_sub(2)), &mut rows);
                for (n, row) in rows.into_iter().take(4).enumerate() {
                    let text = row.line.spans.iter().map(|s| s.content.as_ref()).collect();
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
        let running: Vec<_> = self.client.children().iter().filter(|s| s.is_busy()).collect();
        if let Some(first) = running.first() {
            let name = first.title.as_deref().unwrap_or("a subagent");
            let more = if running.len() > 1 { format!(" and {} more", running.len() - 1) } else { String::new() };
            lines.push(Line::styled(format!("  ↳ {name}{more}"), theme.dim));
        }
        let mut hinted = false;
        for o in self.client.outbox() {
            let text = o.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let (mark, style, note) = match &o.delivery {
                Delivery::Visible => continue,
                Delivery::Sent if session.is_busy() => ("⧗ ", theme.dim, "queued: ".to_owned()),
                Delivery::Sent => ("↑ ", theme.dim, String::new()),
                Delivery::Unknown => ("? ", theme.warning, "may not have arrived: ".to_owned()),
                Delivery::Refused(reason) => ("✗ ", theme.bad, format!("not sent ({reason}): ")),
            };
            let mut line =
                Line::from(vec![Span::styled(mark, style), Span::styled(note, style), Span::styled(text, theme.dim)]);
            let hint = "  Alt+R again · Alt+E edit";
            let wants_hint = !hinted && !matches!(o.delivery, Delivery::Sent);
            shorten(&mut line, usize::from(width).saturating_sub(if wants_hint { hint.len() + 1 } else { 0 }));
            if wants_hint {
                line.push_span(Span::styled(hint, theme.accent));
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
            Some(toast) => (toast.text.clone(), theme.accent),
            None if self.composer.has_stash() => ("draft put away, Ctrl+S".to_owned(), theme.dim),
            None if self.view.all_open() => ("all open, Ctrl+O".to_owned(), theme.dim),
            None => ("? keys".to_owned(), theme.dim),
        };
        let mut right = Line::styled(right, style);
        shorten(&mut right, usize::from(area.width).saturating_sub(4));
        let width = u16::try_from(right.width()).unwrap_or(0);
        let mut left = Line::styled(format!("  {left}"), theme.dim);
        shorten(&mut left, usize::from(area.width.saturating_sub(width + 3)));
        buf.set_line(area.x, area.y, &left, area.width);
        buf.set_line(area.right().saturating_sub(width + 1).max(area.x), area.y, &right, width);
    }

    fn draw_help(&self, area: Rect, buf: &mut Buffer) {
        let keys = HELP.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0) + 4;
        let height = u16::try_from(HELP.len() + 3).unwrap_or(u16::MAX).min(area.height);
        let area = Rect { y: area.bottom() - height, height, ..area };
        Clear.render(area, buf);
        buf.set_string(area.x, area.y, "─".repeat(usize::from(area.width)), self.theme.dim);
        buf.set_stringn(area.x + 2, area.y, " Keys ", usize::from(area.width.saturating_sub(2)), self.theme.accent);
        for ((key, what), y) in HELP.iter().zip(area.y + 1..area.bottom()) {
            let mut line = Line::from(vec![
                Span::styled(format!("  {key:<keys$}"), Style::new().add_modifier(Modifier::BOLD)),
                Span::raw(*what),
            ]);
            shorten(&mut line, usize::from(area.width));
            buf.set_line(area.x, y, &line, area.width);
        }
        if area.height > 2 {
            buf.set_stringn(
                area.x + 2,
                area.bottom() - 1,
                "Any key closes this",
                usize::from(area.width),
                self.theme.dim,
            );
        }
    }
}

fn clock(time: Duration) -> String {
    let s = time.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
}

/// How long something is in the past, both in seconds since 1970.
pub(crate) fn ago(now: u64, then: u64) -> String {
    match now.saturating_sub(then) {
        0..60 => "now".into(),
        s @ 60..3600 => format!("{}m ago", s / 60),
        s @ 3600..86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}
