//! Measuring audio files and reading their track numbers.

use std::path::Path;

use serde_json::Value;

use crate::ffmpeg::{self, Tools};
use crate::time::Length;
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub duration: Length,
    pub disc: Option<u32>,
    pub track: Option<u32>,
}

/// Reads tags and the length. Pass `known_duration` to skip measuring.
pub fn probe(tools: &Tools, path: &Path, known_duration: Option<Length>) -> Result<Probe> {
    let unreadable = |reason: String| Error::Unreadable {
        path: path.to_owned(),
        reason,
    };
    let mut command = tools.ffprobe();
    command
        .args(["-select_streams", "a:0"])
        .args([
            "-show_entries",
            "stream=codec_name:format=duration:format_tags:stream_tags",
        ])
        .args(["-of", "json"])
        .arg(path);
    let json = ffmpeg::output(command).map_err(|e| match e {
        Error::Ffmpeg(reason) => unreadable(reason),
        other => other,
    })?;
    let json: Value = serde_json::from_slice(&json).map_err(|e| unreadable(e.to_string()))?;
    if json["streams"].as_array().is_none_or(Vec::is_empty) {
        return Err(unreadable("it contains no audio".into()));
    }

    let duration = match known_duration {
        Some(duration) => duration,
        None if header_is_unreliable(path) => scan(tools, path)?,
        None => json["format"]["duration"]
            .as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .map(|seconds| Length::from_ms((seconds * 1000.0).round() as u64))
            .map_or_else(|| scan(tools, path), Ok)?,
    };
    if duration == Length::ZERO {
        return Err(unreadable("it is empty".into()));
    }
    Ok(Probe {
        duration,
        disc: tag_number(&json, &["disc", "discnumber"]),
        track: tag_number(&json, &["track", "tracknumber"]),
    })
}

/// These formats may store no length, leaving ffprobe to guess from the bitrate.
fn header_is_unreliable(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp3") || e.eq_ignore_ascii_case("aac"))
}

/// Measures a file by adding up every packet, without decoding them.
pub fn scan(tools: &Tools, path: &Path) -> Result<Length> {
    let mut command = tools.ffmpeg();
    command
        .args(["-progress", "pipe:1", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-c", "copy", "-f", "null", "-"]);
    ffmpeg::run_with_progress(command, |_| ())
}

/// Reads tags like `3` or `3/12`. Some formats keep tags on the stream.
fn tag_number(json: &Value, names: &[&str]) -> Option<u32> {
    [&json["format"]["tags"], &json["streams"][0]["tags"]]
        .into_iter()
        .filter_map(Value::as_object)
        .flatten()
        .find(|(key, _)| names.iter().any(|name| key.eq_ignore_ascii_case(name)))
        .and_then(|(_, value)| value.as_str()?.split('/').next()?.trim().parse().ok())
}
