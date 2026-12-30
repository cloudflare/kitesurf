// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Native offscreen inline-text break summarization, eviction, and canvas metrics.

use crate::{BreakSummary, EvictionPolicy};

/// Sub-pixel slack matching the line breaker's fit decision.
const FIT_SLACK: f32 = 1e-3;

/// Summary holds a single line with no soft wrap opportunities.
pub const SUMMARY_FLAG_SINGLE_LINE: u32 = 1;

/// Summary came from quirks-mode layout and cannot be replayed exactly.
pub const SUMMARY_FLAG_QUIRKS: u32 = 1 << 1;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// One shaped run ending at a break opportunity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BreakSegment {
    /// Inclusive start byte offset in the source text.
    pub byte_start: u32,
    /// Exclusive end byte offset in the source text.
    pub byte_end: u32,
    /// Full advance width, including any trailing whitespace.
    pub width: f32,
    /// Trailing whitespace advance included in `width`; stripped at line end.
    pub trailing_ws_width: f32,
    /// Whether a forced line break follows this segment.
    pub mandatory_after: bool,
    /// Whether the break boundary falls inside an unsafe-to-break shaping cluster.
    pub unsafe_edge: bool,
}

/// Replayed line geometry computed without re-shaping text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplayedLines {
    /// Number of lines produced, including empty trailing lines after forced breaks.
    pub line_count: u32,
    /// Total block height (`line_count * line_height`).
    pub total_height: f32,
    /// Widest line after indentation and trailing-whitespace stripping.
    pub max_line_width: f32,
}

/// Compact retained representation of an evicted inline text run.
#[derive(Clone, Debug, PartialEq)]
pub struct SummarizedInline {
    /// Fixed-size metrics retained for layout without shaped glyphs.
    pub summary: BreakSummary,
    /// Break segments used to replay line breaks at a new width.
    pub segments: Box<[BreakSegment]>,
}

/// Accumulates greedy line packing for one replay.
struct ReplayState {
    line_width: f32,
    last_trailing: f32,
    line_open: bool,
    line_count: u32,
    max_line_width: f32,
    first_line_indent: f32,
}

impl ReplayState {
    fn new(first_line_indent: f32) -> Self {
        Self {
            line_width: 0.0,
            last_trailing: 0.0,
            line_open: false,
            line_count: 0,
            max_line_width: 0.0,
            first_line_indent,
        }
    }

    fn push(&mut self, segment: &BreakSegment, max_width: f32) {
        if self.line_open
            && self.line_width + segment.width - segment.trailing_ws_width > max_width + FIT_SLACK
        {
            self.finish_line();
        }
        if self.line_open {
            self.line_width += segment.width;
            self.last_trailing = segment.trailing_ws_width;
        } else {
            self.start_line(segment);
        }
        if segment.mandatory_after {
            self.finish_line();
        }
    }

    fn start_line(&mut self, segment: &BreakSegment) {
        let indent = if self.line_count == 0 {
            self.first_line_indent
        } else {
            0.0
        };
        self.line_width = indent + segment.width;
        self.last_trailing = segment.trailing_ws_width;
        self.line_open = true;
    }

    fn finish_line(&mut self) {
        let width = (self.line_width - self.last_trailing).max(0.0);
        self.max_line_width = self.max_line_width.max(width);
        self.line_count += 1;
        self.line_width = 0.0;
        self.last_trailing = 0.0;
        self.line_open = false;
    }

    fn finish(mut self, line_height: f32) -> ReplayedLines {
        if self.line_open {
            self.finish_line();
        }
        ReplayedLines {
            line_count: self.line_count,
            total_height: self.line_count as f32 * line_height,
            max_line_width: self.max_line_width,
        }
    }
}

/// Replays line breaks from `segments` for a given width.
fn replay_segments(
    segments: &[BreakSegment],
    max_width: f32,
    first_line_indent: f32,
    line_height: f32,
) -> ReplayedLines {
    let mut state = ReplayState::new(first_line_indent);
    for segment in segments {
        state.push(segment, max_width);
    }
    state.finish(line_height)
}

/// Fingerprints segment boundaries and flags so stale summaries invalidate.
fn unsafe_edge_hash(segments: &[BreakSegment]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for segment in segments {
        let words = [
            u64::from(segment.byte_start),
            u64::from(segment.byte_end),
            u64::from(segment.mandatory_after),
            u64::from(segment.unsafe_edge),
        ];
        for word in words {
            hash ^= word;
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    }
    hash
}

fn summary_extents(
    segments: &[BreakSegment],
    first_line_indent: f32,
    line_height: f32,
    text_len: u32,
) -> (u32, f32) {
    if segments.is_empty() {
        let line_count = u32::from(text_len > 0);
        let max_content = if text_len > 0 {
            first_line_indent.max(0.0)
        } else {
            0.0
        };
        return (line_count, max_content);
    }
    let replayed = replay_segments(segments, f32::INFINITY, first_line_indent, line_height);
    (replayed.line_count, replayed.max_line_width)
}

impl SummarizedInline {
    /// Build a replayable summary, or `None` when layout cannot be replayed exactly.
    pub fn build_summary(
        segments: &[BreakSegment],
        first_line_indent: f32,
        line_height: f32,
        ascent: f32,
        descent: f32,
        text_len: u32,
        quirks_mode: bool,
    ) -> Option<SummarizedInline> {
        if quirks_mode || segments.iter().any(|segment| segment.unsafe_edge) {
            return None;
        }
        let (line_count, max_content) =
            summary_extents(segments, first_line_indent, line_height, text_len);
        let mut min_content = 0.0_f32;
        for (index, segment) in segments.iter().enumerate() {
            let indent = if index == 0 { first_line_indent } else { 0.0 };
            min_content =
                min_content.max((indent + segment.width - segment.trailing_ws_width).max(0.0));
        }
        let baseline_offset = ascent + (line_height - (ascent + descent)) * 0.5;
        let single_line =
            segments.len() <= 1 && !segments.iter().any(|segment| segment.mandatory_after);
        let summary = BreakSummary {
            min_content,
            max_content,
            first_line_indent,
            line_height,
            baseline_offset,
            ascent,
            descent,
            text_len,
            line_count,
            flags: if single_line {
                SUMMARY_FLAG_SINGLE_LINE
            } else {
                0
            },
            unsafe_edge_hash: unsafe_edge_hash(segments),
        };
        Some(SummarizedInline {
            summary,
            segments: segments.into(),
        })
    }

    /// Replay line count, block height, and widest line at `max_width`.
    pub fn replay_line_breaks(&self, max_width: f32) -> ReplayedLines {
        if self.segments.is_empty() {
            let line_count = self.summary.line_count;
            return ReplayedLines {
                line_count,
                total_height: line_count as f32 * self.summary.line_height,
                max_line_width: self.summary.max_content.max(0.0),
            };
        }
        replay_segments(
            &self.segments,
            max_width,
            self.summary.first_line_indent,
            self.summary.line_height,
        )
    }
}

/// Live shaped payload or its evicted summary.
#[derive(Clone, Debug, PartialEq)]
pub enum InlineStorage<T> {
    /// Shaped payload still resident, with an optional replay summary.
    Live {
        /// Live shaped glyph or run buffer.
        payload: T,
        /// Summary that enables eviction and replay.
        summary: Option<SummarizedInline>,
    },
    /// Shaped payload dropped; only the replay summary remains.
    Evicted {
        /// Summary retained after eviction.
        summary: SummarizedInline,
    },
}

impl<T> InlineStorage<T> {
    /// Drop the live payload when the policy allows eviction and a summary exists.
    pub fn evict_if_eligible(
        &mut self,
        distance_px: f32,
        viewport_height_px: f32,
        policy: EvictionPolicy,
    ) -> bool {
        if !policy.should_evict(distance_px, viewport_height_px) {
            return false;
        }
        let summary = match self {
            Self::Live { summary, .. } => summary.take(),
            Self::Evicted { .. } => None,
        };
        match summary {
            Some(summary) => {
                *self = Self::Evicted { summary };
                true
            }
            None => false,
        }
    }

    /// Whether the shaped payload has been dropped.
    pub fn is_evicted(&self) -> bool {
        matches!(self, Self::Evicted { .. })
    }

    /// Borrow the retained summary, if any.
    pub fn summary(&self) -> Option<&SummarizedInline> {
        match self {
            Self::Live { summary, .. } => summary.as_ref(),
            Self::Evicted { summary } => Some(summary),
        }
    }

    /// Borrow the live payload, if not evicted.
    pub fn live(&self) -> Option<&T> {
        match self {
            Self::Live { payload, .. } => Some(payload),
            Self::Evicted { .. } => None,
        }
    }
}

/// Horizontal alignment passed to canvas text measurement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CanvasTextAlign {
    /// Align the text's left edge to the anchor.
    Left,
    /// Align the text's right edge to the anchor.
    Right,
    /// Center the text around the anchor.
    Center,
    /// Start edge for the current direction; LTR here.
    Start,
    /// End edge for the current direction; LTR here.
    End,
}

/// Canvas 2D `TextMetrics` values computed from shaped advance and font metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CanvasTextMetrics {
    /// Advance width of the measured text.
    pub width: f32,
    /// Distance from the anchor leftwards to the bounding box left edge.
    pub actual_bounding_box_left: f32,
    /// Distance from the anchor rightwards to the bounding box right edge.
    pub actual_bounding_box_right: f32,
    /// Ascent of the ink bounding box above the baseline.
    pub actual_bounding_box_ascent: f32,
    /// Descent of the ink bounding box below the baseline.
    pub actual_bounding_box_descent: f32,
    /// Font ascent above the baseline.
    pub font_bounding_box_ascent: f32,
    /// Font descent below the baseline.
    pub font_bounding_box_descent: f32,
    /// Em-box ascent above the baseline.
    pub em_height_ascent: f32,
    /// Em-box descent below the baseline.
    pub em_height_descent: f32,
}

impl CanvasTextMetrics {
    /// Compute canvas metrics for `total_advance` and font vertical metrics.
    pub fn compute_canvas_metrics(
        total_advance: f32,
        ascent: f32,
        descent: f32,
        align: CanvasTextAlign,
    ) -> CanvasTextMetrics {
        let shift = match align {
            CanvasTextAlign::Left | CanvasTextAlign::Start => 0.0,
            CanvasTextAlign::Right | CanvasTextAlign::End => -total_advance,
            CanvasTextAlign::Center => -total_advance * 0.5,
        };
        CanvasTextMetrics {
            width: total_advance,
            actual_bounding_box_left: -shift,
            actual_bounding_box_right: total_advance + shift,
            actual_bounding_box_ascent: ascent,
            actual_bounding_box_descent: descent,
            font_bounding_box_ascent: ascent,
            font_bounding_box_descent: descent,
            em_height_ascent: ascent,
            em_height_descent: descent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BreakSegment, CanvasTextAlign, CanvasTextMetrics, InlineStorage, ReplayedLines,
        SummarizedInline,
    };
    use crate::EvictionPolicy;

    const INDENT: f32 = 20.0;
    const LINE_HEIGHT: f32 = 24.0;
    const ASCENT: f32 = 15.0;
    const DESCENT: f32 = 5.0;

    fn word(start: u32, end: u32, width: f32, trailing: f32, mandatory: bool) -> BreakSegment {
        BreakSegment {
            byte_start: start,
            byte_end: end,
            width,
            trailing_ws_width: trailing,
            mandatory_after: mandatory,
            unsafe_edge: false,
        }
    }

    fn fixture_segments() -> [BreakSegment; 4] {
        [
            word(0, 6, 60.0, 10.0, false),
            word(6, 11, 50.0, 10.0, false),
            word(11, 17, 55.0, 5.0, true),
            word(17, 22, 45.0, 0.0, false),
        ]
    }

    fn fixture_summary() -> SummarizedInline {
        SummarizedInline::build_summary(
            &fixture_segments(),
            INDENT,
            LINE_HEIGHT,
            ASCENT,
            DESCENT,
            22,
            false,
        )
        .expect("plain segments summarize")
    }

    fn assert_replay(summary: &SummarizedInline, max_width: f32, expected: ReplayedLines) {
        let actual = summary.replay_line_breaks(max_width);
        assert_eq!(actual, expected, "replay differs at {max_width}");
    }

    #[test]
    fn summary_replays_lines_at_every_width() {
        let summary = fixture_summary();
        assert_eq!(summary.summary.min_content, 70.0);
        assert_eq!(summary.summary.max_content, 180.0);
        assert_eq!(summary.summary.baseline_offset, 17.0);
        assert_eq!(summary.summary.line_count, 2);
        assert_eq!(summary.summary.text_len, 22);
        let cases = [
            (75.0, 4, 96.0, 70.0),
            (110.0, 3, 72.0, 100.0),
            (160.0, 3, 72.0, 120.0),
            (f32::INFINITY, 2, 48.0, 180.0),
        ];
        for (max_width, line_count, total_height, max_line_width) in cases {
            let expected = ReplayedLines {
                line_count,
                total_height,
                max_line_width,
            };
            assert_replay(&summary, max_width, expected);
        }
    }

    #[test]
    fn trailing_mandatory_segment_does_not_double_count_lines() {
        let segments = [word(0, 2, 10.0, 0.0, true)];
        let summary =
            SummarizedInline::build_summary(&segments, 0.0, LINE_HEIGHT, ASCENT, DESCENT, 2, false)
                .expect("segments summarize");
        assert_eq!(summary.summary.line_count, 1);
        let replayed = summary.replay_line_breaks(f32::INFINITY);
        assert_eq!(replayed.line_count, 1);
        assert_eq!(replayed.total_height, LINE_HEIGHT);
        assert_eq!(replayed.max_line_width, 10.0);
    }

    #[test]
    fn first_line_indent_counts_toward_min_content() {
        let segments = [word(0, 4, 60.0, 10.0, false)];
        let summary = SummarizedInline::build_summary(
            &segments,
            INDENT,
            LINE_HEIGHT,
            ASCENT,
            DESCENT,
            4,
            false,
        )
        .expect("segments summarize");
        assert_eq!(summary.summary.min_content, 70.0);
    }

    #[test]
    fn replay_uses_subpixel_fit_slack() {
        let segments = [word(0, 1, 50.0, 0.0, false), word(1, 2, 50.0, 0.0, false)];
        let summary =
            SummarizedInline::build_summary(&segments, 0.0, LINE_HEIGHT, ASCENT, DESCENT, 2, false)
                .expect("segments summarize");
        assert_eq!(summary.replay_line_breaks(99.9995).line_count, 1);
        assert_eq!(summary.replay_line_breaks(99.998).line_count, 2);
    }

    #[test]
    fn replay_ignores_trailing_whitespace_when_fitting_line_end() {
        let segments = [word(0, 4, 60.0, 10.0, false), word(4, 8, 50.0, 10.0, false)];
        let summary =
            SummarizedInline::build_summary(&segments, 0.0, LINE_HEIGHT, ASCENT, DESCENT, 8, false)
                .expect("segments summarize");
        let replayed = summary.replay_line_breaks(100.0);
        assert_eq!(replayed.line_count, 1);
        assert_eq!(replayed.max_line_width, 100.0);
        assert_eq!(summary.replay_line_breaks(99.0).line_count, 2);
    }

    #[test]
    fn quirks_mode_refuses_summarization() {
        let segments = fixture_segments();
        let summary = SummarizedInline::build_summary(
            &segments,
            INDENT,
            LINE_HEIGHT,
            ASCENT,
            DESCENT,
            22,
            true,
        );
        assert!(summary.is_none());
    }

    #[test]
    fn unsafe_edge_refuses_summarization() {
        let mut segments = fixture_segments();
        segments[1].unsafe_edge = true;
        let summary = SummarizedInline::build_summary(
            &segments,
            INDENT,
            LINE_HEIGHT,
            ASCENT,
            DESCENT,
            22,
            false,
        );
        assert!(summary.is_none());
    }

    #[test]
    fn pinned_policy_never_evicts() {
        let summary = fixture_summary();
        let payload = vec![1_u32, 2, 3];
        let mut storage = InlineStorage::Live {
            payload: payload.clone(),
            summary: Some(summary),
        };
        let pinned = EvictionPolicy {
            viewport_multiplier: 2.0,
            pinned: true,
        };
        assert!(!storage.evict_if_eligible(10_000.0, 100.0, pinned));
        assert!(!storage.is_evicted());
        assert_eq!(storage.live(), Some(&payload));
    }

    #[test]
    fn eviction_drops_far_payload_and_replays_exact_lines() {
        let summary = fixture_summary();
        let expected = summary.replay_line_breaks(110.0);
        let payload = vec![4_u32, 5, 6];
        let mut storage = InlineStorage::Live {
            payload: payload.clone(),
            summary: Some(summary.clone()),
        };
        let policy = EvictionPolicy::default();
        assert!(!storage.evict_if_eligible(200.0, 100.0, policy));
        assert_eq!(storage.live(), Some(&payload));
        assert!(storage.evict_if_eligible(250.0, 100.0, policy));
        assert!(storage.is_evicted());
        assert!(storage.live().is_none());
        let retained = storage.summary().expect("summary retained after eviction");
        assert_eq!(retained, &summary);
        assert_eq!(retained.replay_line_breaks(110.0), expected);
        assert_eq!((expected.line_count, expected.total_height), (3, 72.0));
    }

    fn metrics(align: CanvasTextAlign) -> CanvasTextMetrics {
        CanvasTextMetrics::compute_canvas_metrics(100.0, 30.0, 10.0, align)
    }

    #[test]
    fn canvas_metrics_shift_with_alignment() {
        let left = metrics(CanvasTextAlign::Left);
        assert_eq!(left.width, 100.0);
        assert_eq!(left.actual_bounding_box_left, 0.0);
        assert_eq!(left.actual_bounding_box_right, 100.0);
        assert_eq!(left.actual_bounding_box_ascent, 30.0);
        assert_eq!(left.actual_bounding_box_descent, 10.0);
        assert_eq!(left.font_bounding_box_ascent, 30.0);
        assert_eq!(left.font_bounding_box_descent, 10.0);
        assert_eq!(left.em_height_ascent, 30.0);
        assert_eq!(left.em_height_descent, 10.0);
        let center = metrics(CanvasTextAlign::Center);
        assert_eq!(center.actual_bounding_box_left, 50.0);
        assert_eq!(center.actual_bounding_box_right, 50.0);
        let right = metrics(CanvasTextAlign::Right);
        assert_eq!(right.actual_bounding_box_left, 100.0);
        assert_eq!(right.actual_bounding_box_right, 0.0);
    }
}
