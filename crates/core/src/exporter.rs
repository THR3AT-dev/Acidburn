//! Creating the MP3 for a chunk.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::cancel::CancelToken;
use crate::ffmpeg::{self, Tools};
use crate::options::Speed;
use crate::planner::Plan;
use crate::probe;
use crate::time::{Length, file_name_time};
use crate::{Error, Result};

const TEMP_PREFIX: &str = ".acidburn-";
/// Older versions put `.acidburn-*.part` files straight in the output folder.
const OLD_TEMP_SUFFIX: &str = ".part";

pub struct Export<'a> {
    pub tools: &'a Tools,
    pub title: &'a str,
    /// What the file names start with. See [`safe_file_name`] and `Store::claim_output_name`.
    pub output_name: &'a str,
    pub number: u32,
    /// One file is made for each.
    pub parts: &'a [Plan],
    /// Every file of the book, as absolute paths.
    pub files: &'a [PathBuf],
    pub output_dir: &'a Path,
    pub speed: Speed,
    pub cancel: &'a CancelToken,
}

impl Export<'_> {
    /// Writes the chunk and returns its files, in order. `progress` receives the
    /// listening time written so far. The files only appear under their
    /// final names once all of them are complete and have been checked. After that, it is too
    /// late to cancel.
    pub fn run(&self, mut progress: impl FnMut(Length)) -> Result<Vec<PathBuf>> {
        fs::create_dir_all(self.output_dir).map_err(Error::io(self.output_dir))?;
        remove_abandoned(self.output_dir);
        self.tools.check_mp3_encoder()?;

        // Some players play files in the order of their directory entries. On FAT, a new entry
        // goes into the first gap that fits, so temporary files next to the finished ones would
        // leave gaps that later parts jump into. In their own folder they cannot.
        let temp_dir = TempDir::new(self.output_dir)?;
        let mut finished = Vec::new();
        let mut done = Length::ZERO;
        for (index, part) in self.parts.iter().enumerate() {
            let temp = temp_dir.0.join(format!("{index}.mp3"));
            let command = self.command(index, &temp);
            ffmpeg::run_with_progress(command, self.cancel, |written| progress(done + written))?;
            self.check_length(part, &temp)?;
            // Make sure the audio is on disk before the saved position moves past it.
            fs::File::options()
                .write(true)
                .open(&temp)
                .and_then(|file| file.sync_all())
                .map_err(Error::io(&temp))?;
            finished.push(temp);
            done = done + self.speed.listening_time(part.end.since(part.start));
        }

        self.cancel.check()?;
        let mut paths = Vec::new();
        for (index, temp) in finished.iter().enumerate() {
            let path = self.output_dir.join(self.file_name(index));
            if let Err(e) = fs::rename(temp, &path) {
                // Do not leave half a workout behind.
                for path in &paths {
                    let _ = fs::remove_file(path);
                }
                return Err(Error::io(&path)(e));
            }
            paths.push(path);
        }
        Ok(paths)
    }

    fn command(&self, index: usize, output: &Path) -> std::process::Command {
        let mut command = self.tools.ffmpeg();
        command.args(["-progress", "pipe:1", "-y"]);
        ffmpeg::add_audio(
            &mut command,
            &self.parts[index].segments,
            self.files,
            44_100,
            self.speed,
        );

        // Players that ignore file names sort by disc and track.
        let (number, count) = (self.number, self.parts.len());
        let mut title = format!("{} {number:03}", self.title);
        let mut track = format!("track={number}");
        if count > 1 {
            title += &format!(" ({}/{count})", index + 1);
            track = format!("track={}/{count}", index + 1);
            command.args(["-metadata", &format!("disc={number}")]);
        }
        command
            .args(["-map_metadata", "-1", "-map_chapters", "-1"])
            .args(["-c:a", "libmp3lame", "-b:a", "64k", "-id3v2_version", "3"])
            .args(["-metadata", &format!("title={title}")])
            .args(["-metadata", &format!("album={}", self.title)])
            .args(["-metadata", &track])
            .args(["-metadata", "genre=Audiobook", "-f", "mp3"])
            .arg(output);
        command
    }

    fn check_length(&self, part: &Plan, path: &Path) -> Result<()> {
        let expected = self.speed.listening_time(part.end.since(part.start));
        let actual = probe::scan(self.tools, path, self.cancel)?;
        // Each file read to its end can differ from its measured length by a few frames.
        let tolerance = Length::from_ms(250 + 100 * part.segments.len() as u64);
        if actual.abs_diff(expected) > tolerance {
            return Err(Error::WrongLength { expected, actual });
        }
        Ok(())
    }

    fn file_name(&self, index: usize) -> String {
        let (first, last) = (&self.parts[0], &self.parts[self.parts.len() - 1]);
        let name = format!(
            "{} - {:03} - {}-{}",
            self.output_name,
            self.number,
            file_name_time(first.start),
            file_name_time(last.end)
        );
        let count = self.parts.len();
        if count == 1 {
            return format!("{name}.mp3");
        }
        // Equal widths, so that the parts also sort correctly as plain text.
        let width = count.to_string().len().max(2);
        format!("{name} - part {:0width$} of {count:0width$}.mp3", index + 1)
    }
}

/// The part of a file name made by [`Export::file_name`] that belongs to the book.
pub fn name_in_path(path: &Path) -> Option<&str> {
    let stem = path.file_name()?.to_str()?.strip_suffix(".mp3")?;
    let (mut rest, mut last) = stem.rsplit_once(" - ")?;
    if last.starts_with("part ") {
        (rest, last) = rest.rsplit_once(" - ")?;
    }
    let (name, number) = rest.rsplit_once(" - ")?;
    let is_export = last.contains('-') && number.parse::<u32>().is_ok();
    is_export.then_some(name)
}

/// A folder for unfinished files, inside the output folder so that they can be renamed out of
/// it. Removes itself and whatever is still in it.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(output_dir: &Path) -> Result<Self> {
        // Unique across processes and across exports within this one.
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let process = std::process::id();
        let path = output_dir.join(format!("{TEMP_PREFIX}{process}-{unique}"));
        // Left by a killed process that had the same ID.
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).map_err(Error::io(&path))?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Windows can hold on to a file for a moment after the program using it was stopped.
        for _ in 0..20 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Cleans up after exports that were killed. Recent files may still be in use.
pub fn remove_abandoned(dir: &Path) {
    let day_ago = SystemTime::now() - Duration::from_secs(24 * 60 * 60);
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(rest) = name.strip_prefix(TEMP_PREFIX) else {
            continue;
        };
        // Does not follow links.
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.modified().is_ok_and(|t| t < day_ago) {
            continue;
        }
        if metadata.is_dir() && is_temp_dir_id(rest) {
            let _ = fs::remove_dir_all(entry.path());
        } else if metadata.is_file() && rest.ends_with(OLD_TEMP_SUFFIX) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether this is the `process-counter` part of a name made by [`TempDir::new`].
fn is_temp_dir_id(text: &str) -> bool {
    let is_number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    text.split_once('-')
        .is_some_and(|(process, unique)| is_number(process) && is_number(unique))
}

/// Replaces characters that Windows or FAT-formatted players do not allow.
pub fn safe_file_name(title: &str) -> String {
    let name: String = title
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .take(60)
        .collect();
    // A leading dot would hide the file on Linux and macOS.
    let name = name.trim().trim_start_matches('.').trim_end_matches('.');
    if name.is_empty() { "Book" } else { name }.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_temporary_folders_are_recognised() {
        assert!(is_temp_dir_id("123-0"));
        for other in ["", "123", "123-", "-0", "123-0.part", "my-books"] {
            assert!(!is_temp_dir_id(other), "{other}");
        }
    }

    #[test]
    fn a_temporary_folder_removes_itself_and_its_files() {
        let output = std::env::temp_dir().join(format!("acidburn-test-{}", std::process::id()));
        fs::create_dir_all(&output).unwrap();
        let temp = TempDir::new(&output).unwrap();
        fs::write(temp.0.join("0.mp3"), "unfinished").unwrap();
        fs::write(temp.0.join("1.mp3"), "finished").unwrap();
        fs::rename(temp.0.join("1.mp3"), output.join("done.mp3")).unwrap();
        // It is recent, so another process may be using it.
        remove_abandoned(&output);
        assert!(temp.0.join("0.mp3").exists());

        drop(temp);
        let left: Vec<_> = fs::read_dir(&output)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        fs::remove_dir_all(&output).unwrap();
        assert_eq!(left, ["done.mp3"]);
    }

    #[test]
    fn finds_the_book_in_an_exported_file_name() {
        for (path, name) in [
            ("out/Dune - 001 - 00h00m00s-01h00m00s.mp3", Some("Dune")),
            (
                "A - 002 - B - 1000 - 09h00m00s-10h00m00s - part 02 of 10.mp3",
                Some("A - 002 - B"),
            ),
            ("Dune.mp3", None),
            ("Dune - part 1 - x.mp3", None),
        ] {
            assert_eq!(name_in_path(Path::new(path)), name);
        }
    }

    #[test]
    fn file_names_are_safe_everywhere() {
        assert_eq!(safe_file_name("Dune"), "Dune");
        assert_eq!(safe_file_name("What? A/B: \"C\""), "What_ A_B_ _C_");
        assert_eq!(safe_file_name("../../etc"), "_.._etc");
        assert_eq!(safe_file_name("..."), "Book");
        assert_eq!(safe_file_name(&"é".repeat(200)).chars().count(), 60);
    }
}
