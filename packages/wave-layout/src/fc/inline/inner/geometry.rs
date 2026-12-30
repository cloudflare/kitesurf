// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline geometry and box edge helpers.

use crate::fc::align::{inline_start_side, PhysSide};
use crate::geometry::{
    Direction, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect,
    PhysicalSize, WritingMode,
};
use crate::style_extract::{BoxSizing, BoxStyle, LengthPctAuto};
use super::{Edge, Edges, NodeId};
use super::super::baseline::{BaselineShift, BoxExtents};

pub(crate) fn central_split(over: f32, under: f32) -> (f32, f32) {
    let half = (over + under) * 0.5;
    (half, half)
}
pub(super) fn block_baseline(mode: WritingMode, over: f32, under: f32) -> f32 {
    if mode.block_start_is_over() {
        over
    } else {
        under
    }
}
pub(super) fn block_shift(mode: WritingMode, shift: f32) -> f32 {
    if mode.block_start_is_over() {
        shift
    } else {
        -shift
    }
}
pub(super) fn logical_rect(
    inline: f32,
    block: f32,
    inline_size: f32,
    block_size: f32,
    container: PhysicalSize,
    mode: WritingMode,
    direction: Direction,
) -> PhysicalRect {
    LogicalRect {
        origin: LogicalPoint { inline, block },
        size: LogicalSize {
            inline: inline_size.max(0.0),
            block: block_size.max(0.0),
        },
    }
    .to_physical(container, mode, direction)
}
pub(super) fn inline_start_is_high(mode: WritingMode, direction: Direction) -> bool {
    matches!(
        inline_start_side(mode, direction),
        PhysSide::Right | PhysSide::Bottom
    )
}
#[inline]
pub(super) fn physical_inline_rect(
    phys_inline: f32,
    block: f32,
    inline_size: f32,
    block_size: f32,
    container: PhysicalSize,
    mode: WritingMode,
    direction: Direction,
) -> PhysicalRect {
    let container_inline = if mode.is_vertical() {
        container.height
    } else {
        container.width
    };
    let inline = if inline_start_is_high(mode, direction) {
        container_inline - phys_inline - inline_size
    } else {
        phys_inline
    };
    logical_rect(
        inline,
        block,
        inline_size,
        block_size,
        container,
        mode,
        direction,
    )
}
pub(super) fn recompute_logical(edges: &mut Edges, mode: WritingMode, direction: Direction) {
    let (logical, border_logical, margin_logical) =
        logical_edges(edges.padding, edges.border, edges.margin, mode, direction);
    edges.border_logical = border_logical;
    edges.logical = logical;
    edges.margin_logical = margin_logical;
}
#[inline]
pub(super) fn edges(
    style: &BoxStyle,
    basis: f32,
    mode: WritingMode,
    direction: Direction,
) -> Edges {
    let padding = padding(style, Some(basis));
    let border = phys(style.border);
    let margin = margins(style, Some(basis));
    let (logical, border_logical, margin_logical) =
        logical_edges(padding, border, margin, mode, direction);
    Edges {
        padding,
        border,
        margin,
        logical,
        border_logical,
        margin_logical,
    }
}
/// The padding and border of a box on the logical axes, the border alone, and its margins.
fn logical_edges(
    padding: PhysicalEdges,
    border: PhysicalEdges,
    margin: PhysicalEdges,
    mode: WritingMode,
    direction: Direction,
) -> (LogicalEdges, LogicalEdges, LogicalEdges) {
    let p = padding.to_logical(mode, direction);
    let b = border.to_logical(mode, direction);
    let combined = LogicalEdges {
        inline_start: p.inline_start + b.inline_start,
        inline_end: p.inline_end + b.inline_end,
        block_start: p.block_start + b.block_start,
        block_end: p.block_end + b.block_end,
    };
    (combined, b, margin.to_logical(mode, direction))
}
pub(super) fn inline_edges(
    node_id: Option<NodeId>,
    s: &BoxStyle,
    basis: f32,
    offset_x: f32,
    offset_y: f32,
    ascent: f32,
    descent: f32,
    central: bool,
) -> (Edge, Edge) {
    let p = padding(s, Some(basis)).to_logical(s.writing_mode, s.direction);
    let b = phys(s.border).to_logical(s.writing_mode, s.direction);
    let m = margins(s, Some(basis)).to_logical(s.writing_mode, s.direction);
    let start_width = p.inline_start + b.inline_start + m.inline_start;
    let end_width = p.inline_end + b.inline_end + m.inline_end;
    let (mut over, mut under) = if central {
        central_split(ascent, descent)
    } else {
        (ascent, descent)
    };
    let pb_over = block_baseline(
        s.writing_mode,
        p.block_start + b.block_start,
        p.block_end + b.block_end,
    );
    let pb_under = block_baseline(
        s.writing_mode,
        p.block_end + b.block_end,
        p.block_start + b.block_start,
    );
    over += pb_over;
    under += pb_under;
    let rtl = s.direction == Direction::Rtl;
    let base = Edge {
        node_id,
        is_ruby: false,
        generated_by: None,
        width: start_width,
        margin: m.inline_start,
        opacity: s.opacity(),
        level: u8::from(rtl),
        break_after: false,
        start: true,
        rtl,
        offset_x,
        offset_y,
        border: b.inline_start,
        clone: s.clones_decoration(),
        other_width: end_width,
        extents: BoxExtents::default(),
        base: BaselineShift::default(),
        ascent: over,
        descent: under,
        cut_start: false,
        cut_end: false,
        plain: false,
        stand_in: false,
        counts_up: false,
        has_margin: s.has_margin(),
    };
    (
        base,
        Edge {
            width: end_width,
            margin: m.inline_end,
            start: false,
            border: b.inline_end,
            other_width: start_width,
            ..base
        },
    )
}

pub(super) fn phys_extent(
    padding: PhysicalEdges,
    border: PhysicalEdges,
    mode: WritingMode,
    direction: Direction,
) -> LogicalEdges {
    logical_edges(padding, border, PhysicalEdges::default(), mode, direction).0
}
pub(super) fn extents(edges: LogicalEdges) -> (f32, f32) {
    (
        edges.inline_start + edges.inline_end,
        edges.block_start + edges.block_end,
    )
}
pub(super) fn padding(style: &BoxStyle, basis: Option<f32>) -> PhysicalEdges {
    if style.rare.is_none() {
        return PhysicalEdges::default();
    }
    let [top, right, bottom, left] = style.padding().map(|v| v.resolve_or_zero(basis).max(0.0));
    PhysicalEdges {
        top,
        right,
        bottom,
        left,
    }
}
pub(super) fn margins(style: &BoxStyle, basis: Option<f32>) -> PhysicalEdges {
    let margin = style.margin;
    if margin
        .iter()
        .all(|v| matches!(v, LengthPctAuto::Px(px) if px.to_bits() == 0))
    {
        return PhysicalEdges::default();
    }
    let [top, right, bottom, left] =
        margin.map(|v| v.resolve(basis).filter(|v| v.is_finite()).unwrap_or(0.0));
    PhysicalEdges {
        top,
        right,
        bottom,
        left,
    }
}
pub(super) fn phys(values: [f32; 4]) -> PhysicalEdges {
    PhysicalEdges {
        top: values[0].max(0.0),
        right: values[1].max(0.0),
        bottom: values[2].max(0.0),
        left: values[3].max(0.0),
    }
}
fn axis_resolve(
    value: LengthPctAuto,
    basis: Option<f32>,
    pb: f32,
    sizing: BoxSizing,
) -> Option<f32> {
    value.resolve(basis).filter(|v| v.is_finite()).map(|v| {
        if sizing == BoxSizing::BorderBox {
            (v.max(0.0) - pb).max(0.0)
        } else {
            v.max(0.0)
        }
    })
}
pub(super) fn axis_spec(
    value: LengthPctAuto,
    min: LengthPctAuto,
    max: LengthPctAuto,
    basis: Option<f32>,
    pb: f32,
    sizing: BoxSizing,
) -> (Option<f32>, f32, f32) {
    let min_content = axis_resolve(min, basis, pb, sizing).unwrap_or(0.0).max(0.0);
    let max_content = axis_resolve(max, basis, pb, sizing)
        .unwrap_or(f32::INFINITY)
        .max(min_content);
    (
        axis_resolve(value, basis, pb, sizing),
        min_content,
        max_content,
    )
}
