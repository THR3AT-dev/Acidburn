<img src="assets/icon.svg" width="64" height="64" alt="">

# Acidburn

Created in [T3 Code](https://t3.codes).

Cuts audiobooks into workout-length MP3s and remembers your place in each book.
Made for headphones that play plain MP3 files and forget where you were.

## Download

Get the newest version from [Releases](https://github.com/THR3AT-dev/Acidburn/releases). Then see [how to use it](#the-window).

### Windows

1. Unpack `acidburn-windows.zip` anywhere, and keep its files together. FFmpeg is included.
2. Start `acidburn-gui.exe`. It is not signed, so Windows may warn you the first time: choose **More info**, then **Run anyway**.

### Linux

1. Install FFmpeg, which Acidburn needs to read and make audio files:

   | System | Command |
   |---|---|
   | Arch / Omarchy | `sudo pacman -S ffmpeg` |
   | Debian / Ubuntu / Mint | `sudo apt install ffmpeg` |

   On others, look for `ffmpeg` in the package manager. `ffmpeg -version` shows whether it is installed.
2. Unpack the download and start the window, from the folder it is in:

   ```sh
   tar -xzf acidburn-linux.tar.gz
   ./acidburn/acidburn-gui
   ```

The command line is `acidburn` in the same folder.

## Build it yourself

You need [Rust](https://rustup.rs) and FFmpeg. On Linux, install FFmpeg [as above](#linux). On Windows, use `winget install Gyan.FFmpeg`, and on macOS (untested) `brew install ffmpeg`.

Then, from this folder:

```sh
cargo install --path crates/gui   # the window
cargo install --path crates/cli   # the command line, if you want it too
```

## The window

<img src="assets/screenshots/window.png" width="320" alt="The main window: The Art of War continues at 0:30:15 and shows when the last workout was made, with a slider for the length and the Send to Headphones button">

1. Plug in your headphones and start Acidburn. The first time, it asks for the folders below.
2. Choose a book, and a length with the slider.
3. Click **Send to Headphones**, and wait until it says that it is ready.
4. Unplug them and go. Next time, the book goes on where this workout ended.

The folders are:

- **Audiobooks:** the folder with your books.
- **Workouts:** where the files for your headphones are made.
- **Music:** a folder with your music, if you want that too. You can also add it later.
- **Headphones:** the drive they show up as when plugged in. You can also add them later.

<img src="assets/screenshots/settings.png" width="320" alt="The settings: the four folders, then the usual length, speed, repeating, splitting and ending at a pause">

**Send to Headphones** makes the next part, copies it, checks the copy and ejects the headphones. On Windows, eject them yourself.

The headphones are emptied each time, so only the new workout is on them. If they have files that Acidburn did not put there, it shows them and asks before deleting them. Hidden files and those of the system, such as `System Volume Information`, always stay.

Your place in the book only moves if the workout gets to the headphones. If you cancel, or the cable comes loose, you can simply try again.

Under your place in the book, the window shows the date and time the last workout was made, so you can tell whether you already took one today. `acidburn list` shows it too.

- **Didn't finish it?** sets your place by how much of the last workout you heard. Choose 0 minutes to go back to before it.
- **Send it again** copies the last workout once more, without moving your place.
- **Only make the file** leaves the workout in the Workouts folder. This does move your place.
- **Settings** also has the playback speed, splitting, and deleting old workouts. [Options](#options) explains them.

### Music

<img src="assets/screenshots/music.png" width="320" alt="The main window with Music chosen: three playlists, and a slider for the length">

Click **Music** to take songs instead of a book. Each folder of songs in your music folder is a playlist, and songs in no folder are one playlist together.

Songs are shuffled each time. You get enough for the length you choose, plus one more, so the music does not stop before you do. A playlist that is too short goes on once, and Acidburn tells you.

Music replaces the workout on your headphones, but your place in every book stays where it is. Songs that are not MP3s are converted for the headphones. Your own files are never changed. The command line cannot load music.

### Sharing with the command line

The window and the command line share your books, places and settings.

## The command line

```sh
acidburn config --library ~/audiobooks --output ~/workouts --length 1h
```

`--length` is your usual workout length. It is optional, and `--length off` clears it. `acidburn config` alone shows your settings.

In the library folder, each subfolder of audio files is one book, and so is each loose audio file.

A book split into disc folders, such as `Dune/CD1` and `Dune/CD2`, is also one book. The folders must be named `CD`, `Disc`, `Disk` or `Part` plus a number and nothing else, and there must be at least two with different numbers, with no other audio folders or files next to them. `Part` folders cannot be mixed with the other kinds.

### Use

```sh
acidburn next dune             # start a book: export the first workout
acidburn next                  # next workout: carries on from there
acidburn next 45m              # a shorter one this time
acidburn load                  # put the last workout on your headphones
acidburn listened 40m          # only heard 40 minutes of the last chunk
acidburn undo                  # go back to before the last chunk
acidburn list                  # your books and your place in each
acidburn clean                 # delete exported files you no longer need
```

The book you used last with `next`, `set`, `listened` or `undo` is the current one, which `list` marks. You only need to name a book to use another one:

```sh
acidburn set dracula 10:00:00  # already 10 hours in; `set` always needs the book
acidburn next dracula 1h
acidburn listened dracula 40m
acidburn undo dracula
```

If you give `next` only one thing and it reads as a length, such as `45m` or `90`, it is the length. The exception is a book with exactly that title or path: `acidburn next 1984` picks the book called "1984", and `1984m` is the length. Anything else is taken as the book.

Chunks end at a pause in the narration, up to 30 seconds earlier or later than you asked, so they don't stop mid-sentence. If there is no pause nearby, they end on time.

### Headphones

Plug in your headphones and set them up once, with the folder they show up as:

```sh
acidburn config --headphones E:\                       # Windows
acidburn config --headphones /run/media/me/HEADPHONES  # Linux
```

This writes a small hidden file to them, `.acidburn-headphones`, so that Acidburn knows them again even if the drive letter or folder changes. If you format them, set them up again.

From then on, after each `acidburn next`:

```sh
acidburn load                  # the last workout of the current book
acidburn load dune             # of another book
acidburn load --delete-others  # also delete files that Acidburn did not put there
acidburn load --no-eject       # leave them connected
```

`load` removes the workout that was on them, copies the new one, reads it back to check it, and ejects the headphones. On Windows, eject them yourself. If there are files that Acidburn did not put there, `load` lists them and changes nothing, unless you add `--delete-others`.

Use `load` for split workouts instead of dragging the files. Many simple players ignore names and tags, and play files in the order they were written, which a file manager does not promise to keep.

## Options

| Option | Default | What it does |
|---|---|---|
| `--end exact` | `pause` | Stop exactly on time instead |
| `--split 10m` | `off` | Make several 10-minute files, for players that forget their place |
| `--rewind 10s` | `off` | Start by repeating the last few seconds of the previous chunk |
| `--speed 1.25` | `1` | Play faster or slower (0.5 to 3) |

Use them with `next` for one workout, or with `config` for every workout:

```sh
acidburn next --speed 1.25
acidburn config --split 10m --rewind 10s
```

Workout (also the usual one), part and rewind lengths are listening time: a 1-hour workout at 1.25x is a 1-hour file that covers 1 hour 15 minutes of the book.

A book's title is its album tag if all of its files have the same one, otherwise its folder or file name. If two books would have the same title, `list` adds the folder they are in, such as `CD1 (Series A)`.

Any part of a title works, and so does any part of a book's path in the library, as long as it matches one book. An exact title always wins. `acidburn list --files` shows the order of a book's files.

If you move or rename a book inside the library, your place moves with it, and it stays the current book unless your place is at the start. If the current book is gone, `next` stops instead of picking another.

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

## License

[MIT](LICENSE). The Windows download also contains [FFmpeg](https://ffmpeg.org) and [LAME](https://lame.sourceforge.io), which are separate programs under the LGPL. Their source is next to each download. The recordings in `fixtures/librivox/` are in the public domain: see [SOURCES.md](fixtures/librivox/SOURCES.md).
