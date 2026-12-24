//! Turns what an agent sends into events of the core. It does no input or output, so recorded traffic can test it.

use std::collections::HashMap;
use std::fmt::Write as _;

use acp_cli_core::event::{Event, ToolPatch};
use acp_cli_core::model::{
    Activity, Command, ItemId, Level, PlanStep, Role, SessionId, Setting, SettingRole, SettingValue, Stop, ToolContent,
    ToolKind, ToolStatus, Usage,
};
use agent_client_protocol::schema::MaybeUndefined;
use agent_client_protocol::v2::schema;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;

/// Output kept for a command that no tool call has named yet.
const EARLY: usize = 256 * 1024;

/// An event and the session it belongs to.
pub type Mapped = (SessionId, Event);

/// What has to be remembered between updates.
#[derive(Debug, Default)]
pub struct Mapper {
    sessions: HashMap<SessionId, Track>,
    /// For entries that have no name of their own.
    next: u64,
}

#[derive(Debug, Default)]
struct Track {
    cwd: String,
    title: Option<String>,
    parent: Option<SessionId>,
    terminals: HashMap<String, Terminal>,
    plans: Vec<(String, Vec<PlanStep>)>,
    used: Option<u64>,
    size: Option<u64>,
    /// Settings whose value is a boolean on the wire.
    switches: Vec<String>,
    /// The arguments of tool calls that are not over. A permission may be asked for without repeating them.
    inputs: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Default)]
struct Terminal {
    /// The tool calls that show it.
    shown_by: Vec<ItemId>,
    /// What arrived before the first of them.
    early: String,
    end: Option<String>,
    /// The first bytes of a character whose rest is still missing.
    rest: Vec<u8>,
}

impl Terminal {
    fn text(&mut self, data: &str) -> String {
        let mut bytes = std::mem::take(&mut self.rest);
        // What is not base64 cannot be shown.
        bytes.extend(BASE64_STANDARD.decode(data).unwrap_or_default());
        if let Err(e) = std::str::from_utf8(&bytes)
            && e.error_len().is_none()
        {
            self.rest = bytes.split_off(e.valid_up_to());
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Mapper {
    /// Begin a session that was created or resumed. What was known about it is forgotten.
    pub fn open(&mut self, id: &SessionId, cwd: &str) {
        self.sessions.insert(id.clone(), Track { cwd: cwd.to_owned(), ..Track::default() });
    }

    pub fn update(&mut self, id: &SessionId, update: schema::SessionUpdate) -> Vec<Mapped> {
        use schema::SessionUpdate as U;

        let mut child = None;
        let events = match update {
            U::UserMessageChunk(c) => vec![appended(Role::User, &c)],
            U::AgentMessageChunk(c) => vec![appended(Role::Assistant, &c)],
            U::AgentThoughtChunk(c) => vec![appended(Role::Thought, &c)],
            U::UserMessage(m) => replaced(Role::User, &m.message_id, m.content),
            U::AgentMessage(m) => replaced(Role::Assistant, &m.message_id, m.content),
            U::AgentThought(m) => replaced(Role::Thought, &m.message_id, m.content),
            // What an agent tells another one is the prompt of that one.
            U::SessionMessageChunk(m) => {
                vec![Event::TextAppended {
                    id: message(Role::User, &m.message_id),
                    role: Role::User,
                    text: block(&m.content),
                }]
            }
            U::SessionMessage(m) => replaced(Role::User, &m.message_id, m.content),
            U::StateUpdate(s) => vec![Event::Activity { activity: activity(&s) }],
            U::ToolCallUpdate(call) => self.tool(id, call),
            U::ToolCallContentChunk(c) => self.tool_chunk(id, &c),
            U::TerminalUpdate(t) => self.terminal(id, &t),
            U::TerminalOutputChunk(c) => {
                let terminal = self.track(id).terminals.entry(c.terminal_id.0.to_string()).or_default();
                let text = terminal.text(&c.data);
                output(terminal, &c.terminal_id.0, &text, false, None)
            }
            U::PlanUpdate(p) => self.plan(id, p.plan),
            U::PlanRemoved(p) => {
                let track = self.track(id);
                track.plans.retain(|(plan, _)| *plan != *p.plan_id.0);
                vec![Event::Plan { steps: track.plans.iter().flat_map(|(_, s)| s.clone()).collect() }]
            }
            U::AvailableCommandsUpdate(c) => vec![commands(&c.available_commands)],
            U::ConfigOptionUpdate(c) => vec![self.settings(id, &c.config_options)],
            U::SessionInfoUpdate(i) => match i.title {
                MaybeUndefined::Undefined => Vec::new(),
                title => vec![Event::Title { title: title.take() }],
            },
            U::UsageUpdate(u) => {
                let track = self.track(id);
                u.used.update_to(&mut track.used);
                u.size.update_to(&mut track.size);
                let usage = Usage { used: track.used.unwrap_or(0), size: track.size.unwrap_or(0) };
                vec![Event::Usage { usage }]
            }
            U::Notice(n) => {
                let level = match n.severity {
                    schema::NoticeSeverity::Warning => Level::Warning,
                    schema::NoticeSeverity::Error => Level::Error,
                    _ => Level::Info,
                };
                let text = n.description.map_or(n.title.clone(), |d| format!("{}\n{d}", n.title));
                vec![self.notice(level, text)]
            }
            U::CursorUpdate(c) => vec![Event::Checkpoint {
                id: c.cursor_id.0.to_string(),
                place: c.anchor.as_ref().and_then(place),
                rewind: match c.capabilities {
                    MaybeUndefined::Undefined => None,
                    capabilities => Some(capabilities.take().is_some_and(|c| c.rewind.is_some())),
                },
            }],
            U::SessionRewound(r) => vec![Event::Rewound { checkpoint: r.cursor_id.0.to_string() }],
            U::CompactionUpdate(c) => compaction(&c),
            U::SubagentUpdate(s) => {
                child = Some(SessionId(s.session_id.0.to_string()));
                self.subagent(id, s)
            }
            // The connection waits for the end of a replay. The rest is not for this interface, or not known yet.
            _ => Vec::new(),
        };
        let session = child.unwrap_or_else(|| id.clone());
        events.into_iter().map(|e| (session.clone(), e)).collect()
    }

    /// An entry that no later update refers to.
    pub fn notice(&mut self, level: Level, text: String) -> Event {
        self.next += 1;
        Event::Notice { id: ItemId(format!("notice:{}", self.next)), level, text }
    }

    pub fn settings(&mut self, id: &SessionId, options: &[schema::SessionConfigOption]) -> Event {
        let track = self.track(id);
        track.switches.clear();
        let mut settings = Vec::new();
        for option in options {
            let id = option.config_id.0.to_string();
            let (value, values) = match &option.kind {
                schema::SessionConfigKind::Select(select) => {
                    (select.current_value.0.to_string(), select_values(&select.options))
                }
                schema::SessionConfigKind::Boolean(switch) => {
                    track.switches.push(id.clone());
                    let value = |id: &str, name: &str| SettingValue { id: id.into(), name: name.into(), detail: None };
                    (switch.current_value.to_string(), vec![value("true", "On"), value("false", "Off")])
                }
                _ => continue,
            };
            let role = match option.category {
                Some(schema::SessionConfigOptionCategory::Model) => SettingRole::Model,
                Some(schema::SessionConfigOptionCategory::ThoughtLevel) => SettingRole::Effort,
                Some(schema::SessionConfigOptionCategory::Mode) => SettingRole::Mode,
                _ => SettingRole::Other,
            };
            settings.push(Setting { id, name: option.name.clone(), role, value, values });
        }
        Event::Settings { settings }
    }

    /// The value of a setting as the agent wants it.
    #[must_use]
    pub fn setting_value(&self, id: &SessionId, setting: &str, value: &str) -> schema::SessionConfigOptionValue {
        let is_switch = self.sessions.get(id).is_some_and(|t| t.switches.iter().any(|s| s == setting));
        if is_switch {
            schema::SessionConfigOptionValue::Boolean { value: value == "true" }
        } else {
            schema::SessionConfigOptionValue::Id { value: value.into() }
        }
    }

    #[must_use]
    pub fn cwd(&self, id: &SessionId) -> &str {
        self.sessions.get(id).map_or("", |t| &t.cwd)
    }

    /// The arguments of a tool call, if the agent told them.
    #[must_use]
    pub fn input(&self, session: &SessionId, call: &schema::ToolCallId) -> Option<&serde_json::Value> {
        self.sessions.get(session)?.inputs.get(&*call.0)
    }

    fn track(&mut self, id: &SessionId) -> &mut Track {
        self.sessions.entry(id.clone()).or_default()
    }

    /// Also for the call that a permission is asked for.
    pub fn tool(&mut self, session: &SessionId, call: schema::ToolCallUpdate) -> Vec<Event> {
        let id = tool_id(&call.tool_call_id);
        let inputs = &mut self.track(session).inputs;
        if let MaybeUndefined::Value(input) = call.raw_input {
            inputs.insert(call.tool_call_id.0.to_string(), input);
        }
        if call.status.value().is_some_and(|s| tool_status(s).is_final()) {
            inputs.remove(&*call.tool_call_id.0);
        }
        let title = match (call.title, call.name) {
            (MaybeUndefined::Value(title), _) if !title.is_empty() => Some(title),
            _ => None,
        };
        let kind = match call.kind {
            MaybeUndefined::Undefined => None,
            kind => Some(kind.take().map_or(ToolKind::Other, |k| tool_kind(&k))),
        };
        let status = match call.status {
            MaybeUndefined::Undefined => None,
            status => Some(status.take().map_or(ToolStatus::Pending, |s| tool_status(&s))),
        };
        let mut early = Vec::new();
        let content = match call.content {
            MaybeUndefined::Undefined => None,
            content => {
                let parts = content.take().unwrap_or_default();
                Some(parts.iter().map(|part| self.content(session, &id, part, &mut early)).collect())
            }
        };
        let mut events = vec![Event::Tool { id, patch: ToolPatch { title, kind, status, content } }];
        events.extend(early);
        events
    }

    fn tool_chunk(&mut self, session: &SessionId, chunk: &schema::ToolCallContentChunk) -> Vec<Event> {
        let id = tool_id(&chunk.tool_call_id);
        let mut early = Vec::new();
        let part = self.content(session, &id, &chunk.content, &mut early);
        let mut events = vec![Event::ToolContentAdded { id, content: part }];
        events.extend(early);
        events
    }

    /// `early` gets the output that a command had before the call named it.
    fn content(
        &mut self,
        session: &SessionId,
        call: &ItemId,
        part: &schema::ToolCallContent,
        early: &mut Vec<Event>,
    ) -> ToolContent {
        match part {
            schema::ToolCallContent::Content(c) => ToolContent::Text { text: block(&c.content) },
            schema::ToolCallContent::Diff(diff) => {
                let cwd = &self.track(session).cwd;
                match &diff.patch {
                    Some(patch) if patch.format == schema::DiffPatchFormat::GitPatch => {
                        ToolContent::Patch { text: relative_patch(&patch.text, cwd) }
                    }
                    _ => ToolContent::output(changes(diff, cwd)),
                }
            }
            schema::ToolCallContent::Terminal(t) => {
                let name = t.terminal_id.0.to_string();
                let terminal = self.track(session).terminals.entry(name.clone()).or_default();
                if !terminal.shown_by.contains(call) {
                    terminal.shown_by.push(call.clone());
                    if !terminal.early.is_empty() || terminal.end.is_some() {
                        early.push(Event::ToolOutput {
                            id: call.clone(),
                            terminal: Some(name.clone()),
                            text: std::mem::take(&mut terminal.early),
                            whole: true,
                            end: terminal.end.clone(),
                        });
                    }
                }
                ToolContent::Output { terminal: Some(name), text: String::new(), end: None }
            }
            schema::ToolCallContent::Session(s) => {
                let child = SessionId(s.session_id.0.to_string());
                let title = self.sessions.get(&child).and_then(|t| t.title.clone());
                ToolContent::Text { text: format!("↳ {}", title.as_deref().unwrap_or("Subagent")) }
            }
            _ => ToolContent::Text { text: "[content of a kind that is not known]".into() },
        }
    }

    fn terminal(&mut self, session: &SessionId, update: &schema::TerminalUpdate) -> Vec<Event> {
        let terminal = self.track(session).terminals.entry(update.terminal_id.0.to_string()).or_default();
        let end = update.exit_status.value().and_then(|status| match (status.exit_code, &status.signal) {
            (_, Some(signal)) => Some(format!("ended by {signal}")),
            (Some(0) | None, None) => None,
            (Some(code), None) => Some(format!("exit code {code}")),
        });
        let text = match &update.output {
            MaybeUndefined::Undefined if end.is_none() => return Vec::new(),
            MaybeUndefined::Undefined => None,
            MaybeUndefined::Null => Some(String::new()),
            MaybeUndefined::Value(o) => {
                terminal.rest.clear();
                Some(terminal.text(&o.data))
            }
        };
        let whole = text.is_some();
        output(terminal, &update.terminal_id.0, &text.unwrap_or_default(), whole, end.as_deref())
    }

    fn plan(&mut self, session: &SessionId, plan: schema::PlanUpdateContent) -> Vec<Event> {
        match plan {
            schema::PlanUpdateContent::Items(items) => {
                let step = |e: schema::PlanEntry| {
                    let status = match e.status {
                        schema::PlanEntryStatus::Completed => ToolStatus::Done,
                        schema::PlanEntryStatus::InProgress => ToolStatus::Running,
                        schema::PlanEntryStatus::Cancelled => ToolStatus::Cancelled,
                        _ => ToolStatus::Pending,
                    };
                    PlanStep { text: e.content, status }
                };
                let (id, steps) = (items.plan_id.0.to_string(), items.entries.into_iter().map(step).collect());
                let track = self.track(session);
                match track.plans.iter_mut().find(|(plan, _)| *plan == id) {
                    Some((_, old)) => *old = steps,
                    None => track.plans.push((id, steps)),
                }
                vec![Event::Plan { steps: track.plans.iter().flat_map(|(_, s)| s.clone()).collect() }]
            }
            schema::PlanUpdateContent::Markdown(plan) => {
                let id = ItemId(format!("plan:{}", plan.plan_id.0));
                vec![Event::TextReplaced { id, role: Role::Assistant, text: plan.content }]
            }
            _ => Vec::new(),
        }
    }

    fn subagent(&mut self, parent: &SessionId, update: schema::SubagentUpdate) -> Vec<Event> {
        let id = SessionId(update.session_id.0.to_string());
        let parent_cwd = self.cwd(parent).to_owned();
        let is_new = self.sessions.get(&id).is_none_or(|t| t.parent.is_none());
        let track = self.track(&id);
        track.parent = Some(parent.clone());
        let named = !update.title.is_undefined();
        update.title.update_to(&mut track.title);
        if let MaybeUndefined::Value(cwd) = &update.cwd {
            track.cwd = cwd.0.display().to_string();
        } else if track.cwd.is_empty() {
            track.cwd = parent_cwd;
        }
        let mut events = Vec::new();
        if is_new || named {
            events.push(Event::Opened {
                title: track.title.clone(),
                cwd: track.cwd.clone(),
                parent: Some(parent.clone()),
            });
        }
        if let MaybeUndefined::Value(state) = &update.state {
            events.push(Event::Activity { activity: activity(state) });
        }
        events
    }
}

/// Send the output to the tool calls that show the command, or keep it for the first one that will.
fn output(terminal: &mut Terminal, name: &str, text: &str, whole: bool, end: Option<&str>) -> Vec<Event> {
    if end.is_some() {
        terminal.end = end.map(str::to_owned);
    }
    if terminal.shown_by.is_empty() {
        if whole {
            terminal.early.clear();
        }
        terminal.early.push_str(text);
        if terminal.early.len() > EARLY {
            let mut cut = terminal.early.len() - EARLY;
            while !terminal.early.is_char_boundary(cut) {
                cut += 1;
            }
            terminal.early.drain(..cut);
        }
        return Vec::new();
    }
    let event = |id: &ItemId| Event::ToolOutput {
        id: id.clone(),
        terminal: Some(name.to_owned()),
        text: text.to_owned(),
        whole,
        end: end.map(str::to_owned),
    };
    terminal.shown_by.iter().map(event).collect()
}

/// An agent may use one name for a message and the thought before it.
fn message(role: Role, id: &schema::MessageId) -> ItemId {
    let role = match role {
        Role::User => "user",
        Role::Assistant => "agent",
        Role::Thought => "thought",
    };
    ItemId(format!("{role}:{}", id.0))
}

/// The entry of a prompt that the agent accepted.
#[must_use]
pub fn prompt_id(id: &schema::MessageId) -> ItemId {
    message(Role::User, id)
}

fn tool_id(id: &schema::ToolCallId) -> ItemId {
    ItemId(format!("tool:{}", id.0))
}

fn appended(role: Role, chunk: &schema::ContentChunk) -> Event {
    Event::TextAppended { id: message(role, &chunk.message_id), role, text: block(&chunk.content) }
}

fn replaced(role: Role, id: &schema::MessageId, content: MaybeUndefined<Vec<schema::ContentBlock>>) -> Vec<Event> {
    match content {
        MaybeUndefined::Undefined => Vec::new(),
        content => {
            let text = content.take().unwrap_or_default().iter().map(block).collect();
            vec![Event::TextReplaced { id: message(role, id), role, text }]
        }
    }
}

/// A block as Markdown.
fn block(content: &schema::ContentBlock) -> String {
    match content {
        schema::ContentBlock::Text(t) => t.text.clone(),
        schema::ContentBlock::Image(i) => format!("[image: {}]", i.mime_type.0),
        schema::ContentBlock::Audio(a) => format!("[audio: {}]", a.mime_type.0),
        schema::ContentBlock::ResourceLink(l) => {
            format!("[{}]({})", l.title.as_ref().unwrap_or(&l.name).replace(['[', ']'], ""), l.uri)
        }
        schema::ContentBlock::Resource(r) => match &r.resource {
            schema::EmbeddedResourceResource::TextResourceContents(t) => format!("[file: {}]", t.uri),
            schema::EmbeddedResourceResource::BlobResourceContents(b) => format!("[file: {}]", b.uri),
            _ => "[file]".into(),
        },
        _ => "[content of a kind that is not known]".into(),
    }
}

fn activity(state: &schema::StateUpdate) -> Activity {
    match state {
        schema::StateUpdate::Idle(idle) => Activity::Idle { stop: idle.stop_reason.as_ref().map(stop) },
        schema::StateUpdate::RequiresAction(_) => Activity::Waiting,
        schema::StateUpdate::Unknown(_) => Activity::Unknown,
        // A state that is not known is not an idle one.
        _ => Activity::Running,
    }
}

fn stop(reason: &schema::StopReason) -> Stop {
    match reason {
        schema::StopReason::EndTurn => Stop::Done,
        schema::StopReason::Cancelled => Stop::Cancelled,
        schema::StopReason::MaxTokens => Stop::Failed("The answer reached the limit of tokens".into()),
        schema::StopReason::MaxTurnRequests => Stop::Failed("The turn reached the limit of requests".into()),
        schema::StopReason::Refusal => Stop::Failed("The model refused to go on".into()),
        schema::StopReason::Error(e) => {
            Stop::Failed(e.error.as_ref().map_or_else(|| "The agent failed".into(), |e| e.message.clone()))
        }
        schema::StopReason::Other(o) => Stop::Failed(format!("Stopped: {}", o.stop_reason)),
        _ => Stop::Failed("Stopped for a reason that is not known".into()),
    }
}

fn tool_kind(kind: &schema::ToolKind) -> ToolKind {
    match kind {
        schema::ToolKind::Read => ToolKind::Read,
        schema::ToolKind::Edit => ToolKind::Edit,
        schema::ToolKind::Delete => ToolKind::Delete,
        schema::ToolKind::Move => ToolKind::Move,
        schema::ToolKind::Search => ToolKind::Search,
        schema::ToolKind::Execute => ToolKind::Execute,
        schema::ToolKind::Think => ToolKind::Think,
        schema::ToolKind::Fetch => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

fn tool_status(status: &schema::ToolCallStatus) -> ToolStatus {
    match status {
        schema::ToolCallStatus::Pending => ToolStatus::Pending,
        schema::ToolCallStatus::Paused => ToolStatus::Paused,
        schema::ToolCallStatus::Completed => ToolStatus::Done,
        schema::ToolCallStatus::Failed => ToolStatus::Failed,
        schema::ToolCallStatus::Cancelled => ToolStatus::Cancelled,
        _ => ToolStatus::Running,
    }
}

pub fn commands(commands: &[schema::AvailableCommand]) -> Event {
    let command = |c: &schema::AvailableCommand| match c {
        schema::AvailableCommand::Command(c) => {
            Some(Command { name: c.name.clone(), description: c.description.clone() })
        }
        _ => None,
    };
    Event::Commands { commands: commands.iter().filter_map(command).collect() }
}

fn select_values(options: &schema::SessionConfigSelectOptions) -> Vec<SettingValue> {
    let value = |o: &schema::SessionConfigSelectOption, group: Option<&str>| SettingValue {
        id: o.value.0.to_string(),
        name: o.name.clone(),
        detail: match (group, &o.description) {
            (Some(group), Some(text)) => Some(format!("{group} · {text}")),
            (Some(group), None) => Some(group.to_owned()),
            (None, text) => text.clone(),
        },
    };
    match options {
        schema::SessionConfigSelectOptions::Ungrouped(options) => options.iter().map(|o| value(o, None)).collect(),
        schema::SessionConfigSelectOptions::Grouped(groups) => {
            groups.iter().flat_map(|g| g.options.iter().map(|o| value(o, Some(&g.name)))).collect()
        }
        _ => Vec::new(),
    }
}

/// The entry next to a cursor, and whether the cursor is behind it. `None` if we do not know the kind of place.
fn place(anchor: &schema::CursorAnchor) -> Option<(ItemId, bool)> {
    use schema::CursorAnchor as A;

    let (item, position) = match anchor {
        A::UserMessage(m) | A::SessionMessage(m) => (message(Role::User, &m.message_id), &m.position),
        A::AgentMessage(m) => (message(Role::Assistant, &m.message_id), &m.position),
        A::AgentThought(m) => (message(Role::Thought, &m.message_id), &m.position),
        A::ToolCall(t) => (tool_id(&t.tool_call_id), &t.position),
        A::Compaction(c) => (compaction_id(&c.compaction_id), &c.position),
        _ => return None,
    };
    match position {
        schema::CursorAnchorPosition::Before => Some((item, false)),
        schema::CursorAnchorPosition::After => Some((item, true)),
        _ => None,
    }
}

fn compaction_id(id: &schema::CompactionId) -> ItemId {
    ItemId(format!("compaction:{}", id.0))
}

fn compaction(update: &schema::CompactionUpdate) -> Vec<Event> {
    let id = compaction_id(&update.compaction_id);
    let (level, text) = match update.status.value() {
        Some(schema::CompactionStatus::Completed) => (Level::Info, "The context was compacted".to_owned()),
        Some(schema::CompactionStatus::Failed) => {
            let reason = update.error.value().map(|e| format!(": {e}")).unwrap_or_default();
            (Level::Error, format!("The context could not be compacted{reason}"))
        }
        _ => return Vec::new(),
    };
    vec![Event::Notice { id, level, text }]
}

/// A path as the user would write it in the working directory.
#[must_use]
pub fn relative<'a>(path: &'a str, cwd: &str) -> &'a str {
    if cwd.is_empty() {
        return path;
    }
    path.strip_prefix(cwd).and_then(|p| if cwd.ends_with('/') { Some(p) } else { p.strip_prefix('/') }).unwrap_or(path)
}

/// Shorten the paths in the headers of a patch. The text of the files stays as it is.
fn relative_patch(patch: &str, cwd: &str) -> String {
    let mut out = String::with_capacity(patch.len());
    let mut in_file = false;
    for line in patch.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            in_file = false;
        } else if line.starts_with("@@ ") {
            in_file = true;
        }
        let header = ["--- ", "+++ "].into_iter().find(|h| !in_file && line.starts_with(h));
        match header {
            Some(header) => {
                out.push_str(header);
                out.push_str(relative(&line[header.len()..], cwd));
            }
            None => out.push_str(line),
        }
    }
    out
}

/// What a change does to which files, for a change without a patch and for a question about it.
#[must_use]
pub fn changes(diff: &schema::Diff, cwd: &str) -> String {
    use schema::DiffChangeOperation as O;

    let mut text = String::new();
    let short = |path: &schema::AbsolutePath| relative(&path.0.to_string_lossy(), cwd).to_owned();
    for change in &diff.changes {
        let _ = match &change.operation {
            O::Add(c) => writeln!(text, "add {}", short(&c.path)),
            O::Delete(c) => writeln!(text, "delete {}", short(&c.path)),
            O::Modify(c) => writeln!(text, "change {}", short(&c.path)),
            O::Move(c) => writeln!(text, "move {} to {}", short(&c.old_path), short(&c.path)),
            O::Copy(c) => writeln!(text, "copy {} to {}", short(&c.old_path), short(&c.path)),
            _ => writeln!(text, "change of a kind that is not known"),
        };
    }
    text
}
