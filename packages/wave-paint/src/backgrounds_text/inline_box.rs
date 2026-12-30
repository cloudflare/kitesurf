// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline box piece geometry: cut ends, borders and shadow clips.

use super::line_box::LinePaintContext;
use crate::borders_shadows::CornerRadius;
use crate::rect;
use std::cell::OnceCell;
use std::collections::HashMap;
use wave_dom::NodeId;
use wave_layout::fragment::LineItem;
use wave_layout::geometry::{PhysicalEdges, PhysicalRect, PhysicalSize};
use wave_layout::view::{LayoutView, Piece};
use wave_layout::BoxId;

/// An element, or the box of a pseudo-element.
pub type InlineBoxKey = (Option<NodeId>, Option<BoxId>);

pub type InlinePieceTotals = OnceCell<HashMap<InlineBoxKey, PhysicalSize>>;

/// The cut ends of an inline box piece and how much of the box comes before it.
#[derive(Clone, Copy, Default)]
pub(crate) struct InlinePiece {
    pub(crate) cut_start: bool,
    pub(crate) cut_end: bool,
    pub(crate) before: f32,
}

/// The border and radii a piece keeps after its cut ends lose their sides.
pub(crate) struct InlinePieceEdges {
    pub(crate) cut: PhysicalEdges,
    pub(crate) border: PhysicalEdges,
    pub(crate) radii: [CornerRadius; 4],
}

/// Total width and height of the pieces of `owner`. One scan serves the whole fragment, because
/// a long paragraph can have thousands of pieces.
pub(super) fn inline_piece_total(
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    piece: Piece,
    owner: InlineBoxKey,
) -> PhysicalSize {
    let totals = ctx.inline_piece_totals.get_or_init(|| {
        let mut totals: HashMap<InlineBoxKey, PhysicalSize> = HashMap::new();
        let lines = view.lines_with_items(piece);
        for item in lines.flat_map(|(_, items)| items) {
            let LineItem::InlineBoxDecoration {
                node_id,
                generated_by,
                rect,
                ..
            } = item
            else {
                continue;
            };
            let total = totals.entry((*node_id, *generated_by)).or_default();
            total.width += rect.width.max(0.0);
            total.height += rect.height.max(0.0);
        }
        totals
    });
    totals.get(&owner).copied().unwrap_or_default()
}

pub(crate) fn inline_shadow_clip(
    target: PhysicalRect,
    cut: PhysicalEdges,
    shadows: &[crate::BoxShadowParams],
) -> Option<PhysicalRect> {
    if !(cut.top > 0.0 || cut.right > 0.0 || cut.bottom > 0.0 || cut.left > 0.0) {
        return None;
    }
    let mut reach_x: f32 = 0.0;
    let mut reach_y: f32 = 0.0;
    for shadow in shadows.iter().filter(|shadow| !shadow.inset) {
        let blur = 2.5 * shadow.blur_radius.max(0.0);
        let spread = shadow.spread_radius.abs();
        reach_x = reach_x.max(blur + spread + shadow.offset_x.abs());
        reach_y = reach_y.max(blur + spread + shadow.offset_y.abs());
    }
    let left = if cut.left > 0.0 {
        target.x
    } else {
        target.x - reach_x
    };
    let right = if cut.right > 0.0 {
        target.x + target.width
    } else {
        target.x + target.width + reach_x
    };
    let top = if cut.top > 0.0 {
        target.y
    } else {
        target.y - reach_y
    };
    let bottom = if cut.bottom > 0.0 {
        target.y + target.height
    } else {
        target.y + target.height + reach_y
    };
    Some(rect(
        left,
        top,
        (right - left).max(0.0),
        (bottom - top).max(0.0),
    ))
}
