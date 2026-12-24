//! A scripted server. It behaves like a real one where that matters to an interface: it streams, holds prompts while it
//! works, asks questions, reacts to a cancel, and can lose its connection.

use std::fmt::Write as _;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::sleep;

use crate::backend::{Backend, Connection, Port, channel};
use crate::event::{Action, Envelope, Event, Request, ToolPatch};
use crate::model::{
    Activity, Answer, Capabilities, Choice, ChoiceKind, Command, ItemId, Level, Link, PlanStep, Question, Role,
    SessionEntry, SessionId, Setting, SettingRole, SettingValue, Stop, SubmissionId, ToolContent, ToolKind, ToolStatus,
    Usage,
};

/// Options of the scripted server.
#[derive(Debug, Clone)]
pub struct Demo {
    /// Entries of history to start with.
    pub history: usize,
    /// Pause between two pieces of a stream.
    pub pace: Duration,
}

impl Default for Demo {
    fn default() -> Self {
        Self { history: 0, pace: Duration::from_millis(12) }
    }
}

impl Backend for Demo {
    /// Needs a running tokio runtime.
    fn connect(self) -> Connection {
        let (connection, port) = channel();
        tokio::spawn(async move {
            let Port { requests, events } = port;
            let server = Server {
                pace: self.pace,
                events,
                requests,
                generation: 1,
                next: 0,
                held: Vec::new(),
                model: "fast".into(),
                session: "demo".into(),
            };
            // The interface is gone when this fails, and then there is nobody to tell.
            let _ = server.run(self.history).await;
        });
        connection
    }
}

/// The interface closed the connection.
struct Closed;
type Step<T = ()> = Result<T, Closed>;

/// Why a script stopped early.
enum Interrupt {
    Closed,
    Cancelled,
}
impl From<Closed> for Interrupt {
    fn from(_: Closed) -> Self {
        Self::Closed
    }
}

struct Server {
    pace: Duration,
    events: mpsc::Sender<Envelope>,
    requests: mpsc::Receiver<Request>,
    generation: u64,
    next: u64,
    held: Vec<(SubmissionId, String)>,
    model: String,
    session: SessionId,
}

impl Server {
    async fn run(mut self, history: usize) -> Step {
        self.connection(Event::Link { link: Link::Connecting }).await?;
        self.connection(Event::Hello {
            server: "demo".into(),
            capabilities: Capabilities { local: true, images: true, ..Capabilities::default() },
        })
        .await?;
        self.open(history).await?;
        loop {
            while !self.held.is_empty() {
                let (submission, text) = self.held.remove(0);
                self.answer(submission, &text).await?;
            }
            match self.requests.recv().await {
                None => return Ok(()),
                Some(request) => self.take(request).await?,
            }
        }
    }

    async fn open(&mut self, history: usize) -> Step {
        self.send(Event::Opened { title: Some("Demo session".into()), cwd: "/work/demo".into(), parent: None }).await?;
        self.settings().await?;
        let commands =
            [("drop", "Lose the connection for a moment"), ("long", "Stream a long answer"), ("ask", "Ask a question")];
        let commands = commands.map(|(n, d)| Command { name: n.into(), description: d.into() }).to_vec();
        self.send(Event::Commands { commands }).await?;
        self.connection(Event::Link { link: Link::Ready }).await?;
        self.send(Event::ReplayStarted).await?;
        for n in 0..history {
            self.send(entry(n)).await?;
        }
        self.send(Event::ReplayFinished).await?;
        self.send(Event::Activity { activity: Activity::Idle { stop: None } }).await
    }

    async fn settings(&self) -> Step {
        let values = [("fast", "Fast"), ("deep", "Deep")]
            .map(|(i, n)| SettingValue { id: i.into(), name: n.into(), detail: None })
            .to_vec();
        let model = Setting {
            id: "model".into(),
            name: "Model".into(),
            role: SettingRole::Model,
            value: self.model.clone(),
            values,
        };
        self.send(Event::Settings { settings: vec![model] }).await
    }

    async fn connection(&self, event: Event) -> Step {
        let envelope = Envelope { generation: self.generation, session: None, event };
        self.events.send(envelope).await.map_err(|_| Closed)
    }

    async fn send(&self, event: Event) -> Step {
        let envelope = Envelope { generation: self.generation, session: Some(self.session.clone()), event };
        self.events.send(envelope).await.map_err(|_| Closed)
    }

    fn id(&mut self) -> ItemId {
        self.next += 1;
        ItemId(format!("live-{}", self.next))
    }

    /// A request that needs no script. Prompts are held.
    async fn take(&mut self, request: Request) -> Step {
        if request.generation != self.generation {
            return Ok(());
        }
        match request.action {
            Action::Prompt { submission, text, .. } => self.held.push((submission, text)),
            Action::Set { setting, value } if setting == "model" => {
                self.model = value;
                self.settings().await?;
            }
            Action::ListSessions => {
                let entry = |n: usize| SessionEntry {
                    id: SessionId(format!("demo-{n}")),
                    title: Some(format!("Earlier session {n}")),
                    cwd: "/work/demo".into(),
                    updated: None,
                };
                self.connection(Event::Sessions { sessions: (1..=3).map(entry).collect() }).await?;
            }
            Action::Open { session } => {
                self.generation += 1;
                self.session = session.map_or_else(|| SessionId(format!("new-{}", self.generation)), |s| s.id);
                self.held.clear();
                self.open(0).await?;
            }
            Action::Set { .. }
            | Action::Answer { .. }
            | Action::Cancel
            | Action::Rename { .. }
            | Action::Delete { .. }
            | Action::Fork
            | Action::Rewind { .. }
            | Action::Reconnect
            | Action::Login
            | Action::Ran { .. } => {}
        }
        Ok(())
    }

    async fn answer(&mut self, submission: SubmissionId, text: &str) -> Step {
        let message = self.id();
        self.send(Event::TextReplaced { id: message.clone(), role: Role::User, text: text.to_owned() }).await?;
        if text == "/drop" {
            return self.drop_connection().await;
        }
        self.send(Event::PromptInserted { submission, message }).await?;
        self.send(Event::Activity { activity: Activity::Running }).await?;
        let script = match text {
            "/long" => self.long().await,
            "/ask" => self.ask().await.map(|_| ()),
            _ => self.work(text).await,
        };
        let stop = match script {
            Ok(()) => Stop::Done,
            Err(Interrupt::Closed) => return Err(Closed),
            Err(Interrupt::Cancelled) => {
                for (submission, _) in std::mem::take(&mut self.held) {
                    self.send(Event::PromptRefused { submission, reason: "Cancelled".into() }).await?;
                }
                Stop::Cancelled
            }
        };
        self.send(Event::Activity { activity: Activity::Idle { stop: Some(stop) } }).await
    }

    /// The connection breaks before the answer to a prompt arrives.
    async fn drop_connection(&mut self) -> Step {
        self.connection(Event::Link { link: Link::Reconnecting { attempt: 1 } }).await?;
        sleep(self.pace * 100).await;
        self.generation += 1;
        self.open(3).await
    }

    /// Wait, and react to what the user does meanwhile. Returns an answer if one arrives.
    async fn pause(&mut self, time: Duration) -> Result<Option<Answer>, Interrupt> {
        let wait = sleep(time);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                () = &mut wait => return Ok(None),
                request = self.requests.recv() => match request {
                    None => return Err(Interrupt::Closed),
                    Some(Request { action: Action::Cancel, .. }) => return Err(Interrupt::Cancelled),
                    Some(Request { action: Action::Answer { answer, .. }, .. }) => return Ok(Some(answer)),
                    Some(request) => {
                        let leaves = matches!(request.action, Action::Open { .. });
                        self.take(request).await?;
                        if leaves {
                            return Err(Interrupt::Cancelled);
                        }
                    }
                },
            }
        }
    }

    async fn stream(&mut self, role: Role, text: &str) -> Result<(), Interrupt> {
        let id = self.id();
        let mut rest = text;
        while !rest.is_empty() {
            let at = rest.char_indices().nth(7).map_or(rest.len(), |(at, _)| at);
            let (piece, next) = rest.split_at(at);
            self.send(Event::TextAppended { id: id.clone(), role, text: piece.to_owned() }).await?;
            self.pause(self.pace).await?;
            rest = next;
        }
        Ok(())
    }

    async fn tool(&mut self, title: &str, kind: ToolKind) -> Step<ItemId> {
        let (id, title) = (self.id(), Some(title.to_owned()));
        let patch = ToolPatch { title, kind: Some(kind), status: Some(ToolStatus::Running), content: None };
        self.send(Event::Tool { id: id.clone(), patch }).await?;
        Ok(id)
    }

    async fn status(&self, id: &ItemId, status: ToolStatus, content: Option<Vec<ToolContent>>) -> Step {
        self.send(Event::Tool {
            id: id.clone(),
            patch: ToolPatch { status: Some(status), content, ..ToolPatch::default() },
        })
        .await
    }

    async fn ask(&mut self) -> Result<bool, Interrupt> {
        let id = self.id();
        let choices = [
            ("once", "Yes", ChoiceKind::Allow),
            ("always", "Yes, always for `cargo test`", ChoiceKind::AllowAlways),
            ("no", "No", ChoiceKind::Reject),
        ];
        let question = Question {
            id: id.0.as_str().into(),
            title: "Run this command?".into(),
            detail: Some("cargo test --workspace --all-features".into()),
            choices: choices.map(|(id, label, kind)| Choice { id: id.into(), label: label.into(), kind }).to_vec(),
            fields: Vec::new(),
            link: None,
        };
        self.send(Event::Asked { question }).await?;
        self.send(Event::Activity { activity: Activity::Waiting }).await?;
        let answer = loop {
            if let Some(answer) = self.pause(Duration::from_hours(1)).await? {
                break answer;
            }
        };
        self.send(Event::Activity { activity: Activity::Running }).await?;
        Ok(matches!(answer, Answer::Choice(id) if id != "no"))
    }

    async fn work(&mut self, prompt: &str) -> Result<(), Interrupt> {
        self.plan(0).await?;
        self.stream(
            Role::Thought,
            "The user wants something done. I look at the code first, then change it and run the tests.",
        )
        .await?;
        let read = self.tool("Read src/lib.rs", ToolKind::Read).await?;
        self.pause(self.pace * 20).await?;
        self.status(&read, ToolStatus::Done, Some(vec![ToolContent::output(OLD)])).await?;
        self.plan(1).await?;
        self.stream(Role::Assistant, &format!("You asked: *{}*\n\nI fix the greeting now.", prompt.trim())).await?;
        let edit = self.tool("Edit src/lib.rs", ToolKind::Edit).await?;
        self.pause(self.pace * 20).await?;
        let diff = ToolContent::Diff { path: "src/lib.rs".into(), old: Some(OLD.into()), new: NEW.into() };
        self.status(&edit, ToolStatus::Done, Some(vec![diff])).await?;
        self.plan(2).await?;
        let test = self.tool("cargo test --workspace --all-features", ToolKind::Execute).await?;
        if self.ask().await? {
            for n in 1..=24 {
                let line = format!("test greeting::case_{n:02} ... \u{1b}[32mok\u{1b}[0m\n");
                self.send(Event::ToolOutput { id: test.clone(), terminal: None, text: line, whole: false, end: None })
                    .await?;
                self.pause(self.pace * 3).await?;
            }
            self.status(&test, ToolStatus::Done, None).await?;
        } else {
            self.status(&test, ToolStatus::Cancelled, None).await?;
        }
        self.plan(3).await?;
        self.stream(Role::Assistant, ANSWER).await?;
        self.send(Event::Usage { usage: Usage { used: 48_200, size: 200_000 } }).await?;
        Ok(())
    }

    async fn plan(&self, done: usize) -> Step {
        let steps = ["Read the code", "Fix the greeting", "Run the tests"].iter().enumerate();
        let steps = steps.map(|(n, text)| {
            let status = match n.cmp(&done) {
                std::cmp::Ordering::Less => ToolStatus::Done,
                std::cmp::Ordering::Equal => ToolStatus::Running,
                std::cmp::Ordering::Greater => ToolStatus::Pending,
            };
            PlanStep { text: (*text).into(), status }
        });
        self.send(Event::Plan { steps: steps.collect() }).await
    }

    async fn long(&mut self) -> Result<(), Interrupt> {
        let mut text = String::new();
        for n in 1..=400 {
            let _ = write!(text, "## Part {n}\n\n{ANSWER}\n\n");
        }
        self.stream(Role::Assistant, &text).await
    }
}

/// One entry of a varied history.
#[must_use]
pub fn entry(n: usize) -> Event {
    let id = ItemId(format!("history-{n}"));
    match n % 5 {
        0 => Event::TextReplaced {
            id,
            role: Role::User,
            text: format!("Question {n}: why does the greeting fail? 为什么会失败？"),
        },
        1 => Event::TextReplaced { id, role: Role::Thought, text: format!("Step {n}. The test expects another text.") },
        2 => {
            let output = (0..40).fold(String::new(), |mut all, l| {
                let _ = writeln!(all, "{l:>4}  line {l} of entry {n}");
                all
            });
            let content = Some(vec![ToolContent::output(output)]);
            let (title, kind) = (Some(format!("cat src/file_{n}.rs")), Some(ToolKind::Execute));
            Event::Tool { id, patch: ToolPatch { title, kind, status: Some(ToolStatus::Done), content } }
        }
        3 => {
            let diff = ToolContent::Diff { path: format!("src/file_{n}.rs"), old: Some(OLD.into()), new: NEW.into() };
            let (title, kind) = (Some(format!("Edit src/file_{n}.rs")), Some(ToolKind::Edit));
            Event::Tool {
                id,
                patch: ToolPatch { title, kind, status: Some(ToolStatus::Done), content: Some(vec![diff]) },
            }
        }
        _ if n % 50 == 49 => Event::Notice { id, level: Level::Info, text: "The context was compacted.".into() },
        _ => Event::TextReplaced { id, role: Role::Assistant, text: ANSWER.into() },
    }
}

const OLD: &str = "pub fn greet(name: &str) -> String {\n    let text = format!(\"Hello {name}\");\n    text\n}\n\npub fn part() -> &'static str {\n    \"bye\"\n}\n";
const NEW: &str = "/// A friendly greeting.\npub fn greet(name: &str) -> String {\n    format!(\"Hello, {name}!\")\n}\n\npub fn part() -> &'static str {\n    \"bye\"\n}\n";
const ANSWER: &str = "The greeting was missing a **comma** and an exclamation mark. 问候语少了一个逗号，现在已经修好。

| Case | Before | After |
| --- | --- | --- |
| `greet(\"Ann\")` | Hello Ann | Hello, Ann! |
| `greet(\"小明\")` | Hello 小明 | Hello, 小明! |

```rust
pub fn greet(name: &str) -> String {
    format!(\"Hello, {name}!\")
}
```

1. The function no longer needs a variable.
2. All tests pass. See [the guide](https://example.com/guide) for the *style* rules, which also explain why a longer line like this one is wrapped at the edge of the window.
";
