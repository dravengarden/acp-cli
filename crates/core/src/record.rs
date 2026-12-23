//! Recordings: one event per line, as JSON. They contain everything the server sent.

use std::io::{self, BufRead, Write};

use crate::event::Envelope;
use crate::state::Client;

/// # Errors
/// If the writer fails.
pub fn write(mut to: impl Write, envelope: &Envelope) -> io::Result<()> {
    serde_json::to_writer(&mut to, envelope)?;
    to.write_all(b"\n")
}

/// # Errors
/// If the reader fails or a line is not an event.
pub fn read(from: impl BufRead) -> io::Result<Vec<Envelope>> {
    from.lines().map(|line| Ok(serde_json::from_str(&line?)?)).collect()
}

/// The state after a recording.
#[must_use]
pub fn replay(events: impl IntoIterator<Item = Envelope>) -> Client {
    let mut client = Client::default();
    for event in events {
        client.apply(event);
    }
    client
}
