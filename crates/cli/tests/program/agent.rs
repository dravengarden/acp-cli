//! The whole program with an agent in a process of its own.

use std::path::Path;
use std::time::Duration;

use tempfile::TempDir;

use crate::support::{Terminal, agent, command};

/// A home with the agent saved as `test`.
pub fn home(options: &[&str]) -> TempDir {
    let home = tempfile::tempdir().unwrap();
    let agent = agent();
    let mut arguments = vec!["servers", "add", "test", agent.to_str().unwrap()];
    arguments.extend(options);
    assert_eq!(command(home.path(), &arguments), (String::new(), true));
    home
}

/// Longer than the time in which a card ignores keys.
fn guard() {
    std::thread::sleep(Duration::from_millis(500));
}

fn open(home: &Path, arguments: &[&str]) -> Terminal {
    let t = Terminal::start_in(home, arguments, 100, 30);
    t.sees("Ask the agent");
    t
}

#[test]
fn a_command_is_allowed_and_the_session_resumed() {
    let home = home(&[]);
    let mut t = open(home.path(), &["test"]);
    t.send("run\r");
    t.sees("Run it?");
    assert!(t.text().contains("make all"), "{}", t.text());
    guard();
    t.send("1");
    t.sees("exit code 2");
    t.quit();

    let (list, _) = command(home.path(), &["sessions", "list", "-s", "test"]);
    let id = list.split('\t').next().unwrap().to_owned();
    let mut t = open(home.path(), &["test", "--resume", &id]);
    t.sees("exit code 2");
    t.quit();
    let mut t = Terminal::start_in(home.path(), &["test", "--resume"], 100, 30);
    t.sees("Title of session");
    t.send("\r");
    t.sees("exit code 2");
    t.quit();
    let (list, _) = command(home.path(), &["servers", "list"]);
    assert!(list.contains("me@example.com"), "{list}");
}

#[test]
fn an_agent_that_crashes_is_started_again() {
    let home = home(&[]);
    let mut t = open(home.path(), &["test"]);
    t.send("hello\r");
    t.sees("You said hello.");
    t.send("crash\r");
    t.sees("the disk is on fire");
    t.sees("may not have arrived");
    t.send("/reconnect\r");
    t.until("the session", |s| s.contains("Ask the agent") && s.contains("You said hello.") && !s.contains("on fire"));
    t.quit();
}

#[test]
fn the_first_start_leads_to_a_session() {
    let home = tempfile::tempdir().unwrap();
    let agent = agent();
    let mut t = Terminal::start_in(home.path(), &[], 100, 30);
    t.sees("Connect to");
    t.send("amine\t");
    t.sees("Add a server");
    t.send(&format!("{}\r", agent.display()));
    t.sees("Enter connect");
    t.send("\r");
    t.sees("Ask the agent");
    t.send("/servers\r");
    t.until("the list", |s| s.contains("Connect to") && s.contains("now"));
    t.send("q");
    t.quit();
    let (list, _) = command(home.path(), &["servers", "list"]);
    assert!(list.starts_with("  mine\t"), "{list}");
}

#[test]
fn a_login_runs_in_the_terminal() {
    let home = home(&["--terminal-login"]);
    let mut t = Terminal::start_in(home.path(), &["test"], 100, 30);
    t.sees("Log in to test");
    guard();
    t.send("1");
    t.sees("Ask the agent");
    assert!(t.printed(b"You are logged in now"));
    // The keyboard is ours again.
    t.send("hello\r");
    t.sees("You said hello.");
    t.quit();
}

#[test]
fn a_form_is_filled_in() {
    let home = home(&[]);
    let mut t = open(home.path(), &["test"]);
    t.send("form\r");
    t.sees("Which color?");
    guard();
    t.send("1");
    t.sees("Which sizes?");
    t.send("13");
    t.sees("How many?");
    t.send("3\r");
    t.sees("Are you sure?");
    t.send("1");
    t.sees("\"count\":3");
    t.quit();
}

#[test]
fn problems_are_named_without_the_interface() {
    let old = home(&["--v1"]);
    let (text, good) = command(old.path(), &["servers", "test", "test"]);
    assert!(!good && text.contains("does not offer version 2"), "{text}");
    let (text, good) = command(home(&[]).path(), &["servers", "test", "test"]);
    assert!(good && text.contains("logged in as me@example.com"), "{text}");
    let (text, good) = command(home(&["--login"]).path(), &["sessions", "list", "-s", "test"]);
    assert!(!good && text.contains("login"), "{text}");
    let (text, good) = command(old.path(), &["servers", "test", "other"]);
    assert!(!good && text.contains("saved are test"), "{text}");
}

#[test]
fn prompts_and_keys_are_those_of_the_user() {
    let home = home(&[]);
    let mut t = open(home.path(), &["test"]);
    t.send("hello again\r");
    t.sees("You said hello again.");
    t.quit();
    let config = home.path().join("config/acp-cli/config.toml");
    let servers = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("{servers}\n[interface]\nvim = true\nkeys.history = \"f4\"\n")).unwrap();
    let mut t = open(home.path(), &["test"]);
    t.send("\x1bOS");
    t.sees("Earlier prompts");
    t.sees("› hello again");
    t.send("\r\x1b");
    t.sees("NORMAL");
    t.send("bD\r");
    t.sees("You said hello.");
    t.quit();

    std::fs::write(&config, format!("{servers}\n[interface.keys]\nhistory = \"ctrl+c\"\n")).unwrap();
    let mut t = Terminal::start_in(home.path(), &["test"], 100, 30);
    t.sees("needed for something else");
    assert!(!t.child.wait().unwrap().success() && t.text().contains("config.toml"), "{}", t.text());
}
