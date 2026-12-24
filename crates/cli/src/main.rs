use std::error::Error as StdError;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;

use acidburn_core::{
    App, BookRef, CancelToken, CleanOptions, Ejected, Ending, Error, ExportOptions, Length,
    Position, Speed,
};
use clap::{Args, Parser, Subcommand, ValueEnum};

/// Cut audiobooks into workout-length MP3s and remember your place.
///
/// The book you used last is the current one. `acidburn next` exports its next chunk.
#[derive(Parser)]
#[command(name = "acidburn", version = acidburn_core::VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show or change your folders, usual workout length and other settings
    Config {
        /// Folder containing your audiobooks
        #[arg(long)]
        library: Option<PathBuf>,
        /// Folder where chunks are saved
        #[arg(long)]
        output: Option<PathBuf>,
        /// Workout length when `next` is given none, for example 1h, or "off"
        #[arg(long)]
        length: Option<Toggle>,
        /// Folder of your plugged-in headphones, such as E:\, for `load`. Or "off"
        #[arg(long, value_name = "FOLDER")]
        headphones: Option<PathBuf>,
        #[command(flatten)]
        export: ExportArgs,
    },
    /// Show your books and your place in each
    List {
        /// Also show each book's files, in listening order
        #[arg(long)]
        files: bool,
    },
    /// Set your place in a book, or confirm it after the files changed. Makes it the current book
    Set {
        /// Any part of the title or of its path in the library
        book: String,
        /// For example 10h, 10h15m or 10:15:00
        position: Position,
    },
    /// Export the next chunk and move your place to its end
    ///
    /// With one argument: a length such as 45m is the length, unless a book has exactly that
    /// title. Anything else is the book.
    Next {
        /// Any part of the title or of its path in the library [default: the current book]
        book: Option<String>,
        /// Workout length, for example 45m, 1h or 1h15m [default: set with `config --length`]
        length: Option<Length>,
        #[command(flatten)]
        export: ExportArgs,
    },
    /// Correct your place when you only heard part of the last chunk
    #[command(allow_missing_positional = true)]
    Listened {
        /// Any part of the title or of its path in the library [default: the current book]
        book: Option<String>,
        /// How much of the chunk you heard, for example 40m
        length: Length,
    },
    /// Go back to before the last chunk
    Undo {
        /// Any part of the title or of its path in the library [default: the current book]
        book: Option<String>,
    },
    /// Empty your headphones and put the last chunk on them
    Load {
        /// Any part of the title or of its path in the library [default: the current book]
        book: Option<String>,
        /// Also delete files that Acidburn did not put on the headphones
        #[arg(long)]
        delete_others: bool,
        /// Leave the headphones connected
        #[arg(long)]
        no_eject: bool,
    },
    /// Delete exported files, except those of each book's last chunk
    Clean {
        /// Any part of the title or of its path in the library. Leave it out for every book
        book: Option<String>,
        /// Also delete the last chunk's files
        #[arg(long)]
        all: bool,
        /// Only show what would be deleted
        #[arg(long)]
        dry_run: bool,
    },
}

/// Used by `config` for every workout, and by `next` for just one.
#[derive(Args)]
struct ExportArgs {
    /// Where files end: at a pause within 30 seconds, or exactly on time
    #[arg(long, value_enum)]
    end: Option<EndAt>,
    /// Split the workout into files of this length, for example 10m, or "off"
    #[arg(long, value_name = "LENGTH")]
    split: Option<Toggle>,
    /// Start by repeating a little of the last chunk, for example 10s, or "off"
    #[arg(long, value_name = "LENGTH")]
    rewind: Option<Toggle>,
    /// Playback speed, for example 1.25
    #[arg(long)]
    speed: Option<Speed>,
}

impl ExportArgs {
    fn is_empty(&self) -> bool {
        self.end.is_none() && self.split.is_none() && self.rewind.is_none() && self.speed.is_none()
    }

    fn apply(&self, options: &mut ExportOptions) {
        if let Some(end) = self.end {
            options.ending = match end {
                EndAt::Pause => Ending::Pause,
                EndAt::Exact => Ending::Exact,
            };
        }
        if let Some(Toggle(length)) = self.split {
            options.part_length = length;
        }
        if let Some(Toggle(length)) = self.rewind {
            options.rewind = length;
        }
        if let Some(speed) = self.speed {
            options.speed = speed;
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum EndAt {
    Pause,
    Exact,
}

/// A length, or `off`.
#[derive(Clone, Copy)]
struct Toggle(Option<Length>);

impl FromStr for Toggle {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        if text.eq_ignore_ascii_case("off") {
            return Ok(Self(None));
        }
        text.parse().map(|length| Self(Some(length)))
    }
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Error: {e}{}", advice(&*e));
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<ExitCode, Box<dyn StdError>> {
    let mut app = App::open(std::env::var_os("ACIDBURN_DATA_DIR").map(PathBuf::from))?;
    let measuring = |title: &str| eprintln!("Measuring \"{title}\"...");
    match command {
        Command::Config {
            library,
            output,
            length,
            headphones,
            export,
        } => {
            let mut settings = app.settings()?;
            if library.is_some() || output.is_some() || length.is_some() || !export.is_empty() {
                settings.library_dir = library.or(settings.library_dir);
                settings.output_dir = output.or(settings.output_dir);
                if let Some(Toggle(length)) = length {
                    settings.workout_length = length;
                }
                export.apply(&mut settings.export);
                settings = app.save_settings(settings)?;
            }
            if let Some(folder) = headphones {
                let is_off = folder.as_os_str().eq_ignore_ascii_case("off");
                app.set_headphones((!is_off).then_some(folder.as_path()))?;
            }
            let show = |dir: Option<PathBuf>| {
                dir.map_or("not set".into(), |dir| dir.display().to_string())
            };
            println!("Library: {}", show(settings.library_dir));
            println!("Output:  {}", show(settings.output_dir));
            let length = settings.workout_length;
            println!(
                "Length:  {}",
                length.map_or("not set".into(), |l| l.to_string())
            );
            let toggle = |length: Option<Length>| length.map_or("off".into(), |l| l.to_string());
            let ending = match settings.export.ending {
                Ending::Pause => "at a pause within 30 seconds",
                Ending::Exact => "exactly on time",
            };
            println!("End:     {ending}");
            println!("Split:   {}", toggle(settings.export.part_length));
            println!("Rewind:  {}", toggle(settings.export.rewind));
            println!("Speed:   {}", settings.export.speed);
            println!("Headphones: {}", show(app.headphones()?.map(|h| h.folder)));
        }
        Command::List { files } => {
            let listing = app.list(measuring)?;
            if listing.books.is_empty() {
                println!("No books found.");
            }
            for book in &listing.books {
                println!("{}{}", book.title, current_mark(book.is_current));
                if book.is_finished() {
                    println!("    finished ({})", book.total);
                } else {
                    println!(
                        "    at {} of {}, {} left",
                        book.position,
                        book.total,
                        book.remaining()
                    );
                }
                if book.moved {
                    println!("    found in a new place, so your position moved with it");
                }
                if book.files_changed {
                    println!(
                        "    WARNING: its files changed, so your place may be wrong. \
                         Confirm or correct it with `acidburn set`"
                    );
                }
                if files {
                    for (number, file) in book.files.iter().enumerate() {
                        println!("    {:>3}. {file}", number + 1);
                    }
                }
            }
            for book in &listing.missing {
                println!("{}{}", book.title, current_mark(book.is_current));
                println!("    not in the library; place kept at {}", book.position);
            }
            for problem in &listing.problems {
                eprintln!("Skipped {problem}");
            }
        }
        Command::Set { book, position } => {
            let status = app.set_position(book.as_str(), position, measuring)?;
            println!(
                "{}: now at {} of {}",
                status.title, status.position, status.total
            );
        }
        Command::Next {
            book,
            length,
            export,
        } => {
            let (book, length) = match (book, length) {
                (Some(text), None) => book_or_length(&mut app, text)?,
                both => both,
            };
            let mut options = app.settings()?.export;
            export.apply(&mut options);
            // Ctrl+C ends the whole program, so there is nothing to cancel.
            let cancel = CancelToken::new();
            let result = with_progress("Exporting", |progress| {
                let book = book.as_deref();
                app.export_next(book, length, &options, &cancel, measuring, progress)
            });
            let exported = result.map_err(|e| match e {
                Error::NoDefaultLength => {
                    let typed = if book.is_some() { "<book> " } else { "" };
                    format!(
                        "{e}. Type one, as in `acidburn next {typed}45m`, or save one with \
                         `acidburn config --length 45m`"
                    )
                    .into()
                }
                e => name_a_book(e, "next <book> <length>"),
            })?;
            let chunk = &exported.chunk;
            for file in &chunk.files {
                println!("Created {}", file.display());
            }
            println!(
                "{}: {} to {} ({})",
                exported.title,
                chunk.start,
                chunk.end,
                chunk.listening_time()
            );
            if exported.is_end_of_book() {
                println!("That is the end of the book.");
            }
        }
        Command::Listened { book, length } => {
            let (title, position) = app
                .listened(book.as_deref(), length)
                .map_err(|e| name_a_book(e, "listened <book> <length>"))?;
            println!("{title}: now at {position}");
        }
        Command::Undo { book } => {
            let (title, chunk) = app
                .undo(book.as_deref())
                .map_err(|e| name_a_book(e, "undo <book>"))?;
            println!("{title}: back at {}", chunk.previous_position);
            println!("Run `acidburn clean` to delete files you no longer need.");
        }
        Command::Load {
            book,
            delete_others,
            no_eject,
        } => {
            let cancel = CancelToken::new();
            let result = with_progress("Loading", |progress| {
                let approved = match delete_others {
                    true => app.other_files()?,
                    false => Vec::new(),
                };
                app.load(book.as_deref(), &approved, &cancel, progress)
            });
            let loaded = result.map_err(|e| -> Box<dyn StdError> {
                match e {
                    Error::NoHeadphones => {
                        format!("{e}. Plug them in and run `acidburn config --headphones <folder>`")
                            .into()
                    }
                    Error::HeadphonesNotFound => format!(
                        "{e}. If they were formatted, set them up again with `acidburn config \
                         --headphones <folder>`"
                    )
                    .into(),
                    Error::OtherFiles(_) => format!(
                        "{e}. Move them somewhere else, or delete them with `acidburn load \
                         --delete-others`"
                    )
                    .into(),
                    Error::NoChunks(_) => {
                        format!("{e}. Export a workout first with `acidburn next`").into()
                    }
                    Error::ExportGone(_) => format!(
                        "{e}. To make the workout again, run `acidburn undo` and then \
                         `acidburn next`"
                    )
                    .into(),
                    e => name_a_book(e, "load <book>"),
                }
            })?;
            if loaded.removed > 0 {
                let files = if loaded.removed == 1 { "file" } else { "files" };
                println!("Removed {} old {files}", loaded.removed);
            }
            for file in &loaded.files {
                println!("Loaded {}", file.display());
            }
            let ejected = match no_eject {
                true => Ejected::Unsupported,
                false => app.eject(&loaded),
            };
            match ejected {
                Ejected::Yes => println!("{}: ready. You can unplug them now.", loaded.title),
                Ejected::Unsupported => {
                    println!(
                        "{}: ready. Eject them before you unplug them.",
                        loaded.title
                    );
                }
                Ejected::Failed(reason) => {
                    println!(
                        "{}: ready. Eject them before you unplug them.",
                        loaded.title
                    );
                    eprintln!("Could not eject them: {reason}");
                }
            }
        }
        Command::Clean { book, all, dry_run } => {
            let options = CleanOptions {
                include_last: all,
                dry_run,
            };
            let cleaned = app.clean(book.as_deref().map(BookRef::Named), options)?;
            let (deleted, freed) = if dry_run {
                ("Would delete", "would free")
            } else {
                ("Deleted", "freed")
            };
            for file in &cleaned.files {
                println!("{deleted} {}", file.path.display());
            }
            let prefix = cleaned.title.as_ref().map(|title| format!("{title}: "));
            let prefix = prefix.unwrap_or_default();
            let count = cleaned.files.len();
            if count > 0 {
                let files = if count == 1 { "file" } else { "files" };
                let space = size(cleaned.total_bytes());
                println!("{prefix}{count} {files}, {freed} {space}");
            } else if cleaned.failed.is_empty() {
                println!("{prefix}nothing to delete");
            }
            for problem in &cleaned.failed {
                eprintln!("Could not clean {problem}");
            }
            if !cleaned.failed.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Shows how far `work` is, if someone is looking.
fn with_progress<T>(what: &str, work: impl FnOnce(&mut dyn FnMut(f64)) -> T) -> T {
    let show_progress = std::io::stderr().is_terminal();
    let result = work(&mut |done| {
        if show_progress {
            eprint!("\r{what}... {:3.0}%", done * 100.0);
            let _ = std::io::stderr().flush();
        }
    });
    if show_progress {
        // Clear the progress line.
        eprint!("\r\x1b[K");
    }
    result
}

/// Reads the only argument of `next`. Text that reads as a length is one, unless it is the
/// whole title of a book: "3" must not pick a book that merely has a 3 in its name.
fn book_or_length(
    app: &mut App,
    text: String,
) -> Result<(Option<String>, Option<Length>), Box<dyn StdError>> {
    let length = text.parse::<Length>().ok();
    let matched = match length {
        Some(_) => app.match_book_exactly(&text),
        None => app.match_book(&text),
    };
    match (matched, length) {
        (Ok(_), _) => Ok((Some(text), None)),
        (Err(Error::NoSuchBook(_)), Some(length)) => Ok((None, Some(length))),
        (Err(Error::NoSuchBook(_)), None) => Err(format!(
            "\"{text}\" is not one of your books, and not a length I understand. Run \
             `acidburn list` to see your books, or try a length like 45m, 1h or 1h15m"
        )
        .into()),
        (Err(e), _) => Err(e.into()),
    }
}

/// What to type after an error that any command can have. The errors that need to know the
/// command are dealt with where it runs.
fn advice(error: &(dyn StdError + 'static)) -> String {
    match error.downcast_ref() {
        Some(Error::NoHomeFolder) => {
            ". Set ACIDBURN_DATA_DIR to a folder for the saved data".into()
        }
        Some(Error::NotConfigured(_)) => {
            ". Run `acidburn config --library <folder> --output <folder>`".into()
        }
        Some(Error::NoSuchBook(_)) => ". Run `acidburn list` to see your books".into(),
        Some(Error::Finished(_)) => ". Use `acidburn set` to go back".into(),
        Some(Error::FilesChanged { position, .. }) => format!(
            ". If it is still right, confirm it with `acidburn set <book> {position}`. Otherwise \
             set the right place the same way. Then try again"
        ),
        _ => String::new(),
    }
}

/// Says what to type if there is no current book, or it cannot be used.
fn name_a_book(error: Error, usage: &str) -> Box<dyn StdError> {
    match error {
        Error::NoCurrentBook => {
            format!("{error}. Say which book you mean: `acidburn {usage}`").into()
        }
        Error::CurrentBookMissing(_) => {
            format!("{error}. Put it back, or name another book: `acidburn {usage}`").into()
        }
        error => error.into(),
    }
}

fn current_mark(is_current: bool) -> &'static str {
    if is_current { "  [current]" } else { "" }
}

fn size(bytes: u64) -> String {
    let bytes = bytes as f64;
    if bytes >= 1e9 {
        format!("{:.1} GB", bytes / 1e9)
    } else if bytes >= 1e6 {
        format!("{:.1} MB", bytes / 1e6)
    } else {
        format!("{:.0} KB", (bytes / 1e3).ceil())
    }
}
