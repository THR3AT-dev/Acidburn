//! Saved settings, positions and history, in SQLite.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::{Assign, FromSql, FromSqlResult, ToSql, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use crate::options::{Ending, ExportOptions, Speed};
use crate::time::{Length, Position};
use crate::{Error, Result};

/// Each entry upgrades the database by one version. Never edit one that was released.
const MIGRATIONS: [&str; 3] = [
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
];

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%SZ', 'now')";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub library_dir: Option<PathBuf>,
    pub output_dir: Option<PathBuf>,
    /// Used for every chunk, unless a workout overrides them.
    pub export: ExportOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Book {
    pub id: i64,
    pub title: String,
    pub path: String,
    pub position: Position,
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
        let text = |path: &Option<PathBuf>| match path {
            None => Ok(None),
            Some(path) => path.to_str().map(|s| Some(s.to_owned())).ok_or_else(|| {
                Error::InvalidSetting(format!("{} is not valid Unicode", path.display()))
            }),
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

    pub fn books(&self) -> Result<Vec<Book>> {
        let mut query = self
            .db
            .prepare("SELECT id, title, path, position_ms FROM books")?;
        let books = query
            .query_map([], read_book)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(books)
    }

    /// Returns the book stored for `path`, adding it at the start if it is new.
    pub fn book(&mut self, path: &str, title: &str) -> Result<Book> {
        self.db.execute(
            &format!(
                "INSERT INTO books (title, path, updated_at) VALUES (?1, ?2, {NOW})
                 ON CONFLICT (path) DO NOTHING"
            ),
            [title, path],
        )?;
        Ok(self.db.query_row(
            "SELECT id, title, path, position_ms FROM books WHERE path = ?1",
            [path],
            read_book,
        )?)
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
        tx.commit()?;
        Ok(true)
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

    pub fn replace_files(&mut self, book_id: i64, files: &[BookFile]) -> Result<()> {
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
        tx.commit()?;
        Ok(())
    }

    pub fn set_position(&mut self, book_id: i64, position: Position) -> Result<()> {
        self.db.execute(
            &format!("UPDATE books SET position_ms = ?2, updated_at = {NOW} WHERE id = ?1"),
            params![book_id, position],
        )?;
        Ok(())
    }

    /// The most recent chunk that has not been undone.
    pub fn last_chunk(&self, book_id: i64) -> Result<Option<Chunk>> {
        Ok(last_chunk(&self.db, book_id)?.map(|(_, chunk)| chunk))
    }

    /// Logs a finished chunk and moves the book to its end, both or neither.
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
                params![chunk_id, index + 1, file.to_string_lossy()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Goes back to before the last chunk. The chunk stays in the log, marked as undone.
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
        tx.execute(
            &format!("UPDATE books SET position_ms = ?2, updated_at = {NOW} WHERE id = ?1"),
            params![book_id, chunk.previous_position],
        )?;
        tx.commit()?;
        Ok(Some(chunk))
    }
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

fn read_book(row: &Row) -> rusqlite::Result<Book> {
    Ok(Book {
        id: row.get(0)?,
        title: row.get(1)?,
        path: row.get(2)?,
        position: row.get(3)?,
    })
}

fn last_chunk(db: &Connection, book_id: i64) -> Result<Option<(i64, Chunk)>> {
    let found = db
        .query_row(
            "SELECT id, number, start_ms, end_ms, previous_position_ms, speed_percent FROM chunks
             WHERE book_id = ?1 AND undone_at IS NULL ORDER BY id DESC LIMIT 1",
            [book_id],
            |row| {
                let chunk = Chunk {
                    number: row.get(1)?,
                    start: row.get(2)?,
                    end: row.get(3)?,
                    previous_position: row.get(4)?,
                    speed: Speed::from_percent(row.get(5)?).unwrap_or_default(),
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
            store.set_position(two.id, ms(5_000)).unwrap();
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
        assert!(store.record_chunk(id, &chunk(1, 0, 0)).is_err());
        let mut backwards = chunk(1, 2_000, 1_000);
        backwards.previous_position = ms(0);
        assert!(store.record_chunk(id, &backwards).is_err());
        assert_eq!(store.book("one", "One").unwrap().position, ms(0));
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
    fn settings_can_be_changed_and_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("a.db")).unwrap();
        assert_eq!(store.settings().unwrap(), Settings::default());
        let mut settings = Settings {
            library_dir: Some("books".into()),
            output_dir: Some("out".into()),
            export: ExportOptions {
                part_length: Some(Length::from_secs(600)),
                ending: Ending::Exact,
                rewind: Some(Length::from_secs(10)),
                speed: Speed::from_percent(125).unwrap(),
            },
        };
        store.save_settings(&settings).unwrap();
        assert_eq!(store.settings().unwrap(), settings);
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
        assert!(Store::open(&damaged).is_err());

        let newer = dir.path().join("newer.db");
        Connection::open(&newer)
            .unwrap()
            .pragma_update(None, "user_version", 99)
            .unwrap();
        assert!(matches!(Store::open(&newer), Err(Error::NewerDatabase(99))));
    }
}
