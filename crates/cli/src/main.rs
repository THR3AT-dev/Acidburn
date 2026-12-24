use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;

use acidburn_core::{App, Length, Position, Result};
use clap::{Parser, Subcommand};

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
        /// Split every workout into files of this length, for example 10m, or "off"
        #[arg(long)]
        split: Option<Split>,
    },
    /// Show your books and your place in each
    List {
        /// Also show each book's files, in listening order
        #[arg(long)]
        files: bool,
    },
    /// Set your place in a book
    Set {
        /// Any part of the title
        book: String,
        /// For example 10h, 10h15m or 10:15:00
        position: Position,
    },
    /// Export the next chunk and move your place to its end
    Next {
        /// Any part of the title
        book: String,
        /// Workout length, for example 45m, 1h or 1h15m
        length: Length,
        /// Split this workout into files of this length, for example 10m, or "off"
        #[arg(long)]
        split: Option<Split>,
    },
    /// Correct your place when you only heard part of the last chunk
    Listened {
        /// Any part of the title
        book: String,
        /// How much of the chunk you heard, for example 40m
        length: Length,
    },
    /// Go back to before the last chunk
    Undo {
        /// Any part of the title
        book: String,
    },
}

/// A part length, or `off`.
#[derive(Clone, Copy)]
struct Split(Option<Length>);

impl FromStr for Split {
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
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<()> {
    let mut app = App::open(std::env::var_os("ACIDBURN_DATA_DIR").map(PathBuf::from))?;
    let measuring = |title: &str| eprintln!("Measuring \"{title}\"...");
    match command {
        Command::Config {
            library,
            output,
            split,
        } => {
            let mut settings = app.settings()?;
            if library.is_some() || output.is_some() || split.is_some() {
                settings.library_dir = library.or(settings.library_dir);
                settings.output_dir = output.or(settings.output_dir);
                if let Some(Split(part_length)) = split {
                    settings.part_length = part_length;
                }
                settings = app.save_settings(settings)?;
            }
            let show = |dir: Option<PathBuf>| {
                dir.map_or("not set".into(), |dir| dir.display().to_string())
            };
            println!("Library: {}", show(settings.library_dir));
            println!("Output:  {}", show(settings.output_dir));
            match settings.part_length {
                Some(part) => println!("Split:   into files of {part}"),
                None => println!("Split:   off"),
            }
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
                if book.files_changed && book.position > Position::START {
                    println!("    WARNING: its files changed, so check that your place is right");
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
            split,
        } => {
            let part_length = match split {
                Some(Split(part_length)) => part_length,
                None => app.settings()?.part_length,
            };
            let show_progress = std::io::stderr().is_terminal();
            let result = app.export_next(&book, length, part_length, measuring, |done| {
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
                chunk.length()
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
            for file in &chunk.files {
                println!("You can delete {}", file.display());
            }
        }
    }
    Ok(())
}
