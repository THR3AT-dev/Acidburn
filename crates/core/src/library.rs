//! Finding books in the library folder and putting their files in order.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::probe::Probe;
use crate::{Error, Result};

const AUDIO: [&str; 8] = ["mp3", "m4b", "m4a", "aac", "flac", "ogg", "opus", "wav"];
const PROTECTED: [&str; 2] = ["aax", "aaxc"];

/// A book on disk. All paths are relative to the library folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundBook {
    pub title: String,
    pub path: String,
    pub files: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub books: Vec<FoundBook>,
    /// Files and folders that were passed over, with the reason.
    pub skipped: Vec<String>,
}

/// Every folder that directly contains audio is a book, as is every audio file
/// directly in `root`. `ignore` is the output folder, which may be inside `root`.
pub fn scan(root: &Path, ignore: Option<&Path>) -> Result<Scan> {
    let mut scan = Scan::default();
    // The library itself must be readable; problems further down are only noted.
    fs::read_dir(root).map_err(Error::io(root))?;
    visit(root, root, ignore, &mut scan);
    scan.books.sort_by(|a, b| natural_cmp(&a.title, &b.title));
    Ok(scan)
}

fn visit(root: &Path, dir: &Path, ignore: Option<&Path>, scan: &mut Scan) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            scan.skipped.push(format!("{}: {e}", dir.display()));
            return;
        }
    };
    let mut files = Vec::new();
    let mut folders = Vec::new();
    for path in entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
    {
        let hidden = path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('.'));
        if hidden || Some(path.as_path()) == ignore {
            continue;
        }
        if path.is_dir() {
            // Following links to folders could loop forever.
            if !path.is_symlink() {
                folders.push(path);
            }
        } else if has_extension(&path, &PROTECTED) {
            scan.skipped
                .push(format!("{}: copy-protected Audible file", path.display()));
        } else if has_extension(&path, &AUDIO) {
            match relative(root, &path) {
                Some(relative) => files.push(relative),
                None => scan
                    .skipped
                    .push(format!("{}: the name is not valid Unicode", path.display())),
            }
        }
    }

    if dir == root {
        scan.books.extend(files.into_iter().map(|file| FoundBook {
            title: name(Path::new(&file).file_stem()),
            path: file.clone(),
            files: vec![file],
        }));
    } else if !files.is_empty()
        && let Some(path) = relative(root, dir)
    {
        files.sort_by(|a, b| natural_cmp(a, b));
        scan.books.push(FoundBook {
            title: name(dir.file_name()),
            path,
            files,
        });
    }
    for folder in folders {
        visit(root, &folder, ignore, scan);
    }
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root).ok()?.to_str().map(str::to_owned)
}

fn name(name: Option<&std::ffi::OsStr>) -> String {
    name.unwrap_or_default().to_string_lossy().into_owned()
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .is_some_and(|e| extensions.iter().any(|known| e.eq_ignore_ascii_case(known)))
}

/// Sorts by disc and track number if every file has a distinct one,
/// otherwise by file name.
pub fn sort_files<T>(files: &mut [(String, Probe, T)]) {
    let key = |probe: &Probe| probe.track.map(|track| (probe.disc.unwrap_or(1), track));
    let mut seen = HashSet::new();
    let tags_are_usable = files
        .iter()
        .all(|(_, probe, _)| key(probe).is_some_and(|k| seen.insert(k)));
    if tags_are_usable {
        files.sort_by_key(|(_, probe, _)| key(probe));
    } else {
        files.sort_by(|a, b| natural_cmp(&a.0, &b.0));
    }
}

/// Compares text so that `2.mp3` comes before `10.mp3`, ignoring case.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut left, mut right) = (a, b);
    loop {
        let (Some(l), Some(r)) = (left.chars().next(), right.chars().next()) else {
            return left.len().cmp(&right.len()).then_with(|| a.cmp(b));
        };
        let order = if l.is_ascii_digit() && r.is_ascii_digit() {
            let (l, r) = (take_number(&mut left), take_number(&mut right));
            l.len().cmp(&r.len()).then_with(|| l.cmp(r))
        } else {
            left = &left[l.len_utf8()..];
            right = &right[r.len_utf8()..];
            l.to_lowercase().cmp(r.to_lowercase())
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

/// Splits leading digits off `text`, returning them without leading zeros.
fn take_number<'a>(text: &mut &'a str) -> &'a str {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, rest) = text.split_at(end);
    *text = rest;
    number.trim_start_matches('0')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probed(name: &str, disc: Option<u32>, track: Option<u32>) -> (String, Probe, ()) {
        let probe = Probe {
            duration: crate::Length::from_ms(1),
            disc,
            track,
        };
        (name.into(), probe, ())
    }

    fn sorted(mut files: Vec<(String, Probe, ())>) -> Vec<String> {
        sort_files(&mut files);
        files.into_iter().map(|f| f.0).collect()
    }

    #[test]
    fn sorts_names_like_a_person_would() {
        let mut names = vec!["P1-C10", "P1-C2", "p1-c1", "P0-C0", "P2-C1", "P1-C02b"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            ["P0-C0", "p1-c1", "P1-C2", "P1-C02b", "P1-C10", "P2-C1"]
        );
    }

    #[test]
    fn prefers_complete_track_tags() {
        let files = vec![
            probed("a", Some(2), Some(1)),
            probed("b", Some(1), Some(2)),
            probed("c", Some(1), Some(1)),
        ];
        assert_eq!(sorted(files), ["c", "b", "a"]);
    }

    #[test]
    fn falls_back_to_names_when_tags_are_missing_or_repeated() {
        let missing = vec![probed("10", None, None), probed("2", None, Some(26))];
        assert_eq!(sorted(missing), ["2", "10"]);
        let repeated = vec![probed("10", None, Some(1)), probed("2", None, Some(1))];
        assert_eq!(sorted(repeated), ["2", "10"]);
    }

    #[test]
    fn finds_folders_and_loose_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for file in [
            "Loose.MP3",
            "notes.txt",
            "Author/Book One/10.mp3",
            "Author/Book One/2.mp3",
            "Author/Book One/cover.jpg",
            "Workouts/out.mp3",
            ".hidden/x.mp3",
            "Locked.aax",
        ] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let scan = scan(root, Some(&root.join("Workouts"))).unwrap();
        let titles: Vec<_> = scan.books.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(titles, ["Book One", "Loose"]);
        assert!(scan.books[0].files[0].ends_with("2.mp3"));
        assert_eq!(scan.skipped.len(), 1);
    }
}
