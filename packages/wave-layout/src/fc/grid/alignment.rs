// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Alignment offsets and safe-alignment rules for grid items.

use crate::box_tree::BoxKind;
use crate::fc::align::{effective, AxisCtx, PhysSide};
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, WritingMode};
use crate::style_extract::AlignValue;
use crate::BoxId;

use super::Item;

pub(crate) fn fit_content_inline(i: &Item, inset: f32, margins: [f32; 2], available: f32) -> f32 {
    let min_i = (i.contribution.min_i - inset - margins[0] - margins[1]).max(0.0);
    let outer = i.contribution.widest_i.unwrap_or(i.contribution.max_i);
    let max_i = (outer - inset - margins[0] - margins[1]).max(0.0);
    max_i.min(available.max(min_i))
}
pub(crate) fn auto_count(a: Option<f32>, b: Option<f32>) -> usize {
    (if a.is_none() { 1 } else { 0 }) + (if b.is_none() { 1 } else { 0 })
}
// Form controls stretch under normal alignment even when they are replaced boxes.
pub(super) fn alignment_replaced(ctx: &LayoutCtx<'_>, id: BoxId) -> bool {
    let Some(node) = ctx.boxes.get(id) else {
        return false;
    };
    if node.kind != BoxKind::Replaced {
        return false;
    }
    let form_control = node
        .node_id
        .and_then(|n| ctx.doc.and_then(|d| d.element(n).map(|el| (d, el))))
        .is_some_and(|(d, el)| {
            matches!(
                &**d.tag_name(el),
                "input" | "textarea" | "button" | "select"
            )
        });
    !form_control
}

pub(crate) fn effective_safe(
    a: AlignValue,
    b: AlignValue,
    replaced: bool,
    a_safe: bool,
    b_safe: bool,
) -> (AlignValue, bool) {
    let safe = if a == AlignValue::Auto {
        b_safe
    } else {
        a_safe
    };
    (effective(a, b, replaced), safe)
}

/// The offset of an item on an axis with `free` room, before any line distribution.
pub(super) fn align_offset(
    a: AlignValue,
    free: f32,
    is_inline: bool,
    safe: bool,
    mode: WritingMode,
    dir: Direction,
    child_mode: WritingMode,
    child_dir: Direction,
) -> f32 {
    if safe && free < 0.0 {
        return 0.0;
    }
    if a == AlignValue::Center {
        return free / 2.0;
    }
    let ctx = AxisCtx {
        is_inline,
        reverse: false,
        mode,
        dir,
        item_mode: child_mode,
        item_dir: child_dir,
    };
    if let Some(offset) = physical_side_offset(a, is_inline, free, ctx.axis_start()) {
        return offset;
    }
    ctx.align_offset(a, free)
}

/// The offset of `left` or `right` on an axis starting at `start`, `None` for other values.
/// Those keywords name a side only on a horizontal inline axis; elsewhere they start the axis.
fn physical_side_offset(
    align: AlignValue,
    is_inline: bool,
    free: f32,
    start: PhysSide,
) -> Option<f32> {
    if !matches!(align, AlignValue::Left | AlignValue::Right) {
        return None;
    }
    if !is_inline {
        return Some(0.0);
    }
    if !start.is_horizontal() {
        return Some(if align == AlignValue::Right {
            free
        } else {
            0.0
        });
    }
    let side = if align == AlignValue::Left {
        PhysSide::Left
    } else {
        PhysSide::Right
    };
    Some(if side == start { 0.0 } else { free })
}

pub(crate) fn content_align_offset(
    align: AlignValue,
    free: f32,
    safe: bool,
    is_inline: bool,
    mode: WritingMode,
    dir: Direction,
) -> Option<f32> {
    if safe && free < 0.0 {
        return Some(0.0);
    }
    match align {
        AlignValue::Center => return Some(free / 2.0),
        AlignValue::SpaceBetween | AlignValue::SpaceAround | AlignValue::SpaceEvenly => {
            return None;
        }
        _ => {}
    }
    let ctx = AxisCtx {
        is_inline,
        reverse: false,
        mode,
        dir,
        item_mode: mode,
        item_dir: dir,
    };
    if let Some(offset) = physical_side_offset(align, is_inline, free, ctx.axis_start()) {
        return Some(offset);
    }
    Some(ctx.align_offset(align, free))
}
pub(crate) fn auto_margins(a: Option<f32>, b: Option<f32>, free: f32) -> ([f32; 2], f32) {
    let n = auto_count(a, b);
    if n == 0 {
        return ([a.unwrap_or(0.0), b.unwrap_or(0.0)], free);
    }
    let share = free.max(0.0) / n as f32;
    ([a.unwrap_or(share), b.unwrap_or(share)], 0.0)
}

pub(crate) fn positions_aligned(
    v: &[f32],
    gap: f32,
    origin: f32,
    available: f32,
    align: AlignValue,
    safe: bool,
    is_inline: bool,
    mode: WritingMode,
    dir: Direction,
) -> Vec<f32> {
    let n = v.len();
    let used = v.iter().sum::<f32>() + gap * n.saturating_sub(1) as f32;
    let free = available - used;
    let (mut offset, mut extra) = (0.0f32, 0.0f32);
    match align {
        AlignValue::SpaceBetween if free > 0.0 && n > 1 => extra = free / (n - 1) as f32,
        AlignValue::SpaceAround if free > 0.0 && n > 0 => {
            extra = free / n as f32;
            offset = extra / 2.0;
        }
        AlignValue::SpaceEvenly if free > 0.0 => {
            extra = free / (n + 1) as f32;
            offset = extra;
        }
        AlignValue::SpaceBetween | AlignValue::SpaceAround | AlignValue::SpaceEvenly => {}
        _ => offset = content_align_offset(align, free, safe, is_inline, mode, dir).unwrap_or(0.0),
    }
    let mut out = Vec::with_capacity(n);
    let mut x = origin + offset;
    for &size in v {
        out.push(x);
        x += size + gap + extra;
    }
    out
}
