//! Small geometry and box-sizing helpers.

use crate::geometry::{Direction, PhysicalEdges, PhysicalRect};
use crate::style_extract::{BoxSizing, BoxStyle, PositionKind};

/// How far `position: relative` moves a box, from its insets and containing block.
pub(crate) fn relative_offset(
    style: &BoxStyle,
    cb_inline: Option<f32>,
    cb_block: Option<f32>,
    dir: Direction,
) -> (f32, f32) {
    if style.position != PositionKind::Relative {
        return (0.0, 0.0);
    }
    let [top, right, bottom, left] = style.inset();
    let (left, right) = (left.resolve(cb_inline), right.resolve(cb_inline));
    let (top, bottom) = (top.resolve(cb_block), bottom.resolve(cb_block));
    let x = match dir {
        Direction::Ltr => left.or(right.map(|value| -value)),
        Direction::Rtl => right.map(|value| -value).or(left),
    }
    .unwrap_or(0.0);
    let y = top.or(bottom.map(|value| -value)).unwrap_or(0.0);
    (x, y)
}

/// A physical rect from its origin and size.
#[inline]
pub(crate) fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

/// The smallest rect that holds both of two rects.
#[inline]
pub(crate) fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = (
        (a.x + a.width).max(b.x + b.width),
        (a.y + a.height).max(b.y + b.height),
    );
    rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// Physical edges from top, right, bottom and left values.
#[inline]
pub(crate) fn physical_edges([top, right, bottom, left]: [f32; 4]) -> PhysicalEdges {
    PhysicalEdges {
        top,
        right,
        bottom,
        left,
    }
}

/// A border-box size from a content-box size and the edges that box adds.
#[inline]
pub(crate) fn border_box_size(value: f32, inset: f32, sizing: BoxSizing) -> f32 {
    match sizing {
        BoxSizing::BorderBox => value.max(inset),
        BoxSizing::ContentBox => value + inset,
    }
}

/// A content-box size from a border-box size and the edges that box adds.
#[inline]
pub(crate) fn content_box_size(value: f32, inset: f32, sizing: BoxSizing) -> f32 {
    match sizing {
        BoxSizing::BorderBox => (value.max(0.0) - inset).max(0.0),
        BoxSizing::ContentBox => value.max(0.0),
    }
}

/// A border-box size from a style's box sizing and the edges its box adds.
#[inline]
pub(crate) fn box_border_size(style: &BoxStyle, value: f32, inset: f32) -> f32 {
    border_box_size(value, inset, style.box_sizing)
}
