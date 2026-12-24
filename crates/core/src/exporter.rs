//! Creating the MP3 for a chunk.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::ffmpeg::{self, Tools};
use crate::planner::Plan;
use crate::probe;
use crate::time::{clock, ffmpeg_seconds, file_name_time};
use crate::{Error, Result};

const TEMP_PREFIX: &str = ".acidburn-";
const TEMP_SUFFIX: &str = ".part";

pub struct Export<'a> {
    pub tools: &'a Tools,
    pub title: &'a str,
    pub number: u32,
    pub plan: &'a Plan,
    /// Every file of the book, as absolute paths.
    pub files: &'a [PathBuf],
    pub output_dir: &'a Path,
}

impl Export<'_> {
    /// Writes the chunk and returns its path. The file only appears under its
    /// final name once it is complete and has been checked.
    pub fn run(&self, progress: impl FnMut(u64)) -> Result<PathBuf> {
        fs::create_dir_all(self.output_dir).map_err(Error::io(self.output_dir))?;
        remove_abandoned_files(self.output_dir);
        self.tools.check_mp3_encoder()?;

        let temp = TempFile(
            self.output_dir
                .join(format!("{TEMP_PREFIX}{}{TEMP_SUFFIX}", std::process::id())),
        );
        ffmpeg::run_with_progress(self.command(&temp.0), progress)?;
        self.check_length(&temp.0)?;

        // Make sure the audio is on disk before the saved position moves past it.
        fs::File::options()
            .write(true)
            .open(&temp.0)
            .and_then(|file| file.sync_all())
            .map_err(Error::io(&temp.0))?;
        let path = self.output_dir.join(self.file_name());
        fs::rename(&temp.0, &path).map_err(Error::io(&path))?;
        Ok(path)
    }

    fn command(&self, output: &Path) -> std::process::Command {
        let mut command = self.tools.ffmpeg();
        command.args(["-progress", "pipe:1", "-y"]);
        for segment in &self.plan.segments {
            // Before -i, so ffmpeg jumps there instead of decoding everything up to it.
            command.args(["-ss", &ffmpeg_seconds(segment.start_ms)]);
            if let Some(length) = segment.length_ms {
                command.args(["-t", &ffmpeg_seconds(length)]);
            }
            command.arg("-i").arg(&self.files[segment.file]);
        }

        // Give every part the same format first: files within a book can differ.
        // Some files also have many tiny holes. `async` fills them with silence, so that
        // the audio does not run ahead of the saved positions.
        let count = self.plan.segments.len();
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

        let title = format!("{} {:03}", self.title, self.number);
        command
            .args(["-filter_complex", &filter, "-map", "[out]"])
            .args(["-map_metadata", "-1", "-map_chapters", "-1"])
            .args(["-c:a", "libmp3lame", "-b:a", "64k", "-id3v2_version", "3"])
            .args(["-metadata", &format!("title={title}")])
            .args(["-metadata", &format!("album={}", self.title)])
            .args(["-metadata", &format!("track={}", self.number)])
            .args(["-metadata", "genre=Audiobook", "-f", "mp3"])
            .arg(output);
        command
    }

    fn check_length(&self, path: &Path) -> Result<()> {
        let expected = self.plan.end_ms - self.plan.start_ms;
        let actual = probe::scan(self.tools, path)?;
        // Each file read to its end can differ from its measured length by a few frames.
        let tolerance = 250 + 100 * self.plan.segments.len() as u64;
        if actual.abs_diff(expected) > tolerance {
            return Err(Error::WrongLength {
                expected: clock(expected),
                actual: clock(actual),
            });
        }
        Ok(())
    }

    fn file_name(&self) -> String {
        format!(
            "{} - {:03} - {}-{}.mp3",
            safe_file_name(self.title),
            self.number,
            file_name_time(self.plan.start_ms),
            file_name_time(self.plan.end_ms)
        )
    }
}

/// Removes itself unless it was renamed first.
struct TempFile(PathBuf);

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
