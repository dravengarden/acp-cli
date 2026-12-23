//! `acp-cli`: a terminal client for the Agent Client Protocol.

use std::io::{self, IsTerminal};
use std::time::Duration;

use acp_cli_core::backend::Backend;
use acp_cli_core::demo::Demo;
use acp_cli_tui::{Background, Settings, run};
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(version, about)]
struct Arguments {
    /// Colors for a dark or a light background. The terminal is asked by default
    #[arg(long, global = true, value_enum)]
    theme: Option<Mode>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    Dark,
    Light,
}

#[derive(Subcommand)]
enum Command {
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

fn main() -> io::Result<()> {
    let arguments = Arguments::parse();
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other("acp-cli needs a terminal"));
    }
    let background = arguments.theme.map(|mode| match mode {
        Mode::Dark => Background::Dark,
        Mode::Light => Background::Light,
    });
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let settings = Settings { background, files: std::env::current_dir().ok() };
        let connection = match arguments.command {
            Command::Demo { history, pace } => Demo { history, pace: Duration::from_millis(pace) }.connect(),
        };
        run(connection, settings).await
    })
}
