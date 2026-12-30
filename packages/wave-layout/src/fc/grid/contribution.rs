// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Size contributions that grid items make to their tracks.

use crate::box_tree::BoxKind;
use crate::context::ConstraintSpace;
use crate::fc::align::effective;
use crate::fc::block::{ratio_block_from_inline, ratio_border_box, ratio_inline_from_block};
use crate::fc::inline_block_baseline::is_table;
use crate::fc::keyword_limits::has_block_limits;
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, PhysicalSize, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle, LengthPctAuto, OverflowMode};
use crate::BoxId;

use super::{
    add, auto_count, clamp, content_size, inline_from_block, logical, logical_margins,
    probe_orthogonal_block, Axis, Contribution,
};

fn auto_or_stretch(value: LengthPctAuto) -> bool {
    value.is_auto_sizing() || value.has_stretch_basis()
}

pub(super) fn contribution(
    ctx: &mut LayoutCtx<'_>,
    id: BoxId,
    s: &BoxStyle,
    space: &ConstraintSpace,
    mode: WritingMode,
    dir: Direction,
    align_items: AlignValue,
    block_basis: Option<f32>,
    measure_block: bool,
) -> Contribution {
    let p = s.padding().map(|v| v.resolve_or_zero(None).max(0.0));
    let replaced = ctx
        .boxes
        .get(id)
        .is_some_and(|n| n.kind == BoxKind::Replaced);
    if replaced {
        let m = logical_margins(s.margin, None, mode, dir);
        let mi = m.inline_start.unwrap_or(0.0) + m.inline_end.unwrap_or(0.0);
        let mb = m.block_start.unwrap_or(0.0) + m.block_end.unwrap_or(0.0);
        let mut measure_space = space.clone();
        measure_space.pct_block = block_basis;
        measure_space.pct_inline = None;
        measure_space.orthogonal = false;
        measure_space.ignore_preferred_inline = false;
        measure_space.set_annotation_space(0.0);
        measure_space.set_trim_start(false);
        measure_space.set_trim_end(false);
        let meta = crate::fc::replaced_oof::metadata_in(ctx, id, &measure_space);
        let size = crate::fc::replaced_oof::natural_size_in(s, &meta, &measure_space);
        let logical_size = PhysicalSize {
            width: size.width,
            height: size.height,
        }
        .to_logical(mode);
        let pct = |value: LengthPctAuto| match value {
            LengthPctAuto::Percent(pct) => pct != 0.0,
            LengthPctAuto::Calc { pct, .. } => pct != 0.0,
            _ => false,
        };
        // A percentage limit lets the box shrink with its area just as a percentage size does.
        let width_pct =
            pct(axis_value(s, mode, Axis::Columns)) || pct(axis_max(s, mode, Axis::Columns));
        let height_pct = pct(axis_value(s, mode, Axis::Rows));
        let width_auto = auto_or_stretch(axis_value(s, mode, Axis::Columns))
            || axis_value(s, mode, Axis::Columns).has_percentage();
        let height_auto = auto_or_stretch(axis_value(s, mode, Axis::Rows))
            || axis_value(s, mode, Axis::Rows).has_percentage();
        let mut inline_size = logical_size.inline;
        let ratio = crate::fc::replaced_oof::effective_ratio(s, ctx.boxes.meta(id))
            .filter(|v| v.is_finite() && *v > 0.0);
        if width_auto && height_auto && s.align_self() == AlignValue::Stretch {
            if let (Some(r), Some(basis)) = (ratio, block_basis) {
                let b = s.border.map(|v| v.max(0.0));
                let pb = logical(add(p, b), mode, dir);
                let block_inset = pb.block_start + pb.block_end;
                let content_b = (basis - block_inset - mb).max(0.0);
                inline_size = inline_size.max(inline_from_block(content_b, r, mode));
            }
        }
        let (min_i, max_i) = if meta.is_form_control {
            let natural = inline_size + mi;
            let boxes = ctx.boxes;
            let least = boxes.get(id).and_then(|node| {
                let b = s.border.map(|v| v.max(0.0));
                let pb = logical(add(p, b), mode, dir);
                let pb_i = pb.inline_start + pb.inline_end;
                let least = crate::fc::replaced_oof::compressed_control(
                    boxes,
                    id,
                    node,
                    axis_value(s, mode, Axis::Columns),
                    pb_i,
                    s.box_sizing,
                )?;
                let content = |value: LengthPctAuto| {
                    value
                        .resolve(Some(0.0))
                        .filter(|v| v.is_finite())
                        .map(|v| content_size(s, v.max(0.0), pb_i))
                };
                let min_w = content(axis_min(s, mode, Axis::Columns)).unwrap_or(0.0);
                let max_value = axis_max(s, mode, Axis::Columns);
                let max_w = if max_value.has_percentage() {
                    f32::INFINITY
                } else {
                    content(max_value).unwrap_or(f32::INFINITY)
                }
                .max(min_w);
                Some(least.max(min_w).min(max_w).max(0.0) + pb_i)
            });
            match least {
                Some(least) => {
                    let min_i = least + mi;
                    let max_i = if meta.is_color_input { min_i } else { natural };
                    (min_i, max_i)
                }
                None => (natural, natural),
            }
        } else if width_pct {
            (mi, inline_size + mi)
        } else {
            (inline_size + mi, inline_size + mi)
        };
        return Contribution {
            min_i,
            max_i,
            min_b: if height_pct {
                mb
            } else {
                logical_size.block + mb
            },
            max_b: logical_size.block + mb,
            natural_b: None,
            inline_auto: width_auto,
            block_auto: height_auto,
            zero_min_i: None,
            floor_i: None,
            floor_b: None,
            baseline_i: 0.0,
            widest_i: None,
            zero_min_b: None,
        };
    }
    let has_limits = ctx.has_keyword_limits(id, s);
    let limited = has_limits.then(|| {
        let mut room = space.clone();
        room.available.inline = f32::INFINITY;
        (room.pct_inline, room.fixed_inline) = (None, None);
        ctx.with_inline_limits(id, s, &room)
    });
    let s = limited.as_deref().unwrap_or(s);
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(s.margin, None, mode, dir);
    let mi = m.inline_start.unwrap_or(0.0) + m.inline_end.unwrap_or(0.0);
    let mb = m.block_start.unwrap_or(0.0) + m.block_end.unwrap_or(0.0);
    let mut measure_space = space.clone();
    if block_basis.is_some() {
        measure_space.pct_block = block_basis;
    }
    measure_space.set_annotation_space(0.0);
    measure_space.set_trim_start(false);
    measure_space.set_trim_end(false);
    let stretched = block_basis.filter(|_| {
        s.writing_mode.is_vertical() == mode.is_vertical()
            && auto_or_stretch(axis_value(s, mode, Axis::Rows))
            && effective(s.align_self(), align_items, false) == AlignValue::Stretch
            && auto_count(m.block_start, m.block_end) == 0
    });
    let stretched_b = stretched.map(|area| (area - mb - pb.block_start - pb.block_end).max(0.0));
    if let Some(height) = stretched_b {
        measure_space.pct_block = Some(height);
        measure_space.definite_block = true;
    }
    measure_space.pct_inline = None;
    measure_space.orthogonal = false;
    measure_space.ignore_preferred_inline = false;
    let intrinsic = ctx.measure_intrinsic(id, &measure_space);
    let orthogonal = s.writing_mode.is_vertical() != mode.is_vertical();
    let (intrinsic_i_min, intrinsic_i_max, intrinsic_b_min, intrinsic_b_max) = if orthogonal {
        let item_pb = logical(add(p, b), s.writing_mode, s.direction);
        let item_inline_inset = item_pb.inline_start + item_pb.inline_end;
        let inline_value = axis_value(s, s.writing_mode, Axis::Columns);
        let min_inline = axis_min(s, s.writing_mode, Axis::Columns)
            .resolve(block_basis)
            .filter(|v| v.is_finite())
            .map(|v| content_size(s, v.max(0.0), item_inline_inset))
            .unwrap_or(0.0)
            .max(0.0);
        let max_inline = axis_max(s, s.writing_mode, Axis::Columns)
            .resolve(block_basis)
            .filter(|v| v.is_finite())
            .map(|v| content_size(s, v.max(0.0), item_inline_inset))
            .unwrap_or(f32::INFINITY)
            .max(min_inline);
        let available_inline = block_basis.map(|basis| (basis - item_inline_inset - mb).max(0.0));
        let fit_inline = available_inline.map_or(intrinsic.max_content, |available| {
            intrinsic
                .max_content
                .min(available)
                .max(intrinsic.min_content)
        });
        let inline = inline_value
            .resolve(block_basis)
            .filter(|v| v.is_finite())
            .map(|v| content_size(s, v.max(0.0), item_inline_inset))
            .unwrap_or(match inline_value {
                LengthPctAuto::MaxContent => intrinsic.max_content,
                LengthPctAuto::MinContent => intrinsic.min_content,
                _ => fit_inline,
            })
            .max(min_inline)
            .min(max_inline)
            .max(0.0);
        let border_block = probe_orthogonal_block(ctx, id, s, &measure_space, inline);
        let content_block = (border_block - (pb.inline_start + pb.inline_end)).max(0.0);
        (
            content_block,
            content_block,
            intrinsic.min_content,
            intrinsic.max_content,
        )
    } else {
        (intrinsic.min_content, intrinsic.max_content, 0.0, 0.0)
    };
    let inset_i = pb.inline_start + pb.inline_end;
    let inline_value = axis_value(s, mode, Axis::Columns);
    let width_auto = auto_or_stretch(inline_value) || inline_value.has_percentage();
    let height_auto = auto_or_stretch(axis_value(s, mode, Axis::Rows))
        || axis_value(s, mode, Axis::Rows).has_percentage();
    let preferred_i_raw = inline_value.resolve(None).filter(|v| v.is_finite());
    let preferred_i = preferred_i_raw
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .unwrap_or(0.0);
    let min_i_value = axis_min(s, mode, Axis::Columns);
    let min_i = min_i_value
        .resolve(None)
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .or_else(|| {
            min_i_value
                .is_auto_basis_calc()
                .then(|| min_i_value.calc_size_auto(0.0, inset_i, s.box_sizing, None))
        })
        .unwrap_or(0.0);
    let max_i_value = axis_max(s, mode, Axis::Columns);
    let max_i = max_i_value
        .resolve(None)
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .or_else(|| {
            max_i_value
                .is_auto_basis_calc()
                .then(|| max_i_value.calc_size_auto(f32::INFINITY, inset_i, s.box_sizing, None))
        })
        .unwrap_or(f32::INFINITY)
        .max(min_i);
    let (mut minc, mut maxc) = match inline_value {
        LengthPctAuto::MinContent => {
            let value = clamp(intrinsic_i_min, min_i, max_i);
            (value, value)
        }
        LengthPctAuto::MaxContent => {
            let value = clamp(intrinsic_i_max.max(intrinsic_i_min), min_i, max_i);
            (value, value)
        }
        _ if preferred_i_raw.is_some() => {
            let value = clamp(preferred_i, min_i, max_i);
            (value, value)
        }
        _ => {
            let minc = clamp(intrinsic_i_min.max(preferred_i), min_i, max_i);
            let maxc = clamp(intrinsic_i_max.max(preferred_i).max(minc), min_i, max_i);
            (minc, maxc)
        }
    };
    if is_table(ctx, id) {
        (minc, maxc) = (minc.max(intrinsic_i_min), maxc.max(intrinsic_i_min));
    }
    let ratio = crate::fc::replaced_oof::effective_ratio(s, ctx.boxes.meta(id))
        .filter(|v| v.is_finite() && *v > 0.0);
    let inset_b = pb.block_start + pb.block_end;
    let border_box = ratio_border_box(s);
    let block_value = axis_value(s, mode, Axis::Rows);
    // The trial of its row finds the height of an item that its content limits.
    let from_trial = has_limits && !orthogonal && has_block_limits(s);
    let preferred_b = block_value
        .resolve(block_basis)
        .filter(|v| v.is_finite() && !from_trial)
        .map(|v| content_size(s, v.max(0.0), inset_b));
    if let (Some(r), true, Some(b)) = (ratio, width_auto, preferred_b.or(stretched_b)) {
        let transferred =
            ratio_inline_from_block(r, b, inset_i, inset_b, mode.is_vertical(), border_box);
        minc = minc.max(transferred).min(max_i);
        maxc = maxc.max(transferred).max(minc).min(max_i);
    }
    let (mut minb, mut maxb) = match preferred_b {
        Some(v) => (v, v),
        None if orthogonal => (
            intrinsic_b_min.max(0.0),
            intrinsic_b_max.max(intrinsic_b_min).max(0.0),
        ),
        None if measure_block => {
            let inline = intrinsic.max_content;
            let block = probe_orthogonal_block(ctx, id, s, &measure_space, inline);
            let content_block = (block - pb.block_start - pb.block_end).max(0.0);
            (content_block, content_block)
        }
        None => ratio.map_or((0.0, 0.0), |r| {
            let block = |inline| {
                ratio_block_from_inline(r, inline, inset_i, inset_b, mode.is_vertical(), border_box)
            };
            (block(minc), block(maxc))
        }),
    };
    let min_b_value = axis_min(s, mode, Axis::Rows);
    let min_b = resolve_non_pct(min_b_value)
        .map(|v| content_size(s, v.max(0.0), inset_b))
        .or_else(|| {
            min_b_value
                .is_auto_basis_calc()
                .then(|| min_b_value.calc_size_auto(0.0, inset_b, s.box_sizing, None))
        })
        .unwrap_or(0.0);
    let max_b_value = axis_max(s, mode, Axis::Rows);
    let max_b = resolve_non_pct(max_b_value)
        .map(|v| content_size(s, v.max(0.0), inset_b))
        .or_else(|| {
            max_b_value
                .is_auto_basis_calc()
                .then(|| max_b_value.calc_size_auto(f32::INFINITY, inset_b, s.box_sizing, None))
        })
        .unwrap_or(f32::INFINITY)
        .max(min_b);
    minb = clamp(minb, min_b, max_b);
    maxb = clamp(maxb.max(minb), min_b, max_b);
    let edges_i = pb.inline_start + pb.inline_end + mi;
    let edges_b = pb.block_start + pb.block_end + mb;
    let scrolls = matches!(
        s.overflow_x,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    );
    let has_floor = |axis: Axis| scrolls || !auto_or_stretch(axis_min(s, mode, axis));
    let widens = is_table(ctx, id) && inline_value.is_auto_sizing() && !orthogonal;
    let widest_i = widens.then(|| {
        let widest = crate::fc::table::widest_item(ctx, id, &measure_space);
        widest.max(maxc) + edges_i
    });
    Contribution {
        widest_i,
        floor_i: (width_auto && has_floor(Axis::Columns)).then_some(min_i + edges_i),
        floor_b: (height_auto && has_floor(Axis::Rows)).then_some(min_b + edges_b),
        min_i: minc + edges_i,
        max_i: maxc + edges_i,
        min_b: minb + edges_b,
        max_b: maxb + edges_b,
        natural_b: None,
        inline_auto: width_auto,
        block_auto: height_auto,
        baseline_i: 0.0,
        zero_min_i: (width_auto && auto_or_stretch(axis_min(s, mode, Axis::Columns)))
            .then_some(edges_i),
        zero_min_b: (height_auto && auto_or_stretch(axis_min(s, mode, Axis::Rows)))
            .then_some(edges_b),
    }
}

pub(crate) fn axis_value(s: &BoxStyle, mode: WritingMode, axis: Axis) -> LengthPctAuto {
    match (mode.is_vertical(), axis) {
        (false, Axis::Columns) | (true, Axis::Rows) => s.width,
        (false, Axis::Rows) | (true, Axis::Columns) => s.height,
    }
}
pub(crate) fn axis_min(s: &BoxStyle, mode: WritingMode, axis: Axis) -> LengthPctAuto {
    match (mode.is_vertical(), axis) {
        (false, Axis::Columns) | (true, Axis::Rows) => s.min_width(),
        (false, Axis::Rows) | (true, Axis::Columns) => s.min_height(),
    }
}
pub(crate) fn axis_max(s: &BoxStyle, mode: WritingMode, axis: Axis) -> LengthPctAuto {
    match (mode.is_vertical(), axis) {
        (false, Axis::Columns) | (true, Axis::Rows) => s.max_width(),
        (false, Axis::Rows) | (true, Axis::Columns) => s.max_height(),
    }
}
pub(crate) fn resolve_non_pct(value: LengthPctAuto) -> Option<f32> {
    match value {
        LengthPctAuto::Px(v) => Some(v),
        LengthPctAuto::Calc { px, pct: 0.0 } => Some(px),
        _ => None,
    }
}

pub(super) fn transferred_inline_min(s: &BoxStyle, space: &ConstraintSpace) -> Option<f32> {
    let ratio = s.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0)?;
    let mode = s.writing_mode;
    let inline_value = axis_value(s, mode, Axis::Columns);
    if !matches!(
        inline_value,
        LengthPctAuto::Auto
            | LengthPctAuto::MinContent
            | LengthPctAuto::MaxContent
            | LengthPctAuto::FitContent
            | LengthPctAuto::CalcSize { .. }
    ) {
        return None;
    }
    let min_block = axis_min(s, mode, Axis::Rows)
        .resolve(space.pct_block)
        .filter(|v| v.is_finite())?;
    let p = s.padding().map(|v| v.resolve_or_zero(None).max(0.0));
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, s.direction);
    let inset_b = pb.block_start + pb.block_end;
    let content_min_b = content_size(s, min_block.max(0.0), inset_b);
    if content_min_b <= 0.0 {
        return None;
    }
    Some(inline_from_block(content_min_b, ratio, mode).max(0.0))
}
