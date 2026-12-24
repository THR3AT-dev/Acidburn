//! How chunks are cut and played.

use std::fmt;
use std::str::FromStr;

use crate::time::Length;
use crate::{Error, Result};

/// Settings for making a chunk. Each workout can override the saved ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportOptions {
    /// Split the workout into files of this length.
    pub part_length: Option<Length>,
    pub ending: Ending,
    /// Repeat this much of the previous chunk first, as a reminder.
    pub rewind: Option<Length>,
    pub speed: Speed,
}

impl ExportOptions {
    pub(crate) fn check(&self) -> Result<()> {
        let problem = if self.part_length.is_some_and(|p| p < Length::from_secs(60)) {
            "parts must be at least 1 minute long"
        } else if self.rewind.is_some_and(|r| r > Length::from_secs(300)) {
            "the rewind can be at most 5 minutes"
        } else {
            return Ok(());
        };
        Err(Error::InvalidSetting(problem.into()))
    }
}

/// Where files end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Ending {
    /// At a pause in the narration, up to 30 seconds early or late.
    #[default]
    Pause,
    /// Exactly on time, even in the middle of a word.
    Exact,
}

/// A playback speed, in percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Speed(u32);

impl Speed {
    pub const NORMAL: Self = Self(100);

    /// Allows 0.5x to 3x.
    pub fn from_percent(percent: u32) -> Option<Self> {
        (50..=300).contains(&percent).then_some(Self(percent))
    }

    pub const fn as_percent(self) -> u32 {
        self.0
    }

    /// How much of the book plays in this much listening time.
    pub fn book_time(self, listening: Length) -> Length {
        Length::from_ms((listening.as_ms() * u64::from(self.0) + 50) / 100)
    }

    /// How long this much of the book takes to listen to.
    pub fn listening_time(self, book: Length) -> Length {
        let percent = u64::from(self.0);
        Length::from_ms((book.as_ms() * 100 + percent / 2) / percent)
    }
}

impl Default for Speed {
    fn default() -> Self {
        Self::NORMAL
    }
}

/// `1.25x`
impl fmt::Display for Speed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x", f64::from(self.0) / 100.0)
    }
}

/// Reads `1.25` or `1.25x`.
impl FromStr for Speed {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let number = text.trim().trim_end_matches(['x', 'X']);
        number
            .parse::<f64>()
            .ok()
            .map(|speed| speed * 100.0)
            // Finer steps than 0.01 would be silently rounded.
            .filter(|percent| (percent - percent.round()).abs() < 1e-6)
            .and_then(|percent| Self::from_percent(percent.round() as u32))
            .ok_or_else(|| {
                Error::InvalidSetting(format!(
                    "\"{text}\" is not a speed I can use. Try 1.25, or anything from 0.5 to 3"
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_speeds() {
        assert_eq!("1.25x".parse::<Speed>().unwrap(), Speed(125));
        assert_eq!("1".parse::<Speed>().unwrap(), Speed::NORMAL);
        assert_eq!("1.1".parse::<Speed>().unwrap(), Speed(110));
        for text in [
            "", "x", "0", "0.4", "3.1", "-1", "1.255", "fast", "NaN", "inf",
        ] {
            assert!(text.parse::<Speed>().is_err(), "{text}");
        }
        assert_eq!(Speed(125).to_string(), "1.25x");
    }

    #[test]
    fn a_faster_speed_uses_more_of_the_book() {
        let hour = Length::from_secs(3600);
        assert_eq!(Speed(125).book_time(hour), Length::from_secs(4500));
        assert_eq!(Speed(125).listening_time(Length::from_secs(4500)), hour);
    }
}
