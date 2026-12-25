//! Finding books in the library folder and putting their files in order.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use crate::probe::Probe;
use crate::{Error, Result};

const AUDIO: [&str; 8] = ["mp3", "m4b", "m4a", "aac", "flac", "ogg", "opus", "wav"];
const PROTECTED: [&str; 2] = ["aax", "aaxc"];

/// A book on disk. All paths are relative to the library folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundBook {
    /// The folder or file name, or the album tag once the tags have been read.
    /// Several books can have the same one: see [`unique_titles`].
    pub title: String,
    pub path: String,
    pub files: Vec<FoundFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFile {
    pub path: String,
    /// The number of the disc folder it is in, if the book has those.
    pub disc: Option<u32>,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub books: Vec<FoundBook>,
    /// Files and folders that were passed over, with the reason.
    pub skipped: Vec<String>,
}

/// Every folder that directly contains audio is a book, as is every audio file
/// directly in `root`. `ignore` are other folders of Acidburn, which may be inside `root`.
///
/// The exception is a folder of discs, which is one book. To avoid joining books that do
/// not belong together, all of this must be true:
/// - The folder is not `root`, and has no audio directly inside it.
/// - At least two of its subfolders contain audio, and all of those are named as discs of
///   the same kind (see [`disc_number`]), each with a different number.
/// - The audio is directly in the disc folders, not in folders further down.
pub fn scan(root: &Path, ignore: &[&Path]) -> Result<Scan> {
    let mut scan = Scan::default();
    // The library itself must be readable; problems further down are only noted.
    fs::read_dir(root).map_err(Error::io(root))?;
    visit(root, root, ignore, &mut scan);
    scan.books
        .sort_by(|a, b| natural_cmp(&a.title, &b.title).then_with(|| a.path.cmp(&b.path)));
    Ok(scan)
}

fn visit(root: &Path, dir: &Path, ignore: &[&Path], scan: &mut Scan) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            scan.skipped.push(format!("{}: {e}", dir.display()));
            return;
        }
    };
    let mut files: Vec<String> = Vec::new();
    let mut folders = Vec::new();
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(e) => {
                scan.skipped.push(format!("{}: {e}", dir.display()));
                continue;
            }
        };
        let hidden = path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('.'));
        if hidden || ignore.contains(&path.as_path()) {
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

    let before = scan.books.len();
    if dir == root {
        scan.books.extend(files.into_iter().map(|file| FoundBook {
            title: name(Path::new(&file).file_stem()),
            path: file.clone(),
            files: vec![FoundFile {
                path: file,
                disc: None,
            }],
        }));
    } else if !files.is_empty()
        && let Some(path) = relative(root, dir)
    {
        files.sort_by(|a, b| natural_cmp(a, b));
        scan.books.push(FoundBook {
            title: name(dir.file_name()),
            path,
            files: files
                .into_iter()
                .map(|path| FoundFile { path, disc: None })
                .collect(),
        });
    }

    let has_audio = scan.books.len() > before;
    for folder in folders {
        visit(root, &folder, ignore, scan);
    }
    if dir != root
        && !has_audio
        && let Some(path) = relative(root, dir)
        && let Some(files) = join_discs(&path, &scan.books[before..])
    {
        scan.books.truncate(before);
        scan.books.push(FoundBook {
            title: name(dir.file_name()),
            path,
            files,
        });
    }
}

/// If `books`, which are all those inside `folder`, are the discs of one book,
/// returns its files in disc order. The rules are explained at [`scan`].
fn join_discs(folder: &str, books: &[FoundBook]) -> Option<Vec<FoundFile>> {
    let mut discs = Vec::new();
    for book in books {
        let path = Path::new(&book.path);
        let is_direct = path.parent() == Some(Path::new(folder));
        if !is_direct || book.files.iter().any(|file| file.disc.is_some()) {
            return None;
        }
        discs.push((disc_number(path.file_name()?.to_str()?)?, book));
    }
    discs.sort_by_key(|(disc, _)| *disc);
    let same_kind = discs.windows(2).all(|pair| pair[0].0.0 == pair[1].0.0);
    let distinct = discs.windows(2).all(|pair| pair[0].0.1 != pair[1].0.1);
    if discs.len() < 2 || !same_kind || !distinct {
        return None;
    }
    let files = discs.into_iter().flat_map(|((_, number), book)| {
        book.files.iter().map(move |file| FoundFile {
            path: file.path.clone(),
            disc: Some(number),
        })
    });
    Some(files.collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DiscKind {
    Disc,
    Part,
}

/// Reads folder names like `CD1`, `cd 2`, `Disc_03`, `Disk-4` and `Part 5`. The whole name
/// must fit, so `Book 1`, `Part 1 - The Start` and `Part 2001` do not count.
fn disc_number(name: &str) -> Option<(DiscKind, u32)> {
    let name = name.trim().to_ascii_lowercase();
    let (kind, rest) = [
        ("cd", DiscKind::Disc),
        ("disc", DiscKind::Disc),
        ("disk", DiscKind::Disc),
        ("part", DiscKind::Part),
    ]
    .into_iter()
    .find_map(|(word, kind)| Some((kind, name.strip_prefix(word)?)))?;
    let number = rest.trim_start_matches([' ', '_', '-', '.', '#']);
    let is_number = (1..=3).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit());
    is_number.then(|| Some((kind, number.parse().ok()?)))?
}

/// Gives each book, passed as its title and path, a title that no other one has, ignoring
/// case. The order of the books makes no difference.
///
/// Books that share a title all get something added, so that no book silently takes over
/// a title that used to mean another one. In order of preference: the name of the folder
/// it is in (or its own name, directly in the library), the whole path of that folder, and
/// its own path.
pub fn unique_titles(books: &[(&str, &str)]) -> Vec<String> {
    let mut levels = vec![0; books.len()];
    loop {
        let titles: Vec<String> = books
            .iter()
            .zip(&levels)
            .map(|((title, path), level)| title_at_level(title, path, *level))
            .collect();
        let mut same: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, title) in titles.iter().enumerate() {
            same.entry(title.to_lowercase()).or_default().push(index);
        }
        same.retain(|_, group| group.len() > 1);
        if same.is_empty() {
            return titles;
        }
        for mut group in same.into_values() {
            // Whole paths only clash if they differ just by case. Then one can stay.
            group.sort_by_key(|index| (levels[*index], books[*index].1));
            let keep = usize::from(levels[group[0]] >= 3);
            for index in &group[keep..] {
                levels[*index] += 1;
            }
        }
    }
}

fn title_at_level(title: &str, path: &str, level: usize) -> String {
    let title = match title.trim() {
        "" => "Untitled",
        title => title,
    };
    let shown = with_slashes(path);
    let folder = shown.rsplit_once('/').map_or(&*shown, |(folder, _)| folder);
    match level {
        0 => title.to_owned(),
        1 => format!("{title} ({})", folder.rsplit('/').next().unwrap_or(folder)),
        2 => format!("{title} ({folder})"),
        3 => format!("{title} ({shown})"),
        _ => format!("{title} ({shown}) ({})", level - 2),
    }
}

/// Paths look the same on every system when shown or typed.
pub fn with_slashes(path: &str) -> String {
    path.replace(std::path::MAIN_SEPARATOR, "/")
}

/// The album tag, if every file has the same one. `None` stands for a missing tag.
pub fn common_album<'a>(mut albums: impl Iterator<Item = Option<&'a str>>) -> Option<&'a str> {
    let first = albums.next()??;
    albums.all(|album| album == Some(first)).then_some(first)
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

/// Puts a book's files in listening order. Disc folders come first: tags cannot overrule
/// them, as each disc often counts from track 1 without saying which disc it is.
pub fn sort_files<T>(files: &mut [(FoundFile, Probe, T)]) {
    files.sort_by_key(|(file, _, _)| file.disc);
    for disc in files.chunk_by_mut(|a, b| a.0.disc == b.0.disc) {
        sort_folder(disc);
    }
}

/// Sorts by disc and track number if every file has a distinct one,
/// otherwise by file name.
fn sort_folder<T>(files: &mut [(FoundFile, Probe, T)]) {
    let key = |probe: &Probe| probe.track.map(|track| (probe.disc.unwrap_or(1), track));
    let mut seen = HashSet::new();
    let tags_are_usable = files
        .iter()
        .all(|(_, probe, _)| key(probe).is_some_and(|k| seen.insert(k)));
    if tags_are_usable {
        files.sort_by_key(|(_, probe, _)| key(probe));
    } else {
        files.sort_by(|a, b| natural_cmp(&a.0.path, &b.0.path));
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

    fn probed(name: &str, disc: Option<u32>, track: Option<u32>) -> (FoundFile, Probe, ()) {
        let probe = Probe {
            duration: crate::Length::from_ms(1),
            disc,
            track,
        };
        let file = FoundFile {
            path: name.into(),
            disc: None,
        };
        (file, probe, ())
    }

    fn sorted(mut files: Vec<(FoundFile, Probe, ())>) -> Vec<String> {
        sort_files(&mut files);
        files.into_iter().map(|f| f.0.path).collect()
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
        let scan = scan(root, &[&root.join("Workouts")]).unwrap();
        let titles: Vec<_> = scan.books.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(titles, ["Book One", "Loose"]);
        assert!(scan.books[0].files[0].path.ends_with("2.mp3"));
        assert_eq!(scan.skipped.len(), 1);
    }

    /// Creates empty files, and returns the path of each book found with its files.
    fn found(files: &[&str]) -> Vec<(String, Vec<String>)> {
        let dir = tempfile::tempdir().unwrap();
        for file in files {
            let path = dir.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let mut books: Vec<_> = scan(dir.path(), &[])
            .unwrap()
            .books
            .into_iter()
            .map(|book| {
                let files = book.files.iter().map(|file| with_slashes(&file.path));
                (with_slashes(&book.path), files.collect())
            })
            .collect();
        books.sort();
        books
    }

    fn paths(files: &[&str]) -> Vec<String> {
        found(files).into_iter().map(|(path, _)| path).collect()
    }

    #[test]
    fn disc_folders_are_one_book() {
        let books = found(&[
            "Author/Book/CD10/1.mp3",
            "Author/Book/Disc 2/1.mp3",
            "Author/Book/cd_01/2.mp3",
            "Author/Book/cd_01/1.mp3",
            "Author/Book/Scans/cover.jpg",
        ]);
        let files = [
            "Author/Book/cd_01/1.mp3",
            "Author/Book/cd_01/2.mp3",
            "Author/Book/Disc 2/1.mp3",
            "Author/Book/CD10/1.mp3",
        ];
        assert_eq!(
            books,
            [("Author/Book".into(), files.map(String::from).into())]
        );
    }

    #[test]
    fn other_folders_are_not_joined() {
        for files in [
            // Not named as discs
            ["S/Book 1/1.mp3", "S/Book 2/1.mp3"],
            ["S/Part 1 - Start/1.mp3", "S/Part 2 - End/1.mp3"],
            // Something else besides the discs
            ["S/CD1/1.mp3", "S/Bonus/1.mp3"],
            ["S/CD1/1.mp3", "S/CD2/More/1.mp3"],
            // Different kinds, or the same number twice
            ["S/CD1/1.mp3", "S/Part 2/1.mp3"],
            ["S/CD1/1.mp3", "S/CD 01/1.mp3"],
            // Different books
            ["A/CD1/1.mp3", "B/CD1/1.mp3"],
            // Directly in the library
            ["CD1/1.mp3", "CD2/1.mp3"],
        ] {
            assert_eq!(paths(&files).len(), 2, "{files:?}");
        }
        // Audio next to the discs
        assert_eq!(paths(&["S/x.mp3", "S/CD1/1.mp3", "S/CD2/1.mp3"]).len(), 3);
        // Discs inside parts: only the discs are joined
        let nested = ["1/CD1", "1/CD2", "2/CD1", "2/CD2"].map(|d| format!("S/Part {d}/1.mp3"));
        assert_eq!(
            paths(&nested.each_ref().map(String::as_str)),
            ["S/Part 1", "S/Part 2"]
        );
    }

    #[test]
    fn recognises_disc_names() {
        for (name, number) in [("CD1", 1), ("cd 2", 2), ("Disc-03", 3), ("DISK #4", 4)] {
            assert_eq!(disc_number(name), Some((DiscKind::Disc, number)));
        }
        assert_eq!(disc_number("Part 005"), Some((DiscKind::Part, 5)));
        for name in [
            "CD",
            "Disc One",
            "Book 1",
            "Part 1b",
            "Part 2001",
            "1",
            "ABCD1",
        ] {
            assert_eq!(disc_number(name), None, "{name}");
        }
    }

    #[test]
    fn discs_play_in_order_whatever_their_tags_say() {
        let on_disc = |folder: u32, name: &str, disc, track| {
            let (mut file, probe, ()) = probed(name, disc, track);
            file.disc = Some(folder);
            (file, probe, ())
        };
        // Every disc counts from 1. The names are in the wrong order.
        let files = vec![
            on_disc(2, "a", None, Some(2)),
            on_disc(2, "b", None, Some(1)),
            on_disc(1, "c", None, Some(2)),
            on_disc(1, "d", None, Some(1)),
        ];
        assert_eq!(sorted(files), ["d", "c", "b", "a"]);
        // All different, but only by chance. The second disc has no usable tags.
        let files = vec![
            on_disc(2, "10", None, None),
            on_disc(2, "9", Some(1), Some(2)),
            on_disc(1, "x", None, Some(3)),
            on_disc(1, "y", None, Some(1)),
        ];
        assert_eq!(sorted(files), ["y", "x", "9", "10"]);
    }

    #[test]
    fn titles_become_unique() {
        let titles = |books: &[(&str, &str)]| unique_titles(books);
        assert_eq!(
            titles(&[("CD1", "A/CD1"), ("cd1", "B/cd1"), ("Dune", "Dune")]),
            ["CD1 (A)", "cd1 (B)", "Dune"]
        );
        // The parent folders have the same name as well.
        assert_eq!(
            titles(&[("CD1", "X/S/CD1"), ("CD1", "Y/S/CD1"), ("CD1", "Z/CD1")]),
            ["CD1 (X/S)", "CD1 (Y/S)", "CD1 (Z)"]
        );
        // One folder, and directly in the library.
        assert_eq!(
            titles(&[("D", "A/one"), ("D", "A/two"), ("D", "D.mp3")]),
            ["D (A/one)", "D (A/two)", "D (D.mp3)"]
        );
        // A real title that looks like a made-up one.
        assert_eq!(
            titles(&[("D", "A/D"), ("D", "B/D"), ("D (A)", "C/x")]),
            ["D (A)", "D (B)", "D (A) (C)"]
        );
        // Only possible where file names are case-sensitive.
        assert_eq!(
            titles(&[("d", "a/d"), ("D", "A/D")]),
            ["d (a/d) (2)", "D (A/D)"]
        );
    }

    #[test]
    fn the_album_must_be_the_same_everywhere() {
        let common = |albums: &[Option<&'static str>]| common_album(albums.iter().copied());
        assert_eq!(common(&[Some("A"), Some("A")]), Some("A"));
        assert_eq!(common(&[Some("A"), Some("B")]), None);
        assert_eq!(common(&[Some("A"), None]), None);
        assert_eq!(common(&[None, Some("A")]), None);
    }
}
