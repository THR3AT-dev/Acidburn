//! Places in a book and lengths of audio. Both are whole milliseconds, but separate
//! types, so that one cannot be passed where the other belongs.

use std::fmt;
use std::iter::Sum;
use std::ops::{Add, Sub};
use std::str::FromStr;

use crate::{Error, Result};

/// A place in a book, counted from its start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position(u64);

/// An amount of audio.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Length(u64);

impl Position {
    pub const START: Self = Self(0);

    pub const fn from_ms(ms: u64) -> Self {
        Self(ms)
    }

    pub const fn as_ms(self) -> u64 {
        self.0
    }

    /// Moves back, stopping at the start of the book.
    pub const fn back(self, length: Length) -> Self {
        Self(self.0.saturating_sub(length.0))
    }

    /// How far this is past `earlier`, or zero if it is not.
    pub const fn since(self, earlier: Self) -> Length {
        Length(self.0.saturating_sub(earlier.0))
    }
}

impl Length {
    pub const ZERO: Self = Self(0);

    pub const fn from_ms(ms: u64) -> Self {
        Self(ms)
    }

    pub const fn from_secs(seconds: u64) -> Self {
        Self(seconds * 1000)
    }

    pub const fn as_ms(self) -> u64 {
        self.0
    }

    pub const fn abs_diff(self, other: Self) -> Self {
        Self(self.0.abs_diff(other.0))
    }

    /// `36309.250`, as ffmpeg expects.
    pub(crate) fn ffmpeg_seconds(self) -> String {
        format!("{}.{:03}", self.0 / 1000, self.0 % 1000)
    }
}

impl Add<Length> for Position {
    type Output = Self;

    fn add(self, length: Length) -> Self {
        Self(self.0 + length.0)
    }
}

impl Add for Length {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self(self.0 + other.0)
    }
}

/// Stops at zero.
impl Sub for Length {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        Self(self.0.saturating_sub(other.0))
    }
}

impl Sum for Length {
    fn sum<I: Iterator<Item = Self>>(lengths: I) -> Self {
        lengths.fold(Self::ZERO, Add::add)
    }
}

/// `10:05:09`
impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (h, m, s) = split(self.0);
        write!(f, "{h}:{m:02}:{s:02}")
    }
}

/// `1:05:09`
impl fmt::Display for Length {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Position(self.0).fmt(f)
    }
}

/// Reads `1h`, `45m`, `1h15m`, `1:15:00`, or bare minutes (`45`).
impl FromStr for Length {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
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
            Some(ms) => Ok(Self(ms)),
            None => Err(Error::InvalidTime(format!(
                "\"{text}\" is not a length I understand. Try 45m, 1h, 1h15m or 1:15:00"
            ))),
        }
    }
}

/// Reads `10h`, `10h15m`, `10:15:00` or `0`.
impl FromStr for Position {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let text = text.trim();
        if text == "0" {
            return Ok(Self::START);
        }
        parse(text).map(Self).ok_or_else(|| {
            Error::InvalidTime(format!(
                "\"{text}\" is not a position I understand. Try 10h, 10h15m or 10:15:00"
            ))
        })
    }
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

/// `10h05m09s`, for use in file names.
pub(crate) fn file_name_time(position: Position) -> String {
    let (h, m, s) = split(position.0);
    format!("{h:02}h{m:02}m{s:02}s")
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
            assert_eq!(
                text.parse::<Length>().unwrap(),
                Length(minutes * 60_000),
                "{text}"
            );
        }
        assert_eq!("30s".parse::<Length>().unwrap(), Length(30_000));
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
            assert!(text.parse::<Length>().is_err(), "{text}");
        }
        // Could mean hours or minutes, so a unit is required.
        assert!("10".parse::<Position>().is_err());
        assert_eq!("0".parse::<Position>().unwrap(), Position::START);
        assert_eq!(
            "10:00:00".parse::<Position>().unwrap(),
            Position(36_000_000)
        );
    }

    #[test]
    fn formats_times() {
        assert_eq!(Position(36_309_250).to_string(), "10:05:09");
        assert_eq!(file_name_time(Position(36_309_250)), "10h05m09s");
        assert_eq!(Length(36_309_025).ffmpeg_seconds(), "36309.025");
    }
}
