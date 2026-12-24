//! Music for a workout: the playlists in the music folder, and enough shuffled songs.

use std::path::{Path, PathBuf};

use crate::cancel::CancelToken;
use crate::exporter::{self, TempDir};
use crate::ffmpeg::{self, Tools};
use crate::headphones::Loaded;
use crate::library::{self, FoundBook};
use crate::time::Length;
use crate::{Error, Result, probe};

/// A folder of songs, or all songs that are in no folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playlist {
    /// Relative to the music folder, and empty for the songs directly in it.
    pub path: String,
    /// Different from the title of every other playlist.
    pub title: String,
    /// Relative to the music folder.
    pub songs: Vec<String>,
}

#[derive(Debug, Default)]
pub struct MusicListing {
    pub playlists: Vec<Playlist>,
    /// Things that could not be used, with the reason.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedMusic {
    pub loaded: Loaded,
    /// Of all songs together.
    pub length: Length,
    /// The whole playlist is shorter than the workout.
    pub is_short: bool,
    /// Songs that could not be read.
    pub skipped: Vec<PathBuf>,
}

/// Finds the playlists by the same rules as books, except that songs directly in `root` are
/// one playlist together. `ignore` are other folders of Acidburn, which may be inside `root`.
pub fn playlists(root: &Path, ignore: &[&Path]) -> Result<MusicListing> {
    let scan = library::scan(root, ignore)?;
    let (loose, folders): (Vec<_>, Vec<_>) = scan
        .books
        .into_iter()
        .partition(|found| found.files.len() == 1 && found.files[0].path == found.path);
    let songs = |found: FoundBook| found.files.into_iter().map(|file| file.path);
    let mut playlists: Vec<Playlist> = folders
        .into_iter()
        .map(|found| Playlist {
            path: found.path.clone(),
            title: found.title.clone(),
            songs: songs(found).collect(),
        })
        .collect();
    if !loose.is_empty() {
        playlists.push(Playlist {
            path: String::new(),
            title: "Loose songs".into(),
            songs: loose.into_iter().flat_map(songs).collect(),
        });
    }
    let names: Vec<_> = playlists
        .iter()
        .map(|playlist| (playlist.title.as_str(), playlist.path.as_str()))
        .collect();
    let titles = library::unique_titles(&names);
    for (playlist, title) in playlists.iter_mut().zip(titles) {
        playlist.title = title;
    }
    Ok(MusicListing {
        playlists,
        problems: scan.skipped,
    })
}

/// Puts `items` in a random order, which only depends on `seed`.
pub fn shuffle<T>(items: &mut [T], mut seed: u64) {
    // SplitMix64. Nothing here needs better randomness.
    let mut random = || {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    for last in (1..items.len()).rev() {
        let other = random() % (last as u64 + 1);
        items.swap(last, other as usize);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Filled {
    pub songs: Vec<PathBuf>,
    pub length: Length,
    pub skipped: Vec<PathBuf>,
}

/// Takes songs until they last for `wanted`, and then one more, so that the music does not
/// stop before the workout does. No song is taken twice, so a short playlist can end early.
pub fn fill(
    songs: Vec<PathBuf>,
    wanted: Length,
    mut measure: impl FnMut(&Path) -> Result<Length>,
) -> Result<Filled> {
    let mut filled = Filled {
        songs: Vec::new(),
        length: Length::ZERO,
        skipped: Vec::new(),
    };
    for song in songs {
        let is_enough = filled.length >= wanted;
        match measure(&song) {
            Ok(length) => {
                filled.length = filled.length + length;
                filled.songs.push(song);
            }
            // One broken file must not stop the workout.
            Err(Error::Unreadable { .. } | Error::Ffmpeg(_)) => {
                filled.skipped.push(song);
                continue;
            }
            Err(e) => return Err(e),
        }
        if is_enough {
            break;
        }
    }
    Ok(filled)
}

pub fn measure(tools: &Tools, song: &Path, cancel: &CancelToken) -> Result<Length> {
    Ok(probe::probe(tools, song, None, cancel)?.duration)
}

/// What the songs are called on the headphones. Files of one workout must have names of equal
/// length to stay in order there: see `headphones.rs`. Their tags still have the real titles.
pub fn file_names(title: &str, count: usize) -> Vec<String> {
    let title = exporter::safe_file_name(title);
    let width = count.to_string().len().max(2);
    (1..=count)
        .map(|number| format!("{title} - {number:0width$} of {count:0width$}.mp3"))
        .collect()
}

/// The songs as MP3s, which is all that simple players can play.
pub struct Converted {
    /// In the same order. Songs that were MP3s already are the original files.
    pub songs: Vec<PathBuf>,
    /// Deletes the others in the end.
    _temp: Option<TempDir>,
}

/// `progress` receives the fraction done, from 0 to 1.
pub fn convert(
    tools: &Tools,
    songs: Vec<PathBuf>,
    output_dir: Option<&Path>,
    cancel: &CancelToken,
    mut progress: impl FnMut(f64),
) -> Result<Converted> {
    let mut converted = Converted { songs, _temp: None };
    let is_mp3 = |song: &Path| {
        song.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mp3"))
    };
    if converted.songs.iter().all(|song| is_mp3(song)) {
        return Ok(converted);
    }
    let output_dir = output_dir.ok_or(Error::NotConfigured("output"))?;
    tools.check_mp3_encoder()?;
    std::fs::create_dir_all(output_dir).map_err(Error::io(output_dir))?;
    exporter::remove_abandoned(output_dir);
    let temp = TempDir::new(output_dir)?;
    let count = converted.songs.len();
    for (index, song) in converted.songs.iter_mut().enumerate() {
        if !is_mp3(song) {
            let mp3 = temp.path().join(format!("{index}.mp3"));
            let mut command = tools.ffmpeg();
            command
                .arg("-i")
                .arg(&*song)
                .args(["-map", "0:a:0", "-ac", "2", "-ar", "44100"])
                .args(["-c:a", "libmp3lame", "-b:a", "192k", "-id3v2_version", "3"])
                .args(["-f", "mp3"])
                .arg(&mp3);
            ffmpeg::output(command, cancel)?;
            *song = mp3;
        }
        progress((index + 1) as f64 / count as f64);
    }
    converted._temp = Some(temp);
    Ok(converted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn songs(count: usize) -> Vec<PathBuf> {
        (0..count).map(|n| PathBuf::from(n.to_string())).collect()
    }

    /// Fills `minutes` with songs of 4 minutes.
    fn filled(count: usize, minutes: u64) -> Filled {
        let measure = |_: &Path| Ok(Length::from_secs(4 * 60));
        fill(songs(count), Length::from_secs(minutes * 60), measure).unwrap()
    }

    #[test]
    fn takes_one_song_more_than_the_workout_needs() {
        assert_eq!(filled(50, 30).songs.len(), 8 + 1);
        // Also if the songs end exactly on time.
        assert_eq!(filled(50, 60).songs.len(), 15 + 1);
        assert_eq!(filled(50, 60).length, Length::from_secs(64 * 60));
    }

    #[test]
    fn a_short_playlist_is_taken_once() {
        let short = filled(3, 60);
        assert_eq!(short.songs, songs(3));
        assert_eq!(short.length, Length::from_secs(12 * 60));
        // Enough for the time, but without another song.
        assert_eq!(filled(15, 60).songs.len(), 15);
    }

    #[test]
    fn broken_songs_are_skipped_and_do_not_count() {
        let measure = |song: &Path| match song.to_str() {
            Some("0" | "2") => Err(Error::Ffmpeg("broken".into())),
            _ => Ok(Length::from_secs(60)),
        };
        let filled = fill(songs(9), Length::from_secs(60), measure).unwrap();
        assert_eq!(filled.songs, [PathBuf::from("1"), PathBuf::from("3")]);
        assert_eq!(filled.skipped, [PathBuf::from("0"), PathBuf::from("2")]);
        let cancelled = fill(songs(9), Length::from_secs(60), |_| Err(Error::Cancelled));
        assert!(matches!(cancelled, Err(Error::Cancelled)));
    }

    #[test]
    fn shuffling_keeps_every_song() {
        let mut first: Vec<u32> = (0..50).collect();
        let mut second = first.clone();
        shuffle(&mut first, 1);
        shuffle(&mut second, 2);
        assert_ne!(first, second);
        first.sort_unstable();
        assert!(first.into_iter().eq(0..50));
        shuffle(&mut [] as &mut [u32], 1);
    }

    #[test]
    fn names_have_equal_lengths() {
        let names = file_names("Run: fast", 120);
        assert_eq!(names[0], "Run_ fast - 001 of 120.mp3");
        assert!(names.iter().all(|name| name.len() == names[0].len()));
    }
}
