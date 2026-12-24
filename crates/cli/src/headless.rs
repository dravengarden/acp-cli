//! What works without the interface.

use std::io;
use std::time::Duration;

use acp_cli_acp::Agent;
use acp_cli_core::backend::{Backend, Connection};
use acp_cli_core::model::Link;
use acp_cli_core::state::Client;

/// How long the server may take to answer. It may have to be downloaded first.
const PATIENCE: Duration = Duration::from_mins(2);

/// Connect until the sessions are listed or it is clear that they will not be. Nothing is created on the server.
async fn connect(agent: Agent) -> io::Result<(Client, Connection)> {
    let mut connection = agent.connect();
    let mut client = Client::default();
    let done = |c: &Client| c.sessions().is_some() || !matches!(c.link(), Link::Connecting | Link::Ready);
    let work = async {
        while !done(&client) {
            let Some(envelope) = connection.events.recv().await else { break };
            client.apply(envelope);
        }
    };
    tokio::time::timeout(PATIENCE, work).await.map_err(|_| io::Error::other("the server does not answer"))?;
    Ok((client, connection))
}

/// Let the server end properly.
async fn leave(connection: Connection) {
    let Connection { requests, mut events } = connection;
    drop(requests);
    let ending = async { while events.recv().await.is_some() {} };
    let _ = tokio::time::timeout(Duration::from_secs(4), ending).await;
}

fn problem(client: &Client) -> io::Result<()> {
    match client.link() {
        Link::Failed { reason } | Link::Incompatible { reason } => Err(io::Error::other(reason.clone())),
        Link::NeedsLogin => {
            Err(io::Error::other("the server wants a login. Connect to it without a command to do that"))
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
