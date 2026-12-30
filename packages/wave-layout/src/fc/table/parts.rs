// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fragments of a table's rows, column groups, captions, and the positioned boxes in them.

use super::model::Structure;
use super::run::{CapPlan, Run};
use super::tracks::row_positions;
use super::{logical_slot_indices, pe, style_of, Ctx, E4};
use crate::box_tree::BoxTree;
use crate::context::ConstraintSpace;
use crate::fc::replaced_oof::{attach_in_tree_order, place_oof_candidates, PlacedOof};
use crate::fc::{rect, relative_offset, union_rect};
use crate::fragment::FragmentInit;
use crate::geometry::{Direction, LogicalRect, LogicalSize, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, PositionKind};
use crate::{BoxId, FragmentId};

/// What the boxes of rows and sections are worked out from: the inline extent of the columns, the
/// block extent of each row, and each row's relative offset with its section's.
pub(super) struct PartTracks<'a> {
    pub(super) inline: (f32, f32),
    pub(super) block: &'a [(f32, f32)],
    pub(super) offsets: &'a [(f32, f32)],
    pub(super) basis: (Option<f32>, Option<f32>),
    pub(super) relative_dir: Direction,
    pub(super) table: PhysicalSize,
    pub(super) mode: WritingMode,
    pub(super) dir: Direction,
}
pub(super) struct PartFrags {
    pub(super) row_frags: Vec<Option<FragmentId>>,
    pub(super) row_origins: Vec<(f32, f32)>,
    pub(super) row_rects: Vec<PhysicalRect>,
    pub(super) group_for_row: Vec<Option<FragmentId>>,
    pub(super) group_rects: Vec<PhysicalRect>,
}
#[rustfmt::skip]
/// Boxes of a table's rows and sections. They come from the tracks: a row spans every column and
/// has its full height whichever cells it holds.
pub(super) fn part_rects(boxes: &BoxTree, st: &Structure, tracks: &PartTracks<'_>) -> (Vec<PhysicalRect>, Vec<PhysicalRect>) {
    let n = st.rows.len();
    let (inline, block) = (tracks.inline, tracks.block);
    let to_physical = |y: f32, bottom: f32, (dx, dy): (f32, f32)| {
        LogicalRect {
            origin: crate::geometry::LogicalPoint { inline: inline.0 + dx, block: y + dy },
            size: LogicalSize { inline: (inline.1 - inline.0).max(0.0), block: (bottom - y).max(0.0) },
        }
        .to_physical(tracks.table, tracks.mode, tracks.dir)
    };
    let (mut rows, mut groups) = (Vec::with_capacity(n), Vec::with_capacity(n));
    let mut start = 0;
    while start < n {
        let gid = st.rows[start].1;
        let end = (start + 1..n).find(|&r| st.rows[r].1 != gid).unwrap_or(n);
        let top = block[start].0;
        let bottom = (start..end).rev()
            .find(|&r| !st.collapsed_rows.get(r).copied().unwrap_or(false))
            .map_or(top, |r| block[r].1);
        let offset = gid
            .and_then(|id| style_of(boxes, id))
            .map_or((0.0, 0.0), |s| relative_offset(s, tracks.basis.0, tracks.basis.1, tracks.relative_dir));
        let group = if gid.is_some() { to_physical(top, bottom, offset) } else { rect(0.0, 0.0, 0.0, 0.0) };
        for r in start..end {
            rows.push(to_physical(block[r].0, block[r].1, tracks.offsets[r]));
            groups.push(group);
        }
        start = end;
    }
    (rows, groups)
}
#[rustfmt::skip]
pub(super) fn allocate_column_fragments(
    ctx: &mut Ctx<'_>,
    boxes: &BoxTree,
    st: &Structure,
    grid_frag: FragmentId,
    grid_last: &mut Option<FragmentId>,
    widths: &[f32],
    col_x: &[f32],
    rows: &[f32],
    grid_top: f32,
    grid_origin: (f32, f32),
    sy: f32,
    phys_table_size: PhysicalSize,
    table_mode: WritingMode,
    table_dir: Direction,
) {
    if widths.is_empty() || rows.is_empty() { return; }
    if st.col_groups.is_empty() && st.col_ids.iter().all(Option::is_none) { return; }
    let height = row_positions(st, rows, 0.0, sy).1;
    // A column without a width has no height, and a group without one is at the top of the table.
    let mut is_in_empty_group = vec![false; widths.len()];
    let local_rect = |x: f32, width: f32, in_empty_group: bool| {
        let logical = LogicalRect {
            origin: crate::geometry::LogicalPoint { inline: x, block: if in_empty_group { 0.0 } else { grid_top + sy } },
            size: LogicalSize { inline: width, block: if width > 0.0 { height } else { 0.0 } },
        };
        let physical = logical.to_physical(phys_table_size, table_mode, table_dir);
        rect(physical.x - grid_origin.0, physical.y - grid_origin.1, physical.width, physical.height)
    };
    for &(start, end, gid) in &st.col_groups {
        let end = end.min(widths.len());
        if end <= start { continue; }
        let (Some(&x), Some(&last), Some(&last_w)) = (col_x.get(start), col_x.get(end - 1), widths.get(end - 1)) else { continue; };
        let width = (last + last_w - x).max(0.0);
        if width <= 0.0 { is_in_empty_group[start..end].fill(true); }
        alloc_column_fragment(ctx, boxes, grid_frag, grid_last, gid, local_rect(x, width, width <= 0.0));
    }
    let mut next = 0;
    for ids in st.col_ids[..st.col_ids.len().min(widths.len())].chunk_by(|a, b| a == b) {
        let (first, last) = (next, next + ids.len() - 1);
        next = last + 1;
        let (Some(id), Some(&x), Some(&last_x)) = (ids[0], col_x.get(first), col_x.get(last)) else { continue; };
        alloc_column_fragment(ctx, boxes, grid_frag, grid_last, id, local_rect(x, (last_x + widths[last] - x).max(0.0), is_in_empty_group[first]));
    }
}
#[rustfmt::skip]
fn alloc_column_fragment(ctx: &mut Ctx<'_>, boxes: &BoxTree, grid_frag: FragmentId, grid_last: &mut Option<FragmentId>, id: BoxId, local: PhysicalRect) {
    let (Some(node), Some(style)) = (boxes.get(id), style_of(boxes, id)) else { return; };
    let frag = ctx.fragments.alloc_fragment(
        FragmentInit::new(id, node.node_id, local)
            .z_index(style.z_index())
            .stacking_context(style.creates_stacking_context(false))
            .positioned(style.position != PositionKind::Static),
    );
    // CSS Transforms: table columns and column groups are not transformable.
    ctx.fragments.set_visibility_hidden(frag, style.visibility_hidden());
    ctx.fragments.set_pointer_events_none(frag, style.pointer_events_none());
    *grid_last = ctx.fragments.append_child_after(grid_frag, *grid_last, frag);
}
fn resolve_deferred_style_transform(ctx: &Ctx<'_>, frag: FragmentId, style: &BoxStyle) {
    if let Some(fragment) = ctx.fragments.get(frag) {
        style.resolve_deferred_transform(fragment.border_rect.width, fragment.border_rect.height);
    }
}
#[rustfmt::skip]
pub(super) fn allocate_empty_group_fragments(
    ctx: &mut Ctx<'_>, boxes: &BoxTree, st: &Structure, grid_frag: FragmentId, grid_last: &mut Option<FragmentId>,
    x: f32, inline_end: f32, grid_origin: (f32, f32), grid_top: f32, block: &[(f32, f32)],
    phys_table_size: PhysicalSize, table_mode: WritingMode, table_dir: Direction,
) {
    for &(row_index, gid) in &st.empty_groups {
        let (Some(node), Some(style)) = (boxes.get(gid), style_of(boxes, gid)) else { continue; };
        let block_y = if row_index == 0 {
            grid_top
        } else {
            block.get(row_index - 1).map_or(grid_top, |row| row.1)
        };
        let logical = LogicalRect {
            origin: crate::geometry::LogicalPoint { inline: x, block: block_y },
            size: LogicalSize { inline: (inline_end - x).max(0.0), block: 0.0 },
        };
        let physical = logical.to_physical(phys_table_size, table_mode, table_dir);
        let local = rect(physical.x - grid_origin.0, physical.y - grid_origin.1, physical.width, physical.height);
        let frag = ctx.fragments.alloc_fragment(
            FragmentInit::new(gid, node.node_id, local)
                .z_index(style.z_index())
                .stacking_context(style.creates_stacking_context(false))
                .positioned(style.position != PositionKind::Static),
        );
        resolve_deferred_style_transform(ctx, frag, style);
        ctx.fragments.set_transform(frag, style.transform(), style.transform_origin_pct());
        ctx.fragments.set_perspective_transform(frag, style.transform_perspective(), style.transform_origin_pct());
        ctx.fragments.set_visibility_hidden(frag, style.visibility_hidden());
        ctx.fragments.set_pointer_events_none(frag, style.pointer_events_none());
        *grid_last = ctx.fragments.append_child_after(grid_frag, *grid_last, frag);
    }
}
#[rustfmt::skip]
pub(super) fn allocate_part_fragments(ctx: &mut Ctx<'_>, boxes: &BoxTree, st: &Structure, grid_frag: FragmentId, grid_last: &mut Option<FragmentId>, row_rects: Vec<PhysicalRect>, group_rects: Vec<PhysicalRect>, grid_origin: (f32, f32)) -> PartFrags {
    let n = st.rows.len();
    let mut out = PartFrags { row_frags: vec![None; n], row_origins: vec![grid_origin; n], row_rects, group_for_row: vec![None; n], group_rects };
    let mut i = 0;
    while i < n {
        let gid = st.rows[i].1;
        let mut end = i + 1;
        while end < n && st.rows[end].1 == gid { end += 1; }
        let group_rect = out.group_rects[i];
        let group_origin = (group_rect.x, group_rect.y);
        let group_frag = gid.and_then(|id| {
            let node = boxes.get(id)?;
            let style = style_of(boxes, id)?;
            let local = rect(group_rect.x - grid_origin.0, group_rect.y - grid_origin.1, group_rect.width, group_rect.height);
            let frag = ctx.fragments.alloc_fragment(FragmentInit::new(id, node.node_id, local).z_index(style.z_index()).stacking_context(style.creates_stacking_context(false)).positioned(style.position != PositionKind::Static));
            resolve_deferred_style_transform(ctx, frag, style);
            ctx.fragments.set_transform(frag, style.transform(), style.transform_origin_pct());
            ctx.fragments.set_perspective_transform(frag, style.transform_perspective(), style.transform_origin_pct());
            ctx.fragments.set_visibility_hidden(frag, style.visibility_hidden());
            ctx.fragments.set_pointer_events_none(frag, style.pointer_events_none());
            Some(frag)
        });
        if let Some(frag) = group_frag {
            *grid_last = ctx.fragments.append_child_after(grid_frag, *grid_last, frag);
        }
        let mut group_last: Option<FragmentId> = None;
        for r in i..end {
            let row_rect = out.row_rects[r];
            out.group_for_row[r] = group_frag;
            out.row_origins[r] = (row_rect.x, row_rect.y);
            let Some(rid) = st.rows[r].0 else { continue };
            let Some(node) = boxes.get(rid) else { continue };
            let row_style = style_of(boxes, rid);
            let (z, sc, positioned, vis, pe) = row_style.map_or((None, false, false, false, false), |s| (s.z_index(), s.creates_stacking_context(false), s.position != PositionKind::Static, s.visibility_hidden(), s.pointer_events_none()));
            let (parent, parent_origin) = match group_frag { Some(g) => (g, group_origin), None => (grid_frag, grid_origin) };
            let local = rect(row_rect.x - parent_origin.0, row_rect.y - parent_origin.1, row_rect.width, row_rect.height);
            let frag = ctx.fragments.alloc_fragment(FragmentInit::new(rid, node.node_id, local).z_index(z).stacking_context(sc).positioned(positioned));
            let (transform, perspective, origin_pct) = row_style.map_or((None, None, [0.5, 0.5]), |s| {
                resolve_deferred_style_transform(ctx, frag, s);
                (s.transform(), s.transform_perspective(), s.transform_origin_pct())
            });
            ctx.fragments.set_transform(frag, transform, origin_pct);
            ctx.fragments.set_perspective_transform(frag, perspective, origin_pct);
            ctx.fragments.set_visibility_hidden(frag, vis);
            ctx.fragments.set_pointer_events_none(frag, pe);
            let tail = if group_frag.is_some() { &mut group_last } else { &mut *grid_last };
            *tail = ctx.fragments.append_child_after(parent, *tail, frag);
            out.row_frags[r] = Some(frag);
        }
        i = end;
    }
    out
}
#[rustfmt::skip]
pub(super) fn claim_oof(run: &mut Run<'_, '_, '_>, claimed: &mut Vec<PlacedOof>, mark: usize, cb_frag: FragmentId, area: PhysicalRect, space: &ConstraintSpace) {
    if mark >= run.ctx.oof_candidates.len() { return; }
    let viewport = run.ctx.doc.map_or(PhysicalSize { width: space.available.inline, height: space.available.block }, |d| PhysicalSize { width: d.viewport().width, height: d.viewport().height });
    let owned: Vec<_> = run.ctx.oof_candidates.drain(mark..).collect();
    claimed.extend(place_oof_candidates(run.ctx, cb_frag, area, viewport, owned));
}
#[rustfmt::skip]
pub(super) fn claim_cell_oof(run: &mut Run<'_, '_, '_>, cell_id: BoxId, mark: usize, cb_frag: FragmentId, area: PhysicalRect, space: &ConstraintSpace) {
    let is_fixed_cb = style_of(run.ctx.boxes, cell_id).is_some_and(|s| s.is_fixed_cb());
    let owned = run.ctx.take_oof_candidates(mark, is_fixed_cb);
    if owned.is_empty() { return; }
    let viewport = run.ctx.doc.map_or(PhysicalSize { width: space.available.inline, height: space.available.block }, |d| PhysicalSize { width: d.viewport().width, height: d.viewport().height });
    let placed = place_oof_candidates(run.ctx, cb_frag, area, viewport, owned);
    attach_in_tree_order(run.ctx, cb_frag, &placed);
}
#[rustfmt::skip]
pub(super) fn record_sticky(ctx: &mut Ctx<'_>, frag: FragmentId, style: &BoxStyle, cb_frag: FragmentId, cb_rect: PhysicalRect, scroll: Option<FragmentId>) {
    crate::fc::replaced_oof::record_sticky_constraint_in(ctx, frag, style, cb_rect, Some(cb_frag), scroll);
}
#[rustfmt::skip]
pub(super) fn table_padding_rect(border: E4, width: f32, height: f32) -> PhysicalRect {
    rect(border[3], border[0], (width - border[1] - border[3]).max(0.0), (height - border[0] - border[2]).max(0.0))
}
#[rustfmt::skip]
pub(super) fn place_captions(ctx: &mut Ctx<'_>, parent: FragmentId, caps: &[CapPlan], last: &mut Option<FragmentId>, block_offset: f32, table: PhysicalSize, mode: WritingMode, dir: Direction) {
    let (inline_start, ..) = logical_slot_indices(mode, dir);
    for cap in caps {
        let Some(frag) = cap.frag else { continue };
        let mut placed = LogicalRect {
            origin: crate::geometry::LogicalPoint { inline: cap.margin[inline_start], block: cap.y + block_offset },
            size: LogicalSize { inline: cap.width, block: cap.height },
        }
        .to_physical(table, mode, dir);
        placed.x += cap.offset.0;
        placed.y += cap.offset.1;
        crate::fc::flex::helpers::place_fragment(ctx, frag, placed, pe(cap.padding), pe(cap.border), pe(cap.margin));
        *last = ctx.fragments.append_child_after(parent, *last, frag);
    }
}
#[rustfmt::skip]
pub(super) fn accumulate_overflow(ctx: &Ctx<'_>, frag: FragmentId, origin_x: f32, origin_y: f32, ink: &mut PhysicalRect, max_x: &mut f32, max_y: &mut f32) {
    let Some(fragment) = ctx.fragments.get(frag) else { return };
    let child_ink = fragment.ink_overflow(ctx.fragments);
    let translated = rect(origin_x + child_ink.x, origin_y + child_ink.y, child_ink.width, child_ink.height);
    *ink = union_rect(*ink, translated);
    let scroll = fragment.scroll_overflow(ctx.fragments);
    *max_x = max_x.max(origin_x + scroll.width);
    *max_y = max_y.max(origin_y + scroll.height);
}
