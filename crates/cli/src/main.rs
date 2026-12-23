use clap::Parser;

/// Cut audiobooks into workout-length MP3s and remember your place.
#[derive(Parser)]
#[command(name = "acidburn", version = acidburn_core::VERSION)]
struct Cli {}

fn main() {
    Cli::parse();
    println!("Acidburn is set up, but has no commands yet. See --help.");
}
