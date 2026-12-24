//! Core logic for Acidburn: everything except the user interface.
//!
//! See `handover.md` for the design. [`App`] is the entry point for user interfaces.

mod app;
mod cleaner;
mod error;
mod exporter;
mod ffmpeg;
mod headphones;
mod library;
mod options;
mod parallel;
mod pause;
mod planner;
mod probe;
mod state;
mod time;

pub use app::{App, BookStatus, Exported, Listing, MissingBook};
pub use cleaner::{CleanOptions, Cleaned, CleanedFile};
pub use error::{Error, Result};
pub use headphones::{Ejected, Headphones, Loaded};
pub use options::{Ending, ExportOptions, Speed};
pub use state::{Chunk, Settings};
pub use time::{Length, Position};

/// Version of the Acidburn core library.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
