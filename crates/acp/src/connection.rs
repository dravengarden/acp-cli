//! One agent, and its connections one after the other.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use acp_cli_core::backend::{Backend, Connection, Port, channel};
use acp_cli_core::credentials::Secret;
use acp_cli_core::event::{Action, Envelope, Event, Request};
use acp_cli_core::model::{
    Activity, Answer, Capabilities, Level, Link, QuestionId, SessionEntry, SessionId, SubmissionId,
};
use agent_client_protocol::schema::{MaybeUndefined, ProtocolVersion};
use agent_client_protocol::v2::{ConnectionTo, InitializeOutcome, Responder, schema};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Client, ConnectTo, Error, JsonRpcRequest, LineDirection};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::mapper::{self, Mapper};
use crate::question;
use crate::remote::{Refusal, Remote};
use crate::time::seconds;

/// Messages of the agent that may wait. After that the agent has to wait.
const QUEUE: usize = 256;
/// How a server states that it knows the key of a prompt as long as it has the session, also while the prompt waits. The
/// protocol demands that only for a prompt that is in the conversation.
const KEEPS_PROMPTS: &str = "skymote/keepsPrompts";
/// Sessions offered at most.
const SESSIONS: usize = 500;

/// An agent and what to do with it.
#[derive(Debug, Clone)]
pub struct Agent {
    /// What the user calls it.
    pub name: String,
    pub place: Place,
    /// The working directory of new sessions.
    pub cwd: PathBuf,
    pub start: Start,
    /// Write every line that is exchanged to this file. It then contains the whole conversation.
    pub log: Option<PathBuf>,
}

/// Where an agent is.
#[derive(Debug, Clone)]
pub enum Place {
    /// It is a program on this machine, given with its arguments. Its work ends with the connection.
    Program(Vec<String>),
    /// It is behind an address, and goes on without us.
    Remote(Remote),
}

/// What to do once the agent is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    New,
    /// List the earlier sessions and wait.
    Choose,
    /// Open the session with this name.
    Find(SessionId),
    Resume(SessionEntry),
}

impl Backend for Agent {
    /// Needs a running tokio runtime.
    fn connect(self) -> Connection {
        let (connection, port) = channel();
        tokio::spawn(self.run(port));
        connection
    }
}

/// Why a connection is over.
enum End {
    /// The interface is gone.
    Closed,
    /// Connect again and do this.
    Again(Start),
    /// Wait for the user to decide.
    Failed(Link),
    /// The connection broke, or could not be made this time.
    Lost(String),
    /// The server wants another token. The text says why, if the user does not know.
    NeedsToken(Option<String>),
}

/// What one connection leaves for the next.
struct Course {
    generation: u64,
    /// What the next connection has to do, unless there is a session to return to.
    start: Start,
    /// The session to return to.
    open: Option<SessionEntry>,
    /// A token that the user has typed. It is stored once the server took it.
    typed: Option<Secret>,
    /// The connection was of use.
    ready: bool,
    /// Attempts since the last connection that lasted.
    attempts: u32,
}

impl Course {
    /// The next connection returns to the session. Then a prompt that came too late keeps its place in it, and the client
    /// repeats it or asks the user.
    fn returns(&self) -> bool {
        matches!(self.start, Start::Resume(_))
    }
}

/// Everything the driver reacts to, in the order in which the agent sent it.
enum Incoming {
    Update(Box<schema::UpdateSessionNotification>),
    Permission(Box<schema::RequestPermissionRequest>, Responder<schema::RequestPermissionResponse>),
    Elicitation(Box<schema::CreateElicitationRequest>, Responder<schema::CreateElicitationResponse>),
    ElicitationDone(schema::ElicitationId),
    Withdrawn(QuestionId),
    Account(schema::AuthState, Vec<schema::AuthAccount>),
    Initialized(Result<InitializeOutcome, Error>),
    Status(Result<schema::AuthStatusResponse, Error>),
    LoggedIn(Result<schema::LoginAuthResponse, Error>),
    Created(Result<schema::NewSessionResponse, Error>),
    Resumed(Result<schema::ResumeSessionResponse, Error>),
    Listed(Result<Vec<SessionEntry>, Error>),
    Prompted(SubmissionId, Result<schema::PromptResponse, Error>),
    Set(Result<schema::SetSessionConfigOptionResponse, Error>),
    Renamed(SessionId, Result<schema::SetSessionTitleResponse, Error>),
    Deleted(Result<schema::DeleteSessionResponse, Error>),
    Forked(Result<schema::ForkSessionResponse, Error>),
    /// What the user wanted did not happen.
    Refused(&'static str, Error),
}

type Events = mpsc::Sender<Incoming>;

impl Agent {
    async fn run(self, mut port: Port) {
        let start = self.start.clone();
        let mut course = Course { generation: 0, start, open: None, typed: None, ready: false, attempts: 0 };
        let mut connected = false;
        loop {
            course.generation += 1;
            course.ready = false;
            let since = Instant::now();
            let end = self.connection(&mut port, &mut course).await;
            if let Some(entry) = course.open.take() {
                course.start = Start::Resume(entry);
            }
            if course.ready {
                connected = true;
                // A server that takes a connection only to drop it gets longer pauses, too.
                if since.elapsed() > LAST_PAUSE {
                    course.attempts = 0;
                }
            }
            let next = match end {
                End::Closed => return,
                End::Again(next) => Some(Next::Other(next)),
                // An address that never worked is more likely wrong than broken.
                End::Lost(_) if connected => {
                    course.attempts += 1;
                    pause(&mut port, &course).await
                }
                End::Lost(reason) => stop(&mut port, &course, Link::Failed { reason }).await,
                End::Failed(link) => stop(&mut port, &course, link).await,
                End::NeedsToken(failure) => match self.ask_token(&mut port, course.generation, failure).await {
                    Asking::Typed(token) => {
                        course.typed = Some(token);
                        Some(Next::Same)
                    }
                    Asking::Next(next) => Some(next),
                    Asking::Closed => None,
                },
            };
            match next {
                None => return,
                Some(Next::Same) => {}
                Some(Next::Other(other)) => course.start = other,
            }
        }
    }

    /// Let the user type a token. The question belongs to no connection, because there is none without it.
    async fn ask_token(&self, port: &mut Port, generation: u64, failure: Option<String>) -> Asking {
        let id = QuestionId(format!("{generation}.token"));
        let question = question::token(id.clone(), &self.name, failure);
        for event in [Event::Link { link: Link::NeedsLogin }, Event::Asked { question }] {
            if port.events.send(Envelope { generation, session: None, event }).await.is_err() {
                return Asking::Closed;
            }
        }
        let mut waits = true;
        loop {
            let Some(request) = port.requests.recv().await else { return Asking::Closed };
            match request.action {
                Action::Answer { question, answer } if question == id && waits => {
                    waits = false;
                    if let Some(token) = question::typed_token(answer) {
                        return Asking::Typed(token);
                    }
                }
                Action::Reconnect => return Asking::Next(Next::Same),
                Action::Open { session } => {
                    return Asking::Next(Next::Other(session.map_or(Start::New, Start::Resume)));
                }
                _ => {}
            }
        }
    }

    async fn connection(&self, port: &mut Port, course: &mut Course) -> End {
        let link = match course.attempts {
            0 => Link::Connecting,
            attempt => Link::Reconnecting { attempt },
        };
        let connecting = Envelope { generation: course.generation, session: None, event: Event::Link { link } };
        if port.events.send(connecting).await.is_err() {
            return End::Closed;
        }
        let log = match self.log.as_deref().map(log).transpose() {
            Ok(log) => log,
            Err(reason) => return End::Failed(Link::Failed { reason }),
        };
        match &self.place {
            Place::Program(command) => {
                let Some((program, arguments)) = command.split_first() else {
                    return failed("There is no command to start");
                };
                let mut agent = AcpAgent::new(AcpAgentConfig::new(program).args(arguments));
                if let Some(log) = log {
                    agent = agent.with_debug(log);
                }
                match self.talk(agent, port, course).await {
                    (Some(end), _) => end,
                    // The agent ended without being asked to.
                    (None, None) => failed(&format!("{program} ended")),
                    (None, Some(reason)) => failed(&format!("{program}: {reason}")),
                }
            }
            Place::Remote(remote) => {
                let (generation, returns) = (course.generation, course.returns());
                let opening = remote.open(&mut course.typed, log);
                let opened = tokio::select! {
                    opened = opening => opened,
                    // The user does not have to wait for it.
                    next = decision(port, generation, returns) => return match next {
                        None => End::Closed,
                        Some(Next::Same) => End::Again(course.start.clone()),
                        Some(Next::Other(other)) => End::Again(other),
                    },
                };
                let remote = match opened {
                    Ok(opened) => opened,
                    Err(Refusal::NeedsToken(failure)) => return End::NeedsToken(failure),
                    Err(Refusal::Never(reason)) => return failed(&reason),
                    Err(Refusal::Now(reason)) => return End::Lost(reason),
                };
                let why = remote.why.clone();
                match self.talk(remote.transport, port, course).await {
                    (Some(end), _) => end,
                    (None, reason) => {
                        let why = why.get().cloned().or(reason);
                        End::Lost(why.unwrap_or_else(|| "The server closed the connection".into()))
                    }
                }
            }
        }
    }

    /// Speak the protocol until one side ends it. Without an [`End`] it was the other one, maybe for the reason returned.
    async fn talk(
        &self,
        transport: impl ConnectTo<Client> + 'static,
        port: &mut Port,
        course: &mut Course,
    ) -> (Option<End>, Option<String>) {
        let (events, incoming) = mpsc::channel(QUEUE);
        let sender = || events.clone();
        let (updates, permissions, forms, done, status, driver) =
            (sender(), sender(), sender(), sender(), sender(), events);
        // The receiver is gone only when the connection ends, and then nobody needs the message.
        let mut end = None;
        let result = Client
            .v2()
            .name("acp-cli")
            .on_receive_notification(
                async move |n: schema::UpdateSessionNotification, _| {
                    let _ = updates.send(Incoming::Update(Box::new(n))).await;
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |r: schema::RequestPermissionRequest, responder, _| {
                    let _ = permissions.send(Incoming::Permission(Box::new(r), responder)).await;
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |r: schema::CreateElicitationRequest, responder, _| {
                    let _ = forms.send(Incoming::Elicitation(Box::new(r), responder)).await;
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                async move |n: schema::CompleteElicitationNotification, _| {
                    let _ = done.send(Incoming::ElicitationDone(n.elicitation_id)).await;
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_notification(
                async move |n: schema::AuthStatusUpdateNotification, _| {
                    let _ = status.send(Incoming::Account(n.state, n.accounts)).await;
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(transport, async |agent: ConnectionTo<agent_client_protocol::Agent>| {
                let driver = Driver {
                    config: self,
                    agent,
                    port,
                    generation: course.generation,
                    events: driver,
                    mapper: Mapper::default(),
                    course,
                    root: None,
                    phase: Phase::Preparing,
                    methods: Vec::new(),
                    asked: HashMap::new(),
                    count: 0,
                    skipped: false,
                    asks_person: false,
                    replayed: false,
                };
                end = driver.drive(incoming).await;
                Ok(())
            })
            .await;
        (end, result.err().map(|e| explain(&e)))
    }
}

/// What to do after a connection.
enum Next {
    Same,
    Other(Start),
}

enum Asking {
    Typed(Secret),
    Next(Next),
    Closed,
}

/// Wait for the user after a failure. `None` if there is no user any more.
async fn stop(port: &mut Port, course: &Course, link: Link) -> Option<Next> {
    let event = Event::Link { link };
    port.events.send(Envelope { generation: course.generation, session: None, event }).await.ok()?;
    decision(port, course.generation, course.returns()).await
}

/// What the user wants while there is no connection. There is nothing that could do anything else.
async fn decision(port: &mut Port, generation: u64, returns: bool) -> Option<Next> {
    loop {
        let request = port.requests.recv().await?;
        match request.action {
            Action::Reconnect => return Some(Next::Same),
            Action::Open { session } => return Some(Next::Other(session.map_or(Start::New, Start::Resume))),
            Action::Prompt { submission, .. } if !returns => {
                refuse(port, generation, request.session, submission).await.ok()?;
            }
            _ => {}
        }
    }
}

/// Wait before the next attempt, each time longer, and not as long as others who lost the same server.
async fn pause(port: &mut Port, course: &Course) -> Option<Next> {
    let link = Link::Reconnecting { attempt: course.attempts };
    let event = Event::Link { link };
    port.events.send(Envelope { generation: course.generation, session: None, event }).await.ok()?;
    let longest = FIRST_PAUSE.saturating_mul(1 << course.attempts.saturating_sub(1).min(10)).min(LAST_PAUSE);
    let time = longest.mul_f64(0.5 + fastrand::f64() / 2.0);
    tokio::time::timeout(time, decision(port, course.generation, course.returns())).await.unwrap_or(Some(Next::Same))
}

/// What the connection is about to do.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Preparing,
    /// There is nothing open yet, and the user has to choose.
    Choosing,
    Opening,
    Open,
}

/// A question whose answer the agent waits for.
enum Asked {
    Permission(Responder<schema::RequestPermissionResponse>, AbortHandle),
    Elicitation(Box<schema::CreateElicitationRequest>, Responder<schema::CreateElicitationResponse>, AbortHandle),
    Login,
}

struct Driver<'a> {
    config: &'a Agent,
    agent: ConnectionTo<agent_client_protocol::Agent>,
    port: &'a mut Port,
    generation: u64,
    events: Events,
    mapper: Mapper,
    course: &'a mut Course,
    root: Option<SessionId>,
    phase: Phase,
    methods: Vec<schema::AuthMethod>,
    asked: HashMap<QuestionId, (Option<SessionId>, Asked)>,
    count: u64,
    /// The user wants to go on without a login.
    skipped: bool,
    /// A login is under way, which takes as long as it takes.
    asks_person: bool,
    /// The agent said that the history is complete.
    replayed: bool,
}

/// `Err` ends the connection.
type Step = Result<(), End>;

impl Driver<'_> {
    /// `None` if the agent ended the connection.
    async fn drive(mut self, mut incoming: mpsc::Receiver<Incoming>) -> Option<End> {
        if let Err(end) = self.initialize() {
            return Some(end);
        }
        let agent = self.agent.clone();
        let closed = agent.incoming_closed();
        tokio::pin!(closed);
        loop {
            let step = tokio::select! {
                biased;
                request = self.port.requests.recv() => match request {
                    None => return Some(End::Closed),
                    Some(request) => self.request(request).await,
                },
                // The queue never ends before the connection, because the driver has a sender itself.
                Some(message) = incoming.recv() => self.incoming(message).await,
                () = tokio::time::sleep(SILENCE), if self.waits_for_server() => {
                    return Some(End::Lost("The server does not answer".into()));
                }
                () = &mut closed => {
                    // What it said last may explain why it ended.
                    while let Ok(message) = incoming.try_recv() {
                        if let Err(end) = self.incoming(message).await {
                            return Some(end);
                        }
                    }
                    return None;
                }
            };
            if let Err(end) = step {
                return Some(end);
            }
        }
    }

    /// A program may have to be downloaded first, and its silence can be seen by the user. A server is given up.
    fn waits_for_server(&self) -> bool {
        matches!(self.config.place, Place::Remote(_))
            && matches!(self.phase, Phase::Preparing | Phase::Opening)
            && !self.asks_person
    }

    // Sending.

    async fn tell(&mut self, session: Option<SessionId>, event: Event) -> Step {
        let envelope = Envelope { generation: self.generation, session, event };
        self.port.events.send(envelope).await.map_err(|_| End::Closed)
    }

    async fn link(&mut self, link: Link) -> Step {
        self.course.ready |= link == Link::Ready;
        self.tell(None, Event::Link { link }).await
    }

    /// Send a request whose response arrives in order with everything else.
    fn call<R: JsonRpcRequest>(
        &self,
        request: R,
        wrap: impl FnOnce(Result<R::Response, Error>) -> Incoming + Send + 'static,
    ) -> Step
    where
        R::Response: Send,
    {
        let events = self.events.clone();
        let sent = self.agent.prepare_request(request).on_receiving_result(async move |result| {
            // The end of the connection is noticed by itself, and it knows more.
            if !result.as_ref().is_err_and(agent_client_protocol::is_incoming_transport_closed) {
                let _ = events.send(wrap(result)).await;
            }
            Ok(())
        });
        sent.map_err(|e| failed(&explain(&e)))
    }

    // Starting.

    fn initialize(&self) -> Step {
        let info = schema::Implementation::new("acp-cli", env!("CARGO_PKG_VERSION"));
        let capabilities = schema::ClientCapabilities::new()
            .auth(schema::ClientAuthCapabilities::new().terminal(schema::TerminalAuthCapabilities::new()))
            .elicitation(
                schema::ElicitationCapabilities::new()
                    .form(schema::ElicitationFormCapabilities::new())
                    .url(schema::ElicitationUrlCapabilities::new()),
            )
            .session(schema::ClientSessionCapabilities::new().rewind(schema::SessionRewindCapabilities::new()));
        let request = schema::InitializeRequest::new(ProtocolVersion::V2, info).capabilities(capabilities);
        let events = self.events.clone();
        let sent = self.agent.send_initialize(request).on_receiving_result(async move |result| {
            if !result.as_ref().is_err_and(agent_client_protocol::is_incoming_transport_closed) {
                let _ = events.send(Incoming::Initialized(result)).await;
            }
            Ok(())
        });
        sent.map_err(|e| failed(&explain(&e)))
    }

    async fn initialized(&mut self, result: Result<InitializeOutcome, Error>) -> Step {
        let response = match result {
            Ok(InitializeOutcome::Initialized(response)) => response,
            Ok(_) => return Err(self.incompatible()),
            Err(e) if e.code == schema::ErrorCode::UnsupportedProtocolVersion => return Err(self.incompatible()),
            Err(e) => return Err(failed(&explain(&e))),
        };
        if response.capabilities.session.is_none() {
            return Err(failed("The agent offers no sessions"));
        }
        self.methods = response.auth_methods;
        let program = matches!(self.config.place, Place::Program(_));
        self.methods.retain(|m| match m {
            schema::AuthMethod::Agent(_) => true,
            // It starts the program again, so there has to be one.
            schema::AuthMethod::Terminal(_) => program,
            _ => false,
        });
        let keeps_submissions = response
            .capabilities
            .session
            .as_ref()
            .and_then(|s| s.meta.as_ref()?.get(KEEPS_PROMPTS)?.as_bool())
            .unwrap_or(false);
        let (local, login) = match &self.config.place {
            Place::Program(_) => (true, !self.methods.is_empty()),
            Place::Remote(remote) => (false, !self.methods.is_empty() || remote.credentials.source().is_none()),
        };
        let session = response.capabilities.session.unwrap_or_default();
        let capabilities = Capabilities {
            keeps_submissions,
            local,
            login,
            images: session.prompt.is_some_and(|p| p.image.is_some()),
            rename: session.title.is_some(),
            delete: session.delete.is_some(),
            fork: session.fork.is_some(),
        };
        self.tell(None, Event::Hello { server: self.config.name.clone(), capabilities }).await?;
        if response.capabilities.auth.is_some_and(|a| a.status.is_some()) {
            self.call(schema::AuthStatusRequest::new(), Incoming::Status)
        } else {
            self.begin().await
        }
    }

    fn incompatible(&self) -> End {
        let reason =
            format!("{} does not offer version 2 of the Agent Client Protocol. A newer one may", self.config.name);
        End::Failed(Link::Incompatible { reason })
    }

    /// Do what the user started this for.
    async fn begin(&mut self) -> Step {
        self.phase = Phase::Opening;
        self.asks_person = false;
        match self.course.start.clone() {
            Start::New => {
                let request = schema::NewSessionRequest::new(self.config.cwd.clone());
                self.call(request, Incoming::Created)
            }
            Start::Choose => {
                self.phase = Phase::Choosing;
                self.link(Link::Ready).await?;
                self.list();
                Ok(())
            }
            Start::Find(_) => {
                self.list();
                Ok(())
            }
            Start::Resume(entry) => self.resume(entry).await,
        }
    }

    async fn resume(&mut self, entry: SessionEntry) -> Step {
        let request = schema::ResumeSessionRequest::new(entry.id.0.as_str(), PathBuf::from(&entry.cwd))
            .replay_from(schema::ReplayFrom::Start(schema::ReplayFromStart::new()));
        let id = entry.id.clone();
        self.mapper.open(&id, &entry.cwd);
        self.replayed = false;
        self.root = Some(id.clone());
        let opened = Event::Opened { title: entry.title.clone(), cwd: entry.cwd.clone(), parent: None };
        self.course.open = Some(entry);
        self.tell(Some(id.clone()), opened).await?;
        self.tell(Some(id), Event::ReplayStarted).await?;
        self.call(request, Incoming::Resumed)
    }

    async fn resumed(&mut self, result: Result<schema::ResumeSessionResponse, Error>) -> Step {
        let Some(id) = self.root.clone() else { return Ok(()) };
        let response = match result {
            Ok(response) => response,
            Err(e) => {
                self.tell(Some(id), Event::ReplayAborted).await?;
                if e.code == schema::ErrorCode::AuthRequired {
                    return self.ask_login(None, false).await;
                }
                return Err(failed(&format!("The session could not be opened: {}", explain(&e))));
            }
        };
        if !self.replayed {
            let text = "The agent did not say that this history is complete".into();
            let notice = self.mapper.notice(Level::Warning, text);
            self.tell(Some(id.clone()), notice).await?;
        }
        self.tell(Some(id.clone()), Event::ReplayFinished).await?;
        self.opened(&id, &response.config_options, &response.available_commands).await
    }

    async fn created(&mut self, result: Result<schema::NewSessionResponse, Error>) -> Step {
        let response = match result {
            Ok(response) => response,
            Err(e) if e.code == schema::ErrorCode::AuthRequired => return self.ask_login(None, false).await,
            Err(e) => return Err(failed(&format!("No session could be created: {}", explain(&e)))),
        };
        let id = SessionId(response.session_id.0.to_string());
        let cwd = self.config.cwd.display().to_string();
        self.mapper.open(&id, &cwd);
        self.root = Some(id.clone());
        self.tell(Some(id.clone()), Event::Opened { title: None, cwd, parent: None }).await?;
        self.tell(Some(id.clone()), Event::Activity { activity: Activity::Idle { stop: None } }).await?;
        self.opened(&id, &response.config_options, &response.available_commands).await
    }

    async fn opened(
        &mut self,
        id: &SessionId,
        options: &[schema::SessionConfigOption],
        commands: &[schema::AvailableCommand],
    ) -> Step {
        let settings = self.mapper.settings(id, options);
        self.tell(Some(id.clone()), settings).await?;
        if !commands.is_empty() {
            self.tell(Some(id.clone()), mapper::commands(commands)).await?;
        }
        self.phase = Phase::Open;
        self.link(Link::Ready).await
    }

    /// Ask for the sessions of this directory first, so that others cannot push them out.
    fn list(&self) {
        let (agent, events, cwd) = (self.agent.clone(), self.events.clone(), self.config.cwd.clone());
        tokio::spawn(async move {
            let result = async {
                let mut found: Vec<SessionEntry> = Vec::new();
                for here in [Some(cwd), None] {
                    let mut cursor = None;
                    loop {
                        let mut request = schema::ListSessionsRequest::new().cursor(cursor);
                        if let Some(cwd) = &here {
                            request = request.cwd(cwd.clone());
                        }
                        let response = agent.send_request(request).block_task().await?;
                        for info in response.sessions {
                            let id = SessionId(info.session_id.0.to_string());
                            if found.iter().all(|s| s.id != id) {
                                let updated = info.updated_at.as_deref().and_then(seconds);
                                let cwd = info.cwd.0.display().to_string();
                                found.push(SessionEntry { id, title: info.title, cwd, updated });
                            }
                        }
                        cursor = response.next_cursor;
                        // Of the others the newest ones are enough.
                        if cursor.is_none() || here.is_none() || found.len() >= SESSIONS {
                            break;
                        }
                    }
                }
                Ok(found)
            };
            let result = result.await;
            if !result.as_ref().is_err_and(agent_client_protocol::is_incoming_transport_closed) {
                let _ = events.send(Incoming::Listed(result)).await;
            }
        });
    }

    async fn listed(&mut self, result: Result<Vec<SessionEntry>, Error>) -> Step {
        let sessions = match result {
            Ok(sessions) => sessions,
            Err(e) if self.phase == Phase::Open => {
                let text = format!("The sessions could not be listed: {}", explain(&e));
                let notice = self.mapper.notice(Level::Error, text);
                self.tell(None, Event::Sessions { sessions: Vec::new() }).await?;
                return self.tell(self.root.clone(), notice).await;
            }
            Err(e) if e.code == schema::ErrorCode::AuthRequired => return self.ask_login(None, false).await,
            Err(e) => return Err(failed(&format!("The sessions could not be listed: {}", explain(&e)))),
        };
        if let (Phase::Opening, Start::Find(wanted)) = (self.phase, &self.course.start) {
            // It may be too old for the list. Then this directory is the best guess.
            let entry = sessions.iter().find(|s| s.id == *wanted).cloned().unwrap_or_else(|| SessionEntry {
                id: wanted.clone(),
                title: None,
                cwd: self.config.cwd.display().to_string(),
                updated: None,
            });
            return self.resume(entry).await;
        }
        self.tell(None, Event::Sessions { sessions }).await
    }

    // Logging in.

    async fn status(&mut self, result: Result<schema::AuthStatusResponse, Error>) -> Step {
        // Without a status the first request shows whether a login is needed.
        if let Ok(status) = result {
            let needed = status.state == schema::AuthState::Unauthenticated;
            self.account(&status.state, &status.accounts).await?;
            if needed && !self.skipped && !self.methods.is_empty() {
                return self.ask_login(None, true).await;
            }
        }
        self.begin().await
    }

    async fn account(&mut self, state: &schema::AuthState, accounts: &[schema::AuthAccount]) -> Step {
        let account = accounts.iter().find(|a| a.active == Some(true)).or(accounts.first());
        let label = account
            .filter(|_| *state != schema::AuthState::Unauthenticated)
            .map(|a| a.email.as_ref().unwrap_or(&a.label).clone());
        self.tell(None, Event::Account { label }).await
    }

    async fn ask_login(&mut self, failure: Option<&str>, skip: bool) -> Step {
        if self.methods.is_empty() {
            return Err(failed(
                "The agent needs a login, but offers no way to do that here. Log in with its own program",
            ));
        }
        if self.phase != Phase::Open {
            self.link(Link::NeedsLogin).await?;
        }
        self.asks_person = true;
        let id = self.question_id();
        let question = question::login(id.clone(), &self.config.name, &self.methods, failure, skip);
        self.asked.insert(id, (None, Asked::Login));
        self.tell(None, Event::Asked { question }).await
    }

    async fn log_in(&mut self, answer: Answer) -> Step {
        let was_open = self.phase == Phase::Open;
        let choice = match answer {
            Answer::Choice(choice) => choice,
            _ if was_open => return Ok(()),
            _ => return Err(End::Failed(Link::NeedsLogin)),
        };
        if choice == question::SKIP {
            self.skipped = true;
            return self.begin().await;
        }
        match question::method(&self.methods, &choice).cloned() {
            Some(schema::AuthMethod::Agent(method)) => {
                if !was_open {
                    self.link(Link::Connecting).await?;
                }
                self.call(schema::LoginAuthRequest::new(method.method_id), Incoming::LoggedIn)
            }
            Some(schema::AuthMethod::Terminal(method)) => {
                let Place::Program(command) = &self.config.place else { return Ok(()) };
                let command = command.iter().cloned().chain(method.args).collect();
                let environment = method.env.into_iter().map(|v| (v.name, v.value)).collect();
                self.tell(None, Event::Run { command, environment }).await
            }
            _ => Ok(()),
        }
    }

    async fn logged_in(&mut self, result: Result<schema::LoginAuthResponse, Error>) -> Step {
        match result {
            Err(e) => self.ask_login(Some(&explain(&e)), false).await,
            Ok(_) if self.phase == Phase::Open => {
                let notice = self.mapper.notice(Level::Info, "You are logged in".into());
                self.tell(self.root.clone(), notice).await
            }
            Ok(_) => self.begin().await,
        }
    }

    // What the agent says.

    async fn incoming(&mut self, message: Incoming) -> Step {
        match message {
            Incoming::Update(n) => self.update(*n).await,
            Incoming::Permission(request, responder) => {
                let id = self.question_id();
                let session = SessionId(request.session_id.0.to_string());
                let mut request = *request;
                // The call belongs to the transcript, also when the agent says it only here.
                if let Some(schema::RequestPermissionSubject::ToolCall(subject)) = &mut request.subject {
                    for event in self.mapper.tool(&session, subject.tool_call.clone()) {
                        self.tell(Some(session.clone()), event).await?;
                    }
                    let call = &mut subject.tool_call;
                    if let (true, Some(input)) =
                        (call.raw_input.is_undefined(), self.mapper.input(&session, &call.tool_call_id))
                    {
                        call.raw_input = MaybeUndefined::Value(input.clone());
                    }
                }
                let question = question::permission(id.clone(), &request, self.mapper.cwd(&session));
                let watch = self.watch(id.clone(), responder.cancellation());
                self.asked.insert(id, (Some(session.clone()), Asked::Permission(responder, watch)));
                self.tell(Some(session), Event::Asked { question }).await
            }
            Incoming::Elicitation(request, responder) => {
                let id = self.question_id();
                let session = question::elicitation_session(&request).map(|s| SessionId(s.0.to_string()));
                let Some(question) = question::elicitation(id.clone(), &request) else {
                    let _ = responder.respond_with_error(Error::invalid_params());
                    return Ok(());
                };
                let watch = self.watch(id.clone(), responder.cancellation());
                self.asked.insert(id, (session.clone(), Asked::Elicitation(request, responder, watch)));
                self.tell(session, Event::Asked { question }).await
            }
            Incoming::ElicitationDone(done) => {
                let is_it = |asked: &Asked| match asked {
                    Asked::Elicitation(request, ..) => {
                        matches!(&request.mode, schema::ElicitationMode::Url(u) if u.elicitation_id == done)
                    }
                    _ => false,
                };
                let ids: Vec<_> = self.asked.iter().filter(|(_, (_, a))| is_it(a)).map(|(id, _)| id.clone()).collect();
                for id in ids {
                    self.settle(&id, Answer::Choice(String::new())).await?;
                }
                Ok(())
            }
            Incoming::Withdrawn(id) => match self.asked.remove(&id) {
                Some((session, asked)) => {
                    match asked {
                        Asked::Permission(responder, _) => {
                            let _ = responder.respond_with_error(Error::request_cancelled());
                        }
                        Asked::Elicitation(_, responder, _) => {
                            let _ = responder.respond_with_error(Error::request_cancelled());
                        }
                        Asked::Login => {}
                    }
                    self.tell(session, Event::Settled { id }).await
                }
                None => Ok(()),
            },
            Incoming::Account(state, accounts) => self.account(&state, &accounts).await,
            Incoming::Initialized(result) => self.initialized(result).await,
            Incoming::Status(result) => self.status(result).await,
            Incoming::LoggedIn(result) => self.logged_in(result).await,
            Incoming::Created(result) => self.created(result).await,
            Incoming::Resumed(result) => self.resumed(result).await,
            Incoming::Listed(result) => self.listed(result).await,
            Incoming::Prompted(submission, result) => self.prompted(submission, result).await,
            Incoming::Set(Ok(response)) => match self.root.clone() {
                Some(id) => {
                    let settings = self.mapper.settings(&id, &response.config_options);
                    self.tell(Some(id), settings).await
                }
                None => Ok(()),
            },
            Incoming::Renamed(id, Ok(response)) => self.renamed(id, response.title).await,
            Incoming::Renamed(_, Err(e)) => self.changed("The title stays", Some(e)).await,
            Incoming::Deleted(result) => self.changed("The session was not deleted", result.err()).await,
            Incoming::Forked(Ok(response)) => {
                let cwd = self.root.as_ref().map(|id| self.mapper.cwd(id).to_owned()).unwrap_or_default();
                let id = SessionId(response.session_id.0.to_string());
                self.course.open = None;
                Err(End::Again(Start::Resume(SessionEntry { id, title: None, cwd, updated: None })))
            }
            Incoming::Forked(Err(e)) => self.complain("The session cannot be copied", &e).await,
            Incoming::Refused(what, e) => self.complain(what, &e).await,
            Incoming::Set(Err(e)) => {
                let notice = self.mapper.notice(Level::Error, format!("The setting stays: {}", explain(&e)));
                self.tell(self.root.clone(), notice).await
            }
        }
    }

    async fn renamed(&mut self, id: SessionId, title: String) -> Step {
        if self.root.as_ref() == Some(&id) {
            if let Some(open) = &mut self.course.open {
                // It is opened with this title again after a lost connection.
                open.title = Some(title.clone());
            }
            self.tell(Some(id), Event::Title { title: Some(title) }).await?;
        }
        self.changed("", None).await
    }

    /// Something about the list of sessions was changed, or was not.
    async fn changed(&mut self, what: &str, error: Option<Error>) -> Step {
        if let Some(e) = error {
            self.complain(what, &e).await?;
        }
        self.list();
        Ok(())
    }

    async fn complain(&mut self, what: &str, error: &Error) -> Step {
        let notice = self.mapper.notice(Level::Error, format!("{what}: {}", explain(error)));
        self.tell(None, notice).await
    }

    async fn update(&mut self, n: schema::UpdateSessionNotification) -> Step {
        let id = SessionId(n.session_id.0.to_string());
        if matches!(n.update, schema::SessionUpdate::ReplayComplete(_)) && self.root.as_ref() == Some(&id) {
            self.replayed = true;
        }
        for (session, event) in self.mapper.update(&id, n.update) {
            if let (Event::Title { title }, Some(open)) = (&event, self.course.open.as_mut())
                && open.id == session
            {
                open.title.clone_from(title);
            }
            self.tell(Some(session), event).await?;
        }
        Ok(())
    }

    async fn prompted(&mut self, submission: SubmissionId, result: Result<schema::PromptResponse, Error>) -> Step {
        let event = match result {
            Ok(response) => Event::PromptInserted { submission, message: mapper::prompt_id(&response.message_id) },
            Err(e) if e.code == schema::ErrorCode::RequestCancelled => {
                Event::PromptRefused { submission, reason: "stopped".into() }
            }
            Err(e) => Event::PromptRefused { submission, reason: explain(&e) },
        };
        self.tell(self.root.clone(), event).await
    }

    fn question_id(&mut self) -> QuestionId {
        self.count += 1;
        QuestionId(format!("{}.{}", self.generation, self.count))
    }

    /// Notice when the agent takes a question back.
    fn watch(&self, id: QuestionId, cancelled: agent_client_protocol::RequestCancellation) -> AbortHandle {
        let events = self.events.clone();
        let task = tokio::spawn(async move {
            cancelled.cancelled().await;
            let _ = events.send(Incoming::Withdrawn(id)).await;
        });
        task.abort_handle()
    }

    // What the user wants.

    async fn request(&mut self, request: Request) -> Step {
        // The user was looking at something else then.
        if request.generation != self.generation {
            return match request.action {
                Action::Prompt { submission, .. } if !self.course.returns() => {
                    refuse(self.port, self.generation, request.session, submission).await
                }
                _ => Ok(()),
            };
        }
        let root = self.root.clone().filter(|_| self.phase == Phase::Open);
        match (request.action, root) {
            (Action::Prompt { submission, text, images }, Some(id)) => {
                if self.course.open.is_none() {
                    // From now on there is something to come back to.
                    let cwd = self.mapper.cwd(&id).to_owned();
                    self.course.open = Some(SessionEntry { id: id.clone(), title: None, cwd, updated: None });
                }
                let key = schema::IdempotencyKey::new(submission.0.as_str()).ok();
                let mut content = vec![schema::ContentBlock::from(text)];
                content.extend(
                    images
                        .into_iter()
                        .map(|i| schema::ContentBlock::Image(schema::ImageContent::new(i.data, i.media.as_str()))),
                );
                let request = schema::PromptRequest::new(id.0.as_str(), content).idempotency_key(key);
                self.call(request, move |r| Incoming::Prompted(submission, r))
            }
            (Action::Cancel, Some(id)) => {
                let ids: Vec<_> =
                    self.asked.iter().filter(|(_, (session, _))| session.is_some()).map(|(id, _)| id.clone()).collect();
                for id in ids {
                    self.settle(&id, Answer::Cancelled).await?;
                }
                let cancel = schema::CancelSessionNotification::new(id.0.as_str());
                self.agent.send_notification(cancel).map_err(|e| failed(&explain(&e)))
            }
            (Action::Set { setting, value }, Some(id)) => {
                let value = self.mapper.setting_value(&id, &setting, &value);
                let request = schema::SetSessionConfigOptionRequest::new(id.0.as_str(), setting, value);
                self.call(request, Incoming::Set)
            }
            (Action::Fork, Some(id)) => {
                let request = schema::ForkSessionRequest::new(id.0.as_str(), PathBuf::from(self.mapper.cwd(&id)));
                self.call(request, Incoming::Forked)
            }
            (Action::Rewind { checkpoint }, Some(id)) => self.rewind(&id, &checkpoint),
            (Action::Rename { session, title }, _) => {
                let request = schema::SetSessionTitleRequest::new(session.0.as_str(), title);
                self.call(request, move |r| Incoming::Renamed(session, r))
            }
            (Action::Delete { session }, _) => {
                self.call(schema::DeleteSessionRequest::new(session.0.as_str()), Incoming::Deleted)
            }
            (Action::Answer { question, answer }, _) => match self.asked.get(&question) {
                Some((_, Asked::Login)) => {
                    self.asked.remove(&question);
                    self.log_in(answer).await
                }
                _ => self.settle(&question, answer).await,
            },
            (Action::ListSessions, _) => {
                self.list();
                Ok(())
            }
            (Action::Open { session }, _) => {
                let start = session.map_or(Start::New, Start::Resume);
                if self.phase == Phase::Choosing {
                    self.link(Link::Connecting).await?;
                    self.course.start = start;
                    return self.begin().await;
                }
                // Another connection, because closing a session would cancel work that others may watch.
                self.course.open = None;
                Err(End::Again(start))
            }
            (Action::Login, _) => match &self.config.place {
                // It has no way of its own, so the user means the token of the server.
                Place::Remote(remote) if self.methods.is_empty() => match remote.credentials.source() {
                    None => Err(End::NeedsToken(None)),
                    Some(_) => Ok(()),
                },
                _ => self.ask_login(None, false).await,
            },
            // The agent has to read the new login, which it may do only when it starts.
            (Action::Ran { succeeded: true }, _) => Err(End::Again(match self.course.open.take() {
                Some(entry) => Start::Resume(entry),
                None => self.course.start.clone(),
            })),
            (Action::Ran { succeeded: false }, _) => self.ask_login(Some("The login did not succeed"), false).await,
            (Action::Reconnect, _) if matches!(self.phase, Phase::Preparing | Phase::Opening) => {
                Err(End::Again(self.course.start.clone()))
            }
            (Action::Prompt { submission, .. }, None) => {
                refuse(self.port, self.generation, request.session, submission).await
            }
            (Action::Reconnect | Action::Cancel | Action::Set { .. } | Action::Fork | Action::Rewind { .. }, _) => {
                Ok(())
            }
        }
    }

    fn rewind(&self, session: &SessionId, checkpoint: &str) -> Step {
        let request = schema::RewindSessionRequest::new(session.0.as_str(), checkpoint);
        let events = self.events.clone();
        let sent = self.agent.prepare_request(request).on_receiving_result(async move |result| {
            // The agent says what has changed in an update.
            if let Err(e) = result
                && !agent_client_protocol::is_incoming_transport_closed(&e)
            {
                let _ = events.send(Incoming::Refused("The session stays as it is", e)).await;
            }
            Ok(())
        });
        sent.map_err(|e| failed(&explain(&e)))
    }

    /// Answer the agent, and take the question away.
    async fn settle(&mut self, id: &QuestionId, answer: Answer) -> Step {
        let Some((session, asked)) = self.asked.remove(id) else { return Ok(()) };
        // If this fails the connection is ending, which is noticed elsewhere.
        match asked {
            Asked::Permission(responder, watch) => {
                watch.abort();
                let _ = responder.respond(question::permission_response(&answer));
            }
            Asked::Elicitation(request, responder, watch) => {
                watch.abort();
                let _ = responder.respond(question::elicitation_response(&request, answer));
            }
            Asked::Login => {}
        }
        self.tell(session, Event::Settled { id: id.clone() }).await
    }
}

/// How long to wait before the first repeated attempt, and at most.
const FIRST_PAUSE: Duration = Duration::from_millis(500);
const LAST_PAUSE: Duration = Duration::from_secs(30);
/// How long a server may say nothing while a session is being opened.
const SILENCE: Duration = Duration::from_secs(45);

/// This prompt was never sent.
async fn refuse(port: &Port, generation: u64, session: Option<SessionId>, submission: SubmissionId) -> Step {
    let event = Event::PromptRefused { submission, reason: "the connection was lost before".into() };
    port.events.send(Envelope { generation, session, event }).await.map_err(|_| End::Closed)
}

fn failed(reason: &str) -> End {
    End::Failed(Link::Failed { reason: reason.to_owned() })
}

/// The message of an error, with what it says besides if that is short.
fn explain(error: &Error) -> String {
    let data = match &error.data {
        Some(serde_json::Value::String(text)) => Some(text.as_str()),
        Some(serde_json::Value::Object(o)) => ["details", "message", "error"].iter().find_map(|k| o.get(*k)?.as_str()),
        _ => None,
    };
    match data {
        // The code alone says nothing.
        Some(data) if error.message.starts_with("Internal error") => data.to_owned(),
        Some(data) if !error.message.contains(data) => format!("{}: {data}", error.message),
        _ => error.message.clone(),
    }
}

pub(crate) type Log = Box<dyn Fn(&str, LineDirection) + Send + Sync>;

fn log(path: &std::path::Path) -> Result<Log, String> {
    let mut options = std::fs::File::options();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let file = Arc::new(Mutex::new(file));
    Ok(Box::new(move |line, direction| {
        let mark = match direction {
            LineDirection::Stdin => ">>",
            LineDirection::Stdout => "<<",
            LineDirection::Stderr => "!!",
        };
        if let Ok(mut file) = file.lock() {
            // The log is not worth stopping for.
            let _ = writeln!(file, "{mark} {line}");
        }
    }))
}
