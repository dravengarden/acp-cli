//! Terminal interface of `acp-cli`.
//!
//! [`run`] shows a connection in the terminal of the process. A host with a terminal loop of its own uses [`App`] instead: it
//! passes events in, carries out the [`Effect`]s, and draws the app into its own frame. [`View`] is the transcript alone.

mod app;
mod card;
mod composer;
mod item;
mod picker;
mod rows;
mod terminal;
mod theme;
mod view;

pub use app::{App, Effect, Options};
pub use item::Look;
pub use terminal::{Settings, run};
pub use theme::{Background, Theme, syntax};
pub use view::{Click, Content, View};
