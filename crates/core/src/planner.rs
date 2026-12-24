//! Works out which parts of which files make up a chunk.

use crate::time::{Length, Position};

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

/// A shorter remainder is added to the part before it.
const MIN_LAST_PART: Length = Length::from_secs(30);

pub fn is_finished(position: Position, total: Length) -> bool {
    position + FINISHED_MARGIN > Position::START + total
}

/// Plans a chunk starting at `start`, stopping at the end of the book.
/// Returns `None` if the book is finished.
pub fn plan(files: &[Length], start: Position, length: Length) -> Option<Plan> {
    let total: Length = files.iter().copied().sum();
    if is_finished(start, total) {
        return None;
    }
    let end_of_book = Position::START + total;
    let mut end = (start + length).min(end_of_book);
    if is_finished(end, total) {
        end = end_of_book;
    }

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

/// Cuts a plan into parts of `part` each. The last one may be shorter, or slightly
/// longer to avoid a tiny file at the end.
pub fn split(files: &[Length], whole: &Plan, part: Length) -> Vec<Plan> {
    let mut parts = Vec::new();
    let mut start = whole.start;
    while start < whole.end {
        let left = whole.end.since(start);
        let length = if left < part + MIN_LAST_PART {
            left
        } else {
            part
        };
        parts.extend(plan(files, start, length));
        start = start + length;
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn split_ms(files: &[u64], start: u64, length: u64, part: u64) -> Vec<(u64, u64)> {
        let whole = plan_ms(files, start, length).unwrap();
        let files: Vec<Length> = files.iter().copied().map(Length::from_ms).collect();
        split(&files, &whole, Length::from_ms(part))
            .iter()
            .map(|part| (part.start.as_ms(), part.end.as_ms()))
            .collect()
    }

    #[test]
    fn parts_cover_the_chunk_without_gaps() {
        const TEN: u64 = 600_000;
        let parts = split_ms(&[HOUR, HOUR], HOUR / 2, HOUR, TEN);
        assert_eq!(parts.len(), 6);
        assert_eq!((parts[0].0, parts[5].1), (HOUR / 2, HOUR / 2 + HOUR));
        assert!(parts.windows(2).all(|pair| pair[0].1 == pair[1].0));

        // 25 minutes: two full parts and a short one.
        assert_eq!(
            split_ms(&[HOUR], 0, 1_500_000, TEN)[2],
            (1_200_000, 1_500_000)
        );
        // 20 seconds are left over, so the last part is a little longer.
        let parts = split_ms(&[HOUR], 0, 1_220_000, TEN);
        assert_eq!(parts, [(0, TEN), (TEN, 1_220_000)]);
        // The workout is shorter than one part.
        assert_eq!(split_ms(&[HOUR], 0, 300_000, TEN), [(0, 300_000)]);
    }
}
