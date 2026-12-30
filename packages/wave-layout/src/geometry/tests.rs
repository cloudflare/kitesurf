use super::{
    Direction, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect,
    PhysicalSize, WritingMode,
};

const MODES: [WritingMode; 5] = [
    WritingMode::HorizontalTb,
    WritingMode::VerticalRl,
    WritingMode::VerticalLr,
    WritingMode::SidewaysRl,
    WritingMode::SidewaysLr,
];
const DIRECTIONS: [Direction; 2] = [Direction::Ltr, Direction::Rtl];

fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-4,
        "expected {expected}, got {actual}"
    );
}

fn assert_rect_close(actual: PhysicalRect, expected: PhysicalRect) {
    assert_close(actual.x, expected.x);
    assert_close(actual.y, expected.y);
    assert_close(actual.width, expected.width);
    assert_close(actual.height, expected.height);
}

fn assert_edges_close(actual: PhysicalEdges, expected: PhysicalEdges) {
    assert_close(actual.top, expected.top);
    assert_close(actual.right, expected.right);
    assert_close(actual.bottom, expected.bottom);
    assert_close(actual.left, expected.left);
}

#[test]
fn writing_mode_reports_vertical_axes() {
    assert!(!WritingMode::HorizontalTb.is_vertical());
    assert!(WritingMode::VerticalRl.is_vertical());
    assert!(WritingMode::VerticalLr.is_vertical());
    assert!(WritingMode::SidewaysRl.is_vertical());
    assert!(WritingMode::SidewaysLr.is_vertical());
}

#[test]
fn logical_size_round_trips_for_all_modes() {
    let size = LogicalSize {
        inline: 120.0,
        block: 45.0,
    };
    for mode in MODES {
        let physical = size.to_physical(mode);
        let logical = physical.to_logical(mode);
        assert_close(logical.inline, size.inline);
        assert_close(logical.block, size.block);
    }
}

#[test]
fn logical_edges_round_trip_for_all_modes_and_directions() {
    let edges = LogicalEdges {
        inline_start: 1.0,
        inline_end: 2.0,
        block_start: 3.0,
        block_end: 4.0,
    };
    for mode in MODES {
        for dir in DIRECTIONS {
            let physical = edges.to_physical(mode, dir);
            let logical = physical.to_logical(mode, dir);
            assert_close(logical.inline_start, edges.inline_start);
            assert_close(logical.inline_end, edges.inline_end);
            assert_close(logical.block_start, edges.block_start);
            assert_close(logical.block_end, edges.block_end);
        }
    }
}

#[test]
fn a_rect_is_as_large_wherever_it_is() {
    let container = PhysicalSize {
        width: 9_000.0,
        height: 9_000.0,
    };
    let size = LogicalSize {
        inline: 31.7,
        block: 23.6,
    };
    for mode in MODES {
        for dir in DIRECTIONS {
            for step in 0..200_u8 {
                let inline = f32::from(step) * 33.7;
                let block = f32::from(step) * 25.6;
                let origin = LogicalPoint { inline, block };
                let physical = LogicalRect { origin, size }.to_physical(container, mode, dir);
                let expected = size.to_physical(mode);
                assert_eq!(physical.width, expected.width, "{mode:?} {dir:?}");
                assert_eq!(physical.height, expected.height, "{mode:?} {dir:?}");
            }
        }
    }
}

#[test]
fn logical_rect_round_trips_for_all_modes_and_directions() {
    let container = PhysicalSize {
        width: 200.0,
        height: 100.0,
    };
    let rect = LogicalRect {
        origin: LogicalPoint {
            inline: 10.0,
            block: 20.0,
        },
        size: LogicalSize {
            inline: 30.0,
            block: 40.0,
        },
    };
    for mode in MODES {
        for dir in DIRECTIONS {
            let physical = rect.to_physical(container, mode, dir);
            let logical = physical.to_logical(container, mode, dir);
            assert_close(logical.origin.inline, rect.origin.inline);
            assert_close(logical.origin.block, rect.origin.block);
            assert_close(logical.size.inline, rect.size.inline);
            assert_close(logical.size.block, rect.size.block);
        }
    }
}

#[test]
fn explicit_logical_edges_match_physical_sides() {
    let edges = LogicalEdges {
        inline_start: 1.0,
        inline_end: 2.0,
        block_start: 3.0,
        block_end: 4.0,
    };
    let cases = [
        (
            WritingMode::HorizontalTb,
            Direction::Ltr,
            PhysicalEdges {
                top: 3.0,
                right: 2.0,
                bottom: 4.0,
                left: 1.0,
            },
        ),
        (
            WritingMode::HorizontalTb,
            Direction::Rtl,
            PhysicalEdges {
                top: 3.0,
                right: 1.0,
                bottom: 4.0,
                left: 2.0,
            },
        ),
        (
            WritingMode::VerticalRl,
            Direction::Ltr,
            PhysicalEdges {
                top: 1.0,
                right: 3.0,
                bottom: 2.0,
                left: 4.0,
            },
        ),
        (
            WritingMode::VerticalRl,
            Direction::Rtl,
            PhysicalEdges {
                top: 2.0,
                right: 3.0,
                bottom: 1.0,
                left: 4.0,
            },
        ),
        (
            WritingMode::VerticalLr,
            Direction::Ltr,
            PhysicalEdges {
                top: 1.0,
                right: 4.0,
                bottom: 2.0,
                left: 3.0,
            },
        ),
        (
            WritingMode::VerticalLr,
            Direction::Rtl,
            PhysicalEdges {
                top: 2.0,
                right: 4.0,
                bottom: 1.0,
                left: 3.0,
            },
        ),
    ];
    for (mode, dir, expected) in cases {
        let physical = edges.to_physical(mode, dir);
        assert_edges_close(physical, expected);
        let logical = physical.to_logical(mode, dir);
        assert_close(logical.inline_start, edges.inline_start);
        assert_close(logical.inline_end, edges.inline_end);
        assert_close(logical.block_start, edges.block_start);
        assert_close(logical.block_end, edges.block_end);
    }
}

#[test]
fn explicit_logical_rects_match_physical_coordinates() {
    let container = PhysicalSize {
        width: 200.0,
        height: 100.0,
    };
    let rect = LogicalRect {
        origin: LogicalPoint {
            inline: 10.0,
            block: 20.0,
        },
        size: LogicalSize {
            inline: 30.0,
            block: 40.0,
        },
    };
    let cases = [
        (
            WritingMode::HorizontalTb,
            Direction::Ltr,
            PhysicalRect {
                x: 10.0,
                y: 20.0,
                width: 30.0,
                height: 40.0,
            },
        ),
        (
            WritingMode::HorizontalTb,
            Direction::Rtl,
            PhysicalRect {
                x: 160.0,
                y: 20.0,
                width: 30.0,
                height: 40.0,
            },
        ),
        (
            WritingMode::VerticalRl,
            Direction::Ltr,
            PhysicalRect {
                x: 140.0,
                y: 10.0,
                width: 40.0,
                height: 30.0,
            },
        ),
        (
            WritingMode::VerticalRl,
            Direction::Rtl,
            PhysicalRect {
                x: 140.0,
                y: 60.0,
                width: 40.0,
                height: 30.0,
            },
        ),
        (
            WritingMode::VerticalLr,
            Direction::Ltr,
            PhysicalRect {
                x: 20.0,
                y: 10.0,
                width: 40.0,
                height: 30.0,
            },
        ),
        (
            WritingMode::VerticalLr,
            Direction::Rtl,
            PhysicalRect {
                x: 20.0,
                y: 60.0,
                width: 40.0,
                height: 30.0,
            },
        ),
    ];
    for (mode, dir, expected) in cases {
        let physical = rect.to_physical(container, mode, dir);
        assert_rect_close(physical, expected);
        let logical = physical.to_logical(container, mode, dir);
        assert_close(logical.origin.inline, rect.origin.inline);
        assert_close(logical.origin.block, rect.origin.block);
        assert_close(logical.size.inline, rect.size.inline);
        assert_close(logical.size.block, rect.size.block);
    }
}
