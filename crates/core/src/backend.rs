//! The interface to a server.

use tokio::sync::mpsc;

use crate::event::{Envelope, Request};

/// Events and requests that may wait. A backend that is faster than the interface has to wait for it.
pub const QUEUE: usize = 1024;

/// A connection to one server. Dropping it ends the connection.
#[derive(Debug)]
pub struct Connection {
    pub requests: mpsc::Sender<Request>,
    pub events: mpsc::Receiver<Envelope>,
}

/// The other end of a [`Connection`].
#[derive(Debug)]
pub struct Port {
    pub requests: mpsc::Receiver<Request>,
    pub events: mpsc::Sender<Envelope>,
}

/// Something that can open a session on a server.
///
/// The backend reconnects by itself and counts connections in [`Envelope::generation`]. It ends when the connection is
/// dropped, and then stops what it started.
pub trait Backend {
    /// Start it. This must not block; progress is reported as events.
    fn connect(self) -> Connection;
}

#[must_use]
pub fn channel() -> (Connection, Port) {
    let (requests, for_port) = mpsc::channel(QUEUE);
    let (for_interface, events) = mpsc::channel(QUEUE);
    (Connection { requests, events }, Port { requests: for_port, events: for_interface })
}
