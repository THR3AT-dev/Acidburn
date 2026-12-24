//! Deleting exported files that are no longer needed.

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::state::RecordedFile;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanOptions {
    /// Also delete the files of each book's last chunk.
    pub include_last: bool,
    /// Only find out what would be deleted.
    pub dry_run: bool,
}

#[derive(Debug, Default)]
pub struct Cleaned {
    /// The book that was cleaned, or nothing for all of them.
    pub title: Option<String>,
    /// What was deleted, or would be in a dry run.
    pub files: Vec<CleanedFile>,
    /// What could not be deleted, and why. It is tried again next time.
    pub failed: Vec<Error>,
}

impl Cleaned {
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size_bytes).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanedFile {
    pub path: PathBuf,
    pub size_bytes: u64,
}

/// Deletes the unneeded ones of `recorded`, which must be every recorded file that may still
/// exist: a path can be recorded more than once, and is kept if any of those is needed.
pub fn clean(recorded: &[RecordedFile], dry_run: bool) -> Cleaned {
    let mut cleaned = Cleaned::default();
    let (unneeded, needed): (Vec<_>, Vec<_>) = recorded.iter().partition(|file| file.unneeded);
    let mut skip: HashSet<String> = needed.iter().map(|file| identity(&file.path)).collect();
    let mut missing_folders = HashSet::new();
    for file in unneeded {
        if !skip.insert(identity(&file.path)) {
            continue;
        }
        match delete(&file.path, dry_run) {
            Ok(Some(size_bytes)) => cleaned.files.push(CleanedFile {
                path: file.path.clone(),
                size_bytes,
            }),
            Ok(None) => {}
            // Once is enough for a drive with hundreds of files.
            Err(Error::MissingFolder(dir)) if !missing_folders.insert(dir.clone()) => {}
            Err(e) => cleaned.failed.push(e),
        }
    }
    cleaned
}

/// Returns the size of the file, or nothing if it is gone or something else took its place.
fn delete(path: &Path, dry_run: bool) -> Result<Option<u64>> {
    // Does not follow links.
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return match path.parent() {
                Some(dir) if is_missing(dir) => Err(Error::MissingFolder(dir.to_owned())),
                _ => Ok(None),
            };
        }
        Err(e) => return Err(Error::io(path)(e)),
    };
    if !metadata.is_file() {
        return Ok(None);
    }
    if !dry_run {
        match fs::remove_file(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            result => result.map_err(Error::io(path))?,
        }
    }
    Ok(Some(metadata.len()))
}

fn is_missing(dir: &Path) -> bool {
    fs::metadata(dir).is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

/// Equal for paths that lead to the same file. Case is ignored, as it is on Windows and most
/// players, where a title that only changed its case still names the same file.
fn identity(path: &Path) -> String {
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    real.to_string_lossy().to_uppercase().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded(path: PathBuf, unneeded: bool) -> RecordedFile {
        RecordedFile { path, unneeded }
    }

    #[test]
    fn keeps_a_needed_file_recorded_in_another_case() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("Dune.mp3"), dir.path().join("DUNE.mp3"));
        fs::write(&old, "audio").unwrap();
        fs::write(&new, "audio").unwrap();
        let cleaned = clean(&[recorded(old.clone(), true), recorded(new, false)], false);
        assert!(cleaned.files.is_empty() && cleaned.failed.is_empty());
        assert!(old.is_file());
    }

    #[test]
    fn never_deletes_folders() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a.mp3");
        fs::create_dir(&folder).unwrap();
        let cleaned = clean(&[recorded(folder.clone(), true)], false);
        assert!(cleaned.files.is_empty() && cleaned.failed.is_empty());
        assert!(folder.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn never_follows_links_to_files() {
        let dir = tempfile::tempdir().unwrap();
        let (file, link) = (dir.path().join("mine.mp3"), dir.path().join("a.mp3"));
        fs::write(&file, "audio").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let cleaned = clean(&[recorded(link.clone(), true)], false);
        assert!(cleaned.files.is_empty() && cleaned.failed.is_empty());
        assert!(file.is_file() && link.is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn keeps_a_needed_file_recorded_through_another_folder_name() {
        let dir = tempfile::tempdir().unwrap();
        let (real, alias) = (dir.path().join("real"), dir.path().join("alias"));
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        fs::write(real.join("a.mp3"), "audio").unwrap();
        let files = [
            recorded(alias.join("a.mp3"), true),
            recorded(real.join("a.mp3"), false),
        ];
        assert!(clean(&files, false).files.is_empty());
        assert!(real.join("a.mp3").is_file());
    }
}
