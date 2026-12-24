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

/// Where to cut a chunk into parts of `part` each. The last part may be shorter, or
/// slightly longer to avoid a tiny file at the end.
pub fn part_ends(start: Position, end: Position, part: Length) -> Vec<Position> {
    let mut cuts = Vec::new();
    let mut cut = start + part;
    while cut + MIN_LAST_PART <= end {
        cuts.push(cut);
        cut = cut + part;
    }
    cuts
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

    #[test]
    fn cuts_a_chunk_into_parts() {
        let cuts = |start: u64, end: u64| -> Vec<u64> {
            let (start, end) = (Position::from_ms(start), Position::from_ms(end));
            let cuts = part_ends(start, end, Length::from_secs(600));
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
}
