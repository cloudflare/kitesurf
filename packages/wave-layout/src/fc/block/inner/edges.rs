// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Logical edges, writing-mode reprojection and size bounds for block layout.

use crate::box_tree::BoxKind;
use crate::context::ConstraintSpace;
use crate::fc::align::side_indices;
use crate::fc::{content_box_size, is_out_of_flow, physical_edges};
use crate::fragment::FragmentInit;
use crate::geometry::{
    Direction, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect,
    PhysicalSize, WritingMode,
};
use crate::style_extract::{BoxSizing, BoxStyle, ClearSide, FloatSide, LengthPctAuto, PositionKind};
use crate::BoxId;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LogicalMargins {
    pub(crate) inline_start: Option<f32>,
    pub(crate) inline_end: Option<f32>,
    pub(crate) block_start: Option<f32>,
    pub(crate) block_end: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LogicalResolved {
    pub(crate) padding: LogicalEdges,
    pub(crate) border: LogicalEdges,
    pub(crate) margin: LogicalMargins,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ResolvedEdges {
    pub(crate) padding: [f32; 4],
    pub(crate) border: [f32; 4],
    pub(crate) logical: LogicalResolved,
}

pub(crate) fn reproject_space(
    space: &ConstraintSpace,
    mode: WritingMode,
    dir: Direction,
) -> ConstraintSpace {
    if space.writing_mode == mode && space.direction == dir {
        let mut out = space.clone();
        out.orthogonal = false;
        return out;
    }
    let src = space.writing_mode;
    let pick = |width: Option<f32>, height: Option<f32>| {
        if mode.is_vertical() {
            (height, width)
        } else {
            (width, height)
        }
    };
    let src_phys = |inline: Option<f32>, block: Option<f32>| {
        if src.is_vertical() {
            (block, inline)
        } else {
            (inline, block)
        }
    };
    let avail = if src.is_vertical() {
        PhysicalSize {
            width: space.available.block,
            height: space.available.inline,
        }
    } else {
        PhysicalSize {
            width: space.available.inline,
            height: space.available.block,
        }
    };
    let mut out = space.clone();
    out.writing_mode = mode;
    out.direction = dir;
    out.stretch_collapses = (false, false);
    out.quirk_pct_block = false;
    out.orthogonal = mode.is_vertical() != src.is_vertical();
    out.available = avail.to_logical(mode);
    let (pw, ph) = src_phys(space.pct_inline, space.pct_block);
    (out.pct_inline, out.pct_block) = pick(pw, ph);
    let (fw, fh) = src_phys(space.fixed_inline, space.fixed_block);
    (out.fixed_inline, out.fixed_block) = pick(fw, fh);
    if space.pct_block_from_cell && !src.is_vertical() && mode.is_vertical() {
        out.pct_inline = None;
        out.fixed_inline = None;
        out.pct_block_from_cell = false;
    }
    let (uw, uh) = src_phys(space.used_inline, space.used_block);
    (out.used_inline, out.used_block) = pick(uw, uh);
    out
}

pub(crate) fn logical_place(
    content_phys: PhysicalSize,
    origin: (f32, f32),
    mode: WritingMode,
    dir: Direction,
    inline_origin: f32,
    block_origin: f32,
    inline_size: f32,
    block_size: f32,
) -> PhysicalRect {
    let logical = LogicalRect {
        origin: LogicalPoint {
            inline: inline_origin,
            block: block_origin,
        },
        size: LogicalSize {
            inline: inline_size.max(0.0),
            block: block_size.max(0.0),
        },
    };
    let r = logical.to_physical(content_phys, mode, dir);
    PhysicalRect {
        x: origin.0 + r.x,
        y: origin.1 + r.y,
        width: r.width,
        height: r.height,
    }
}

pub(super) fn physical_shift(block_delta: f32, mode: WritingMode) -> (f32, f32) {
    match mode {
        WritingMode::HorizontalTb => (0.0, block_delta),
        WritingMode::VerticalRl | WritingMode::SidewaysRl => (-block_delta, 0.0),
        WritingMode::VerticalLr | WritingMode::SidewaysLr => (block_delta, 0.0),
    }
}

/// The height that the parent sets for a box. One that comes from a cell ends at its children.
pub(super) fn definite_basis(space: &ConstraintSpace, kind: BoxKind) -> Option<f32> {
    let applies = kind == BoxKind::TableCell || !space.pct_block_from_cell;
    space
        .pct_block
        .or(space.fixed_block)
        .filter(|_| space.definite_block && applies)
}

/// What percentage heights in a box refer to. `own` is the height that the box has itself.
#[inline(never)]
pub(super) fn percent_basis(
    space: &ConstraintSpace,
    kind: BoxKind,
    own: Option<f32>,
    quirks_body: Option<f32>,
) -> Option<f32> {
    let definite = definite_basis(space, kind);
    // The height of a cell is only a minimum, and percentages in it refer to the used one.
    let of_cell = definite.filter(|_| kind == BoxKind::TableCell);
    let given = space.pct_block.or(space.fixed_block);
    let inherited = given.filter(|_| space.quirks_mode && !space.pct_block_from_cell);
    of_cell.or(own).or(definite).or(quirks_body).or(inherited)
}

pub(crate) fn inline_basis(space: &ConstraintSpace) -> f32 {
    space.pct_inline.unwrap_or(space.available.inline).max(0.0)
}
pub(super) fn height_basis(space: &ConstraintSpace) -> Option<f32> {
    if space.quirks_mode {
        space.pct_block.or(space.fixed_block)
    } else {
        space.pct_block
    }
}

/// The fragment of a block whose geometry is already final, from its edges, margins and flags.
pub(crate) fn finished_block_init(
    box_id: BoxId,
    node_id: Option<wave_dom::NodeId>,
    border_rect: PhysicalRect,
    padding: [f32; 4],
    border: [f32; 4],
    margin: PhysicalEdges,
    style: &BoxStyle,
    stacking: bool,
    clips_overflow: bool,
) -> FragmentInit {
    FragmentInit::new(box_id, node_id, border_rect)
        .padding(physical_edges(padding))
        .border(physical_edges(border))
        .margin(margin)
        .z_index(style.z_index())
        .stacking_context(stacking)
        .positioned(style.position != PositionKind::Static)
        .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !is_out_of_flow(style))
        .clips_overflow(clips_overflow)
}

pub(crate) fn resolve_edges(
    style: &BoxStyle,
    basis: f32,
    mode: WritingMode,
    dir: Direction,
) -> ResolvedEdges {
    // Without rare fields the padding is the default zero on every side.
    let padding = if style.rare.is_none() {
        [0.0; 4]
    } else {
        style
            .padding()
            .map(|value| value.resolve_or_zero(Some(basis)).max(0.0))
    };
    let border = style.border.map(|value| value.max(0.0));
    let margin = style.margin.map(|value| value.resolve(Some(basis)));
    let logical_padding = physical_edges(padding).to_logical(mode, dir);
    let logical_border = physical_edges(border).to_logical(mode, dir);
    let logical_margin = logical_margins_from_physical(margin, mode, dir);
    ResolvedEdges {
        padding,
        border,
        logical: LogicalResolved {
            padding: logical_padding,
            border: logical_border,
            margin: logical_margin,
        },
    }
}

pub(super) fn logical_margins_from_physical(
    values: [Option<f32>; 4],
    mode: WritingMode,
    dir: Direction,
) -> LogicalMargins {
    let (is, ie, bs, be) = side_indices(mode, dir);
    LogicalMargins {
        inline_start: values[is],
        inline_end: values[ie],
        block_start: values[bs],
        block_end: values[be],
    }
}

pub(super) fn logical_to_physical_margins(
    margins: LogicalMargins,
    mode: WritingMode,
    dir: Direction,
) -> PhysicalEdges {
    let (is, ie, bs, be) = side_indices(mode, dir);
    let mut values = [0.0f32; 4];
    values[is] = margins.inline_start.unwrap_or(0.0);
    values[ie] = margins.inline_end.unwrap_or(0.0);
    values[bs] = margins.block_start.unwrap_or(0.0);
    values[be] = margins.block_end.unwrap_or(0.0);
    PhysicalEdges {
        top: values[0],
        right: values[1],
        bottom: values[2],
        left: values[3],
    }
}

pub(crate) fn logical_inline_extent(edges: &ResolvedEdges) -> f32 {
    edges.logical.padding.inline_start
        + edges.logical.padding.inline_end
        + edges.logical.border.inline_start
        + edges.logical.border.inline_end
}
pub(crate) fn logical_block_extent(edges: &ResolvedEdges) -> f32 {
    edges.logical.padding.block_start
        + edges.logical.padding.block_end
        + edges.logical.border.block_start
        + edges.logical.border.block_end
}

pub(super) fn solve_logical_margins(start: Option<f32>, end: Option<f32>, free: f32) -> (f32, f32) {
    match (start, end) {
        (None, None) if free >= 0.0 => (free * 0.5, free * 0.5),
        (None, None) => (0.0, free),
        (None, Some(e)) => (free, e),
        (Some(s), None) => (s, free),
        (Some(s), Some(e)) => (s, e + free),
    }
}

pub(super) fn to_content_size(value: f32, extra: f32, sizing: BoxSizing) -> f32 {
    content_box_size(value, extra, sizing)
}

pub(crate) fn bound_content(
    value: LengthPctAuto,
    basis: Option<f32>,
    extra: f32,
    sizing: BoxSizing,
) -> Option<f32> {
    value
        .resolve(basis)
        .map(|resolved| to_content_size(resolved, extra, sizing))
}

pub(super) fn bound_auto(
    value: LengthPctAuto,
    basis: Option<f32>,
    extra: f32,
    sizing: BoxSizing,
    auto_content: f32,
    pct_basis: Option<f32>,
) -> Option<f32> {
    bound_content(value, basis, extra, sizing).or_else(|| {
        value
            .is_auto_basis_calc()
            .then(|| value.calc_size_auto(auto_content, extra, sizing, pct_basis))
    })
}

/// `stretch` fills the containing block; a collapsing margin counts as zero.
fn stretch_block(
    basis: Option<f32>,
    margins: (f32, f32),
    collapses: (bool, bool),
    pb_block: f32,
) -> Option<f32> {
    let start = if collapses.0 { 0.0 } else { margins.0 };
    let end = if collapses.1 { 0.0 } else { margins.1 };
    basis.map(|basis| (basis - start - end - pb_block).max(0.0))
}

pub(super) fn block_bound(
    value: LengthPctAuto,
    basis: Option<f32>,
    stretch_basis: Option<f32>,
    margins: (f32, f32),
    collapses: (bool, bool),
    pb_block: f32,
    sizing: BoxSizing,
) -> Option<f32> {
    if value == LengthPctAuto::Stretch {
        return stretch_block(stretch_basis, margins, collapses, pb_block);
    }
    bound_content(value, basis, pb_block, sizing)
}

/// Whether the ratio relates the border box sides. `box-sizing` only decides that for a ratio
/// from `aspect-ratio`; the natural ratio of an image always relates the content box sides.
pub(crate) fn ratio_border_box(style: &BoxStyle) -> bool {
    style.box_sizing == BoxSizing::BorderBox
        && style.aspect_ratio().is_some()
        && !style.aspect_ratio_auto()
}

pub(crate) fn ratio_inline_from_block(
    ratio: f32,
    block: f32,
    pb_inline: f32,
    pb_block: f32,
    vertical: bool,
    border_box: bool,
) -> f32 {
    if border_box {
        let inline = if vertical {
            (block + pb_block) / ratio
        } else {
            (block + pb_block) * ratio
        };
        (inline - pb_inline).max(0.0)
    } else if vertical {
        block / ratio
    } else {
        block * ratio
    }
}

pub(crate) fn ratio_block_from_inline(
    ratio: f32,
    inline: f32,
    pb_inline: f32,
    pb_block: f32,
    vertical: bool,
    border_box: bool,
) -> f32 {
    if border_box {
        let block = if vertical {
            (inline + pb_inline) * ratio
        } else {
            (inline + pb_inline) / ratio
        };
        (block - pb_block).max(0.0)
    } else if vertical {
        inline * ratio
    } else {
        inline / ratio
    }
}

pub(crate) fn solve_auto_margins(
    left: Option<f32>,
    right: Option<f32>,
    free: f32,
    direction: Direction,
) -> (f32, f32) {
    match (left, right) {
        (None, None) if free >= 0.0 => (free * 0.5, free * 0.5),
        (None, None) if direction == Direction::Rtl => (free, 0.0),
        (None, None) => (0.0, free),
        (None, Some(value)) => (free, value),
        (Some(value), None) => (value, free),
        (Some(left), Some(right)) if direction == Direction::Rtl => (left + free, right),
        (Some(left), Some(right)) => (left, right + free),
    }
}

// `float` and `clear` name physical sides, but exclusions and placement run from the inline
// start, so the sides swap in a right-to-left container.
pub(crate) fn clear_flags(clear: ClearSide, dir: Direction) -> (bool, bool) {
    let (left, right) = match clear {
        ClearSide::Left => (true, false),
        ClearSide::Right => (false, true),
        ClearSide::Both => (true, true),
        ClearSide::None => (false, false),
    };
    if dir == Direction::Rtl {
        (right, left)
    } else {
        (left, right)
    }
}
