//! Core logic for Acidburn: everything except the user interface.
//!
//! See `handover.md` for the design. [`App`] is the entry point for user interfaces.

mod app;
mod cancel;
mod cleaner;
mod error;
mod exporter;
mod ffmpeg;
mod headphones;
mod library;
mod music;
mod options;
mod parallel;
mod pause;
mod planner;
mod probe;
mod state;
mod time;

pub use app::{App, BookRef, BookStatus, Exported, Listing, MissingBook};
pub use cancel::CancelToken;
pub use cleaner::{CleanOptions, Cleaned, CleanedFile};
pub use error::{DatabaseError, Error, Result};
pub use headphones::{Ejected, Headphones, Loaded, OtherFile};
pub use music::{LoadedMusic, MusicListing, Playlist};
pub use options::{Ending, ExportOptions, Speed};
pub use state::{Chunk, Settings};
pub use time::{Length, Position};

/// Version of the Acidburn core library.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
