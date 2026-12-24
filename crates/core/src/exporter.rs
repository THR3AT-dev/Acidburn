//! Creating the MP3 for a chunk.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::ffmpeg::{self, Tools};
use crate::planner::Plan;
use crate::probe;
use crate::time::{Length, file_name_time};
use crate::{Error, Result};

const TEMP_PREFIX: &str = ".acidburn-";
const TEMP_SUFFIX: &str = ".part";

pub struct Export<'a> {
    pub tools: &'a Tools,
    pub title: &'a str,
    pub number: u32,
    /// One file is made for each.
    pub parts: &'a [Plan],
    /// Every file of the book, as absolute paths.
    pub files: &'a [PathBuf],
    pub output_dir: &'a Path,
}

impl Export<'_> {
    /// Writes the chunk and returns its files, in order. They only appear under their
    /// final names once all of them are complete and have been checked.
    pub fn run(&self, mut progress: impl FnMut(Length)) -> Result<Vec<PathBuf>> {
        fs::create_dir_all(self.output_dir).map_err(Error::io(self.output_dir))?;
        remove_abandoned_files(self.output_dir);
        self.tools.check_mp3_encoder()?;

        let mut finished = Vec::new();
        let mut done = Length::ZERO;
        for (index, part) in self.parts.iter().enumerate() {
            let temp = TempFile::new(self.output_dir);
            let command = self.command(index, &temp.0);
            ffmpeg::run_with_progress(command, |written| progress(done + written))?;
            self.check_length(part, &temp.0)?;
            // Make sure the audio is on disk before the saved position moves past it.
            fs::File::options()
                .write(true)
                .open(&temp.0)
                .and_then(|file| file.sync_all())
                .map_err(Error::io(&temp.0))?;
            finished.push(temp);
            done = done + part.end.since(part.start);
        }

        let mut paths = Vec::new();
        for (index, temp) in finished.iter().enumerate() {
            let path = self.output_dir.join(self.file_name(index));
            if let Err(e) = fs::rename(&temp.0, &path) {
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
        let segments = &self.parts[index].segments;
        for segment in segments {
            // Before -i, so ffmpeg jumps there instead of decoding everything up to it.
            command.args(["-ss", &segment.offset.ffmpeg_seconds()]);
            if let Some(length) = segment.length {
                command.args(["-t", &length.ffmpeg_seconds()]);
            }
            command.arg("-i").arg(&self.files[segment.file]);
        }

        // Give every part the same format first: files within a book can differ.
        // Some files also have many tiny holes. `async` fills them with silence, so that
        // the audio does not run ahead of the saved positions.
        let count = segments.len();
        let mut filter = String::new();
        for i in 0..count {
            filter += &format!(
                "[{i}:a:0]aresample=44100:async=1:min_hard_comp=0.03,aformat=sample_fmts=fltp:channel_layouts=mono[a{i}];"
            );
        }
        for i in 0..count {
            filter += &format!("[a{i}]");
        }
        filter += &format!("concat=n={count}:v=0:a=1[out]");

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
            .args(["-filter_complex", &filter, "-map", "[out]"])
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
        let expected = part.end.since(part.start);
        let actual = probe::scan(self.tools, path)?;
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
            safe_file_name(self.title),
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

/// Removes itself unless it was renamed first.
struct TempFile(PathBuf);

impl TempFile {
    fn new(dir: &Path) -> Self {
        // Unique across processes and across exports within this one.
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let process = std::process::id();
        Self(dir.join(format!("{TEMP_PREFIX}{process}-{unique}{TEMP_SUFFIX}")))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Cleans up after exports that were killed. Recent files may still be in use.
fn remove_abandoned_files(dir: &Path) {
    let day_ago = SystemTime::now() - Duration::from_secs(24 * 60 * 60);
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let old = || {
            entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t < day_ago)
        };
        if name.starts_with(TEMP_PREFIX) && name.ends_with(TEMP_SUFFIX) && old() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Replaces characters that Windows or FAT-formatted players do not allow.
fn safe_file_name(title: &str) -> String {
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
    fn file_names_are_safe_everywhere() {
        assert_eq!(safe_file_name("Dune"), "Dune");
        assert_eq!(safe_file_name("What? A/B: \"C\""), "What_ A_B_ _C_");
        assert_eq!(safe_file_name("../../etc"), "_.._etc");
        assert_eq!(safe_file_name("..."), "Book");
        assert_eq!(safe_file_name(&"é".repeat(200)).chars().count(), 60);
    }
}
