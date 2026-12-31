//! `acp-cli`: a terminal client for the Agent Client Protocol.

mod headless;
mod login;
mod run;

use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use acp_cli_acp::{Agent, Place, Remote, Start};
use acp_cli_core::backend::Backend;
use acp_cli_core::demo::Demo;
use acp_cli_core::model::{Image, SessionId};
use acp_cli_core::servers::{Catalog, Interface, Server, Store, Target, now};
use acp_cli_tui::{Background, Console, Keys, Settings};
use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(version, about, args_conflicts_with_subcommands = true)]
struct Arguments {
    #[command(flatten)]
    open: Open,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Args)]
struct Open {
    /// The saved server to connect to. The default one, or a list to choose from, if it is missing
    server: Option<String>,
    /// Open an earlier session, or choose one if no ID is given
    #[arg(long, value_name = "SESSION")]
    #[expect(clippy::option_option, reason = "clap: the option may stand alone")]
    resume: Option<Option<String>>,
    /// Write everything that is exchanged with the server to a file, which then contains the whole conversation
    #[arg(long, value_name = "FILE")]
    log: Option<PathBuf>,
    /// Colors for a dark or a light background. The terminal is asked by default
    #[arg(long, global = true, value_enum)]
    theme: Option<Mode>,
    /// Stay in the usual screen of the terminal, so that the conversation is in its scrollback
    #[arg(long, global = true)]
    inline: bool,
}

#[derive(Args)]
struct Connect {
    /// It starts with `wss://`, or with `ws://` on this machine
    address: String,
    /// What to call it
    #[arg(long, default_value = "server")]
    name: String,
    /// The variable of the environment that has the token
    #[arg(long, value_name = "VARIABLE")]
    token_env: String,
    /// Open an earlier session, or choose one if no ID is given
    #[arg(long, value_name = "SESSION")]
    #[expect(clippy::option_option, reason = "clap: the option may stand alone")]
    resume: Option<Option<String>>,
    /// Write everything that is exchanged with the server to a file, which then contains the whole conversation
    #[arg(long, value_name = "FILE")]
    log: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    Dark,
    Light,
}

#[derive(Subcommand)]
enum Command {
    /// Change the saved servers
    Servers {
        #[command(subcommand)]
        command: ServersCommand,
    },
    /// Connect to an address without saving it, for programs that bring their own server
    Connect(Connect),
    /// Look at the sessions of a server, and change them
    Sessions {
        #[command(subcommand)]
        command: SessionsCommand,
    },
    /// Send one prompt and print the answer. What happens meanwhile goes to the standard error output
    Run {
        /// The saved server. The default one if it is missing
        #[arg(short, long)]
        server: Option<String>,
        /// Go on with an earlier session
        #[arg(long, value_name = "SESSION")]
        resume: Option<String>,
        /// Change a setting first, such as `model=fast`
        #[arg(long = "set", value_name = "SETTING=VALUE", value_parser = setting)]
        settings: Vec<(String, String)>,
        /// Add an image. Can be used several times
        #[arg(long = "image", value_name = "FILE")]
        images: Vec<PathBuf>,
        /// Allow what the agent asks permission for. Without this it is refused
        #[arg(long)]
        allow: bool,
        /// Print every event as a line of JSON instead of the answer
        #[arg(long)]
        json: bool,
        /// Write everything that is exchanged with the server to a file
        #[arg(long, value_name = "FILE")]
        log: Option<PathBuf>,
        /// Read from a pipe if it is missing or `-`
        prompt: Option<String>,
    },
    /// Try the interface with a scripted agent that touches nothing
    Demo {
        /// Entries of history to start with
        #[arg(long, default_value_t = 0)]
        history: usize,
        /// Milliseconds between two pieces of text
        #[arg(long, default_value_t = 12)]
        pace: u64,
    },
}

#[derive(Subcommand)]
enum ServersCommand {
    /// Show them, the last used one first
    List,
    /// Save one
    Add {
        name: String,
        /// A program with its arguments, or an address
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        target: Vec<String>,
    },
    /// Connect to one and say what it offers
    Test { name: String },
    /// Store the token for a server behind an address. It is asked for, or read from a pipe
    Login { name: String },
    /// Forget the token for a server. It stays valid
    Logout { name: String },
    /// Forget one. Its sessions are not touched
    Remove { name: String },
    /// Connect to this one if no other is named
    Default {
        /// None if it is missing
        name: Option<String>,
    },
}

#[derive(Subcommand)]
enum SessionsCommand {
    /// Show them, the newest first
    List {
        /// The saved server. The default one if it is missing
        #[arg(short, long)]
        server: Option<String>,
    },
    /// Give one another title
    Rename {
        /// The saved server. The default one if it is missing
        #[arg(short, long)]
        server: Option<String>,
        session: String,
        title: String,
    },
    /// Delete one on the server, for good
    Delete {
        /// The saved server. The default one if it is missing
        #[arg(short, long)]
        server: Option<String>,
        session: String,
    },
}

fn main() -> ExitCode {
    match start(Arguments::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("acp-cli: {}", acp_cli_core::text::clean(&e.to_string()));
            ExitCode::FAILURE
        }
    }
}

fn start(arguments: Arguments) -> io::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let Arguments { open, command } = arguments;
    let mut code = ExitCode::SUCCESS;
    let result = match command {
        None => runtime.block_on(interactive(open)),
        Some(Command::Demo { history, pace }) => runtime.block_on(async {
            let interface = Store::of_user()?.interface()?;
            let settings = Settings { files: std::env::current_dir().ok(), history: None, ..settings(&interface)? };
            let mut console = console(open.theme, open.inline || interface.inline)?;
            let demo = Demo { history, pace: Duration::from_millis(pace) };
            let result = console.run(demo.connect(), settings).await;
            console.close().await;
            result.map(drop)
        }),
        Some(Command::Connect(to)) => runtime.block_on(connect(to, open.theme, open.inline)),
        Some(Command::Servers { command }) => servers(command, &runtime),
        Some(Command::Sessions { command }) => runtime.block_on(async {
            match command {
                SessionsCommand::List { server } => headless::sessions(named(server, Start::Choose, None)?).await,
                SessionsCommand::Rename { server, session, title } => {
                    let agent = named(server, Start::Choose, None)?;
                    headless::change(agent, |c| c.rename(&SessionId(session), &title)).await
                }
                SessionsCommand::Delete { server, session } => {
                    let agent = named(server, Start::Choose, None)?;
                    headless::change(agent, |c| c.delete(&SessionId(session))).await
                }
            }
        }),
        Some(Command::Run { server, resume, settings, images, allow, json, log, prompt }) => {
            let start = resume.map_or(Start::New, |id| Start::Find(SessionId(id)));
            let agent = named(server, start, log)?;
            let load =
                |path: &PathBuf| Image::load(path).map_err(|e| io::Error::other(format!("{}: {e}", path.display())));
            let images = images.iter().map(load).collect::<io::Result<_>>()?;
            let job = run::Job { prompt: written(prompt)?, images, settings, allow, json };
            runtime.block_on(run::run(agent, &job)).map(|c| code = c)
        }
    };
    // A program that does not end must not keep us.
    runtime.shutdown_background();
    result.map(|()| code)
}

fn setting(text: &str) -> Result<(String, String), String> {
    let (name, value) = text.split_once('=').ok_or("write it as `setting=value`")?;
    Ok((name.trim().to_owned(), value.trim().to_owned()))
}

/// The prompt of the command line, or from a pipe.
fn written(prompt: Option<String>) -> io::Result<String> {
    let text = match prompt.filter(|p| p != "-") {
        Some(prompt) => prompt,
        None if io::stdin().is_terminal() => String::new(),
        None => {
            let mut text = String::new();
            io::stdin().read_to_string(&mut text)?;
            text
        }
    };
    if text.trim().is_empty() { Err(io::Error::other("write a prompt, or send one through a pipe")) } else { Ok(text) }
}

/// The server with this name, or the default one.
fn named(server: Option<String>, start: Start, log: Option<PathBuf>) -> io::Result<Agent> {
    let store = Store::of_user()?;
    let catalog = store.load()?;
    let name = server.or(catalog.default.clone()).ok_or_else(|| io::Error::other("name a server with -s"))?;
    agent(&store, find(&catalog, &name)?, start, log)
}

/// What the user has configured, with their prompts.
fn settings(interface: &Interface) -> io::Result<Settings> {
    let store = Store::of_user()?;
    let wrong = |e| io::Error::other(format!("{}: {e}", store.config_file().display()));
    Ok(Settings {
        files: None,
        servers: false,
        vim: interface.vim,
        keys: Keys::new(&interface.keys).map_err(wrong)?,
        history: (!interface.forget_prompts).then(|| store.history()),
    })
}

fn console(theme: Option<Mode>, inline: bool) -> io::Result<Console> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other("this needs a terminal"));
    }
    Console::open(
        theme.map(|mode| match mode {
            Mode::Dark => Background::Dark,
            Mode::Light => Background::Light,
        }),
        inline,
    )
}

#[expect(clippy::option_option, reason = "clap: the option may stand alone")]
fn beginning(resume: Option<Option<String>>) -> Start {
    match resume {
        None => Start::New,
        Some(None) => Start::Choose,
        Some(Some(id)) => Start::Find(SessionId(id)),
    }
}

/// Nothing about this server is read from the user's files or written to them.
async fn connect(to: Connect, theme: Option<Mode>, inline: bool) -> io::Result<()> {
    let credentials = login::variable(&to.address, to.token_env)?;
    let interface = Store::of_user()?.interface()?;
    let settings = settings(&interface)?;
    let agent = Agent {
        name: to.name,
        place: Place::Remote(Remote::new(to.address, credentials)),
        // A directory of this machine means nothing there.
        cwd: PathBuf::from("/"),
        start: beginning(to.resume),
        log: to.log,
    };
    let mut console = console(theme, inline || interface.inline)?;
    let result = console.run(agent.connect(), settings).await;
    console.close().await;
    result.map(drop)
}

async fn interactive(open: Open) -> io::Result<()> {
    let store = Store::of_user()?;
    let catalog = store.load()?;
    let mut next = match open.server.as_ref().or(catalog.default.as_ref()) {
        Some(name) => Some(find(&catalog, name)?.clone()),
        None => None,
    };
    let mut start = beginning(open.resume);
    let interface = store.interface()?;
    let settings = settings(&interface)?;
    let mut message = None;
    let mut console = console(open.theme, open.inline || interface.inline)?;
    let result = loop {
        let server = match next.take() {
            Some(server) => server,
            None => match console.choose(&store, found(), message.take()).await {
                Ok(Some(server)) => server,
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            },
        };
        let agent = match agent(&store, &server, start.clone(), open.log.clone()) {
            Ok(agent) => agent,
            Err(e) => {
                message = Some(e.to_string());
                continue;
            }
        };
        // A session belongs to the server it was asked for.
        start = Start::New;
        // These are hints for the list, not worth stopping for.
        let _ = store.note(&server.name, |n| n.used = Some(now()));
        let is_local = matches!(agent.place, Place::Program(_));
        let settings = Settings { files: is_local.then(|| agent.cwd.clone()), servers: true, ..settings.clone() };
        match console.run(agent.connect(), settings).await {
            Ok(outcome) => {
                let _ =
                    store.note(&server.name, |n| (n.account, n.needs_login) = (outcome.account, outcome.needs_login));
                if !outcome.servers {
                    break Ok(());
                }
            }
            Err(e) => break Err(e),
        }
    };
    console.close().await;
    result
}

fn find<'a>(catalog: &'a Catalog, name: &str) -> io::Result<&'a Server> {
    catalog.get(name).ok_or_else(|| {
        let names: Vec<_> = catalog.servers.iter().map(|(s, _)| s.name.as_str()).collect();
        let known =
            if names.is_empty() { "nothing is saved yet".into() } else { format!("saved are {}", names.join(", ")) };
        io::Error::other(format!("there is no server `{name}`; {known}"))
    })
}

fn agent(store: &Store, server: &Server, start: Start, log: Option<PathBuf>) -> io::Result<Agent> {
    let (place, cwd) = match &server.target {
        Target::Command(command) => (Place::Program(command.clone()), std::env::current_dir()?),
        Target::Url(address) => {
            let credentials = login::saved(store, &server.name, address)?;
            // A directory of this machine means nothing there.
            (Place::Remote(Remote::new(address.clone(), credentials)), PathBuf::from("/"))
        }
    };
    Ok(Agent { name: server.name.clone(), place, cwd, start, log })
}

/// Agents of this machine that speak the protocol. Only looked for, not started.
fn found() -> Vec<Server> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let places: Vec<_> = std::env::split_paths(&path).filter(|p| p.is_absolute()).collect();
    let is_there = |program: &str| places.iter().any(|p| is_program(&p.join(program)));
    let mut servers = Vec::new();
    for (name, program) in [("codex", "codex-acp"), ("claude", "claude-agent-acp")] {
        let command = if is_there(program) {
            vec![program.to_owned()]
        } else if is_there(name) && is_there("npx") {
            // The program itself does not speak the protocol, but there is an adapter for it.
            vec!["npx".into(), "-y".into(), format!("@agentclientprotocol/{program}")]
        } else {
            continue;
        };
        servers.push(Server { name: name.into(), target: Target::Command(command) });
    }
    servers
}

fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn servers(command: ServersCommand, runtime: &tokio::runtime::Runtime) -> io::Result<()> {
    let store = Store::of_user()?;
    match command {
        ServersCommand::List => {
            let catalog = store.load()?;
            for (server, notes) in &catalog.servers {
                let mark = if catalog.default.as_ref() == Some(&server.name) { "*" } else { " " };
                let account = if notes.needs_login { Some("login needed") } else { notes.account.as_deref() };
                let line = format!("{mark} {}\t{}\t{}", server.name, server.target, account.unwrap_or_default());
                println!("{}", acp_cli_core::text::reveal(line.trim_end()));
            }
            Ok(())
        }
        ServersCommand::Add { name, target } => {
            // One word is read as it would be in the interface. The shell has already taken several apart.
            let target = match target.as_slice() {
                [one] => Target::parse(one).map_err(io::Error::other)?,
                _ => Target::Command(target),
            };
            store.save(None, &Server { name, target })
        }
        ServersCommand::Test { name } => {
            let catalog = store.load()?;
            let agent = agent(&store, find(&catalog, &name)?, Start::Choose, None)?;
            runtime.block_on(headless::test(agent))
        }
        ServersCommand::Login { name } => {
            let catalog = store.load()?;
            let server = find(&catalog, &name)?;
            let Target::Url(address) = &server.target else {
                return Err(io::Error::other(format!("{name} is a program. Connect to it and use /login")));
            };
            let place = Place::Remote(Remote::new(address.clone(), login::fresh(&store, &name, address)?));
            let agent = Agent { place, ..agent(&store, server, Start::Choose, None)? };
            runtime.block_on(headless::log_in(agent))
        }
        ServersCommand::Logout { name } => {
            find(&store.load()?, &name)?;
            println!("{}", if store.log_out(&name)? { "The token is forgotten" } else { "There was no token" });
            Ok(())
        }
        ServersCommand::Remove { name } => store.remove(&name),
        ServersCommand::Default { name } => store.set_default(name.as_deref()),
    }
}
