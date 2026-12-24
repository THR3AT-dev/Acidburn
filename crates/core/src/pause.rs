//! Finding a pause in the narration, so that chunks do not end mid-sentence.

use std::ops::RangeInclusive;
use std::path::PathBuf;

use crate::Result;
use crate::cancel::CancelToken;
use crate::ffmpeg::{self, Tools};
use crate::options::Speed;
use crate::planner;
use crate::time::{Length, Position};

const RATE: u32 = 8_000;
const FRAME_MS: usize = 40;
const FRAME: usize = RATE as usize * FRAME_MS / 1000;

/// Shorter gaps are mostly commas and breaths.
const MIN_PAUSE_SECONDS: f32 = 0.35;
/// Beyond this, a longer pause is not a better place to stop.
const LONG_PAUSE_SECONDS: f32 = 2.0;
/// A pause at the edge of the search must be this much longer than one at the target.
const DISTANCE_PENALTY_SECONDS: f32 = 0.5;

/// Returns the best pause in `range`, preferring ones near `target`, or `target` itself if
/// there is none.
pub fn near(
    tools: &Tools,
    paths: &[PathBuf],
    durations: &[Length],
    target: Position,
    range: RangeInclusive<Position>,
    cancel: &CancelToken,
) -> Result<Position> {
    let (start, end) = range.into_inner();
    let Some(window) = planner::plan(durations, start, end.since(start)) else {
        return Ok(target);
    };
    let mut command = tools.ffmpeg();
    ffmpeg::add_audio(&mut command, &window.segments, paths, RATE, Speed::NORMAL);
    command.args(["-f", "f32le", "-"]);
    let bytes = ffmpeg::output(command, cancel)?;
    let mut samples: Vec<f32> = bytes
        .as_chunks()
        .0
        .iter()
        .map(|sample| f32::from_le_bytes(*sample))
        .collect();
    // The window can be slightly longer than asked for, such as at the end of the book.
    samples.truncate(end.since(start).as_ms() as usize * RATE as usize / 1000);
    let reach = target.since(start).max(end.since(target));
    let found = best_pause(&samples, target.since(start), reach);
    Ok(found.map_or(target, |offset| start + offset))
}

/// Picks a pause from audio at [`RATE`], returning its middle.
fn best_pause(samples: &[f32], target: Length, reach: Length) -> Option<Length> {
    let levels: Vec<f32> = samples
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(decibels)
        .collect();
    let limit = quiet_level(&levels)?;

    let mut best: Option<(f32, Length)> = None;
    let mut index = 0;
    for frames in levels.chunk_by(|a, b| (*a < limit) == (*b < limit)) {
        let middle = Length::from_ms(((2 * index + frames.len()) * FRAME_MS / 2) as u64);
        index += frames.len();
        let seconds = (frames.len() * FRAME_MS) as f32 / 1000.0;
        if frames[0] >= limit || seconds < MIN_PAUSE_SECONDS {
            continue;
        }
        let distance = middle.abs_diff(target).as_ms() as f32 / reach.as_ms() as f32;
        let score = seconds.min(LONG_PAUSE_SECONDS) - distance * DISTANCE_PENALTY_SECONDS;
        if best.is_none_or(|(best, _)| score > best) {
            best = Some((score, middle));
        }
    }
    best.map(|(_, middle)| middle)
}

fn decibels(frame: &[f32; FRAME]) -> f32 {
    let power = frame.iter().map(|s| s * s).sum::<f32>() / FRAME as f32;
    10.0 * (power + 1e-10).log10()
}

/// The level below which this recording counts as silent. Recordings differ a lot:
/// one narrator's silence can be louder than another's quiet speech.
fn quiet_level(levels: &[f32]) -> Option<f32> {
    let mut sorted = levels.to_vec();
    sorted.sort_by(f32::total_cmp);
    let background = *sorted.get(sorted.len() / 20)?;
    let speech = *sorted.get(sorted.len() * 9 / 10)?;
    // Without a clear difference there is nothing to go by.
    (speech - background > 10.0).then(|| (background + 6.0).max(speech - 35.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ten seconds of fake speech over background noise, with pauses at the given
    /// (start, end) times in milliseconds.
    fn recording(noise: f32, pauses: &[(usize, usize)]) -> Vec<f32> {
        let mut random = 1u32;
        (0..10 * RATE as usize)
            .map(|i| {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let hiss = (random >> 16) as f32 / 32_768.0 - 1.0;
                let ms = i * 1000 / RATE as usize;
                let silent = pauses.iter().any(|(from, to)| (*from..*to).contains(&ms));
                let speech = if silent {
                    0.0
                } else {
                    (i as f32 * 0.4).sin() * 0.2
                };
                speech + hiss * noise
            })
            .collect()
    }

    fn found(samples: &[f32]) -> Option<u64> {
        let five = Length::from_secs(5);
        best_pause(samples, five, five).map(Length::as_ms)
    }

    #[track_caller]
    fn assert_near(actual: Option<u64>, expected: u64) {
        assert!(actual.unwrap().abs_diff(expected) <= 60, "{actual:?}");
    }

    #[test]
    fn finds_pauses_in_clean_and_noisy_recordings() {
        for noise in [0.0, 0.001, 0.03] {
            assert_near(found(&recording(noise, &[(6_000, 6_800)])), 6_400);
        }
    }

    #[test]
    fn prefers_clearly_longer_pauses_but_otherwise_the_nearest() {
        let paragraph = [(2_000, 3_600), (5_000, 5_500)];
        assert_near(found(&recording(0.001, &paragraph)), 2_800);
        let similar = [(1_000, 1_700), (5_000, 5_600)];
        assert_near(found(&recording(0.001, &similar)), 5_300);
    }

    #[test]
    fn finds_nothing_without_a_real_pause() {
        assert_eq!(found(&recording(0.001, &[])), None);
        assert_eq!(found(&recording(0.001, &[(5_000, 5_200)])), None);
        assert_eq!(found(&vec![0.0; 80_000]), None);
        assert_eq!(found(&[]), None);
    }
}
