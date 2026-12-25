//! Works out where a chunk is cut, and which parts of which files it is made of.

use std::ops::RangeInclusive;

use crate::options::{Ending, ExportOptions};
use crate::parallel::parallel;
use crate::time::{Length, Position};
use crate::{Error, Result};

/// A stretch of one source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub file: usize,
    /// How far into the file it starts.
    pub offset: Length,
    /// `None` means "to the end of the file".
    pub length: Option<Length>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub start: Position,
    pub end: Position,
    pub segments: Vec<Segment>,
}

/// With less than this left, the book counts as finished.
const FINISHED_MARGIN: Length = Length::from_secs(1);

/// Slivers this short at a file's edge may contain no complete audio frame,
/// which would make ffmpeg fail.
const MIN_SEGMENT: Length = Length::from_ms(50);

/// How far a cut may move to reach a pause, in listening time.
const PAUSE_REACH: Length = Length::from_secs(30);

/// A shorter remainder is added to the part before it. In listening time.
const MIN_LAST_PART: Length = Length::from_secs(30);

/// Where a chunk starts, and where each of its parts ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cuts {
    pub start: Position,
    /// Never empty. The last one is the end of the chunk.
    pub ends: Vec<Position>,
}

impl Cuts {
    pub fn end(&self) -> Position {
        self.ends[self.ends.len() - 1]
    }
}

pub fn is_finished(position: Position, total: Length) -> bool {
    position + FINISHED_MARGIN > Position::START + total
}

/// Moves an end that is past the end of the book, or only just before it, to exactly there.
fn within_book(end: Position, total: Length) -> Position {
    if is_finished(end, total) {
        Position::START + total
    } else {
        end
    }
}

/// Decides where to cut a chunk that continues from `position` in a book of length `total`
/// and adds `length` of listening. Returns `None` if the book is finished.
///
/// `find_pause` gets the ideal place for a cut and the range it may move in. It must return
/// a place in that range. It is called from several threads at once.
///
/// The options must have passed [`ExportOptions::check`]: parts under a minute could not
/// move to a pause and still keep their minimum length.
pub fn cut(
    position: Position,
    total: Length,
    length: Length,
    options: &ExportOptions,
    find_pause: impl Fn(Position, RangeInclusive<Position>) -> Result<Position> + Sync,
) -> Result<Option<Cuts>> {
    if is_finished(position, total) {
        return Ok(None);
    }
    let speed = options.speed;
    let to_pause = |target: Position, range: RangeInclusive<Position>| {
        if options.ending == Ending::Exact || range.start() == range.end() {
            return Ok(target);
        }
        let found = find_pause(target, range.clone())?;
        debug_assert!(range.contains(&found), "{found:?} is not in {range:?}");
        Ok(found)
    };
    // A cut never moves by more than a quarter of what it ends.
    let reach_for =
        |length: Length| speed.book_time(PAUSE_REACH.min(Length::from_ms(length.as_ms() / 4)));

    let mut start = position;
    if let Some(rewind) = options.rewind {
        let rewind = speed.book_time(rewind);
        start = position.back(rewind);
        if start > Position::START {
            let reach = Length::from_ms(rewind.as_ms() / 2);
            start = to_pause(start, start.back(reach)..=start + reach)?;
        }
    }

    let end_of_book = Position::START + total;
    let mut end = within_book(position + speed.book_time(length), total);
    let reach = reach_for(length);
    if options.ending == Ending::Pause && end_of_book.since(end) <= reach {
        end = end_of_book;
    } else {
        end = within_book(to_pause(end, end.back(reach)..=end + reach)?, total);
    }

    let mut ends = Vec::new();
    if let Some(part) = options.part_length {
        let min_last = speed.book_time(MIN_LAST_PART);
        let reach = reach_for(part);
        // The end has already moved, so the last cut may have less room after it.
        let latest = end.back(min_last);
        let targets = part_ends(start, end, speed.book_time(part), min_last);
        ends = parallel(&targets, |&target| {
            to_pause(target, target.back(reach)..=(target + reach).min(latest))
        })
        .into_iter()
        .collect::<Result<_>>()?;
    }
    ends.push(end);
    Ok(Some(Cuts { start, ends }))
}

/// Plans every part of a chunk. Fails if one would have no audio: leaving it out would move the
/// position past something that was never exported.
pub fn plan_parts(files: &[Length], cuts: &Cuts) -> Result<Vec<Plan>> {
    let mut from = cuts.start;
    let mut parts = Vec::new();
    for &to in &cuts.ends {
        let part = plan(files, from, to.since(from))
            .filter(|part| !part.segments.is_empty())
            .ok_or(Error::EmptyPart)?;
        parts.push(part);
        from = to;
    }
    Ok(parts)
}

/// Plans a chunk starting at `start`, stopping at the end of the book.
/// Returns `None` if the book is finished.
pub fn plan(files: &[Length], start: Position, length: Length) -> Option<Plan> {
    let total: Length = files.iter().copied().sum();
    if is_finished(start, total) {
        return None;
    }
    let end = within_book(start + length, total);

    let mut segments = Vec::new();
    let mut file_start = Position::START;
    for (file, &duration) in files.iter().enumerate() {
        let file_end = file_start + duration;
        let from = start.max(file_start);
        let to = end.min(file_end);
        let is_sliver = to.since(from) < MIN_SEGMENT && end.since(start) >= MIN_SEGMENT;
        if to > from && !is_sliver {
            segments.push(Segment {
                file,
                offset: from.since(file_start),
                // Reading to the real end avoids clipping if the measurement is slightly off.
                length: (to < file_end).then_some(to.since(from)),
            });
        }
        file_start = file_end;
    }
    Some(Plan {
        start,
        end,
        segments,
    })
}

/// Where to cut a chunk into parts of `part` each. The last part may be shorter, but not
/// shorter than `min_last`: it is slightly longer instead.
fn part_ends(start: Position, end: Position, part: Length, min_last: Length) -> Vec<Position> {
    let mut cuts = Vec::new();
    let mut cut = start + part;
    while cut + min_last <= end {
        cuts.push(cut);
        cut = cut + part;
    }
    cuts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::Speed;

    const HOUR: u64 = 3_600_000;

    fn segment(file: usize, offset_ms: u64, length_ms: Option<u64>) -> Segment {
        Segment {
            file,
            offset: Length::from_ms(offset_ms),
            length: length_ms.map(Length::from_ms),
        }
    }

    /// Plans with plain milliseconds, to keep the tests short.
    fn plan_ms(files: &[u64], start: u64, length: u64) -> Option<Plan> {
        let files: Vec<Length> = files.iter().copied().map(Length::from_ms).collect();
        plan(&files, Position::from_ms(start), Length::from_ms(length))
    }

    #[test]
    fn one_hour_run_ten_hours_in() {
        let plan = plan_ms(&[20 * HOUR], 10 * HOUR, HOUR).unwrap();
        assert_eq!(plan.start.as_ms(), 10 * HOUR);
        assert_eq!(plan.end.as_ms(), 11 * HOUR);
        assert_eq!(plan.segments, [segment(0, 10 * HOUR, Some(HOUR))]);
    }

    #[test]
    fn spans_several_files() {
        let plan = plan_ms(&[10_000, 5_000, 10_000], 8_000, 10_000).unwrap();
        assert_eq!(
            plan.segments,
            [
                segment(0, 8_000, None),
                segment(1, 0, None),
                segment(2, 0, Some(3_000)),
            ]
        );
    }

    #[test]
    fn starts_and_ends_cleanly_on_file_boundaries() {
        let plan = plan_ms(&[10_000, 5_000, 10_000], 10_000, 5_000).unwrap();
        assert_eq!(plan.segments, [segment(1, 0, None)]);
    }

    #[test]
    fn stops_at_the_end_of_the_book() {
        let near_end = plan_ms(&[HOUR], HOUR - 600_000, HOUR).unwrap();
        assert_eq!(near_end.end.as_ms(), HOUR);
        assert_eq!(plan_ms(&[HOUR], HOUR, HOUR), None);
        assert_eq!(plan_ms(&[HOUR], 2 * HOUR, HOUR), None);
        assert_eq!(plan_ms(&[], 0, HOUR), None);
        // Half a second would be left over, so it joins this chunk.
        assert_eq!(plan_ms(&[HOUR], 0, HOUR - 500).unwrap().end.as_ms(), HOUR);
    }

    #[test]
    fn skips_slivers_at_file_edges() {
        let plan = plan_ms(&[10_000, 10_000], 9_980, 5_000).unwrap();
        assert_eq!(plan.segments, [segment(1, 0, Some(4_980))]);
    }

    #[test]
    fn cuts_a_chunk_into_parts() {
        let cuts = |start: u64, end: u64| -> Vec<u64> {
            let (start, end) = (Position::from_ms(start), Position::from_ms(end));
            let cuts = part_ends(start, end, Length::from_secs(600), MIN_LAST_PART);
            cuts.into_iter().map(Position::as_ms).collect()
        };
        assert_eq!(cuts(HOUR, 2 * HOUR).len(), 5);
        assert_eq!(cuts(HOUR, 2 * HOUR)[0], HOUR + 600_000);
        // 25 minutes: two full parts and a short one.
        assert_eq!(cuts(0, 1_500_000), [600_000, 1_200_000]);
        // 20 seconds would be left over, so the last part is a little longer.
        assert_eq!(cuts(0, 1_220_000), [600_000]);
        // The workout is shorter than one part.
        assert_eq!(cuts(0, 300_000), [0; 0]);
    }

    #[test]
    fn a_part_without_audio_is_an_error() {
        let files = [Length::from_secs(60), Length::from_secs(60)];
        let parts = |ends: &[u64]| {
            let cuts = Cuts {
                start: secs(30),
                ends: ends.iter().copied().map(secs).collect(),
            };
            plan_parts(&files, &cuts)
        };
        let planned = parts(&[90, 120]).unwrap();
        assert_eq!(planned.len(), 2);
        assert_eq!((planned[1].start, planned[1].end), (secs(90), secs(120)));
        // The second part lies past the end of the book.
        assert!(matches!(parts(&[120, 150]), Err(Error::EmptyPart)));
        // The second part has no length.
        assert!(matches!(parts(&[90, 90]), Err(Error::EmptyPart)));
    }

    fn secs(seconds: u64) -> Position {
        Position::from_ms(seconds * 1000)
    }

    fn options(percent: u32, part: Option<u64>, rewind: Option<u64>) -> ExportOptions {
        ExportOptions {
            part_length: part.map(Length::from_ms),
            rewind: rewind.map(Length::from_ms),
            speed: Speed::from_percent(percent).unwrap(),
            ending: Ending::Pause,
        }
    }

    /// The ways a pause finder can make things difficult.
    #[derive(Debug, Clone, Copy)]
    enum Finder {
        Earliest,
        Latest,
        NoPause,
        /// Jumps between both extremes, differently for each seed.
        Mixed(u64),
    }

    impl Finder {
        fn find(self, target: Position, range: &RangeInclusive<Position>) -> Position {
            assert!(range.contains(&target), "{target:?} is not in {range:?}");
            match self {
                Self::Earliest => *range.start(),
                Self::Latest => *range.end(),
                Self::NoPause => target,
                Self::Mixed(seed) => {
                    let mixed = (target.as_ms() + seed).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    if mixed >> 63 == 0 {
                        *range.start()
                    } else {
                        *range.end()
                    }
                }
            }
        }
    }

    /// Checks everything that must hold for any chunk, wherever the pauses are.
    fn check_cuts(
        position: Position,
        total: Length,
        length: Length,
        options: &ExportOptions,
        finder: Finder,
    ) {
        let case = format_args!("{position:?} of {total:?}, {length:?}, {options:?}, {finder:?}");
        let cuts = cut(position, total, length, options, |target, range| {
            Ok(finder.find(target, &range))
        });
        let cuts = cuts.unwrap().unwrap_or_else(|| panic!("{case}"));
        let speed = options.speed;
        let (start, end) = (cuts.start, cuts.end());
        let end_of_book = Position::START + total;

        assert!(start <= position, "{case}: {cuts:?}");
        match options.rewind {
            None => assert_eq!(start, position, "{case}"),
            Some(rewind) => {
                let most = Length::from_ms(speed.book_time(rewind).as_ms() * 3 / 2);
                assert!(position.since(start) <= most, "{case}: {cuts:?}");
            }
        }

        assert!(end > position && end <= end_of_book, "{case}: {cuts:?}");
        let on_time = position + speed.book_time(length);
        let mut reach = Length::ZERO;
        if options.ending == Ending::Pause {
            reach = Length::from_secs(30).min(Length::from_ms(length.as_ms() / 4));
            reach = speed.book_time(reach);
        }
        if end_of_book <= on_time + reach {
            assert_eq!(end, end_of_book, "{case}");
        } else if end != end_of_book {
            assert!(!is_finished(end, total), "{case}: {cuts:?}");
            assert!(end >= on_time.back(reach), "{case}: {cuts:?}");
            assert!(end <= on_time + reach, "{case}: {cuts:?}");
        }

        assert!(plan_parts(&[total], &cuts).is_ok(), "{case}: {cuts:?}");
        let mut from = start;
        for &to in &cuts.ends {
            assert!(to > from, "{case}: {cuts:?}");
            let heard = speed.listening_time(to.since(from));
            let is_whole_chunk = cuts.ends.len() == 1;
            assert!(
                is_whole_chunk || heard >= Length::from_secs(30),
                "{case}: a part of {heard:?} in {cuts:?}"
            );
            if let Some(part) = options.part_length {
                // A remainder of 30 s, and 30 s for the pause before it.
                let most = part + Length::from_secs(60);
                assert!(heard <= most, "{case}: a part of {heard:?} in {cuts:?}");
            }
            from = to;
        }
        if options.part_length.is_none() {
            assert_eq!(cuts.ends.len(), 1, "{case}");
        }
    }

    #[test]
    fn cuts_are_sound_at_every_speed_wherever_the_pauses_are() {
        let total = Length::from_ms(3_600_123);
        let positions = [0, 4_000, 420_000, 1_777_777, 3_300_000, 3_590_000];
        let lengths = [10_000, 60_000, 89_999, 125_000, 250_000, 255_000, 900_001];
        let finders = [
            Finder::Earliest,
            Finder::Latest,
            Finder::NoPause,
            Finder::Mixed(1),
            Finder::Mixed(2),
        ];
        for percent in [50, 75, 100, 133, 200, 300] {
            for part in [
                None,
                Some(60_000),
                Some(60_005),
                Some(90_000),
                Some(120_000),
            ] {
                for rewind in [None, Some(1_000), Some(10_000), Some(300_000)] {
                    for ending in [Ending::Pause, Ending::Exact] {
                        let options = ExportOptions {
                            ending,
                            ..options(percent, part, rewind)
                        };
                        options.check().unwrap();
                        // Exact cuts never look for a pause.
                        let finders = if ending == Ending::Exact {
                            &finders[..1]
                        } else {
                            &finders[..]
                        };
                        for position in positions.map(Position::from_ms) {
                            for length in lengths.map(Length::from_ms) {
                                for &finder in finders {
                                    check_cuts(position, total, length, &options, finder);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_last_cut_leaves_room_for_the_last_part() {
        // The export that used to fail: at 3x a cut may move by 90 s of the book. The end
        // moves from 750 s to 810 s here, exactly 90 s after the second cut's target.
        let ranges = std::sync::Mutex::new(Vec::new());
        let cuts = cut(
            Position::START,
            Length::from_secs(3600),
            Length::from_secs(250),
            &options(300, Some(120_000), None),
            |target, range| {
                let found = if target == secs(750) {
                    secs(810)
                } else {
                    *range.end()
                };
                ranges.lock().unwrap().push((target, range));
                Ok(found)
            },
        );
        assert_eq!(cuts.unwrap().unwrap().ends, [450, 720, 810].map(secs));
        let mut ranges = ranges.into_inner().unwrap();
        ranges.sort_by_key(|(target, _)| *target);
        assert_eq!(
            ranges,
            [
                (secs(360), secs(270)..=secs(450)),
                // It can still move back the full distance, so it can reach a pause.
                (secs(720), secs(630)..=secs(720)),
                (secs(750), secs(660)..=secs(840)),
            ]
        );
    }

    #[test]
    fn the_shortest_last_part_is_measured_in_listening_time() {
        let ends = |percent, length| {
            let options = ExportOptions {
                ending: Ending::Exact,
                ..options(percent, Some(60_000), None)
            };
            let book = Length::from_secs(3600);
            let cuts = cut(
                Position::START,
                book,
                Length::from_secs(length),
                &options,
                |_, _| panic!("exact cuts need no pauses"),
            );
            cuts.unwrap().unwrap().ends
        };
        for percent in [50, 100, 300] {
            assert_eq!(ends(percent, 90).len(), 2, "{percent}%");
            assert_eq!(ends(percent, 89).len(), 1, "{percent}%");
        }
    }

    #[test]
    fn a_pause_just_before_the_end_of_the_book_finishes_it() {
        // The end of the book is just out of reach, but the pause is right before it.
        let total = Length::from_ms(630_500);
        let length = Length::from_secs(600);
        let cuts = cut(
            Position::START,
            total,
            length,
            &options(100, None, None),
            |_, range| Ok(*range.end()),
        );
        assert_eq!(cuts.unwrap().unwrap().end(), Position::START + total);
    }

    #[test]
    fn a_finished_book_has_no_cuts_and_errors_are_passed_on() {
        let total = Length::from_secs(3600);
        let ten = Length::from_secs(600);
        let split = options(100, Some(60_000), None);
        let at_end = cut(Position::START + total, total, ten, &split, |target, _| {
            Ok(target)
        });
        assert_eq!(at_end.unwrap(), None);
        // Only a cut between parts fails here.
        let failed = cut(Position::START, total, ten, &split, |target, _| {
            if target == secs(120) {
                Err(Error::NotConfigured("test"))
            } else {
                Ok(target)
            }
        });
        assert!(matches!(failed, Err(Error::NotConfigured("test"))));
    }
}
