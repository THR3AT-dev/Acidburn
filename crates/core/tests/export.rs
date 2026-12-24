//! End-to-end tests using real ffmpeg and the LibriVox recordings in `fixtures/`.

use std::path::{Path, PathBuf};
use std::process::Command;

use acidburn_core::{App, Error, Exported, Length, Position, Settings};
use tempfile::TempDir;

const MINUTE: u64 = 60_000;
/// Sample rate for comparisons.
const RATE: usize = 8_000;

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
            part_length: None,
        })
        .unwrap();
        Self { dir, app }
    }

    fn next(&mut self, book: &str, ms: u64) -> Result<Exported, Error> {
        self.app
            .export_next(book, Length::from_ms(ms), None, |_| (), |_| ())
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

fn ffmpeg(args: &[&str]) {
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .status()
        .expect("these tests need ffmpeg");
    assert!(status.success());
}

/// Decodes a whole file.
fn decode(path: &Path) -> Vec<f32> {
    let output = Command::new("ffmpeg")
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
    assert!(matches!(setup.app.undo(book), Err(Error::NoSuchBook(_))));
    setup.next(book, 2 * MINUTE).unwrap();
    setup.next(book, 2 * MINUTE).unwrap();
    assert_eq!(
        setup
            .app
            .listened(book, Length::from_ms(MINUTE))
            .unwrap()
            .1
            .as_ms(),
        3 * MINUTE
    );
    assert!(
        setup
            .app
            .listened(book, Length::from_ms(3 * MINUTE))
            .is_err()
    );
    let third = setup.next(book, MINUTE).unwrap();
    assert_eq!(
        (third.chunk.start.as_ms(), third.chunk.number),
        (3 * MINUTE, 3)
    );
    setup.app.undo(book).unwrap();
    assert_eq!(setup.position("The Art of War"), 3 * MINUTE);
    setup.app.undo(book).unwrap();
    assert_eq!(setup.position("The Art of War"), 2 * MINUTE);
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
    assert!(setup.next("book", 5_000).is_err());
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

#[test]
fn stops_once_when_the_files_change() {
    let library = tempfile::tempdir().unwrap();
    let book = library.path().join("Book");
    std::fs::create_dir(&book).unwrap();
    let make = |name: &str| {
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "sine=d=10",
            book.join(name).to_str().unwrap(),
        ]);
    };
    make("2.mp3");
    let mut setup = Setup::new(library.path());
    setup.next("book", 3_000).unwrap();
    make("1.mp3");
    assert!(matches!(
        setup.next("book", 3_000),
        Err(Error::FilesChanged { .. })
    ));
    assert_eq!(
        setup.next("book", 3_000).unwrap().chunk.start.as_ms(),
        3_000
    );

    // A book that disappears keeps its place.
    std::fs::rename(&book, library.path().join(".gone")).unwrap();
    let listing = setup.app.list(|_| ()).unwrap();
    assert_eq!(
        listing.missing,
        [("Book".to_owned(), Position::from_ms(6_000))]
    );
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
            "art of war",
            Length::from_ms(3 * MINUTE + 40_000),
            Some(Length::from_ms(MINUTE)),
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
