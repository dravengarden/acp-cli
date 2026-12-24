//! The tokens of the saved servers.
//!
//! A token belongs to one saved server and to the origin of its address. If either changes, it is not used any more. The
//! file is separate from the configuration and has a lock of its own, so that several processes can change it at once.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::servers::{lock, read, replace};

const FILE: &str = "credentials.json";
const LOCK: &str = ".credentials.lock";

/// A text that is not shown by accident.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    /// # Errors
    /// If it cannot be a token. The text does not repeat it.
    pub fn new(text: &str) -> Result<Self, String> {
        let text = text.trim();
        match text {
            "" => Err("the token is empty".into()),
            // It is sent in a header.
            _ if text.chars().all(|c| c.is_ascii_graphic()) => Ok(Self(text.to_owned())),
            _ => Err("a token has only ASCII characters and no spaces".into()),
        }
    }

    /// The text itself, only to send or to store it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// The part of an address that a token belongs to. Fails if a token must not be sent to the address at all.
///
/// # Errors
/// The text says what is wrong with the address.
pub fn origin(address: &str) -> Result<String, String> {
    let url = Url::parse(address).map_err(|e| format!("this address is not valid: {e}"))?;
    let on_this_machine = match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    match url.scheme() {
        "wss" => {}
        "ws" if on_this_machine => {}
        "ws" => return Err("ws:// is not encrypted, so it is only for this machine. Use wss://".into()),
        "http" | "https" => return Err("only WebSocket is supported. Use an address that starts with wss://".into()),
        other => return Err(format!("{other}:// is not supported. Use an address that starts with wss://")),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("a password does not belong into an address. Log in instead".into());
    }
    Ok(url.origin().ascii_serialization())
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    origin: String,
    /// Missing if the keychain has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<Secret>,
}

/// Where the tokens are.
#[derive(Debug, Clone)]
pub(crate) struct Vault {
    directory: PathBuf,
}

impl Vault {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    pub fn get(&self, server: &str, origin: &str) -> io::Result<Option<Secret>> {
        match self.read()?.remove(server) {
            Some(entry) if entry.origin == origin => match entry.token {
                Some(token) => Ok(Some(token)),
                None => keychain::get(&account(server, origin)),
            },
            _ => Ok(None),
        }
    }

    /// `allowed` is asked while nobody else can change a token.
    pub fn put(
        &self,
        server: &str,
        origin: &str,
        token: &Secret,
        allowed: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        self.change(|all| {
            allowed()?;
            let kept = keychain::put(&account(server, origin), token)?;
            let token = (!kept).then(|| token.clone());
            all.insert(server.to_owned(), Entry { origin: origin.to_owned(), token });
            Ok(true)
        })
        .map(drop)
    }

    /// Whether there was one.
    pub fn remove(&self, server: &str) -> io::Result<bool> {
        self.change(|all| match all.remove(server) {
            Some(Entry { token: None, origin }) => keychain::remove(&account(server, &origin)).map(|()| true),
            entry => Ok(entry.is_some()),
        })
    }

    pub fn rename(&self, old: &str, new: &str) -> io::Result<()> {
        self.change(|all| {
            let Some(entry) = all.remove(old) else { return Ok(false) };
            let (from, to) = (account(old, &entry.origin), account(new, &entry.origin));
            if entry.token.is_none()
                && let Some(token) = keychain::get(&from)?
            {
                keychain::put(&to, &token)?;
                keychain::remove(&from)?;
            }
            all.insert(new.to_owned(), entry);
            Ok(true)
        })
        .map(drop)
    }

    fn read(&self) -> io::Result<BTreeMap<String, Entry>> {
        let path = self.directory.join(FILE);
        let text = read(&path)?;
        if text.is_empty() {
            return Ok(BTreeMap::new());
        }
        // The error of the parser could repeat a part of the file.
        serde_json::from_str(&text).map_err(|_| {
            io::Error::other(format!("{} cannot be understood. Remove it and log in again", path.display()))
        })
    }

    /// `change` returns whether there is something to write.
    fn change(&self, change: impl FnOnce(&mut BTreeMap<String, Entry>) -> io::Result<bool>) -> io::Result<bool> {
        let _lock = lock(&self.directory, LOCK)?;
        let mut all = self.read()?;
        let changed = change(&mut all)?;
        if changed {
            replace(&self.directory.join(FILE), &serde_json::to_string_pretty(&all)?, true)?;
        }
        Ok(changed)
    }
}

/// The name in the keychain. It has the origin, so that a token never meets another one, whatever fails in between.
fn account(server: &str, origin: &str) -> String {
    format!("{server} {origin}")
}

/// The keychain of macOS. Elsewhere the file has the token.
#[cfg(target_os = "macos")]
mod keychain {
    use std::io;

    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    use super::Secret;

    const SERVICE: &str = "xyz.stormbird.acp-cli";
    /// `errSecItemNotFound`
    const NOT_FOUND: i32 = -25300;

    fn failed(e: security_framework::base::Error) -> io::Error {
        io::Error::other(format!("the keychain refuses: {e}"))
    }

    pub fn get(account: &str) -> io::Result<Option<Secret>> {
        match get_generic_password(SERVICE, account) {
            Ok(bytes) => Ok(String::from_utf8(bytes).ok().and_then(|t| Secret::new(&t).ok())),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(failed(e)),
        }
    }

    pub fn put(account: &str, token: &Secret) -> io::Result<bool> {
        set_generic_password(SERVICE, account, token.expose().as_bytes()).map(|()| true).map_err(failed)
    }

    pub fn remove(account: &str) -> io::Result<()> {
        match delete_generic_password(SERVICE, account) {
            Err(e) if e.code() != NOT_FOUND => Err(failed(e)),
            _ => Ok(()),
        }
    }
}

#[cfg(not(target_os = "macos"))]
#[expect(clippy::unnecessary_wraps, reason = "the keychain can fail")]
mod keychain {
    use std::io;

    use super::Secret;

    pub fn get(_: &str) -> io::Result<Option<Secret>> {
        Ok(None)
    }

    /// Whether it took the token.
    pub fn put(_: &str, _: &Secret) -> io::Result<bool> {
        Ok(false)
    }

    pub fn remove(_: &str) -> io::Result<()> {
        Ok(())
    }
}
