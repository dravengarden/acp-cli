//! Terminal interface of `acp-cli`.
//!
//! [`Console`] shows servers and connections in the terminal of the process. A host with a terminal loop of its own uses
//! [`Servers`] and [`App`] instead: it passes events in, carries out the [`Intent`]s and [`Effect`]s, and draws them into its
//! own frame. [`View`] is the transcript alone.

mod ansi;
mod app;
mod card;
mod composer;
mod inline;
mod item;
mod keys;
mod patch;
mod picker;
mod rows;
mod servers;
mod terminal;
mod theme;
mod view;
mod viewer;
mod vim;

pub use app::{App, Effect, Options};
pub use item::Look;
pub use keys::Keys;
pub use servers::{Intent, Servers};
pub use terminal::{Console, Outcome, Settings};
pub use theme::{Background, Theme, syntax};
pub use view::{Click, Content, View};
