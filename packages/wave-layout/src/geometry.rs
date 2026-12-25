// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

/// Writing mode selecting the logical inline and block axes.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum WritingMode {
    #[default]
    HorizontalTb,
    VerticalRl,
    VerticalLr,
    SidewaysRl,
    SidewaysLr,
}

impl WritingMode {
    /// Whether the inline axis is vertical.
    pub fn is_vertical(self) -> bool {
        !matches!(self, Self::HorizontalTb)
    }

    /// Whether the line's over side is the physical right edge.
    pub fn over_is_right(self) -> bool {
        matches!(self, Self::VerticalRl | Self::VerticalLr | Self::SidewaysRl)
    }

    /// Whether the block-start edge is the line's over side.
    pub fn block_start_is_over(self) -> bool {
        !matches!(self, Self::VerticalLr)
    }

    /// Whether the block-start edge is the physical right edge.
    pub fn starts_right(self) -> bool {
        matches!(self, Self::VerticalRl | Self::SidewaysRl)
    }
}

/// Inline direction for logical geometry.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
}

/// Size on the logical inline and block axes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LogicalSize {
    pub inline: f32,
    pub block: f32,
}

impl LogicalSize {
    /// Convert this size to physical axes for `mode`.
    pub fn to_physical(self, mode: WritingMode) -> PhysicalSize {
        if mode.is_vertical() {
            PhysicalSize {
                width: self.block,
                height: self.inline,
            }
        } else {
            PhysicalSize {
                width: self.inline,
                height: self.block,
            }
        }
    }
}

/// Point on the logical inline and block axes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LogicalPoint {
    pub inline: f32,
    pub block: f32,
}

/// Rectangle expressed on the logical inline and block axes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LogicalRect {
    pub origin: LogicalPoint,
    pub size: LogicalSize,
}

impl LogicalRect {
    /// Convert this rectangle to physical coordinates within `container`.
    pub fn to_physical(
        self,
        container: PhysicalSize,
        mode: WritingMode,
        dir: Direction,
    ) -> PhysicalRect {
        let mapping = AxisMapping::new(mode, dir);
        let inline = offset_from_side(
            container,
            mapping.inline_start,
            self.origin.inline,
            self.size.inline,
        );
        let block = offset_from_side(
            container,
            mapping.block_start,
            self.origin.block,
            self.size.block,
        );
        let (x, y) = if mode.is_vertical() {
            (block, inline)
        } else {
            (inline, block)
        };
        // The size does not come from the two edges. Each of them is rounded, so a box would be a
        // little larger or smaller than its content just because of where it is.
        let PhysicalSize { width, height } = self.size.to_physical(mode);
        PhysicalRect {
            x,
            y,
            width,
            height,
        }
    }
}

/// Edges expressed on the logical inline and block axes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LogicalEdges {
    pub inline_start: f32,
    pub inline_end: f32,
    pub block_start: f32,
    pub block_end: f32,
}

impl LogicalEdges {
    /// Convert these edges to physical sides for `mode` and `dir`.
    pub fn to_physical(self, mode: WritingMode, dir: Direction) -> PhysicalEdges {
        let mapping = AxisMapping::new(mode, dir);
        let mut edges = PhysicalEdges::default();
        edges.set(mapping.inline_start, self.inline_start);
        edges.set(mapping.inline_end, self.inline_end);
        edges.set(mapping.block_start, self.block_start);
        edges.set(mapping.block_end, self.block_end);
        edges
    }
}

/// Size on the physical width and height axes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PhysicalSize {
    pub width: f32,
    pub height: f32,
}

impl PhysicalSize {
    /// Convert this size to logical axes for `mode`.
    pub fn to_logical(self, mode: WritingMode) -> LogicalSize {
        if mode.is_vertical() {
            LogicalSize {
                inline: self.height,
                block: self.width,
            }
        } else {
            LogicalSize {
                inline: self.width,
                block: self.height,
            }
        }
    }
}

/// Point in physical coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PhysicalPoint {
    pub x: f32,
    pub y: f32,
}

/// Rectangle in physical coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PhysicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Round half away from zero, as `f32::round` does, without the `roundf` libcall wasm lacks.
#[inline]
pub(crate) fn round_away(value: f32) -> f32 {
    let whole = value.trunc();
    let part = value - whole;
    if part >= 0.5 {
        whole + 1.0
    } else if part <= -0.5 {
        whole - 1.0
    } else {
        whole
    }
}

/// Round a paint coordinate to a whole pixel, absorbing float noise below 1/64 px.
pub fn snap_to_pixel(value: f32) -> f32 {
    (round_away(value * 64.0) / 64.0 + 0.5).floor()
}

/// Width between an edge already snapped to `snapped_start` and the snapped far edge.
fn snap_extent(start: f32, snapped_start: f32, extent: f32) -> f32 {
    let snapped = snap_to_pixel(start + extent) - snapped_start;
    if snapped == 0.0 && extent > 4.0 / 64.0 {
        1.0
    } else {
        snapped.max(0.0)
    }
}

impl PhysicalRect {
    /// Round both edges of each axis to whole pixels, to paint a box.
    /// Layout geometry stays fractional, and a visible box keeps at least one pixel.
    pub fn pixel_snapped(self) -> Self {
        let x = snap_to_pixel(self.x);
        let y = snap_to_pixel(self.y);
        Self {
            x,
            y,
            width: snap_extent(self.x, x, self.width),
            height: snap_extent(self.y, y, self.height),
        }
    }

    /// Convert this rectangle to logical coordinates within `container`.
    pub fn to_logical(
        self,
        container: PhysicalSize,
        mode: WritingMode,
        dir: Direction,
    ) -> LogicalRect {
        let mapping = AxisMapping::new(mode, dir);
        let (inline_pos, inline_extent, block_pos, block_extent) = if mode.is_vertical() {
            (self.y, self.height, self.x, self.width)
        } else {
            (self.x, self.width, self.y, self.height)
        };
        let origin = LogicalPoint {
            inline: offset_from_side(container, mapping.inline_start, inline_pos, inline_extent),
            block: offset_from_side(container, mapping.block_start, block_pos, block_extent),
        };
        let size = PhysicalSize {
            width: self.width,
            height: self.height,
        }
        .to_logical(mode);
        LogicalRect { origin, size }
    }
}

/// Edges on physical top, right, bottom, and left sides.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PhysicalEdges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl PhysicalEdges {
    /// Convert these edges to logical edges for `mode` and `dir`.
    pub fn to_logical(self, mode: WritingMode, dir: Direction) -> LogicalEdges {
        let mapping = AxisMapping::new(mode, dir);
        LogicalEdges {
            inline_start: self.get(mapping.inline_start),
            inline_end: self.get(mapping.inline_end),
            block_start: self.get(mapping.block_start),
            block_end: self.get(mapping.block_end),
        }
    }

    fn set(&mut self, side: Side, value: f32) {
        match side {
            Side::Top => self.top = value,
            Side::Right => self.right = value,
            Side::Bottom => self.bottom = value,
            Side::Left => self.left = value,
        }
    }

    fn get(&self, side: Side) -> f32 {
        match side {
            Side::Top => self.top,
            Side::Right => self.right,
            Side::Bottom => self.bottom,
            Side::Left => self.left,
        }
    }
}

/// The next multiple of 1/64 px, so that a box holds its text once both are rounded.
pub(crate) fn ceil_to_layout_unit(value: f32) -> f32 {
    (value * 64.0 - 0.064).ceil() / 64.0
}

/// Intrinsic content widths on the inline axis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IntrinsicSizes {
    pub min_content: f32,
    pub max_content: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

impl Side {
    fn opposite(self) -> Self {
        match self {
            Side::Top => Side::Bottom,
            Side::Right => Side::Left,
            Side::Bottom => Side::Top,
            Side::Left => Side::Right,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AxisMapping {
    inline_start: Side,
    inline_end: Side,
    block_start: Side,
    block_end: Side,
}

impl AxisMapping {
    fn new(mode: WritingMode, dir: Direction) -> Self {
        let inline_start = match (mode, dir) {
            (WritingMode::HorizontalTb, Direction::Ltr) => Side::Left,
            (WritingMode::HorizontalTb, Direction::Rtl) => Side::Right,
            (WritingMode::SidewaysLr, Direction::Ltr) => Side::Bottom,
            (WritingMode::SidewaysLr, Direction::Rtl) => Side::Top,
            (_, Direction::Ltr) => Side::Top,
            (_, Direction::Rtl) => Side::Bottom,
        };
        let block_start = match mode {
            WritingMode::HorizontalTb => Side::Top,
            WritingMode::VerticalRl | WritingMode::SidewaysRl => Side::Right,
            WritingMode::VerticalLr | WritingMode::SidewaysLr => Side::Left,
        };
        Self {
            inline_start,
            inline_end: inline_start.opposite(),
            block_start,
            block_end: block_start.opposite(),
        }
    }
}

fn offset_from_side(container: PhysicalSize, side: Side, position: f32, extent: f32) -> f32 {
    match side {
        Side::Left | Side::Top => position,
        Side::Right => container.width - position - extent,
        Side::Bottom => container.height - position - extent,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Direction, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges,
        PhysicalRect, PhysicalSize, WritingMode,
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
}

#[cfg(test)]
mod snap_tests {
    use super::PhysicalRect;

    #[test]
    fn pixel_snapping_rounds_edges_and_keeps_thin_boxes_visible() {
        let snap = |x, width| {
            let rect = PhysicalRect {
                x,
                y: 0.0,
                width,
                height: 1.0,
            }
            .pixel_snapped();
            (rect.x, rect.width)
        };
        // A 20.3px box at 10.4 covers 21 columns, and a 20px one at 10.5 covers 20.
        assert_eq!(snap(10.4, 20.3), (10.0, 21.0));
        assert_eq!(snap(10.5, 20.0), (11.0, 20.0));
        assert_eq!(snap(-0.5, 1.0), (0.0, 1.0));
        assert_eq!(snap(10.1, 0.2), (10.0, 1.0));
        assert_eq!(snap(10.1, 0.0), (10.0, 0.0));
    }
}
