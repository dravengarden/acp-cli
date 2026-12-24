//! The interface below what is already in the terminal.

use std::time::Duration;

use crate::support::Terminal;

#[test]
fn the_conversation_goes_into_the_scrollback_once() {
    let mut t = Terminal::start(&["demo", "--inline", "--pace", "1", "--history", "150"], 100, 30);
    t.sees("Ask the agent");
    assert!(t.everything().contains("earlier entries") && !t.printed(b"\x1b[?1049h") && !t.printed(b"\x1b[?1000h"));
    t.send("修复 the greeting\r");
    t.sees("Run this command?");
    std::thread::sleep(Duration::from_millis(500));
    t.send("1");
    t.until("the end", |s| s.contains("at the edge of the window.") && !s.contains("Esc to stop"));
    let all = t.everything();
    for text in ["› 修复 the greeting", "case_24 ... ok", "$ cargo test", "Question 145", "Ask the agent"] {
        assert_eq!(all.matches(text).count(), 1, "{text:?} in\n{all}");
    }

    // The viewer has a screen of its own, and leaves nothing behind.
    let before = t.text();
    t.send("\x14");
    t.sees("other entries");
    t.send("q");
    t.until("the screen from before", |s| s == before);
    assert_eq!(all, t.everything());

    // A list makes room for itself.
    t.send("/");
    t.sees(" Commands ");
    t.send("\x03\x03");
    t.sees("Ask the agent");
    t.quit();
    let after = t.everything();
    assert!(after.trim_end().ends_with("at the edge of the window.") && !after.contains("? keys"), "{after}");
}

#[test]
fn another_size_shows_the_end_again() {
    let mut t = Terminal::start(&["demo", "--inline", "--history", "50"], 100, 40);
    t.sees("Ask the agent");
    for (columns, rows) in [(50, 20), (120, 50), (61, 13)] {
        t.resize(columns, rows);
        t.until("the new size", |s| {
            let lines: Vec<&str> = s.lines().collect();
            // What was above the interface may have become shorter since.
            (usize::from(rows) - 2..=usize::from(rows)).contains(&lines.len())
                && lines[lines.len() - 1].contains("? keys")
                && lines[lines.len() - 3] == "─".repeat(usize::from(columns))
        });
    }
    t.quit();
}

#[test]
fn it_starts_below_what_is_there() {
    let mut t = Terminal::start_shell("printf 'one\\ntwo'; exec \"$0\" demo --inline --theme dark", 80, 24);
    t.sees("Ask the agent");
    assert!(t.text().starts_with("one\ntwo\n"), "{}", t.text());
    t.send("\x07");
    t.sees("from the editor");
    t.quit();
    assert!(t.text().starts_with("one\ntwo") && !t.text().contains("? keys"), "{}", t.text());
}
