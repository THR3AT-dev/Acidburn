#![allow(clippy::unwrap_used, clippy::expect_used)] // The helpers count as code outside tests.

use std::path::Path;
use std::process::{Command, Output};

fn acidburn(data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_acidburn"))
        .env("ACIDBURN_DATA_DIR", data)
        .args(args)
        .output()
        .expect("acidburn should start")
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn prints_its_version() {
    let dir = tempfile::tempdir().unwrap();
    let output = acidburn(dir.path(), &["--version"]);
    assert_eq!(
        stdout(&output).trim(),
        format!("acidburn {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn explains_what_to_do_before_it_is_configured() {
    let dir = tempfile::tempdir().unwrap();
    let output = acidburn(dir.path(), &["list"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("acidburn config --library"));
}

#[test]
fn remembers_the_place_between_runs() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let out = dir.path().join("out");
    let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/librivox");
    let run = |args: &[&str]| stdout(&acidburn(&data, args));

    run(&[
        "config",
        "--library",
        library.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
    ]);
    assert!(run(&["config"]).contains("at a pause"));
    assert!(run(&["config", "--end", "exact"]).contains("exactly on time"));
    run(&["set", "art of war", "1h"]);
    run(&["next", "art of war", "5m"]);
    assert!(run(&["next", "velveteen_rabbit_librivox", "2"]).contains("0:00:00 to 0:02:00"));
    assert!(run(&["next", "art of war", "2m"]).contains("1:05:00 to 1:07:00"));
    assert!(
        out.join("The Art of War - 002 - 01h05m00s-01h07m00s.mp3")
            .is_file()
    );
    let list = run(&["list"]);
    assert!(list.contains("at 1:07:00 of 1:12:17"));
    let last = list
        .lines()
        .find(|line| line.ends_with(", 1:05:00 to 1:07:00"));
    assert!(last.unwrap().contains("last chunk made 20"), "{list}");

    // Splitting is a setting that one workout can override.
    let created = |text: String| text.matches("Created").count();
    assert!(run(&["config", "--split", "1m"]).contains("Split:   0:01:00"));
    assert_eq!(created(run(&["next", "art of war", "2m"])), 2);
    assert_eq!(
        created(run(&["next", "art of war", "2m", "--split", "off"])),
        1
    );
    assert!(run(&["config", "--split", "off"]).contains("Split:   off"));

    assert!(run(&["undo", "art of war"]).contains("acidburn clean"));
    let files = || std::fs::read_dir(&out).unwrap().count();
    let before = files();
    let text = run(&["clean", "art of war", "--dry-run"]);
    assert_eq!(text.matches("Would delete ").count(), 3);
    assert!(text.contains("The Art of War: 3 files, would free "));
    assert_eq!(files(), before);
    let text = run(&["clean"]);
    assert_eq!(text.matches("Deleted ").count(), 3);
    assert!(text.contains("3 files, freed ") && text.contains(" MB"));
    assert_eq!(files(), before - 3);
    assert!(run(&["clean"]).contains("nothing to delete"));
    // The files that are left cannot be found.
    std::fs::rename(&out, dir.path().join("elsewhere")).unwrap();
    let output = acidburn(&data, &["clean", "--all"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("folder is missing"));
    assert!(
        !acidburn(&data, &["config", "--split", "5s"])
            .status
            .success()
    );
}

fn stderr(output: &Output) -> String {
    assert!(!output.status.success());
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn make_tone(library: &Path, name: &str) {
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i", "sine=d=300"])
        .arg(library.join(name))
        .status()
        .expect("these tests need ffmpeg");
    assert!(status.success());
}

#[test]
fn the_book_and_the_length_can_be_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let library = dir.path().join("library");
    std::fs::create_dir(&library).unwrap();
    for name in ["Dune.mp3", "Dracula.mp3", "1984.mp3"] {
        make_tone(&library, name);
    }
    let run = |args: &[&str]| stdout(&acidburn(&data, args));
    let fail = |args: &[&str]| stderr(&acidburn(&data, args));
    let out = dir.path().join("out");
    let (library, out) = (library.to_str().unwrap(), out.to_str().unwrap());
    let text = run(&[
        "config",
        "--library",
        library,
        "--output",
        out,
        "--end",
        "exact",
    ]);
    assert!(text.contains("Length:  not set"));

    // Nothing to go by yet.
    let usage = "there is no current book yet. Say which book you mean: `acidburn";
    for args in [&["next"][..], &["next", "1m"]] {
        assert!(fail(args).contains(&format!("{usage} next <book> <length>`")));
    }
    assert!(fail(&["listened", "1m"]).contains(&format!("{usage} listened <book> <length>`")));
    assert!(fail(&["undo"]).contains(&format!("{usage} undo <book>`")));
    let text = fail(&["next", "dune"]);
    assert!(text.contains("`acidburn next <book> 45m`"), "{text}");
    assert!(text.contains("`acidburn config --length 45m`"), "{text}");

    assert!(run(&["next", "dune", "1m"]).contains("Dune: 0:00:00 to 0:01:00"));
    let text = fail(&["next"]);
    assert!(
        text.contains("there is no default workout length"),
        "{text}"
    );
    assert!(text.contains("`acidburn next 45m`"), "{text}");
    assert!(text.contains("`acidburn config --length 45m`"), "{text}");
    assert!(run(&["next", "30s"]).contains("Dune: 0:01:00 to 0:01:30"));

    assert!(run(&["config", "--length", "20s"]).contains("Length:  0:00:20"));
    assert!(run(&["config"]).contains("Length:  0:00:20"));
    assert!(run(&["next"]).contains("Dune: 0:01:30 to 0:01:50"));
    assert!(run(&["listened", "5s"]).contains("Dune: now at 0:01:35"));
    assert!(run(&["undo"]).contains("Dune: back at 0:01:30"));
    assert!(run(&["next", "dracula"]).contains("Dracula: 0:00:00 to 0:00:20"));
    let text = run(&["list"]);
    assert!(text.contains("Dracula  [current]\n"), "{text}");
    assert_eq!(text.matches("[current]").count(), 1);

    // `set` needs the book, and makes it current.
    assert!(!acidburn(&data, &["set", "1m"]).status.success());
    run(&["set", "dune", "2m"]);
    assert!(run(&["next"]).contains("Dune: 0:02:00 to 0:02:20"));

    // Part of a title or path is not enough for something that reads as a length:
    // "3" is in every ".mp3", and "198" is in "1984".
    run(&["set", "dune", "0"]);
    assert!(run(&["next", "3"]).contains("Dune: 0:00:00 to 0:03:00"));
    assert!(run(&["next", "198"]).contains("Dune: 0:03:00 to 0:05:00"));

    // A whole title wins over a length, which can be written with a unit.
    assert!(run(&["next", "1984"]).contains("1984: 0:00:00 to 0:00:20"));
    assert!(run(&["next", "1984m"]).contains("1984: 0:00:20 to 0:05:00"));

    // Two books match, so it is not read as anything else.
    let text = fail(&["next", "d"]);
    assert!(text.contains("more than one book: Dracula; Dune"), "{text}");
    let text = fail(&["next", "emma"]);
    assert!(text.contains("\"emma\" is not one of your books"), "{text}");
    assert!(text.contains("acidburn list"), "{text}");

    assert!(run(&["config", "--length", "off"]).contains("Length:  not set"));
    assert!(fail(&["next"]).contains("no default workout length"));

    std::fs::remove_file(Path::new(library).join("1984.mp3")).unwrap();
    let text = fail(&["next", "1m"]);
    assert!(text.contains("your current book, \"1984\", is not in the library"));
    assert!(text.contains("`acidburn next <book> <length>`"));
    assert!(run(&["list"]).contains("1984  [current]\n    not in the library"));
}

#[test]
fn errors_say_what_to_type() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let library = dir.path().join("library");
    std::fs::create_dir_all(library.join("Dune")).unwrap();
    make_tone(&library, "Dune/2.mp3");
    let run = |args: &[&str]| stdout(&acidburn(&data, args));
    let fail = |args: &[&str]| stderr(&acidburn(&data, args));
    let out = dir.path().join("out");
    let folders = [library.to_str().unwrap(), out.to_str().unwrap()];
    run(&["config", "--library", folders[0], "--output", folders[1]]);

    let text = fail(&["set", "emma", "0"]);
    assert!(
        text.contains("no book matches \"emma\". Run `acidburn list` to see your books"),
        "{text}"
    );
    run(&["set", "dune", "5m"]);
    let text = fail(&["next", "1m"]);
    assert!(
        text.contains("\"Dune\" is finished. Use `acidburn set` to go back"),
        "{text}"
    );
    run(&["set", "dune", "2m"]);
    make_tone(&library, "Dune/1.mp3");
    let text = fail(&["next", "1m"]);
    assert!(
        text.contains("Nothing was exported. If it is still right, confirm it with")
            && text.contains("`acidburn set <book> 0:02:00`"),
        "{text}"
    );
}

#[test]
fn loads_the_last_workout_onto_the_headphones() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let library = dir.path().join("library");
    let headphones = dir.path().join("headphones");
    std::fs::create_dir(&library).unwrap();
    std::fs::create_dir(&headphones).unwrap();
    make_tone(&library, "Dune.mp3");
    std::fs::write(headphones.join("song.mp3"), "mine").unwrap();
    let run = |args: &[&str]| stdout(&acidburn(&data, args));
    let fail = |args: &[&str]| stderr(&acidburn(&data, args));
    let out = dir.path().join("out");
    let (library, out) = (library.to_str().unwrap(), out.to_str().unwrap());
    run(&["config", "--library", library, "--output", out]);
    assert!(fail(&["load"]).contains("`acidburn config --headphones <folder>`"));
    assert!(fail(&["config", "--headphones", out]).contains("cannot be"));
    let folder = headphones.to_str().unwrap();
    assert!(run(&["config", "--headphones", folder]).contains(&format!("Headphones: {folder}")));
    assert!(fail(&["load"]).contains("`acidburn load <book>`"));
    run(&["set", "dune", "0"]);
    assert!(fail(&["load"]).contains("`acidburn next`"));

    let count = || std::fs::read_dir(&headphones).unwrap().count();
    run(&["next", "2m", "--split", "1m", "--end", "exact"]);
    let text = fail(&["load"]);
    assert!(text.contains("song.mp3") && text.contains("`acidburn load --delete-others`"));
    assert!(headphones.join("song.mp3").is_file());
    let text = run(&["load", "--delete-others"]);
    assert_eq!(text.matches("Loaded ").count(), 2);
    assert!(text.contains("Removed 1 old file"), "{text}");
    assert!(text.contains("Dune: ready. Eject them"), "{text}");
    // With the hidden file.
    assert_eq!(count(), 3);
    run(&["next", "1m", "--end", "exact"]);
    let text = run(&["load", "dune"]);
    assert!(text.contains("Removed 2 old files"), "{text}");
    assert_eq!(count(), 2);

    run(&["clean", "--all"]);
    assert!(fail(&["load"]).contains("`acidburn undo`"));
    assert_eq!(count(), 2);
    std::fs::rename(&headphones, dir.path().join("unplugged")).unwrap();
    run(&["next", "1m", "--end", "exact"]);
    assert!(fail(&["load"]).contains("the headphones were not found"));
    assert!(run(&["config", "--headphones", "off"]).contains("Headphones: not set"));
}
