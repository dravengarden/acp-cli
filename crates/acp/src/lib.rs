//! Talks to agents in version 2 of the Agent Client Protocol.
//!
//! [`Agent`] starts a program and speaks through its input and output, or it connects to a server with a WebSocket. The protocol is in preview, and so is the part of the
//! official SDK used here, so both are pinned.

mod connection;
mod mapper;
mod question;
mod remote;
mod time;

pub use connection::{Agent, Place, Start};
pub use remote::{Credentials, Remote, Token};
