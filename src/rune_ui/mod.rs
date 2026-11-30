//! Rune user interface and application host.

mod actions;
mod host;
mod logic;
mod state;
mod view;

pub use host::run;
pub use state::{on_close, on_quit, poll};
pub use view::view;

#[cfg(test)]
mod tests;
