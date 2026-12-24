//! One prompt without the interface, for scripts.

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::process::ExitCode;
use std::time::Duration;

use acp_cli_acp::Agent;
use acp_cli_core::backend::{Backend, Connection};
use acp_cli_core::event::{Event, Request};
use acp_cli_core::model::{
    Activity, Answer, ChoiceKind, Image, Item, ItemId, Level, Question, SessionId, Stop, SubmissionId, ToolStatus,
};
use acp_cli_core::state::{Client, Delivery};
use acp_cli_core::text::reveal;
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::headless::{PATIENCE, leave, problem};

/// How long the server may take to stop the work.
const STOPPING: Duration = Duration::from_secs(10);
/// What a shell reports for a program that was interrupted.
const INTERRUPTED: u8 = 130;

pub struct Job {
    pub prompt: String,
    pub images: Vec<Image>,
    /// Settings to change first, by their names and those of the values.
    pub settings: Vec<(String, String)>,
    /// Allow whatever the agent asks permission for.
    pub allow: bool,
    /// Print every event instead of the answer.
    pub json: bool,
}

pub async fn run(agent: Agent, job: &Job) -> io::Result<ExitCode> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut run =
        Run { connection: agent.connect(), client: Client::default(), job, shown: 0, problem: None, turn: None };
    let result = tokio::select! {
        result = run.work() => Some(result),
        () = either(&mut interrupt, &mut terminate) => None,
    };
    let result = if let Some(result) = result {
        result
    } else {
        tokio::select! {
            () = run.stop() => {}
            // Asked twice, so it is urgent.
            () = either(&mut interrupt, &mut terminate) => {}
        }
        Ok(ExitCode::from(INTERRUPTED))
    };
    leave(run.connection).await;
    result
}

async fn either(a: &mut Signal, b: &mut Signal) {
    tokio::select! {
        _ = a.recv() => {}
        _ = b.recv() => {}
    }
}

/// What is known about our prompt.
struct Turn {
    session: SessionId,
    submission: SubmissionId,
    /// The first entry of the transcript that can belong to it.
    from: usize,
    /// The message it became.
    inserted: Option<ItemId>,
    /// The agent was seen working on it. It may have worked on something else before.
    busy: bool,
    /// Entries that the history had after the last lost connection. The end of what is in them may have been missed.
    replayed: usize,
    over: bool,
}

struct Run<'a> {
    connection: Connection,
    client: Client,
    job: &'a Job,
    /// Entries of the transcript that were reported.
    shown: usize,
    /// The last error that the server reported.
    problem: Option<String>,
    turn: Option<Turn>,
}

impl Run<'_> {
    async fn work(&mut self) -> io::Result<ExitCode> {
        let opening = async {
            while !self.client.is_ready() {
                self.step().await?;
            }
            for (setting, value) in &self.job.settings {
                self.set(setting, value).await?;
            }
            Ok::<_, io::Error>(())
        };
        tokio::time::timeout(PATIENCE, opening).await.map_err(|_| io::Error::other("the server does not answer"))??;

        let from = self.client.session().map_or(0, |s| s.transcript.len());
        self.shown = from;
        if !self.job.images.is_empty() && !self.client.capabilities().images {
            return Err(io::Error::other("this server takes no images"));
        }
        let request = self
            .client
            .prompt(&self.job.prompt, self.job.images.clone())
            .ok_or_else(|| io::Error::other("there is no prompt"))?;
        if let (Some(session), Some(o)) = (request.session.clone(), self.client.outbox().last()) {
            let submission = o.submission.clone();
            self.turn = Some(Turn { session, submission, from, inserted: None, busy: false, replayed: 0, over: false });
        }
        self.send(request).await;
        while self.turn.as_ref().is_some_and(|t| !t.over) {
            self.step().await?;
        }
        let stop = self.client.session().map(|s| &s.activity);
        match stop {
            Some(Activity::Idle { stop: Some(Stop::Failed(reason)) }) => return Err(io::Error::other(reason.clone())),
            Some(Activity::Idle { stop: Some(Stop::Cancelled) }) => {
                return Err(io::Error::other("the work was stopped"));
            }
            _ => {}
        }
        if !self.job.json {
            writeln!(io::stdout(), "{}", self.answer().trim())?;
        }
        Ok(ExitCode::SUCCESS)
    }

    async fn send(&self, request: Request) {
        // The backend is gone if this fails, and then it has said so.
        let _ = self.connection.requests.send(request).await;
    }

    /// Take in one event and do what follows from it.
    async fn step(&mut self) -> io::Result<()> {
        let Some(envelope) = self.connection.events.recv().await else {
            return Err(io::Error::other("the connection ended"));
        };
        if self.job.json && (self.turn.is_some() || matches!(envelope.event, Event::Opened { .. })) {
            writeln!(io::stdout(), "{}", line(&serde_json::to_string(&envelope)?))?;
        }
        if let Event::Notice { level: Level::Error, text, .. } = &envelope.event {
            self.problem = Some(text.clone());
        }
        let (event, session) = (envelope.event.clone(), envelope.session.clone());
        self.client.apply(envelope);
        problem(&self.client)?;
        self.follow(&event, session.as_ref())?;
        for request in self.client.resend_safely() {
            self.send(request).await;
        }
        while let Some((id, answer)) = self.client.question().map(|(_, q)| (q.id.clone(), self.decide(q))) {
            let Some(request) = self.client.answer(&id, answer) else { break };
            self.send(request).await;
        }
        if !self.job.json && self.turn.is_some() {
            self.report()?;
        }
        Ok(())
    }

    /// Notice what an event means for our prompt.
    fn follow(&mut self, event: &Event, from: Option<&SessionId>) -> io::Result<()> {
        let Some(turn) = &mut self.turn else { return Ok(()) };
        match event {
            Event::PromptInserted { submission, message: id } if *submission == turn.submission => {
                turn.inserted = Some(id.clone());
            }
            Event::ReplayFinished if from == Some(&turn.session) => {
                turn.replayed = self.client.session().map_or(0, |s| s.transcript.len());
            }
            _ => {}
        }
        if !self.client.is_ready() {
            return Ok(());
        }
        let mut visible = false;
        if let Some(o) = self.client.outbox().iter().find(|o| o.submission == turn.submission) {
            match &o.delivery {
                Delivery::Refused(reason) => return Err(io::Error::other(format!("not accepted: {reason}"))),
                Delivery::Unknown if !self.client.capabilities().keeps_submissions => {
                    return Err(io::Error::other(
                        "the connection was lost, and the prompt may or may not have arrived",
                    ));
                }
                delivery => visible = *delivery == Delivery::Visible,
            }
        }
        let Some(session) = self.client.session() else { return Ok(()) };
        turn.busy |= session.is_busy() && (turn.inserted.is_some() || visible);
        // An agent may say only that it stopped. That counts if it says so after it took the prompt.
        let stopped = matches!(event, Event::Activity { activity: Activity::Idle { stop: Some(_) } })
            && from == Some(&turn.session);
        // All of it may have happened while there was no connection.
        let place = turn.inserted.as_ref().and_then(|id| session.transcript.position(id));
        let missed = place.is_some_and(|at| at < turn.replayed);
        let idle = matches!(session.activity, Activity::Idle { .. });
        turn.over = turn.inserted.is_some() && idle && (turn.busy || stopped || missed);
        Ok(())
    }

    /// Nobody is there to ask.
    fn decide(&self, question: &Question) -> Answer {
        let choice = |wanted: &[ChoiceKind]| {
            let found = wanted.iter().find_map(|kind| question.choices.iter().find(|c| c.kind == *kind));
            found.map(|c| Answer::Choice(c.id.clone()))
        };
        // Never more than this once: a rule that lasts is not for a script to make.
        let allowed = choice(&[ChoiceKind::Allow]).filter(|_| self.job.allow && question.fields.is_empty());
        let answer = allowed.clone().or_else(|| choice(&[ChoiceKind::Reject])).unwrap_or(Answer::Declined);
        if !self.job.json {
            let verdict = if allowed.is_some() { "allowed" } else { "refused" };
            let detail = question.detail.as_deref().unwrap_or_default().replace('\n', "\n  ");
            eprintln!("{verdict}: {}\n  {detail}", question.title);
        }
        answer
    }

    /// Tell on the side what is going on. The last message is the answer, and is not known to be the last until the end.
    fn report(&mut self) -> io::Result<()> {
        let Some(session) = self.client.session().filter(|_| self.client.is_ready()) else { return Ok(()) };
        let mut err = io::stderr().lock();
        while self.shown + 1 < session.transcript.len()
            || session.transcript.get(self.shown).is_some_and(|i| matches!(&*i, Item::Tool(_)))
        {
            match session.transcript.get(self.shown).as_deref() {
                Some(Item::Tool(call)) if !call.status.is_final() => break,
                Some(Item::Tool(call)) => {
                    let mark = if call.status == ToolStatus::Done { "✓" } else { "✗" };
                    writeln!(err, "{mark} {}", reveal(&call.title))?;
                }
                Some(Item::Assistant { text }) => writeln!(err, "{}", text.trim())?,
                Some(Item::Notice { text, .. }) => writeln!(err, "! {text}")?,
                _ => {}
            }
            self.shown += 1;
        }
        Ok(())
    }

    fn answer(&self) -> String {
        let (Some(session), Some(turn)) = (self.client.session(), &self.turn) else { return String::new() };
        let t = &session.transcript;
        let texts = (turn.from.min(t.len())..t.len()).rev().map_while(|at| match t.get(at)?.into_owned() {
            Item::User { .. } => None,
            Item::Assistant { text } => Some(Some(text)),
            _ => Some(None),
        });
        texts.flatten().find(|t| !t.trim().is_empty()).unwrap_or_default()
    }

    async fn set(&mut self, name: &str, value: &str) -> io::Result<()> {
        let settings = self.client.session().map(|s| s.settings.as_slice()).unwrap_or_default();
        let same = |id: &str, label: &str, wanted: &str| id == wanted || label.eq_ignore_ascii_case(wanted);
        let list = |names: Vec<&str>| if names.is_empty() { "none".to_owned() } else { names.join(", ") };
        let setting = settings.iter().find(|s| same(&s.id, &s.name, name)).ok_or_else(|| {
            let known = list(settings.iter().map(|s| s.id.as_str()).collect());
            io::Error::other(format!("there is no setting `{name}`; the server has {known}"))
        })?;
        let wanted = setting.values.iter().find(|v| same(&v.id, &v.name, value)).ok_or_else(|| {
            let known = list(setting.values.iter().map(|v| v.id.as_str()).collect());
            io::Error::other(format!("`{name}` cannot be `{value}`; it can be {known}"))
        })?;
        let (id, wanted) = (setting.id.clone(), wanted.id.clone());
        let is = |c: &Client| c.session().is_some_and(|s| s.settings.iter().any(|s| s.id == id && s.value == wanted));
        if is(&self.client) {
            return Ok(());
        }
        self.problem = None;
        if let Some(request) = self.client.set(&id, &wanted) {
            self.send(request).await;
        }
        while !is(&self.client) {
            self.step().await?;
            if let Some(problem) = self.problem.take() {
                return Err(io::Error::other(problem));
            }
        }
        Ok(())
    }

    /// Stop the work, also that of a server which would go on without us.
    async fn stop(&mut self) {
        let Some(request) = self.client.cancel() else { return };
        self.send(request).await;
        let idle = async {
            while self.client.session().is_some_and(|s| !matches!(s.activity, Activity::Idle { .. })) {
                if self.step().await.is_err() {
                    break;
                }
            }
        };
        let _ = tokio::time::timeout(STOPPING, idle).await;
    }
}

/// JSON escapes only the first control characters, and the output may be a terminal.
fn line(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if ('\u{7f}'..='\u{9f}').contains(&c) {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}
