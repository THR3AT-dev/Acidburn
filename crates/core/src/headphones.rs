//! Finding the headphones among the connected drives, and putting a workout on them.
//!
//! They are emptied first, except for what belongs to the headphones or the system. Files that
//! Acidburn did not put there are only deleted if the user approved exactly those.
//!
//! Many simple players ignore file names and tags, and play files in the order of their
//! directory entries. So files are written one at a time, in listening order, straight under
//! their final names.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use crate::cancel::CancelToken;
use crate::library::natural_cmp;
use crate::{Error, Result};

/// Written to the headphones once, to know them by on any system and under any drive letter.
const MARKER: &str = ".acidburn-headphones";
/// Made by the headphones or by an operating system, in lower case. Hidden files are kept too.
const SYSTEM: [&str; 9] = [
    "system volume information",
    "$recycle.bin",
    "recycler",
    "recycled",
    "lost.dir",
    "lost+found",
    "autorun.inf",
    "desktop.ini",
    "thumbs.db",
];
const BLOCK: usize = 256 * 1024;

/// The headphones that were set up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Headphones {
    pub id: String,
    /// Where they were last seen.
    pub folder: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub title: String,
    /// Where the headphones are.
    pub folder: PathBuf,
    /// The new files, in listening order.
    pub files: Vec<PathBuf>,
    /// How many files were removed: those of earlier workouts, and approved other ones.
    pub removed: usize,
}

/// A file on the headphones that Acidburn did not put there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherFile {
    /// Relative to the folder of the headphones, with `/` on every system.
    pub path: String,
    pub bytes: u64,
}

/// What to do with files that Acidburn did not put there.
#[derive(Debug, Clone, Copy, Default)]
pub struct Others<'a> {
    /// Full paths of folders that must stay, such as the library.
    pub keep: &'a [PathBuf],
    /// These can be deleted. Any others stop the loading.
    pub approved: &'a [OtherFile],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ejected {
    /// They can be unplugged.
    Yes,
    /// Acidburn cannot do it here, so the user has to.
    Unsupported,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Marker {
    id: String,
    /// The names of the files that Acidburn put there. Only these are deleted without asking.
    loaded: Vec<String>,
}

impl Marker {
    /// Returns nothing if there is none, or none that makes sense.
    fn read(folder: &Path) -> Result<Option<Self>> {
        let path = folder.join(MARKER);
        let text = match fs::read(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io(&path)(e)),
        };
        let Ok(value) = serde_json::from_slice::<Value>(&text) else {
            return Ok(None);
        };
        let Some(id) = value["id"].as_str().filter(|id| !id.is_empty()) else {
            return Ok(None);
        };
        let loaded = value["loaded"].as_array().into_iter().flatten();
        Ok(Some(Self {
            id: id.to_owned(),
            loaded: loaded
                .filter_map(|name| name.as_str())
                .filter(|name| is_plain_mp3_name(name))
                .map(str::to_owned)
                .collect(),
        }))
    }

    fn write(&self, folder: &Path) -> Result<()> {
        let path = folder.join(MARKER);
        let temp = folder.join(format!("{MARKER}.new"));
        let text = json!({ "id": self.id, "loaded": self.loaded }).to_string();
        // Renamed into place, so that unplugging halfway cannot leave half a marker.
        let write = || {
            let mut file = File::create(&temp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, &path)
        };
        write().map_err(Error::io(&path))
    }
}

/// The marker could have been edited, and must never lead to a file in another folder.
fn is_plain_mp3_name(name: &str) -> bool {
    !name.contains(['/', '\\', ':']) && name.to_lowercase().ends_with(".mp3")
}

/// Marks `folder` as the headphones. If they were set up before, such as on another computer,
/// they keep their ID and their list of loaded files.
pub fn set_up(folder: &Path, new_id: String) -> Result<Headphones> {
    let id = match Marker::read(folder)? {
        Some(marker) => marker.id,
        None => {
            let marker = Marker {
                id: new_id,
                loaded: Vec::new(),
            };
            marker.write(folder)?;
            marker.id
        }
    };
    Ok(Headphones {
        id,
        folder: folder.to_owned(),
    })
}

/// Whether the headphones are in the folder where they were last seen.
pub fn are_in_place(headphones: &Headphones) -> bool {
    is_at(headphones, &headphones.folder)
}

/// A drive that cannot be read is not the headphones.
fn is_at(headphones: &Headphones, folder: &Path) -> bool {
    matches!(Marker::read(folder), Ok(Some(marker)) if marker.id == headphones.id)
}

/// Finds the headphones where they were last seen, or else on any of `drives`.
pub fn locate(headphones: &Headphones, drives: &[PathBuf]) -> Result<PathBuf> {
    std::iter::once(&headphones.folder)
        .chain(drives)
        .find(|folder| is_at(headphones, folder))
        .cloned()
        .ok_or(Error::HeadphonesNotFound)
}

/// The top folders of the connected drives.
pub fn drives() -> Vec<PathBuf> {
    if cfg!(windows) {
        ('C'..='Z')
            .map(|letter| PathBuf::from(format!("{letter}:\\")))
            .collect()
    } else if cfg!(target_os = "macos") {
        let volumes = fs::read_dir("/Volumes").into_iter().flatten().flatten();
        volumes.map(|entry| entry.path()).collect()
    } else {
        mounts().into_iter().map(|(_, folder)| folder).collect()
    }
}

/// The mounted devices of a Linux system, with their folders.
fn mounts() -> Vec<(String, PathBuf)> {
    parse_mounts(&fs::read_to_string("/proc/self/mounts").unwrap_or_default())
}

fn parse_mounts(text: &str) -> Vec<(String, PathBuf)> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let (device, folder) = (fields.next()?, fields.next()?);
            // Leaves out network drives, which can hang if their server is gone.
            device
                .starts_with("/dev/")
                .then(|| (device.to_owned(), PathBuf::from(unescape(folder))))
        })
        .collect()
}

/// Spaces and a few other characters are written as a backslash and three octal digits.
fn unescape(text: &str) -> String {
    text.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

/// The files that would have to be approved before loading, in all folders.
pub fn other_files(folder: &Path, keep: &[PathBuf]) -> Result<Vec<OtherFile>> {
    let marker = Marker::read(folder)?.ok_or(Error::HeadphonesNotFound)?;
    let ours: HashSet<String> = marker.loaded.iter().map(|n| n.to_lowercase()).collect();
    let root = fs::canonicalize(folder).map_err(Error::io(folder))?;
    let mut found = Vec::new();
    if !keep.iter().any(|keep| root.starts_with(keep)) {
        find_others(&root, "", &ours, keep, &mut found)?;
    }
    found.sort_by(|a, b| natural_cmp(&a.path, &b.path));
    Ok(found)
}

/// `inside` is the path of `dir` on the headphones, empty or ending with `/`.
fn find_others(
    dir: &Path,
    inside: &str,
    ours: &HashSet<String>,
    keep: &[PathBuf],
    found: &mut Vec<OtherFile>,
) -> Result<()> {
    for entry in fs::read_dir(dir).map_err(Error::io(dir))? {
        let entry = entry.map_err(Error::io(dir))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // Does not follow links, which are left alone.
        let metadata = entry.metadata().map_err(Error::io(&path))?;
        if is_system(&name) || keep.contains(&path) {
            continue;
        }
        let relative = format!("{inside}{name}");
        if metadata.is_dir() {
            find_others(&path, &format!("{relative}/"), ours, keep, found)?;
        } else if metadata.is_file() && !(inside.is_empty() && ours.contains(&name.to_lowercase()))
        {
            found.push(OtherFile {
                path: relative,
                bytes: metadata.len(),
            });
        }
    }
    Ok(())
}

fn is_system(name: &str) -> bool {
    let name = name.to_lowercase();
    // Windows puts repaired files in `FOUND.000` and so on.
    name.starts_with('.') || name.starts_with("found.0") || SYSTEM.contains(&&*name)
}

/// Fails if there is a file that was not approved. Returns those there are.
pub fn check_others(folder: &Path, others: Others<'_>) -> Result<Vec<OtherFile>> {
    let found = other_files(folder, others.keep)?;
    if found.iter().all(|file| others.approved.contains(file)) {
        Ok(found)
    } else {
        Err(Error::OtherFiles(found))
    }
}

/// Deletes an approved file, and the folders that are empty then.
fn delete_other(folder: &Path, file: &OtherFile) -> Result<bool> {
    let deleted = delete(&folder.join(&file.path))?;
    let mut inside = Path::new(&file.path).parent();
    while let Some(dir) = inside.filter(|dir| !dir.as_os_str().is_empty()) {
        // Fails if there is still something in it.
        if fs::remove_dir(folder.join(dir)).is_err() {
            break;
        }
        inside = dir.parent();
    }
    Ok(deleted)
}

/// Empties the headphones and puts `sources` on them, in that order. What is not deleted is
/// explained at [`Others`] and [`other_files`]. Nothing is deleted until all of `sources` are known to be there.
/// `progress` receives the fraction done, from 0 to 1.
///
/// If `cancel` is used while copying, the earlier files are gone too.
///
/// Returns the new files, and how many old ones were removed.
pub fn load(
    folder: &Path,
    sources: &[PathBuf],
    others: Others<'_>,
    cancel: &CancelToken,
    progress: impl FnMut(f64),
) -> Result<(Vec<PathBuf>, usize)> {
    let name = |source: &PathBuf| {
        let name = source.file_name().and_then(|name| name.to_str());
        name.unwrap_or_default().to_owned()
    };
    let names = sources.iter().map(name).collect();
    load_as(folder, sources, names, others, cancel, progress)
}

/// Like [`load`], but the files get these names. All must have the same length: players go by
/// the order on the drive, and a shorter name can end up in a gap before the others.
pub fn load_as(
    folder: &Path,
    sources: &[PathBuf],
    names: Vec<String>,
    others: Others<'_>,
    cancel: &CancelToken,
    mut progress: impl FnMut(f64),
) -> Result<(Vec<PathBuf>, usize)> {
    let mut marker = Marker::read(folder)?.ok_or(Error::HeadphonesNotFound)?;
    let real = |path: &Path| fs::canonicalize(path).map_err(Error::io(path));
    let real_folder = real(folder)?;
    let mut total = 0;
    for source in sources {
        match fs::metadata(source) {
            Ok(metadata) if metadata.is_file() => total += metadata.len(),
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(Error::io(source)(e)),
            _ => return Err(Error::ExportGone(source.clone())),
        }
        if real(source)?.parent() == Some(&real_folder) {
            return Err(Error::AlreadyOnHeadphones);
        }
    }

    // Case is ignored, as it is on FAT.
    let mut ours: HashSet<String> = marker.loaded.iter().map(|n| n.to_lowercase()).collect();
    let others = check_others(folder, others)?;
    let goes_away = |name: &str| {
        let name = name.to_lowercase();
        ours.contains(&name) || others.iter().any(|file| file.path.to_lowercase() == name)
    };
    for name in &names {
        let target = folder.join(name);
        // Such as a folder with this name.
        if !goes_away(name) && fs::symlink_metadata(&target).is_ok() {
            return Err(Error::NameTaken(target));
        }
    }

    cancel.check()?;

    // Saved first, so that whatever happens next, no file is left that the next load does
    // not know about.
    let old = marker.loaded.clone();
    marker.loaded.extend(
        names
            .iter()
            .filter(|name| ours.insert(name.to_lowercase()))
            .cloned(),
    );
    marker.write(folder)?;
    let old: HashSet<String> = old.iter().map(|name| name.to_lowercase()).collect();
    let mut removed = 0;
    for file in &others {
        removed += usize::from(delete_other(folder, file)?);
    }
    for name in &marker.loaded {
        if delete(&folder.join(name))? && old.contains(&name.to_lowercase()) {
            removed += 1;
        }
    }

    let targets: Vec<PathBuf> = names.iter().map(|name| folder.join(name)).collect();
    // Every byte is written once and read once.
    let (mut done, all) = (0, (2 * total).max(1) as f64);
    let mut step = |bytes: u64| {
        done += bytes;
        progress((done as f64 / all).min(1.0));
    };
    let mut copy_all = || -> Result<()> {
        for (source, target) in sources.iter().zip(&targets) {
            copy(source, target, cancel, &mut step)?;
        }
        for (source, target) in sources.iter().zip(&targets) {
            if !same_content(source, target, cancel, &mut step)? {
                return Err(Error::BadCopy(target.clone()));
            }
        }
        Ok(())
    };
    if let Err(e) = copy_all() {
        // Do not leave half a workout behind. What cannot be deleted now is still listed.
        for target in &targets {
            let _ = fs::remove_file(target);
        }
        return Err(e);
    }
    marker.loaded = names;
    marker.write(folder)?;
    Ok((targets, removed))
}

/// Returns whether there was a file. Folders and links are left alone.
fn delete(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            fs::remove_file(path).map_err(Error::io(path))?;
            Ok(true)
        }
        Err(e) if e.kind() != ErrorKind::NotFound => Err(Error::io(path)(e)),
        _ => Ok(false),
    }
}

fn copy(
    source: &Path,
    target: &Path,
    cancel: &CancelToken,
    step: &mut impl FnMut(u64),
) -> Result<()> {
    let mut from = File::open(source).map_err(Error::io(source))?;
    let mut to = File::create_new(target).map_err(Error::io(target))?;
    let mut block = vec![0; BLOCK];
    loop {
        cancel.check()?;
        let length = from.read(&mut block).map_err(Error::io(source))?;
        if length == 0 {
            break;
        }
        to.write_all(&block[..length]).map_err(Error::io(target))?;
        // Otherwise everything is written at the end, and the progress means nothing.
        to.sync_data().map_err(Error::io(target))?;
        step(length as u64);
    }
    to.sync_all().map_err(Error::io(target))
}

/// Compares with what is really on the drive of `target`, where the system allows it.
fn same_content(
    source: &Path,
    target: &Path,
    cancel: &CancelToken,
    mut step: impl FnMut(u64),
) -> Result<bool> {
    let mut a = File::open(source).map_err(Error::io(source))?;
    let mut b = File::open(target).map_err(Error::io(target))?;
    let size = |file: &File, path| file.metadata().map(|m| m.len()).map_err(Error::io(path));
    let mut left = size(&a, source)?;
    if left != size(&b, target)? {
        return Ok(false);
    }
    forget_cached(&b);
    let (mut block_a, mut block_b) = (vec![0; BLOCK], vec![0; BLOCK]);
    while left > 0 {
        cancel.check()?;
        let length = left.min(BLOCK as u64) as usize;
        let (part_a, part_b) = (&mut block_a[..length], &mut block_b[..length]);
        a.read_exact(part_a).map_err(Error::io(source))?;
        b.read_exact(part_b).map_err(Error::io(target))?;
        if part_a != part_b {
            return Ok(false);
        }
        left -= length as u64;
        step(length as u64);
    }
    Ok(true)
}

/// Makes the next reads come from the drive. Without this, a file that was just written is
/// read from memory, which proves nothing. It is only a request, so errors do not matter.
fn forget_cached(file: &File) {
    #[cfg(target_os = "linux")]
    let _ = rustix::fs::fadvise(file, 0, None, rustix::fs::Advice::DontNeed);
    #[cfg(target_os = "macos")]
    let _ = rustix::fs::fcntl_nocache(file, true);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = file;
}

/// Ejects the drive whose top folder is `folder`. Anything else, such as a folder on the
/// computer's own disk, is left alone.
pub fn eject(folder: &Path) -> Ejected {
    if cfg!(target_os = "macos") && folder.parent() == Some(Path::new("/Volumes")) {
        return match run(Command::new("diskutil").arg("eject").arg(folder)) {
            Ok(()) => Ejected::Yes,
            Err(e) => Ejected::Failed(e),
        };
    }
    if cfg!(target_os = "linux")
        && let Some((device, _)) = mounts().into_iter().rfind(|(_, at)| at == folder)
    {
        let udisks = |action: &str| {
            let mut command = Command::new("udisksctl");
            run(command.args([action, "--no-user-interaction", "-b", &device]))
        };
        return match udisks("unmount") {
            Ok(()) => {
                // Already safe to unplug. This only turns the port off.
                let _ = udisks("power-off");
                Ejected::Yes
            }
            Err(e) => Ejected::Failed(e),
        };
    }
    Ejected::Unsupported
}

fn run(command: &mut Command) -> std::result::Result<(), String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", command.get_program().to_string_lossy()))?;
    if output.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Setup {
        dir: tempfile::TempDir,
        folder: PathBuf,
    }

    impl Setup {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join("headphones");
            fs::create_dir(&folder).unwrap();
            set_up(&folder, "abc".into()).unwrap();
            Self { dir, folder }
        }

        fn sources(&self, files: &[(&str, &str)]) -> Vec<PathBuf> {
            let write = |(name, text): &(&str, &str)| {
                let path = self.dir.path().join(name);
                fs::write(&path, text).unwrap();
                path
            };
            files.iter().map(write).collect()
        }

        fn load(&self, sources: &[PathBuf]) -> Result<(Vec<PathBuf>, usize)> {
            self.load_over(sources, &[])
        }

        /// Deletes these other files.
        fn load_over(
            &self,
            sources: &[PathBuf],
            approved: &[OtherFile],
        ) -> Result<(Vec<PathBuf>, usize)> {
            let others = Others {
                keep: &[],
                approved,
            };
            load(&self.folder, sources, others, &CancelToken::new(), |_| ())
        }

        fn others(&self) -> Vec<OtherFile> {
            other_files(&self.folder, &[]).unwrap()
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name != MARKER)
                .collect();
            names.sort();
            names
        }
    }

    #[test]
    fn replaces_what_it_loaded() {
        let setup = Setup::new();
        let first = setup.sources(&[("a 1.mp3", "one"), ("a 2.mp3", "two")]);
        assert_eq!(setup.load(&first).unwrap().1, 0);
        assert_eq!(setup.names(), ["a 1.mp3", "a 2.mp3"]);
        let second = setup.sources(&[("b.mp3", "three")]);
        let mut last = 0.0;
        let cancel = CancelToken::new();
        let others = Others::default();
        let (files, removed) =
            load(&setup.folder, &second, others, &cancel, |done| last = done).unwrap();
        assert_eq!((files, removed), (vec![setup.folder.join("b.mp3")], 2));
        assert_eq!(last, 1.0);
        assert_eq!(setup.names(), ["b.mp3"]);
        assert_eq!(fs::read(setup.folder.join("b.mp3")).unwrap(), b"three");
        // The same workout again.
        assert_eq!(setup.load(&second).unwrap().1, 1);
        assert_eq!(setup.names(), ["b.mp3"]);
    }

    #[test]
    fn a_cancelled_load_leaves_no_half_workout() {
        let setup = Setup::new();
        setup.load(&setup.sources(&[("a.mp3", "one")])).unwrap();
        let next = setup.sources(&[("b 1.mp3", "two"), ("b 2.mp3", "three")]);
        // Before anything was copied, nothing changes.
        let cancel = CancelToken::new();
        cancel.cancel();
        let result = load(&setup.folder, &next, Others::default(), &cancel, |_| ());
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(setup.names(), ["a.mp3"]);
        // Halfway, after the first file.
        let cancel = CancelToken::new();
        let result = load(&setup.folder, &next, Others::default(), &cancel, |_| {
            cancel.cancel();
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(setup.names(), [] as [&str; 0]);
        setup.load(&next).unwrap();
        assert_eq!(setup.names(), ["b 1.mp3", "b 2.mp3"]);
    }

    #[test]
    fn deletes_nothing_if_an_export_is_gone() {
        let setup = Setup::new();
        setup.load(&setup.sources(&[("a.mp3", "one")])).unwrap();
        let mut sources = setup.sources(&[("b.mp3", "two")]);
        sources.push(setup.dir.path().join("gone.mp3"));
        assert!(matches!(setup.load(&sources), Err(Error::ExportGone(_))));
        assert_eq!(setup.names(), ["a.mp3"]);
    }

    #[test]
    fn other_files_are_only_deleted_if_they_were_approved() {
        let setup = Setup::new();
        setup.load(&setup.sources(&[("a.mp3", "one")])).unwrap();
        let write = |name: &str| {
            let path = setup.folder.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "mine").unwrap();
        };
        for name in ["b.mp3", "Rock/Live/song.mp3", "notes.txt"] {
            write(name);
        }
        for name in [
            "System Volume Information/WPSettings.dat",
            ".hidden/x.mp3",
            "FOUND.000/x.chk",
        ] {
            write(name);
        }
        let sources = setup.sources(&[("b.mp3", "two")]);
        let Err(Error::OtherFiles(found)) = setup.load(&sources) else {
            panic!("it should ask first");
        };
        let paths: Vec<_> = found.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["b.mp3", "notes.txt", "Rock/Live/song.mp3"]);
        // One that was not in the question.
        let result = setup.load_over(&sources, &found[..2]);
        assert!(matches!(result, Err(Error::OtherFiles(_))));
        assert_eq!(fs::read(setup.folder.join("b.mp3")).unwrap(), b"mine");
        assert!(setup.names().contains(&"a.mp3".to_owned()));

        assert_eq!(setup.load_over(&sources, &found).unwrap().1, 1 + 3);
        let left = [".hidden", "FOUND.000", "System Volume Information", "b.mp3"];
        assert_eq!(setup.names(), left);
        assert_eq!(fs::read(setup.folder.join("b.mp3")).unwrap(), b"two");
        assert!(setup.others().is_empty());
    }

    #[test]
    fn other_folders_of_acidburn_are_never_emptied() {
        let setup = Setup::new();
        let books = setup.folder.join("Books");
        fs::create_dir(&books).unwrap();
        fs::write(books.join("Dune.mp3"), "book").unwrap();
        assert_eq!(setup.others().len(), 1);
        for keep in [&books, &setup.folder] {
            let keep = [fs::canonicalize(keep).unwrap()];
            assert!(other_files(&setup.folder, &keep).unwrap().is_empty());
        }
    }

    #[test]
    fn keeps_a_workout_that_was_exported_straight_to_the_headphones() {
        let setup = Setup::new();
        let file = setup.folder.join("a.mp3");
        fs::write(&file, "one").unwrap();
        let result = setup.load(std::slice::from_ref(&file));
        assert!(matches!(result, Err(Error::AlreadyOnHeadphones)));
        assert!(file.is_file());
    }

    #[test]
    fn a_marker_cannot_lead_to_other_folders() {
        let setup = Setup::new();
        let outside = setup.dir.path().join("mine.mp3");
        fs::write(&outside, "mine").unwrap();
        fs::write(setup.folder.join("notes.txt"), "mine").unwrap();
        fs::create_dir(setup.folder.join("folder.mp3")).unwrap();
        let loaded = ["../mine.mp3", "..\\mine.mp3", "notes.txt", "folder.mp3"];
        let text = json!({ "id": "abc", "loaded": loaded }).to_string();
        fs::write(setup.folder.join(MARKER), text).unwrap();
        let sources = setup.sources(&[("a.mp3", "one")]);
        assert!(matches!(setup.load(&sources), Err(Error::OtherFiles(_))));
        setup.load_over(&sources, &setup.others()).unwrap();
        assert!(outside.is_file());
        assert_eq!(setup.names(), ["a.mp3", "folder.mp3"]);
    }

    #[test]
    fn finds_the_headphones_in_a_new_place() {
        let setup = Setup::new();
        let headphones = set_up(&setup.folder, "new".into()).unwrap();
        // Setting them up again keeps their ID.
        assert_eq!(headphones.id, "abc");
        let moved = setup.dir.path().join("E");
        fs::rename(&setup.folder, &moved).unwrap();
        // Another pair is now where they were.
        fs::create_dir(&setup.folder).unwrap();
        set_up(&setup.folder, "other".into()).unwrap();
        let drives = [setup.dir.path().join("none"), moved.clone()];
        assert_eq!(locate(&headphones, &drives).unwrap(), moved);
        let nowhere = locate(&headphones, &drives[..1]);
        assert!(matches!(nowhere, Err(Error::HeadphonesNotFound)));
    }

    #[test]
    fn reads_the_mounted_drives_of_linux() {
        let text = "proc /proc proc rw 0 0\n\
                    //server/data /mnt/data cifs rw 0 0\n\
                    /dev/sda1 /run/media/me/MY\\040DRIVE vfat rw 0 0\n";
        let drive = PathBuf::from("/run/media/me/MY DRIVE");
        assert_eq!(parse_mounts(text), [("/dev/sda1".to_owned(), drive)]);
    }
}
