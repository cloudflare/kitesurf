// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed table layout: column widths from `<col>` elements and first-row cells, and the intrinsic
//! sizes of a cell's content.

use super::model::{cell_visible, Collapsed, Structure};
use super::{cell_border, edges, margin_edges, padding_edges, specs_of, style_of, Ctx};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::{box_border_size, LayoutCtx};
use crate::fragment::LayoutCache;
use crate::geometry::IntrinsicSizes;
use crate::style_extract::{BoxSizing, BoxStyle, FloatSide, LengthPctAuto, PositionKind};
use crate::BoxId;

#[derive(Clone, Copy)]
pub(crate) enum FixedColumn {
    Length(f32),
    Percent { pct: f32, extra: f32 },
}
#[rustfmt::skip]
pub(crate) fn specified_px(value: LengthPctAuto) -> Option<f32> {
    match value { LengthPctAuto::Px(px) => Some(px), _ => None }
}
#[rustfmt::skip]
pub(crate) fn width_is_definite(value: LengthPctAuto) -> bool {
    matches!(value, LengthPctAuto::Px(_) | LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. })
}
#[rustfmt::skip]
pub(in crate::fc) fn measure_cell_content(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
    let boxes = ctx.boxes;
    let Some(node) = boxes.get(box_id) else { return IntrinsicSizes::default() };
    if node.is_inline_dom_direct() {
        let style = boxes.style_by_id(node.style_id);
        if style.width.is_auto() && style.min_width().is_auto() && style.max_width().is_auto() {
            return crate::fc::inline::measure_inline(ctx, box_id, space);
        }
        return measure_inline_unclamped(ctx, box_id, style, space);
    }
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let inline_only = ctx.has_only_inline_children(box_id);
    let non_percent_inline_bounds = {
        let style = boxes.style_by_id(node.style_id);
        let percent = |v: LengthPctAuto| matches!(v, LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. });
        !percent(style.width) && !percent(style.min_width()) && !percent(style.max_width())
    };
    if inline_only && non_percent_inline_bounds {
        let style = boxes.style_by_id(node.style_id);
        let width = if style.writing_mode.is_vertical() { style.height } else { style.width };
        // A column is never narrower than its content, so a set width does not replace that size.
        let mut content_space = space.clone();
        content_space.ignore_preferred_inline |= matches!(width, LengthPctAuto::Px(_));
        return crate::fc::inline::measure_inline(ctx, box_id, &content_space);
    }
    let (mut min, mut max, mut run_max, mut float_run) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for child in boxes.children(box_id) {
        let Some(cn) = boxes.get(child) else { continue };
        let cs = boxes.style_by_id(cn.style_id);
        if matches!(cs.position, PositionKind::Absolute | PositionKind::Fixed) { continue; }
        let (cmin, cmax) = cell_child_contribution(ctx, child, cs, space, basis);
        min = min.max(cmin);
        let inline_child = inline_only || crate::box_tree::is_inline_level_box(cn.kind, cs.display);
        if cn.kind == BoxKind::AnonymousBlock {
            // Lines follow the floats before them.
            max = max.max(float_run + cmax);
            float_run = 0.0;
        } else if inline_child {
            run_max += cmax;
            max = max.max(run_max);
        } else if matches!(cs.float, FloatSide::Left | FloatSide::Right) {
            float_run += cmax;
            max = max.max(float_run);
        } else {
            run_max = 0.0;
            max = max.max(cmax);
        }
    }
    IntrinsicSizes { min_content: min, max_content: max.max(min) }
}
/// Min-content and max-content margin-box size of a cell's child along the cell's inline axis. A
/// child on the other axis adds its block size.
#[inline(never)]
fn cell_child_contribution(
    ctx: &mut Ctx<'_>,
    child: BoxId,
    style: &BoxStyle,
    space: &ConstraintSpace,
    basis: f32,
) -> (f32, f32) {
    let margin = margin_edges(style.margin, basis);
    if style.writing_mode.is_vertical() != space.writing_mode.is_vertical() {
        ctx.reads_room = true;
        let child_space =
            crate::fc::block::reproject_space(space, style.writing_mode, style.direction);
        let block = crate::fc::block::measure_orthogonal_block(ctx, child, style, &child_space);
        let margins = if space.writing_mode.is_vertical() {
            margin[0] + margin[2]
        } else {
            margin[1] + margin[3]
        };
        return (block + margins, block + margins);
    }
    let m = ctx.measure_intrinsic(child, space);
    let p = padding_edges(style, basis);
    let b = edges(style.border);
    let extra = p[1] + p[3] + b[1] + b[3] + margin[1] + margin[3];
    let min = m.min_content.max(0.0);
    (min + extra, m.max_content.max(min) + extra)
}
#[rustfmt::skip]
fn measure_inline_unclamped(ctx: &mut Ctx<'_>, box_id: BoxId, style: &BoxStyle, space: &ConstraintSpace) -> IntrinsicSizes {
    let Some(node_id) = ctx.boxes.get(box_id).and_then(|n| n.node_id) else { return IntrinsicSizes::default() };
    let mut temp = BoxTree::new();
    let auto_style = BoxStyle {
                width: LengthPctAuto::Auto,
                ..style.clone()
            }.with_rare_field(|rare| {
                rare.min_width = LengthPctAuto::Auto;
                rare.max_width = LengthPctAuto::Auto;
            });
    let sid = temp.push_style(auto_style);
    let mut box_node = crate::box_tree::BoxNode::new(BoxKind::TableCell, Some(node_id), sid);
    box_node.flags = crate::box_tree::BOX_FLAG_INLINE_DOM_DIRECT;
    let id = temp.alloc_box(box_node);
    let mut cache = LayoutCache::new();
    let (sizes, read) = {
        let mut temp_ctx = LayoutCtx::new(ctx.doc, &temp, &mut *ctx.text, ctx.fragments, &mut cache);
        let sizes = crate::fc::inline::measure_inline(&mut temp_ctx, id, space);
        (sizes, temp_ctx.reads_room)
    };
    ctx.reads_room |= read;
    sizes
}
#[rustfmt::skip]
pub(super) fn collect_fixed_cols(boxes: &BoxTree, st: &Structure, slots: &mut [Option<FixedColumn>], vertical: bool) {
    for (col_index, slot) in slots.iter_mut().enumerate() {
        if st.collapsed_cols.get(col_index).copied().unwrap_or(false) {
            *slot = Some(FixedColumn::Length(0.0));
            continue;
        }
        let spec = specs_of(st, col_index).iter().find_map(|(_, id)| {
            let style = style_of(boxes, *id)?;
            match if vertical { style.height } else { style.width } {
                LengthPctAuto::Px(v) => Some(FixedColumn::Length(v.max(0.0))),
                LengthPctAuto::Percent(pct) => Some(FixedColumn::Percent { pct: pct.max(0.0), extra: 0.0 }),
                LengthPctAuto::Calc { px, pct } => Some(FixedColumn::Percent { pct: pct.max(0.0), extra: px.max(0.0) }),
                _ => None,
            }
        });
        if spec.is_some() { *slot = spec; }
    }
}
#[rustfmt::skip]
pub(crate) fn fixed_cell_target(style: &BoxStyle, basis: f32, inset: f32) -> Option<f32> {
    let raw = match style.width {
        LengthPctAuto::Px(v) => Some(v),
        LengthPctAuto::Percent(p) => Some(p * basis),
        LengthPctAuto::Calc { px, pct } => Some(px + pct * basis),
        _ => None,
    }?;
    Some(box_border_size(style, raw.max(0.0), inset).max(inset))
}
#[rustfmt::skip]
pub(crate) fn apply_fixed_single_cell(style: &BoxStyle, slot: &mut Option<FixedColumn>, target: f32, inset: f32) {
    match style.width {
        LengthPctAuto::Px(_) => match slot.take() {
            Some(FixedColumn::Length(old)) => *slot = Some(FixedColumn::Length(old.max(target))),
            Some(other) => *slot = Some(other),
            None => *slot = Some(FixedColumn::Length(target)),
        },
        LengthPctAuto::Percent(pct) | LengthPctAuto::Calc { pct, .. } => {
            let extra = match style.box_sizing { BoxSizing::ContentBox => inset, BoxSizing::BorderBox => 0.0 };
            let pct = pct.max(0.0);
            let replace = match slot { None => true, Some(FixedColumn::Percent { pct: old, .. }) => pct > *old, _ => false };
            if replace { *slot = Some(FixedColumn::Percent { pct, extra }); }
        }
        _ => {}
    }
}
#[rustfmt::skip]
pub(crate) fn distribute_fixed_span(slots: &mut [Option<FixedColumn>], available: f32, span: usize) {
    let fixed_sum: f32 = slots.iter().filter_map(|s| match s { Some(FixedColumn::Length(v)) => Some(*v), _ => None }).sum();
    let auto = slots.iter().filter(|s| s.is_none()).count();
    if auto > 0 {
        let share = (available - fixed_sum).max(0.0) / auto as f32;
        for slot in slots { if slot.is_none() { *slot = Some(FixedColumn::Length(share)); } }
        return;
    }
    let share = available / span.max(1) as f32;
    for slot in slots {
        if let Some(FixedColumn::Length(old)) = slot { *old = old.max(share); }
    }
}
#[rustfmt::skip]
pub(super) fn collect_fixed_cells(boxes: &BoxTree, st: &Structure, col: Option<&Collapsed>, slots: &mut [Option<FixedColumn>], content_width: f32, basis: f32, sx: f32) {
    for cell in &st.cells {
        if cell.row != 0 { continue; }
        if !cell_visible(st, cell) { continue; }
        let Some(style) = style_of(boxes, cell.box_id) else { continue };
        let p = padding_edges(style, basis);
        let b = cell_border(style, col, cell);
        let inset = p[1] + p[3] + b[1] + b[3];
        let end = (cell.col + cell.col_span).min(st.cols);
        if cell.col >= end { continue; }
        let Some(target) = fixed_cell_target(style, content_width, inset) else { continue };
        if cell.col_span == 1 {
            // CSS 2.1 §17.5.2.1: a column element width wins over a first-row cell width.
            if slots[cell.col].is_none() {
                apply_fixed_single_cell(style, &mut slots[cell.col], target, inset);
            }
            continue;
        }
        let span = end - cell.col;
        let available = (target - sx * (span.saturating_sub(1) as f32)).max(0.0);
        distribute_fixed_span(&mut slots[cell.col..end], available, span);
    }
}
#[rustfmt::skip]
pub(crate) fn resolve_fixed_columns(slots: &[Option<FixedColumn>], grid_avail: f32) -> Vec<f32> {
    let count = slots.len();
    let pct_basis = grid_avail.max(0.0);
    let length_sum: f32 = slots.iter().filter_map(|s| match s { Some(FixedColumn::Length(v)) => Some(*v), _ => None }).sum();
    let room = (grid_avail - length_sum).max(0.0);
    let own = |pct: f32, extra: f32| (pct * pct_basis + extra).max(0.0);
    let asked: f32 = slots.iter().filter_map(|s| match s { Some(FixedColumn::Percent { pct, extra }) => Some(own(*pct, *extra)), _ => None }).sum();
    let scale = if asked > room && asked > 0.0 { room / asked } else { 1.0 };
    let mut widths = vec![0.0f32; count];
    let mut used = length_sum;
    let mut auto_count = 0usize;
    for (i, slot) in slots.iter().enumerate() {
        match slot {
            Some(FixedColumn::Length(v)) => widths[i] = *v,
            Some(FixedColumn::Percent { pct, extra }) => { let w = own(*pct, *extra) * scale; widths[i] = w; used += w; }
            None => auto_count += 1,
        }
    }
    let leftover = (grid_avail - used).max(0.0);
    if auto_count > 0 {
        let share = leftover / auto_count as f32;
        for (i, slot) in slots.iter().enumerate() { if slot.is_none() { widths[i] = share; } }
        return widths;
    }
    let has_percent = slots.iter().any(|s| matches!(s, Some(FixedColumn::Percent { .. })));
    if leftover > 1e-4 && !has_percent {
        let total: f32 = widths.iter().sum();
        if total > 0.0 { for w in &mut widths { *w += leftover * (*w / total); } }
        else { let share = leftover / count.max(1) as f32; for w in &mut widths { *w += share; } }
    }
    widths
}
