use std::path::{Path, PathBuf};

use crate::time::{Length, Position};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    InvalidTime(String),
    #[error("{0}")]
    InvalidSetting(String),
    #[error("no {0} folder is set. Run: acidburn config --library <folder> --output <folder>")]
    NotConfigured(&'static str),
    #[error("no book matches \"{0}\". Run `acidburn list` to see your books")]
    NoSuchBook(String),
    #[error("\"{query}\" matches more than one book: {}", titles.join("; "))]
    AmbiguousBook { query: String, titles: Vec<String> },
    #[error("there is no current book yet")]
    NoCurrentBook,
    #[error("your current book, \"{0}\", is not in the library, so nothing was exported")]
    CurrentBookMissing(String),
    #[error("there is no default workout length")]
    NoDefaultLength,
    #[error("\"{0}\" is finished. Use `acidburn set` to go back")]
    Finished(String),
    #[error("{position} is past the end of the book, which is {length} long")]
    PastEnd { position: Position, length: Length },
    #[error("nothing has been exported from \"{0}\" yet")]
    NoChunks(String),
    #[error("the last chunk of \"{title}\" is only {length} long")]
    LongerThanChunk { title: String, length: Length },
    #[error(
        "the files of \"{title}\" have changed, so your saved place ({position}) may now point \
         somewhere else. Nothing was exported. If it is still right, confirm it with \
         `acidburn set <book> {position}`. Otherwise set the right place the same way. Then try \
         again"
    )]
    FilesChanged { title: String, position: Position },
    #[error(
        "the position of this book changed while the chunk was being made, so your place was \
         not updated"
    )]
    PositionConflict,
    #[error("could not run {program}: {source}.\n{}", crate::ffmpeg::INSTALL_HELP)]
    FfmpegMissing {
        program: String,
        source: std::io::Error,
    },
    #[error(
        "this ffmpeg cannot create MP3 files (it was built without libmp3lame).\n{}",
        crate::ffmpeg::INSTALL_HELP
    )]
    NoMp3Encoder,
    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),
    #[error("could not read the audio in {}: {reason}", path.display())]
    Unreadable { path: PathBuf, reason: String },
    #[error("the exported file is {actual} long instead of {expected}, so it was discarded")]
    WrongLength { expected: Length, actual: Length },
    #[error("{}: this folder is missing. If it is on a drive, connect it and try again", .0.display())]
    MissingFolder(PathBuf),
    #[error("no headphones are set up yet")]
    NoHeadphones,
    #[error("the headphones were not found. Check that they are plugged in")]
    HeadphonesNotFound,
    #[error("{} is gone, so there is nothing to load. The headphones were not changed", .0.display())]
    ExportGone(PathBuf),
    #[error("this workout was exported straight to the headphones, so it is already there")]
    AlreadyOnHeadphones,
    #[error(
        "{} is already there, but it is a different file that Acidburn did not load. Move or \
         delete it first. The headphones were not changed",
        .0.display()
    )]
    NameTaken(PathBuf),
    #[error(
        "{} did not arrive intact, so the workout was removed again. Check the cable and try again",
        .0.display()
    )]
    BadCopy(PathBuf),
    #[error("the saved data was written by a newer version of Acidburn (format {0})")]
    NewerDatabase(usize),
    #[error("problem with the saved data: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl Error {
    /// Adapter for `map_err` that records which path an I/O error came from.
    pub(crate) fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Self + '_ {
        move |source| Self::Io {
            path: path.to_owned(),
            source,
        }
    }
}
