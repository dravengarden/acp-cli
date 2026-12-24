//! Talks to agents in version 2 of the Agent Client Protocol.
//!
//! [`Agent`] starts a program and speaks through its input and output. The protocol is in preview, and so is the part of the
//! official SDK used here, so both are pinned.

mod connection;
mod mapper;
mod question;
mod time;

pub use connection::{Agent, Start};
