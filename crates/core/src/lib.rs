//! Model, reducer and backend interface of `acp-cli`.
//!
//! A [`backend::Backend`] talks to a server and sends [`event::Envelope`]s. [`state::Client`] is the state they add up to, and
//! the only place that changes it. An interface draws the state and sends [`event::Request`]s back. Nothing here knows a
//! protocol or a terminal, so a host can bring its own of either. A host that shows several sessions keeps several
//! [`state::Client`]s.

pub mod backend;
pub mod credentials;
#[cfg(feature = "demo")]
pub mod demo;
pub mod event;
pub mod history;
mod image;
pub mod model;
pub mod record;
pub mod servers;
pub mod state;
pub mod text;
pub mod transcript;
