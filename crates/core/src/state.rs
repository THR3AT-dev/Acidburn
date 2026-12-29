//! Saved settings, positions and history, in SQLite.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::{Assign, FromSql, FromSqlResult, ToSql, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use crate::headphones::Headphones;
use crate::options::{Ending, ExportOptions, Speed};
use crate::time::{Length, Position};
use crate::{Error, Result, exporter};

/// Each entry upgrades the database by one version. Never edit one that was released.
const MIGRATIONS: [&str; 6] = [
    // 1: first version
    "
CREATE TABLE settings (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE books (
  id          INTEGER PRIMARY KEY,
  title       TEXT NOT NULL,
  path        TEXT NOT NULL UNIQUE,
  position_ms INTEGER NOT NULL DEFAULT 0 CHECK (position_ms >= 0),
  updated_at  TEXT NOT NULL
);
CREATE TABLE book_files (
  book_id     INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
  sort_order  INTEGER NOT NULL,
  path        TEXT NOT NULL,
  size_bytes  INTEGER NOT NULL,
  modified_ms INTEGER NOT NULL,
  duration_ms INTEGER NOT NULL,
  PRIMARY KEY (book_id, sort_order)
);
CREATE TABLE chunks (
  id                   INTEGER PRIMARY KEY,
  book_id              INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
  number               INTEGER NOT NULL,
  start_ms             INTEGER NOT NULL,
  end_ms               INTEGER NOT NULL CHECK (end_ms > start_ms),
  previous_position_ms INTEGER NOT NULL,
  output_path          TEXT NOT NULL,
  created_at           TEXT NOT NULL,
  undone_at            TEXT
);
",
    // 2: a chunk can be split into several files
    "
CREATE TABLE chunk_files (
  chunk_id INTEGER NOT NULL REFERENCES chunks(id) ON DELETE CASCADE,
  part     INTEGER NOT NULL,
  path     TEXT NOT NULL,
  PRIMARY KEY (chunk_id, part)
);
INSERT INTO chunk_files (chunk_id, part, path) SELECT id, 1, output_path FROM chunks;
ALTER TABLE chunks DROP COLUMN output_path;
",
    // 3: chunks can play faster or slower than the book
    "
ALTER TABLE chunks ADD COLUMN speed_percent INTEGER NOT NULL DEFAULT 100
  CHECK (speed_percent > 0);
",
    // 4: titles from album tags, and output names that belong to one book
    "
CREATE TABLE albums (
  path        TEXT PRIMARY KEY,
  size_bytes  INTEGER NOT NULL,
  modified_ms INTEGER NOT NULL,
  album       TEXT
);
CREATE TABLE output_names (
  name    TEXT PRIMARY KEY,
  book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE
);
",
    // 5: remembers that a book's files changed until its place is confirmed
    "
ALTER TABLE books ADD COLUMN files_changed INTEGER NOT NULL DEFAULT 0
  CHECK (files_changed IN (0, 1));
",
    // 6: remembers which exported files were deleted
    "
ALTER TABLE chunk_files ADD COLUMN deleted_at TEXT;
",
];

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%SZ', 'now')";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub library_dir: Option<PathBuf>,
    pub output_dir: Option<PathBuf>,
    /// Each folder of songs in it is a playlist.
    pub music_dir: Option<PathBuf>,
    /// How long a workout is if no length is given, in listening time.
    pub workout_length: Option<Length>,
    /// Used for every chunk, unless a workout overrides them.
    pub export: ExportOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Book {
    pub id: i64,
    /// The folder or file name, or the album tag. Other books may have the same one.
    pub title: String,
    pub path: String,
    pub position: Position,
    /// Whether there is a chunk that can be undone.
    pub has_chunk: bool,
    /// The files changed since the place was last confirmed, so it may be wrong.
    pub files_changed: bool,
}

/// The album tag of a file, as it was when the file had this size and date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Album {
    pub size_bytes: u64,
    pub modified_ms: i64,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookFile {
    pub path: String,
    pub size_bytes: u64,
    pub modified_ms: i64,
    pub duration: Length,
}

/// One exported workout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub number: u32,
    pub start: Position,
    pub end: Position,
    /// Where the book was before this chunk, restored by undo.
    pub previous_position: Position,
    pub speed: Speed,
    /// The exported files, in order.
    pub files: Vec<PathBuf>,
}

impl Chunk {
    /// How long it takes to listen to.
    pub fn listening_time(&self) -> Length {
        self.speed.listening_time(self.end.since(self.start))
    }
}

/// An exported file that has not been deleted by [`Store::clean`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedFile {
    pub path: PathBuf,
    /// Its chunk is one of those being cleaned. Another chunk may still need the same path.
    pub unneeded: bool,
}

pub struct Store {
    db: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(Error::io(dir))?;
        }
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", true)?;
        upgrade(&mut db, path)?;
        Ok(Self { db })
    }

    pub fn settings(&self) -> Result<Settings> {
        let get = |key: &str| -> Result<Option<String>> {
            Ok(self
                .db
                .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                    row.get(0)
                })
                .optional()?)
        };
        let length = |key: &str| -> Result<Option<Length>> {
            let ms = get(key)?.and_then(|ms| ms.parse().ok());
            Ok(ms.map(Length::from_ms))
        };
        Ok(Settings {
            library_dir: get("library_dir")?.map(PathBuf::from),
            output_dir: get("output_dir")?.map(PathBuf::from),
            music_dir: get("music_dir")?.map(PathBuf::from),
            workout_length: length("workout_length_ms")?,
            export: ExportOptions {
                part_length: length("part_length_ms")?,
                ending: match get("ending")?.as_deref() {
                    Some("exact") => Ending::Exact,
                    _ => Ending::Pause,
                },
                rewind: length("rewind_ms")?,
                speed: get("speed_percent")?
                    .and_then(|percent| Speed::from_percent(percent.parse().ok()?))
                    .unwrap_or_default(),
            },
        })
    }

    pub fn save_settings(&mut self, settings: &Settings) -> Result<()> {
        let text = |path: &Option<PathBuf>| {
            let text = path.as_deref().map(path_text).transpose()?;
            Ok::<_, Error>(text.map(str::to_owned))
        };
        let length = |length: Option<Length>| length.map(|length| length.as_ms().to_string());
        let export = &settings.export;
        let ending = match export.ending {
            Ending::Pause => "pause",
            Ending::Exact => "exact",
        };
        let tx = self.db.transaction()?;
        for (key, value) in [
            ("library_dir", text(&settings.library_dir)?),
            ("output_dir", text(&settings.output_dir)?),
            ("music_dir", text(&settings.music_dir)?),
            ("workout_length_ms", length(settings.workout_length)),
            ("part_length_ms", length(export.part_length)),
            ("ending", Some(ending.to_owned())),
            ("rewind_ms", length(export.rewind)),
            ("speed_percent", Some(export.speed.as_percent().to_string())),
        ] {
            match value {
                Some(value) => tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    [key, &value],
                )?,
                None => tx.execute("DELETE FROM settings WHERE key = ?1", [key])?,
            };
        }
        tx.commit()?;
        Ok(())
    }

    pub fn headphones(&self) -> Result<Option<Headphones>> {
        let value: Option<(String, String)> = self
            .db
            .query_row(
                "SELECT id.value, folder.value FROM settings AS id, settings AS folder
                 WHERE id.key = 'headphones_id' AND folder.key = 'headphones_folder'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(value.map(|(id, folder)| Headphones {
            id,
            folder: folder.into(),
        }))
    }

    pub fn save_headphones(&mut self, headphones: Option<&Headphones>) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM settings WHERE key IN ('headphones_id', 'headphones_folder')",
            [],
        )?;
        if let Some(headphones) = headphones {
            tx.execute(
                "INSERT INTO settings (key, value)
                 VALUES ('headphones_id', ?1), ('headphones_folder', ?2)",
                [&*headphones.id, path_text(&headphones.folder)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn random_id(&self) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?)
    }

    pub fn books(&self) -> Result<Vec<Book>> {
        let mut query = self.db.prepare(SELECT_BOOK)?;
        let books = query
            .query_map([], read_book)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(books)
    }

    pub fn book_with_id(&self, id: i64) -> Result<Option<Book>> {
        let query = format!("{SELECT_BOOK} WHERE id = ?1");
        Ok(self.db.query_row(&query, [id], read_book).optional()?)
    }

    /// The book whose place was changed last by the user: by an export, a correction, an undo
    /// or directly.
    pub fn current_book(&self) -> Result<Option<Book>> {
        let current = format!(
            "{SELECT_BOOK} WHERE id = (SELECT CAST(value AS INTEGER) FROM settings
                                       WHERE key = 'current_book')"
        );
        Ok(self.db.query_row(&current, [], read_book).optional()?)
    }

    /// Returns the book stored for `path`, adding it at the start if it is new.
    /// Updates its title if that is different now.
    pub fn book(&mut self, path: &str, title: &str) -> Result<Book> {
        self.db.execute(
            &format!(
                "INSERT INTO books (title, path, updated_at) VALUES (?1, ?2, {NOW})
                 ON CONFLICT (path) DO UPDATE SET title = excluded.title
                 WHERE title <> excluded.title"
            ),
            [title, path],
        )?;
        Ok(self
            .db
            .query_row(&format!("{SELECT_BOOK} WHERE path = ?1"), [path], read_book)?)
    }

    /// Points the history of `old`, whose files are gone, at the place of `new`.
    /// Does nothing and returns false if `new` already has a history of its own.
    pub fn move_book(&mut self, old: &Book, new: &Book) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx.execute(
            "DELETE FROM books WHERE id = ?1 AND position_ms = 0
             AND NOT EXISTS (SELECT 1 FROM chunks WHERE book_id = ?1)",
            [new.id],
        )?;
        let moved = tx.execute(
            "UPDATE books SET path = ?3, title = ?4 WHERE id = ?1 AND path = ?2",
            params![old.id, old.path, new.path, new.title],
        );
        // Without a commit, both changes are dropped.
        if removed != 1 || moved? != 1 {
            return Ok(false);
        }
        // If the removed one was current, it still is, under its new ID.
        tx.execute(
            "UPDATE settings SET value = ?2 WHERE key = 'current_book' AND value = ?1",
            [new.id.to_string(), old.id.to_string()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// The album tags read so far, by file path.
    pub fn albums(&self) -> Result<HashMap<String, Album>> {
        let mut query = self
            .db
            .prepare("SELECT path, size_bytes, modified_ms, album FROM albums")?;
        let albums = query
            .query_map([], |row| {
                let album = Album {
                    size_bytes: row.get(1)?,
                    modified_ms: row.get(2)?,
                    name: row.get(3)?,
                };
                Ok((row.get(0)?, album))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(albums)
    }

    pub fn save_albums(&mut self, albums: &[(String, Album)]) -> Result<()> {
        let tx = self.db.transaction()?;
        for (path, album) in albums {
            tx.execute(
                "INSERT OR REPLACE INTO albums (path, size_bytes, modified_ms, album)
                 VALUES (?1, ?2, ?3, ?4)",
                params![path, album.size_bytes, album.modified_ms, album.name],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Returns `wanted`, with a number added if another book has ever used that name for its
    /// output files. From then on the name belongs to this book. Case is ignored, as it is
    /// on most players.
    pub fn claim_output_name(&mut self, book_id: i64, wanted: &str) -> Result<String> {
        let key = |name: &str| name.to_uppercase().to_lowercase();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Files from before version 4 did not claim their names.
        let used_by_others = tx
            .prepare(
                "SELECT chunk_files.path FROM chunk_files JOIN chunks ON chunks.id = chunk_id
                 WHERE book_id <> ?1",
            )?
            .query_map([book_id], |row| row.get::<_, String>(0))?
            .filter_map(|path| match path {
                Ok(path) => exporter::name_in_path(Path::new(&path)).map(|name| Ok(key(name))),
                Err(e) => Some(Err(e)),
            })
            .collect::<rusqlite::Result<HashSet<String>>>()?;
        let mut number = 1;
        let name = loop {
            let name = match number {
                1 => wanted.to_owned(),
                _ => format!("{wanted} ({number})"),
            };
            let owner = tx
                .query_row(
                    "SELECT book_id FROM output_names WHERE name = ?1",
                    [key(&name)],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            match owner {
                Some(owner) if owner == book_id => break name,
                None if !used_by_others.contains(&key(&name)) => {
                    tx.execute(
                        "INSERT INTO output_names (name, book_id) VALUES (?1, ?2)",
                        params![key(&name), book_id],
                    )?;
                    break name;
                }
                _ => number += 1,
            }
        };
        tx.commit()?;
        Ok(name)
    }

    /// The book's files, in listening order.
    pub fn files(&self, book_id: i64) -> Result<Vec<BookFile>> {
        let mut query = self.db.prepare(
            "SELECT path, size_bytes, modified_ms, duration_ms FROM book_files
             WHERE book_id = ?1 ORDER BY sort_order",
        )?;
        let files = query
            .query_map([book_id], |row| {
                Ok(BookFile {
                    path: row.get(0)?,
                    size_bytes: row.get(1)?,
                    modified_ms: row.get(2)?,
                    duration: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(files)
    }

    /// With `layout_changed`, a book past the start needs checking from now on. Both are
    /// saved together, because the change cannot be seen again once the files are replaced.
    pub fn replace_files(
        &mut self,
        book_id: i64,
        files: &[BookFile],
        layout_changed: bool,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM book_files WHERE book_id = ?1", [book_id])?;
        for (order, file) in files.iter().enumerate() {
            tx.execute(
                "INSERT INTO book_files VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    book_id,
                    order,
                    file.path,
                    file.size_bytes,
                    file.modified_ms,
                    file.duration
                ],
            )?;
        }
        if layout_changed {
            tx.execute(
                "UPDATE books SET files_changed = 1 WHERE id = ?1 AND position_ms > 0",
                [book_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Saves a place that the user chose in the book as it is now, so it needs no checking.
    /// The book becomes the current one.
    pub fn confirm_position(&mut self, book_id: i64, position: Position) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            &format!(
                "UPDATE books SET position_ms = ?2, files_changed = 0, updated_at = {NOW}
                 WHERE id = ?1"
            ),
            params![book_id, position],
        )?;
        make_current(&tx, book_id)?;
        tx.commit()?;
        Ok(())
    }

    /// Saves a place worked out from an earlier chunk. If the book needs checking, it still
    /// does, unless this is the start. The book becomes the current one.
    pub fn correct_position(&mut self, book_id: i64, position: Position) -> Result<()> {
        let tx = self.db.transaction()?;
        correct_position(&tx, book_id, position)?;
        tx.commit()?;
        Ok(())
    }

    /// The most recent chunk that has not been undone.
    pub fn last_chunk(&self, book_id: i64) -> Result<Option<Chunk>> {
        Ok(last_chunk(&self.db, book_id)?.map(|(_, chunk)| chunk))
    }

    /// When the chunk that [`Self::last_chunk`] finds was made, as `2026-12-29 18:05` in the
    /// time zone of this computer.
    pub fn last_chunk_time(&self, book_id: i64) -> Result<Option<String>> {
        let time = self
            .db
            .query_row(
                "SELECT strftime('%Y-%m-%d %H:%M', created_at, 'localtime') FROM chunks
                 WHERE book_id = ?1 AND undone_at IS NULL ORDER BY id DESC LIMIT 1",
                [book_id],
                |row| row.get(0),
            )
            .optional()?;
        // SQLite returns nothing for a time that it cannot read.
        Ok(time.flatten())
    }

    /// Logs a finished chunk, moves the book to its end and makes it the current one: all of
    /// that or nothing.
    /// Fails if the position moved since the chunk was planned.
    pub fn record_chunk(&mut self, book_id: i64, chunk: &Chunk) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            &format!(
                "UPDATE books SET position_ms = ?2, updated_at = {NOW}
                 WHERE id = ?1 AND position_ms = ?3"
            ),
            params![book_id, chunk.end, chunk.previous_position],
        )?;
        if updated != 1 {
            return Err(Error::PositionConflict);
        }
        tx.execute(
            &format!(
                "INSERT INTO chunks (book_id, number, start_ms, end_ms, previous_position_ms,
                                     speed_percent, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, {NOW})"
            ),
            params![
                book_id,
                chunk.number,
                chunk.start,
                chunk.end,
                chunk.previous_position,
                chunk.speed.as_percent()
            ],
        )?;
        let chunk_id = tx.last_insert_rowid();
        for (index, file) in chunk.files.iter().enumerate() {
            tx.execute(
                "INSERT INTO chunk_files (chunk_id, part, path) VALUES (?1, ?2, ?3)",
                params![chunk_id, index + 1, path_text(file)?],
            )?;
        }
        make_current(&tx, book_id)?;
        tx.commit()?;
        Ok(())
    }

    /// Goes back to before the last chunk. The chunk stays in the log, marked as undone. The
    /// book becomes the current one.
    pub fn undo(&mut self, book_id: i64) -> Result<Option<Chunk>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((id, chunk)) = last_chunk(&tx, book_id)? else {
            return Ok(None);
        };
        tx.execute(
            &format!("UPDATE chunks SET undone_at = {NOW} WHERE id = ?1"),
            [id],
        )?;
        correct_position(&tx, book_id, chunk.previous_position)?;
        tx.commit()?;
        Ok(Some(chunk))
    }

    /// Passes every recorded file, of all books, to `delete`, and marks those it returns as
    /// deleted. Unneeded are the files of `book_id`, or of every book, except those of each
    /// book's last chunk, unless `include_last`.
    ///
    /// Nothing else can be saved meanwhile, so no chunk can start to need a file halfway.
    pub fn clean(
        &mut self,
        book_id: Option<i64>,
        include_last: bool,
        delete: impl FnOnce(&[RecordedFile]) -> Vec<PathBuf>,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The last chunks are the ones that `last_chunk` finds.
        let files = tx
            .prepare(
                "SELECT path, (?1 IS NULL OR book_id = ?1) AND (?2 OR chunk_id NOT IN (
                     SELECT max(id) FROM chunks WHERE undone_at IS NULL GROUP BY book_id))
                 FROM chunk_files JOIN chunks ON chunks.id = chunk_id
                 WHERE deleted_at IS NULL ORDER BY chunk_id, part",
            )?
            .query_map(params![book_id, include_last], |row| {
                Ok(RecordedFile {
                    path: row.get::<_, String>(0)?.into(),
                    unneeded: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for path in delete(&files) {
            // Every chunk with this path has lost its file.
            tx.execute(
                &format!(
                    "UPDATE chunk_files SET deleted_at = {NOW}
                     WHERE path = ?1 AND deleted_at IS NULL"
                ),
                [path.to_string_lossy()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// Paths are saved as text. One that is not valid Unicode is refused, because it could only be
/// saved as a slightly different path.
pub fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| Error::InvalidSetting(format!("{} is not valid Unicode", path.display())))
}

fn version(db: &Connection) -> Result<usize> {
    let version = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > MIGRATIONS.len() {
        return Err(Error::NewerDatabase(version));
    }
    Ok(version)
}

/// Creates the tables in a new database, or brings an older one up to date.
fn upgrade(db: &mut Connection, path: &Path) -> Result<()> {
    let current = version(db)?;
    if current == MIGRATIONS.len() {
        return Ok(());
    }
    if current > 0 {
        let backup = path.with_extension("db.bak");
        match std::fs::remove_file(&backup) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(Error::io(&backup)(e));
            }
            _ => {}
        }
        db.execute("VACUUM INTO ?1", [backup.to_string_lossy()])?;
    }
    // Look again once we hold the write lock: another process may have just done this.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for migration in &MIGRATIONS[version(&tx)?..] {
        tx.execute_batch(migration)?;
    }
    tx.pragma_update(None, "user_version", MIGRATIONS.len())?;
    tx.commit()?;
    Ok(())
}

// Times are stored as whole milliseconds.
impl ToSql for Position {
    fn to_sql(&self, target: Assign<'_>) -> rusqlite::Result<()> {
        self.as_ms().to_sql(target)
    }
}

impl FromSql for Position {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        u64::column_result(value).map(Self::from_ms)
    }
}

impl ToSql for Length {
    fn to_sql(&self, target: Assign<'_>) -> rusqlite::Result<()> {
        self.as_ms().to_sql(target)
    }
}

impl FromSql for Length {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        u64::column_result(value).map(Self::from_ms)
    }
}

const SELECT_BOOK: &str = "SELECT id, title, path, position_ms, EXISTS (
    SELECT 1 FROM chunks WHERE book_id = books.id AND undone_at IS NULL),
    files_changed FROM books";

fn read_book(row: &Row) -> rusqlite::Result<Book> {
    Ok(Book {
        id: row.get(0)?,
        title: row.get(1)?,
        path: row.get(2)?,
        position: row.get(3)?,
        has_chunk: row.get(4)?,
        files_changed: row.get(5)?,
    })
}

fn correct_position(db: &Connection, book_id: i64, position: Position) -> Result<()> {
    db.execute(
        &format!(
            "UPDATE books SET position_ms = ?2, files_changed = files_changed AND ?2 > 0,
                              updated_at = {NOW}
             WHERE id = ?1"
        ),
        params![book_id, position],
    )?;
    make_current(db, book_id)
}

fn make_current(db: &Connection, book_id: i64) -> Result<()> {
    db.execute(
        "INSERT INTO settings (key, value) VALUES ('current_book', ?1)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [book_id.to_string()],
    )?;
    Ok(())
}

fn last_chunk(db: &Connection, book_id: i64) -> Result<Option<(i64, Chunk)>> {
    let found = db
        .query_row(
            "SELECT id, number, start_ms, end_ms, previous_position_ms, speed_percent FROM chunks
             WHERE book_id = ?1 AND undone_at IS NULL ORDER BY id DESC LIMIT 1",
            [book_id],
            |row| {
                // Guessing a speed would make `listened` work out a wrong place.
                let percent: u32 = row.get(5)?;
                let speed = Speed::from_percent(percent)
                    .ok_or(rusqlite::Error::IntegralValueOutOfRange(5, percent.into()))?;
                let chunk = Chunk {
                    number: row.get(1)?,
                    start: row.get(2)?,
                    end: row.get(3)?,
                    previous_position: row.get(4)?,
                    speed,
                    files: Vec::new(),
                };
                Ok((row.get::<_, i64>(0)?, chunk))
            },
        )
        .optional()?;
    let Some((id, mut chunk)) = found else {
        return Ok(None);
    };
    let mut query = db.prepare("SELECT path FROM chunk_files WHERE chunk_id = ?1 ORDER BY part")?;
    for file in query.query_map([id], |row| row.get::<_, String>(0))? {
        chunk.files.push(file?.into());
    }
    Ok(Some((id, chunk)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Position {
        Position::from_ms(ms)
    }

    fn chunk(number: u32, start_ms: u64, end_ms: u64) -> Chunk {
        Chunk {
            number,
            start: ms(start_ms),
            end: ms(end_ms),
            previous_position: ms(start_ms),
            speed: Speed::from_percent(125).unwrap(),
            files: vec!["part 1.mp3".into(), "part 2.mp3".into()],
        }
    }

    #[test]
    fn books_keep_separate_places_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new folder/acidburn.db");
        {
            let mut store = Store::open(&path).unwrap();
            let one = store.book("one", "One").unwrap();
            let two = store.book("two", "Two").unwrap();
            store.record_chunk(one.id, &chunk(1, 0, 1_000)).unwrap();
            store.confirm_position(two.id, ms(5_000)).unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.book("one", "One").unwrap().position, ms(1_000));
        assert_eq!(store.book("two", "Two").unwrap().position, ms(5_000));
    }

    #[test]
    fn undo_walks_back_one_chunk_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        let id = store.book("one", "One").unwrap().id;
        store.record_chunk(id, &chunk(1, 0, 1_000)).unwrap();
        store.record_chunk(id, &chunk(2, 1_000, 2_000)).unwrap();
        assert_eq!(store.undo(id).unwrap().unwrap(), chunk(2, 1_000, 2_000));
        assert_eq!(store.book("one", "One").unwrap().position, ms(1_000));
        assert_eq!(store.undo(id).unwrap().unwrap().number, 1);
        assert_eq!(store.book("one", "One").unwrap().position, ms(0));
        assert_eq!(store.undo(id).unwrap(), None);
    }

    #[test]
    fn the_time_is_that_of_the_last_chunk_that_was_not_undone() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        let id = store.book("one", "One").unwrap().id;
        assert_eq!(store.last_chunk_time(id).unwrap(), None);
        store.record_chunk(id, &chunk(1, 0, 1_000)).unwrap();
        store
            .db
            .execute("UPDATE chunks SET created_at = '2026-01-15T12:30:59Z'", [])
            .unwrap();
        let first = store.last_chunk_time(id).unwrap().unwrap();
        // The rest depends on the time zone.
        assert!(
            first.starts_with("2026-01-1") && first.len() == 16,
            "{first}"
        );

        store.record_chunk(id, &chunk(2, 1_000, 2_000)).unwrap();
        assert!(store.last_chunk_time(id).unwrap().unwrap() > first);
        store.undo(id).unwrap();
        assert_eq!(store.last_chunk_time(id).unwrap(), Some(first));
        store.undo(id).unwrap();
        assert_eq!(store.last_chunk_time(id).unwrap(), None);
    }

    #[test]
    fn a_second_export_from_the_same_place_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        let (mut a, mut b) = (Store::open(&path).unwrap(), Store::open(&path).unwrap());
        let id = a.book("one", "One").unwrap().id;
        a.record_chunk(id, &chunk(1, 0, 1_000)).unwrap();
        let second = b.record_chunk(id, &chunk(1, 0, 2_000));
        assert!(matches!(second, Err(Error::PositionConflict)));
        assert_eq!(b.book("one", "One").unwrap().position, ms(1_000));
        assert_eq!(b.last_chunk(id).unwrap().unwrap().end, ms(1_000));
    }

    #[test]
    fn a_failed_save_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        let id = store.book("one", "One").unwrap().id;
        // The end is not after the start, so the second statement fails.
        let empty = store.record_chunk(id, &chunk(1, 0, 0));
        assert!(matches!(empty, Err(Error::Database(_))));
        let mut backwards = chunk(1, 2_000, 1_000);
        backwards.previous_position = ms(0);
        let backwards = store.record_chunk(id, &backwards);
        assert!(matches!(backwards, Err(Error::Database(_))));
        assert_eq!(store.book("one", "One").unwrap().position, ms(0));
    }

    #[test]
    fn a_chunk_with_an_impossible_speed_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        let id = store.book("one", "One").unwrap().id;
        store
            .db
            .execute(
                "INSERT INTO chunks (book_id, number, start_ms, end_ms, previous_position_ms,
                                     speed_percent, created_at)
                 VALUES (?1, 1, 0, 1000, 0, 1000, 'then')",
                [id],
            )
            .unwrap();
        assert!(matches!(store.last_chunk(id), Err(Error::Database(_))));
    }

    /// Only Linux surely allows such a path.
    #[cfg(target_os = "linux")]
    #[test]
    fn paths_that_are_not_unicode_are_refused() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        let id = store.book("one", "One").unwrap().id;
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(b"/caf\xe9"));

        let mut with_path = chunk(1, 0, 1_000);
        with_path.files.push(path.clone());
        let recorded = store.record_chunk(id, &with_path);
        assert!(matches!(recorded, Err(Error::InvalidSetting(_))));
        assert_eq!(store.book("one", "One").unwrap().position, ms(0));
        assert_eq!(store.last_chunk(id).unwrap(), None);

        let headphones = Headphones {
            id: "abc".into(),
            folder: path.clone(),
        };
        let saved = store.save_headphones(Some(&headphones));
        assert!(matches!(saved, Err(Error::InvalidSetting(_))));
        assert_eq!(store.headphones().unwrap(), None);

        let settings = Settings {
            library_dir: Some(path),
            ..Settings::default()
        };
        let saved = store.save_settings(&settings);
        assert!(matches!(saved, Err(Error::InvalidSetting(_))));
    }

    #[test]
    fn upgrades_a_version_1_database_and_keeps_a_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acidburn.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(MIGRATIONS[0]).unwrap();
        old.execute_batch(
            "INSERT INTO books VALUES (7, 'One', 'one', 1000, 'then');
             INSERT INTO chunks VALUES (3, 7, 1, 0, 1000, 0, 'old.mp3', 'then', NULL);
             PRAGMA user_version = 1;",
        )
        .unwrap();
        drop(old);

        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.book("one", "One").unwrap().position, ms(1_000));
        let last = store.last_chunk(7).unwrap().unwrap();
        assert_eq!(last.files, [PathBuf::from("old.mp3")]);
        assert_eq!(last.speed, Speed::NORMAL);
        let backup = Connection::open(dir.path().join("acidburn.db.bak")).unwrap();
        assert_eq!(version(&backup).unwrap(), 1);
    }

    #[test]
    fn upgrades_a_version_3_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acidburn.db");
        let old = Connection::open(&path).unwrap();
        for migration in &MIGRATIONS[..3] {
            old.execute_batch(migration).unwrap();
        }
        old.execute_batch(
            "INSERT INTO books VALUES (7, 'CD1', 'Book/CD1', 1000, 'then');
             INSERT INTO books VALUES (8, 'CD1', 'Other/CD1', 0, 'then');
             INSERT INTO book_files VALUES (7, 0, 'Book/CD1/1.mp3', 5, 6, 9000);
             INSERT INTO chunks VALUES (3, 7, 1, 0, 1000, 0, 'then', NULL, 125);
             INSERT INTO chunk_files VALUES (3, 1, 'out/CD1 - 001 - 00h00m00s-00h00m01s.mp3');
             PRAGMA user_version = 3;",
        )
        .unwrap();
        drop(old);

        let mut store = Store::open(&path).unwrap();
        assert_eq!(version(&store.db).unwrap(), MIGRATIONS.len());
        let book = store.book("Book/CD1", "CD1").unwrap();
        assert_eq!(
            (book.id, book.position, book.has_chunk),
            (7, ms(1_000), true)
        );
        assert_eq!(store.files(7).unwrap()[0].duration, Length::from_ms(9_000));
        assert_eq!(store.last_chunk(7).unwrap().unwrap().number, 1);
        assert!(store.albums().unwrap().is_empty());
        // The old file still belongs to the first book.
        assert_eq!(store.claim_output_name(8, "cd1").unwrap(), "cd1 (2)");
        assert_eq!(store.claim_output_name(7, "CD1").unwrap(), "CD1");
        let backup = Connection::open(dir.path().join("acidburn.db.bak")).unwrap();
        assert_eq!(version(&backup).unwrap(), 3);
    }

    #[test]
    fn upgrades_a_version_4_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acidburn.db");
        let old = Connection::open(&path).unwrap();
        for migration in &MIGRATIONS[..4] {
            old.execute_batch(migration).unwrap();
        }
        old.execute_batch(
            "INSERT INTO books VALUES (7, 'One', 'one', 1000, 'then');
             INSERT INTO books VALUES (8, 'Two', 'two', 0, 'then');
             INSERT INTO book_files VALUES (7, 0, 'one/1.mp3', 5, 6, 9000);
             INSERT INTO chunks VALUES (3, 7, 1, 0, 1000, 0, 'then', NULL, 100);
             INSERT INTO output_names VALUES ('one', 7);
             PRAGMA user_version = 4;",
        )
        .unwrap();
        drop(old);

        let mut store = Store::open(&path).unwrap();
        assert_eq!(version(&store.db).unwrap(), MIGRATIONS.len());
        let one = store.book("one", "One").unwrap();
        assert_eq!((one.id, one.position, one.has_chunk), (7, ms(1_000), true));
        let two = store.book("two", "Two").unwrap();
        assert_eq!((two.id, two.position, two.has_chunk), (8, ms(0), false));
        assert!(!one.files_changed && !two.files_changed);
        assert_eq!(store.files(7).unwrap()[0].duration, Length::from_ms(9_000));
        assert_eq!(store.last_chunk(7).unwrap().unwrap().number, 1);
        let backup = Connection::open(dir.path().join("acidburn.db.bak")).unwrap();
        assert_eq!(version(&backup).unwrap(), 4);
    }

    #[test]
    fn upgrades_a_version_5_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acidburn.db");
        let old = Connection::open(&path).unwrap();
        for migration in &MIGRATIONS[..5] {
            old.execute_batch(migration).unwrap();
        }
        old.execute_batch(
            "INSERT INTO books VALUES (7, 'One', 'one', 2000, 'then', 1);
             INSERT INTO chunks VALUES (3, 7, 1, 0, 1000, 0, 'then', NULL, 100);
             INSERT INTO chunks VALUES (4, 7, 2, 1000, 2000, 1000, 'then', NULL, 100);
             INSERT INTO chunk_files VALUES (3, 1, 'old.mp3');
             INSERT INTO chunk_files VALUES (4, 1, 'new.mp3');
             PRAGMA user_version = 5;",
        )
        .unwrap();
        drop(old);

        let mut store = Store::open(&path).unwrap();
        assert_eq!(version(&store.db).unwrap(), MIGRATIONS.len());
        let book = store.book("one", "One").unwrap();
        assert_eq!((book.id, book.position), (7, ms(2_000)));
        assert!(book.files_changed);
        // Files exported before the upgrade can be cleaned too.
        assert_eq!(recorded(&mut store, None, false), ["-old.mp3", "new.mp3"]);
        let backup = Connection::open(dir.path().join("acidburn.db.bak")).unwrap();
        assert_eq!(version(&backup).unwrap(), 5);
    }

    /// The files that `clean` passes on, with a `-` before the unneeded ones.
    fn recorded(store: &mut Store, book_id: Option<i64>, include_last: bool) -> Vec<String> {
        let mut found = Vec::new();
        let list = |files: &[RecordedFile]| {
            for file in files {
                let mark = if file.unneeded { "-" } else { "" };
                found.push(format!("{mark}{}", file.path.display()));
            }
            Vec::new()
        };
        store.clean(book_id, include_last, list).unwrap();
        found
    }

    #[test]
    fn deleted_files_stay_in_the_history_but_are_not_cleaned_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        let one = store.book("one", "One").unwrap().id;
        let two = store.book("two", "Two").unwrap().id;
        let with_file = |mut chunk: Chunk, file: &str| {
            chunk.files = vec![file.into()];
            chunk
        };
        let first = with_file(chunk(1, 0, 1_000), "a");
        store.record_chunk(one, &first).unwrap();
        store.undo(one).unwrap();
        store.record_chunk(one, &first).unwrap();
        store
            .record_chunk(two, &with_file(chunk(1, 0, 1_000), "b"))
            .unwrap();
        assert_eq!(recorded(&mut store, None, false), ["-a", "a", "b"]);
        assert_eq!(recorded(&mut store, Some(two), true), ["a", "a", "-b"]);
        assert_eq!(recorded(&mut store, Some(one), true), ["-a", "-a", "b"]);

        store.clean(None, true, |_| vec!["a".into()]).unwrap();
        assert_eq!(recorded(&mut store, None, true), ["-b"]);
        // A new file with the same name is recorded again.
        assert_eq!(store.undo(one).unwrap().unwrap(), first);
        store.record_chunk(one, &first).unwrap();
        assert_eq!(recorded(&mut store, None, false), ["b", "a"]);
    }

    #[test]
    fn only_a_place_after_the_start_needs_checking() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        let id = store.book("one", "One").unwrap().id;
        let needs_checking = |store: &mut Store| store.book("one", "One").unwrap().files_changed;
        store.replace_files(id, &[], true).unwrap();
        assert!(!needs_checking(&mut store));

        store.confirm_position(id, ms(5_000)).unwrap();
        store.replace_files(id, &[], false).unwrap();
        assert!(!needs_checking(&mut store));
        store.replace_files(id, &[], true).unwrap();
        assert!(needs_checking(&mut store));
        // A later sync that finds nothing new does not hide the change.
        store.replace_files(id, &[], false).unwrap();
        assert!(needs_checking(&mut store));

        store.correct_position(id, ms(4_000)).unwrap();
        assert!(needs_checking(&mut store));
        store.correct_position(id, ms(0)).unwrap();
        assert!(!needs_checking(&mut store));
    }

    #[test]
    fn output_names_belong_to_one_book() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        let one = store.book("one", "Same").unwrap().id;
        let two = store.book("two", "Same").unwrap().id;
        let three = store.book("three", "Same (2)").unwrap().id;
        for _ in 0..2 {
            assert_eq!(store.claim_output_name(one, "Same").unwrap(), "Same");
            assert_eq!(store.claim_output_name(two, "SAME").unwrap(), "SAME (2)");
            let third = store.claim_output_name(three, "Same (2)").unwrap();
            assert_eq!(third, "Same (2) (2)");
        }
        // A new title does not give up the old name, whose files may still be there.
        assert_eq!(store.claim_output_name(one, "New").unwrap(), "New");
        assert_eq!(store.claim_output_name(two, "Same").unwrap(), "Same (2)");
    }

    #[test]
    fn the_book_whose_place_changed_last_is_current() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        let mut store = Store::open(&path).unwrap();
        let one = store.book("one", "One").unwrap().id;
        let two = store.book("two", "Two").unwrap().id;
        let current = |store: &Store| store.current_book().unwrap().map(|book| book.id);
        assert_eq!(current(&store), None);
        store.record_chunk(one, &chunk(1, 0, 1_000)).unwrap();
        assert_eq!(current(&store), Some(one));
        store.confirm_position(two, ms(5_000)).unwrap();
        assert_eq!(current(&store), Some(two));
        store.correct_position(one, ms(500)).unwrap();
        assert_eq!(current(&store), Some(one));

        // Nothing happens to a book that has nothing to undo, or whose export is rejected.
        assert_eq!(store.undo(two).unwrap(), None);
        let rejected = store.record_chunk(two, &chunk(1, 0, 1_000));
        assert!(matches!(rejected, Err(Error::PositionConflict)));
        assert_eq!(current(&store), Some(one));

        store.confirm_position(two, ms(5_000)).unwrap();
        store.undo(one).unwrap().unwrap();
        store.save_settings(&Settings::default()).unwrap();
        drop(store);
        assert_eq!(current(&Store::open(&path).unwrap()), Some(one));
    }

    #[test]
    fn the_current_book_stays_current_when_it_moves() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        let old = store.book("old", "Old").unwrap();
        store.confirm_position(old.id, ms(5_000)).unwrap();
        let old = store.book("old", "Old").unwrap();
        let new = store.book("new", "New").unwrap();
        // Setting the start leaves the new one without a history, so it is replaced.
        for current in [old.id, new.id] {
            let old = store.book("old", "Old").unwrap();
            let new = store.book("new", "New").unwrap();
            if current == new.id {
                store.confirm_position(new.id, ms(0)).unwrap();
            }
            assert!(store.move_book(&old, &new).unwrap());
            let book = store.current_book().unwrap().unwrap();
            assert_eq!((book.id, book.path.as_str()), (old.id, "new"));
            // Back again, for the second round.
            store
                .db
                .execute("UPDATE books SET path = 'old' WHERE id = ?1", [old.id])
                .unwrap();
        }
    }

    #[test]
    fn titles_follow_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        let old = store.book("one", "Folder").unwrap();
        store.confirm_position(old.id, ms(5)).unwrap();
        let new = store.book("one", "Album").unwrap();
        assert_eq!((new.id, new.position), (old.id, ms(5)));
        assert_eq!(new.title, "Album");
    }

    #[test]
    fn settings_can_be_changed_and_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        assert_eq!(store.settings().unwrap(), Settings::default());
        let mut settings = Settings {
            library_dir: Some("books".into()),
            output_dir: Some("out".into()),
            music_dir: Some("/music".into()),
            workout_length: Some(Length::from_secs(3600)),
            export: ExportOptions {
                part_length: Some(Length::from_secs(600)),
                ending: Ending::Exact,
                rewind: Some(Length::from_secs(10)),
                speed: Speed::from_percent(125).unwrap(),
            },
        };
        store.save_settings(&settings).unwrap();
        assert_eq!(store.settings().unwrap(), settings);
        settings.workout_length = None;
        settings.export = ExportOptions::default();
        store.save_settings(&settings).unwrap();
        assert_eq!(store.settings().unwrap(), settings);
    }

    #[test]
    fn refuses_damaged_and_newer_databases() {
        let dir = tempfile::tempdir().unwrap();
        let damaged = dir.path().join("damaged.db");
        std::fs::write(
            &damaged,
            "this is not a database, just some text".repeat(50),
        )
        .unwrap();
        assert!(matches!(Store::open(&damaged), Err(Error::Database(_))));

        let newer = dir.path().join("newer.db");
        Connection::open(&newer)
            .unwrap()
            .pragma_update(None, "user_version", 99)
            .unwrap();
        assert!(matches!(Store::open(&newer), Err(Error::NewerDatabase(99))));
    }
}
