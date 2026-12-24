//! Core logic for Acidburn: everything except the user interface.
//!
//! See `Plan.md` for the design. [`App`] is the entry point for user interfaces.

mod app;
mod error;
mod exporter;
mod ffmpeg;
mod library;
mod planner;
mod probe;
mod state;
mod time;

pub use app::{App, BookStatus, Exported, Listing};
pub use error::{Error, Result};
pub use state::{Chunk, Settings};
pub use time::{Length, Position};

/// Version of the Acidburn core library.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
