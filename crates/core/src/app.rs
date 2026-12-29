//! The operations a user interface offers.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::cancel::CancelToken;
use crate::cleaner::{self, CleanOptions, Cleaned};
use crate::exporter::{self, Export};
use crate::ffmpeg::Tools;
use crate::headphones::{self, Ejected, Headphones, Loaded, OtherFile, Others};
use crate::library::{self, FoundBook, FoundFile};
use crate::music::{self, LoadedMusic, MusicListing};
use crate::options::ExportOptions;
use crate::parallel::parallel;
use crate::probe::{self, Probe};
use crate::state::{Album, Book, BookFile, Chunk, Settings, Store, path_text};
use crate::time::{Length, Position};
use crate::{Error, Result, pause, planner};

pub struct App {
    store: Store,
    tools: Tools,
}

/// Which book is meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookRef<'a> {
    /// The last book successfully used by [`App::export_next`], [`App::set_position`],
    /// [`App::listened`] or [`App::undo`].
    Current,
    /// [`BookStatus::id`] or [`MissingBook::id`] from the latest [`Listing`]. Do not keep it
    /// for longer: if two books turn out to be the same one, the ID of one can be used again.
    Id(i64),
    /// Any part of its title or path that no other book has. For text typed by the user.
    Named(&'a str),
}

impl<'a> From<&'a str> for BookRef<'a> {
    fn from(name: &'a str) -> Self {
        Self::Named(name)
    }
}

/// `None` is the current book.
impl<'a> From<Option<&'a str>> for BookRef<'a> {
    fn from(name: Option<&'a str>) -> Self {
        name.map_or(Self::Current, Self::Named)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookStatus {
    /// Stays the same when the book is renamed or moved.
    pub id: i64,
    /// Different from the title of every other book.
    pub title: String,
    pub position: Position,
    pub total: Length,
    /// File names, in listening order.
    pub files: Vec<String>,
    /// The files changed, so the position may be off. Stays true until the position is
    /// confirmed with [`App::set_position`], and until then nothing can be exported.
    pub files_changed: bool,
    /// The book was found in a new place, and its position moved with it.
    pub moved: bool,
    /// It is the book that [`App`] uses when none is given.
    pub is_current: bool,
    /// The last workout that was not undone, which [`App::listened`], [`App::undo`] and
    /// [`App::load`] are about.
    pub last_chunk: Option<Chunk>,
    /// When that was made, as `2026-12-29 18:05` in local time.
    pub last_chunk_time: Option<String>,
}

impl BookStatus {
    pub fn remaining(&self) -> Length {
        (Position::START + self.total).since(self.position)
    }

    pub fn is_finished(&self) -> bool {
        planner::is_finished(self.position, self.total)
    }
}

#[derive(Debug, Default)]
pub struct Listing {
    pub books: Vec<BookStatus>,
    pub missing: Vec<MissingBook>,
    /// Things that could not be used, with the reason.
    pub problems: Vec<String>,
}

/// A book with a saved place whose files are not in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingBook {
    pub id: i64,
    pub title: String,
    pub position: Position,
    pub is_current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    pub title: String,
    pub chunk: Chunk,
    pub total: Length,
}

impl Exported {
    pub fn is_end_of_book(&self) -> bool {
        self.chunk.end == Position::START + self.total
    }
}

struct Synced {
    /// Its title may not be unique: see [`App::titles`].
    book: Book,
    files: Vec<BookFile>,
    moved: bool,
}

impl Synced {
    fn total(&self) -> Length {
        self.files.iter().map(|file| file.duration).sum()
    }
}

impl App {
    /// Opens the saved data in `data_dir`, or in the usual place for this system.
    pub fn open(data_dir: Option<PathBuf>) -> Result<Self> {
        let dir = data_dir
            .or_else(|| {
                directories::ProjectDirs::from("", "", "acidburn")
                    .map(|dirs| dirs.data_dir().to_owned())
            })
            .ok_or(Error::NoHomeFolder)?;
        Ok(Self {
            store: Store::open(&dir.join("acidburn.db"))?,
            tools: Tools::locate(),
        })
    }

    pub fn settings(&self) -> Result<Settings> {
        self.store.settings()
    }

    /// Checks and saves the settings, returning them with full paths.
    pub fn save_settings(&mut self, mut settings: Settings) -> Result<Settings> {
        // Folders that stay the same are not checked: their drive may be unplugged.
        let current = self.store.settings()?;
        if settings.library_dir != current.library_dir
            && let Some(dir) = &settings.library_dir
        {
            settings.library_dir = Some(existing_dir(dir)?);
        }
        if settings.output_dir != current.output_dir
            && let Some(dir) = &settings.output_dir
        {
            std::fs::create_dir_all(dir).map_err(Error::io(dir))?;
            settings.output_dir = Some(existing_dir(dir)?);
        }
        if settings.music_dir != current.music_dir
            && let Some(dir) = &settings.music_dir
        {
            settings.music_dir = Some(existing_dir(dir)?);
        }
        if settings.music_dir.is_some()
            && [&settings.library_dir, &settings.output_dir].contains(&&settings.music_dir)
        {
            return Err(Error::InvalidSetting(
                "the music folder cannot be the library or output folder".into(),
            ));
        }
        if settings.library_dir.is_some() && settings.library_dir == settings.output_dir {
            return Err(Error::InvalidSetting(
                "the library and output folders must be different, or exported chunks would \
                 show up as books"
                    .into(),
            ));
        }
        settings.export.check()?;
        self.store.save_settings(&settings)?;
        Ok(settings)
    }

    /// Lists every book, measuring any that are new or changed.
    /// `measuring` is called with the title of each book that needs it.
    pub fn list(&mut self, mut measuring: impl FnMut(&str)) -> Result<Listing> {
        let cancel = &CancelToken::new();
        let (root, scan) = self.scan_with_tags(cancel)?;
        let gone = self.moved_away(&scan.books)?;
        let titles = self.titles(&scan.books)?;
        let mut listing = Listing {
            problems: scan.skipped,
            ..Listing::default()
        };
        let mut books = Vec::new();
        for found in &scan.books {
            let title = &titles[&found.path];
            match self.sync(&root, found, &gone, cancel, || measuring(title)) {
                Ok(synced) => books.push(synced),
                Err(e @ Error::Unreadable { .. }) => {
                    listing.problems.push(format!("{title}: {e}"));
                }
                Err(e) => return Err(e),
            }
        }
        // Following a moved book can free up a title.
        let titles = self.titles(&scan.books)?;
        // Looked up now, because following a moved book can also change its ID.
        let current = self.store.current_book()?.map(|book| book.id);
        for synced in books {
            listing.books.push(BookStatus {
                id: synced.book.id,
                total: synced.total(),
                title: titles[&synced.book.path].clone(),
                position: synced.book.position,
                files: synced.files.into_iter().map(|file| file.path).collect(),
                files_changed: synced.book.files_changed,
                moved: synced.moved,
                is_current: current == Some(synced.book.id),
                last_chunk: self.store.last_chunk(synced.book.id)?,
                last_chunk_time: self.store.last_chunk_time(synced.book.id)?,
            });
        }
        listing
            .books
            .sort_by(|a, b| library::natural_cmp(&a.title, &b.title));
        listing.missing = self
            .missing(&scan.books)?
            .into_iter()
            .map(|book| MissingBook {
                id: book.id,
                is_current: current == Some(book.id),
                position: book.position,
                title: titles.get(&book.path).cloned().unwrap_or(book.title),
            })
            .collect();
        Ok(listing)
    }

    /// The title of the book in the library that `query` matches, by the same rules as
    /// everywhere else. Does not measure the book or make it current.
    pub fn match_book(&mut self, query: &str) -> Result<String> {
        self.match_book_by(query, Matching::Any)
    }

    /// Like [`Self::match_book`], but `query` must be a book's whole title or path. For text
    /// that could mean something else, such as a number that is also in some title.
    pub fn match_book_exactly(&mut self, query: &str) -> Result<String> {
        self.match_book_by(query, Matching::Whole)
    }

    fn match_book_by(&mut self, query: &str, matching: Matching) -> Result<String> {
        let (_, scan) = self.scan_with_tags(&CancelToken::new())?;
        let mut titles = self.titles(&scan.books)?;
        let found = pick_found(query, &scan.books, &titles, matching)?;
        Ok(titles
            .remove(&found.path)
            .unwrap_or_else(|| found.title.clone()))
    }

    /// Sets the place in a book. This also confirms it, if the book's files had changed.
    pub fn set_position<'a>(
        &mut self,
        book: impl Into<BookRef<'a>>,
        position: Position,
        measuring: impl FnMut(&str),
    ) -> Result<BookStatus> {
        let (_, title, synced) = self.find(book.into(), &CancelToken::new(), measuring)?;
        let total = synced.total();
        if position > Position::START + total {
            return Err(Error::PastEnd {
                position,
                length: total,
            });
        }
        self.store.confirm_position(synced.book.id, position)?;
        Ok(BookStatus {
            id: synced.book.id,
            title,
            position,
            total,
            files: synced.files.into_iter().map(|file| file.path).collect(),
            files_changed: false,
            moved: synced.moved,
            is_current: true,
            last_chunk: self.store.last_chunk(synced.book.id)?,
            last_chunk_time: self.store.last_chunk_time(synced.book.id)?,
        })
    }

    /// Exports enough of a book to fill `length` of listening, and moves its position to
    /// the end of that. Without a `length`, it uses [`Settings::workout_length`].
    /// `progress` receives the fraction done, from 0 to 1.
    ///
    /// Until the files appear in the output folder, `cancel` stops this at any point. It then
    /// leaves no files, and the position does not move.
    pub fn export_next<'a>(
        &mut self,
        book: impl Into<BookRef<'a>>,
        length: Option<Length>,
        options: &ExportOptions,
        cancel: &CancelToken,
        measuring: impl FnMut(&str),
        mut progress: impl FnMut(f64),
    ) -> Result<Exported> {
        let book = book.into();
        options.check()?;
        let settings = self.store.settings()?;
        let output_dir = settings.output_dir.ok_or(Error::NotConfigured("output"))?;
        // Checked before `find`, which can take long.
        match book {
            BookRef::Current => drop(self.current_book()?),
            BookRef::Id(id) => drop(self.book_with_id(id)?),
            BookRef::Named(_) => {}
        }
        let length = length
            .or(settings.workout_length)
            .ok_or(Error::NoDefaultLength)?;
        let (root, title, synced) = self.find(book, cancel, measuring)?;
        let position = synced.book.position;
        if synced.book.files_changed {
            return Err(Error::FilesChanged { title, position });
        }

        let durations: Vec<Length> = synced.files.iter().map(|file| file.duration).collect();
        let files: Vec<PathBuf> = synced.files.iter().map(|f| root.join(&f.path)).collect();
        let speed = options.speed;
        let cuts = planner::cut(
            position,
            synced.total(),
            length,
            options,
            |target, range| pause::near(&self.tools, &files, &durations, target, range, cancel),
        )?
        .ok_or_else(|| Error::Finished(title.clone()))?;
        let (start, end) = (cuts.start, cuts.end());
        let parts = planner::plan_parts(&durations, &cuts)?;

        let number = self
            .store
            .last_chunk(synced.book.id)?
            .map_or(1, |chunk| chunk.number + 1);
        // Claimed before writing anything, so that no other book can write these files.
        let output_name = self
            .store
            .claim_output_name(synced.book.id, &exporter::safe_file_name(&title))?;
        let total_time = speed.listening_time(end.since(start));
        let exported_files = Export {
            tools: &self.tools,
            title: &title,
            output_name: &output_name,
            number,
            parts: &parts,
            files: &files,
            output_dir: &output_dir,
            speed,
            cancel,
        }
        .run(|done| progress((done.as_ms() as f64 / total_time.as_ms() as f64).min(1.0)))?;

        let chunk = Chunk {
            number,
            start,
            end,
            previous_position: position,
            speed,
            files: exported_files,
        };
        self.store.record_chunk(synced.book.id, &chunk)?;
        Ok(Exported {
            title,
            chunk,
            total: synced.total(),
        })
    }

    /// Records that only the first `heard` of the last chunk was heard, in listening time.
    /// Returns the title and the new position. If the book needed checking, it still does,
    /// because the chunk was made from the old files.
    pub fn listened<'a>(
        &mut self,
        book: impl Into<BookRef<'a>>,
        heard: Length,
    ) -> Result<(String, Position)> {
        let (title, book) = self.find_saved(book.into())?;
        let chunk = self
            .store
            .last_chunk(book.id)?
            .ok_or_else(|| Error::NoChunks(title.clone()))?;
        let length = chunk.listening_time();
        if heard > length {
            return Err(Error::LongerThanChunk { title, length });
        }
        let position = (chunk.start + chunk.speed.book_time(heard)).min(chunk.end);
        self.store.correct_position(book.id, position)?;
        Ok((title, position))
    }

    /// Goes back to before the last chunk. Its files are left for [`App::clean`]. If the
    /// book needed checking, it still does, unless this is the start.
    pub fn undo<'a>(&mut self, book: impl Into<BookRef<'a>>) -> Result<(String, Chunk)> {
        let (title, book) = self.find_saved(book.into())?;
        match self.store.undo(book.id)? {
            Some(chunk) => Ok((title, chunk)),
            None => Err(Error::NoChunks(title)),
        }
    }

    /// Deletes exported files that are no longer needed, of one book or of all of them: those
    /// of every chunk except each book's last one, which may still be in use. The history and
    /// the places in the books stay as they are. `None` means every book.
    ///
    /// Files that cannot be deleted do not stop the others. See [`Cleaned::failed`].
    pub fn clean(&mut self, book: Option<BookRef<'_>>, options: CleanOptions) -> Result<Cleaned> {
        let (title, book_id) = match book {
            Some(book) => {
                let (title, book) = match book {
                    BookRef::Named(query) => self.find_with_history(query)?,
                    book => self.find_saved(book)?,
                };
                (Some(title), Some(book.id))
            }
            None => (None, None),
        };
        let mut cleaned = Cleaned::default();
        self.store.clean(book_id, options.include_last, |files| {
            cleaned = cleaner::clean(files, options.dry_run);
            if options.dry_run {
                return Vec::new();
            }
            cleaned.files.iter().map(|file| file.path.clone()).collect()
        })?;
        Ok(Cleaned { title, ..cleaned })
    }

    /// The headphones that were set up, which may not be connected.
    pub fn headphones(&self) -> Result<Option<Headphones>> {
        self.store.headphones()
    }

    /// Remembers the drive with this folder as the headphones, by a small hidden file that is
    /// written there. `None` forgets them, and leaves that file.
    pub fn set_headphones(&mut self, folder: Option<&Path>) -> Result<()> {
        let Some(folder) = folder else {
            return self.store.save_headphones(None);
        };
        let folder = existing_dir(folder)?;
        let settings = self.store.settings()?;
        if folders(&settings).any(|other| other == folder) {
            return Err(Error::InvalidSetting(
                "the headphones cannot be the library, output or music folder".into(),
            ));
        }
        // Checked before `set_up` writes to the folder.
        path_text(&folder)?;
        let headphones = headphones::set_up(&folder, self.store.random_id()?)?;
        self.store.save_headphones(Some(&headphones))
    }

    /// Whether the headphones are where they were last seen. Quick enough to ask every few
    /// seconds, but only [`Self::find_headphones`] notices them in another place.
    pub fn headphones_in_place(&self) -> Result<bool> {
        let headphones = self.store.headphones()?;
        Ok(headphones.is_some_and(|headphones| headphones::are_in_place(&headphones)))
    }

    /// Looks for the headphones on every drive, and returns their folder.
    pub fn find_headphones(&mut self) -> Result<PathBuf> {
        let mut headphones = self.store.headphones()?.ok_or(Error::NoHeadphones)?;
        let folder = headphones::locate(&headphones, &headphones::drives())?;
        if folder != headphones.folder {
            headphones.folder.clone_from(&folder);
            self.store.save_headphones(Some(&headphones))?;
        }
        Ok(folder)
    }

    /// Looks for the headphones, and for files on them that Acidburn did not put there. Those of
    /// the system and hidden ones do not count. [`Self::load`] and [`Self::load_music`] only
    /// delete them if they are `approved`.
    pub fn other_files(&mut self) -> Result<Vec<OtherFile>> {
        let folder = self.find_headphones()?;
        headphones::other_files(&folder, &self.kept_folders()?)
    }

    /// Folders that are never emptied, even if they are on the headphones.
    fn kept_folders(&self) -> Result<Vec<PathBuf>> {
        let settings = self.store.settings()?;
        Ok(folders(&settings)
            .filter_map(|dir| std::fs::canonicalize(dir).ok())
            .collect())
    }

    /// Empties the headphones and puts the last chunk of a book on them. If there are other
    /// files than those in `approved`, this fails with [`Error::OtherFiles`]. `progress` receives the fraction
    /// done, from 0 to 1.
    ///
    /// Once the copying has started, `cancel` leaves the headphones without a workout.
    pub fn load<'a>(
        &mut self,
        book: impl Into<BookRef<'a>>,
        approved: &[OtherFile],
        cancel: &CancelToken,
        progress: impl FnMut(f64),
    ) -> Result<Loaded> {
        if self.store.headphones()?.is_none() {
            return Err(Error::NoHeadphones);
        }
        let (title, book) = self.find_saved(book.into())?;
        let chunk = self
            .store
            .last_chunk(book.id)?
            .ok_or_else(|| Error::NoChunks(title.clone()))?;
        let folder = self.find_headphones()?;
        let keep = &self.kept_folders()?;
        let others = Others { keep, approved };
        let (files, removed) = headphones::load(&folder, &chunk.files, others, cancel, progress)?;
        Ok(Loaded {
            title,
            folder,
            files,
            removed,
        })
    }

    /// The playlists in [`Settings::music_dir`], without measuring their songs.
    pub fn playlists(&self) -> Result<MusicListing> {
        let settings = self.store.settings()?;
        let root = settings.music_dir.as_deref();
        let root = root.ok_or(Error::NotConfigured("music"))?;
        let others: Vec<&Path> = folders(&settings).filter(|dir| *dir != root).collect();
        music::playlists(root, &others)
    }

    /// Empties the headphones and puts shuffled songs on them: enough for `length`, and one
    /// more. `approved` is explained at [`Self::load`]. No place in any book moves. `playlist` is its path.
    /// `progress` receives the fraction done, from 0 to 1.
    ///
    /// Once the copying has started, `cancel` leaves the headphones without a workout.
    pub fn load_music(
        &mut self,
        playlist: &str,
        length: Length,
        approved: &[OtherFile],
        cancel: &CancelToken,
        mut progress: impl FnMut(f64),
    ) -> Result<LoadedMusic> {
        // Before preparing something that has nowhere to go.
        let folder = self.find_headphones()?;
        let keep = &self.kept_folders()?;
        let others = Others { keep, approved };
        headphones::check_others(&folder, others)?;
        let settings = self.store.settings()?;
        let root = settings.music_dir.ok_or(Error::NotConfigured("music"))?;
        let mut playlist = self
            .playlists()?
            .playlists
            .into_iter()
            .find(|found| found.path == playlist)
            .ok_or(Error::PlaylistMissing)?;
        let seed = self.store.random_id()?;
        let seed = u64::from_str_radix(&seed[..16], 16).unwrap_or_default();
        music::shuffle(&mut playlist.songs, seed);

        let songs = playlist.songs.iter().map(|song| root.join(song)).collect();
        let filled = music::fill(songs, length, |song| {
            music::measure(&self.tools, song, cancel)
        })?;
        if filled.songs.is_empty() {
            return Err(Error::NoSongs(playlist.title));
        }
        // MP3s are not converted, so usually this takes no time at all.
        let mut converting = 0.0;
        let output_dir = settings.output_dir.as_deref();
        let converted = music::convert(&self.tools, filled.songs, output_dir, cancel, |done| {
            converting = 0.3;
            progress(done * converting);
        })?;
        let names = music::file_names(&playlist.title, converted.songs.len());
        let copying = |done| progress(converting + done * (1.0 - converting));
        let (files, removed) =
            headphones::load_as(&folder, &converted.songs, names, others, cancel, copying)
                .map_err(|e| match e {
                    Error::ExportGone(song) => Error::SongGone(song),
                    Error::AlreadyOnHeadphones => Error::InvalidSetting(
                        "this music is already on the headphones. Choose a music folder on \
                         this computer"
                            .into(),
                    ),
                    e => e,
                })?;
        Ok(LoadedMusic {
            loaded: Loaded {
                title: playlist.title,
                folder,
                files,
                removed,
            },
            length: filled.length,
            is_short: filled.length < length,
            skipped: filled.skipped,
        })
    }

    /// Makes the headphones safe to unplug after [`Self::load`] or [`Self::load_music`].
    pub fn eject(&self, loaded: &Loaded) -> Ejected {
        headphones::eject(&loaded.folder)
    }

    fn scan(&self) -> Result<(PathBuf, library::Scan)> {
        let settings = self.store.settings()?;
        let root = settings.library_dir.as_deref();
        let root = root.ok_or(Error::NotConfigured("library"))?;
        let others: Vec<&Path> = folders(&settings).filter(|dir| *dir != root).collect();
        let scan = library::scan(root, &others)?;
        Ok((root.to_owned(), scan))
    }

    /// Finds the books, titled by their tags. Reads those of new and changed files first, so
    /// that a book has the same title whether or not it has been measured.
    fn scan_with_tags(&mut self, cancel: &CancelToken) -> Result<(PathBuf, library::Scan)> {
        let (root, mut scan) = self.scan()?;
        let mut albums = self.store.albums()?;
        let mut unread = Vec::new();
        for file in scan.books.iter().flat_map(|book| &book.files) {
            // Files that cannot be read are reported when they are measured.
            let Ok((size_bytes, modified_ms)) = size_and_date(&root.join(&file.path)) else {
                continue;
            };
            let is_known = albums
                .get(&file.path)
                .is_some_and(|a| a.size_bytes == size_bytes && a.modified_ms == modified_ms);
            if !is_known {
                unread.push((file.path.clone(), size_bytes, modified_ms));
            }
        }
        let names = parallel(&unread, |(path, _, _)| {
            probe::album(&self.tools, &root.join(path), cancel)
        });
        let mut read = Vec::new();
        for ((path, size_bytes, modified_ms), name) in unread.into_iter().zip(names) {
            let name = match name {
                Ok(name) => name,
                Err(Error::Unreadable { .. }) => {
                    albums.remove(&path);
                    continue;
                }
                Err(e) => return Err(e),
            };
            let album = Album {
                size_bytes,
                modified_ms,
                name,
            };
            read.push((path, album));
        }
        if !read.is_empty() {
            self.store.save_albums(&read)?;
            albums.extend(read);
        }
        use_albums(&mut scan.books, &albums);
        Ok((root, scan))
    }

    /// A unique title for every book the user can see, by path: those in the library, and
    /// those that are gone but have a place or history.
    fn titles(&self, found: &[FoundBook]) -> Result<HashMap<String, String>> {
        let in_library: HashSet<&str> = found.iter().map(|book| book.path.as_str()).collect();
        let saved = self.store.books()?;
        let gone = saved.iter().filter(|book| {
            !in_library.contains(book.path.as_str())
                && (book.position > Position::START || book.has_chunk)
        });
        let books: Vec<(&str, &str)> = found
            .iter()
            .map(|book| (book.title.as_str(), book.path.as_str()))
            .chain(gone.map(|book| (book.title.as_str(), book.path.as_str())))
            .collect();
        Ok(titles_by_path(&books))
    }

    fn current_book(&self) -> Result<Book> {
        self.store.current_book()?.ok_or(Error::NoCurrentBook)
    }

    fn book_with_id(&self, id: i64) -> Result<Book> {
        self.store.book_with_id(id)?.ok_or(Error::UnknownBook(id))
    }

    /// Finds a book in the library and brings it up to date.
    /// Returns the library folder, the book's unique title, and the book.
    fn find(
        &mut self,
        book: BookRef<'_>,
        cancel: &CancelToken,
        mut measuring: impl FnMut(&str),
    ) -> Result<(PathBuf, String, Synced)> {
        let (root, scan) = self.scan_with_tags(cancel)?;
        let gone = self.moved_away(&scan.books)?;
        let titles = self.titles(&scan.books)?;
        let title_of = |book: Book| titles.get(&book.path).cloned().unwrap_or(book.title);
        let mut measuring = |book: &FoundBook| measuring(&titles[&book.path]);
        let found = match book {
            BookRef::Named(query) => pick_found(query, &scan.books, &titles, Matching::Any)?,
            BookRef::Current => {
                let wanted = self.current_book()?;
                self.locate(&wanted, &root, &scan.books, &gone, cancel, &mut measuring)?
                    .ok_or_else(|| Error::CurrentBookMissing(title_of(wanted)))?
            }
            BookRef::Id(id) => {
                let wanted = self.book_with_id(id)?;
                self.locate(&wanted, &root, &scan.books, &gone, cancel, &mut measuring)?
                    .ok_or_else(|| Error::BookMissing(title_of(wanted)))?
            }
        };
        let synced = self.sync(&root, found, &gone, cancel, || measuring(found))?;
        // Following a moved book can free up a title.
        let title = self.titles(&scan.books)?.remove(&found.path);
        let title = title.unwrap_or_else(|| found.title.clone());
        Ok((root, title, synced))
    }

    /// Finds a book that was used before in the library. If it was moved, this follows it.
    fn locate<'a>(
        &mut self,
        wanted: &Book,
        root: &Path,
        found: &'a [FoundBook],
        gone: &[Book],
        cancel: &CancelToken,
        measuring: &mut impl FnMut(&FoundBook),
    ) -> Result<Option<&'a FoundBook>> {
        if let Some(book) = found.iter().find(|book| book.path == wanted.path) {
            return Ok(Some(book));
        }
        if gone.iter().any(|book| book.id == wanted.id) {
            let mut wanted_sizes: Vec<u64> = self
                .store
                .files(wanted.id)?
                .iter()
                .map(|file| file.size_bytes)
                .collect();
            wanted_sizes.sort_unstable();
            for book in found {
                // Only measure books that can be the same one.
                let sizes: Result<Vec<u64>> = book
                    .files
                    .iter()
                    .map(|file| Ok(size_and_date(&root.join(&file.path))?.0))
                    .collect();
                let Ok(mut sizes) = sizes else { continue };
                sizes.sort_unstable();
                if sizes != wanted_sizes {
                    continue;
                }
                let synced = self.sync(root, book, gone, cancel, || measuring(book))?;
                if synced.book.id == wanted.id {
                    return Ok(Some(book));
                }
            }
        }
        Ok(None)
    }

    /// Books that were started, but whose files are no longer where they were.
    fn missing(&self, found: &[FoundBook]) -> Result<Vec<Book>> {
        let mut books = self.store.books()?;
        books.retain(|book| {
            book.position > Position::START && found.iter().all(|found| found.path != book.path)
        });
        Ok(books)
    }

    /// The [`Self::missing`] books that may have moved. When a folder of discs becomes one
    /// book, the discs are missing as books, but their files are still in place.
    fn moved_away(&self, found: &[FoundBook]) -> Result<Vec<Book>> {
        let in_library: HashSet<&str> = found
            .iter()
            .flat_map(|book| &book.files)
            .map(|file| file.path.as_str())
            .collect();
        let mut gone = Vec::new();
        for book in self.missing(found)? {
            let files = self.store.files(book.id)?;
            if files.iter().all(|f| !in_library.contains(f.path.as_str())) {
                gone.push(book);
            }
        }
        Ok(gone)
    }

    /// Finds a book that was used before, with its unique title. It may be missing, and so may
    /// the whole library.
    fn find_saved(&self, book: BookRef<'_>) -> Result<(String, Book)> {
        let mut saved = self.store.books()?;
        let titles = match self.scan() {
            Ok((_, mut scan)) => {
                // Without reading new tags, titles are as they were last shown.
                use_albums(&mut scan.books, &self.store.albums()?);
                self.titles(&scan.books)?
            }
            // The library is missing, or none is set.
            Err(Error::NotConfigured(_) | Error::Io { .. }) => {
                let books: Vec<_> = saved
                    .iter()
                    .map(|book| (book.title.as_str(), book.path.as_str()))
                    .collect();
                titles_by_path(&books)
            }
            Err(e) => return Err(e),
        };
        // A book that is gone and back at the start has no unique title.
        let with_title = |book: Book| {
            let title = titles.get(&book.path).unwrap_or(&book.title).clone();
            (title, book)
        };
        let query = match book {
            BookRef::Current => return Ok(with_title(self.current_book()?)),
            BookRef::Id(id) => return Ok(with_title(self.book_with_id(id)?)),
            BookRef::Named(query) => query,
        };
        saved.retain(|book| titles.contains_key(&book.path));
        pick_saved(query, &saved, &titles)
    }

    /// Like [`Self::find_saved`], but if nothing matches, also looks at books that are gone
    /// and back at the start. They are not shown anywhere, but may have undone chunks.
    fn find_with_history(&self, query: &str) -> Result<(String, Book)> {
        match self.find_saved(BookRef::Named(query)) {
            Err(Error::NoSuchBook(_)) => {}
            result => return result,
        }
        let saved = self.store.books()?;
        let books: Vec<_> = saved
            .iter()
            .map(|book| (book.title.as_str(), book.path.as_str()))
            .collect();
        let titles = titles_by_path(&books);
        pick_saved(query, &saved, &titles)
    }

    /// Brings the stored file list up to date, measuring only what changed.
    fn sync(
        &mut self,
        root: &Path,
        found: &FoundBook,
        gone: &[Book],
        cancel: &CancelToken,
        measuring: impl FnOnce(),
    ) -> Result<Synced> {
        let mut book = self.store.book(&found.path, &found.title)?;
        let stored = self.store.files(book.id)?;
        let known: HashMap<&str, &BookFile> = stored
            .iter()
            .map(|file| (file.path.as_str(), file))
            .collect();

        let mut current = Vec::new();
        for file in &found.files {
            let (size_bytes, modified_ms) = size_and_date(&root.join(&file.path))?;
            let duration = known
                .get(file.path.as_str())
                .filter(|k| k.size_bytes == size_bytes && k.modified_ms == modified_ms)
                .map(|k| k.duration);
            current.push((file, size_bytes, modified_ms, duration));
        }
        if current.len() == stored.len() && current.iter().all(|file| file.3.is_some()) {
            return self.finish_sync(book, stored, gone);
        }

        measuring();
        let probes = parallel(&current, |(file, _, _, duration)| {
            probe::probe(&self.tools, &root.join(&file.path), *duration, cancel)
        });
        let mut files: Vec<(FoundFile, Probe, (u64, i64))> = Vec::new();
        for ((file, size, modified, _), probe) in current.into_iter().zip(probes) {
            files.push((file.clone(), probe?, (size, modified)));
        }
        library::sort_files(&mut files);
        let files: Vec<BookFile> = files
            .into_iter()
            .map(|(file, probe, (size_bytes, modified_ms))| BookFile {
                path: file.path,
                size_bytes,
                modified_ms,
                duration: probe.duration,
            })
            .collect();
        // A new date alone, such as after copying, does not move the saved place.
        let layout = |files: &[BookFile]| -> Vec<(String, Length)> {
            files.iter().map(|f| (f.path.clone(), f.duration)).collect()
        };
        let changed = !stored.is_empty() && layout(&stored) != layout(&files);
        self.store.replace_files(book.id, &files, changed)?;
        if changed {
            book = self.store.book(&found.path, &found.title)?;
        }
        self.finish_sync(book, files, gone)
    }

    /// If this is a missing book in a new place, continues its history here.
    fn finish_sync(
        &mut self,
        mut book: Book,
        files: Vec<BookFile>,
        gone: &[Book],
    ) -> Result<Synced> {
        let mut moved = false;
        if book.position == Position::START {
            let audio = |files: &[BookFile]| -> Vec<(u64, Length)> {
                files.iter().map(|f| (f.size_bytes, f.duration)).collect()
            };
            let mut same = Vec::new();
            for old in gone {
                if audio(&self.store.files(old.id)?) == audio(&files) {
                    same.push(old);
                }
            }
            // With several candidates, there is no telling which place is meant.
            if let [old] = same[..]
                && self.store.move_book(old, &book)?
            {
                book = Book {
                    id: old.id,
                    position: old.position,
                    has_chunk: old.has_chunk,
                    files_changed: old.files_changed,
                    ..book
                };
                // The same audio in a new place does not move the saved place.
                self.store.replace_files(book.id, &files, false)?;
                moved = true;
            }
        }
        Ok(Synced { book, files, moved })
    }
}

/// The folders that are set.
fn folders(settings: &Settings) -> impl Iterator<Item = &Path> {
    [
        &settings.library_dir,
        &settings.output_dir,
        &settings.music_dir,
    ]
    .into_iter()
    .filter_map(|dir| dir.as_deref())
}

fn existing_dir(dir: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(dir).map_err(Error::io(dir))?;
    if !absolute.is_dir() {
        return Err(Error::InvalidSetting(format!(
            "{} is not a folder",
            absolute.display()
        )));
    }
    // Rebuilding from components drops trailing slashes, so folders compare equal.
    Ok(absolute.components().collect())
}

/// Used to notice that a file changed.
fn size_and_date(path: &Path) -> Result<(u64, i64)> {
    let metadata = std::fs::metadata(path).map_err(Error::io(path))?;
    let modified_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |age| age.as_millis() as i64);
    Ok((metadata.len(), modified_ms))
}

/// Titles books by their album tag, where all files agree on it.
fn use_albums(books: &mut [FoundBook], albums: &HashMap<String, Album>) {
    for book in books {
        let tags = book
            .files
            .iter()
            .map(|file| albums.get(&file.path)?.name.as_deref());
        if let Some(album) = library::common_album(tags) {
            book.title = album.to_owned();
        }
    }
}

/// Gives books, passed as title and path, unique titles.
fn titles_by_path(books: &[(&str, &str)]) -> HashMap<String, String> {
    books
        .iter()
        .map(|(_, path)| (*path).to_owned())
        .zip(library::unique_titles(books))
        .collect()
}

/// What a book can be found by.
struct Names<'a> {
    /// As shown to the user.
    unique: &'a str,
    /// Without what was added to make it unique.
    title: &'a str,
    path: &'a str,
}

/// Picks a book in the library. `titles` are the unique ones, by path.
fn pick_found<'a>(
    query: &str,
    books: &'a [FoundBook],
    titles: &HashMap<String, String>,
    matching: Matching,
) -> Result<&'a FoundBook> {
    let names = |book: &&'a FoundBook| Names {
        unique: &titles[&book.path],
        title: &book.title,
        path: &book.path,
    };
    pick_by(query, books.iter().collect(), names, matching)
}

/// Picks a book that was used before, and returns it with its unique title. `titles` has those
/// of all `books`, by path.
fn pick_saved(
    query: &str,
    books: &[Book],
    titles: &HashMap<String, String>,
) -> Result<(String, Book)> {
    let book = pick(query, books.iter().collect(), |book| Names {
        unique: &titles[&book.path],
        title: &book.title,
        path: &book.path,
    })?;
    Ok((titles[&book.path].clone(), book.clone()))
}

/// Picks the item whose unique title equals the query, or else the only one whose plain
/// title or path equals it, or else the only one whose title or path contains it.
fn pick<'a, T>(query: &str, items: Vec<T>, names: impl Fn(&T) -> Names<'a>) -> Result<T> {
    pick_by(query, items, names, Matching::Any)
}

/// How much of a title or path a query has to be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Matching {
    Any,
    Whole,
}

fn pick_by<'a, T>(
    query: &str,
    items: Vec<T>,
    names: impl Fn(&T) -> Names<'a>,
    matching: Matching,
) -> Result<T> {
    let wanted = query.trim().to_lowercase();
    let wanted_path = library::with_slashes(&wanted);
    let mut matches: [Vec<(String, T)>; 3] = Default::default();
    for item in items {
        let names = names(&item);
        let unique = names.unique.to_lowercase();
        let path = library::with_slashes(names.path).to_lowercase();
        let rank = if wanted.is_empty() {
            continue;
        } else if unique == wanted {
            0
        } else if names.title.trim().to_lowercase() == wanted || path == wanted_path {
            1
        } else if matching == Matching::Any
            && (unique.contains(&wanted) || path.contains(&wanted_path))
        {
            2
        } else {
            continue;
        };
        matches[rank].push((names.unique.to_owned(), item));
    }
    let mut matches = matches
        .into_iter()
        .find(|matches| !matches.is_empty())
        .unwrap_or_default();
    match matches.len() {
        0 => Err(Error::NoSuchBook(query.into())),
        1 => Ok(matches.remove(0).1),
        _ => {
            let mut titles: Vec<_> = matches.into_iter().map(|(title, _)| title).collect();
            titles.sort_by(|a, b| library::natural_cmp(a, b));
            Err(Error::AmbiguousBook {
                query: query.into(),
                titles,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Picks from books given as unique title, plain title and path. Returns the path.
    fn names_of(book: &[&'static str; 3]) -> Names<'static> {
        Names {
            unique: book[0],
            title: book[1],
            path: book[2],
        }
    }

    fn pick_path(query: &str, books: &[[&'static str; 3]]) -> Result<&'static str> {
        pick(query, books.to_vec(), names_of).map(|book| book[2])
    }

    #[test]
    fn a_database_error_is_not_taken_for_a_missing_library() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(Some(dir.path().to_owned())).unwrap();
        // No library is set, so only the saved books count.
        assert!(matches!(app.undo("dune"), Err(Error::NoSuchBook(_))));
        rusqlite::Connection::open(dir.path().join("acidburn.db"))
            .unwrap()
            .execute("INSERT INTO settings VALUES ('library_dir', x'ff')", [])
            .unwrap();
        assert!(matches!(app.undo("dune"), Err(Error::Database(_))));
    }

    /// Only Linux surely allows such a folder name.
    #[cfg(target_os = "linux")]
    #[test]
    fn refused_headphones_are_left_untouched() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(Some(dir.path().join("data"))).unwrap();
        let folder = dir.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        std::fs::create_dir(&folder).unwrap();
        let refused = app.set_headphones(Some(&folder));
        assert!(matches!(refused, Err(Error::InvalidSetting(_))));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    }

    #[test]
    fn picks_books_by_part_of_the_title() {
        let books = ["Dune", "Dune Messiah", "Dracula"].map(|title| [title; 3]);
        let pick = |query| pick_path(query, &books);
        assert_eq!(pick("dune").unwrap(), "Dune");
        assert_eq!(pick("mess").unwrap(), "Dune Messiah");
        assert!(matches!(pick("d"), Err(Error::AmbiguousBook { .. })));
        assert!(matches!(pick("emma"), Err(Error::NoSuchBook(_))));
        assert!(matches!(pick(""), Err(Error::NoSuchBook(_))));
    }

    #[test]
    fn whole_matching_ignores_parts_of_titles_and_paths() {
        let books = [
            ["Odyssey 3", "Odyssey 3", "Shelf 30/Book"],
            ["1984", "1984", "1984.mp3"],
        ];
        let whole = |query| pick_by(query, books.to_vec(), names_of, Matching::Whole);
        assert_eq!(whole("1984").unwrap()[0], "1984");
        assert_eq!(whole("shelf 30/book").unwrap()[0], "Odyssey 3");
        for part in ["3", "30", "198", "mp3", "odyssey"] {
            assert!(matches!(whole(part), Err(Error::NoSuchBook(_))), "{part}");
        }
    }

    #[test]
    fn picks_books_by_path_and_unique_title() {
        let books = [
            ["CD1 (Series A)", "CD1", "Series A/CD1"],
            ["CD1 (Series B)", "CD1", "Series B/CD1"],
            ["CD10", "CD10", "Series C/CD10"],
            ["Album", "Album", "Series C/CD1"],
        ];
        let pick = |query| pick_path(query, &books);
        assert_eq!(pick("series a").unwrap(), "Series A/CD1");
        assert_eq!(pick("CD1 (Series B)").unwrap(), "Series B/CD1");
        // The whole path, although it is also the start of another one.
        assert_eq!(pick("Series C/CD1").unwrap(), "Series C/CD1");
        let Err(Error::AmbiguousBook { titles, .. }) = pick("cd1") else {
            panic!("two books have this title");
        };
        assert_eq!(titles, ["CD1 (Series A)", "CD1 (Series B)"]);
    }
}
