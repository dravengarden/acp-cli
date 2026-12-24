//! The screen on which a server is chosen.

use acp_cli_core::servers::{Catalog, Notes, Server, Target, now};
use acp_cli_tui::{Background, Intent, Servers, Theme};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn server(name: &str, target: &str) -> Server {
    Server { name: name.into(), target: Target::parse(target).unwrap() }
}

fn catalog() -> Catalog {
    let notes = Notes { used: Some(now() - 120), account: Some("me@example.com".into()), needs_login: false };
    let servers =
        vec![(server("codex", "codex-acp"), notes), (server("far", "wss://example.com/acp"), Notes::default())];
    Catalog { servers, default: Some("far".into()) }
}

fn screen(catalog: Catalog, found: Vec<Server>) -> Servers {
    Servers::new(Theme::new(Background::Dark), catalog, found)
}

fn press(s: &mut Servers, code: KeyCode) -> Option<Intent> {
    s.handle(&Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

fn write(s: &mut Servers, text: &str) {
    for c in text.chars() {
        assert_eq!(press(s, KeyCode::Char(c)), None);
    }
}

fn text(s: &mut Servers) -> String {
    let mut terminal = Terminal::new(TestBackend::new(90, 16)).unwrap();
    terminal.draw(|frame| s.draw(frame)).unwrap();
    terminal.backend().to_string()
}

#[test]
fn the_list_says_what_is_known() {
    let mut s = screen(catalog(), Vec::new());
    let shown = text(&mut s);
    assert!(shown.contains("› codex  codex-acp              me@example.com · 2m ago"), "{shown}");
    assert!(shown.contains("wss://example.com/acp  default"), "{shown}");
    assert_eq!(press(&mut s, KeyCode::Enter), Some(Intent::Connect(server("codex", "codex-acp"))));
    // Letters are commands until a search starts.
    write(&mut s, "/far");
    assert!(!text(&mut s).contains("codex-acp"));
    assert_eq!(press(&mut s, KeyCode::Enter), Some(Intent::Connect(server("far", "wss://example.com/acp"))));
}

#[test]
fn servers_are_added_and_changed() {
    let mut s = screen(catalog(), Vec::new());
    write(&mut s, "anew");
    press(&mut s, KeyCode::Tab);
    write(&mut s, "npx -y 'a b");
    assert_eq!(press(&mut s, KeyCode::Enter), None);
    assert!(text(&mut s).contains("npx -y 'a b"), "it stays to be corrected");
    write(&mut s, "'");
    let new = Server { name: "new".into(), target: Target::Command(vec!["npx".into(), "-y".into(), "a b".into()]) };
    assert_eq!(press(&mut s, KeyCode::Enter), Some(Intent::Save { old: None, server: new, connect: false }));
    s.fail("The name is taken");
    assert!(text(&mut s).contains("The name is taken"));
    s.show(catalog());

    press(&mut s, KeyCode::Char('e'));
    write(&mut s, " --fast");
    let changed =
        Intent::Save { old: Some("codex".into()), server: server("codex", "codex-acp --fast"), connect: false };
    assert_eq!(press(&mut s, KeyCode::Enter), Some(changed));
}

#[test]
fn a_server_is_removed_after_a_question() {
    let mut s = screen(catalog(), Vec::new());
    press(&mut s, KeyCode::Char('x'));
    assert!(text(&mut s).contains("Remove codex?"));
    assert_eq!(press(&mut s, KeyCode::Enter), None);
    press(&mut s, KeyCode::Char('x'));
    assert_eq!(press(&mut s, KeyCode::Char('y')), Some(Intent::Remove("codex".into())));
    assert_eq!(press(&mut s, KeyCode::Char('d')), Some(Intent::Default(Some("codex".into()))));
    press(&mut s, KeyCode::Down);
    assert_eq!(press(&mut s, KeyCode::Char('d')), Some(Intent::Default(None)));
}

#[test]
fn the_first_start_offers_what_is_there() {
    let mut s = screen(Catalog::default(), vec![server("claude", "claude-agent-acp")]);
    assert!(text(&mut s).contains("Found on this machine"));
    let save = Intent::Save { old: None, server: server("claude", "claude-agent-acp"), connect: true };
    assert_eq!(press(&mut s, KeyCode::Enter), Some(save));
    let mut s = screen(Catalog::default(), Vec::new());
    press(&mut s, KeyCode::Enter);
    assert!(text(&mut s).contains("Command or address"));
}
