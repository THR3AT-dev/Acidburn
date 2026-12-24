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
    assert!(run(&["list"]).contains("at 1:07:00 of 1:12:17"));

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
