//! The tokens for servers behind an address.

use std::io::{self, IsTerminal, Read};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use acp_cli_acp::{Credentials, Token};
use acp_cli_core::credentials::{Secret, origin};
use acp_cli_core::servers::{self, Store};

/// How long a `token_command` may take. It may ask the user something in a window.
const PATIENCE: Duration = Duration::from_mins(2);

/// The token of one saved server.
#[derive(Debug)]
struct Login {
    store: Store,
    name: String,
    source: Option<String>,
    /// Do not use the token that is stored.
    fresh: AtomicBool,
}

/// The token that is stored or that the configuration says how to get.
pub fn saved(store: &Store, name: &str, address: &str) -> io::Result<Arc<dyn Credentials>> {
    Ok(Arc::new(login(store, name, address, false)?))
}

/// No token, so that the user is asked for one.
pub fn fresh(store: &Store, name: &str, address: &str) -> io::Result<Arc<dyn Credentials>> {
    let login = login(store, name, address, true)?;
    match &login.source {
        Some(source) => Err(io::Error::other(format!("the token for {name} comes from {source}"))),
        None => Ok(Arc::new(login)),
    }
}

fn login(store: &Store, name: &str, address: &str, fresh: bool) -> io::Result<Login> {
    let source = match store.token(name, &origin(address).map_err(io::Error::other)?)? {
        servers::Token::Saved(_) => None,
        servers::Token::Variable { name, .. } => Some(format!("${name}")),
        servers::Token::Command(_) => Some("its `token_command`".into()),
    };
    Ok(Login { store: store.clone(), name: name.to_owned(), source, fresh: AtomicBool::new(fresh) })
}

impl Credentials for Login {
    fn token(&self, origin: &str) -> Token {
        if self.fresh.load(Ordering::Relaxed) {
            return Box::pin(async { Ok(None) });
        }
        // The files may have changed since the last connection.
        let token = self.store.token(&self.name, origin);
        Box::pin(async {
            match token? {
                servers::Token::Saved(token) => Ok(token),
                servers::Token::Variable { value: Some(token), .. } => Ok(Some(token)),
                servers::Token::Variable { name, value: None } => {
                    Err(io::Error::other(format!("${name} should have the token, but it is not set")))
                }
                servers::Token::Command(command) => run(&command).await.map(Some),
            }
        })
    }

    fn keep(&self, origin: &str, token: &Secret) -> io::Result<()> {
        self.store.log_in(&self.name, origin, token)?;
        self.fresh.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn source(&self) -> Option<String> {
        self.source.clone()
    }
}

/// The output of a command. What it says besides is not shown, because it could be the token as well.
async fn run(command: &[String]) -> io::Result<Secret> {
    let failed = |what: String| io::Error::other(format!("`token_command` {what}"));
    let (program, arguments) = command.split_first().ok_or_else(|| failed("is empty".into()))?;
    let output = tokio::process::Command::new(program).args(arguments).stdin(Stdio::null()).kill_on_drop(true).output();
    let output = tokio::time::timeout(PATIENCE, output).await.map_err(|_| failed("does not end".into()))?;
    let output = output.map_err(|e| failed(format!("cannot be started: {e}")))?;
    if !output.status.success() {
        return Err(failed(format!("failed with {}", output.status)));
    }
    let text = String::from_utf8(output.stdout).map_err(|_| failed("printed no text".into()))?;
    Secret::new(&text).map_err(|e| failed(format!("printed something else: {e}")))
}

/// Read a token without showing it, or from a pipe.
pub fn read() -> io::Result<Secret> {
    let text = if io::stdin().is_terminal() {
        rpassword::prompt_password("Token: ")?
    } else {
        let mut text = String::new();
        // A token is short, whatever is on the other side.
        io::stdin().take(1 << 16).read_to_string(&mut text)?;
        text
    };
    Secret::new(&text).map_err(io::Error::other)
}
