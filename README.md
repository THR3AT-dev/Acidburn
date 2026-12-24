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

A book split into disc folders, such as `Dune/CD1` and `Dune/CD2`, is also one book. The folders must be named `CD`, `Disc`, `Disk` or `Part` plus a number and nothing else, and there must be at least two, with no other audio folders or files next to them.

## Use

```sh
acidburn list                  # your books and your place in each
acidburn set dune 10:00:00     # already 10 hours in
acidburn next dune 1h          # export the next hour
acidburn next dune 45m         # next workout: carries on from there
acidburn listened dune 40m     # only heard 40 minutes of the last chunk
acidburn undo dune             # go back to before the last chunk
acidburn clean                 # delete exported files you no longer need
```

Chunks end at a pause in the narration, up to 30 seconds earlier or later than you asked, so they don't stop mid-sentence.

## Options

| Option | Default | What it does |
|---|---|---|
| `--end exact` | `pause` | Stop exactly on time instead |
| `--split 10m` | `off` | Make several 10-minute files, for players that forget their place |
| `--rewind 10s` | `off` | Start by repeating the last few seconds of the previous chunk |
| `--speed 1.25` | `1` | Play faster or slower (0.5 to 3) |

Use them with `next` for one workout, or with `config` for every workout:

```sh
acidburn next dune 1h --speed 1.25
acidburn config --split 10m --rewind 10s
```

Workout, part and rewind lengths are listening time: a 1-hour workout at 1.25x is a 1-hour file that covers 1 hour 15 minutes of the book.

A book's title is its album tag if all of its files have the same one, otherwise its folder or file name. If two books would have the same title, `list` adds the folder they are in, such as `CD1 (Series A)`.

Any part of a title works, and so does any part of a book's path in the library, as long as it matches one book. An exact title always wins. `acidburn list --files` shows the order of a book's files.

If you move or rename a book inside the library, your place moves with it.

If a book's files change in another way, such as a file being added, your place may no longer be right. `list` then shows a warning, and `next` refuses to export that book until you confirm your place with `set`, using the same position or a corrected one. `undo` and `listened` do not confirm it, unless they take you back to the start.

Exported files are named after the title. If another book already uses that name, a number is added, so books never overwrite each other's files.

`clean` deletes the files of every chunk except the last one of each book, which you may still be listening to. Files of undone chunks go too. Your place in each book stays the same.

```sh
acidburn clean --dry-run       # only show what would be deleted
acidburn clean dune            # just one book
acidburn clean --all           # the last chunks too
```

Only files that Acidburn exported are deleted. Copies on your headphones are not touched, unless you export straight to them. If an output folder is missing, `clean` reports it and tries again next time, in case it is on a drive that is not connected. If you deleted the folder yourself, create an empty one in its place to stop the message.

Your audiobooks are never changed. Copy-protected Audible files are not supported.

See [Plan.md](Plan.md) for the design, and [handover.md](handover.md) for the current state and next steps.
