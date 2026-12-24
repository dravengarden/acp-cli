//! What works without the interface.

use std::io;
use std::time::Duration;

use acp_cli_acp::Agent;
use acp_cli_core::backend::{Backend, Connection};
use acp_cli_core::event::Request;
use acp_cli_core::model::{Answer, Field, FieldKind, FieldValue, Link, TextFormat};
use acp_cli_core::state::Client;

/// How long the server may take to answer. It may have to be downloaded first.
pub const PATIENCE: Duration = Duration::from_mins(2);

/// Connect until the sessions are listed or it is clear that they will not be. Nothing is created on the server.
async fn connect(agent: Agent) -> io::Result<(Client, Connection)> {
    let mut connection = agent.connect();
    let mut client = Client::default();
    listed(&mut client, &mut connection).await?;
    Ok((client, connection))
}

async fn listed(client: &mut Client, connection: &mut Connection) -> io::Result<()> {
    let done = |c: &Client| {
        c.sessions().is_some() || !matches!(c.link(), Link::Connecting | Link::Reconnecting { .. } | Link::Ready)
    };
    let work = async {
        while !done(client) {
            let Some(envelope) = connection.events.recv().await else { break };
            client.apply(envelope);
        }
    };
    tokio::time::timeout(PATIENCE, work).await.map_err(|_| io::Error::other("the server does not answer"))
}

/// Let the server end properly.
pub async fn leave(connection: Connection) {
    let Connection { requests, mut events } = connection;
    drop(requests);
    let ending = async { while events.recv().await.is_some() {} };
    let _ = tokio::time::timeout(Duration::from_secs(4), ending).await;
}

pub fn problem(client: &Client) -> io::Result<()> {
    match client.link() {
        Link::Failed { reason } | Link::Incompatible { reason } => Err(io::Error::other(reason.clone())),
        Link::NeedsLogin => {
            Err(io::Error::other("the server wants a login. Use `acp-cli servers login`, or connect to it"))
        }
        _ => Ok(()),
    }
}

pub async fn sessions(agent: Agent) -> io::Result<()> {
    let (client, connection) = connect(agent).await?;
    leave(connection).await;
    problem(&client)?;
    for s in client.sessions().into_iter().flatten() {
        let line = format!("{}\t{}\t{}", s.id, s.cwd, s.title.as_deref().unwrap_or_default());
        println!("{}", acp_cli_core::text::reveal(line.trim_end()));
    }
    Ok(())
}

/// Change something about a session. `None` from `change` means that the server cannot do that.
pub async fn change(agent: Agent, change: impl FnOnce(&mut Client) -> Option<Request>) -> io::Result<()> {
    let (mut client, mut connection) = connect(agent).await?;
    problem(&client)?;
    let Some(request) = change(&mut client) else {
        leave(connection).await;
        return Err(io::Error::other("this server cannot do that"));
    };
    let _ = connection.requests.send(request).await;
    // The new list comes when it is done, after what went wrong.
    listed(&mut client, &mut connection).await?;
    leave(connection).await;
    problem(&client)?;
    client.complaint().map_or(Ok(()), |text| Err(io::Error::other(text.to_owned())))
}

pub async fn test(agent: Agent) -> io::Result<()> {
    let (client, connection) = connect(agent).await?;
    leave(connection).await;
    let say =
        |good: bool, what: String| println!("{} {}", if good { "✓" } else { "✗" }, acp_cli_core::text::reveal(&what));
    let greeted = !client.server().is_empty();
    say(greeted, "speaks version 2 of the Agent Client Protocol".into());
    if greeted {
        match client.account() {
            Some(account) => say(true, format!("logged in as {account}")),
            None if client.link() == &Link::NeedsLogin => say(false, "needs a login".into()),
            None => {}
        }
        if let Some(sessions) = client.sessions() {
            say(true, format!("offers {} earlier sessions", sessions.len()));
        }
    }
    problem(&client)
}

/// Ask for a token, and let the agent store it once the server took it.
pub async fn log_in(agent: Agent) -> io::Result<()> {
    let (mut client, mut connection) = connect(agent).await?;
    if client.link() != &Link::NeedsLogin {
        leave(connection).await;
        problem(&client)?;
        println!("The server needs no login");
        return Ok(());
    }
    // The question follows the state.
    while client.question().is_none() {
        let Some(envelope) = connection.events.recv().await else { break };
        client.apply(envelope);
    }
    let asked = client.question().and_then(|(_, q)| Some((q.id.clone(), q.fields.first()?)));
    let Some((id, field)) = asked.filter(|(_, f)| is_secret(f)) else {
        return Err(io::Error::other("this server has its own way to log in. Connect to it and use /login"));
    };
    let token = crate::login::read()?;
    let answer = Answer::Form(vec![(field.id.clone(), FieldValue::Text(token.expose().to_owned()))]);
    if let Some(request) = client.answer(&id, answer) {
        let _ = connection.requests.send(request).await;
    }
    // The answer is on its way, and the old state is still there.
    while client.link() == &Link::NeedsLogin {
        let Some(envelope) = connection.events.recv().await else { break };
        client.apply(envelope);
    }
    listed(&mut client, &mut connection).await?;
    leave(connection).await;
    if client.link() == &Link::NeedsLogin {
        return Err(io::Error::other("the server refuses this token"));
    }
    problem(&client)?;
    println!("You are logged in");
    Ok(())
}

fn is_secret(field: &Field) -> bool {
    matches!(field.kind, FieldKind::Text { format: TextFormat::Secret, .. })
}
