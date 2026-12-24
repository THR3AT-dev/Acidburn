<img src="assets/icon.svg" width="64" height="64" alt="">

# Acidburn

Created in [T3 Code](https://t3.codes).

Cuts audiobooks into workout-length MP3s and remembers your place in each book.
Made for headphones that play plain MP3 files and forget where you were.

## Setup

You need [Rust](https://rustup.rs) and FFmpeg:

| System | Install FFmpeg |
|---|---|
| Windows | `winget install Gyan.FFmpeg` |
| Arch / Omarchy | `sudo pacman -S ffmpeg` |
| Debian / Ubuntu | `sudo apt install ffmpeg` |
| macOS (untested) | `brew install ffmpeg` |

Then, from this folder:

```sh
cargo install --path crates/cli
acidburn config --library ~/audiobooks --output ~/workouts
```

In the library folder, each subfolder of audio files is one book, and so is each loose audio file.

## Use

```sh
acidburn list                  # your books and your place in each
acidburn set dune 10:00:00     # already 10 hours in
acidburn next dune 1h          # export the next hour
acidburn next dune 45m         # next workout: carries on from there
acidburn listened dune 40m     # only heard 40 minutes of the last chunk
acidburn undo dune             # go back to before the last chunk
```

If your player forgets its place when switched off, split workouts into shorter files:

```sh
acidburn next dune 1h --split 10m   # this workout: six 10-minute files
acidburn config --split 10m         # every workout from now on
acidburn config --split off         # back to one file
```

Any part of a title works, as long as it matches one book. `acidburn list --files` shows the order of a book's files.

Your audiobooks are never changed. Copy-protected Audible files are not supported.

See [Plan.md](Plan.md) for the design and what comes next.
