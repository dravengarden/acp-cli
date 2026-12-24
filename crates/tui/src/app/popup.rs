//! Lists and questions of the interface itself.

use std::time::Instant;

use acp_cli_core::model::{Item, Link, SessionEntry, SessionId, SettingRole};
use acp_cli_core::servers::now as today;
use acp_cli_core::state::{Delivery, Outgoing, Session};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, Effect, in_one_line};
use crate::picker::{Entry, Picker};
use crate::vim::Vim;

pub(super) enum Popup {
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
    /// Messages to go back to.
    Rewind(String),
    /// Subagents to look at.
    Agents(String),
    /// Whether to delete a session, with its name in the list.
    Delete(SessionId, String),
    /// The user wants something that stops the work.
    Leave(Leave),
}

#[derive(Clone)]
pub(super) enum Leave {
    Quit,
    Servers,
    Open(Option<SessionEntry>),
    /// A copy of the session.
    Fork,
}

impl Popup {
    /// What stands above the list.
    pub(super) fn title(&self, files: bool, deletes: bool) -> String {
        match self {
            Self::Commands => "Commands".into(),
            Self::Files if !files => "Looking for files …".into(),
            Self::Files => "Files".into(),
            Self::History(query) => format!("Earlier prompts: {query}▏"),
            Self::Settings(query) => format!("Settings: {query}▏"),
            Self::Values { setting, query } => format!("{setting}: {query}▏"),
            Self::Sessions { loading: true, .. } => "Looking for sessions …".into(),
            Self::Sessions { query, .. } if deletes => format!("Sessions, Ctrl+X deletes: {query}▏"),
            Self::Sessions { query, .. } => format!("Sessions: {query}▏"),
            Self::Rewind(query) => format!("Go back to before: {query}▏"),
            Self::Agents(query) => format!("Subagents: {query}▏"),
            Self::Delete(_, name) => format!("Delete on the server: {name}"),
            Self::Leave(_) => "The agent is working, and leaving stops it".into(),
        }
    }
}

/// Two entries, of which the first changes nothing.
fn confirm(no: &str, yes: &str) -> Picker {
    let entry = |label: &str, value: &str| Entry { label: label.into(), detail: String::new(), value: value.into() };
    Picker::new(vec![entry(no, ""), entry(yes, "yes")], "")
}

impl App {
    pub(super) fn commands(&self) -> impl Iterator<Item = &acp_cli_core::model::Command> {
        self.client.session().into_iter().flat_map(|s| &s.commands)
    }

    /// Commands that the client runs itself.
    pub(super) fn own_commands(&self) -> Vec<Entry> {
        let entry = |name: &str, detail: String| {
            let label = format!("/{name}");
            Entry { value: label.clone(), label, detail }
        };
        let settings = self.client.session().into_iter().flat_map(|s| &s.settings);
        let mut all: Vec<_> = settings.map(|s| entry(&s.id, format!("Change {}", s.name))).collect();
        let failed = self.client.reconnect().is_some();
        let session = self.client.session();
        let can = self.client.capabilities();
        let list = [
            (self.client.link() == &Link::Ready, "resume", "Open an earlier session"),
            (true, "new", "Start a new session"),
            (failed, "reconnect", "Try again to connect"),
            (can.rename && session.is_some(), "rename", "Change the title of the session"),
            (can.fork && session.is_some(), "fork", "Go on with a copy of the session"),
            (self.can_rewind(), "rewind", "Go back to an earlier message"),
            (!self.client.children().is_empty(), "agents", "Look at what a subagent does"),
            (session.is_some_and(|s| !s.transcript.is_empty()), "view", "Show an entry on the whole screen"),
            (self.client.log_in().is_some(), "login", "Log in, or as someone else"),
            (self.options.servers, "servers", "Choose another server"),
        ];
        all.extend(list.iter().filter(|(offered, ..)| *offered).map(|(_, name, detail)| entry(name, (*detail).into())));
        for (name, detail) in [
            ("settings", "Change a setting"),
            ("copy", "Copy the last answer"),
            ("vim", if self.vim.is_some() { "Use the usual keys to write" } else { "Use the keys of Vim to write" }),
            ("help", "Show the keys"),
            ("quit", "Leave"),
        ] {
            all.push(entry(name, detail.into()));
        }
        all
    }

    pub(super) fn run(&mut self, name: &str, argument: &str, now: Instant, effects: &mut Vec<Effect>) {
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
            "rename" => self.rename(argument, now, effects),
            "fork" => self.leave(Leave::Fork, now, effects),
            "rewind" => self.open_rewinds(now),
            "agents" => self.open_agents(),
            "view" => self.open_viewer(now),
            "vim" => {
                self.vim = if self.vim.is_some() { None } else { Some(Vim::default()) };
                self.toast(if self.vim.is_some() { "Esc for the commands of Vim" } else { "The usual keys" }, now);
            }
            "help" => self.help = Some(0),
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
    pub(super) fn stops_work(&self) -> bool {
        let sent = |o: &Outgoing| matches!(o.delivery, Delivery::Sent | Delivery::Visible);
        let busy = self.client.session().is_some_and(Session::is_busy) || self.client.outbox().iter().any(sent);
        self.client.capabilities().local && busy
    }

    /// Leave the session. If that stops work, the user has to confirm it.
    pub(super) fn leave(&mut self, leave: Leave, now: Instant, effects: &mut Vec<Effect>) {
        if !self.stops_work() {
            return self.leave_now(leave, now, effects);
        }
        self.popup = Some((Popup::Leave(leave), confirm("Stay", "Stop the work and leave")));
    }

    fn leave_now(&mut self, leave: Leave, now: Instant, effects: &mut Vec<Effect>) {
        match leave {
            Leave::Quit => effects.push(Effect::Quit),
            Leave::Servers => effects.push(Effect::Servers),
            Leave::Open(session) => match self.client.open_session(session) {
                Some(request) => {
                    self.fresh_view();
                    effects.push(Effect::Send(request));
                }
                None => self.toast("Wait for the connection", now),
            },
            Leave::Fork => match self.client.fork() {
                Some(request) => {
                    self.toast("You go on with a copy", now);
                    effects.push(Effect::Send(request));
                }
                None => self.toast("Not connected", now),
            },
        }
    }

    fn rename(&mut self, title: &str, now: Instant, effects: &mut Vec<Effect>) {
        let Some((id, old)) = self.client.session().map(|s| (s.id.clone(), s.title.clone().unwrap_or_default())) else {
            return;
        };
        if title.is_empty() {
            return self.composer.set(&format!("/rename {old}"));
        }
        match self.client.rename(&id, title) {
            Some(request) => effects.push(Effect::Send(request)),
            None => self.toast("Not connected", now),
        }
    }

    /// Whether the session has a place to go back to.
    pub(super) fn can_rewind(&self) -> bool {
        self.client.session().is_some_and(|s| s.checkpoints.iter().any(|c| c.rewind))
    }

    pub(super) fn open_rewinds(&mut self, now: Instant) {
        let Some(session) = self.client.session() else { return };
        if session.is_busy() {
            return self.toast("Stop the work first", now);
        }
        let entry =
            |(id, text): (String, String)| Entry { label: in_one_line(&text), detail: String::new(), value: id };
        let entries = session.rewinds().into_iter().map(entry).collect();
        self.popup = Some((Popup::Rewind(String::new()), Picker::new(entries, "")));
    }

    fn open_agents(&mut self) {
        let entry = |s: &Session| Entry {
            label: s.title.clone().unwrap_or_else(|| "a subagent".into()),
            detail: if s.is_busy() { "working" } else { "" }.into(),
            value: s.id.to_string(),
        };
        // The one that is busy now is mostly the last.
        let entries = self.client.children().iter().rev().map(entry).collect();
        self.popup = Some((Popup::Agents(String::new()), Picker::new(entries, "")));
    }

    /// Ask whether the selected session shall be deleted.
    fn ask_to_delete(&mut self, now: Instant) {
        let Some((_, picker)) = &self.popup else { return };
        let Some((id, name)) = picker.current().map(|e| (SessionId(e.value.clone()), e.label.clone())) else { return };
        if self.client.session().is_some_and(|s| s.id == id) {
            return self.toast("This session is open", now);
        }
        self.popup = Some((Popup::Delete(id, name), confirm("Keep it", "Delete it for good")));
    }

    /// Show the sessions that were listed.
    pub(super) fn show_sessions(&mut self) {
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
        let (query, selected) = match self.popup.take() {
            Some((Popup::Sessions { query, .. }, picker)) => (query, picker.current().map(|e| e.value.clone())),
            _ => (String::new(), None),
        };
        let mut picker = Picker::new(entries, &query);
        if let Some(selected) = selected {
            picker.select(&selected);
        }
        self.popup = Some((Popup::Sessions { query, loading: false }, picker));
    }

    pub(super) fn open_modes(&mut self) {
        let settings = self.client.session().into_iter().flat_map(|s| &s.settings);
        // Not the next mode at once, because that may be one in which the agent no longer asks.
        if let Some(id) = settings.into_iter().find(|s| s.role == SettingRole::Mode).map(|s| s.id.clone()) {
            self.open_values(&id);
        }
    }

    /// Open, update or close what the text in the composer asks for.
    pub(super) fn suggest(&mut self) {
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

    pub(super) fn open_history(&mut self) {
        let mut entries: Vec<Entry> = Vec::new();
        for text in self.composer.history().rev() {
            let label = in_one_line(text);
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

    pub(super) fn dismiss(&mut self) {
        if matches!(self.popup.take(), Some((Popup::Commands | Popup::Files, _))) {
            self.composer.text().clone_into(&mut self.dismissed);
        }
    }

    /// Returns whether the key was for the popup.
    pub(super) fn popup_key(&mut self, key: KeyEvent, now: Instant, effects: &mut Vec<Effect>) -> bool {
        let Some((popup, picker)) = &mut self.popup else { return false };
        let control = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Esc => self.dismiss(),
            KeyCode::Up => picker.step(false),
            KeyCode::Down | KeyCode::BackTab => picker.step(true),
            KeyCode::Char('p') if control => picker.step(false),
            KeyCode::Char('n') if control => picker.step(true),
            KeyCode::Char('x') if control && self.client.capabilities().delete => {
                if matches!(popup, Popup::Sessions { loading: false, .. }) {
                    self.ask_to_delete(now);
                }
            }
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
                | Popup::Rewind(query)
                | Popup::Agents(query)
                | Popup::Values { query, .. }
                | Popup::Sessions { query, .. }) = popup
                else {
                    return matches!(popup, Popup::Leave(_) | Popup::Delete(..));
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

    pub(super) fn choose(&mut self, now: Instant, effects: &mut Vec<Effect>) {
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
            Popup::Rewind(_) => match self.client.rewind(&entry.value) {
                Some(request) => {
                    let messages = self.client.session().map(Session::rewinds).unwrap_or_default();
                    self.rewinding = messages.into_iter().find(|(id, _)| *id == entry.value);
                    effects.push(Effect::Send(request));
                }
                None => self.toast("Not connected", now),
            },
            Popup::Agents(_) => self.watch(SessionId(entry.value.clone())),
            Popup::Delete(id, _) if !entry.value.is_empty() => match self.client.delete(&id) {
                Some(request) => {
                    effects.push(Effect::Send(request));
                    self.popup =
                        Some((Popup::Sessions { query: String::new(), loading: true }, Picker::new(Vec::new(), "")));
                }
                None => self.toast("Not connected", now),
            },
            Popup::Delete(..) => self.show_sessions(),
            Popup::Leave(leave) if !entry.value.is_empty() => self.leave_now(leave, now, effects),
            Popup::Leave(_) => {}
        }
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
