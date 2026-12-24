//! The state of one connection and its open session.

use std::collections::HashMap;

use crate::event::{Action, Envelope, Event, Request, ToolPatch};
use crate::model::{
    Activity, Answer, Capabilities, Checkpoint, Command, FieldKind, Image, Item, ItemId, Link, PlanStep, Question,
    QuestionId, Role, SessionEntry, SessionId, Setting, Stop, SubmissionId, ToolCall, ToolContent, Usage,
};
use crate::text::{append_output, clean, reveal};
use crate::transcript::Transcript;

#[derive(Debug)]
pub struct Session {
    pub id: SessionId,
    pub parent: Option<SessionId>,
    pub title: Option<String>,
    pub cwd: String,
    pub transcript: Transcript,
    pub activity: Activity,
    pub questions: Vec<Question>,
    pub settings: Vec<Setting>,
    pub commands: Vec<Command>,
    pub plan: Vec<PlanStep>,
    pub usage: Option<Usage>,
    pub checkpoints: Vec<Checkpoint>,
}

impl Session {
    fn new(id: SessionId, parent: Option<SessionId>, title: Option<String>, cwd: String) -> Self {
        Self {
            id,
            parent,
            title,
            cwd,
            transcript: Transcript::default(),
            activity: Activity::Unknown,
            questions: Vec::new(),
            settings: Vec::new(),
            commands: Vec::new(),
            plan: Vec::new(),
            usage: None,
            checkpoints: Vec::new(),
        }
    }

    /// How many entries are before a checkpoint.
    fn place(&self, checkpoint: &Checkpoint) -> Option<usize> {
        Some(self.transcript.position(&checkpoint.item)? + usize::from(checkpoint.after))
    }

    /// The messages of the user that the session can go back to, the last one first, each with the name of its checkpoint.
    #[must_use]
    pub fn rewinds(&self) -> Vec<(String, String)> {
        let mut places: Vec<_> =
            self.checkpoints.iter().filter(|c| c.rewind).filter_map(|c| Some((self.place(c)?, &c.id))).collect();
        places.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        let mut end = self.transcript.len();
        let mut found = Vec::new();
        for (from, id) in places {
            let message = (from..end).find_map(|at| match self.transcript.get(at)?.into_owned() {
                Item::User { text } => Some(text),
                _ => None,
            });
            // A checkpoint further ahead leads to the same message and keeps more.
            if let Some(text) = message {
                found.push((id.clone(), text));
                end = from;
            }
        }
        found
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        matches!(self.activity, Activity::Running | Activity::Waiting)
    }
}

/// A prompt that is not known to be in the conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub submission: SubmissionId,
    pub text: String,
    pub images: Vec<Image>,
    pub delivery: Delivery,
    /// The user stopped the work since. Then only the user sends it again.
    pub stopped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// Sent, or held by the server until it can take it.
    Sent,
    /// Sent, and its message is already visible, but the answer is still missing.
    Visible,
    /// The connection was lost before the answer. The prompt may have run.
    Unknown,
    /// It is certainly not in the conversation.
    Refused(String),
}

/// Something worth telling a user who looks elsewhere. History never causes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Finished,
    Asked,
}

/// One connection and the session that is open on it, with its children.
#[derive(Debug, Default)]
pub struct Client {
    generation: u64,
    link: Link,
    server: String,
    capabilities: Capabilities,
    root: Option<Session>,
    children: Vec<Session>,
    /// History that is being received. It replaces the view only when it is complete.
    replays: HashMap<SessionId, Session>,
    outbox: Vec<Outgoing>,
    /// Questions that belong to no session, such as how to log in.
    questions: Vec<Question>,
    account: Option<String>,
    sessions: Option<Vec<SessionEntry>>,
    complaint: Option<String>,
}

impl Client {
    #[must_use]
    pub fn link(&self) -> &Link {
        &self.link
    }

    #[must_use]
    pub fn server(&self) -> &str {
        &self.server
    }

    #[must_use]
    pub fn session(&self) -> Option<&Session> {
        self.root.as_ref()
    }

    #[must_use]
    pub fn children(&self) -> &[Session] {
        &self.children
    }

    #[must_use]
    pub fn outbox(&self) -> &[Outgoing] {
        &self.outbox
    }

    #[must_use]
    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// Who is logged in, as the server says it.
    #[must_use]
    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    /// Earlier sessions, once they were listed.
    #[must_use]
    pub fn sessions(&self) -> Option<&[SessionEntry]> {
        self.sessions.as_deref()
    }

    /// What the server last said about a request that belongs to no session, such as why a session cannot be deleted.
    #[must_use]
    pub fn complaint(&self) -> Option<&str> {
        self.complaint.as_deref()
    }

    /// The first question that waits, with the session that asks it, if it is one.
    #[must_use]
    pub fn question(&self) -> Option<(Option<&Session>, &Question)> {
        let in_sessions = || self.root.iter().chain(&self.children).find_map(|s| Some((Some(s), s.questions.first()?)));
        self.questions.first().map(|q| (None, q)).or_else(in_sessions)
    }

    /// Whether requests can be sent now.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.link == Link::Ready && self.root.as_ref().is_some_and(|s| !self.replays.contains_key(&s.id))
    }

    /// Take in an event.
    pub fn apply(&mut self, envelope: Envelope) -> Option<Signal> {
        let Envelope { generation, session, event } = envelope;
        if generation < self.generation {
            return None;
        }
        if generation > self.generation {
            self.generation = generation;
            self.lost();
        }
        match (session, event) {
            (None, Event::Link { link }) => {
                if link != Link::Ready {
                    self.lost();
                }
                self.link = link;
            }
            (None, Event::Hello { server, capabilities }) => {
                self.server = one_line(&server);
                self.capabilities = capabilities;
            }
            (None, Event::Account { label }) => self.account = label.map(|l| one_line(&l)),
            (None, Event::Sessions { mut sessions }) => {
                for s in &mut sessions {
                    s.title = s.title.as_deref().map(one_line);
                }
                self.sessions = Some(sessions);
            }
            (None, Event::Asked { question }) => {
                ask(&mut self.questions, question);
                return Some(Signal::Asked);
            }
            (None, Event::Notice { text, .. }) => self.complaint = Some(one_line(&text)),
            (None, Event::Settled { id }) => self.questions.retain(|q| q.id != id),
            (Some(id), Event::Opened { title, cwd, parent }) => self.open(id, title, &cwd, parent),
            (Some(id), Event::ReplayStarted) => {
                if let Some(s) = self.find(&id) {
                    let mut fresh = Session::new(id.clone(), s.parent.clone(), s.title.clone(), s.cwd.clone());
                    fresh.settings.clone_from(&s.settings);
                    fresh.commands.clone_from(&s.commands);
                    self.replays.insert(id, fresh);
                }
            }
            (Some(id), Event::ReplayFinished) => {
                if let Some(fresh) = self.replays.remove(&id)
                    && let Some(s) = self.find(&id)
                {
                    *s = fresh;
                }
            }
            (Some(id), Event::ReplayAborted) => {
                self.replays.remove(&id);
            }
            (Some(_), Event::PromptInserted { submission, .. }) => self.outbox.retain(|o| o.submission != submission),
            (Some(_), Event::PromptRefused { submission, reason }) => {
                if let Some(o) = self.outbox.iter_mut().find(|o| o.submission == submission) {
                    o.delivery = Delivery::Refused(one_line(&reason));
                }
            }
            (Some(id), event) => {
                if let Some(s) = self.replays.get_mut(&id) {
                    update(s, event);
                    return None;
                }
                if self.root.as_ref().is_some_and(|s| s.id == id)
                    && let Event::TextReplaced { role: Role::User, text, .. }
                    | Event::TextAppended { role: Role::User, text, .. } = &event
                    && let Some(o) = self.outbox.iter_mut().find(|o| o.delivery == Delivery::Sent && o.is(text))
                {
                    // Only hides our own copy of the text. The answer decides whether it was this prompt.
                    o.delivery = Delivery::Visible;
                }
                let is_root = self.root.as_ref().is_some_and(|s| s.id == id);
                let s = self.find(&id)?;
                let was_busy = s.is_busy();
                let asked = matches!(event, Event::Asked { .. });
                update(s, event);
                return match s.activity {
                    _ if asked => Some(Signal::Asked),
                    Activity::Idle { .. } if was_busy && is_root => Some(Signal::Finished),
                    _ => None,
                };
            }
            // An event that lacks its session, or names one it cannot have.
            (None, _) => {}
        }
        None
    }

    fn open(&mut self, id: SessionId, title: Option<String>, cwd: &str, parent: Option<SessionId>) {
        let (title, cwd) = (title.map(|t| one_line(&t)), reveal(cwd));
        if let Some(s) = self.find(&id) {
            (s.title, s.cwd) = (title, cwd);
        } else if parent.is_some() {
            self.children.push(Session::new(id, parent, title, cwd));
        } else {
            self.children.clear();
            self.replays.clear();
            // What was certainly not sent is still the user's.
            self.outbox.retain(|o| matches!(o.delivery, Delivery::Refused(_)));
            self.root = Some(Session::new(id, None, title, cwd));
        }
    }

    fn find(&mut self, id: &SessionId) -> Option<&mut Session> {
        self.root.iter_mut().chain(&mut self.children).find(|s| s.id == *id)
    }

    /// The connection is gone: nothing that was under way can be relied on.
    fn lost(&mut self) {
        self.replays.clear();
        self.questions.clear();
        for o in &mut self.outbox {
            if matches!(o.delivery, Delivery::Sent | Delivery::Visible) {
                o.delivery = Delivery::Unknown;
            }
        }
        for s in self.root.iter_mut().chain(&mut self.children) {
            // The server asks again after a reconnect. An answer to the old question would go nowhere.
            s.questions.clear();
            s.activity = Activity::Unknown;
        }
    }

    // What the user can do. Each returns the request to send.

    /// Send a prompt. `None` if that is not possible now, so that the caller keeps the text.
    pub fn prompt(&mut self, text: &str, images: Vec<Image>) -> Option<Request> {
        if !self.is_ready() || text.trim().is_empty() {
            return None;
        }
        let submission = SubmissionId(uuid::Uuid::new_v4().to_string());
        self.outbox.push(Outgoing {
            submission: submission.clone(),
            text: text.to_owned(),
            images: images.clone(),
            delivery: Delivery::Sent,
            stopped: false,
        });
        self.request(Action::Prompt { submission, text: text.to_owned(), images })
    }

    /// Send the prompt again as the same submission, so that a server which remembers it does not run it twice.
    pub fn resend(&mut self, submission: &SubmissionId) -> Option<Request> {
        if !self.is_ready() {
            return None;
        }
        let o = self.outbox.iter_mut().find(|o| o.submission == *submission)?;
        if matches!(o.delivery, Delivery::Sent | Delivery::Visible) {
            return None;
        }
        (o.delivery, o.stopped) = (Delivery::Sent, false);
        let action =
            Action::Prompt { submission: o.submission.clone(), text: o.text.clone(), images: o.images.clone() };
        self.request(action)
    }

    /// Prompts of unknown delivery, but only if the server states that a repetition is safe.
    pub fn resend_safely(&mut self) -> Vec<Request> {
        if !self.capabilities.keeps_submissions || !self.is_ready() {
            return Vec::new();
        }
        let ids: Vec<_> = self
            .outbox
            .iter()
            .filter(|o| o.delivery == Delivery::Unknown && !o.stopped)
            .map(|o| o.submission.clone())
            .collect();
        ids.iter().filter_map(|id| self.resend(id)).collect()
    }

    /// Forget a prompt that was refused or whose delivery is unknown. Returns it.
    pub fn discard(&mut self, submission: &SubmissionId) -> Option<Outgoing> {
        let at = self.outbox.iter().position(|o| {
            o.submission == *submission && matches!(o.delivery, Delivery::Unknown | Delivery::Refused(_))
        })?;
        Some(self.outbox.remove(at))
    }

    /// Stop the current work, if there is any.
    pub fn cancel(&mut self) -> Option<Request> {
        let busy = self.session()?.is_busy() || self.outbox.iter().any(|o| o.delivery == Delivery::Sent);
        if !busy || !self.is_ready() {
            return None;
        }
        self.outbox.iter_mut().for_each(|o| o.stopped = true);
        self.request(Action::Cancel)
    }

    /// Answer a question. It disappears at once, so that it cannot be answered twice.
    pub fn answer(&mut self, id: &QuestionId, answer: Answer) -> Option<Request> {
        let generation = self.generation;
        if self.questions.iter().any(|q| q.id == *id) {
            self.questions.retain(|q| q.id != *id);
            let action = Action::Answer { question: id.clone(), answer };
            return Some(Request { generation, session: None, action });
        }
        if self.link != Link::Ready {
            return None;
        }
        let s = self.root.iter_mut().chain(&mut self.children).find(|s| s.questions.iter().any(|q| q.id == *id))?;
        s.questions.retain(|q| q.id != *id);
        Some(Request {
            generation,
            session: Some(s.id.clone()),
            action: Action::Answer { question: id.clone(), answer },
        })
    }

    #[must_use]
    pub fn set(&self, setting: &str, value: &str) -> Option<Request> {
        if !self.is_ready() {
            return None;
        }
        self.request(Action::Set { setting: setting.to_owned(), value: value.to_owned() })
    }

    /// Ask for earlier sessions. The old list is forgotten.
    pub fn list_sessions(&mut self) -> Option<Request> {
        self.sessions = None;
        (self.link == Link::Ready).then(|| self.connection_request(Action::ListSessions))
    }

    /// Change the title of a session. The list is forgotten until the server sends it again.
    pub fn rename(&mut self, session: &SessionId, title: &str) -> Option<Request> {
        let action = Action::Rename { session: session.clone(), title: title.to_owned() };
        self.capabilities.rename.then(|| self.change_sessions(action)).flatten()
    }

    /// Delete a session. The open one cannot be deleted, because then there would be none.
    pub fn delete(&mut self, session: &SessionId) -> Option<Request> {
        let is_open = self.root.as_ref().is_some_and(|s| s.id == *session);
        let action = Action::Delete { session: session.clone() };
        (self.capabilities.delete && !is_open).then(|| self.change_sessions(action)).flatten()
    }

    fn change_sessions(&mut self, action: Action) -> Option<Request> {
        if self.link != Link::Ready {
            return None;
        }
        (self.sessions, self.complaint) = (None, None);
        Some(self.connection_request(action))
    }

    /// Go on with a copy of the open session.
    #[must_use]
    pub fn fork(&self) -> Option<Request> {
        if self.is_ready() && self.capabilities.fork { self.request(Action::Fork) } else { None }
    }

    /// Go back to a checkpoint of the open session.
    #[must_use]
    pub fn rewind(&self, checkpoint: &str) -> Option<Request> {
        if !self.is_ready() {
            return None;
        }
        self.request(Action::Rewind { checkpoint: checkpoint.to_owned() })
    }

    /// Open another session, or a new one. `None` while a connection is being made.
    #[must_use]
    pub fn open_session(&self, session: Option<SessionEntry>) -> Option<Request> {
        let making = matches!(self.link, Link::Connecting | Link::Reconnecting { .. });
        (!making).then(|| self.connection_request(Action::Open { session }))
    }

    /// Try again at once after the connection failed.
    #[must_use]
    pub fn reconnect(&self) -> Option<Request> {
        let is_there = matches!(self.link, Link::Connecting | Link::Ready);
        (!is_there).then(|| self.connection_request(Action::Reconnect))
    }

    /// Ask the server how to log in. `None` if it offers no way.
    #[must_use]
    pub fn log_in(&self) -> Option<Request> {
        (self.link == Link::Ready && self.capabilities.login).then(|| self.connection_request(Action::Login))
    }

    /// The program that the server asked to run has ended.
    #[must_use]
    pub fn ran(&self, succeeded: bool) -> Request {
        self.connection_request(Action::Ran { succeeded })
    }

    fn connection_request(&self, action: Action) -> Request {
        Request { generation: self.generation, session: None, action }
    }

    fn request(&self, action: Action) -> Option<Request> {
        Some(Request { generation: self.generation, session: Some(self.root.as_ref()?.id.clone()), action })
    }
}

impl Outgoing {
    /// Whether a message has the content of this prompt. Images are described behind the text.
    fn is(&self, message: &str) -> bool {
        if self.images.is_empty() { message == self.text } else { message.starts_with(&self.text) }
    }
}

/// Titles and names share a line with other text.
fn one_line(text: &str) -> String {
    reveal(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn message(role: Role) -> Item {
    let text = String::new();
    match role {
        Role::User => Item::User { text },
        Role::Assistant => Item::Assistant { text },
        Role::Thought => Item::Thought { text },
    }
}

fn ask(questions: &mut Vec<Question>, mut question: Question) {
    question.title = one_line(&question.title);
    question.detail = question.detail.as_deref().map(reveal);
    for c in &mut question.choices {
        c.label = one_line(&c.label);
    }
    for f in &mut question.fields {
        f.label = one_line(&f.label);
        f.detail = f.detail.as_deref().map(reveal);
        if let FieldKind::One { options, .. } | FieldKind::Many { options, .. } = &mut f.kind {
            for o in options {
                o.label = one_line(&o.label);
                o.detail = o.detail.as_deref().map(one_line);
            }
        } else if let FieldKind::Text { default, .. } = &mut f.kind {
            *default = reveal(default);
        }
    }
    questions.retain(|q| q.id != question.id);
    questions.push(question);
}

fn update(s: &mut Session, event: Event) {
    match event {
        Event::Title { title } => s.title = title.map(|t| one_line(&t)),
        Event::Activity { activity } => {
            s.activity = match activity {
                Activity::Idle { stop: Some(Stop::Failed(reason)) } => {
                    Activity::Idle { stop: Some(Stop::Failed(one_line(&reason))) }
                }
                other => other,
            }
        }
        Event::TextAppended { id, role, text: more } => s.transcript.upsert(
            &id,
            || message(role),
            |item| {
                if let Item::User { text } | Item::Assistant { text } | Item::Thought { text } = item {
                    text.push_str(&clean(&more));
                }
            },
        ),
        Event::TextReplaced { id, role, text: new } => s.transcript.upsert(
            &id,
            || message(role),
            |item| {
                if let Item::User { text } | Item::Assistant { text } | Item::Thought { text } = item {
                    *text = clean(&new).into_owned();
                }
            },
        ),
        Event::Tool { id, patch } => tool(s, &id, patch),
        Event::ToolContentAdded { id, content } => s.transcript.upsert(
            &id,
            || Item::Tool(ToolCall::default()),
            |item| {
                if let Item::Tool(call) = item {
                    call.content.push(part(content, |_| None));
                }
            },
        ),
        Event::ToolOutput { id, terminal, text, whole, end } => s.transcript.upsert(
            &id,
            || Item::Tool(ToolCall::default()),
            |item| {
                if let Item::Tool(call) = item {
                    output(call, terminal, &text, whole, end);
                }
            },
        ),
        Event::Notice { id, level, text } => {
            s.transcript.upsert(&id, || Item::Notice { level, text: clean(&text).into_owned() }, |_| {});
        }
        Event::Asked { question } => ask(&mut s.questions, question),
        Event::Settled { id } => s.questions.retain(|q| q.id != id),
        Event::Settings { mut settings } => {
            for setting in &mut settings {
                setting.name = one_line(&setting.name);
                for v in &mut setting.values {
                    v.name = one_line(&v.name);
                    v.detail = v.detail.as_deref().map(one_line);
                }
            }
            s.settings = settings;
        }
        Event::Commands { mut commands } => {
            for c in &mut commands {
                c.name = one_line(&c.name);
                c.description = one_line(&c.description);
            }
            s.commands = commands;
        }
        Event::Plan { mut steps } => {
            for step in &mut steps {
                step.text = one_line(&step.text);
            }
            s.plan = steps;
        }
        Event::Usage { usage } => s.usage = Some(usage),
        Event::Checkpoint { id, place, rewind } => checkpoint(s, id, place, rewind),
        Event::Rewound { checkpoint } => rewound(s, &checkpoint),
        // Handled by the client.
        Event::Link { .. }
        | Event::Hello { .. }
        | Event::Account { .. }
        | Event::Sessions { .. }
        | Event::Run { .. }
        | Event::Opened { .. }
        | Event::ReplayStarted
        | Event::ReplayFinished
        | Event::ReplayAborted
        | Event::PromptInserted { .. }
        | Event::PromptRefused { .. } => {}
    }
}

fn checkpoint(s: &mut Session, id: String, place: Option<(ItemId, bool)>, rewind: Option<bool>) {
    let old = s.checkpoints.iter().position(|c| c.id == id).map(|at| s.checkpoints.remove(at));
    let place = place.or_else(|| old.as_ref().map(|c| (c.item.clone(), c.after)));
    // Without a place nobody can go there.
    if let Some((item, after)) = place {
        let rewind = rewind.unwrap_or(old.is_some_and(|c| c.rewind));
        s.checkpoints.push(Checkpoint { id, item, after, rewind });
    }
}

fn rewound(s: &mut Session, checkpoint: &str) {
    let Some(at) = s.checkpoints.iter().find(|c| c.id == checkpoint).and_then(|c| s.place(c)) else { return };
    s.transcript.truncate(at);
    let transcript = &s.transcript;
    s.checkpoints.retain(|c| c.id != checkpoint && transcript.position(&c.item).is_some());
}

/// Clean a part of a tool call. `kept` finds the output that a command already has.
fn part(content: ToolContent, kept: impl Fn(&str) -> Option<(String, Option<String>)>) -> ToolContent {
    match content {
        ToolContent::Text { text } => ToolContent::Text { text: clean(&text).into_owned() },
        ToolContent::Output { terminal, text, end } => {
            let kept = terminal.as_deref().filter(|_| text.is_empty()).and_then(kept);
            let (text, end) = kept.unwrap_or_else(|| {
                let mut cleaned = String::with_capacity(text.len());
                append_output(&mut cleaned, &text);
                (cleaned, end)
            });
            ToolContent::Output { terminal, text, end }
        }
        ToolContent::Patch { text } => ToolContent::Patch { text: clean(&text).into_owned() },
        ToolContent::Diff { path, old, new } => ToolContent::Diff {
            path: reveal(&path),
            old: old.map(|o| clean(&o).into_owned()),
            new: clean(&new).into_owned(),
        },
    }
}

/// Add to the output of a command, or replace it.
fn output(call: &mut ToolCall, wanted: Option<String>, more: &str, whole: bool, ended: Option<String>) {
    let found = call.content.iter_mut().rev().find_map(|c| match c {
        ToolContent::Output { terminal, text, end } if wanted.is_none() || *terminal == wanted => Some((text, end)),
        _ => None,
    });
    let ended = ended.map(|e| one_line(&e));
    if let Some((text, end)) = found {
        if whole {
            text.clear();
        }
        append_output(text, more);
        if ended.is_some() {
            *end = ended;
        }
    } else {
        let mut text = String::new();
        append_output(&mut text, more);
        call.content.push(ToolContent::Output { terminal: wanted, text, end: ended });
    }
}

fn tool(s: &mut Session, id: &ItemId, patch: ToolPatch) {
    s.transcript.upsert(
        id,
        || Item::Tool(ToolCall::default()),
        |item| {
            let Item::Tool(call) = item else { return };
            if let Some(title) = patch.title {
                call.title = one_line(&title);
            }
            if let Some(kind) = patch.kind {
                call.kind = kind;
            }
            if let Some(status) = patch.status {
                call.status = status;
            }
            if let Some(content) = patch.content {
                let old = std::mem::take(&mut call.content);
                let kept = |wanted: &str| {
                    old.iter().find_map(|c| match c {
                        ToolContent::Output { terminal: Some(t), text, end } if t == wanted => {
                            Some((text.clone(), end.clone()))
                        }
                        _ => None,
                    })
                };
                call.content = content.into_iter().map(|c| part(c, kept)).collect();
            }
        },
    );
}
