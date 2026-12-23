// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The arithmetic of a block in horizontal flow. Every sum has the same order as in `fc/block.rs`,
//! because the results have to be equal to the last bit. The direction is that of the containing
//! block: it decides which margin is the inline start one and which edge the box starts at.

use wave_dom::{Document, NodeId};

use crate::context::MarginStrut;
use crate::geometry::Direction;
use crate::style_extract::{AlignValue, BoxSizing, BoxStyle, LengthPctAuto, PositionKind};

/// Adjoining margins. A default margin of a quirks container goes into `quirky` and counts
/// only while the strut does not ignore it.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Strut {
    positive: f32,
    negative: f32,
    quirky: f32,
    pub(super) ignores_quirky: bool,
}

impl Strut {
    pub(super) fn bits(self) -> ([u32; 3], bool) {
        let values = [self.positive, self.negative, self.quirky];
        (values.map(f32::to_bits), self.ignores_quirky)
    }

    pub(super) fn of(margin: f32) -> Self {
        let mut strut = Self::default();
        strut.append(margin);
        strut
    }

    pub(super) fn append(&mut self, margin: f32) {
        if margin >= 0.0 {
            self.positive = self.positive.max(margin);
        } else {
            self.negative = self.negative.min(margin);
        }
    }

    pub(super) fn append_start(&mut self, doc: &Document, node: Option<NodeId>, margin: f32) {
        if self.ignores_quirky && node.is_some_and(|node| doc.has_default_margin(node, false)) {
            self.quirky = self.quirky.max(margin);
        } else {
            self.append(margin);
        }
    }

    pub(super) fn append_end(&mut self, doc: &Document, node: Option<NodeId>, margin: f32) {
        if self.ignores_quirky && node.is_some_and(|node| doc.has_default_margin(node, true)) {
            self.quirky = self.quirky.max(margin);
        } else {
            self.append(margin);
        }
    }

    pub(super) fn with(self, other: Self) -> Self {
        Self {
            positive: self.positive.max(other.positive),
            negative: self.negative.min(other.negative),
            quirky: self.quirky.max(other.quirky),
            ignores_quirky: self.ignores_quirky || other.ignores_quirky,
        }
    }

    pub(super) fn sum(self) -> f32 {
        self.positive.max(if self.ignores_quirky {
            0.0
        } else {
            self.quirky
        }) + self.negative
    }
}

impl From<Strut> for MarginStrut {
    fn from(strut: Strut) -> Self {
        Self {
            positive: strut.positive,
            negative: strut.negative,
            quirky: strut.quirky,
            ignores_quirky: strut.ignores_quirky,
        }
    }
}

impl From<MarginStrut> for Strut {
    fn from(strut: MarginStrut) -> Self {
        Self {
            positive: strut.positive,
            negative: strut.negative,
            quirky: strut.quirky,
            ignores_quirky: strut.ignores_quirky,
        }
    }
}

/// Used values of a block that do not depend on its content. Sizes are those of the content box.
#[derive(Clone, Copy, Debug)]
pub(super) struct Used {
    pub(super) width: f32,
    pub(super) edge_top: f32,
    pub(super) edge_left: f32,
    /// The parts of `edge_top`, for sums that add them one by one.
    pub(super) top_parts: (f32, f32),
    /// Padding and border on both sides.
    pub(super) edges_x: f32,
    pub(super) edges_y: f32,
    pub(super) has_top_edge: bool,
    pub(super) has_bottom_edge: bool,
    /// The distance from the inline start edge of the content box to the border box.
    pub(super) margin_left: f32,
    pub(super) margin_top: f32,
    pub(super) margin_bottom: f32,
    pub(super) min_height: f32,
    pub(super) max_height: f32,
    pub(super) height: Option<f32>,
    /// What percentage heights in this box's children refer to.
    pub(super) pct_height: Option<f32>,
    /// The available block size that quirks mode fills an auto-height html or body box to.
    pub(super) fill: Option<f32>,
    /// What relative positioning adds.
    pub(super) shift: (f32, f32),
}

fn bound(value: LengthPctAuto, basis: Option<f32>, edges: f32, sizing: BoxSizing) -> Option<f32> {
    value.resolve(basis).map(|value| match sizing {
        BoxSizing::BorderBox => (value.max(0.0) - edges).max(0.0),
        BoxSizing::ContentBox => value.max(0.0),
    })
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

pub(super) fn resolve_in(
    style: &BoxStyle,
    basis: f32,
    height_basis: Option<f32>,
    dir: Direction,
    align: Option<AlignValue>,
) -> Used {
    let padding = style
        .padding
        .map(|value| value.resolve_or_zero(Some(basis)).max(0.0));
    let border = style.border.map(|value| value.max(0.0));
    let margin = style.margin.map(|value| value.resolve(Some(basis)));
    let (start_side, end_side) = match dir {
        Direction::Ltr => (3, 1),
        Direction::Rtl => (1, 3),
    };
    let edges_x = padding[start_side] + padding[end_side] + border[start_side] + border[end_side];
    let edges_y = padding[0] + padding[2] + border[0] + border[2];
    let sizing = style.box_sizing;
    let min = bound(style.min_width, Some(basis), edges_x, sizing).unwrap_or(0.0);
    let max = bound(style.max_width, Some(basis), edges_x, sizing).unwrap_or(f32::INFINITY);
    let max = max.max(min);
    let (start, end) = (margin[start_side], margin[end_side]);
    let (start_or_zero, end_or_zero) = (start.unwrap_or(0.0), end.unwrap_or(0.0));
    let (width, start_margin) = match bound(style.width, Some(basis), edges_x, sizing) {
        Some(width) => {
            let width = width.max(min).min(max).max(0.0);
            let free = basis - (width + edges_x) - start_or_zero - end_or_zero;
            (width, used_start_margin(start, end, free))
        }
        None => {
            let available = (basis - start_or_zero - end_or_zero - edges_x).max(0.0);
            let width = available.max(min).min(max).max(0.0);
            let free = basis - (width + edges_x) - start_or_zero - end_or_zero;
            (width, used_start_margin(start, end, free.max(0.0)))
        }
    };
    let start_margin = match align {
        Some(align) if start.is_some() && end.is_some() => {
            let free = basis - (width + edges_x) - start_or_zero - end_or_zero;
            start_margin + justify_offset(align, free, dir)
        }
        _ => start_margin,
    };
    let margin_left = match dir {
        Direction::Ltr => start_margin,
        Direction::Rtl => basis - start_margin - (width + edges_x),
    };
    let min_height = bound(style.min_height, height_basis, edges_y, sizing).unwrap_or(0.0);
    let max_height =
        bound(style.max_height, height_basis, edges_y, sizing).unwrap_or(f32::INFINITY);
    let max_height = max_height.max(min_height);
    let height = bound(style.height, height_basis, edges_y, sizing)
        .map(|height| height.max(min_height).min(max_height));
    Used {
        width,
        edge_top: border[0] + padding[0],
        edge_left: border[3] + padding[3],
        top_parts: (border[0], padding[0]),
        edges_x,
        edges_y,
        has_top_edge: border[0] != 0.0 || padding[0] != 0.0,
        has_bottom_edge: border[2] != 0.0 || padding[2] != 0.0,
        margin_left,
        margin_top: margin[0].unwrap_or(0.0),
        margin_bottom: margin[2].unwrap_or(0.0),
        min_height,
        max_height,
        height,
        pct_height: height,
        fill: None,
        shift: relative_shift(style, basis, height_basis),
    }
}

/// `height` is the definite height of the containing block.
fn relative_shift(style: &BoxStyle, width: f32, height: Option<f32>) -> (f32, f32) {
    if style.position != PositionKind::Relative {
        return (0.0, 0.0);
    }
    let [top, right, bottom, left] = style.inset;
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
    pub(super) node: NodeId,
    /// The child to go on with. `None` when only the end of the block is left.
    pub(super) next: Option<NodeId>,
    pub(super) record: u32,
    pub(super) style: u32,
    pub(super) used: Used,
    /// The bottom of the content so far, from the top of the content box.
    pub(super) cursor: f32,
    /// Margins after the content so far.
    pub(super) pending: Strut,
    /// Margins that collapse with the top of the block: with its own, and those outside of it.
    pub(super) collapsed_top: Strut,
    pub(super) open: Strut,
    /// The top of the content box in the formatting context, as the old engine adds it up.
    pub(super) bfc_top: f32,
    /// The inline start of the content box in the formatting context.
    pub(super) bfc_inline: f32,
    pub(super) context: u32,
    /// The floats of the context when this box began; its clearance ignores the ones after.
    pub(super) float_start: usize,
    /// The place of the border box in the content box of the parent, and on the page.
    pub(super) placed_top: f32,
    pub(super) page_top: f32,
    pub(super) first_baseline: f32,
    pub(super) last_baseline: f32,
    pub(super) reach: (f32, f32),
    /// The height of a block that the old engine finished.
    pub(super) old_height: Option<f32>,
    pub(super) flags: u16,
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
