use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;

use acidburn_core::{App, CleanOptions, Ending, ExportOptions, Length, Position, Result, Speed};
use clap::{Args, Parser, Subcommand, ValueEnum};

/// Cut audiobooks into workout-length MP3s and remember your place.
#[derive(Parser)]
#[command(name = "acidburn", version = acidburn_core::VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show or change your folders
    Config {
        /// Folder containing your audiobooks
        #[arg(long)]
        library: Option<PathBuf>,
        /// Folder where chunks are saved
        #[arg(long)]
        output: Option<PathBuf>,
        #[command(flatten)]
        export: ExportArgs,
    },
    /// Show your books and your place in each
    List {
        /// Also show each book's files, in listening order
        #[arg(long)]
        files: bool,
    },
    /// Set your place in a book, or confirm it after the files changed
    Set {
        /// Any part of the title or of its path in the library
        book: String,
        /// For example 10h, 10h15m or 10:15:00
        position: Position,
    },
    /// Export the next chunk and move your place to its end
    Next {
        /// Any part of the title or of its path in the library
        book: String,
        /// Workout length, for example 45m, 1h or 1h15m
        length: Length,
        #[command(flatten)]
        export: ExportArgs,
    },
    /// Correct your place when you only heard part of the last chunk
    Listened {
        /// Any part of the title or of its path in the library
        book: String,
        /// How much of the chunk you heard, for example 40m
        length: Length,
    },
    /// Go back to before the last chunk
    Undo {
        /// Any part of the title or of its path in the library
        book: String,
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
    type Err = acidburn_core::Error;

    fn from_str(text: &str) -> Result<Self> {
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
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<ExitCode> {
    let mut app = App::open(std::env::var_os("ACIDBURN_DATA_DIR").map(PathBuf::from))?;
    let measuring = |title: &str| eprintln!("Measuring \"{title}\"...");
    match command {
        Command::Config {
            library,
            output,
            export,
        } => {
            let mut settings = app.settings()?;
            if library.is_some() || output.is_some() || !export.is_empty() {
                settings.library_dir = library.or(settings.library_dir);
                settings.output_dir = output.or(settings.output_dir);
                export.apply(&mut settings.export);
                settings = app.save_settings(settings)?;
            }
            let show = |dir: Option<PathBuf>| {
                dir.map_or("not set".into(), |dir| dir.display().to_string())
            };
            println!("Library: {}", show(settings.library_dir));
            println!("Output:  {}", show(settings.output_dir));
            let toggle = |length: Option<Length>| length.map_or("off".into(), |l| l.to_string());
            let ending = match settings.export.ending {
                Ending::Pause => "at a pause within 30 seconds",
                Ending::Exact => "exactly on time",
            };
            println!("End:     {ending}");
            println!("Split:   {}", toggle(settings.export.part_length));
            println!("Rewind:  {}", toggle(settings.export.rewind));
            println!("Speed:   {}", settings.export.speed);
        }
        Command::List { files } => {
            let listing = app.list(measuring)?;
            if listing.books.is_empty() {
                println!("No books found.");
            }
            for book in &listing.books {
                println!("{}", book.title);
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
            for (title, position) in &listing.missing {
                println!(
                    "{title}\n    not in the library; place kept at {}",
                    position
                );
            }
            for problem in &listing.problems {
                eprintln!("Skipped {problem}");
            }
        }
        Command::Set { book, position } => {
            let status = app.set_position(&book, position, measuring)?;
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
            let mut options = app.settings()?.export;
            export.apply(&mut options);
            let show_progress = std::io::stderr().is_terminal();
            let result = app.export_next(&book, length, &options, measuring, |done| {
                if show_progress {
                    eprint!("\rExporting... {:3.0}%", done * 100.0);
                    let _ = std::io::stderr().flush();
                }
            });
            if show_progress {
                // Clear the progress line.
                eprint!("\r\x1b[K");
            }
            let exported = result?;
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
            let (title, position) = app.listened(&book, length)?;
            println!("{title}: now at {position}");
        }
        Command::Undo { book } => {
            let (title, chunk) = app.undo(&book)?;
            println!("{title}: back at {}", chunk.previous_position);
            println!("Run `acidburn clean` to delete files you no longer need.");
        }
        Command::Clean { book, all, dry_run } => {
            let options = CleanOptions {
                include_last: all,
                dry_run,
            };
            let cleaned = app.clean(book.as_deref(), options)?;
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
