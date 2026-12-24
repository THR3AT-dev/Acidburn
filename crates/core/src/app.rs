//! The operations a user interface offers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use crate::exporter::Export;
use crate::ffmpeg::Tools;
use crate::library::{self, FoundBook};
use crate::options::{Ending, ExportOptions};
use crate::probe::{self, Probe};
use crate::state::{Book, BookFile, Chunk, Settings, Store};
use crate::time::{Length, Position};
use crate::{Error, Result, pause, planner};

/// How far a cut may move to reach a pause, in listening time.
const PAUSE_REACH: Length = Length::from_secs(30);

pub struct App {
    store: Store,
    tools: Tools,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookStatus {
    pub title: String,
    pub position: Position,
    pub total: Length,
    /// File names, in listening order.
    pub files: Vec<String>,
    /// The files changed since last time, so the position may be off.
    pub files_changed: bool,
    /// The book was found in a new place, and its position moved with it.
    pub moved: bool,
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
    /// Books with a saved place whose files are not in the library: title and position.
    pub missing: Vec<(String, Position)>,
    /// Things that could not be used, with the reason.
    pub problems: Vec<String>,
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
    book: Book,
    files: Vec<BookFile>,
    changed: bool,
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
            .ok_or_else(|| {
                Error::InvalidSetting(
                    "could not find your home folder; set ACIDBURN_DATA_DIR".into(),
                )
            })?;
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
        let (root, scan) = self.scan()?;
        let missing = self.missing(&scan.books)?;
        let mut listing = Listing {
            problems: scan.skipped,
            ..Listing::default()
        };
        for found in &scan.books {
            match self.sync(&root, found, &missing, &mut measuring) {
                Ok(synced) => listing.books.push(BookStatus {
                    total: synced.total(),
                    title: synced.book.title,
                    position: synced.book.position,
                    files: synced.files.into_iter().map(|file| file.path).collect(),
                    files_changed: synced.changed,
                    moved: synced.moved,
                }),
                Err(e @ Error::Unreadable { .. }) => {
                    listing.problems.push(format!("{}: {e}", found.title));
                }
                Err(e) => return Err(e),
            }
        }
        listing.missing = self
            .missing(&scan.books)?
            .into_iter()
            .map(|book| (book.title, book.position))
            .collect();
        Ok(listing)
    }

    pub fn set_position(
        &mut self,
        query: &str,
        position: Position,
        mut measuring: impl FnMut(&str),
    ) -> Result<BookStatus> {
        let (root, found, missing) = self.find(query)?;
        let synced = self.sync(&root, &found, &missing, &mut measuring)?;
        let total = synced.total();
        if position > Position::START + total {
            return Err(Error::PastEnd {
                position,
                length: total,
            });
        }
        self.store.set_position(synced.book.id, position)?;
        Ok(BookStatus {
            title: synced.book.title,
            position,
            total,
            files: synced.files.into_iter().map(|file| file.path).collect(),
            files_changed: false,
            moved: synced.moved,
        })
    }

    /// Exports enough of a book to fill `length` of listening, and moves its position to
    /// the end of that.
    /// `progress` receives the fraction done, from 0 to 1.
    pub fn export_next(
        &mut self,
        query: &str,
        length: Length,
        options: &ExportOptions,
        mut measuring: impl FnMut(&str),
        mut progress: impl FnMut(f64),
    ) -> Result<Exported> {
        options.check()?;
        let output_dir = self
            .store
            .settings()?
            .output_dir
            .ok_or(Error::NotConfigured("output"))?;
        let (root, found, missing) = self.find(query)?;
        let synced = self.sync(&root, &found, &missing, &mut measuring)?;
        let title = synced.book.title.clone();
        let position = synced.book.position;
        if synced.changed && position > Position::START {
            return Err(Error::FilesChanged { title, position });
        }

        let durations: Vec<Length> = synced.files.iter().map(|file| file.duration).collect();
        let files: Vec<PathBuf> = synced.files.iter().map(|f| root.join(&f.path)).collect();
        let speed = options.speed;
        let plan = planner::plan(&durations, position, speed.book_time(length))
            .ok_or_else(|| Error::Finished(title.clone()))?;

        // Moves a cut to a pause, but never by more than a quarter of what it ends.
        let to_pause = |cut: Position, length: Length| {
            let reach = PAUSE_REACH.min(Length::from_ms(length.as_ms() / 4));
            let reach = speed.book_time(reach);
            let end_of_book = Position::START + synced.total();
            match options.ending {
                Ending::Exact => Ok(cut),
                Ending::Pause if end_of_book.since(cut) <= reach => Ok(end_of_book),
                Ending::Pause => pause::near(&self.tools, &files, &durations, cut, reach),
            }
        };
        let mut start = position;
        if let Some(rewind) = options.rewind {
            let rewind = speed.book_time(rewind);
            start = position.back(rewind);
            if options.ending == Ending::Pause && start > Position::START {
                let reach = Length::from_ms(rewind.as_ms() / 2);
                start = pause::near(&self.tools, &files, &durations, start, reach)?;
            }
        }
        let end = to_pause(plan.end, length)?;
        let mut cuts = Vec::new();
        if let Some(part) = options.part_length {
            let ends = planner::part_ends(start, end, speed.book_time(part));
            let moved = parallel(&ends, |cut| to_pause(*cut, part));
            cuts = moved.into_iter().collect::<Result<_>>()?;
        }
        cuts.push(end);
        let mut from = start;
        let mut parts = Vec::new();
        for to in cuts {
            parts.extend(planner::plan(&durations, from, to.since(from)));
            from = to;
        }

        let number = self
            .store
            .last_chunk(synced.book.id)?
            .map_or(1, |chunk| chunk.number + 1);
        let total_time = speed.listening_time(end.since(start));
        let exported_files = Export {
            tools: &self.tools,
            title: &title,
            number,
            parts: &parts,
            files: &files,
            output_dir: &output_dir,
            speed,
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
    /// Returns the title and the new position.
    pub fn listened(&mut self, query: &str, heard: Length) -> Result<(String, Position)> {
        let book = self.find_saved(query)?;
        let chunk = self
            .store
            .last_chunk(book.id)?
            .ok_or_else(|| Error::NoChunks(book.title.clone()))?;
        let length = chunk.listening_time();
        if heard > length {
            return Err(Error::LongerThanChunk(length));
        }
        let position = (chunk.start + chunk.speed.book_time(heard)).min(chunk.end);
        self.store.set_position(book.id, position)?;
        Ok((book.title, position))
    }

    /// Goes back to before the last chunk. Its MP3 is left alone.
    pub fn undo(&mut self, query: &str) -> Result<(String, Chunk)> {
        let book = self.find_saved(query)?;
        match self.store.undo(book.id)? {
            Some(chunk) => Ok((book.title, chunk)),
            None => Err(Error::NoChunks(book.title)),
        }
    }

    fn scan(&self) -> Result<(PathBuf, library::Scan)> {
        let settings = self.store.settings()?;
        let root = settings
            .library_dir
            .ok_or(Error::NotConfigured("library"))?;
        let scan = library::scan(&root, settings.output_dir.as_deref())?;
        Ok((root, scan))
    }

    /// Returns the library folder, the matching book, and any [`Self::missing`] books.
    fn find(&self, query: &str) -> Result<(PathBuf, FoundBook, Vec<Book>)> {
        let (root, scan) = self.scan()?;
        let missing = self.missing(&scan.books)?;
        Ok((root, pick(query, scan.books, |book| &book.title)?, missing))
    }

    /// Books that were started, but whose files are no longer where they were.
    fn missing(&self, found: &[FoundBook]) -> Result<Vec<Book>> {
        let mut books = self.store.books()?;
        books.retain(|book| {
            book.position > Position::START && found.iter().all(|found| found.path != book.path)
        });
        Ok(books)
    }

    fn find_saved(&self, query: &str) -> Result<Book> {
        pick(query, self.store.books()?, |book| &book.title)
    }

    /// Brings the stored file list up to date, measuring only what changed.
    fn sync(
        &mut self,
        root: &Path,
        found: &FoundBook,
        missing: &[Book],
        measuring: &mut impl FnMut(&str),
    ) -> Result<Synced> {
        let book = self.store.book(&found.path, &found.title)?;
        let stored = self.store.files(book.id)?;
        let known: HashMap<&str, &BookFile> = stored
            .iter()
            .map(|file| (file.path.as_str(), file))
            .collect();

        let mut current = Vec::new();
        for path in &found.files {
            let absolute = root.join(path);
            let metadata = std::fs::metadata(&absolute).map_err(Error::io(&absolute))?;
            let modified_ms = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |age| age.as_millis() as i64);
            let duration = known
                .get(path.as_str())
                .filter(|k| k.size_bytes == metadata.len() && k.modified_ms == modified_ms)
                .map(|k| k.duration);
            current.push((path, metadata.len(), modified_ms, duration));
        }
        if current.len() == stored.len() && current.iter().all(|file| file.3.is_some()) {
            return self.finish_sync(book, stored, false, missing);
        }

        measuring(&found.title);
        let probes = parallel(&current, |(path, _, _, duration)| {
            probe::probe(&self.tools, &root.join(path), *duration)
        });
        let mut files: Vec<(String, Probe, (u64, i64))> = Vec::new();
        for ((path, size, modified, _), probe) in current.into_iter().zip(probes) {
            files.push((path.clone(), probe?, (size, modified)));
        }
        library::sort_files(&mut files);
        let files: Vec<BookFile> = files
            .into_iter()
            .map(|(path, probe, (size_bytes, modified_ms))| BookFile {
                path,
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
        self.store.replace_files(book.id, &files)?;
        self.finish_sync(book, files, changed, missing)
    }

    /// If this is a missing book in a new place, continues its history here.
    fn finish_sync(
        &mut self,
        mut book: Book,
        files: Vec<BookFile>,
        changed: bool,
        missing: &[Book],
    ) -> Result<Synced> {
        let mut moved = false;
        if book.position == Position::START {
            let audio = |files: &[BookFile]| -> Vec<(u64, Length)> {
                files.iter().map(|f| (f.size_bytes, f.duration)).collect()
            };
            let mut same = Vec::new();
            for old in missing {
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
                    ..book
                };
                self.store.replace_files(book.id, &files)?;
                moved = true;
            }
        }
        Ok(Synced {
            book,
            files,
            changed,
            moved,
        })
    }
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

/// Picks the item whose title equals the query, or else the only one containing it.
fn pick<T>(query: &str, items: Vec<T>, title: impl Fn(&T) -> &str) -> Result<T> {
    let wanted = query.trim().to_lowercase();
    let (mut exact, mut partial) = (Vec::new(), Vec::new());
    for item in items {
        let title = title(&item).to_lowercase();
        if title == wanted {
            exact.push(item);
        } else if !wanted.is_empty() && title.contains(&wanted) {
            partial.push(item);
        }
    }
    let mut matches = if exact.is_empty() { partial } else { exact };
    match matches.len() {
        0 => Err(Error::NoSuchBook(query.into())),
        1 => Ok(matches.remove(0)),
        _ => Err(Error::AmbiguousBook {
            query: query.into(),
            titles: matches.iter().map(|item| title(item).to_owned()).collect(),
        }),
    }
}

/// Runs `work` on every item using a few threads, keeping the order.
fn parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|scope| {
        for _ in 0..threads.min(items.len()) {
            scope.spawn(|| {
                while let Some((index, item)) = {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    items.get(index).map(|item| (index, item))
                } {
                    let result = work(item);
                    results.lock().unwrap().push((index, result));
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_books_by_part_of_the_title() {
        let books = || vec!["Dune", "Dune Messiah", "Dracula"];
        let pick = |query| pick(query, books(), |title| title);
        assert_eq!(pick("dune").unwrap(), "Dune");
        assert_eq!(pick("mess").unwrap(), "Dune Messiah");
        assert!(matches!(pick("d"), Err(Error::AmbiguousBook { .. })));
        assert!(matches!(pick("emma"), Err(Error::NoSuchBook(_))));
        assert!(matches!(pick(""), Err(Error::NoSuchBook(_))));
    }

    #[test]
    fn parallel_keeps_order() {
        let items: Vec<u32> = (0..100).collect();
        assert_eq!(parallel(&items, |n| n * 2)[..3], [0, 2, 4]);
        assert!(parallel(&[] as &[u32], |n| *n).is_empty());
    }
}
