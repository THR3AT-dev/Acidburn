//! Parsing and formatting times. All times are whole milliseconds.

use crate::{Error, Result};

/// Parses a workout length: `1h`, `45m`, `1h15m`, `1:15:00`, or bare minutes (`45`).
pub fn parse_workout(text: &str) -> Result<u64> {
    let text = text.trim();
    let ms = if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        parse_units(&format!("{text}m"))
    } else {
        parse(text)
    };
    match ms {
        Some(0) => Err(Error::InvalidTime(
            "the length must be more than zero".into(),
        )),
        Some(ms) => Ok(ms),
        None => Err(Error::InvalidTime(format!(
            "\"{text}\" is not a length I understand. Try 45m, 1h, 1h15m or 1:15:00"
        ))),
    }
}

/// Parses a place in a book: `10h`, `10h15m`, `10:15:00` or `0`.
pub fn parse_position(text: &str) -> Result<u64> {
    let text = text.trim();
    if text == "0" {
        return Ok(0);
    }
    parse(text).ok_or_else(|| {
        Error::InvalidTime(format!(
            "\"{text}\" is not a position I understand. Try 10h, 10h15m or 10:15:00"
        ))
    })
}

fn parse(text: &str) -> Option<u64> {
    if text.contains(':') {
        parse_clock(text)
    } else {
        parse_units(text)
    }
}

/// `H:MM:SS` only. `1:15` is refused because it could mean hours or minutes.
fn parse_clock(text: &str) -> Option<u64> {
    let parts: Vec<u64> = text.split(':').map(digits).collect::<Option<_>>()?;
    let [h, m, s] = parts[..] else { return None };
    if m > 59 || s > 59 {
        return None;
    }
    h.checked_mul(3600)?
        .checked_add(m * 60 + s)?
        .checked_mul(1000)
}

fn parse_units(text: &str) -> Option<u64> {
    let mut rest = text;
    let mut total = 0u64;
    let mut previous_unit = u64::MAX;
    while !rest.is_empty() {
        let (number, tail) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit())?);
        let tail = tail.trim_start();
        let end = tail
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(tail.len());
        let unit = match tail[..end].to_ascii_lowercase().as_str() {
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000,
            "m" | "min" | "mins" | "minute" | "minutes" => 60_000,
            "s" | "sec" | "secs" | "second" | "seconds" => 1_000,
            _ => return None,
        };
        // Units must go from large to small, each at most once.
        if unit >= previous_unit {
            return None;
        }
        previous_unit = unit;
        total = total.checked_add(digits(number)?.checked_mul(unit)?)?;
        rest = tail[end..].trim_start();
    }
    (previous_unit != u64::MAX).then_some(total)
}

fn digits(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // The cap keeps every later sum far away from overflow, and fits SQLite's integers.
    text.parse().ok().filter(|n| *n <= 1_000_000_000)
}

fn split(ms: u64) -> (u64, u64, u64) {
    let s = ms / 1000;
    (s / 3600, s / 60 % 60, s % 60)
}

/// `10:05:09`
pub fn clock(ms: u64) -> String {
    let (h, m, s) = split(ms);
    format!("{h}:{m:02}:{s:02}")
}

/// `10h05m09s`, for use in file names.
pub(crate) fn file_name_time(ms: u64) -> String {
    let (h, m, s) = split(ms);
    format!("{h:02}h{m:02}m{s:02}s")
}

/// `36309.250`, as ffmpeg expects.
pub(crate) fn ffmpeg_seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_workout_lengths() {
        for (text, minutes) in [
            ("1h", 60),
            ("45m", 45),
            ("45", 45),
            ("1h15m", 75),
            ("1H 15 min", 75),
            ("1:15:00", 75),
            ("90min", 90),
        ] {
            assert_eq!(parse_workout(text).unwrap(), minutes * 60_000, "{text}");
        }
        assert_eq!(parse_workout("30s").unwrap(), 30_000);
    }

    #[test]
    fn refuses_unclear_times() {
        for text in [
            "",
            "0",
            "0m",
            "1:15",
            "1:75:00",
            "h",
            "-5m",
            "5m1h",
            "5m5m",
            "1.5h",
            "abc",
            "1h15",
            "99999999999999999999",
            "é",
            "5é",
        ] {
            assert!(parse_workout(text).is_err(), "{text}");
        }
        // Could mean hours or minutes, so a unit is required.
        assert!(parse_position("10").is_err());
        assert_eq!(parse_position("0").unwrap(), 0);
        assert_eq!(parse_position("10:00:00").unwrap(), 36_000_000);
    }

    #[test]
    fn formats_times() {
        assert_eq!(clock(36_309_250), "10:05:09");
        assert_eq!(file_name_time(36_309_250), "10h05m09s");
        assert_eq!(ffmpeg_seconds(36_309_025), "36309.025");
    }
}
