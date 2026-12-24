//! The interface to one session. It owns no terminal: a host feeds it events and draws it where it likes.

mod draw;
mod popup;

use std::time::{Duration, Instant};

use acp_cli_core::event::{Envelope, Event as ServerEvent, Request};
use acp_cli_core::model::{Activity, Answer, ChoiceKind, Image, ItemId, Link, QuestionId, SessionId, SubmissionId};
use acp_cli_core::state::{Client, Delivery, Outgoing, Session};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use self::popup::Popup;
pub(crate) use self::popup::ago;
use crate::card::Card;
use crate::composer::{Composer, without_images};
use crate::keys::{Does, Keys};
use crate::picker::Picker;
use crate::rows::Row;
use crate::theme::Theme;
use crate::view::{Click, Content, View};
use crate::viewer::{Did, Viewer};
use crate::vim::Vim;

/// How often the spinner moves.
const TICK: Duration = Duration::from_millis(100);
const TOAST: Duration = Duration::from_secs(3);
/// How long the user has to press the key that quits again.
const LEAVING: Duration = Duration::from_secs(2);
/// Two presses of a key within this time are one.
const TWICE: Duration = Duration::from_millis(800);
/// Lines per step of the mouse wheel.
const WHEEL: isize = 3;

/// Entries of a long session that are printed at its start if it is shown without a screen of its own.
const PRINTED: usize = 100;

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
    /// Keep a prompt for later times.
    Remember(String),
    /// Call [`App::attach`] with the image in the clipboard.
    PasteImage,
    /// A text that looks like the path of an image was pasted. Call [`App::attach`] with it, or [`App::insert`] with the
    /// text if it is none.
    Attach {
        path: std::path::PathBuf,
        text: String,
    },
    /// List the files of the working directory and call [`App::files`].
    ListFiles,
    /// The agent needs attention while the user looks elsewhere.
    Notify(&'static str),
    /// Clear the screen and draw everything.
    Repaint,
    Quit,
}

#[derive(Debug, Clone, Default)]
#[expect(clippy::struct_excessive_bools, reason = "each is a choice of its own")]
pub struct Options {
    /// The host can list files for `@`.
    pub files: bool,
    /// The host can show other servers.
    pub servers: bool,
    /// The host can read images.
    pub images: bool,
    /// Write with the keys of Vim.
    pub vim: bool,
    pub keys: Keys,
    /// Prompts of earlier times, the last one at the end.
    pub history: Vec<String>,
}

struct Toast {
    text: String,
    until: Instant,
}

/// What was printed above the interface, if it has no screen of its own.
#[derive(Default)]
struct Printed {
    session: Option<SessionId>,
    entries: usize,
    last: Option<ItemId>,
    /// Rows of the whole terminal.
    screen: u16,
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
    /// The keys are shown, from this row on.
    help: Option<usize>,
    vim: Option<Vim>,
    viewer: Option<Viewer>,
    /// The subagent that is shown, and the view of the session meanwhile.
    watched: Option<(SessionId, View)>,
    /// Where the session is going back to, and the message that was there.
    rewinding: Option<(String, String)>,
    printed: Option<Printed>,
    toast: Option<Toast>,
    /// Ctrl+C or Ctrl+D was pressed and would quit now.
    leaving: Option<Instant>,
    /// Esc was pressed when it had nothing to do.
    escaped: Option<Instant>,
    focused: bool,
    working_since: Option<Instant>,
    started: Instant,
    last_click: Option<(Instant, u16, u16)>,
    /// Where the mouse is held outside the view.
    drag: Option<(u16, u16)>,
}

/// The session on the screen.
fn shown<'a>(client: &'a Client, watched: Option<&(SessionId, View)>) -> Option<&'a Session> {
    match watched {
        Some((id, _)) => client.children().iter().find(|s| s.id == *id),
        None => client.session(),
    }
}

/// The view needs the state, and both belong to the app.
macro_rules! content {
    ($self:ident) => {
        shown(&$self.client, $self.watched.as_ref()).map(|s| Content {
            transcript: &s.transcript,
            busy: s.is_busy(),
            theme: &$self.theme,
        })
    };
}
use content;

impl App {
    #[must_use]
    pub fn new(theme: Theme, mut options: Options, now: Instant) -> Self {
        let mut composer = Composer::default();
        composer.load(std::mem::take(&mut options.history));
        Self {
            client: Client::default(),
            theme,
            vim: options.vim.then(Vim::default),
            options,
            view: View::default(),
            composer,
            popup: None,
            dismissed: String::new(),
            card: None,
            files: None,
            help: None,
            viewer: None,
            watched: None,
            rewinding: None,
            printed: None,
            toast: None,
            leaving: None,
            escaped: None,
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
        let viewer = self.viewer.as_ref().and_then(Viewer::wake);
        [tick, viewer, self.toast.as_ref().map(|t| t.until), self.leaving].into_iter().flatten().min()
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

        let (mut effects, mut listed, mut complains) = (Vec::new(), false, false);
        match &envelope.event {
            ServerEvent::Run { command, environment } => {
                effects.push(Effect::Run { command: command.clone(), environment: environment.clone() });
            }
            ServerEvent::Sessions { .. } => listed = true,
            ServerEvent::Notice { .. } => complains = envelope.session.is_none(),
            ServerEvent::Rewound { checkpoint } => {
                if let Some((_, text)) = self.rewinding.take_if(|(id, _)| id == checkpoint) {
                    // The images went to the server, and are not ours any more.
                    self.composer.put_back(&without_images(&text), Vec::new());
                }
            }
            _ => {}
        }
        let before = self.client.session().map(|s| s.id.clone());
        let signal = self.client.apply(envelope);
        if self.client.session().map(|s| &s.id) != before.as_ref() {
            self.fresh_view();
        } else if self.watched.is_some() && shown(&self.client, self.watched.as_ref()).is_none() {
            self.unwatch();
        }
        if complains && let Some(text) = self.client.complaint().map(str::to_owned) {
            self.toast(text, now);
        }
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

    /// The image the host was asked for. `None` if there is none in the clipboard.
    pub fn attach(&mut self, image: Option<Image>, now: Instant) {
        match image {
            Some(image) => self.composer.attach(image, &self.theme),
            None => self.toast("There is no image in the clipboard here. The path of a file works, too", now),
        }
    }

    /// Insert a text that was pasted.
    pub fn insert(&mut self, text: &str) {
        self.composer.paste(text, &self.theme);
        if let Some(vim) = &mut self.vim {
            vim.insert();
        }
        self.suggest();
    }

    pub fn toast(&mut self, text: impl Into<String>, now: Instant) {
        let text = text.into();
        // A sentence takes longer to read than a word.
        let time = if text.len() > 60 { 3 * TOAST } else { TOAST };
        self.toast = Some(Toast { text, until: now + time });
    }

    /// Take in an event of the terminal.
    pub fn handle(&mut self, event: Event, now: Instant) -> Vec<Effect> {
        let mut effects = Vec::new();
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key, now, &mut effects),
            Event::Mouse(mouse) => self.mouse(mouse, now, &mut effects),
            Event::Paste(text) => {
                self.help = None;
                if self.viewer.is_some() {
                    return effects;
                }
                if let Some(card) = &mut self.card {
                    card.paste(&text, &self.theme);
                } else if !self.takes_images() {
                    self.insert(&text);
                } else if text.is_empty() {
                    // Some terminals say this way that there is something else than text.
                    effects.push(Effect::PasteImage);
                } else if let Some(path) = image_path(&text) {
                    effects.push(Effect::Attach { path, text });
                } else {
                    self.insert(&text);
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

    fn takes_images(&self) -> bool {
        self.options.images && self.client.capabilities().images
    }

    fn key(&mut self, key: KeyEvent, now: Instant, effects: &mut Vec<Effect>) {
        self.view.deselect();
        let leaving = self.leaving.take().is_some();
        let does = self.keys().does(key);
        if does == Some(Does::Repaint) {
            return effects.push(Effect::Repaint);
        }
        if self.viewer.is_some() {
            return self.viewer_key(key, does, now, effects);
        }
        let interrupts = key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('c');
        if self.help_key(key) && !interrupts {
            return;
        }
        match does {
            _ if interrupts => return self.interrupt(leaving, now, effects),
            Some(Does::Quit) if self.composer.is_empty() => {
                if leaving || !self.stops_work() {
                    return effects.push(Effect::Quit);
                }
                return self.leaving = Some(now + LEAVING);
            }
            // Without a screen of its own the rest is in the terminal, and only the viewer can open it.
            Some(Does::View) => return self.open_viewer(now),
            Some(Does::OpenAll) if self.printed.is_some() => return self.open_viewer(now),
            Some(Does::OpenAll) => return self.view.toggle_all(),
            Some(Does::Help) => return self.help = Some(0),
            _ => {}
        }
        if self.popup.is_none() && self.scroll_key(key, does) {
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
        if let Some(vim) = &mut self.vim
            && self.composer.vim(vim, key)
        {
            return self.suggest();
        }
        if self.composer_key(key, does, now, effects) {
            self.suggest();
        }
    }

    fn keys(&self) -> &Keys {
        &self.options.keys
    }

    /// Returns whether the text may have changed.
    fn composer_key(&mut self, key: KeyEvent, does: Option<Does>, now: Instant, effects: &mut Vec<Effect>) -> bool {
        match (key.code, does) {
            (_, Some(Does::NewLine)) => self.composer.newline(),
            (KeyCode::Enter, _) if self.composer.continues() => {}
            (KeyCode::Enter, _) => {
                self.submit(now, effects);
                return false;
            }
            (KeyCode::Esc, _) => {
                if self.watched.is_some() {
                    self.unwatch();
                } else if let Some(request) = self.client.cancel() {
                    effects.push(Effect::Send(request));
                } else if self.composer.is_empty() && self.can_rewind() {
                    if self.escaped.take().is_some_and(|at| now.saturating_duration_since(at) < TWICE) {
                        self.open_rewinds(now);
                    } else {
                        self.escaped = Some(now);
                    }
                }
                return false;
            }
            (_, Some(Does::Mode)) => {
                self.open_modes();
                return false;
            }
            (KeyCode::Char('?'), _) if self.composer.is_empty() => {
                self.help = Some(0);
                return false;
            }
            (_, Some(Does::Editor)) => {
                effects.push(Effect::Edit(self.composer.text().to_owned()));
                return false;
            }
            (_, Some(Does::Stash)) => self.composer.stash(),
            (_, Some(Does::History)) => {
                self.open_history();
                return false;
            }
            (_, Some(Does::PasteImage)) if self.options.images => {
                if self.takes_images() {
                    effects.push(Effect::PasteImage);
                } else {
                    self.toast("This server takes no images", now);
                }
                return false;
            }
            (_, Some(Does::Resend)) if self.undelivered().is_some() => {
                match self.undelivered().and_then(|id| self.client.resend(&id)) {
                    Some(request) => effects.push(Effect::Send(request)),
                    None => self.toast("Not connected yet", now),
                }
                return false;
            }
            (_, Some(Does::EditPrompt)) if self.undelivered().is_some() => {
                if let Some(o) = self.undelivered().and_then(|id| self.client.discard(&id)) {
                    self.composer.put_back(&o.text, o.images);
                }
            }
            _ => {
                if let Some(text) = self.composer.key(key) {
                    self.copy(text, now, effects);
                }
            }
        }
        true
    }

    /// Returns whether the key was for the help.
    fn help_key(&mut self, key: KeyEvent) -> bool {
        let Some(row) = &mut self.help else { return false };
        match key.code {
            KeyCode::Up => *row = row.saturating_sub(1),
            KeyCode::Down => *row += 1,
            KeyCode::PageUp => *row = row.saturating_sub(10),
            KeyCode::PageDown => *row += 10,
            _ => self.help = None,
        }
        true
    }

    fn viewer_key(&mut self, key: KeyEvent, does: Option<Does>, now: Instant, effects: &mut Vec<Effect>) {
        let (Some(viewer), Some(content)) = (&mut self.viewer, content!(self)) else { return self.viewer = None };
        if does == Some(Does::View) {
            return self.viewer = None;
        }
        match viewer.key(key, content) {
            Did::Nothing => {}
            Did::Close => self.viewer = None,
            Did::Copy(text) => self.copy(text, now, effects),
        }
    }

    fn open_viewer(&mut self, now: Instant) {
        let count = shown(&self.client, self.watched.as_ref()).map_or(0, |s| s.transcript.len());
        if count == 0 {
            return self.toast("There is nothing yet", now);
        }
        // Without a screen of its own everything above the interface is in the terminal.
        let at = if self.printed.is_some() { count - 1 } else { self.view.last().min(count - 1) };
        self.viewer = Some(Viewer::new(at, now));
    }

    /// Show what a subagent does.
    fn watch(&mut self, id: SessionId) {
        self.unwatch();
        self.watched = Some((id, std::mem::take(&mut self.view)));
    }

    fn unwatch(&mut self) {
        self.viewer = None;
        if let Some((_, view)) = self.watched.take() {
            self.view = view;
        }
    }

    /// Another session is shown.
    fn fresh_view(&mut self) {
        (self.view, self.watched, self.viewer, self.rewinding) = (View::default(), None, None, None);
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

    fn scroll_key(&mut self, key: KeyEvent, does: Option<Does>) -> bool {
        // They move through the detail of a question.
        let paging = matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) && key.modifiers.is_empty();
        if paging && self.card.is_some() {
            return false;
        }
        let free = key.modifiers.is_empty() && (self.composer.is_empty() || self.card.is_some());
        let does = match key.code {
            KeyCode::Home if free => Some(Does::First),
            KeyCode::End if free => Some(Does::Latest),
            _ => does,
        };
        let Some(
            does @ (Does::PageUp
            | Does::PageDown
            | Does::First
            | Does::Latest
            | Does::PreviousMessage
            | Does::NextMessage),
        ) = does
        else {
            return false;
        };
        // The terminal scrolls by itself.
        if self.printed.is_some() {
            return true;
        }
        let Some(content) = content!(self) else { return false };
        match does {
            Does::PageUp => self.view.page(content, false),
            Does::PageDown => self.view.page(content, true),
            Does::First => self.view.to_start(content),
            Does::Latest => self.view.to_end(),
            Does::PreviousMessage => self.view.to_message(content, false),
            _ => self.view.to_message(content, true),
        }
        true
    }

    fn mouse(&mut self, mouse: MouseEvent, now: Instant, effects: &mut Vec<Effect>) {
        let (column, row) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let down = mouse.kind == MouseEventKind::ScrollDown;
                let by = if down { WHEEL } else { -WHEEL };
                if let Some(viewer) = &mut self.viewer {
                    viewer.scroll(by);
                } else if let Some(row) = &mut self.help {
                    *row = row.saturating_add_signed(by);
                } else if let Some((_, picker)) = &mut self.popup {
                    picker.step(down);
                } else if self.composer.contains(column, row) && self.card.is_none() {
                    self.composer.mouse(mouse);
                } else if let Some(content) = content!(self) {
                    self.view.scroll(content, by);
                }
            }
            _ if self.viewer.is_some() => {}
            MouseEventKind::Down(MouseButton::Left) => {
                self.view.deselect();
                if self.help.take().is_some() {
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
        if let Some(command) = text.strip_prefix('/') {
            let (name, argument) = command.split_once(char::is_whitespace).unwrap_or((command, ""));
            let is_own = !self.commands().any(|c| c.name == name)
                && self.own_commands().iter().any(|c| c.label[1..] == *name)
                && (argument.is_empty() || name == "rename");
            if is_own {
                self.composer.take();
                return self.run(name, argument.trim(), now, effects);
            }
        }
        let Some(request) = self.client.prompt(&text, self.composer.images()) else {
            let text = if self.client.link() == &Link::Ready && self.client.session().is_none() {
                "Open a session first: /resume or /new"
            } else {
                "Not connected. Your draft stays here"
            };
            return self.toast(text, now);
        };
        let remembered = self.composer.take();
        if let Some(vim) = &mut self.vim {
            vim.insert();
        }
        self.unwatch();
        self.view.to_end();
        effects.extend([Effect::Send(request), Effect::Remember(remembered)]);
    }

    // Without a screen of its own: what is finished goes to the terminal, and the rest is drawn below it.

    /// The interface has no screen of its own, but the last rows of one with this many.
    pub(crate) fn inline(&mut self, screen: u16) {
        self.printed.get_or_insert_default().screen = screen;
    }

    /// Forget that the last entries were printed, because the terminal has lost them.
    pub(crate) fn reprint(&mut self) {
        if let Some(printed) = &mut self.printed {
            *printed = Printed { screen: printed.screen, ..Printed::default() };
        }
    }

    /// Whether it needs the whole screen now.
    #[must_use]
    pub(crate) fn is_full(&self) -> bool {
        self.viewer.is_some()
    }

    /// Rows that will not change any more, each of them once. `all` takes the others, too, because this is the end.
    pub(crate) fn finished(&mut self, width: u16, all: bool) -> Vec<Row> {
        let mut rows = Vec::new();
        // The view of a subagent is a view of its own.
        let (Some(printed), None) = (&mut self.printed, &self.watched) else { return rows };
        let Some(session) = self.client.session() else { return rows };
        let content = Content { transcript: &session.transcript, busy: session.is_busy(), theme: &self.theme };
        let t = &session.transcript;
        let note = |text: String| Row::new(ratatui::text::Line::styled(text, self.theme.dim));
        if printed.session.as_ref() != Some(&session.id) {
            if printed.session.is_some() {
                rows.extend([Row::default(), note("  Another session".into())]);
            }
            (printed.session, printed.entries, printed.last) = (Some(session.id.clone()), 0, None);
        } else if let Some(last) = &printed.last
            && t.id(printed.entries - 1) != Some(last)
        {
            // It went back, or has names of its own after a new start.
            let back = t.len() < printed.entries;
            printed.entries = t.position(last).map_or(printed.entries.min(t.len()), |at| at + 1);
            if back {
                rows.extend([Row::default(), note("  The conversation goes on from an earlier message".into())]);
            }
        }
        let runs = |at: &usize| matches!(t.get(*at).as_deref(), Some(acp_cli_core::model::Item::Tool(c)) if !c.status.is_final());
        let until = if content.busy && !all {
            (printed.entries..t.len()).find(runs).unwrap_or(t.len()).min(t.len().saturating_sub(1))
        } else {
            t.len()
        };
        if until > printed.entries + PRINTED {
            let hidden = until - PRINTED - printed.entries;
            let key = self.options.keys.name(Does::View);
            rows.push(note(format!("  … {hidden} earlier entries. {key} shows all")));
            printed.entries += hidden;
        }
        for at in printed.entries..until {
            rows.extend(self.view.rows(content, at, width));
        }
        printed.entries = printed.entries.max(until);
        printed.last = printed.entries.checked_sub(1).and_then(|at| t.id(at)).cloned();
        self.view.skip(printed.entries);
        rows
    }
}

/// A text without breaks, for a list.
fn in_one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The path in a text that a terminal pastes when a file is dropped on it.
fn image_path(text: &str) -> Option<std::path::PathBuf> {
    let text = text.trim();
    if text.contains('\n') || text.len() > 4096 {
        return None;
    }
    let quoted = ['\'', '"'].iter().find_map(|q| text.strip_prefix(*q)?.strip_suffix(*q));
    let path = match (quoted, text.strip_prefix("file://")) {
        (Some(path), _) => path.to_owned(),
        (None, Some(path)) => path.replace("%20", " "),
        // The way a shell wants it.
        (None, None) => {
            let mut out = String::new();
            let mut chars = text.chars();
            while let Some(c) = chars.next() {
                out.extend(if c == '\\' { chars.next() } else { Some(c) });
            }
            out
        }
    };
    let (_, ending) = path.rsplit_once('.')?;
    let is_image = ["png", "jpg", "jpeg", "gif", "webp"].iter().any(|e| ending.eq_ignore_ascii_case(e));
    let is_path = path.starts_with(['/', '~', '.']) || !path.contains(char::is_whitespace);
    let path = match path.strip_prefix("~/") {
        Some(rest) => std::env::home_dir()?.join(rest),
        None => path.into(),
    };
    (is_image && is_path).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_of_an_image_is_recognized() {
        for (text, wanted) in [
            ("/tmp/a b.png", Some("/tmp/a b.png")),
            ("/tmp/a\\ b.PNG ", Some("/tmp/a b.PNG")),
            ("'/tmp/it is.jpg'", Some("/tmp/it is.jpg")),
            ("file:///tmp/a%20b.webp", Some("/tmp/a b.webp")),
            ("look at a.png", None),
            ("/tmp/a.txt", None),
            ("/a.png\n/b.png", None),
        ] {
            assert_eq!(image_path(text).as_deref(), wanted.map(std::path::Path::new), "{text}");
        }
    }
}
