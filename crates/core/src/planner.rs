//! Works out which parts of which files make up a chunk.

/// A stretch of one source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub file: usize,
    pub start_ms: u64,
    /// `None` means "to the end of the file".
    pub length_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub start_ms: u64,
    pub end_ms: u64,
    pub segments: Vec<Segment>,
}

/// With less than this left, the book counts as finished.
pub const FINISHED_MARGIN_MS: u64 = 1_000;

/// Slivers this short at a file's edge may contain no complete audio frame,
/// which would make ffmpeg fail.
const MIN_SEGMENT_MS: u64 = 50;

pub fn is_finished(position_ms: u64, total_ms: u64) -> bool {
    position_ms + FINISHED_MARGIN_MS > total_ms
}

/// Plans a chunk starting at `position_ms`, stopping at the end of the book.
/// Returns `None` if the book is finished.
pub fn plan(durations_ms: &[u64], position_ms: u64, length_ms: u64) -> Option<Plan> {
    let total: u64 = durations_ms.iter().sum();
    if is_finished(position_ms, total) {
        return None;
    }
    let mut end_ms = position_ms.saturating_add(length_ms).min(total);
    if is_finished(end_ms, total) {
        end_ms = total;
    }

    let mut segments = Vec::new();
    let mut file_start = 0;
    for (file, &duration) in durations_ms.iter().enumerate() {
        let file_end = file_start + duration;
        let from = position_ms.max(file_start);
        let to = end_ms.min(file_end);
        if to > from && (to - from >= MIN_SEGMENT_MS || end_ms - position_ms < MIN_SEGMENT_MS) {
            segments.push(Segment {
                file,
                start_ms: from - file_start,
                // Reading to the real end avoids clipping if the measurement is slightly off.
                length_ms: (to < file_end).then_some(to - from),
            });
        }
        file_start = file_end;
    }
    Some(Plan {
        start_ms: position_ms,
        end_ms,
        segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 3_600_000;

    fn segment(file: usize, start_ms: u64, length_ms: Option<u64>) -> Segment {
        Segment {
            file,
            start_ms,
            length_ms,
        }
    }

    #[test]
    fn one_hour_run_ten_hours_in() {
        let plan = plan(&[20 * HOUR], 10 * HOUR, HOUR).unwrap();
        assert_eq!((plan.start_ms, plan.end_ms), (10 * HOUR, 11 * HOUR));
        assert_eq!(plan.segments, [segment(0, 10 * HOUR, Some(HOUR))]);
    }

    #[test]
    fn spans_several_files() {
        let plan = plan(&[10_000, 5_000, 10_000], 8_000, 10_000).unwrap();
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
        let plan = plan(&[10_000, 5_000, 10_000], 10_000, 5_000).unwrap();
        assert_eq!(plan.segments, [segment(1, 0, None)]);
    }

    #[test]
    fn stops_at_the_end_of_the_book() {
        let near_end = plan(&[HOUR], HOUR - 600_000, HOUR).unwrap();
        assert_eq!(near_end.end_ms, HOUR);
        assert_eq!(plan(&[HOUR], HOUR, HOUR), None);
        assert_eq!(plan(&[HOUR], 2 * HOUR, HOUR), None);
        assert_eq!(plan(&[], 0, HOUR), None);
        // Half a second would be left over, so it joins this chunk.
        assert_eq!(plan(&[HOUR], 0, HOUR - 500).unwrap().end_ms, HOUR);
    }

    #[test]
    fn skips_slivers_at_file_edges() {
        let plan = plan(&[10_000, 10_000], 9_980, 5_000).unwrap();
        assert_eq!(plan.segments, [segment(1, 0, Some(4_980))]);
    }
}
