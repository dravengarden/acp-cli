//! A client with a backend, driven step by step.

use std::path::Path;
use std::time::Duration;

use acp_cli_acp::{Agent, Place, Start};
use acp_cli_core::backend::{Backend, Connection};
use acp_cli_core::event::{Envelope, Event, Request};
use acp_cli_core::model::{Activity, Answer, Item, Stop};
use acp_cli_core::state::{Client, Session};
use tempfile::TempDir;

pub struct Bench {
    pub client: Client,
    pub connection: Connection,
    /// What the backend asked to run in the terminal.
    pub run: Option<Vec<String>>,
}

impl Bench {
    pub fn start(cwd: &Path, start: Start, options: &[&str]) -> Self {
        let mut command = vec![env!("CARGO_BIN_EXE_scripted-agent").to_owned()];
        command.extend(options.iter().map(|o| (*o).to_owned()));
        // The agent keeps its files in its working directory.
        let command = ["env", "-C", cwd.to_str().unwrap()].map(String::from).into_iter().chain(command).collect();
        let agent =
            Agent { name: "scripted".into(), place: Place::Program(command), cwd: cwd.into(), start, log: None };
        Self::of(agent)
    }

    pub fn of(agent: Agent) -> Self {
        Self { client: Client::default(), connection: agent.connect(), run: None }
    }

    pub async fn step(&mut self) {
        let envelope: Envelope = self.connection.events.recv().await.expect("the backend goes on");
        if let Event::Run { command, .. } = &envelope.event {
            self.run = Some(command.clone());
        }
        self.client.apply(envelope);
    }

    pub async fn until(&mut self, what: &str, wanted: impl Fn(&Client) -> bool) {
        let all = async {
            while !wanted(&self.client) {
                self.step().await;
            }
        };
        let in_time = tokio::time::timeout(Duration::from_secs(20), all).await;
        assert!(in_time.is_ok(), "waited for {what}: {:#?}", self.client);
    }

    pub async fn ready(&mut self) {
        self.until("a session", |c| c.is_ready() && matches!(session(c).activity, Activity::Idle { .. })).await;
    }

    pub async fn send(&self, request: Option<Request>) {
        self.connection.requests.send(request.expect("it is possible now")).await.unwrap();
    }

    pub async fn prompt(&mut self, text: &str) {
        let request = self.client.prompt(text, Vec::new());
        self.send(request).await;
    }

    /// Prompt and wait for the end of the turn.
    pub async fn turn(&mut self, text: &str) {
        self.prompt(text).await;
        self.until("the end", |c| c.outbox().is_empty() && stopped(c).is_some()).await;
    }

    pub async fn answer(&mut self, answer: Answer) {
        self.until("a question", |c| c.question().is_some()).await;
        let id = self.client.question().unwrap().1.id.clone();
        let request = self.client.answer(&id, answer);
        self.send(request).await;
    }
}

pub fn session(c: &Client) -> &Session {
    c.session().expect("a session is open")
}

pub fn stopped(c: &Client) -> Option<&Stop> {
    match &session(c).activity {
        Activity::Idle { stop } => stop.as_ref(),
        _ => None,
    }
}

pub fn items(s: &Session) -> Vec<Item> {
    (0..s.transcript.len()).map(|n| s.transcript.get(n).unwrap().into_owned()).collect()
}

pub fn texts(s: &Session) -> Vec<String> {
    let text = |i| match i {
        Item::User { text } => format!("user: {text}"),
        Item::Thought { text } => format!("thought: {text}"),
        Item::Assistant { text } | Item::Notice { text, .. } => text,
        Item::Tool(call) => format!("tool: {}", call.title),
    };
    items(s).into_iter().map(text).collect()
}

pub fn home() -> TempDir {
    tempfile::tempdir().unwrap()
}
