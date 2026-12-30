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
    let summary =
        SummarizedInline::build_summary(&segments, INDENT, LINE_HEIGHT, ASCENT, DESCENT, 4, false)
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
    let summary =
        SummarizedInline::build_summary(&segments, INDENT, LINE_HEIGHT, ASCENT, DESCENT, 22, true);
    assert!(summary.is_none());
}

#[test]
fn unsafe_edge_refuses_summarization() {
    let mut segments = fixture_segments();
    segments[1].unsafe_edge = true;
    let summary =
        SummarizedInline::build_summary(&segments, INDENT, LINE_HEIGHT, ASCENT, DESCENT, 22, false);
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
