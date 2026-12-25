// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The arithmetic of a block in horizontal flow. Every sum has the same order as in `fc/block.rs`,
//! because the results have to be equal to the last bit. The direction is that of the containing
//! block: it decides which margin is the inline start one and which edge the box starts at.

use wave_dom::{Document, NodeId};

use crate::context::MarginStrut;
use crate::geometry::Direction;
use crate::style_extract::{
    AlignValue, BoxSizing, BoxStyle, LengthPct, LengthPctAuto, PositionKind, RareBoxStyle,
};

/// Adjoining margins. A default margin of a quirks container goes into `quirky` and counts
/// only while the strut does not ignore it.
pub(super) type Strut = MarginStrut;

/// Used values of a block that do not depend on its content. Sizes are those of the content box.
#[derive(Clone, Copy, Debug)]
pub(super) struct Used {
    pub(super) width: f32,
    pub(super) edge_top: f32,
    pub(super) edge_left: f32,
    /// Padding and border on both sides.
    pub(super) edges_x: f32,
    pub(super) edges_y: f32,
    /// The distance from the inline start edge of the content box to the border box.
    pub(super) margin_left: f32,
    pub(super) margin_top: f32,
    pub(super) margin_bottom: f32,
    /// What relative positioning adds.
    pub(super) shift: (f32, f32),
    /// The parts of `edge_top`, for sums that add them one by one.
    pub(super) top_parts: (f32, f32),
    pub(super) height: Option<f32>,
    /// What percentage heights in this box's children refer to.
    pub(super) pct_height: Option<f32>,
    pub(super) min_height: f32,
    pub(super) max_height: f32,
    /// The available block size that quirks mode fills an auto-height html or body box to.
    pub(super) fill: Option<f32>,
    pub(super) has_top_edge: bool,
    pub(super) has_bottom_edge: bool,
}

impl Used {
    pub(super) fn set_block(&mut self, block: Option<f32>) {
        self.height = block;
        if block.is_some() {
            self.min_height = 0.0;
            self.max_height = f32::INFINITY;
        }
    }

    pub(super) fn set_cell_edges(&mut self, padding: [f32; 4], border: [f32; 4]) {
        self.edge_left = border[3] + padding[3];
        self.edge_top = border[0] + padding[0];
        self.top_parts = (border[0], padding[0]);
        self.edges_x = padding[1] + padding[3] + border[1] + border[3];
        self.edges_y = padding[0] + padding[2] + border[0] + border[2];
        self.has_top_edge = border[0] != 0.0 || padding[0] != 0.0;
        self.has_bottom_edge = border[2] != 0.0 || padding[2] != 0.0;
    }
}

/// Resolve a length bound to the content box. `edges` is zero for content-box sizing.
fn bound(value: LengthPctAuto, basis: Option<f32>, edges: f32) -> Option<f32> {
    value.resolve(basis).map(|value| (value - edges).max(0.0))
}

/// Start margin of a block that is as wide as its containing block once `free` is given out.
fn used_start_margin(start: Option<f32>, end: Option<f32>, free: f32) -> f32 {
    match (start, end) {
        (None, None) if free >= 0.0 => free * 0.5,
        (None, None) => 0.0,
        (None, Some(_)) => free,
        (Some(start), _) => start,
    }
}

pub(super) fn resolve(style: &BoxStyle, basis: f32, height_basis: Option<f32>) -> Used {
    resolve_in(style, basis, height_basis, Direction::Ltr, None)
}

/// How `block_align` moves a child, as `justify_offset` in `fc/block.rs` does.
#[inline(never)]
fn justify_offset(align: AlignValue, free: f32, dir: Direction) -> f32 {
    if free < 0.0 {
        return 0.0;
    }
    let to_end = match align {
        AlignValue::Center => return free * 0.5,
        AlignValue::End | AlignValue::FlexEnd | AlignValue::SelfEnd => true,
        AlignValue::Left => dir == Direction::Rtl,
        AlignValue::Right => dir == Direction::Ltr,
        _ => false,
    };
    if to_end {
        free
    } else {
        0.0
    }
}

/// `None` for a value that needs the general path: a percentage, calc or keyword.
#[inline]
fn auto_or_px(value: LengthPctAuto) -> Option<Option<f32>> {
    match value {
        LengthPctAuto::Auto => Some(None),
        LengthPctAuto::Px(px) => Some(Some(px)),
        _ => None,
    }
}

/// The padding in px, or `None` if any side is not a plain length.
#[inline]
fn plain_padding(rare: Option<&RareBoxStyle>) -> Option<[f32; 4]> {
    let Some(rare) = rare else {
        return Some([0.0; 4]);
    };
    let mut out = [0.0f32; 4];
    for (slot, value) in out.iter_mut().zip(rare.padding) {
        let LengthPct::Px(px) = value else {
            return None;
        };
        *slot = px.max(0.0);
    }
    Some(out)
}

/// The common block: content-box sizing, auto or px width and height, px padding, auto or px
/// margins, no min/max limits and no relative positioning.
#[inline]
fn resolve_plain(
    style: &BoxStyle,
    basis: f32,
    dir: Direction,
    align: Option<AlignValue>,
) -> Option<Used> {
    if style.box_sizing != BoxSizing::ContentBox
        || style.position == PositionKind::Relative
        || align.is_some()
    {
        return None;
    }
    let rare = style.rare.as_deref();
    if let Some(rare) = rare {
        if !matches!(rare.min_width, LengthPctAuto::Auto)
            || !matches!(rare.min_height, LengthPctAuto::Auto)
            || !matches!(rare.max_width, LengthPctAuto::Auto)
            || !matches!(rare.max_height, LengthPctAuto::Auto)
        {
            return None;
        }
    }
    let [pt, pr, pb, pl] = plain_padding(rare)?;
    let [bt, br, bb, bl] = style.border.map(|value| value.max(0.0));
    let [mt, mr, mb, ml] = [
        auto_or_px(style.margin[0])?,
        auto_or_px(style.margin[1])?,
        auto_or_px(style.margin[2])?,
        auto_or_px(style.margin[3])?,
    ];
    let bound_width = match style.width {
        LengthPctAuto::Auto => None,
        LengthPctAuto::Px(px) => Some(px.max(0.0)),
        _ => return None,
    };
    let height = match style.height {
        LengthPctAuto::Auto => None,
        LengthPctAuto::Px(px) => Some(px.max(0.0)),
        _ => return None,
    };
    let (ps, pe, bs, be, start, end) = match dir {
        Direction::Ltr => (pl, pr, bl, br, ml, mr),
        Direction::Rtl => (pr, pl, br, bl, mr, ml),
    };
    let edges_x = ps + pe + bs + be;
    let edges_y = pt + pb + bt + bb;
    let (start_or_zero, end_or_zero) = (start.unwrap_or(0.0), end.unwrap_or(0.0));
    let width = bound_width
        .unwrap_or_else(|| (basis - start_or_zero - end_or_zero - edges_x).max(0.0))
        .max(0.0);
    let free = basis - (width + edges_x) - start_or_zero - end_or_zero;
    let used_free = match bound_width {
        Some(_) => free,
        None => free.max(0.0),
    };
    let start_margin = used_start_margin(start, end, used_free);
    let margin_left = match dir {
        Direction::Ltr => start_margin,
        Direction::Rtl => basis - start_margin - (width + edges_x),
    };
    Some(Used {
        width,
        edge_top: bt + pt,
        edge_left: bl + pl,
        top_parts: (bt, pt),
        edges_x,
        edges_y,
        has_top_edge: bt != 0.0 || pt != 0.0,
        has_bottom_edge: bb != 0.0 || pb != 0.0,
        margin_left,
        margin_top: mt.unwrap_or(0.0),
        margin_bottom: mb.unwrap_or(0.0),
        min_height: 0.0,
        max_height: f32::INFINITY,
        height,
        pct_height: height,
        fill: None,
        shift: (0.0, 0.0),
    })
}

pub(super) fn resolve_in(
    style: &BoxStyle,
    basis: f32,
    height_basis: Option<f32>,
    dir: Direction,
    align: Option<AlignValue>,
) -> Used {
    if let Some(used) = resolve_plain(style, basis, dir, align) {
        return used;
    }
    resolve_general(style, basis, height_basis, dir, align)
}

#[cold]
#[inline(never)]
fn resolve_general(
    style: &BoxStyle,
    basis: f32,
    height_basis: Option<f32>,
    dir: Direction,
    align: Option<AlignValue>,
) -> Used {
    let [pt, pr, pb, pl] = style.padding().map(|value| value.resolve(basis).max(0.0));
    let [bt, br, bb, bl] = style.border.map(|value| value.max(0.0));
    let [mt, mr, mb, ml] = style.margin.map(|value| value.resolve(Some(basis)));
    let (ps, pe, bs, be, start, end) = match dir {
        Direction::Ltr => (pl, pr, bl, br, ml, mr),
        Direction::Rtl => (pr, pl, br, bl, mr, ml),
    };
    let edges_x = ps + pe + bs + be;
    let edges_y = pt + pb + bt + bb;
    let (bound_x, bound_y) = match style.box_sizing {
        BoxSizing::BorderBox => (edges_x, edges_y),
        BoxSizing::ContentBox => (0.0, 0.0),
    };
    let min = bound(style.min_width(), Some(basis), bound_x).unwrap_or(0.0);
    let max = bound(style.max_width(), Some(basis), bound_x).unwrap_or(f32::INFINITY);
    let max = max.max(min);
    let (start_or_zero, end_or_zero) = (start.unwrap_or(0.0), end.unwrap_or(0.0));
    let bound_width = bound(style.width, Some(basis), bound_x);
    let width =
        bound_width.unwrap_or_else(|| (basis - start_or_zero - end_or_zero - edges_x).max(0.0));
    let width = width.max(min).min(max).max(0.0);
    let free = basis - (width + edges_x) - start_or_zero - end_or_zero;
    let used_free = match bound_width {
        Some(_) => free,
        None => free.max(0.0),
    };
    let start_margin = used_start_margin(start, end, used_free);
    let start_margin = match align {
        Some(align) if start.is_some() && end.is_some() => {
            start_margin + justify_offset(align, free, dir)
        }
        _ => start_margin,
    };
    let margin_left = match dir {
        Direction::Ltr => start_margin,
        Direction::Rtl => basis - start_margin - (width + edges_x),
    };
    let min_height = bound(style.min_height(), height_basis, bound_y).unwrap_or(0.0);
    let max_height = bound(style.max_height(), height_basis, bound_y).unwrap_or(f32::INFINITY);
    let max_height = max_height.max(min_height);
    let height = bound(style.height, height_basis, bound_y)
        .map(|height| height.max(min_height).min(max_height));
    let shift = if style.position == PositionKind::Relative {
        relative_shift(style, basis, height_basis)
    } else {
        (0.0, 0.0)
    };
    Used {
        width,
        edge_top: bt + pt,
        edge_left: bl + pl,
        top_parts: (bt, pt),
        edges_x,
        edges_y,
        has_top_edge: bt != 0.0 || pt != 0.0,
        has_bottom_edge: bb != 0.0 || pb != 0.0,
        margin_left,
        margin_top: mt.unwrap_or(0.0),
        margin_bottom: mb.unwrap_or(0.0),
        min_height,
        max_height,
        height,
        pct_height: height,
        fill: None,
        shift,
    }
}

/// `height` is the definite height of the containing block.
#[inline(never)]
fn relative_shift(style: &BoxStyle, width: f32, height: Option<f32>) -> (f32, f32) {
    let [top, right, bottom, left] = style.inset();
    let (left, right) = (left.resolve(Some(width)), right.resolve(Some(width)));
    let x = match style.direction {
        Direction::Ltr => left.or(right.map(|value| -value)),
        Direction::Rtl => right.map(|value| -value).or(left),
    };
    let y = top.resolve(height);
    let y = y.or(bottom.resolve(height).map(|value| -value));
    (x.unwrap_or(0.0), y.unwrap_or(0.0))
}

/// Where an inline-start offset becomes a physical x inside a content box.
pub(super) fn physical_x(dir: Direction, inline: f32, offset: f32, width: f32) -> f32 {
    match dir {
        Direction::Ltr => offset,
        Direction::Rtl => inline - offset - width,
    }
}

pub(super) const FRAME_BFC: u16 = 1;
/// The margins of the first children still collapse with that of the block.
pub(super) const FRAME_TOP_OPEN: u16 = 1 << 1;
pub(super) const FRAME_PLACED: u16 = 1 << 2;
/// It has a child that margins do not collapse through.
pub(super) const FRAME_SOLID: u16 = 1 << 3;
/// The outside marker of this list item still waits for its line.
pub(super) const FRAME_MARKER: u16 = 1 << 4;
pub(super) const FRAME_AUTO_HEIGHT: u16 = 1 << 5;
/// It has a child box in flow or a float, so its lines are in anonymous blocks.
pub(super) const FRAME_HAS_BLOCKS: u16 = 1 << 6;
/// The block's inline `::after` text went into its last line run.
pub(super) const FRAME_END_TAKEN: u16 = 1 << 7;
/// Its children or something inside it need the flat tree.
pub(super) const FRAME_FLAT: u16 = 1 << 8;
pub(super) const FRAME_SAVING: u16 = 1 << 9;
pub(super) const FRAME_FIXED_COLUMN: u16 = 1 << 10;
/// A child that collapses through it has clearance, so its end margins do not collapse.
pub(super) const FRAME_CLEARED_END: u16 = 1 << 11;

/// A block that is not finished: all that is needed to go on in it, together with its record.
#[derive(Clone, Copy, Debug)]
pub(super) struct Frame {
    pub(super) used: Used,
    /// The bottom of the content so far, from the top of the content box.
    pub(super) cursor: f32,
    /// Margins after the content so far.
    pub(super) pending: Strut,
    /// Margins that collapse with the top of the block: with its own, and those outside of it.
    pub(super) collapsed_top: Strut,
    pub(super) open: Strut,
    pub(super) flags: u16,
    pub(super) node: NodeId,
    /// The child to go on with. `None` when only the end of the block is left.
    pub(super) next: Option<NodeId>,
    pub(super) record: u32,
    pub(super) style: u32,
    /// The top of the content box in the formatting context, as the old engine adds it up.
    pub(super) bfc_top: f32,
    /// The inline start of the content box in the formatting context.
    pub(super) bfc_inline: f32,
    pub(super) context: u32,
    pub(super) first_baseline: f32,
    pub(super) last_baseline: f32,
    pub(super) reach: (f32, f32),
    /// The height of a block that the old engine finished.
    pub(super) old_height: Option<f32>,
    /// The place of the border box in the content box of the parent, and on the page.
    pub(super) placed_top: f32,
    pub(super) page_top: f32,
    /// The floats of the context when this box began; its clearance ignores the ones after.
    pub(super) float_start: usize,
}

impl Frame {
    pub(super) fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }

    pub(super) fn note_baselines(&mut self, first: f32, last: f32) {
        if self.first_baseline.is_nan() {
            self.first_baseline = first;
        }
        if !last.is_nan() {
            self.last_baseline = last;
        }
    }

    pub(super) fn note_reach(&mut self, top: f32, bottom: f32) {
        self.reach = (self.reach.0.min(top), self.reach.1.max(bottom));
    }
}

/// How the block ends, once all of its content is known.
#[derive(Clone, Copy, Debug)]
pub(super) struct Ending {
    pub(super) height: f32,
    pub(super) margin_bottom: f32,
    /// Set if all margins of the block collapse through it: with and without its own end margin.
    pub(super) through: Option<(Strut, Strut)>,
}

impl Frame {
    /// `floats_end` is the end of the floats that this box has to contain, or zero. `contain`
    /// is the intrinsic block size of a size-contained box whose height is auto.
    pub(super) fn ending(&self, doc: &Document, floats_end: f32, contain: Option<f32>) -> Ending {
        let used = &self.used;
        // A plain auto-height block with content ends at its cursor and its pending margins.
        if self.cursor > 0.0
            && self.old_height.is_none()
            && self.flags & (FRAME_BFC | FRAME_CLEARED_END | FRAME_AUTO_HEIGHT) == FRAME_AUTO_HEIGHT
            && !used.has_top_edge
            && !used.has_bottom_edge
            && used.height.is_none()
            && used.fill.is_none()
            && used.min_height <= 0.0
            && used.max_height == f32::INFINITY
            && contain.is_none()
        {
            let end = Strut::of(used.margin_bottom).with(self.pending);
            return Ending {
                height: self.cursor.max(floats_end),
                margin_bottom: end.sum(),
                through: None,
            };
        }
        let has_edges = used.has_top_edge || used.has_bottom_edge;
        let least = used.height.unwrap_or(0.0).max(used.min_height);
        let is_empty = self.cursor <= 0.0 && !self.has(FRAME_SOLID);
        let is_through = !self.has(FRAME_BFC)
            && !self.has(FRAME_CLEARED_END)
            && !has_edges
            && least.min(used.max_height) <= 0.0
            && is_empty
            && contain.is_none_or(|value| value <= 0.0);
        let collapses_end = !self.has(FRAME_BFC)
            && !self.has(FRAME_CLEARED_END)
            && !used.has_bottom_edge
            && self.has(FRAME_AUTO_HEIGHT)
            && used.height.is_none()
            && used.min_height <= self.cursor.max(0.0) + 1e-4;
        let (content, margin_bottom, through) = if is_through {
            let before_end = self.collapsed_top.with(self.pending);
            let mut all = before_end;
            all.append_end(doc, Some(self.node), used.margin_bottom);
            (0.0, all.sum(), Some((all, before_end)))
        } else if collapses_end {
            let end = Strut::of(used.margin_bottom).with(self.pending);
            (self.cursor.max(0.0), end.sum(), None)
        } else {
            let content = (self.cursor + self.pending.sum()).max(0.0);
            (content, used.margin_bottom, None)
        };
        let top_margin = if through.is_some() {
            margin_bottom
        } else {
            self.collapsed_top.sum()
        };
        let fill = used
            .fill
            .map(|basis| (basis - top_margin - margin_bottom - used.edges_y).max(0.0));
        let auto_content = contain.unwrap_or_else(|| content.max(floats_end));
        let content = used.height.unwrap_or(auto_content);
        let content = content.max(fill.unwrap_or(0.0));
        let content = content.max(used.min_height).min(used.max_height).max(0.0);
        Ending {
            height: self.old_height.unwrap_or(content + used.edges_y),
            margin_bottom,
            through,
        }
    }
}
