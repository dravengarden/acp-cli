//! A turn with a real agent, to be read by a person. `just try-agent` runs it.

use std::time::{Duration, Instant};

use crate::support::{Terminal, command};

#[test]
#[ignore = "needs an agent that is logged in"]
fn a_real_agent_works() {
    let agent = std::env::var("ACP_CLI_AGENT").expect("ACP_CLI_AGENT is the command of the agent");
    let prompt = std::env::var("ACP_CLI_PROMPT").expect("ACP_CLI_PROMPT is what it shall do");
    let home = tempfile::tempdir().unwrap();
    assert_eq!(command(home.path(), &["servers", "add", "real", &agent]), (String::new(), true));
    let (text, good) = command(home.path(), &["servers", "test", "real"]);
    println!("{text}");
    assert!(good);

    let mut t = Terminal::start_in(home.path(), &["real"], 110, 45);
    t.sees("Ask the agent");
    t.send(&format!("{prompt}\r"));
    let start = Instant::now();
    let mut questions = 0;
    loop {
        std::thread::sleep(Duration::from_millis(700));
        let screen = t.text();
        assert!(start.elapsed() < Duration::from_mins(5), "it does not finish:\n{screen}");
        if screen.contains("or Enter to choose") {
            questions += 1;
            println!("== Question {questions}\n{screen}\n");
            t.send("1");
        } else if screen.contains("Ask the agent") && !screen.contains("Ask something") {
            break;
        }
    }
    let end = t.text();
    println!("== End\n{end}\n");
    t.quit();

    let mut t = Terminal::start_in(home.path(), &["real", "--resume"], 110, 45);
    t.sees("Sessions:");
    println!("== Sessions\n{}\n", t.text());
    t.send("\r");
    // The history, and not only an empty session.
    t.until("the history", |s| s.contains("Ask the agent") && s.contains(prompt.get(..20).unwrap_or(&prompt)));
    println!("== Resumed\n{}", t.text());
    t.quit();
}
