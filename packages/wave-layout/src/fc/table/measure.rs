// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Intrinsic sizing of a table, and how a table finds the box it lays out.

use super::fixed::width_is_definite;
use super::model::Collapsed;
use super::run::{table_layout_space, vertical_table_style, Run};
use super::structure::collect_structure;
use super::tracks::{table_edges, track_spacing, visible_tracks};
use super::{caption_extra, edges, padding_edges, style_of, Ctx};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::content_box_size;
use crate::geometry::IntrinsicSizes;
use crate::style_extract::{AlignValue, BorderCollapse, BoxStyle, PositionKind, TableLayoutMode};
use crate::BoxId;

/// Measure the table's content-box min-content and max-content inline sizes.
pub fn measure_table(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
    let widen = percentages_widen(ctx.boxes, box_id);
    measure_table_columns(ctx, box_id, space, widen)
}
/// The content width that a flex or grid item with an automatic width takes if it has the room.
/// Percentages of columns count in it, but not in what the item asks of its container.
pub(in crate::fc) fn widest_item(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> f32 {
    measure_table_columns(ctx, box_id, space, true).max_content
}
#[rustfmt::skip]
fn measure_table_columns(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace, widen: bool) -> IntrinsicSizes {
    ctx.reads_room = true;
    let boxes = ctx.boxes;
    let doc = ctx.doc;
    let table_id = effective_table(boxes, box_id);
    let Some(table) = boxes.get(table_id) else { return IntrinsicSizes::default() };
    let table_style = boxes.style_by_id(table.style_id);
    let collapse = table_style.border_collapse() == BorderCollapse::Collapse;
    let table_mode = table_style.writing_mode;
    let table_dir = table_style.direction;
    let owned_style;
    let table_style = if table_mode.is_vertical() {
        owned_style = vertical_table_style(table_style, table_mode, table_dir);
        &owned_style
    } else {
        table_style
    };
    let ignore_preferred_inline = space.ignore_preferred_inline;
    let mut owned_space = table_layout_space(space, table_mode, table_dir);
    owned_space.ignore_preferred_inline = false;
    let space = &owned_space;
    let definite = width_is_definite(table_style.width) && !(table_style.width.has_percentage() && space.pct_inline.is_none());
    let fixed_layout = table_style.table_layout() == TableLayoutMode::Fixed && definite;
    let st = collect_structure(boxes, doc, table_id, fixed_layout);
    let collapsed = collapse.then(|| Collapsed::build(boxes, doc, table_id, &st));
    let mut run = Run { ctx, boxes, space, table_mode, table_dir, percent_basis: 0.0, exclusions: ExclusionSpace::new() };
    let basis = run.basis();
    let (border, padding, _, _) = table_edges(table_style, collapsed.as_ref(), basis);
    let bp = border[1] + border[3] + padding[1] + padding[3];
    let to_content = |v: f32| content_box_size(v, bp, table_style.box_sizing);
    let explicit = if ignore_preferred_inline || table_style.width.has_percentage() { None } else { table_style.width.resolve(Some(basis)).filter(|v| v.is_finite()) };
    let sx = if collapse { 0.0 } else { table_style.border_spacing().0 };
    let spacing = track_spacing(sx, visible_tracks(&st.collapsed_cols, st.cols));
    let (mut min, mut max) = if fixed_layout {
        let content = explicit.map(to_content).unwrap_or(basis);
        let grid_avail = (content - spacing).max(0.0);
        let widths = run.fixed(&st, collapsed.as_ref(), grid_avail, content, basis, sx);
        let sum = widths.iter().sum::<f32>() + spacing;
        (sum, sum)
    } else {
        let cols = run.columns(&st, collapsed.as_ref(), sx, table_id, fixed_layout);
        let widest = if widen { cols.max_sum() } else { cols.content_sum() };
        (cols.min_sum() + spacing, widest + spacing)
    };
    let mut caption_min = 0.0f32;
    let mut caption_max = 0.0f32;
    for caption in st.top_caps.iter().chain(&st.bottom_caps) {
        let m = run.ctx.measure_intrinsic(*caption, space);
        let Some(style) = style_of(boxes, *caption) else { continue };
        let extra = caption_extra(style, basis, table_mode.is_vertical());
        caption_min = caption_min.max(m.min_content.max(0.0) + extra);
        caption_max = caption_max.max(m.max_content.max(0.0) + extra);
    }
    let caption_cap = if st.cells.is_empty() { caption_max } else { caption_min };
    let floor = if fixed_layout { caption_min } else { min.max(caption_min) };
    min = min.max(caption_min);
    max = max.max(caption_cap);
    if let Some(raw) = explicit {
        let content = to_content(raw);
        min = min.max(content);
        max = max.max(min);
    }
    let min_w = if table_style.min_width().has_percentage() { 0.0 } else { table_style.min_width().resolve(Some(basis)).filter(|v| v.is_finite()).map(to_content).unwrap_or(0.0).max(0.0) };
    let max_w = if table_style.max_width().has_percentage() { f32::INFINITY } else { table_style.max_width().resolve(Some(basis)).filter(|v| v.is_finite()).map(to_content).unwrap_or(f32::INFINITY).max(min_w) };
    // No limit makes a table narrower than its columns.
    let max_w = max_w.max(floor);
    min = min.max(min_w).min(max_w).max(min_w);
    max = max.max(min).min(max_w).max(min);
    // The caller adds the borders of the style, which collapsed ones differ from.
    let excess = if collapse { bp - style_edges(table_style, basis)[0] } else { 0.0 };
    let (min, max) = ((min + excess).max(0.0), (max + excess).max(0.0));
    IntrinsicSizes { min_content: min, max_content: max.max(min) }
}
/// The inline and block sums of the borders and padding that a parent sees on a table.
pub(super) fn style_edges(style: &BoxStyle, basis: f32) -> [f32; 2] {
    let (border, padding) = (edges(style.border), padding_edges(style, basis));
    [(1, 3), (0, 2)].map(|(start, end)| border[start] + border[end] + padding[start] + padding[end])
}

/// Whether `stretch` gives a positioned table the room between its insets. `normal` does not.
pub(super) fn stretches_between_insets(style: &BoxStyle) -> bool {
    matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        && (style.align_self() == AlignValue::Stretch
            || style.justify_self() == AlignValue::Stretch)
}
#[rustfmt::skip]
pub(crate) fn table_is_flex_or_grid_item(boxes: &BoxTree, box_id: BoxId) -> bool {
    let mut current = box_id;
    for _ in 0..8 {
        let Some(parent) = boxes.get(current).and_then(|node| node.parent) else { return false };
        let Some(parent_node) = boxes.get(parent) else { return false };
        match parent_node.kind {
            BoxKind::Flex | BoxKind::Grid => return true,
            BoxKind::AnonymousTableWrapper => current = parent,
            _ => return false,
        }
    }
    false
}

/// Whether the percentages of columns count in the content width of a table. A cell or an item
/// around it would take the width for its own, which can be without a bound.
fn percentages_widen(boxes: &BoxTree, table: BoxId) -> bool {
    let position_of = |id| boxes.style(id).map_or(PositionKind::Static, |s| s.position);
    let mut position = position_of(table);
    let mut current = boxes.get(table).and_then(|node| node.parent);
    while let Some(id) = current {
        let Some(node) = boxes.get(id) else {
            return true;
        };
        let own = position_of(id);
        let holds = match position {
            PositionKind::Absolute => own != PositionKind::Static,
            PositionKind::Fixed => false,
            _ => true,
        };
        if holds {
            if matches!(
                node.kind,
                BoxKind::TableCell | BoxKind::Flex | BoxKind::Grid
            ) {
                return false;
            }
            position = own;
        }
        current = node.parent;
    }
    true
}

#[rustfmt::skip]
pub(crate) fn effective_table(boxes: &BoxTree, box_id: BoxId) -> BoxId {
    if !boxes.get(box_id).is_some_and(|n| n.kind == BoxKind::AnonymousTableWrapper) { return box_id; }
    boxes.children(box_id).find(|child| boxes.get(*child).is_some_and(|n| n.kind == BoxKind::Table)).unwrap_or(box_id)
}
