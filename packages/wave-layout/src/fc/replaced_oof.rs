// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Replaced element sizing, out-of-flow positioning, and sticky constraints.

use crate::box_tree::BoxMetadata;
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate, OofStaticPosition};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentInit, FragmentPayload, StickyConstraint};
use crate::geometry::{
    Direction, IntrinsicSizes, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode,
};
use crate::style_extract::{BoxSizing, BoxStyle, LengthPctAuto, PositionKind};
use crate::{BoxId, FragmentId};

const DEFAULT_REPLACED_WIDTH: f32 = 300.0;
const DEFAULT_REPLACED_HEIGHT: f32 = 150.0;

#[derive(Clone, Copy, Debug)]
struct AxisInput {
    cb: f32,
    insets: [Option<f32>; 2],
    size: Option<f32>,
    margins: [Option<f32>; 2],
    static_offset: f32,
    inline: bool,
    reversed: bool,
}

/// Resolve a replaced element's border-box size from its style and natural dimensions.
pub fn resolve_replaced_size(
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
) -> PhysicalSize {
    let ratio = effective_ratio(style, meta);
    let natural = natural_replaced_size(meta.natural_width, meta.natural_height, ratio);
    let (extra_w, extra_h) = padding_border_extents(style, space.pct_inline);
    let (wb, hb) = if space.writing_mode.is_vertical() {
        (space.pct_block, space.pct_inline)
    } else {
        (space.pct_inline, space.pct_block)
    };
    let sizing = style.box_sizing;
    let spec_w = resolve_size(style.width, wb, extra_w, sizing);
    let spec_h = resolve_size(style.height, hb, extra_h, sizing);
    let (w, h) = match (spec_w, spec_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, ratio.map_or(natural.height, |r| w / r)),
        (None, Some(h)) => (ratio.map_or(natural.width, |r| h * r), h),
        (None, None) => (natural.width, natural.height),
    };
    let min_w = resolve_size(style.min_width, wb, extra_w, sizing);
    let max_w = resolve_size(style.max_width, wb, extra_w, sizing);
    let min_h = resolve_size(style.min_height, hb, extra_h, sizing);
    let max_h = resolve_size(style.max_height, hb, extra_h, sizing);
    let (content_w, content_h) =
        apply_replaced_constraints(w, h, min_w, max_w, min_h, max_h, ratio);
    PhysicalSize {
        width: content_w.max(0.0) + extra_w,
        height: content_h.max(0.0) + extra_h,
    }
}

/// Measure the intrinsic inline size of a replaced box.
pub fn measure_replaced(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> IntrinsicSizes {
    let Some(node) = ctx.boxes.get(box_id) else {
        return IntrinsicSizes::default();
    };
    let style = ctx.boxes.style_by_id(node.style_id);
    let meta = ctx.boxes.meta_of(node);
    let size = resolve_replaced_size(style, meta, space);
    let (ew, eh) = padding_border_extents(style, space.pct_inline);
    let (w, h) = ((size.width - ew).max(0.0), (size.height - eh).max(0.0));
    let inline = if space.writing_mode.is_vertical() {
        h
    } else {
        w
    };
    IntrinsicSizes {
        min_content: inline,
        max_content: inline,
    }
}

/// Lay out a replaced element as a leaf fragment at the resolved border-box size.
pub fn layout_replaced(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> FragmentId {
    let Some(node) = ctx.boxes.get(box_id) else {
        return ctx.fragments.alloc_fragment(FragmentInit::new(
            box_id,
            None,
            PhysicalRect::default(),
        ));
    };
    let style = ctx.boxes.style_by_id(node.style_id);
    let meta = ctx.boxes.meta_of(node);
    let size = if space.used_inline.is_some() || space.used_block.is_some() {
        used_replaced_size(style, meta, space)
    } else {
        resolve_replaced_size(style, meta, space)
    };
    let stacking = ctx.creates_stacking_context(box_id);
    let border_rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: size.width,
        height: size.height,
    };
    let m = style
        .margin
        .map(|v| v.resolve(space.pct_inline).unwrap_or(0.0));
    ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, node.node_id, border_rect)
            .padding(resolved_padding(style, space.pct_inline))
            .border(resolved_border(style))
            .margin(edges(m[0], m[1], m[2], m[3]))
            .baselines(Some(size.height), Some(size.height))
            .z_index(style.z_index)
            .stacking_context(stacking)
            .positioned(style.position != PositionKind::Static)
            .float(style.float != crate::style_extract::FloatSide::None),
    )
}

fn used_replaced_size(
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
) -> PhysicalSize {
    let mode = space.writing_mode;
    let (extra_w, extra_h) = padding_border_extents(style, space.pct_inline);
    let ratio = effective_ratio(style, meta);
    let natural = natural_replaced_size(meta.natural_width, meta.natural_height, ratio);
    let (content_w, content_h) = if mode.is_vertical() {
        (space.used_block, space.used_inline)
    } else {
        (space.used_inline, space.used_block)
    };
    let (w, h) = match (content_w, content_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, ratio.map_or(natural.height, |r| w / r)),
        (None, Some(h)) => (ratio.map_or(natural.width, |r| h * r), h),
        (None, None) => (natural.width, natural.height),
    };
    PhysicalSize {
        width: w.max(0.0) + extra_w,
        height: h.max(0.0) + extra_h,
    }
}

/// Lay out out-of-flow candidates against their containing block and append them to it.
pub fn layout_oof_candidates(
    ctx: &mut LayoutCtx<'_>,
    cb_fragment: FragmentId,
    cb_padding_rect: PhysicalRect,
    viewport: PhysicalSize,
    candidates: Vec<OofCandidate>,
) {
    let boxes = ctx.boxes;
    for candidate in candidates {
        let Some(node) = boxes.get(candidate.box_id) else {
            continue;
        };
        let style = boxes.style_by_id(node.style_id);
        let meta = *boxes.meta_of(node);
        let cb_box = ctx
            .fragments
            .get(cb_fragment)
            .map_or(candidate.box_id, |f| f.box_id);
        let cb = containing_block_for(
            ctx,
            candidate,
            cb_box,
            cb_fragment,
            cb_padding_rect,
            viewport,
        );
        let cb_w = cb.width.max(0.0);
        let cb_h = cb.height.max(0.0);
        let mode = style.writing_mode;
        let basis = Some(if mode.is_vertical() { cb_h } else { cb_w });
        let padding = resolved_padding(style, basis);
        let border = resolved_border(style);
        let extra_w = padding.left + padding.right + border.left + border.right;
        let extra_h = padding.top + padding.bottom + border.top + border.bottom;
        let margin = style.margin.map(|v| resolve_length(v, basis));
        let [top, right, bottom, left] = style.inset;
        let h_insets = [
            resolve_length(left, Some(cb_w)),
            resolve_length(right, Some(cb_w)),
        ];
        let v_insets = [
            resolve_length(top, Some(cb_h)),
            resolve_length(bottom, Some(cb_h)),
        ];
        let (sx, sy) = static_offsets(candidate.static_pos, mode);
        let horizontal = AxisInput {
            cb: cb_w,
            insets: h_insets,
            size: resolve_length(style.width, Some(cb_w))
                .map(|v| to_border_box(v.max(0.0), extra_w, style.box_sizing)),
            margins: [margin[3], margin[1]],
            static_offset: sx,
            inline: true,
            reversed: style.direction == Direction::Rtl,
        };
        let vertical = AxisInput {
            cb: cb_h,
            insets: v_insets,
            size: resolve_length(style.height, Some(cb_h))
                .map(|v| to_border_box(v.max(0.0), extra_h, style.box_sizing)),
            margins: [margin[0], margin[2]],
            static_offset: sy,
            inline: false,
            reversed: false,
        };
        let mut plan_w = plan_axis_size(&horizontal);
        let mut plan_h = plan_axis_size(&vertical);
        if plan_w.is_none() {
            let mut measure_space =
                ConstraintSpace::for_viewport(cb_w, cb_h, mode, style.direction, false);
            measure_space.pct_inline = Some(if mode.is_vertical() { cb_h } else { cb_w });
            measure_space.fixed_inline = Some(if mode.is_vertical() { cb_h } else { cb_w });
            let intrinsic = ctx.measure_intrinsic(candidate.box_id, &measure_space);
            let available = (cb_w
                - h_insets[0].unwrap_or(0.0)
                - h_insets[1].unwrap_or(0.0)
                - margin[3].unwrap_or(0.0)
                - margin[1].unwrap_or(0.0)
                - extra_w)
                .max(0.0);
            let shrink = intrinsic
                .min_content
                .max(intrinsic.max_content.min(available))
                .max(0.0);
            plan_w = Some(shrink + extra_w);
        }
        let ratio = style
            .aspect_ratio
            .or(meta.aspect_ratio)
            .filter(|r| r.is_finite() && *r > 0.0);
        if let Some(ratio) = ratio {
            if plan_w.is_some() && plan_h.is_none() {
                plan_h = plan_w.map(|w| w / ratio);
            } else if plan_h.is_some() && plan_w.is_none() {
                plan_w = plan_h.map(|h| h * ratio);
            }
        }
        let min_w = resolve_length(style.min_width, Some(cb_w))
            .map(|v| to_border_box(v.max(0.0), extra_w, style.box_sizing))
            .unwrap_or(0.0)
            .max(0.0);
        let max_w = resolve_length(style.max_width, Some(cb_w))
            .map(|v| to_border_box(v.max(0.0), extra_w, style.box_sizing))
            .unwrap_or(f32::INFINITY)
            .max(min_w);
        let min_h = resolve_length(style.min_height, Some(cb_h))
            .map(|v| to_border_box(v.max(0.0), extra_h, style.box_sizing))
            .unwrap_or(0.0)
            .max(0.0);
        let max_h = resolve_length(style.max_height, Some(cb_h))
            .map(|v| to_border_box(v.max(0.0), extra_h, style.box_sizing))
            .unwrap_or(f32::INFINITY)
            .max(min_h);
        plan_w = plan_w.map(|w| w.clamp(min_w, max_w));
        plan_h = plan_h.map(|h| h.clamp(min_h, max_h));
        let explicit_height = resolve_length(style.height, Some(cb_h)).is_some();
        let height_definite = explicit_height || (v_insets[0].is_some() && v_insets[1].is_some());
        let border_w =
            plan_w.unwrap_or((cb_w - margin[3].unwrap_or(0.0) - margin[1].unwrap_or(0.0)).max(0.0));
        let content_w = (border_w - extra_w).max(0.0);
        let content_h = plan_h.map(|h| (h - extra_h).max(0.0));
        let space = child_constraint_space(cb, style, content_w, content_h, height_definite);
        let frag_id = ctx.layout_child(candidate.box_id, &space, &mut ExclusionSpace::new());
        let frag = ctx.fragments.get(frag_id);
        let width = plan_w.unwrap_or_else(|| frag.map_or(0.0, |f| f.border_rect.width));
        let height = plan_h.unwrap_or_else(|| frag.map_or(0.0, |f| f.border_rect.height));
        let (hm_start, hm_end, h_pos) = solve_axis(&horizontal, width);
        let (vm_start, vm_end, v_pos) = solve_axis(&vertical, height);
        let rect = PhysicalRect {
            x: cb.x + h_pos,
            y: cb.y + v_pos,
            width,
            height,
        };
        if let Some(fragment) = ctx.fragments.get_mut(frag_id) {
            fragment.border_rect = rect;
            fragment.set_positioned(true);
        }
        ctx.fragments
            .set_margin(frag_id, edges(vm_start, hm_end, vm_end, hm_start));
        ctx.fragments.set_padding(frag_id, padding);
        ctx.fragments.set_border(frag_id, border);
        ctx.fragments.set_ink_overflow(frag_id, rect);
        ctx.fragments.append_child(cb_fragment, frag_id);
    }
}

/// Record resolved sticky insets on a fragment and return the stored constraint index.
pub fn record_sticky_constraint(
    ctx: &mut LayoutCtx<'_>,
    frag_id: FragmentId,
    style: &BoxStyle,
    cb_rect: PhysicalRect,
    scroll_container: Option<FragmentId>,
) {
    record_sticky_constraint_in(ctx, frag_id, style, cb_rect, None, scroll_container);
}

/// Record sticky insets together with the fragment that owns the containing block.
pub fn record_sticky_constraint_in(
    ctx: &mut LayoutCtx<'_>,
    frag_id: FragmentId,
    style: &BoxStyle,
    cb_rect: PhysicalRect,
    cb_fragment: Option<FragmentId>,
    scroll_container: Option<FragmentId>,
) {
    if ctx.fragments.get(frag_id).is_none() {
        return;
    }
    let width = cb_rect.width.max(0.0);
    let height = cb_rect.height.max(0.0);
    let [top, right, bottom, left] = style.inset;
    let constraint = StickyConstraint {
        top: resolve_length(top, Some(height)),
        right: resolve_length(right, Some(width)),
        bottom: resolve_length(bottom, Some(height)),
        left: resolve_length(left, Some(width)),
        containing_block: cb_rect,
        containing_block_fragment: cb_fragment,
        scroll_container_fragment: scroll_container,
    };
    let idx = ctx.fragments.push_sticky(constraint);
    if let Some(fragment) = ctx.fragments.get_mut(frag_id) {
        fragment.set_payload(FragmentPayload::Sticky(idx));
        fragment.set_positioned(true);
    }
}

fn resolve_length(value: LengthPctAuto, basis: Option<f32>) -> Option<f32> {
    let resolved = value.resolve(basis)?;
    resolved.is_finite().then_some(resolved)
}

fn resolve_size(
    value: LengthPctAuto,
    basis: Option<f32>,
    extra: f32,
    sizing: BoxSizing,
) -> Option<f32> {
    resolve_length(value, basis).map(|v| to_content_box(v.max(0.0), extra, sizing))
}

fn to_content_box(value: f32, extra: f32, sizing: BoxSizing) -> f32 {
    match sizing {
        BoxSizing::BorderBox => (value - extra).max(0.0),
        BoxSizing::ContentBox => value,
    }
}

fn to_border_box(value: f32, extra: f32, sizing: BoxSizing) -> f32 {
    match sizing {
        BoxSizing::BorderBox => value,
        BoxSizing::ContentBox => value + extra,
    }
}

fn edges(top: f32, right: f32, bottom: f32, left: f32) -> PhysicalEdges {
    PhysicalEdges {
        top,
        right,
        bottom,
        left,
    }
}

fn resolved_padding(style: &BoxStyle, basis: Option<f32>) -> PhysicalEdges {
    let [t, r, b, l] = style.padding.map(|v| v.resolve_or_zero(basis));
    edges(t, r, b, l)
}

fn resolved_border(style: &BoxStyle) -> PhysicalEdges {
    let [t, r, b, l] = style.border;
    edges(t, r, b, l)
}

fn padding_border_extents(style: &BoxStyle, basis: Option<f32>) -> (f32, f32) {
    let p = resolved_padding(style, basis);
    let b = resolved_border(style);
    (
        p.left + p.right + b.left + b.right,
        p.top + p.bottom + b.top + b.bottom,
    )
}

fn effective_ratio(style: &BoxStyle, meta: &BoxMetadata) -> Option<f32> {
    style
        .aspect_ratio
        .or(meta.aspect_ratio)
        .filter(|r| r.is_finite() && *r > 0.0)
}

fn natural_replaced_size(
    width: Option<f32>,
    height: Option<f32>,
    ratio: Option<f32>,
) -> PhysicalSize {
    let w = width.filter(|v| v.is_finite() && *v >= 0.0);
    let h = height.filter(|v| v.is_finite() && *v >= 0.0);
    let (w, h) = match (w, h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, ratio.map_or(DEFAULT_REPLACED_HEIGHT, |r| w / r)),
        (None, Some(h)) => (ratio.map_or(DEFAULT_REPLACED_WIDTH, |r| h * r), h),
        (None, None) => match ratio {
            Some(r) if r >= 2.0 => (DEFAULT_REPLACED_WIDTH, DEFAULT_REPLACED_WIDTH / r),
            Some(r) => (DEFAULT_REPLACED_HEIGHT * r, DEFAULT_REPLACED_HEIGHT),
            None => (DEFAULT_REPLACED_WIDTH, DEFAULT_REPLACED_HEIGHT),
        },
    };
    PhysicalSize {
        width: w,
        height: h,
    }
}

fn apply_replaced_constraints(
    w: f32,
    h: f32,
    min_w: Option<f32>,
    max_w: Option<f32>,
    min_h: Option<f32>,
    max_h: Option<f32>,
    ratio: Option<f32>,
) -> (f32, f32) {
    let (over_w, under_w) = (max_w.is_some_and(|m| w > m), min_w.is_some_and(|m| w < m));
    let (over_h, under_h) = (max_h.is_some_and(|m| h > m), min_h.is_some_and(|m| h < m));
    if !(over_w || under_w || over_h || under_h) {
        return (w, h);
    }
    let clamp = |v: f32, lo: Option<f32>, hi: Option<f32>| {
        lo.map_or(v, |m| v.max(m)).min(hi.unwrap_or(f32::INFINITY))
    };
    let (cw, ch) = (clamp(w, min_w, max_w), clamp(h, min_h, max_h));
    if (over_w || under_w) && (over_h || under_h) {
        return (cw, ch);
    }
    let ratio = if w > 0.0 && h > 0.0 {
        Some(w / h)
    } else {
        ratio
    };
    if over_w || under_w {
        let nh = ratio.map_or(h, |r| {
            if under_w {
                (cw / r).min(max_h.unwrap_or(f32::INFINITY))
            } else {
                (cw / r).max(min_h.unwrap_or(0.0))
            }
        });
        (cw, nh)
    } else {
        let nw = ratio.map_or(w, |r| {
            if under_h {
                (ch * r).min(max_w.unwrap_or(f32::INFINITY))
            } else {
                (ch * r).max(min_w.unwrap_or(0.0))
            }
        });
        (nw, ch)
    }
}

fn child_constraint_space(
    cb: PhysicalRect,
    style: &BoxStyle,
    content_w: f32,
    content_h: Option<f32>,
    height_definite: bool,
) -> ConstraintSpace {
    let mode = style.writing_mode;
    let content_w = content_w.max(0.0);
    let content_h_avail = content_h.unwrap_or(cb.height).max(0.0);
    let (inline, block) = if mode.is_vertical() {
        (content_h_avail, content_w)
    } else {
        (content_w, content_h_avail)
    };
    let mut space =
        ConstraintSpace::for_viewport(cb.width, cb.height, mode, style.direction, false);
    space.available = crate::geometry::LogicalSize { inline, block };
    space.pct_inline = Some(inline);
    space.pct_block = height_definite.then_some(block);
    space.fixed_inline = Some(inline);
    space.fixed_block = height_definite.then_some(block);
    space.used_inline = if mode.is_vertical() {
        height_definite.then_some(inline)
    } else {
        Some(inline)
    };
    space.used_block = if mode.is_vertical() {
        Some(block)
    } else {
        height_definite.then_some(block)
    };
    space.is_new_bfc = true;
    space
}

fn plan_axis_size(input: &AxisInput) -> Option<f32> {
    if let Some(size) = input.size {
        return Some(size.max(0.0));
    }
    let (Some(start), Some(end)) = (input.insets[0], input.insets[1]) else {
        return None;
    };
    let ms = input.margins[0].unwrap_or(0.0);
    let me = input.margins[1].unwrap_or(0.0);
    Some((input.cb - start - end - ms - me).max(0.0))
}

fn solve_axis(input: &AxisInput, final_size: f32) -> (f32, f32, f32) {
    let size = final_size.max(0.0);
    let [start, end] = input.insets;
    let [ms, me] = input.margins;
    let both = start.is_some() && end.is_some();
    let (margin_start, margin_end) = if !both || input.size.is_none() {
        (ms.unwrap_or(0.0), me.unwrap_or(0.0))
    } else {
        let free = input.cb - start.unwrap_or(0.0) - end.unwrap_or(0.0) - size;
        match (ms, me) {
            (Some(a), Some(b)) => (a, b),
            (None, None) if free < 0.0 && input.inline && input.reversed => (free, 0.0),
            (None, None) if free < 0.0 && input.inline => (0.0, free),
            (None, None) => (free / 2.0, free / 2.0),
            (None, Some(b)) => (free - b, b),
            (Some(a), None) => (a, free - a),
        }
    };
    let over = both && input.size.is_some() && ms.is_some() && me.is_some();
    let position = match (start, end) {
        (Some(_), Some(e)) if over && input.reversed => input.cb - e - margin_end - size,
        (Some(s), _) => s + margin_start,
        (None, Some(e)) => input.cb - e - margin_end - size,
        (None, None) => input.static_offset + margin_start,
    };
    (margin_start, margin_end, position)
}

fn static_offsets(pos: OofStaticPosition, mode: WritingMode) -> (f32, f32) {
    if mode.is_vertical() {
        (pos.block_offset, pos.inline_offset)
    } else {
        (pos.inline_offset, pos.block_offset)
    }
}

fn local_padding_rect(ctx: &LayoutCtx<'_>, fragment: FragmentId) -> Option<PhysicalRect> {
    let f = ctx.fragments.get(fragment)?;
    let border = f.border(ctx.fragments);
    let padding = f.padding_rect(ctx.fragments);
    Some(PhysicalRect {
        x: border.left,
        y: border.top,
        width: padding.width,
        height: padding.height,
    })
}

fn containing_block_for(
    ctx: &LayoutCtx<'_>,
    candidate: OofCandidate,
    cb_box: BoxId,
    cb_fragment: FragmentId,
    cb_padding_rect: PhysicalRect,
    viewport: PhysicalSize,
) -> PhysicalRect {
    if !candidate.is_fixed {
        if candidate.inline_cb_owner == Some(cb_box) {
            if let Some(rect) = candidate.static_pos.inline_cb_rect {
                return rect;
            }
        }
        return cb_padding_rect;
    }
    let mut current = ctx.boxes.get(candidate.box_id).and_then(|b| b.parent);
    while let Some(ancestor) = current {
        let Some(node) = ctx.boxes.get(ancestor) else {
            break;
        };
        let style = ctx.boxes.style_by_id(node.style_id);
        if style.is_fixed_cb() {
            let rect = ctx
                .fragments
                .get(cb_fragment)
                .filter(|f| f.box_id == ancestor)
                .and_then(|_| local_padding_rect(ctx, cb_fragment));
            return rect.unwrap_or(cb_padding_rect);
        }
        current = node.parent;
    }
    PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: viewport.width,
        height: viewport.height,
    }
}

#[cfg(test)]
mod tests;
