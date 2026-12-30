// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Vertical alignment of a cell, its content height, and row and cell baselines.

use super::model::{cell_visible, Structure};
use super::run::CellPlan;
use super::{baseline_aligned, pe, style_of, Ctx, E4};
use crate::box_tree::BoxTree;
use crate::FragmentId;
use crate::geometry::{Direction, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{PositionKind, VerticalAlign};
use crate::BoxId;

#[rustfmt::skip]
pub(super) fn row_table_baseline(
    row_cells: &[usize], laid: &[CellPlan<'_>], cell_rects: &[PhysicalRect], st: &Structure,
    row_y: f32, row_height: f32, row_baseline: Option<f32>,
    phys_table_size: PhysicalSize, mode: WritingMode, dir: Direction,
) -> Option<f32> {
    if let Some(baseline) = row_baseline {
        let first_block = row_cells.iter()
            .filter(|&&idx| cell_visible(st, &laid[idx].cell))
            .map(|&idx| cell_rects[idx].to_logical(phys_table_size, mode, dir).origin.block)
            .fold(None, |acc: Option<f32>, block| Some(acc.map_or(block, |old| old.min(block))))?;
        return Some(first_block + baseline);
    }
    // Without a cell aligned by its baseline, it is the end of the lowest content box.
    let mut content_end: Option<f32> = None;
    for &idx in row_cells.iter().filter(|&&idx| cell_visible(st, &laid[idx].cell)) {
        let rect = cell_rects[idx].to_logical(phys_table_size, mode, dir);
        let p = pe(laid[idx].padding).to_logical(mode, dir);
        let b = pe(laid[idx].border).to_logical(mode, dir);
        let end = rect.origin.block + rect.size.block - p.block_end - b.block_end;
        content_end = Some(content_end.map_or(end, |old: f32| old.max(end)));
    }
    content_end.or(Some(row_y + row_height))
}
/// How high the content of a laid out cell is. `natural` is what the cell took before it got its
/// place in the row, which counts all floats and also a height of its own.
pub(super) fn cell_content_height(
    ctx: &Ctx<'_>,
    boxes: &BoxTree,
    frag: FragmentId,
    natural: f32,
    mode: WritingMode,
) -> f32 {
    let in_flow = in_flow_content_height(ctx, boxes, frag, mode);
    let cell = ctx.fragments.get(frag);
    let is_auto = cell
        .and_then(|cell| style_of(boxes, cell.box_id))
        .is_some_and(|style| {
            if mode.is_vertical() {
                style.width.is_auto()
            } else {
                style.height.is_auto()
            }
        });
    if is_auto {
        in_flow.max(natural)
    } else {
        in_flow
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_cell_vertical_align(
    ctx: &mut Ctx<'_>,
    boxes: &BoxTree,
    frag: FragmentId,
    va: VerticalAlign,
    content_h: f32,
    used: f32,
    row_baseline: f32,
    cell_baseline: f32,
    mode: WritingMode,
) {
    let delta = match va {
        va if baseline_aligned(va) => row_baseline - cell_baseline,
        // Content that is higher than the cell stays at its top.
        VerticalAlign::Middle => (content_h - used).max(0.0) / 2.0,
        VerticalAlign::Bottom => (content_h - used).max(0.0),
        _ => 0.0,
    };
    if delta.abs() > 1e-4 {
        shift_cell_content(ctx, boxes, frag, delta, mode);
    }
}
/// Whether an inline box in the cell is the containing block of `id`. It moves with its line.
fn is_held_by_inline(boxes: &BoxTree, cell: BoxId, id: BoxId) -> bool {
    let parent_of = |id| boxes.get(id).and_then(|node| node.parent);
    std::iter::successors(parent_of(id), |id| parent_of(*id))
        .take_while(|id| *id != cell)
        .any(|id| style_of(boxes, id).is_some_and(|s| s.position != PositionKind::Static))
}
/// Move the content of a cell. The box of the cell stays, and so does a positioned box in it that
/// an inset places against that box.
fn shift_cell_content(
    ctx: &mut Ctx<'_>,
    boxes: &BoxTree,
    frag: FragmentId,
    delta: f32,
    mode: WritingMode,
) {
    let is_vertical = mode.is_vertical();
    let cell = ctx.fragments.get(frag).map(|fragment| fragment.box_id);
    let is_pinned = |child: &FragmentId| {
        let Some(id) = ctx.fragments.get(*child).map(|fragment| fragment.box_id) else {
            return false;
        };
        style_of(boxes, id).is_some_and(|style| {
            let [top, right, bottom, left] = style.inset();
            let (start, end) = if is_vertical {
                (left, right)
            } else {
                (top, bottom)
            };
            let held = style.position == PositionKind::Absolute
                && cell.is_some_and(|cell| is_held_by_inline(boxes, cell, id));
            matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
                && !(start.is_auto() && end.is_auto())
                && !held
        })
    };
    let pinned: Vec<_> = ctx
        .fragments
        .children(frag)
        .filter(is_pinned)
        .filter_map(|child| Some((child, ctx.fragments.get(child)?.border_rect)))
        .collect();
    ctx.fragments.shift_lines_and_items(frag, delta, mode);
    for (child, place) in pinned {
        if let Some(fragment) = ctx.fragments.get_mut(child) {
            fragment.border_rect = place;
        }
    }
}
fn in_flow_content_height(
    ctx: &Ctx<'_>,
    boxes: &BoxTree,
    frag: FragmentId,
    mode: WritingMode,
) -> f32 {
    let Some(fragment) = ctx.fragments.get(frag) else {
        return 0.0;
    };
    if mode.is_vertical() {
        let content = fragment.content_rect(ctx.fragments);
        // Only the side where the content starts counts. The other one is where it may move to.
        let start = content.x
            + if mode.starts_right() {
                content.width
            } else {
                0.0
            };
        let (mut lo, mut hi) = (start, start);
        for line in ctx.fragments.lines_for(fragment) {
            lo = lo.min(line.rect.x);
            hi = hi.max(line.rect.x + line.rect.width);
        }
        for child in ctx.fragments.children(frag) {
            let Some(child_frag) = ctx.fragments.get(child) else {
                continue;
            };
            let out_of_flow = boxes.get(child_frag.box_id).is_some_and(|node| {
                matches!(
                    boxes.style_by_id(node.style_id).position,
                    PositionKind::Absolute | PositionKind::Fixed
                )
            });
            if out_of_flow {
                continue;
            }
            let margin = child_frag.margin(ctx.fragments);
            lo = lo.min(child_frag.border_rect.x - margin.left);
            hi = hi.max(child_frag.border_rect.x + child_frag.border_rect.width + margin.right);
        }
        return if mode.starts_right() {
            start - lo
        } else {
            hi - start
        };
    }
    let top = fragment.content_rect(ctx.fragments).y;
    let evicted = ctx.fragments.evicted_layout(frag);
    let mut bottom = evicted.map_or(top, |layout| top.max(layout.lines_end));
    // A sticky cell keeps its text in a child that is as high as the cell, so that child does not
    // tell how high the lines are.
    let text = ctx.fragments.text_fragment(frag);
    let holder = text.and_then(|text| ctx.fragments.get(text));
    for line in holder.map_or(&[][..], |text| ctx.fragments.lines_for(text)) {
        bottom = bottom.max(line.rect.y + line.rect.height);
    }
    for child in ctx
        .fragments
        .children(frag)
        .filter(|&child| text != Some(child))
    {
        let Some(child_frag) = ctx.fragments.get(child) else {
            continue;
        };
        let out_of_flow = boxes.get(child_frag.box_id).is_some_and(|node| {
            matches!(
                boxes.style_by_id(node.style_id).position,
                PositionKind::Absolute | PositionKind::Fixed
            )
        });
        if out_of_flow {
            continue;
        }
        let margin = child_frag.margin(ctx.fragments);
        bottom =
            bottom.max(child_frag.border_rect.y + child_frag.border_rect.height + margin.bottom);
    }
    (bottom - top).max(0.0)
}
#[rustfmt::skip]
pub(super) fn cell_baseline(
    fragments: &crate::fragment::FragmentTree,
    frag: FragmentId,
    natural_height: f32,
    padding: E4,
    border: E4,
    mode: WritingMode,
    dir: Direction,
) -> f32 {
    let p = pe(padding).to_logical(mode, dir);
    let b = pe(border).to_logical(mode, dir);
    fragments.get(frag).and_then(|f| f.first_baseline())
        .unwrap_or_else(|| (natural_height - b.block_end - p.block_end).max(b.block_start + p.block_start))
}
