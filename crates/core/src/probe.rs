//! Measuring audio files and reading their track numbers.

use std::path::Path;

use serde_json::Value;

use crate::cancel::CancelToken;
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
pub fn probe(
    tools: &Tools,
    path: &Path,
    known_duration: Option<Length>,
    cancel: &CancelToken,
) -> Result<Probe> {
    let json = read(tools, path, cancel)?;
    let duration = match known_duration {
        Some(duration) => duration,
        None if header_is_unreliable(path) => scan(tools, path, cancel)?,
        None => json["format"]["duration"]
            .as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .map(|seconds| Length::from_ms((seconds * 1000.0).round() as u64))
            .map_or_else(|| scan(tools, path, cancel), Ok)?,
    };
    if duration == Length::ZERO {
        return Err(unreadable(path, "it is empty".into()));
    }
    Ok(Probe {
        duration,
        disc: tag_number(&json, &["disc", "discnumber"]),
        track: tag_number(&json, &["track", "tracknumber"]),
    })
}

/// Reads just the album tag, on one line, which is much faster than measuring.
pub fn album(tools: &Tools, path: &Path, cancel: &CancelToken) -> Result<Option<String>> {
    let json = read(tools, path, cancel)?;
    let album = tag(&json, &["album"]).unwrap_or_default();
    let words: Vec<_> = album
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    Ok((!words.is_empty()).then(|| words.join(" ")))
}

fn unreadable(path: &Path, reason: String) -> Error {
    Error::Unreadable {
        path: path.to_owned(),
        reason,
    }
}

/// Asks ffprobe for the tags and the length in the header.
fn read(tools: &Tools, path: &Path, cancel: &CancelToken) -> Result<Value> {
    let mut command = tools.ffprobe();
    command
        .args(["-select_streams", "a:0"])
        .args([
            "-show_entries",
            "stream=codec_name:format=duration:format_tags:stream_tags",
        ])
        .args(["-of", "json"])
        .arg(path);
    let json = ffmpeg::output(command, cancel).map_err(|e| match e {
        Error::Ffmpeg(reason) => unreadable(path, reason),
        other => other,
    })?;
    let json: Value = serde_json::from_slice(&json).map_err(|e| unreadable(path, e.to_string()))?;
    if json["streams"].as_array().is_none_or(Vec::is_empty) {
        return Err(unreadable(path, "it contains no audio".into()));
    }
    Ok(json)
}

/// These formats may store no length, leaving ffprobe to guess from the bitrate.
fn header_is_unreliable(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp3") || e.eq_ignore_ascii_case("aac"))
}

/// Measures a file by adding up every packet, without decoding them.
pub fn scan(tools: &Tools, path: &Path, cancel: &CancelToken) -> Result<Length> {
    let mut command = tools.ffmpeg();
    command
        .args(["-progress", "pipe:1", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-c", "copy", "-f", "null", "-"]);
    ffmpeg::run_with_progress(command, cancel, |_| ())
}

/// Reads tags like `3` or `3/12`.
fn tag_number(json: &Value, names: &[&str]) -> Option<u32> {
    tag(json, names)?.split('/').next()?.trim().parse().ok()
}

/// Some formats keep tags on the stream.
fn tag<'a>(json: &'a Value, names: &[&str]) -> Option<&'a str> {
    [&json["format"]["tags"], &json["streams"][0]["tags"]]
        .into_iter()
        .filter_map(Value::as_object)
        .flatten()
        .find(|(key, _)| names.iter().any(|name| key.eq_ignore_ascii_case(name)))
        .and_then(|(_, value)| value.as_str())
}
