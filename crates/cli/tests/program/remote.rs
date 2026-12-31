//! The whole program with a server behind an address.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use tempfile::TempDir;

use crate::support::{Terminal, agent, command};

struct Server {
    child: Child,
    /// The files of the server.
    files: TempDir,
    address: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A server that wants a token, and a home where it is saved as `far`.
fn server() -> (Server, TempDir) {
    let (files, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut child = Command::new(agent())
        .args(["--listen", "--token", "--keeps-prompts"])
        .current_dir(files.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut address = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut address).unwrap();
    let address = address.trim().to_owned();
    assert_eq!(command(home.path(), &["servers", "add", "far", &address]), (String::new(), true));
    (Server { child, files, address }, home)
}

fn log_in(home: &Path, token: &str) -> (String, bool) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_acp-cli"))
        .args(["servers", "login", "far"])
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{token}").unwrap();
    let output = child.wait_with_output().unwrap();
    (String::from_utf8([output.stdout, output.stderr].concat()).unwrap(), output.status.success())
}

#[test]
fn a_login_is_typed_once_and_a_lost_connection_comes_back() {
    let (server, home) = server();
    let mut t = Terminal::start_in(home.path(), &["far"], 100, 30);
    t.sees("Log in to far");
    std::thread::sleep(Duration::from_millis(500));
    t.send("bad-token\r");
    t.sees("The server refuses this token");
    std::thread::sleep(Duration::from_millis(500));
    // A terminal sends a paste like this.
    t.send("\x1b[200~good-token\n\x1b[201~");
    t.sees("••••••••••");
    t.send("\r");
    t.sees("Ask the agent");
    assert!(!t.printed(b"good-token") && !t.printed(b"bad-token"));
    t.send("lose after\r");
    t.sees("You said lose after.");
    t.until("the repetition", |s| !s.contains("queued") && !s.contains("may not have arrived"));
    assert_eq!(t.text().matches("› lose after").count(), 1, "{}", t.text());
    t.quit();

    // Now it is stored.
    let mut t = Terminal::start_in(home.path(), &["far"], 100, 30);
    t.sees("Ask the agent");
    t.quit();
    let requests = std::fs::read_to_string(server.files.path().join("requests")).unwrap();
    assert!(requests.lines().last().unwrap().ends_with("Bearer good-token"));
}

#[test]
fn a_token_can_be_managed_without_the_interface() {
    let (_server, home) = server();
    let home = home.path();
    let (text, done) = command(home, &["servers", "test", "far"]);
    assert!(!done && text.contains("wants a login"), "{text}");
    assert_eq!(log_in(home, "bad-token"), ("acp-cli: the server refuses this token\n".into(), false));
    assert_eq!(log_in(home, "good-token"), ("You are logged in\n".into(), true));
    let (text, done) = command(home, &["servers", "test", "far"]);
    assert!(done && text.contains("speaks version 2"), "{text}");
    assert!(command(home, &["servers", "logout", "far"]).0.contains("forgotten"));
    assert!(!command(home, &["servers", "test", "far"]).1);

    let config = home.join("config/acp-cli/config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("token_command = [\"echo\", \"good-token\"]\n");
    std::fs::write(&config, text).unwrap();
    assert!(command(home, &["servers", "test", "far"]).1);
    let (text, done) = log_in(home, "good-token");
    assert!(!done && text.contains("token_command"), "{text}");
}

#[test]
fn a_script_gets_its_answer_through_a_lost_connection() {
    let (_server, home) = server();
    assert!(log_in(home.path(), "good-token").1);
    for prompt in ["lose before", "lose after"] {
        let (text, done) = command(home.path(), &["run", "-s", "far", prompt]);
        assert!(done && text.trim() == format!("You said **{prompt}**."), "{text}");
    }
}

#[test]
fn a_program_can_bring_its_own_server_and_token() {
    let (server, _) = server();
    let home = tempfile::tempdir().unwrap();
    let arguments = ["connect", &server.address, "--name", "Sky", "--token-env", "SKY_TOKEN"];
    let mut t = Terminal::start_with(home.path(), &arguments, ("SKY_TOKEN", "good-token"));
    t.sees("Ask the agent");
    t.send("hello\r");
    t.sees("You said hello.");
    assert!(!t.printed(b"good-token"));
    t.quit();
    // Neither the server nor its token is saved.
    assert_eq!(command(home.path(), &["servers", "list"]), (String::new(), true));
    assert!(!home.path().join("state/acp-cli/credentials.json").exists());

    let mut t = Terminal::start_with(home.path(), &arguments, ("SKY_TOKEN", "bad-token"));
    t.sees("$SKY_TOKEN");
    assert!(!t.printed(b"bad-token"));
    let _ = t.child.kill();

    let (text, done) = command(home.path(), &arguments);
    assert!(!done && text.contains("$SKY_TOKEN should have the token"), "{text}");
    let (text, done) = command(home.path(), &["connect", "ws://example.com/acp", "--token-env", "HOME"]);
    assert!(!done && text.contains("not encrypted"), "{text}");
}
