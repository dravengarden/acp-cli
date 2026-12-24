//! The way to a server behind an address: one WebSocket, one message of the protocol per text message.

use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use acp_cli_core::credentials::{Secret, origin};
use agent_client_protocol::{Client, ConnectTo, LineDirection, Lines};
use futures::channel::mpsc;
use futures::{SinkExt as _, StreamExt as _};
use tokio::net::TcpStream;
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode, header};
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::connection::Log;

/// How long a connection may take, and one message.
const PATIENCE: Duration = Duration::from_secs(20);
/// Messages that may wait on either side.
const QUEUE: usize = 64;

pub type Token = Pin<Box<dyn Future<Output = io::Result<Option<Secret>>> + Send>>;

/// Whoever knows the token of a server.
pub trait Credentials: fmt::Debug + Send + Sync + 'static {
    /// The token for this origin, such as `wss://example.com`. It is asked for each connection, so it may change. An error
    /// counts as temporary, like a network that is down.
    fn token(&self, origin: &str) -> Token;

    /// The server took this token, which the user typed.
    ///
    /// # Errors
    /// If it cannot be stored.
    fn keep(&self, origin: &str, token: &Secret) -> io::Result<()>;

    /// Where the token comes from, if the user cannot type one.
    fn source(&self) -> Option<String> {
        None
    }
}

/// A server behind an address.
#[derive(Debug, Clone)]
pub struct Remote {
    /// It starts with `wss://`, or with `ws://` on this machine.
    pub address: String,
    pub credentials: Arc<dyn Credentials>,
    /// How often to ask a silent server whether it is there. After two questions without any answer it is not.
    pub beat: Duration,
}

/// Why there is no connection.
pub(crate) enum Refusal {
    /// The user has to log in. The text says why, if a token was refused.
    NeedsToken(Option<String>),
    /// Another attempt would end like this one.
    Never(String),
    /// Another attempt may succeed.
    Now(String),
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// An open connection.
pub(crate) struct Line<T> {
    pub transport: T,
    /// Why it ended, once it did.
    pub why: Arc<OnceLock<String>>,
}

impl Remote {
    #[must_use]
    pub fn new(address: String, credentials: Arc<dyn Credentials>) -> Self {
        Self { address, credentials, beat: Duration::from_secs(20) }
    }

    /// `typed` is a token that the user just typed. It stays there only if it was not used yet.
    pub(crate) async fn open(
        &self,
        typed: &mut Option<Secret>,
        log: Option<Log>,
    ) -> Result<Line<impl ConnectTo<Client> + 'static>, Refusal> {
        let origin = origin(&self.address).map_err(Refusal::Never)?;
        let source = self.credentials.source();
        let token = match typed.clone() {
            Some(token) => Some(token),
            None => self.credentials.token(&origin).await.map_err(|e| Refusal::Now(e.to_string()))?,
        };
        let opened = timeout(PATIENCE, connect(&self.address, token.as_ref())).await;
        let socket = match opened.unwrap_or_else(|_| Err(Refusal::Now("The server does not answer".into()))) {
            Ok(socket) => socket,
            Err(Refusal::NeedsToken(_)) => {
                *typed = None;
                return Err(match source {
                    Some(source) => Refusal::Never(format!("The server refuses the token from {source}")),
                    None => Refusal::NeedsToken(token.map(|_| "The server refuses this token".into())),
                });
            }
            Err(other) => return Err(other),
        };
        if let Some(token) = typed.take() {
            let kept = self.credentials.keep(&origin, &token);
            kept.map_err(|e| Refusal::Never(format!("The login could not be stored: {e}")))?;
        }
        let why = Arc::new(OnceLock::new());
        let (outgoing, to_send) = mpsc::channel(QUEUE);
        let (received, incoming) = mpsc::channel(QUEUE);
        tokio::spawn(carry(socket, self.beat, to_send, received, log, why.clone()));
        Ok(Line { transport: Lines::new(outgoing.sink_map_err(io::Error::other), incoming), why })
    }
}

/// Redirects are not followed, so the token reaches nobody else.
async fn connect(address: &str, token: Option<&Secret>) -> Result<Socket, Refusal> {
    let never = |_| Refusal::Never("This address cannot be used".into());
    let mut request = address.into_client_request().map_err(never)?;
    let headers = request.headers_mut();
    headers.insert(header::USER_AGENT, HeaderValue::from_static(concat!("acp-cli/", env!("CARGO_PKG_VERSION"))));
    if let Some(token) = token {
        let value = HeaderValue::try_from(format!("Bearer {}", token.expose()));
        let mut value = value.map_err(|_| Refusal::Never("This token cannot be sent".into()))?;
        value.set_sensitive(true);
        headers.insert(header::AUTHORIZATION, value);
    }
    // Another part of the process may have chosen one already, which is as good.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    match tokio_tungstenite::connect_async_with_config(request, None, true).await {
        Ok((socket, _)) => Ok(socket),
        // The body could say anything, also what we sent.
        Err(Error::Http(response)) => Err(refused(response.status())),
        Err(e) => Err(Refusal::Now(format!("The server cannot be reached: {e}"))),
    }
}

fn refused(status: StatusCode) -> Refusal {
    let answered = format!("The server answered {status}");
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Refusal::NeedsToken(None),
        _ if status.is_redirection() => Refusal::Never(format!("{answered}, which is not followed")),
        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_EARLY | StatusCode::TOO_MANY_REQUESTS => Refusal::Now(answered),
        _ if status.is_server_error() => Refusal::Now(answered),
        _ => Refusal::Never(answered),
    }
}

/// Carry messages until one side is gone.
async fn carry(
    mut socket: Socket,
    beat: Duration,
    mut to_send: mpsc::Receiver<String>,
    mut received: mpsc::Sender<io::Result<String>>,
    log: Option<Log>,
    why: Arc<OnceLock<String>>,
) {
    let log = |text: &str, direction| {
        if let Some(log) = &log {
            log(text, direction);
        }
    };
    let mut beat = interval(beat);
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut unanswered = 0;
    let reason = loop {
        let message = tokio::select! {
            text = to_send.next() => {
                let Some(text) = text else {
                    let _ = timeout(PATIENCE, socket.close(None)).await;
                    return;
                };
                log(&text, LineDirection::Stdin);
                Message::text(text)
            }
            message = socket.next() => {
                unanswered = 0;
                match message {
                    Some(Ok(Message::Text(text))) => {
                        log(&text, LineDirection::Stdout);
                        if received.send(Ok(text.to_string())).await.is_err() {
                            return;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break "The server closed the connection".to_owned(),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => break format!("The connection broke: {e}"),
                }
                continue;
            }
            _ = beat.tick() => {
                if unanswered == 2 {
                    break "The server does not answer any more".to_owned();
                }
                unanswered += 1;
                Message::Ping(Vec::new().into())
            }
        };
        match timeout(PATIENCE, socket.send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => break format!("The connection broke: {e}"),
            Err(_) => break "The server does not answer any more".to_owned(),
        }
    };
    let _ = why.set(reason);
    // Dropping `received` tells the other side.
}
