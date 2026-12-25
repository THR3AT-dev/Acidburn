//! End-to-end tests using real ffmpeg and the LibriVox recordings in `fixtures/`.

#![allow(clippy::unwrap_used, clippy::expect_used)] // The helpers count as code outside tests.

use std::path::{Path, PathBuf};
use std::process::Command;

use acidburn_core::{
    App, BookRef, CancelToken, CleanOptions, Cleaned, Ending, Error, ExportOptions, Exported,
    Length, MissingBook, OtherFile, Position, Settings, Speed,
};
use tempfile::TempDir;

const MINUTE: u64 = 60_000;
/// Sample rate for comparisons.
const RATE: usize = 8_000;

/// Most tests need to know exactly where chunks end.
const EXACT: ExportOptions = ExportOptions {
    part_length: None,
    ending: Ending::Exact,
    rewind: None,
    speed: Speed::NORMAL,
};

struct Setup {
    dir: TempDir,
    app: App,
}

impl Setup {
    fn new(library: &Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(Some(dir.path().join("data"))).unwrap();
        app.save_settings(Settings {
            library_dir: Some(library.into()),
            output_dir: Some(dir.path().join("out")),
            ..Settings::default()
        })
        .unwrap();
        Self { dir, app }
    }

    fn next(&mut self, book: &str, ms: u64) -> Result<Exported, Error> {
        self.next_with(book, ms, &EXACT)
    }

    fn next_with(
        &mut self,
        book: &str,
        ms: u64,
        options: &ExportOptions,
    ) -> Result<Exported, Error> {
        self.app.export_next(
            Some(book),
            Some(Length::from_ms(ms)),
            options,
            &CancelToken::new(),
            |_| (),
            |_| (),
        )
    }

    fn clean(&mut self, book: Option<&str>) -> Cleaned {
        self.app
            .clean(book.map(BookRef::Named), CleanOptions::default())
            .unwrap()
    }

    /// The names of the files in the output folder, sorted.
    fn outputs(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(self.dir.path().join("out"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn position(&mut self, title: &str) -> u64 {
        let listing = self.app.list(|_| ()).unwrap();
        let book = listing.books.iter().find(|b| b.title == title);
        book.expect("book should be listed").position.as_ms()
    }
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/librivox")
}

/// For what the tests do themselves. When the app is tested with its own small FFmpeg, that one
/// is next to the tests, where Windows finds it before the one on `PATH`.
fn full_ffmpeg() -> std::ffi::OsString {
    std::env::var_os("ACIDBURN_TEST_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn ffmpeg(args: &[&str]) {
    let status = Command::new(full_ffmpeg())
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .status()
        .expect("these tests need ffmpeg");
    assert!(status.success());
}

/// Decodes a whole file.
fn decode(path: &Path) -> Vec<f32> {
    let output = Command::new(full_ffmpeg())
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-ac", "1", "-ar", &RATE.to_string()])
        .args(["-f", "f32le", "-"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let samples = output.stdout.as_chunks::<4>().0;
    samples.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

/// Asserts that three seconds of `chunk` at `chunk_ms` are the same speech as
/// `source` at `source_ms`, to within 60 ms.
fn assert_same_audio(chunk: &[f32], chunk_ms: u64, source: &[f32], source_ms: u64) {
    let at = |ms: u64| ms as usize * RATE / 1000;
    let length = 3 * RATE;
    let reach = 500 * RATE / 1000;
    let wanted = &chunk[at(chunk_ms)..][..length];
    let (mut best, mut best_shift) = (f32::MIN, 0);
    for shift in 0..=2 * reach {
        let Some(start) = (at(source_ms) + shift).checked_sub(reach) else {
            continue;
        };
        let Some(candidate) = source.get(start..start + length) else {
            continue;
        };
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
        let score =
            dot(wanted, candidate) / (dot(wanted, wanted) * dot(candidate, candidate)).sqrt();
        if score > best {
            (best, best_shift) = (score, shift);
        }
    }
    let off_ms = (best_shift as i64 - reach as i64) * 1000 / RATE as i64;
    assert!(best > 0.9, "audio differs: best match {best}");
    assert!(off_ms.abs() <= 60, "audio is {off_ms} ms off");
}

#[test]
fn chunk_across_three_files_has_the_right_audio_in_order() {
    let mut setup = Setup::new(&fixtures());
    setup
        .app
        .set_position("art of war", Position::from_ms(8 * MINUTE), |_| ())
        .unwrap();
    let exported = setup.next("art of war", 10 * MINUTE).unwrap();
    assert_eq!(exported.chunk.start.as_ms(), 8 * MINUTE);
    assert_eq!(exported.chunk.end.as_ms(), 18 * MINUTE);
    assert_eq!(setup.position("The Art of War"), 18 * MINUTE);

    let chunk = decode(&exported.chunk.files[0]);
    let length_ms = (chunk.len() * 1000 / RATE) as u64;
    assert!(length_ms.abs_diff(10 * MINUTE) < 300, "{length_ms}");

    // The first three files last about 506.8 s, 465.3 s and 636.7 s.
    let folder = fixtures().join("The Art of War");
    let source = |name: &str| decode(&folder.join(format!("art_of_war_{name}_sun_tzu_64kb.mp3")));
    let (first, second, third) = (source("01-02"), source("03-04"), source("05-06"));
    let first_ms = (first.len() * 1000 / RATE) as u64;
    let second_ms = (second.len() * 1000 / RATE) as u64;
    assert_same_audio(&chunk, 1_000, &first, 481_000);
    assert_same_audio(&chunk, first_ms - 480_000 + 5_000, &second, 5_000);
    assert_same_audio(
        &chunk,
        first_ms + second_ms - 480_000 + 5_000,
        &third,
        5_000,
    );
}

#[test]
fn consecutive_chunks_join_without_losing_or_repeating_audio() {
    for title in [
        "the_velveteen_rabbit_williams_64kb",
        "velveteen_rabbit_librivox",
    ] {
        let mut setup = Setup::new(&fixtures());
        setup
            .app
            .set_position(title, Position::from_ms(5 * MINUTE), |_| ())
            .unwrap();
        let one = setup.next(title, MINUTE).unwrap();
        let two = setup.next(title, MINUTE).unwrap();
        assert_eq!((one.chunk.number, two.chunk.number), (1, 2));
        assert_eq!(one.chunk.end.as_ms(), two.chunk.start.as_ms());

        let mut joined = decode(&one.chunk.files[0]);
        joined.truncate(60 * RATE);
        joined.extend(decode(&two.chunk.files[0]));
        let extension = if title.starts_with("the") {
            "mp3"
        } else {
            "m4b"
        };
        let source = decode(&fixtures().join(format!("{title}.{extension}")));
        for second in [1, 55, 58, 60, 62, 110] {
            assert_same_audio(&joined, second * 1000, &source, (300 + second) * 1000);
        }
    }
}

#[test]
fn stops_at_the_end_then_reports_the_book_finished() {
    let mut setup = Setup::new(&fixtures());
    let status = setup
        .app
        .set_position("art of war", Position::from_ms(0), |_| ())
        .unwrap();
    let near_end = status.total.as_ms() - MINUTE;
    setup
        .app
        .set_position("art of war", Position::from_ms(near_end), |_| ())
        .unwrap();
    let exported = setup.next("art of war", 30 * MINUTE).unwrap();
    assert_eq!(exported.chunk.end.as_ms(), exported.total.as_ms());
    assert!(matches!(
        setup.next("art of war", MINUTE),
        Err(Error::Finished(_))
    ));
}

#[test]
fn undo_and_listened_correct_the_position() {
    let mut setup = Setup::new(&fixtures());
    let book = "the art of war";
    assert!(matches!(
        setup.app.undo(Some(book)),
        Err(Error::NoSuchBook(_))
    ));
    setup.next(book, 2 * MINUTE).unwrap();
    setup.next(book, 2 * MINUTE).unwrap();
    assert_eq!(
        setup
            .app
            .listened(Some(book), Length::from_ms(MINUTE))
            .unwrap()
            .1
            .as_ms(),
        3 * MINUTE
    );
    let too_long = setup.app.listened(Some(book), Length::from_ms(3 * MINUTE));
    assert!(matches!(too_long, Err(Error::LongerThanChunk { .. })));
    let third = setup.next(book, MINUTE).unwrap();
    assert_eq!(
        (third.chunk.start.as_ms(), third.chunk.number),
        (3 * MINUTE, 3)
    );
    setup.app.undo(Some(book)).unwrap();
    assert_eq!(setup.position("The Art of War"), 3 * MINUTE);
    setup.app.undo(Some(book)).unwrap();
    assert_eq!(setup.position("The Art of War"), 2 * MINUTE);
}

#[test]
fn a_cancelled_export_stops_and_can_be_repeated() {
    let mut setup = Setup::new(&fixtures());
    setup.next("art of war", 5_000).unwrap();
    let before = setup.outputs();
    // Long enough to take a while, and in parts, so that some are complete.
    let length = Length::from_ms(60 * MINUTE);
    let options = ExportOptions {
        part_length: Some(Length::from_ms(10 * MINUTE)),
        ..EXACT
    };

    let cancel = CancelToken::new();
    let mut last = 0.0;
    let result = setup.app.export_next(
        BookRef::Current,
        Some(length),
        &options,
        &cancel,
        |_| (),
        |done| {
            last = done;
            if done > 0.3 {
                cancel.cancel();
            }
        },
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!((0.3..1.0).contains(&last), "{last}");
    assert_eq!(setup.outputs(), before);
    assert_eq!(setup.position("The Art of War"), 5_000);

    let exported = setup.next_with("art of war", 20 * MINUTE, &options);
    let chunk = exported.unwrap().chunk;
    assert_eq!((chunk.number, chunk.files.len()), (2, 2));
}

#[test]
fn an_export_can_be_cancelled_before_it_writes_anything() {
    let mut setup = Setup::new(&fixtures());
    let mut export = |cancel: &CancelToken, cancel_when_measuring: bool| {
        let measuring = |_: &str| {
            if cancel_when_measuring {
                cancel.cancel();
            }
        };
        let length = Some(Length::from_ms(5_000));
        let book = "art of war";
        setup
            .app
            .export_next(book, length, &EXACT, cancel, measuring, |_| ())
    };
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(matches!(export(&cancelled, false), Err(Error::Cancelled)));
    let result = export(&CancelToken::new(), true);
    assert!(matches!(result, Err(Error::Cancelled)));
    // Neither left anything behind that gets in the way.
    let exported = export(&CancelToken::new(), false).unwrap();
    assert_eq!(exported.chunk.number, 1);
    assert_eq!(setup.position("The Art of War"), 5_000);
}

#[test]
fn a_failed_export_keeps_the_position_and_leaves_no_files() {
    let library = tempfile::tempdir().unwrap();
    let book = library.path().join("Book.mp3");
    ffmpeg(&["-f", "lavfi", "-i", "sine=d=20", book.to_str().unwrap()]);
    let mut setup = Setup::new(library.path());
    setup.next("book", 5_000).unwrap();

    // Damage the audio without changing its size or date, so it is not measured again.
    let modified = book.metadata().unwrap().modified().unwrap();
    let size = book.metadata().unwrap().len() as usize;
    std::fs::write(&book, vec![0; size]).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&book)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let failed = setup.next("book", 5_000);
    assert!(matches!(failed, Err(Error::Ffmpeg(_))), "{failed:?}");
    assert_eq!(setup.position("Book"), 5_000);
    let outputs = std::fs::read_dir(setup.dir.path().join("out")).unwrap();
    assert_eq!(outputs.count(), 1);
}

#[test]
fn handles_missing_headers_mixed_formats_and_awkward_names() {
    let library = tempfile::tempdir().unwrap();
    let book = library
        .path()
        .join("It's 100% [odd], \u{e9}t\u{e9}; 'book'");
    std::fs::create_dir(&book).unwrap();
    let path = |name: &str| book.join(name).to_str().unwrap().to_owned();
    // Quiet then loud, so a length guessed from the first bitrate is wrong.
    let noise = "anoisesrc=d=40:a=0.5,volume='if(lt(t,20),0,1)':eval=frame";
    let vbr = ["-c:a", "libmp3lame", "-q:a", "5", "-write_xing", "0"];
    let (one, two, ten) = (path("1 it's.mp3"), path("2 %d.mp3"), path("10.m4a"));
    ffmpeg(&[&["-f", "lavfi", "-i", noise], &vbr[..], &[&one]].concat());
    ffmpeg(&["-f", "lavfi", "-i", "sine=d=10:r=22050", "-ac", "2", &two]);
    ffmpeg(&["-f", "lavfi", "-i", "sine=d=10:r=48000", &ten]);

    let mut setup = Setup::new(library.path());
    let listing = setup.app.list(|_| ()).unwrap();
    assert!(listing.problems.is_empty(), "{:?}", listing.problems);
    assert!(listing.books[0].total.as_ms().abs_diff(60_000) < 300);
    assert!(listing.books[0].files[2].ends_with("10.m4a"));
    let exported = setup.next("odd", 55_000).unwrap();
    assert_eq!(exported.chunk.end.as_ms(), 55_000);
}

/// Asserts that `next` refuses to export because the files changed.
fn assert_needs_checking(setup: &mut Setup, book: &str, position_ms: u64) {
    match setup.next(book, 3_000) {
        Err(Error::FilesChanged { position, .. }) => assert_eq!(position.as_ms(), position_ms),
        other => panic!("{other:?}"),
    }
}

#[test]
fn stops_until_the_place_is_confirmed_when_the_files_change() {
    let library = tempfile::tempdir().unwrap();
    make_tone(library.path(), "Book/2.mp3", 10, &[]);
    let mut setup = Setup::new(library.path());
    setup.next("book", 3_000).unwrap();
    assert!(!setup.app.list(|_| ()).unwrap().books[0].files_changed);
    make_tone(library.path(), "Book/1.mp3", 10, &[]);

    // It does not matter that `list` sees the change first, or how often anything runs.
    for _ in 0..2 {
        assert!(setup.app.list(|_| ()).unwrap().books[0].files_changed);
        assert_needs_checking(&mut setup, "book", 3_000);
        assert_needs_checking(&mut setup, "book", 3_000);
    }
    setup.app = App::open(Some(setup.dir.path().join("data"))).unwrap();
    assert_needs_checking(&mut setup, "book", 3_000);
    assert!(setup.app.list(|_| ()).unwrap().books[0].files_changed);

    // A place that is refused confirms nothing.
    let past_end = Position::from_ms(MINUTE);
    let refused = setup.app.set_position("book", past_end, |_| ());
    assert!(matches!(refused, Err(Error::PastEnd { .. })));
    assert_needs_checking(&mut setup, "book", 3_000);

    // The same place confirms it.
    let same = Position::from_ms(3_000);
    let status = setup.app.set_position("book", same, |_| ()).unwrap();
    assert!(!status.files_changed);
    assert!(!setup.app.list(|_| ()).unwrap().books[0].files_changed);
    let chunk = setup.next("book", 3_000).unwrap().chunk;
    assert_eq!(chunk.start.as_ms(), 3_000);

    // So does another place, even if `set` is the first to see the change.
    make_tone(library.path(), "Book/3.mp3", 10, &[]);
    assert_needs_checking(&mut setup, "book", 6_000);
    make_tone(library.path(), "Book/4.mp3", 10, &[]);
    let other = Position::from_ms(13_000);
    setup.app.set_position("book", other, |_| ()).unwrap();
    let chunk = setup.next("book", 3_000).unwrap().chunk;
    assert_eq!(chunk.start.as_ms(), 13_000);

    // A book that disappears keeps its place.
    let id = setup.app.list(|_| ()).unwrap().books[0].id;
    std::fs::rename(library.path().join("Book"), library.path().join(".gone")).unwrap();
    let listing = setup.app.list(|_| ()).unwrap();
    assert_eq!(
        listing.missing,
        [MissingBook {
            id,
            title: "Book".to_owned(),
            position: Position::from_ms(16_000),
            is_current: true,
        }]
    );
}

/// They go to a place in the old files, which says nothing about the new ones.
#[test]
fn undo_and_listened_do_not_confirm_the_place() {
    let library = tempfile::tempdir().unwrap();
    make_tone(library.path(), "Book/2.mp3", 10, &[]);
    let mut setup = Setup::new(library.path());
    setup.next("book", 3_000).unwrap();
    setup.next("book", 3_000).unwrap();
    make_tone(library.path(), "Book/1.mp3", 10, &[]);
    assert_needs_checking(&mut setup, "book", 6_000);

    let heard = Length::from_ms(1_000);
    setup.app.listened(Some("book"), heard).unwrap();
    assert_needs_checking(&mut setup, "book", 4_000);
    setup.app.undo(Some("book")).unwrap();
    assert_needs_checking(&mut setup, "book", 3_000);
    // The start is the start in any files, so there is nothing left to check.
    setup.app.undo(Some("book")).unwrap();
    assert!(!setup.app.list(|_| ()).unwrap().books[0].files_changed);
    assert_eq!(setup.next("book", 3_000).unwrap().chunk.end.as_ms(), 3_000);
    assert_eq!(setup.next("book", 3_000).unwrap().chunk.end.as_ms(), 6_000);
}

#[test]
fn changes_that_cannot_move_the_place_need_no_checking() {
    let library = tempfile::tempdir().unwrap();
    make_tone(library.path(), "Book/2.mp3", 10, &[]);
    let mut setup = Setup::new(library.path());

    // At the start there is no place to lose.
    assert_eq!(setup.position("Book"), 0);
    make_tone(library.path(), "Book/1.mp3", 10, &[]);
    assert!(!setup.app.list(|_| ()).unwrap().books[0].files_changed);
    setup.next("book", 3_000).unwrap();

    // A new date alone.
    let file = std::fs::File::options()
        .write(true)
        .open(library.path().join("Book/1.mp3"))
        .unwrap();
    let old_date = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    file.set_modified(old_date).unwrap();
    drop(file);
    let mut measured = 0;
    let listing = setup.app.list(|_| measured += 1).unwrap();
    assert_eq!(measured, 1, "the new date should be noticed");
    assert!(!listing.books[0].files_changed);
    setup.next("book", 3_000).unwrap();

    // A new name.
    let rename = |from: &str, to: &str| {
        std::fs::rename(library.path().join(from), library.path().join(to)).unwrap();
    };
    rename("Book", "Renamed");
    let book = setup.app.list(|_| ()).unwrap().books.remove(0);
    assert!(book.moved && !book.files_changed);
    setup.next("renamed", 3_000).unwrap();

    // But moving a book does not confirm its place either.
    make_tone(library.path(), "Renamed/3.mp3", 10, &[]);
    assert_needs_checking(&mut setup, "renamed", 9_000);
    rename("Renamed", "Again");
    let book = setup.app.list(|_| ()).unwrap().books.remove(0);
    assert!(book.moved && book.files_changed);
    assert_needs_checking(&mut setup, "again", 9_000);
}

/// Some M4B files have many tiny holes in them. They must not add up.
#[test]
fn small_gaps_in_a_file_do_not_shorten_the_chunk() {
    let library = tempfile::tempdir().unwrap();
    let whole = library.path().join(".whole.m4a");
    let book = library.path().join("Book.m4a");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "anoisesrc=d=60:a=0.3",
        whole.to_str().unwrap(),
    ]);
    let drop_packets = "noise=drop='between(mod(n,200),100,102)'";
    ffmpeg(&[
        "-i",
        whole.to_str().unwrap(),
        "-c",
        "copy",
        "-bsf:a",
        drop_packets,
        book.to_str().unwrap(),
    ]);

    let mut setup = Setup::new(library.path());
    let exported = setup.next("book", 55_000).unwrap();
    let chunk = decode(&exported.chunk.files[0]);
    let length_ms = (chunk.len() * 1000 / RATE) as u64;
    assert!(length_ms.abs_diff(55_000) < 100, "{length_ms}");
    assert_same_audio(&chunk, 50_000, &decode(&whole), 50_000);
}

#[test]
fn a_split_workout_plays_like_one_file() {
    let mut setup = Setup::new(&fixtures());
    let start = Position::from_ms(7 * MINUTE);
    setup.app.set_position("art of war", start, |_| ()).unwrap();
    let mut progress = Vec::new();
    // The second part crosses from the first source file into the second.
    let exported = setup
        .app
        .export_next(
            Some("art of war"),
            Some(Length::from_ms(3 * MINUTE + 40_000)),
            &ExportOptions {
                part_length: Some(Length::from_ms(MINUTE)),
                ..EXACT
            },
            &CancelToken::new(),
            |_| (),
            |done| progress.push(done),
        )
        .unwrap();
    assert!(progress.is_sorted(), "{progress:?}");
    assert_eq!(setup.position("The Art of War"), 10 * MINUTE + 40_000);

    let files = &exported.chunk.files;
    assert_eq!(files.len(), 4);
    let name = "The Art of War - 001 - 00h07m00s-00h10m40s - part 02 of 04.mp3";
    assert_eq!(files[1].file_name().unwrap(), name);
    let outputs = std::fs::read_dir(setup.dir.path().join("out")).unwrap();
    assert_eq!(outputs.count(), 4);

    let folder = fixtures().join("The Art of War");
    let mut source = decode(&folder.join("art_of_war_01-02_sun_tzu_64kb.mp3"));
    source.extend(decode(&folder.join("art_of_war_03-04_sun_tzu_64kb.mp3")));
    for (index, file) in files.iter().enumerate() {
        let part = decode(file);
        let from = (7 + index as u64) * MINUTE;
        let length = if index == 3 { 40_000 } else { MINUTE };
        assert!(((part.len() * 1000 / RATE) as u64).abs_diff(length) < 100);
        assert_same_audio(&part, 500, &source, from + 500);
        assert_same_audio(&part, length - 3_500, &source, from + length - 3_500);
    }
}

/// How loud the 200 ms around a moment are, compared with the whole minute around it.
fn relative_loudness(audio: &[f32], ms: u64) -> f32 {
    let at = |ms: u64| (ms as usize * RATE / 1000).min(audio.len());
    let power = |samples: &[f32]| samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    let here = power(&audio[at(ms - 100)..at(ms + 100)]);
    (here / power(&audio[at(ms.saturating_sub(30_000))..at(ms + 30_000)])).sqrt()
}

#[test]
fn chunks_and_parts_end_at_pauses_by_default() {
    // The first book is a clean recording. The second has loud background noise.
    for (title, file, limit) in [
        (
            "the_velveteen_rabbit_williams_64kb",
            "the_velveteen_rabbit_williams_64kb.mp3",
            0.05,
        ),
        (
            "The Art of War",
            "The Art of War/art_of_war_01-02_sun_tzu_64kb.mp3",
            0.5,
        ),
    ] {
        let source = decode(&fixtures().join(file));
        let mut setup = Setup::new(&fixtures());
        let options = ExportOptions {
            part_length: Some(Length::from_ms(2 * MINUTE)),
            ..ExportOptions::default()
        };
        let mut from = 0;
        for _ in 0..2 {
            let exported = setup.next_with(title, 4 * MINUTE, &options).unwrap();
            assert_eq!(exported.chunk.start.as_ms(), from);
            let mut cut = from;
            for file in &exported.chunk.files {
                let length = (decode(file).len() * 1000 / RATE) as u64;
                assert!(length.abs_diff(2 * MINUTE) <= 60_000, "{length}");
                cut += length;
                if cut + 1_000 < source.len() as u64 * 1000 / RATE as u64 {
                    let loudness = relative_loudness(&source, cut);
                    assert!(loudness < limit, "{title} at {cut} ms: {loudness}");
                }
            }
            from = exported.chunk.end.as_ms();
            assert!(cut.abs_diff(from) < 300);
        }
    }
}

#[test]
fn a_pause_ending_never_leaves_a_scrap_of_the_book() {
    let mut setup = Setup::new(&fixtures());
    let total = setup
        .app
        .set_position("art of war", Position::START, |_| ());
    let near_end = total.unwrap().total.as_ms() - 5 * MINUTE;
    let near_end = Position::from_ms(near_end);
    setup
        .app
        .set_position("art of war", near_end, |_| ())
        .unwrap();
    // Stopping on time would leave 20 seconds.
    let exported = setup
        .next_with("art of war", 5 * MINUTE - 20_000, &ExportOptions::default())
        .unwrap();
    assert!(exported.is_end_of_book());
}

#[test]
fn speed_fills_the_workout_with_more_of_the_book() {
    let mut setup = Setup::new(&fixtures());
    for (percent, book_ms) in [(150, 90_000), (250, 150_000), (75, 45_000)] {
        let options = ExportOptions {
            speed: Speed::from_percent(percent).unwrap(),
            ..EXACT
        };
        let chunk = setup
            .next_with("art of war", MINUTE, &options)
            .unwrap()
            .chunk;
        assert_eq!(chunk.end.since(chunk.start).as_ms(), book_ms);
        let length = (decode(&chunk.files[0]).len() * 1000 / RATE) as u64;
        assert!(length.abs_diff(MINUTE) < 200, "{percent}%: {length}");
        // Half of the workout is half of that part of the book.
        let heard = Length::from_ms(MINUTE / 2);
        let (_, position) = setup.app.listened(Some("the art of war"), heard).unwrap();
        assert_eq!(position.since(chunk.start).as_ms(), book_ms / 2);
    }
}

/// At high speeds a cut may move a long way through the book. It must not pass the end.
#[test]
fn a_fast_split_workout_has_no_empty_or_tiny_parts() {
    let folder = fixtures().join("The Art of War");
    let mut source = Vec::new();
    for name in ["01-02", "03-04", "05-06"] {
        source.extend(decode(
            &folder.join(format!("art_of_war_{name}_sun_tzu_64kb.mp3")),
        ));
    }
    let mut setup = Setup::new(&fixtures());
    let options = ExportOptions {
        part_length: Some(Length::from_ms(2 * MINUTE)),
        speed: Speed::from_percent(300).unwrap(),
        ..ExportOptions::default()
    };
    // The first used to fail, because the last cut moved past the end of the chunk. In the
    // second, the best pause for the last cut would leave a part under 30 s.
    for (start, length) in [(0, 250_000), (7 * MINUTE, 270_000)] {
        setup
            .app
            .set_position("art of war", Position::from_ms(start), |_| ())
            .unwrap();
        let exported = setup.next_with("art of war", length, &options).unwrap();
        let chunk = exported.chunk;
        assert!(chunk.files.len() > 1);
        assert_eq!(setup.position("The Art of War"), chunk.end.as_ms());
        let mut cut = start;
        for file in &chunk.files {
            let length = (decode(file).len() * 1000 / RATE) as u64;
            assert!(length > 29_800, "{length}");
            cut += 3 * length;
            let loudness = relative_loudness(&source, cut);
            // The background noise alone reaches 0.55 in places.
            assert!(loudness < 0.6, "cut at {cut} ms: {loudness}");
        }
        assert!(cut.abs_diff(chunk.end.as_ms()) < 600, "{cut}");
    }
}

#[test]
fn rewind_repeats_the_end_of_the_last_chunk() {
    let mut setup = Setup::new(&fixtures());
    let options = ExportOptions {
        rewind: Some(Length::from_ms(10_000)),
        ..EXACT
    };
    // There is nothing to repeat at the start of the book.
    let first = setup.next_with("art of war", MINUTE, &options).unwrap();
    assert_eq!(first.chunk.start, Position::START);
    let second = setup.next_with("art of war", MINUTE, &options).unwrap();
    assert_eq!(second.chunk.start.as_ms(), 50_000);
    assert_eq!(second.chunk.end.as_ms(), 2 * MINUTE);
    setup.app.undo(Some("the art of war")).unwrap();
    assert_eq!(setup.position("The Art of War"), MINUTE);

    // Normally the repeated piece starts at a pause as well.
    let title = "the_velveteen_rabbit_williams_64kb";
    let source = decode(&fixtures().join(format!("{title}.mp3")));
    let options = ExportOptions {
        rewind: options.rewind,
        ..ExportOptions::default()
    };
    let first = setup.next_with(title, 2 * MINUTE, &options).unwrap().chunk;
    let second = setup.next_with(title, 2 * MINUTE, &options).unwrap().chunk;
    let repeated = first.end.since(second.start).as_ms();
    assert!((5_000..=15_000).contains(&repeated), "{repeated}");
    assert!(relative_loudness(&source, second.start.as_ms()) < 0.05);
}

#[test]
fn a_moved_book_keeps_its_place_and_history() {
    let library = tempfile::tempdir().unwrap();
    let make = |name: &str, seconds: u32| {
        let source = format!("sine=d={seconds}");
        let path = library.path().join(name);
        ffmpeg(&["-f", "lavfi", "-i", &source, path.to_str().unwrap()]);
    };
    make("Book.mp3", 20);
    make("Other.mp3", 30);
    let mut setup = Setup::new(library.path());
    setup.next("book", 5_000).unwrap();
    setup.next("other", 6_000).unwrap();

    let shelf = library.path().join("Author/New Name");
    std::fs::create_dir_all(&shelf).unwrap();
    // The copy is seen while the original is still there, so it is a separate book.
    std::fs::copy(library.path().join("Book.mp3"), shelf.join("1.mp3")).unwrap();
    assert_eq!(setup.position("New Name"), 0);
    std::fs::remove_file(library.path().join("Book.mp3")).unwrap();

    let listing = setup.app.list(|_| ()).unwrap();
    assert!(listing.missing.is_empty(), "{:?}", listing.missing);
    let book = &listing.books[0];
    assert_eq!((book.title.as_str(), book.moved), ("New Name", true));
    assert_eq!(book.position.as_ms(), 5_000);
    assert_eq!(setup.position("Other"), 6_000);

    let next = setup.next("new name", 5_000).unwrap().chunk;
    assert_eq!((next.number, next.start.as_ms()), (2, 5_000));
    setup.app.undo(Some("new name")).unwrap();
    setup.app.undo(Some("new name")).unwrap();
    assert_eq!(setup.position("New Name"), 0);
}

/// Makes a tone in `library`, with tags such as `album=Name`.
fn make_tone(library: &Path, name: &str, seconds: u32, tags: &[&str]) {
    let path = library.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let source = format!("sine=d={seconds}");
    let mut args = vec!["-f", "lavfi", "-i", &source];
    args.extend(tags.iter().flat_map(|tag| ["-metadata", tag]));
    args.push(path.to_str().unwrap());
    ffmpeg(&args);
}

fn titles(setup: &mut Setup) -> Vec<String> {
    let listing = setup.app.list(|_| ()).unwrap();
    assert!(listing.problems.is_empty(), "{:?}", listing.problems);
    listing.books.into_iter().map(|book| book.title).collect()
}

fn output_name(exported: &Exported) -> String {
    let name = exported.chunk.files[0].file_name().unwrap();
    name.to_str().unwrap().to_owned()
}

#[test]
fn books_with_the_same_name_can_each_be_used() {
    let library = tempfile::tempdir().unwrap();
    make_tone(library.path(), "Series A/CD1/1.mp3", 20, &[]);
    make_tone(library.path(), "Series B/CD1/1.mp3", 30, &[]);
    let mut setup = Setup::new(library.path());

    // This works before anything was listed or measured.
    let a = setup.next("Series A", 5_000).unwrap();
    assert_eq!(a.title, "CD1 (Series A)");
    let b = setup.next("series b/cd1", 5_000).unwrap();
    assert_ne!(output_name(&a), output_name(&b));
    assert!(a.chunk.files[0].is_file() && b.chunk.files[0].is_file());
    match setup.next("cd1", 5_000) {
        Err(Error::AmbiguousBook { titles, .. }) => {
            assert_eq!(titles, ["CD1 (Series A)", "CD1 (Series B)"]);
        }
        other => panic!("{other:?}"),
    }

    let listed = titles(&mut setup);
    assert_eq!(listed, ["CD1 (Series A)", "CD1 (Series B)"]);
    for (title, total) in listed.iter().zip([20_000, 30_000]) {
        let start = Position::from_ms(1_000);
        let status = setup
            .app
            .set_position(title.as_str(), start, |_| ())
            .unwrap();
        assert!(status.total.as_ms().abs_diff(total) < 100);
        assert_eq!(status.title, *title);
        assert_eq!(setup.next(title, 5_000).unwrap().title, *title);
        let heard = Length::from_ms(2_000);
        let (shown, position) = setup.app.listened(title.as_str(), heard).unwrap();
        assert_eq!((shown, position.as_ms()), (title.clone(), 3_000));
        assert_eq!(setup.app.undo(title.as_str()).unwrap().0, *title);
        assert_eq!(setup.position(title), 1_000);
    }

    // A missing book is told apart as well, and undo works without the library.
    let hidden = library.path().join(".hidden");
    std::fs::rename(library.path().join("Series A"), &hidden).unwrap();
    let listing = setup.app.list(|_| ()).unwrap();
    assert_eq!(listing.missing[0].title, "CD1 (Series A)");
    assert_eq!(listing.books[0].title, "CD1 (Series B)");
    assert_eq!(setup.next("cd1", 1_000).unwrap().title, "CD1 (Series B)");
    std::fs::remove_dir_all(library.path()).unwrap();
    assert_eq!(setup.app.undo(Some("CD1 (Series A)")).unwrap().1.number, 1);
}

#[test]
fn disc_folders_play_as_one_book() {
    let library = tempfile::tempdir().unwrap();
    // Each disc counts from 1, and only the tags give the order within the second.
    for (name, seconds, track) in [
        ("Book/CD1/a.mp3", 5, "track=1"),
        ("Book/CD1/b.mp3", 6, "track=2"),
        ("Book/CD 2/z.mp3", 7, "track=1"),
        ("Book/CD 2/y.mp3", 8, "track=2"),
        ("Series/Book 1/1.mp3", 5, "track=1"),
        ("Series/Book 2/1.mp3", 5, "track=1"),
    ] {
        make_tone(library.path(), name, seconds, &[track]);
    }
    let mut setup = Setup::new(library.path());
    let listing = setup.app.list(|_| ()).unwrap();
    let titles: Vec<_> = listing.books.iter().map(|b| b.title.as_str()).collect();
    assert_eq!(titles, ["Book", "Book 1", "Book 2"]);
    let files: Vec<_> = listing.books[0]
        .files
        .iter()
        .map(|file| file.replace('\\', "/"))
        .collect();
    assert_eq!(
        files,
        [
            "Book/CD1/a.mp3",
            "Book/CD1/b.mp3",
            "Book/CD 2/z.mp3",
            "Book/CD 2/y.mp3"
        ]
    );
    assert!(listing.books[0].total.as_ms().abs_diff(26_000) < 300);
    let chunk = setup.next("book", 20_000).unwrap().chunk;
    assert_eq!(chunk.end.as_ms(), 20_000);
}

/// The place in one disc says nothing about the place in the joined book.
#[test]
fn a_place_in_a_disc_is_not_given_to_the_joined_book() {
    let library = tempfile::tempdir().unwrap();
    make_tone(library.path(), "Book/CD1/1.mp3", 10, &[]);
    let mut setup = Setup::new(library.path());
    setup.next("cd1", 5_000).unwrap();
    make_tone(library.path(), "Book/CD2/1.mp3", 10, &[]);
    let listing = setup.app.list(|_| ()).unwrap();
    assert_eq!(listing.books.len(), 1);
    assert_eq!(listing.books[0].title, "Book");
    assert_eq!(listing.books[0].position, Position::START);
    let kept = MissingBook {
        id: listing.missing[0].id,
        title: "CD1".to_owned(),
        position: Position::from_ms(5_000),
        is_current: true,
    };
    assert_eq!(listing.missing, [kept]);

    // Nor does it go to an identical disc elsewhere, as this one did not move.
    let copy = library.path().join("Other");
    std::fs::create_dir(&copy).unwrap();
    std::fs::copy(library.path().join("Book/CD1/1.mp3"), copy.join("1.mp3")).unwrap();
    assert_eq!(setup.position("Other"), 0);
    let listing = setup.app.list(|_| ()).unwrap();
    assert_eq!(listing.missing.len(), 1);
}

#[test]
fn album_tags_give_titles_when_every_file_agrees() {
    let library = tempfile::tempdir().unwrap();
    for (name, tags) in [
        ("same/1.mp3", &["album=The  Album "][..]),
        ("same/2.mp3", &["album=The Album"]),
        ("different/1.mp3", &["album=One"]),
        ("different/2.mp3", &["album=Two"]),
        ("partial/1.mp3", &["album=One"]),
        ("partial/2.mp3", &[]),
        ("loose.mp3", &["album=Loose Album"]),
    ] {
        make_tone(library.path(), name, 5, tags);
    }
    let mut setup = Setup::new(library.path());
    // The first query already uses the same title as the list.
    let first = setup.next("the album", 1_000).unwrap();
    assert_eq!(first.title, "The Album");
    assert!(output_name(&first).starts_with("The Album - 001 - "));
    let expected = ["different", "Loose Album", "partial", "The Album"];
    assert_eq!(titles(&mut setup), expected);
    // The folder name still works, through the path.
    assert_eq!(setup.next("same", 1_000).unwrap().title, "The Album");

    // A changed tag changes the title, and the book keeps its place.
    for name in ["same/1.mp3", "same/2.mp3"] {
        make_tone(library.path(), name, 5, &["album=A Much Longer Album"]);
    }
    assert!(titles(&mut setup).contains(&"A Much Longer Album".to_owned()));
    assert_eq!(setup.position("A Much Longer Album"), 2_000);
    setup.app.undo(Some("a much longer album")).unwrap();
    assert_eq!(setup.position("A Much Longer Album"), 1_000);
}

#[test]
fn different_books_never_share_an_output_file() {
    let library = tempfile::tempdir().unwrap();
    let long = "A long title ".repeat(6);
    // These are different titles, but the same once shortened or made safe.
    let names = [
        format!("{long}one"),
        format!("{long}two"),
        "x/1.mp3".into(),
        "y/1.mp3".into(),
    ];
    make_tone(library.path(), &format!("{}/1.mp3", names[0]), 5, &[]);
    make_tone(library.path(), &format!("{}/1.mp3", names[1]), 5, &[]);
    make_tone(library.path(), &names[2], 5, &["album=What?"]);
    make_tone(library.path(), &names[3], 5, &["album=what*"]);
    let mut setup = Setup::new(library.path());
    let mut outputs = std::collections::HashSet::new();
    for title in titles(&mut setup) {
        let exported = setup.next(&title, 2_000).unwrap();
        assert!(outputs.insert(output_name(&exported).to_lowercase()));
    }
    assert_eq!(outputs.len(), 4);
    let files = std::fs::read_dir(setup.dir.path().join("out")).unwrap();
    assert_eq!(files.count(), 4);

    // A new book cannot take the name of one that is gone.
    let old = library.path().join("x");
    std::fs::remove_dir_all(&old).unwrap();
    make_tone(library.path(), "z/1.mp3", 9, &["album=What?"]);
    let exported = setup.next("z", 2_000).unwrap();
    assert!(outputs.insert(output_name(&exported).to_lowercase()));
}

const ALL: CleanOptions = CleanOptions {
    include_last: true,
    dry_run: false,
};

fn file_names(files: &[PathBuf]) -> Vec<String> {
    let name = |path: &PathBuf| path.file_name().unwrap().to_str().unwrap().to_owned();
    files.iter().map(name).collect()
}

fn cleaned_names(cleaned: &Cleaned) -> Vec<String> {
    assert!(cleaned.failed.is_empty(), "{:?}", cleaned.failed);
    let paths: Vec<_> = cleaned.files.iter().map(|f| f.path.clone()).collect();
    file_names(&paths)
}

/// A library with two five-minute books.
fn two_books() -> (TempDir, Setup) {
    let library = tempfile::tempdir().unwrap();
    make_tone(library.path(), "One.mp3", 300, &[]);
    make_tone(library.path(), "Two.mp3", 300, &[]);
    let setup = Setup::new(library.path());
    (library, setup)
}

#[test]
fn clean_keeps_only_the_last_chunk_and_the_history() {
    let (_library, mut setup) = two_books();
    let split = ExportOptions {
        part_length: Some(Length::from_ms(MINUTE)),
        ..EXACT
    };
    let first = setup.next_with("one", 2 * MINUTE, &split).unwrap().chunk;
    let second = setup.next_with("one", 2 * MINUTE, &split).unwrap().chunk;
    let undone = setup.next("one", 5_000).unwrap().chunk;
    setup.app.undo(Some("one")).unwrap();
    assert_eq!((first.files.len(), second.files.len()), (2, 2));
    // Not recorded, so it is never touched, whatever it is called.
    let stranger = "One - 009 - 00h00m00s-00h00m05s.mp3";
    std::fs::write(setup.dir.path().join("out").join(stranger), "mine").unwrap();

    let wanted = file_names(&[first.files.clone(), undone.files.clone()].concat());
    let before = setup.outputs();
    let dry_run = CleanOptions {
        dry_run: true,
        ..CleanOptions::default()
    };
    let size: u64 = [&first.files[..], &undone.files[..]]
        .concat()
        .iter()
        .map(|file| file.metadata().unwrap().len())
        .sum();
    let would = setup.app.clean(None, dry_run).unwrap();
    assert_eq!(cleaned_names(&would), wanted);
    assert_eq!(would.total_bytes(), size);
    assert_eq!(setup.outputs(), before);

    let cleaned = setup.clean(None);
    assert_eq!(cleaned.files, would.files);
    let mut left = file_names(&second.files);
    left.push(stranger.into());
    left.sort();
    assert_eq!(setup.outputs(), left);
    assert!(setup.clean(None).files.is_empty());

    // Places and corrections work as before, for the kept chunk and for cleaned ones.
    assert_eq!(setup.position("One"), 4 * MINUTE);
    let heard = Length::from_ms(5_000);
    assert_eq!(
        setup.app.listened(Some("one"), heard).unwrap().1.as_ms(),
        2 * MINUTE + 5_000
    );
    let cleaned = setup.app.clean(None, ALL).unwrap();
    assert_eq!(cleaned_names(&cleaned), file_names(&second.files));
    assert_eq!(setup.outputs(), [stranger]);
    assert_eq!(setup.position("One"), 2 * MINUTE + 5_000);
    assert_eq!(setup.app.undo(Some("one")).unwrap().1, second);
    assert_eq!(setup.position("One"), 2 * MINUTE);
    assert_eq!(
        setup.app.listened(Some("one"), heard).unwrap().1.as_ms(),
        5_000
    );
    assert_eq!(setup.app.undo(Some("one")).unwrap().1, first);
    assert_eq!(setup.position("One"), 0);
}

#[test]
fn clean_keeps_a_file_that_was_exported_again_after_undo() {
    let (_library, mut setup) = two_books();
    // The second time, the undone file was cleaned before it was made again.
    for clean_between in [false, true] {
        let undone = setup.next("one", 5_000).unwrap().chunk;
        setup.app.undo(Some("one")).unwrap();
        if clean_between {
            assert_eq!(cleaned_names(&setup.clean(None)), file_names(&undone.files));
        }
        let current = setup.next("one", 5_000).unwrap().chunk;
        assert_eq!(current.files, undone.files);
        assert!(setup.clean(None).files.is_empty());
        assert!(setup.clean(Some("one")).files.is_empty());
        assert!(current.files[0].is_file());

        // Once it is not the last chunk, the file goes, and is counted once.
        setup.next("one", 5_000).unwrap();
        assert_eq!(
            cleaned_names(&setup.clean(None)),
            file_names(&current.files)
        );
        let last = setup.app.undo(Some("one")).unwrap().1;
        setup.app.undo(Some("one")).unwrap();
        assert_eq!(cleaned_names(&setup.clean(None)), file_names(&last.files));
        assert_eq!(setup.position("One"), 0);
    }
}

#[test]
fn clean_can_be_limited_to_one_book() {
    let (library, mut setup) = two_books();
    let mut files = Vec::new();
    for book in ["one", "two"] {
        for _ in 0..2 {
            files.extend(setup.next(book, 5_000).unwrap().chunk.files);
        }
    }
    let names = file_names(&files);
    let cleaned = setup.clean(Some("one"));
    assert_eq!(cleaned.title.as_deref(), Some("One"));
    assert_eq!(cleaned_names(&cleaned), names[..1]);
    assert_eq!(setup.outputs(), names[1..]);
    assert!(matches!(
        setup.app.clean(Some(BookRef::Named("three")), ALL),
        Err(Error::NoSuchBook(_))
    ));

    // A book that is gone, even once it is back at the start and no longer listed.
    std::fs::remove_file(library.path().join("Two.mp3")).unwrap();
    assert_eq!(cleaned_names(&setup.clean(Some("two"))), names[2..3]);
    setup.app.undo(Some("two")).unwrap();
    setup.app.undo(Some("two")).unwrap();
    assert_eq!(cleaned_names(&setup.clean(Some("two"))), names[3..]);
    assert_eq!(setup.outputs(), names[1..2]);
}

#[test]
fn clean_skips_files_that_are_gone_and_reports_folders_that_are() {
    let (_library, mut setup) = two_books();
    let gone = setup.next("one", 5_000).unwrap().chunk;
    let old = setup.next("one", 5_000).unwrap().chunk;
    setup.next("one", 5_000).unwrap();
    std::fs::remove_file(&gone.files[0]).unwrap();
    assert_eq!(cleaned_names(&setup.clean(None)), file_names(&old.files));

    // Like a drive that is unplugged, while another output folder is there.
    let out = setup.dir.path().join("out");
    let away = setup.dir.path().join("away");
    let mut settings = setup.app.settings().unwrap();
    settings.output_dir = Some(setup.dir.path().join("out 2"));
    setup.app.save_settings(settings).unwrap();
    let here = setup.next("one", 5_000).unwrap().chunk;
    std::fs::rename(&out, &away).unwrap();
    let cleaned = setup.app.clean(None, ALL).unwrap();
    // Reported once for the folder, not for each file.
    assert!(matches!(&cleaned.failed[..], [Error::MissingFolder(dir)] if *dir == out));
    assert_eq!(cleaned.files.len(), 1);
    assert!(!here.files[0].exists());

    // Once it is back, its files are cleaned after all.
    std::fs::rename(&away, &out).unwrap();
    assert_eq!(cleaned_names(&setup.clean(None)).len(), 1);
    assert!(setup.outputs().is_empty());
    assert_eq!(setup.position("One"), 20_000);
}

#[cfg(unix)]
#[test]
fn clean_reports_a_file_that_it_may_not_delete() {
    use std::os::unix::fs::PermissionsExt;

    let (_library, mut setup) = two_books();
    let locked = setup.next("one", 5_000).unwrap().chunk;
    let mut settings = setup.app.settings().unwrap();
    settings.output_dir = Some(setup.dir.path().join("out 2"));
    setup.app.save_settings(settings).unwrap();
    let other = setup.next("one", 5_000).unwrap().chunk;
    let out = setup.dir.path().join("out");
    let allow = |mode| std::fs::set_permissions(&out, PermissionsExt::from_mode(mode)).unwrap();
    allow(0o555);
    let cleaned = setup.app.clean(None, ALL).unwrap();
    allow(0o755);
    assert!(matches!(&cleaned.failed[..], [Error::Io { path, .. }] if *path == locked.files[0]));
    assert_eq!(cleaned.files.len(), 1);
    assert!(locked.files[0].is_file() && !other.files[0].exists());
    assert_eq!(cleaned_names(&setup.clean(None)), file_names(&locked.files));
}

/// Exports from the current book.
fn next_current(setup: &mut Setup, ms: Option<u64>) -> Result<Exported, Error> {
    let length = ms.map(Length::from_ms);
    let cancel = CancelToken::new();
    setup
        .app
        .export_next(None, length, &EXACT, &cancel, |_| (), |_| ())
}

fn current_titles(setup: &mut Setup) -> Vec<String> {
    let mut books = setup.app.list(|_| ()).unwrap().books;
    books.retain(|book| book.is_current);
    books.into_iter().map(|book| book.title).collect()
}

#[test]
fn the_book_used_last_is_the_default() {
    let (_library, mut setup) = two_books();
    assert!(current_titles(&mut setup).is_empty());
    assert!(matches!(
        next_current(&mut setup, Some(5_000)),
        Err(Error::NoCurrentBook)
    ));
    let heard = Length::from_ms(1_000);
    assert!(matches!(
        setup.app.listened(None, heard),
        Err(Error::NoCurrentBook)
    ));
    assert!(matches!(setup.app.undo(None), Err(Error::NoCurrentBook)));

    setup.next("one", 5_000).unwrap();
    assert_eq!(current_titles(&mut setup), ["One"]);
    let next = next_current(&mut setup, Some(5_000)).unwrap();
    assert_eq!(
        (next.title.as_str(), next.chunk.start.as_ms()),
        ("One", 5_000)
    );

    // Matching alone, and commands that fail, change nothing.
    assert_eq!(setup.app.match_book("two").unwrap(), "Two");
    let past_end = Position::from_ms(10 * MINUTE);
    let refused = setup.app.set_position("two", past_end, |_| ());
    assert!(matches!(refused, Err(Error::PastEnd { .. })));
    assert_eq!(current_titles(&mut setup), ["One"]);

    let start = Position::from_ms(MINUTE);
    let status = setup.app.set_position("two", start, |_| ()).unwrap();
    assert!(status.is_current);
    assert_eq!(current_titles(&mut setup), ["Two"]);
    assert_eq!(setup.app.listened(Some("one"), heard).unwrap().0, "One");
    assert_eq!(current_titles(&mut setup), ["One"]);
    setup.next("two", 5_000).unwrap();
    setup.app.undo(Some("one")).unwrap();

    // It survives a restart.
    setup.app = App::open(Some(setup.dir.path().join("data"))).unwrap();
    assert_eq!(current_titles(&mut setup), ["One"]);
    let (title, position) = setup.app.listened(None, heard).unwrap();
    assert_eq!((title.as_str(), position.as_ms()), ("One", 1_000));
    let (title, chunk) = setup.app.undo(None).unwrap();
    assert_eq!((title.as_str(), chunk.number), ("One", 1));
    assert!(matches!(setup.app.undo(None), Err(Error::NoChunks(title)) if title == "One"));
}

#[test]
fn the_default_length_is_used_when_none_is_given() {
    let (_library, mut setup) = two_books();
    setup.next("one", 5_000).unwrap();
    assert!(matches!(
        next_current(&mut setup, None),
        Err(Error::NoDefaultLength)
    ));
    assert_eq!(setup.position("One"), 5_000);

    let mut settings = setup.app.settings().unwrap();
    settings.workout_length = Some(Length::from_ms(10_000));
    setup.app.save_settings(settings).unwrap();
    // It is listening time, like a length that is typed.
    let fast = ExportOptions {
        speed: Speed::from_percent(150).unwrap(),
        ..EXACT
    };
    let cancel = CancelToken::new();
    let next = setup
        .app
        .export_next(None, None, &fast, &cancel, |_| (), |_| ());
    let chunk = next.unwrap().chunk;
    assert_eq!(chunk.end.as_ms(), 20_000);
    assert_eq!(chunk.listening_time().as_ms(), 10_000);
    assert_eq!(
        next_current(&mut setup, Some(1_000)).unwrap().chunk.end,
        Position::from_ms(21_000)
    );
}

#[test]
fn a_current_book_that_is_gone_is_not_replaced_by_another() {
    let library = tempfile::tempdir().unwrap();
    // Not identical, or the other one would count as the same book, moved.
    make_tone(library.path(), "One.mp3", 20, &[]);
    make_tone(library.path(), "Two.mp3", 30, &[]);
    let mut setup = Setup::new(library.path());
    setup.next("one", 5_000).unwrap();
    setup.next("one", 5_000).unwrap();
    let path = library.path().join("One.mp3");
    std::fs::rename(&path, library.path().join(".gone")).unwrap();
    assert!(matches!(
        next_current(&mut setup, Some(5_000)),
        Err(Error::CurrentBookMissing(title)) if title == "One"
    ));
    let listing = setup.app.list(|_| ()).unwrap();
    assert!(listing.missing[0].is_current && !listing.books[0].is_current);
    assert_eq!(listing.books[0].position, Position::START);

    // These do not need the files.
    let heard = Length::from_ms(1_000);
    let (title, position) = setup.app.listened(None, heard).unwrap();
    assert_eq!((title.as_str(), position.as_ms()), ("One", 6_000));
    assert_eq!(setup.app.undo(None).unwrap().0, "One");
    assert_eq!(setup.app.undo(None).unwrap().0, "One");
    // Even back at the start, where it is not listed any more.
    assert!(matches!(setup.app.undo(None), Err(Error::NoChunks(title)) if title == "One"));
    assert!(matches!(
        next_current(&mut setup, Some(5_000)),
        Err(Error::CurrentBookMissing(title)) if title == "One"
    ));

    std::fs::rename(library.path().join(".gone"), &path).unwrap();
    assert_eq!(next_current(&mut setup, Some(5_000)).unwrap().title, "One");
}

#[test]
fn a_moved_book_stays_current() {
    let library = tempfile::tempdir().unwrap();
    make_tone(library.path(), "Book/1.mp3", 20, &[]);
    make_tone(library.path(), "Book/2.mp3", 10, &[]);
    make_tone(library.path(), "Another.mp3", 30, &[]);
    let mut setup = Setup::new(library.path());
    setup.next("book", 3_000).unwrap();
    let rename = |from: &str, to: &str| {
        std::fs::rename(library.path().join(from), library.path().join(to)).unwrap();
    };

    // `next` follows it without `list` having seen the move, and measures nothing else.
    rename("Book", "Renamed");
    let mut measured = Vec::new();
    let next = setup.app.export_next(
        None,
        Some(Length::from_ms(3_000)),
        &EXACT,
        &CancelToken::new(),
        |title| measured.push(title.to_owned()),
        |_| (),
    );
    let next = next.unwrap();
    assert_eq!(measured, ["Renamed"]);
    assert_eq!(
        (next.title.as_str(), next.chunk.start.as_ms()),
        ("Renamed", 3_000)
    );

    rename("Renamed", "Again");
    assert_eq!(current_titles(&mut setup), ["Again"]);
    assert_eq!(setup.app.undo(None).unwrap().0, "Again");
}

#[test]
fn a_current_book_that_needs_checking_is_not_exported() {
    let library = tempfile::tempdir().unwrap();
    make_tone(library.path(), "Book/2.mp3", 10, &[]);
    let mut setup = Setup::new(library.path());
    setup.next("book", 3_000).unwrap();
    make_tone(library.path(), "Book/1.mp3", 10, &[]);
    for _ in 0..2 {
        assert!(matches!(
            next_current(&mut setup, Some(3_000)),
            Err(Error::FilesChanged { title, .. }) if title == "Book"
        ));
    }
    let same = Position::from_ms(3_000);
    setup.app.set_position("book", same, |_| ()).unwrap();
    assert!(next_current(&mut setup, Some(3_000)).is_ok());
}

#[test]
fn books_can_be_found_by_id() {
    let library = tempfile::tempdir().unwrap();
    // The name of one is part of the other's.
    make_tone(library.path(), "One.mp3", 20, &[]);
    make_tone(library.path(), "One more.mp3", 30, &[]);
    let mut setup = Setup::new(library.path());
    let books = setup.app.list(|_| ()).unwrap().books;
    let book = books.iter().find(|book| book.title == "One more").unwrap();
    let id = BookRef::Id(book.id);
    let next = |setup: &mut Setup, id| {
        let length = Some(Length::from_ms(5_000));
        let cancel = CancelToken::new();
        setup
            .app
            .export_next(id, length, &EXACT, &cancel, |_| (), |_| ())
    };

    let start = Position::from_ms(2_000);
    let status = setup.app.set_position(id, start, |_| ()).unwrap();
    assert_eq!((status.id, status.title.as_str()), (book.id, "One more"));
    let exported = next(&mut setup, id).unwrap();
    assert_eq!(
        (exported.title.as_str(), exported.chunk.start),
        ("One more", start)
    );
    // From here on, the other book is the current one each time.
    setup.next("one", 5_000).unwrap();
    let heard = Length::from_ms(1_000);
    assert_eq!(setup.app.listened(id, heard).unwrap().0, "One more");

    // It is followed to a new place.
    let rename = |from: &str, to: &str| {
        std::fs::rename(library.path().join(from), library.path().join(to)).unwrap();
    };
    setup.next("one", 5_000).unwrap();
    rename("One more.mp3", "Moved.mp3");
    let exported = next(&mut setup, id).unwrap();
    assert_eq!(exported.title, "Moved");
    assert_eq!(exported.chunk.start.as_ms(), 3_000);

    // Without its files, it can only be corrected and cleaned.
    rename("Moved.mp3", ".gone");
    let missing = setup.app.list(|_| ()).unwrap().missing;
    assert_eq!(BookRef::Id(missing[0].id), id);
    setup.next("one", 5_000).unwrap();
    assert!(matches!(next(&mut setup, id), Err(Error::BookMissing(title)) if title == "Moved"));
    assert_eq!(setup.app.undo(id).unwrap().0, "Moved");
    assert_eq!(setup.app.undo(id).unwrap().0, "Moved");
    let cleaned = setup.app.clean(Some(id), CleanOptions::default()).unwrap();
    assert_eq!(
        (cleaned.title.as_deref(), cleaned.files.len()),
        (Some("Moved"), 2)
    );

    let unknown = BookRef::Id(i64::MAX);
    assert!(matches!(
        next(&mut setup, unknown),
        Err(Error::UnknownBook(_))
    ));
    assert!(matches!(
        setup.app.undo(unknown),
        Err(Error::UnknownBook(_))
    ));
}

#[test]
fn music_fills_the_workout_and_one_song_more() {
    let library = tempfile::tempdir().unwrap();
    make_tone(library.path(), "Dune.mp3", 60, &[]);
    let mut setup = Setup::new(library.path());
    let dir = setup.dir.path().to_owned();
    let music = dir.join("music");
    for n in 1..=8 {
        make_tone(&music, &format!("Run/{n}.mp3"), 10, &[]);
    }
    make_tone(&music, "Slow/1.flac", 10, &[]);
    make_tone(&music, "Slow/2.mp3", 10, &[]);
    std::fs::write(music.join("Slow/broken.mp3"), "not music").unwrap();
    make_tone(&music, "single.mp3", 10, &[]);
    std::fs::create_dir(dir.join("headphones")).unwrap();
    std::fs::write(dir.join("headphones/mine.mp3"), "mine").unwrap();
    setup
        .app
        .set_headphones(Some(&dir.join("headphones")))
        .unwrap();
    assert!(matches!(
        setup.app.playlists(),
        Err(Error::NotConfigured("music"))
    ));

    let mut settings = setup.app.settings().unwrap();
    settings.music_dir = Some(library.path().into());
    let same = setup.app.save_settings(settings.clone());
    assert!(matches!(same, Err(Error::InvalidSetting(_))));
    // Workouts made inside the music folder are not music.
    settings.music_dir = Some(music.clone());
    settings.output_dir = Some(music.join("Workouts"));
    let saved = setup.app.save_settings(settings).unwrap();
    assert_eq!(setup.app.settings().unwrap(), saved);
    setup.next("dune", 20_000).unwrap();
    let playlists = setup.app.playlists().unwrap().playlists;
    let found: Vec<_> = playlists
        .iter()
        .map(|p| (p.title.as_str(), p.path.as_str(), p.songs.len()))
        .collect();
    assert_eq!(
        found,
        [
            ("Run", "Run", 8),
            ("Slow", "Slow", 3),
            ("Loose songs", "", 1)
        ]
    );

    let mut load = |playlist: &str, seconds| {
        let length = Length::from_secs(seconds);
        let cancel = CancelToken::new();
        let mine = OtherFile {
            path: "mine.mp3".into(),
            bytes: 4,
        };
        if dir.join("headphones/mine.mp3").exists() {
            let refused = setup.app.load_music(playlist, length, &[], &cancel, |_| ());
            assert!(matches!(refused, Err(Error::OtherFiles(files)) if files == [mine.clone()]));
        }
        setup
            .app
            .load_music(playlist, length, &[mine], &cancel, |_| ())
    };
    let on_headphones = || {
        let files = std::fs::read_dir(dir.join("headphones")).unwrap();
        files
            .map(|file| file.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "mp3"))
            .count()
    };
    // Three songs last for 25 seconds.
    let run = load("Run", 25).unwrap();
    assert_eq!(run.loaded.files.len(), 4);
    assert!(run.loaded.files[0].ends_with("Run - 01 of 04.mp3"));
    assert!(!run.is_short && run.length > Length::from_secs(39));
    assert_eq!(on_headphones(), 4);

    let slow = load("Slow", 60).unwrap();
    assert!(slow.is_short);
    assert_eq!(slow.skipped, [music.join("Slow/broken.mp3")]);
    assert_eq!((slow.loaded.files.len(), slow.loaded.removed), (2, 4));
    for file in &slow.loaded.files {
        assert_eq!(&std::fs::read(file).unwrap()[..3], b"ID3");
        assert!(decode(file).len() > 9 * RATE);
    }
    assert_eq!(on_headphones(), 2);
    assert!(matches!(load("Gone", 60), Err(Error::PlaylistMissing)));
    assert_eq!(on_headphones(), 2);

    // The converted song was only needed for copying, and the book did not move.
    assert_eq!(
        std::fs::read_dir(music.join("Workouts")).unwrap().count(),
        1
    );
    assert_eq!(setup.position("Dune"), 20_000);
}
