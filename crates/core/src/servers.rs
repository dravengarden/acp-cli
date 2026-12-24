//! The servers that the user has saved.
//!
//! The configuration belongs to the user, who may edit it. What the program notes about a server, such as its last use, is in
//! another file. Several processes may change both at once: each change takes a lock, reads the file again, applies only
//! itself, and replaces the file.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, value};

use crate::credentials::{Secret, Vault, origin};
use crate::history::History;

const CONFIG: &str = "config.toml";
const NOTES: &str = "servers.json";
const LOCK: &str = ".lock";
const TOKEN_ENV: &str = "token_env";
const TOKEN_COMMAND: &str = "token_command";

/// Words of the command line, which a server cannot have as its name.
const RESERVED: &[&str] = &["demo", "help", "run", "servers", "sessions"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub name: String,
    pub target: Target,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A program of this machine, which talks through its input and output.
    Command(Vec<String>),
    Url(String),
}

impl Target {
    /// Read what a user writes: an address, or a command with its arguments quoted as in a shell.
    ///
    /// # Errors
    /// If it is neither. The text says why.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.contains("://") && !text.contains(char::is_whitespace) {
            return origin(text).map(|_| Self::Url(text.to_owned()));
        }
        let words = split(text).ok_or("A quote is not closed")?;
        if words.is_empty() { Err("Write the command that starts the agent".into()) } else { Ok(Self::Command(words)) }
    }
}

/// The text that [`Target::parse`] reads as the same target.
impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(url) => f.write_str(url),
            Self::Command(words) => {
                for (n, word) in words.iter().enumerate() {
                    if n > 0 {
                        f.write_str(" ")?;
                    }
                    let plain = |c: char| c.is_alphanumeric() || "-_./:=@%+,^~".contains(c);
                    if !word.is_empty() && word.chars().all(plain) {
                        f.write_str(word)?;
                    } else {
                        write!(f, "'{}'", word.replace('\'', "'\\''"))?;
                    }
                }
                Ok(())
            }
        }
    }
}

/// Words of a command line. Quotes and backslashes work as in a shell, and nothing else does.
fn split(text: &str) -> Option<Vec<String>> {
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None | Some('"'), '\\') => word.get_or_insert_default().push(chars.next()?),
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (_, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

/// Where the token of a server comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// The user logged in with it, or did not yet.
    Saved(Option<Secret>),
    /// `token_env` in the configuration: a variable of the environment.
    Variable { name: String, value: Option<Secret> },
    /// `token_command` in the configuration: a program that prints it.
    Command(Vec<String>),
}

/// What the program noted about a server. Only hints: a connection shows what is true.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notes {
    /// Seconds since 1970.
    #[serde(default)]
    pub used: Option<u64>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub needs_login: bool,
}

/// Everything that is saved, the most recently used server first.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub servers: Vec<(Server, Notes)>,
    pub default: Option<String>,
}

impl Catalog {
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Server> {
        self.servers.iter().map(|(s, _)| s).find(|s| s.name == name)
    }
}

/// How the user wants the interface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Interface {
    /// Keys as in Vim where prompts are written.
    pub vim: bool,
    /// Stay in the usual screen of the terminal.
    pub inline: bool,
    /// Do not write prompts to a file.
    pub forget_prompts: bool,
    /// Keys for what the interface can do, both by their names. The interface knows which there are.
    pub keys: BTreeMap<String, Vec<String>>,
}

/// The files.
#[derive(Debug, Clone)]
pub struct Store {
    config: PathBuf,
    state: PathBuf,
}

impl Store {
    #[must_use]
    pub fn new(config: PathBuf, state: PathBuf) -> Self {
        Self { config, state }
    }

    /// The files of the user, where the XDG variables or the usual places say.
    ///
    /// # Errors
    /// If there is no home directory.
    pub fn of_user() -> io::Result<Self> {
        let place = |variable: &str, usual: &str| {
            let given = std::env::var_os(variable).map(PathBuf::from).filter(|p| p.is_absolute());
            let place = given.or_else(|| Some(std::env::home_dir()?.join(usual)))?;
            Some(place.join("acp-cli"))
        };
        let config = place("XDG_CONFIG_HOME", ".config");
        let state = place("XDG_STATE_HOME", ".local/state");
        config.zip(state).map(|(c, s)| Self::new(c, s)).ok_or_else(|| io::Error::other("there is no home directory"))
    }

    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.config.join(CONFIG)
    }

    /// # Errors
    /// If the configuration cannot be read. The text names the file.
    pub fn load(&self) -> io::Result<Catalog> {
        let document = self.read_config()?;
        let mut notes = self.read_notes()?;
        let mut servers = Vec::new();
        if let Some(table) = document.get("servers") {
            let table = table.as_table_like().ok_or_else(|| self.wrong("`servers` is not a table"))?;
            for (name, item) in table.iter() {
                let target = target(item)
                    .ok_or_else(|| self.wrong(&format!("the server `{name}` needs either a `command` or a `url`")))?;
                servers.push((Server { name: name.into(), target }, notes.remove(name).unwrap_or_default()));
            }
        }
        servers.sort_by_key(|(_, n)| std::cmp::Reverse(n.used));
        let default = document.get("default_server").and_then(Item::as_str).map(str::to_owned);
        Ok(Catalog { servers, default })
    }

    /// The table `interface` of the configuration.
    ///
    /// # Errors
    /// If it cannot be read or has something that is not known. The text names the file.
    pub fn interface(&self) -> io::Result<Interface> {
        let document = self.read_config()?;
        let mut interface = Interface::default();
        let Some(table) = document.get("interface") else { return Ok(interface) };
        let table = table.as_table_like().ok_or_else(|| self.wrong("`interface` is not a table"))?;
        let switch = |name: &str, item: &Item| {
            item.as_bool().ok_or_else(|| self.wrong(&format!("`interface.{name}` is neither true nor false")))
        };
        for (name, item) in table.iter() {
            match name {
                "vim" => interface.vim = switch(name, item)?,
                "inline" => interface.inline = switch(name, item)?,
                "save_prompts" => interface.forget_prompts = !switch(name, item)?,
                "keys" => {
                    let keys = item.as_table_like().ok_or_else(|| self.wrong("`interface.keys` is not a table"))?;
                    for (action, item) in keys.iter() {
                        let one = item.as_str().map(|key| vec![key.to_owned()]);
                        // An empty list takes the key away.
                        let none = item.as_array().filter(|a| a.is_empty()).map(|_| Vec::new());
                        let keys = one.or(none).or_else(|| words(item)).ok_or_else(|| {
                            self.wrong(&format!("`interface.keys.{action}` is neither a key nor a list of keys"))
                        })?;
                        interface.keys.insert(action.to_owned(), keys);
                    }
                }
                other => return Err(self.wrong(&format!("`interface.{other}` is not known"))),
            }
        }
        Ok(interface)
    }

    /// The prompts of the user.
    #[must_use]
    pub fn history(&self) -> History {
        History::new(self.state.clone())
    }

    /// Save a server. `old` is the name it had, or `None` for a new one.
    ///
    /// # Errors
    /// If the name is not possible or taken, or the file cannot be changed.
    pub fn save(&self, old: Option<&str>, server: &Server) -> io::Result<()> {
        check_name(&server.name)?;
        let after = match &server.target {
            Target::Url(url) => origin(url).ok(),
            Target::Command(_) => None,
        };
        let mut before = None;
        let vault = self.vault().lock()?;
        self.change_config(|document| {
            let servers = document.entry("servers").or_insert_with(|| {
                let mut table = Table::new();
                table.set_implicit(true);
                Item::Table(table)
            });
            let servers = servers.as_table_like_mut().ok_or_else(|| self.wrong("`servers` is not a table"))?;
            if old != Some(server.name.as_str()) && servers.contains_key(&server.name) {
                return Err(io::Error::other(format!("there is already a server `{}`", server.name)));
            }
            // What the user wrote besides, such as comments, moves with it.
            let mut entry = match old {
                Some(old) => {
                    servers.remove(old).ok_or_else(|| io::Error::other(format!("the server `{old}` is gone")))?
                }
                None => Item::Table(Table::new()),
            };
            let fields = entry.as_table_like_mut().ok_or_else(|| self.wrong("a server is not a table"))?;
            before = origin_of(fields);
            fields.remove("command");
            fields.remove("url");
            match &server.target {
                Target::Command(words) => fields.insert("command", value(words.iter().collect::<Array>())),
                Target::Url(url) => fields.insert("url", value(url)),
            };
            // A token goes only where the user meant it to go.
            if before != after {
                fields.remove(TOKEN_ENV);
                fields.remove(TOKEN_COMMAND);
            }
            servers.insert(&server.name, entry);
            if let Some(default) = document.get_mut("default_server")
                && default.as_str().is_some_and(|d| Some(d) == old)
            {
                *default = value(&server.name);
            }
            // Before the configuration names the new place, so that a crash leaves nothing that somebody would use.
            match &after {
                Some(_) if before == after => vault.copy(old, &server.name),
                Some(_) => vault.remove(&server.name).map(drop),
                None => Ok(()),
            }
        })?;
        if let Some(old) = old.filter(|o| before.is_some() && (*o != server.name || before != after)) {
            vault.remove(old)?;
        }
        drop(vault);
        match old {
            Some(old) if old != server.name => self.change_notes(|all| {
                if let Some(notes) = all.remove(old) {
                    all.insert(server.name.clone(), notes);
                }
            }),
            _ => Ok(()),
        }
    }

    /// # Errors
    /// If the file cannot be changed.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        let vault = self.vault().lock()?;
        self.change_config(|document| {
            if let Some(servers) = document.get_mut("servers").and_then(Item::as_table_like_mut) {
                servers.remove(name);
            }
            if document.get("default_server").and_then(Item::as_str) == Some(name) {
                document.remove("default_server");
            }
            Ok(())
        })?;
        vault.remove(name)?;
        drop(vault);
        self.change_notes(|all| drop(all.remove(name)))
    }

    /// The token of a server, or how to get it.
    ///
    /// # Errors
    /// If a file cannot be read, or the server is gone or has another origin by now.
    pub fn token(&self, name: &str, origin: &str) -> io::Result<Token> {
        let document = self.read_config()?;
        let fields = same_server(&document, name, origin)?;
        match (fields.get(TOKEN_ENV), fields.get(TOKEN_COMMAND)) {
            (None, None) => self.vault().get(name, origin).map(Token::Saved),
            (Some(variable), None) => {
                let name = variable.as_str().ok_or_else(|| self.wrong(&format!("`{TOKEN_ENV}` is not a text")))?;
                let value = std::env::var(name).ok().map(|v| Secret::new(&v)).transpose();
                let value = value.map_err(|e| io::Error::other(format!("${name}: {e}")))?;
                Ok(Token::Variable { name: name.to_owned(), value })
            }
            (None, Some(command)) => words(command)
                .map(Token::Command)
                .ok_or_else(|| self.wrong(&format!("`{TOKEN_COMMAND}` is not a list of texts"))),
            _ => Err(self.wrong(&format!("the server `{name}` has both `{TOKEN_ENV}` and `{TOKEN_COMMAND}`"))),
        }
    }

    /// Keep a token that the user logged in with.
    ///
    /// # Errors
    /// If it cannot be stored, or the server was removed or changed since.
    pub fn log_in(&self, name: &str, origin: &str, token: &Secret) -> io::Result<()> {
        let vault = self.vault().lock()?;
        // Nobody removes or changes it now.
        same_server(&self.read_config()?, name, origin)?;
        vault.put(name, origin, token)
    }

    /// Forget the token. Returns whether there was one.
    ///
    /// # Errors
    /// If the file cannot be changed.
    pub fn log_out(&self, name: &str) -> io::Result<bool> {
        self.vault().lock()?.remove(name)
    }

    fn vault(&self) -> Vault {
        Vault::new(self.state.clone())
    }

    /// # Errors
    /// If the file cannot be changed.
    pub fn set_default(&self, name: Option<&str>) -> io::Result<()> {
        self.change_config(|document| {
            match name {
                Some(name) => document["default_server"] = value(name),
                None => drop(document.remove("default_server")),
            }
            Ok(())
        })
    }

    /// Note something about a server.
    ///
    /// # Errors
    /// If the file cannot be changed.
    pub fn note(&self, name: &str, change: impl FnOnce(&mut Notes)) -> io::Result<()> {
        self.change_notes(|all| change(all.entry(name.to_owned()).or_default()))
    }

    fn wrong(&self, what: &str) -> io::Error {
        io::Error::other(format!("{}: {what}", self.config_file().display()))
    }

    fn read_config(&self) -> io::Result<DocumentMut> {
        let text = read(&self.config_file())?;
        // The position in the error is of use, the repeated source is not.
        text.parse().map_err(|e: toml_edit::TomlError| self.wrong(e.to_string().trim_end()))
    }

    fn read_notes(&self) -> io::Result<BTreeMap<String, Notes>> {
        // They are only hints, so a file that cannot be understood is as good as none.
        Ok(serde_json::from_str(&read(&self.state.join(NOTES))?).unwrap_or_default())
    }

    fn change_config(&self, change: impl FnOnce(&mut DocumentMut) -> io::Result<()>) -> io::Result<()> {
        let _lock = lock(&self.config, LOCK)?;
        let mut document = self.read_config()?;
        change(&mut document)?;
        replace(&self.config_file(), &document.to_string(), false)
    }

    fn change_notes(&self, change: impl FnOnce(&mut BTreeMap<String, Notes>)) -> io::Result<()> {
        let _lock = lock(&self.state, LOCK)?;
        let mut notes = self.read_notes()?;
        change(&mut notes);
        replace(&self.state.join(NOTES), &serde_json::to_string_pretty(&notes)?, false)
    }
}

/// Seconds since 1970.
#[must_use]
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The entry of a server, if its token still goes to the same place.
fn same_server<'a>(document: &'a DocumentMut, name: &str, origin: &str) -> io::Result<&'a dyn TableLike> {
    let servers = document.get("servers").and_then(Item::as_table_like);
    let fields = servers.and_then(|s| s.get(name)).and_then(Item::as_table_like);
    fields
        .filter(|f| origin_of(*f).as_deref() == Some(origin))
        .ok_or_else(|| io::Error::other(format!("the server `{name}` was changed or removed meanwhile")))
}

/// Where the token of this entry would go.
fn origin_of(fields: &dyn TableLike) -> Option<String> {
    origin(fields.get("url")?.as_str()?).ok()
}

fn words(item: &Item) -> Option<Vec<String>> {
    let words = item.as_array()?.iter().map(|w| w.as_str().map(str::to_owned));
    words.collect::<Option<Vec<_>>>().filter(|w| !w.is_empty())
}

fn target(item: &Item) -> Option<Target> {
    let table = item.as_table_like()?;
    match (table.get("command"), table.get("url")) {
        (Some(command), None) => words(command).map(Target::Command),
        (None, Some(url)) => url.as_str().map(|u| Target::Url(u.to_owned())),
        _ => None,
    }
}

fn check_name(name: &str) -> io::Result<()> {
    let plain = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.is_empty() || name.starts_with('-') || !name.chars().all(plain) {
        return Err(io::Error::other("a name consists of letters, digits, `-`, `_` and `.`"));
    }
    if RESERVED.contains(&name) {
        return Err(io::Error::other(format!("`{name}` is a command of acp-cli, so it cannot be a name")));
    }
    Ok(())
}

pub(crate) fn read(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        other => other.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
    }
}

/// Held until it is dropped. The lock is on a file of its own, because the others are replaced.
pub(crate) fn lock(directory: &Path, name: &str) -> io::Result<File> {
    create_private(directory)?;
    let file = File::options().create(true).truncate(false).write(true).open(directory.join(name))?;
    file.lock()?;
    Ok(file)
}

fn create_private(directory: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(directory)
}

/// Another process sees either the old file or the new one.
pub(crate) fn replace(path: &Path, text: &str, private: bool) -> io::Result<()> {
    // A link to a file elsewhere stays a link.
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    // It begins with 0600.
    if !private && let Ok(old) = fs::metadata(&path) {
        file.as_file().set_permissions(old.permissions())?;
    }
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(&path)?;
    Ok(())
}
