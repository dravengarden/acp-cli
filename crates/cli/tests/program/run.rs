//! `acp-cli run`, as a script uses it.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use crate::agent::home;
use crate::support::command;

fn start(home: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_acp-cli"));
    command.args(["run", "-s", "test"]).args(arguments).current_dir(home);
    command.env("XDG_CONFIG_HOME", home.join("config")).env("XDG_STATE_HOME", home.join("state"));
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    command
}

/// The answer, what was said besides, and the exit code.
fn read(output: Output) -> (String, String, Option<i32>) {
    (String::from_utf8(output.stdout).unwrap(), String::from_utf8(output.stderr).unwrap(), output.status.code())
}

fn run(home: &Path, arguments: &[&str]) -> (String, String, Option<i32>) {
    read(start(home, arguments).output().unwrap())
}

#[test]
fn only_the_answer_is_printed() {
    let home = home(&[]);
    let (answer, besides, code) = run(home.path(), &["hello"]);
    assert_eq!((answer.as_str(), besides.as_str(), code), ("You said **hello**.\n", "", Some(0)));

    let mut child = start(home.path(), &[]).stdin(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"from a pipe").unwrap();
    let (answer, ..) = read(child.wait_with_output().unwrap());
    assert_eq!(answer, "You said **from a pipe**.\n");
}

#[test]
fn a_permission_is_refused_unless_allowed() {
    let home = home(&[]);
    let (answer, besides, code) = run(home.path(), &["run"]);
    assert_eq!(code, Some(0));
    assert!(answer.contains("\"no\"") && besides.contains("refused: Run it?") && besides.contains("make all"));
    assert!(besides.contains("✓ Edit a.txt") && besides.contains("✗ make"), "{besides}");
    let (answer, besides, _) = run(home.path(), &["--allow", "run"]);
    assert!(answer.contains("\"yes\"") && besides.contains("allowed: Run it?"), "{answer}{besides}");
    // Nobody fills in a form.
    let (answer, ..) = run(home.path(), &["--allow", "form"]);
    assert!(answer.contains("decline"), "{answer}");
}

#[test]
fn a_session_goes_on_and_its_history_is_not_the_answer() {
    let home = home(&[]);
    let (events, ..) = run(home.path(), &["--json", "one"]);
    let events: Vec<serde_json::Value> = events.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let kinds: Vec<_> = events.iter().map(|e| e["event"]["event"].as_str().unwrap()).collect();
    assert_eq!(kinds.first(), Some(&"opened"));
    assert!(kinds.contains(&"text_appended") && kinds.last() == Some(&"activity"), "{kinds:?}");
    let id = events[0]["session"].as_str().unwrap();
    let (answer, ..) = run(home.path(), &["--resume", id, "two"]);
    assert_eq!(answer, "You said **two**.\n");
    let (events, ..) = run(home.path(), &["--resume", id, "--json", "three"]);
    assert!(!events.contains("**two**") && events.contains("**three**"), "{events}");
}

#[test]
fn a_setting_is_changed_first() {
    let home = home(&[]);
    let (_, _, code) = run(home.path(), &["--set", "model=Deep", "--set", "web=false", "hello"]);
    assert_eq!(code, Some(0));
    let (_, besides, code) = run(home.path(), &["--set", "model=huge", "hello"]);
    assert!(code == Some(1) && besides.contains("it can be fast, deep"), "{besides}");
    let (_, besides, code) = run(home.path(), &["--set", "speed=1", "hello"]);
    assert!(code == Some(1) && besides.contains("the server has model, web"), "{besides}");
}

#[test]
fn a_failure_is_an_exit_code() {
    let home = home(&[]);
    for (prompt, reason) in [("refuse", "Too busy"), ("crash", "the disk is on fire"), (" ", "write a prompt")] {
        let (answer, besides, code) = run(home.path(), &[prompt]);
        assert!(answer.is_empty() && code == Some(1) && besides.contains(reason), "{prompt}: {besides}");
    }
}

#[test]
fn an_interruption_stops_the_work() {
    let home = home(&[]);
    let log = home.path().join("log");
    let child = start(home.path(), &["--log", log.to_str().unwrap(), "wait"]).spawn().unwrap();
    let has = |text: &str| std::fs::read_to_string(&log).is_ok_and(|l| l.contains(text));
    while !has("I wait") {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
    assert_eq!(read(child.wait_with_output().unwrap()).2, Some(130));
    assert!(has("session/cancel") && has("\"cancelled\""));
}

#[test]
fn an_image_is_sent_and_a_session_changed() {
    let home = home(&[]);
    std::fs::write(home.path().join("a.bin"), b"\x89PNG\r\n\x1a\nrest").unwrap();
    let (answer, besides, code) = run(home.path(), &["--image", "a.bin", "look"]);
    assert!(answer.contains("image/png\" of 12 bytes") && code == Some(0), "{answer}{besides}");
    let (_, besides, code) = run(home.path(), &["--image", "test", "look"]);
    assert!(besides.contains("test: ") && code == Some(1), "{besides}");

    let sessions = |arguments: &[&str]| command(home.path(), &[&["sessions"], arguments].concat());
    let (list, _) = sessions(&["list", "-s", "test"]);
    let id = list.split('\t').next().unwrap().to_owned();
    assert_eq!(sessions(&["rename", "-s", "test", &id, "My title"]), (String::new(), true));
    assert!(sessions(&["list", "-s", "test"]).0.contains("My title"));
    let (text, done) = sessions(&["rename", "-s", "test", &id, "bad"]);
    assert!(!done && text.contains("The title stays") && text.contains("This title is bad"), "{text}");
    assert_eq!(sessions(&["delete", "-s", "test", &id]), (String::new(), true));
    assert!(!sessions(&["list", "-s", "test"]).0.contains(&id));
}
