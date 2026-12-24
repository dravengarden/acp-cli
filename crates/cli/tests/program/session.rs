//! The whole program with the scripted agent, as a user meets it.

use std::time::Duration;

use crate::support::Terminal;

#[test]
fn a_turn_from_prompt_to_answer() {
    let mut t = Terminal::start(&["demo", "--pace", "1"], 100, 40);
    t.sees("Ask the agent");
    t.send("修复 the greeting\r");
    t.sees("Run this command?");
    // Longer than the time in which a card ignores keys.
    std::thread::sleep(Duration::from_millis(500));
    t.send("1");
    t.sees("case_24");
    t.until("the end", |s| s.contains("at the edge of the window.") && !s.contains("Esc to stop"));
    let screen = t.text();
    assert!(screen.contains("greet(\"小明\")") && screen.contains("24% context"), "{screen}");
    // Everything is drawn once more. Nothing may differ from what the changes added up to.
    let frames = t.frames();
    t.send("\x0c");
    t.draws(frames + 1);
    assert_eq!(screen, t.text());
    t.quit();
}

#[test]
fn the_terminal_is_restored() {
    let mut t = Terminal::start(&["demo"], 80, 24);
    t.sees("Ask the agent");
    t.quit();
    for sequence in ["\x1b[?1049l", "\x1b[?2004l", "\x1b[?1004l", "\x1b[?1000l", "\x1b[?25h", "\x1b[<1u"] {
        assert!(t.printed(sequence.as_bytes()), "{sequence:?} is missing");
    }
}

#[test]
fn a_new_size_is_drawn_completely() {
    let mut t = Terminal::start(&["demo", "--history", "50"], 100, 40);
    t.sees("Ask the agent");
    for (columns, rows) in [(40, 20), (120, 50), (61, 13), (100, 40)] {
        t.resize(columns, rows);
        let (width, last) = (usize::from(columns), usize::from(rows));
        t.until("the new size", |s| {
            let lines: Vec<&str> = s.lines().collect();
            lines.len() == last && lines[last - 1].contains("? keys") && lines[last - 3] == "─".repeat(width)
        });
    }
    t.quit();
}

#[test]
fn a_lost_connection_comes_back() {
    let mut t = Terminal::start(&["demo", "--pace", "2"], 100, 30);
    t.sees("Ask the agent");
    t.send("/drop\r");
    t.sees("Connection lost");
    t.sees("may not have arrived");
    t.quit();
}

#[test]
fn a_draft_is_written_in_another_program() {
    let mut t = Terminal::start(&["demo"], 80, 24);
    t.sees("Ask the agent");
    t.send("draft\x07");
    t.sees("› from the editor");
    // The keyboard is ours again.
    t.send("!");
    t.sees("› from the editor!");
    t.quit();
}

#[test]
fn the_mouse_copies_through_the_terminal() {
    let mut t = Terminal::start(&["demo", "--history", "1"], 80, 24);
    t.sees("Question 0");
    // From the third column of the first row to its tenth.
    t.send("\x1b[<0;3;1M\x1b[<32;10;1M\x1b[<0;10;1m");
    t.sees("Copied 8 characters");
    assert!(t.printed(b"\x1b]52;c;UXVlc3Rpb24=\x07"));
    t.quit();
}

#[test]
fn links_are_for_the_terminal_to_open() {
    let mut t = Terminal::start(&["demo", "--history", "5"], 100, 40);
    t.sees("Ask the agent");
    assert!(t.printed(b";https://example.com/guide\x1b\\"), "{}", t.text());
    t.quit();
}
