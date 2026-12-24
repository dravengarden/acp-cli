//! Terminal interface of `acp-cli`.
//!
//! [`Console`] shows servers and connections in the terminal of the process. A host with a terminal loop of its own uses
//! [`Servers`] and [`App`] instead: it passes events in, carries out the [`Intent`]s and [`Effect`]s, and draws them into its
//! own frame. [`View`] is the transcript alone.

mod app;
mod card;
mod composer;
mod item;
mod patch;
mod picker;
mod rows;
mod servers;
mod terminal;
mod theme;
mod view;

pub use app::{App, Effect, Options};
pub use item::Look;
pub use servers::{Intent, Servers};
pub use terminal::{Console, Outcome, Settings};
pub use theme::{Background, Theme, syntax};
pub use view::{Click, Content, View};
