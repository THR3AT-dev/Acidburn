//! Clicks through the real window, without showing it.

use std::path::Path;
use std::time::{Duration, Instant};

use acidburn_core::App;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

use super::*;

const BOOK: &str = "The Art of War";

fn set_up(dir: &Path) {
    let mut app = App::open(Some(dir.join("data"))).unwrap();
    let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/librivox");
    app.save_settings(Settings {
        library_dir: Some(library),
        output_dir: Some(dir.join("out")),
        ..Settings::default()
    })
    .unwrap();
    std::fs::create_dir(dir.join("headphones")).unwrap();
    app.set_headphones(Some(&dir.join("headphones"))).unwrap();
}

fn open(dir: &Path) -> Harness<'static, Window> {
    let data_dir = dir.join("data");
    let mut harness = Harness::builder()
        .with_size([400.0, 600.0])
        .with_pixels_per_point(2.0)
        .build_eframe(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let worker = Worker::start(Some(data_dir), move || ctx.request_repaint());
            Window::new(&cc.egui_ctx, worker)
        });
    settle(&mut harness);
    harness
}

/// Waits until the worker has nothing left to do.
fn settle(harness: &mut Harness<'_, Window>) {
    let start = Instant::now();
    harness.run_steps(3);
    while harness.state().busy.is_some() {
        assert!(start.elapsed() < Duration::from_secs(120), "still busy");
        std::thread::sleep(Duration::from_millis(20));
        harness.run_steps(1);
    }
    harness.run_steps(3);
}

fn click(harness: &mut Harness<'_, Window>, label: &str) {
    harness.get_by_label(label).click();
    settle(harness);
}

fn songs(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("headphones"))
        .unwrap()
        .filter(|entry| {
            let path = entry.as_ref().unwrap().path();
            path.extension().is_some_and(|ext| ext == "mp3")
        })
        .count()
}

/// With `ACIDBURN_SCREENSHOTS` set to a folder, saves what the window looks like there.
fn screenshot(harness: &mut Harness<'_, Window>, name: &str) {
    if let Some(dir) = std::env::var_os("ACIDBURN_SCREENSHOTS") {
        let image = harness.render().unwrap();
        image
            .save(Path::new(&dir).join(format!("{name}.png")))
            .unwrap();
    }
}

#[test]
fn the_whole_loop_works_without_a_terminal() {
    let dir = tempfile::tempdir().unwrap();
    set_up(dir.path());
    let mut harness = open(dir.path());
    screenshot(&mut harness, "start");
    harness.set_size(egui::vec2(941.0, 1030.0));
    harness.run_steps(3);
    screenshot(&mut harness, "tiled");
    harness.set_size(egui::vec2(400.0, 600.0));
    harness.run_steps(3);

    click(&mut harness, "Change book");
    screenshot(&mut harness, "books");
    click(&mut harness, BOOK);
    assert_eq!(harness.state().chosen().unwrap().title, BOOK);

    click(&mut harness, "45 minutes");
    assert_eq!(harness.state().minutes, 45);
    harness.key_press(egui::Key::ArrowLeft);
    harness.run_steps(3);
    assert_eq!(harness.state().minutes, 44);
    click(&mut harness, "30 minutes");

    harness.get_by_label("Send to Headphones").click();
    harness.run_steps(4);
    let start = Instant::now();
    while harness
        .state()
        .busy
        .as_ref()
        .is_some_and(|b| b.done < Some(0.1))
    {
        assert!(start.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(5));
        harness.run_steps(1);
    }
    screenshot(&mut harness, "working");
    settle(&mut harness);
    screenshot(&mut harness, "ready");
    let message = harness.state().message.as_ref().unwrap();
    assert!(!message.is_problem, "{}", message.text);
    assert_eq!(songs(dir.path()), 1);
    harness.get_by_label_contains("Last workout made 20");
    let place = harness.state().chosen().unwrap().position;
    assert!(place > Position::from_ms(29 * MINUTE_MS), "{place}");

    click(&mut harness, "Didn't finish it?");
    harness.state_mut().heard = Some(20);
    harness.run_steps(3);
    screenshot(&mut harness, "heard");
    click(&mut harness, "Save");
    let place = harness.state().chosen().unwrap().position;
    assert_eq!(place, Position::from_ms(20 * MINUTE_MS));

    click(&mut harness, "Change place");
    harness.state_mut().place = Some("0:12:00".into());
    click(&mut harness, "Save place");
    let place = harness.state().chosen().unwrap().position;
    assert_eq!(place, Position::from_ms(12 * MINUTE_MS));

    // A second window goes on with the same book.
    let harness = open(dir.path());
    let book = harness.state().chosen().unwrap();
    assert_eq!((book.title.as_str(), book.position), (BOOK, place));
}

#[test]
fn a_new_user_is_asked_for_the_folders() {
    let dir = tempfile::tempdir().unwrap();
    let mut harness = open(dir.path());
    harness.get_by_label("Set up Acidburn");
    screenshot(&mut harness, "setup");
    let Screen::Settings(draft) = &mut harness.state_mut().screen else {
        panic!("it should ask");
    };
    let library = dir.path().join("books");
    std::fs::create_dir(&library).unwrap();
    draft.settings.library_dir = Some(library);
    draft.settings.output_dir = Some(dir.path().join("out"));
    harness.run_steps(3);
    click(&mut harness, "Save");
    assert!(matches!(harness.state().screen, Screen::Workout));
    // There is nothing in the folder yet.
    harness.get_by_label("Look again");
    screenshot(&mut harness, "empty");
    click(&mut harness, "Settings");
    screenshot(&mut harness, "settings");
}

/// Closing the window in the middle must not move the place.
#[test]
fn closing_the_window_cancels_and_waits() {
    let dir = tempfile::tempdir().unwrap();
    set_up(dir.path());
    let mut harness = open(dir.path());
    let before = harness.state().chosen().unwrap();
    harness.get_by_label("Send to Headphones").click();
    harness.run_steps(3);
    assert!(harness.state().busy.is_some());
    eframe::App::on_exit(harness.state_mut());
    let mut app = App::open(Some(dir.path().join("data"))).unwrap();
    let listing = app.list(|_| ()).unwrap();
    let after = listing.books.iter().find(|book| book.id == before.id);
    assert_eq!(after.unwrap().position, before.position);
    assert_eq!(songs(dir.path()), 0);
}

#[test]
fn music_goes_on_the_headphones_and_the_book_stays_where_it_is() {
    let dir = tempfile::tempdir().unwrap();
    set_up(dir.path());
    let mut harness = open(dir.path());
    let before = harness.state().chosen().unwrap();
    click(&mut harness, "Music");
    screenshot(&mut harness, "music-new");
    harness.get_by_label("Open settings");
    assert!(harness.query_by_label("Send to Headphones").is_none());

    // The recordings are about 10 minutes long, like very slow songs.
    let music = dir.path().join("music");
    let songs_from = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/librivox")
        .join(BOOK);
    let files: Vec<_> = std::fs::read_dir(songs_from)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    for (playlist, count) in [("Easy pace", 2), ("Leg day", 1), ("Long run", files.len())] {
        let folder = music.join(playlist);
        std::fs::create_dir_all(&folder).unwrap();
        for file in &files[..count] {
            std::fs::copy(file, folder.join(file.file_name().unwrap())).unwrap();
        }
    }
    click(&mut harness, "Open settings");
    let Screen::Settings(draft) = &mut harness.state_mut().screen else {
        panic!("it should open the settings");
    };
    draft.settings.music_dir = Some(music);
    harness.run_steps(3);
    screenshot(&mut harness, "music-settings");
    click(&mut harness, "Save");

    click(&mut harness, "Long run");
    click(&mut harness, "30 minutes");
    screenshot(&mut harness, "music");
    click(&mut harness, "Send to Headphones");
    screenshot(&mut harness, "music-ready");
    let message = harness.state().message.as_ref().unwrap();
    assert!(!message.is_problem, "{}", message.text);
    let sent = songs(dir.path());
    assert!((4..files.len()).contains(&sent), "{sent}");

    // Something else that was put there by hand.
    let own = dir.path().join("headphones/My own.mp3");
    std::fs::write(&own, "mine").unwrap();
    click(&mut harness, "Leg day");
    click(&mut harness, "Send to Headphones");
    screenshot(&mut harness, "others");
    click(&mut harness, "Cancel");
    assert_eq!(songs(dir.path()), sent + 1);
    click(&mut harness, "Send to Headphones");
    assert!(own.is_file());
    click(&mut harness, "Delete and send");
    assert!(!own.exists());
    let message = &harness.state().message.as_ref().unwrap().text;
    assert!(message.contains("the whole playlist"), "{message}");
    assert_eq!(songs(dir.path()), 1);

    click(&mut harness, "Audiobook");
    let after = harness.state().chosen().unwrap();
    assert_eq!((after.id, after.position), (before.id, before.position));
}
