use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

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
        Command::Config { library, output } => {
            let settings = if library.is_some() || output.is_some() {
                app.configure(library.as_deref(), output.as_deref())?
            } else {
                app.settings()?
            };
            let show = |dir: Option<PathBuf>| {
                dir.map_or("not set".into(), |dir| dir.display().to_string())
            };
            println!("Library: {}", show(settings.library_dir));
            println!("Output:  {}", show(settings.output_dir));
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
        Command::Next { book, length } => {
            let show_progress = std::io::stderr().is_terminal();
            let result = app.export_next(&book, length, measuring, |done| {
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
            println!("Created {}", chunk.output_path.display());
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
            println!("You can delete {}", chunk.output_path.display());
        }
    }
    Ok(())
}
