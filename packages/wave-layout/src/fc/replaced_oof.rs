// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Replaced element sizing, out-of-flow positioning, and sticky constraints.

use crate::box_tree::{BoxKind, BoxMetadata};
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate, OofStaticPosition};
use crate::fc::block::ratio_border_box;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentInit, FragmentPayload, StickyConstraint};
use crate::geometry::{
    Direction, IntrinsicSizes, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode,
};
use crate::style_extract::{BoxSizing, BoxStyle, LengthPctAuto, OverflowMode, PositionKind};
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
    reversed: bool,
}

/// Resolve a replaced element's border-box size from its style and natural dimensions.
pub fn resolve_replaced_size(
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
) -> PhysicalSize {
    resolve_replaced_size_inner(style, meta, space, true)
}

fn resolve_replaced_size_inner(
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
    shrink: bool,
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
    let border_box = ratio_border_box(style);
    let spec_w = resolve_size(style.width, wb, extra_w, sizing);
    let spec_h = resolve_size(style.height, hb, extra_h, sizing);
    let (mut w, mut h) = match (spec_w, spec_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (
            w,
            ratio.map_or(natural.height, |r| {
                ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)
            }),
        ),
        (None, Some(h)) => (
            ratio.map_or(natural.width, |r| {
                ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)
            }),
            h,
        ),
        (None, None) => (natural.width, natural.height),
    };
    let min_w = resolve_size(style.min_width, wb, extra_w, sizing);
    let max_w = resolve_size(style.max_width, wb, extra_w, sizing);
    let min_h = resolve_size(style.min_height, hb, extra_h, sizing);
    let max_h = resolve_size(style.max_height, hb, extra_h, sizing);
    if shrink {
        (w, h) = shrink_replaced_inline(
            style,
            space,
            meta,
            spec_w,
            spec_h,
            ratio,
            extra_w,
            extra_h,
            border_box,
            min_w,
            (w, h),
        );
    }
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
    let size = resolve_replaced_size_inner(style, meta, space, false);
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
    style.resolve_deferred_transform(size.width, size.height);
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
    let border_box = ratio_border_box(style);
    let natural = natural_replaced_size(meta.natural_width, meta.natural_height, ratio);
    let (content_w, content_h) = if mode.is_vertical() {
        (space.used_block, space.used_inline)
    } else {
        (space.used_inline, space.used_block)
    };
    let (w, h) = match (content_w, content_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (
            w,
            ratio.map_or(natural.height, |r| {
                ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)
            }),
        ),
        (None, Some(h)) => (
            ratio.map_or(natural.width, |r| {
                ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)
            }),
            h,
        ),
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
    let mut pending = candidates;
    let mut next = 0usize;
    while next < pending.len() {
        let candidate = pending[next];
        next += 1;
        let Some(node) = boxes.get(candidate.box_id) else {
            continue;
        };
        let style = boxes.style_by_id(node.style_id);
        let meta = *boxes.meta_of(node);
        let kind = node.kind;
        let cb_box = ctx
            .fragments
            .get(cb_fragment)
            .map_or(candidate.box_id, |f| f.box_id);
        let cb_is_fixed_cb = ctx.boxes.root() == Some(cb_box)
            || ctx
                .boxes
                .style(cb_box)
                .is_some_and(|style| style.is_fixed_cb());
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
        let cb_direction = boxes
            .style(cb_box)
            .map_or(Direction::Ltr, |style| style.direction);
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
        let horizontal_reversed = match mode {
            WritingMode::HorizontalTb => cb_direction == Direction::Rtl,
            WritingMode::VerticalRl | WritingMode::SidewaysRl => true,
            WritingMode::VerticalLr | WritingMode::SidewaysLr => false,
        };
        let vertical_reversed = match mode {
            WritingMode::HorizontalTb => false,
            _ => cb_direction == Direction::Rtl,
        };
        let mut horizontal = AxisInput {
            cb: cb_w,
            insets: h_insets,
            size: resolve_length(style.width, Some(cb_w))
                .map(|v| to_border_box(v.max(0.0), extra_w, style.box_sizing)),
            margins: [margin[3], margin[1]],
            static_offset: sx,
            reversed: horizontal_reversed,
        };
        let mut vertical = AxisInput {
            cb: cb_h,
            insets: v_insets,
            size: resolve_length(style.height, Some(cb_h))
                .map(|v| to_border_box(v.max(0.0), extra_h, style.box_sizing)),
            margins: [margin[0], margin[2]],
            static_offset: sy,
            reversed: vertical_reversed,
        };
        let spec_w = resolve_size(style.width, Some(cb_w), extra_w, style.box_sizing);
        let spec_h = resolve_size(style.height, Some(cb_h), extra_h, style.box_sizing);
        let ratio = effective_ratio(style, &meta);
        let border_box = ratio_border_box(style);
        let (pref_w, pref_h) = match ratio {
            Some(r) => match (spec_w, spec_h) {
                (Some(w), Some(h)) => (Some(w), Some(h)),
                (Some(w), None) => (
                    Some(w),
                    Some(ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)),
                ),
                (None, Some(h)) => (
                    Some(ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)),
                    Some(h),
                ),
                (None, None) => (None, None),
            },
            None => (spec_w, spec_h),
        };
        let mut content_w =
            pref_w.or_else(|| stretch_content(cb_w, h_insets, margin[3], margin[1], extra_w));
        let mut content_h =
            pref_h.or_else(|| stretch_content(cb_h, v_insets, margin[0], margin[2], extra_h));
        let both_auto = spec_w.is_none() && spec_h.is_none();
        if ratio.is_some() && both_auto {
            if mode.is_vertical() {
                if let Some(h) = stretch_content(cb_h, v_insets, margin[0], margin[2], extra_h) {
                    content_h = Some(h);
                    content_w = None;
                }
            } else if let Some(w) = stretch_content(cb_w, h_insets, margin[3], margin[1], extra_w) {
                content_w = Some(w);
                content_h = None;
            }
        }
        let min_w = resolve_size(style.min_width, Some(cb_w), extra_w, style.box_sizing)
            .unwrap_or(0.0)
            .max(0.0);
        let max_w = resolve_size(style.max_width, Some(cb_w), extra_w, style.box_sizing)
            .unwrap_or(f32::INFINITY)
            .max(min_w);
        let min_h = resolve_size(style.min_height, Some(cb_h), extra_h, style.box_sizing)
            .unwrap_or(0.0)
            .max(0.0);
        let max_h = resolve_size(style.max_height, Some(cb_h), extra_h, style.box_sizing)
            .unwrap_or(f32::INFINITY)
            .max(min_h);
        let (eff_min_w, eff_max_w, eff_min_h, eff_max_h) = match ratio {
            Some(r) => {
                let min_w_from_h = if min_h > 0.0 {
                    ratio_content_w_from_h(r, min_h, extra_w, extra_h, border_box)
                } else {
                    0.0
                };
                let min_h_from_w = if min_w > 0.0 {
                    ratio_content_h_from_w(r, min_w, extra_w, extra_h, border_box)
                } else {
                    0.0
                };
                let min_w_eff = min_w.max(min_w_from_h.min(max_w));
                let max_w_eff = max_w
                    .min(ratio_content_w_from_h(r, max_h, extra_w, extra_h, border_box).max(min_w));
                let min_h_eff = min_h.max(min_h_from_w.min(max_h));
                let max_h_eff = max_h
                    .min(ratio_content_h_from_w(r, max_w, extra_w, extra_h, border_box).max(min_h));
                (
                    min_w_eff,
                    max_w_eff.max(min_w_eff),
                    min_h_eff,
                    max_h_eff.max(min_h_eff),
                )
            }
            None => (min_w, max_w, min_h, max_h),
        };
        if let Some(w) = content_w {
            content_w = Some(w.clamp(eff_min_w, eff_max_w));
        }
        if let Some(h) = content_h {
            content_h = Some(h.clamp(eff_min_h, eff_max_h));
        }
        if let Some(r) = ratio {
            if content_w.is_some() && content_h.is_none() {
                content_h = content_w.map(|w| {
                    ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)
                        .clamp(eff_min_h, eff_max_h)
                });
            } else if content_h.is_some() && content_w.is_none() {
                content_w = content_h.map(|h| {
                    ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)
                        .clamp(eff_min_w, eff_max_w)
                });
            }
        }
        if content_w.is_none() {
            let mut measure_space =
                ConstraintSpace::for_viewport(cb_w, cb_h, mode, style.direction, false);
            measure_space.pct_inline = Some(if mode.is_vertical() { cb_h } else { cb_w });
            measure_space.fixed_inline = Some(if mode.is_vertical() { cb_h } else { cb_w });
            let intrinsic = ctx.measure_intrinsic(candidate.box_id, &measure_space);
            let available = if mode.is_vertical() {
                (cb_h
                    - v_insets[0].unwrap_or(0.0)
                    - v_insets[1].unwrap_or(0.0)
                    - margin[0].unwrap_or(0.0)
                    - margin[2].unwrap_or(0.0)
                    - extra_h)
                    .max(0.0)
            } else {
                (cb_w
                    - h_insets[0].unwrap_or(0.0)
                    - h_insets[1].unwrap_or(0.0)
                    - margin[3].unwrap_or(0.0)
                    - margin[1].unwrap_or(0.0)
                    - extra_w)
                    .max(0.0)
            };
            let shrink = intrinsic
                .min_content
                .max(intrinsic.max_content.min(available))
                .max(0.0);
            let vertical_ratio = mode.is_vertical() && ratio.is_some() && both_auto;
            if vertical_ratio {
                let h = shrink.clamp(eff_min_h, eff_max_h);
                content_h = Some(h);
                content_w = ratio.map(|r| {
                    ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)
                        .clamp(eff_min_w, eff_max_w)
                });
            } else {
                content_w = Some(shrink.clamp(eff_min_w, eff_max_w));
            }
            if !vertical_ratio && content_h.is_none() {
                if let Some(r) = ratio {
                    content_h = content_w.map(|w| {
                        ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)
                            .clamp(eff_min_h, eff_max_h)
                    });
                }
            }
        }
        let border_w = content_w.map(|w| (w + extra_w).max(0.0));
        let border_h = content_h.map(|h| (h + extra_h).max(0.0));
        let block_stretched = v_insets[0].is_some() && v_insets[1].is_some();
        let ratio_auto_block = !mode.is_vertical()
            && kind != BoxKind::Replaced
            && style.height.is_auto()
            && ratio.is_some()
            && !block_stretched
            && spec_h.is_none();
        let height_definite = content_h.is_some() && !ratio_auto_block;
        let used_content_h = if ratio_auto_block { None } else { content_h };
        let content_w_value = content_w.unwrap_or(0.0);
        let space =
            child_constraint_space(cb, style, content_w_value, used_content_h, height_definite);
        let oof_before = ctx.oof_candidates.len();
        let frag_id = ctx.layout_child(candidate.box_id, &space, &mut ExclusionSpace::new());
        if cb_is_fixed_cb && ctx.oof_candidates.len() > oof_before {
            pending.extend(ctx.oof_candidates.drain(oof_before..));
        }
        let frag = ctx.fragments.get(frag_id);
        let width = border_w.unwrap_or_else(|| frag.map_or(0.0, |f| f.border_rect.width));
        let height = if ratio_auto_block {
            frag.map_or(0.0, |f| f.border_rect.height)
        } else {
            border_h.unwrap_or_else(|| frag.map_or(0.0, |f| f.border_rect.height))
        };
        horizontal.size = horizontal.size.or(border_w);
        vertical.size = vertical.size.or(if ratio_auto_block {
            Some(height)
        } else {
            border_h
        });
        let viewport_fixed = candidate.is_fixed && ctx.boxes.root() == Some(cb_box);
        let (hm_start, hm_end, h_pos) = solve_axis(&horizontal, width);
        let (vm_start, vm_end, v_pos) = solve_axis(&vertical, height);
        let (ancestor_x, ancestor_y) = oof_ancestor_offset(ctx, candidate.box_id, cb_fragment);
        let mut x = cb.x + h_pos;
        let mut y = cb.y + v_pos;
        if h_insets[0].is_none() && h_insets[1].is_none() {
            x += ancestor_x;
        }
        if v_insets[0].is_none() && v_insets[1].is_none() {
            y += ancestor_y;
        }
        let rect = PhysicalRect {
            x,
            y,
            width,
            height,
        };
        if let Some(fragment) = ctx.fragments.get_mut(frag_id) {
            fragment.border_rect = rect;
            fragment.set_positioned(true);
            fragment.set_fixed_position(viewport_fixed);
        }
        ctx.fragments
            .set_margin(frag_id, edges(vm_start, hm_end, vm_end, hm_start));
        ctx.fragments.set_padding(frag_id, padding);
        ctx.fragments.set_border(frag_id, border);
        ctx.fragments.set_ink_overflow(frag_id, rect);
        ctx.fragments.append_child(cb_fragment, frag_id);
    }
}

fn oof_ancestor_offset(ctx: &LayoutCtx<'_>, box_id: BoxId, cb_fragment: FragmentId) -> (f32, f32) {
    let mut current = ctx.boxes.get(box_id).and_then(|node| node.parent);
    while let Some(ancestor) = current {
        let Some(node) = ctx.boxes.get(ancestor) else {
            break;
        };
        let style = ctx.boxes.style_by_id(node.style_id);
        let is_oof = matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
        let frag = node
            .node_id
            .and_then(|node_id| ctx.fragments.fragments_for_node(node_id).first().copied());
        if is_oof {
            if let Some(frag) = frag {
                if frag == cb_fragment {
                    return (0.0, 0.0);
                }
                return fragment_origin_to(ctx, frag, cb_fragment);
            }
        }
        current = node.parent;
    }
    (0.0, 0.0)
}

fn fragment_origin_to(
    ctx: &LayoutCtx<'_>,
    mut fragment: FragmentId,
    stop: FragmentId,
) -> (f32, f32) {
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    while fragment != stop {
        let Some(node) = ctx.fragments.get(fragment) else {
            break;
        };
        x += node.border_rect.x;
        y += node.border_rect.y;
        let Some(parent) = node.parent else {
            break;
        };
        fragment = parent;
    }
    (x, y)
}

/// Refresh a sticky constraint after its containing block fragment is attached.
pub fn refresh_sticky_constraint(
    ctx: &mut LayoutCtx<'_>,
    frag_id: FragmentId,
    cb_fragment: FragmentId,
) {
    let Some(fragment) = ctx.fragments.get(frag_id) else {
        return;
    };
    let Some(style) = ctx.boxes.style(fragment.box_id).cloned() else {
        return;
    };
    let cb_rect = ctx
        .fragments
        .get(cb_fragment)
        .map_or(PhysicalRect::default(), |cb| {
            let border = cb.border(ctx.fragments);
            let padding = cb.padding_rect(ctx.fragments);
            PhysicalRect {
                x: border.left,
                y: border.top,
                width: padding.width,
                height: padding.height,
            }
        });
    record_sticky_constraint_in(ctx, frag_id, &style, cb_rect, Some(cb_fragment), None);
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
    let Some(fragment) = ctx.fragments.get(frag_id) else {
        return;
    };
    let box_id = fragment.box_id;
    let kind = ctx.boxes.get(box_id).map(|node| node.kind);
    let table_part = matches!(
        kind,
        Some(BoxKind::TableCell | BoxKind::Table | BoxKind::TableRow)
    );
    let vertical = ancestor_scroll_container(ctx, box_id, false).or(scroll_container);
    let horizontal = if table_part {
        vertical
    } else {
        ancestor_scroll_container(ctx, box_id, true)
    };
    let cb_box = cb_fragment
        .and_then(|id| ctx.fragments.get(id))
        .map(|fragment| fragment.box_id);
    let cb_style = cb_box.and_then(|id| ctx.boxes.style(id));
    let cb_mode = cb_style.map_or(style.writing_mode, |s| s.writing_mode);
    let cb_dir = cb_style.map_or(style.direction, |s| s.direction);
    let port_h = scrollport_axis_size(ctx, box_id, vertical, false, cb_rect);
    let port_w = scrollport_axis_size(ctx, box_id, horizontal, true, cb_rect);
    let [top, right, bottom, left] = style.inset;
    let mut top = resolve_length(top, port_h);
    let mut bottom = resolve_length(bottom, port_h);
    let mut right = resolve_length(right, port_w);
    let mut left = resolve_length(left, port_w);
    let size = (fragment.border_rect.width, fragment.border_rect.height);
    if vertical.is_some() {
        adjust_overconstrained_axis(
            &mut top,
            &mut bottom,
            port_h,
            size.1,
            cb_mode,
            cb_dir,
            false,
        );
    }
    if horizontal.is_some() {
        adjust_overconstrained_axis(&mut left, &mut right, port_w, size.0, cb_mode, cb_dir, true);
    }
    let constraint = StickyConstraint {
        top,
        right,
        bottom,
        left,
        containing_block: cb_rect,
        containing_block_fragment: if table_part { cb_fragment } else { horizontal },
        scroll_container_fragment: vertical,
    };
    let idx = ctx.fragments.push_sticky(constraint);
    if let Some(fragment) = ctx.fragments.get_mut(frag_id) {
        fragment.set_payload(FragmentPayload::Sticky(idx));
        fragment.set_positioned(true);
    }
}

fn box_fragment(ctx: &LayoutCtx<'_>, box_id: BoxId) -> Option<FragmentId> {
    let node = ctx.boxes.get(box_id)?;
    let node_id = node.node_id?;
    ctx.fragments.fragments_for_node(node_id).first().copied()
}

fn ancestor_scroll_container(
    ctx: &LayoutCtx<'_>,
    box_id: BoxId,
    horizontal: bool,
) -> Option<FragmentId> {
    let mut current = ctx.boxes.get(box_id).and_then(|node| node.parent);
    while let Some(ancestor) = current {
        let Some(node) = ctx.boxes.get(ancestor) else {
            break;
        };
        let style = ctx.boxes.style_by_id(node.style_id);
        if ancestor_clips_axis(ctx, node, style, horizontal) {
            if let Some(fragment) = box_fragment(ctx, ancestor) {
                return Some(fragment);
            }
        }
        current = containing_block_parent(ctx, node.parent, style);
    }
    ctx.fragments.root()
}

fn ancestor_clips_axis(
    ctx: &LayoutCtx<'_>,
    node: &crate::box_tree::BoxNode,
    style: &BoxStyle,
    horizontal: bool,
) -> bool {
    let overflow = if horizontal {
        style.overflow_x
    } else {
        style.overflow_y
    };
    if body_overflow_propagates(ctx, node) {
        return false;
    }
    matches!(
        overflow,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    )
}

fn body_overflow_propagates(ctx: &LayoutCtx<'_>, node: &crate::box_tree::BoxNode) -> bool {
    let (Some(node_id), Some(doc), Some(parent)) = (node.node_id, ctx.doc, node.parent) else {
        return false;
    };
    if !doc
        .element(node_id)
        .is_some_and(|el| &*el.local_name == "body")
    {
        return false;
    }
    let Some(parent_node) = ctx.boxes.get(parent) else {
        return false;
    };
    let parent_is_root = Some(parent) == ctx.boxes.root()
        || parent_node
            .node_id
            .and_then(|id| doc.element(id))
            .is_some_and(|el| &*el.local_name == "html");
    if !parent_is_root {
        return false;
    }
    let parent_style = ctx.boxes.style_by_id(parent_node.style_id);
    parent_style.overflow_x == OverflowMode::Visible
        && parent_style.overflow_y == OverflowMode::Visible
}

fn containing_block_parent(
    ctx: &LayoutCtx<'_>,
    parent: Option<BoxId>,
    style: &BoxStyle,
) -> Option<BoxId> {
    match style.position {
        PositionKind::Fixed => nearest_cb_ancestor(ctx, parent, BoxStyle::is_fixed_cb),
        PositionKind::Absolute => nearest_cb_ancestor(ctx, parent, BoxStyle::is_abs_cb),
        _ => parent,
    }
}

fn nearest_cb_ancestor(
    ctx: &LayoutCtx<'_>,
    mut current: Option<BoxId>,
    establishes: impl Fn(&BoxStyle) -> bool,
) -> Option<BoxId> {
    while let Some(id) = current {
        let node = ctx.boxes.get(id)?;
        if establishes(ctx.boxes.style_by_id(node.style_id)) {
            return Some(id);
        }
        current = node.parent;
    }
    None
}

fn scrollport_axis_size(
    ctx: &LayoutCtx<'_>,
    box_id: BoxId,
    container: Option<FragmentId>,
    horizontal: bool,
    cb_rect: PhysicalRect,
) -> Option<f32> {
    let fallback = if horizontal {
        cb_rect.width.max(0.0)
    } else {
        cb_rect.height.max(0.0)
    };
    let Some(scroll) = container else {
        if ctx
            .boxes
            .get(box_id)
            .is_some_and(|node| node.parent.is_none())
        {
            if let Some(doc) = ctx.doc {
                let viewport = doc.viewport();
                return Some(if horizontal {
                    viewport.width
                } else {
                    viewport.height
                });
            }
        }
        return Some(fallback);
    };
    if Some(scroll) == ctx.fragments.root() {
        if let Some(doc) = ctx.doc {
            let viewport = doc.viewport();
            return Some(if horizontal {
                viewport.width
            } else {
                viewport.height
            });
        }
    }
    let Some(fragment) = ctx.fragments.get(scroll) else {
        return Some(fallback);
    };
    if !fragment.clips_overflow() {
        return Some(fallback);
    }
    let border = fragment.border(ctx.fragments);
    let padding = fragment.padding(ctx.fragments);
    let content = if horizontal {
        fragment.border_rect.width - border.left - border.right - padding.left - padding.right
    } else {
        fragment.border_rect.height - border.top - border.bottom - padding.top - padding.bottom
    };
    if content > 0.0 {
        return Some(content);
    }
    styled_content_axis(ctx, fragment.box_id, horizontal).or(Some(fallback))
}

fn styled_content_axis(ctx: &LayoutCtx<'_>, box_id: BoxId, horizontal: bool) -> Option<f32> {
    let style = ctx.boxes.style(box_id)?;
    let padding = resolved_padding(style, None);
    let border = resolved_border(style);
    let (value, extra, border_extra) = if horizontal {
        (
            absolute_length(style.width),
            padding.left + padding.right,
            border.left + border.right,
        )
    } else {
        (
            absolute_length(style.height),
            padding.top + padding.bottom,
            border.top + border.bottom,
        )
    };
    let value = value?;
    let border_box = to_border_box(value.max(0.0), extra + border_extra, style.box_sizing);
    Some((border_box - extra - border_extra).max(0.0))
}

fn adjust_overconstrained_axis(
    start: &mut Option<f32>,
    end: &mut Option<f32>,
    port: Option<f32>,
    size: f32,
    mode: WritingMode,
    dir: Direction,
    horizontal: bool,
) {
    let (Some(start_value), Some(end_value), Some(port)) = (*start, *end, port) else {
        return;
    };
    if size <= 0.0 || port <= 0.0 || port - start_value - end_value >= size {
        return;
    }
    if axis_start_is_physical_end(mode, dir, horizontal) {
        let reduced = port - end_value - size;
        *start = Some(reduced.min(start_value));
    } else {
        let reduced = port - start_value - size;
        *end = Some(reduced.min(end_value));
    }
}

fn axis_start_is_physical_end(mode: WritingMode, dir: Direction, horizontal: bool) -> bool {
    if horizontal {
        match mode {
            WritingMode::HorizontalTb => dir == Direction::Rtl,
            WritingMode::VerticalRl | WritingMode::SidewaysRl => true,
            WritingMode::VerticalLr | WritingMode::SidewaysLr => false,
        }
    } else {
        match mode {
            WritingMode::HorizontalTb => false,
            _ => dir == Direction::Rtl,
        }
    }
}

fn absolute_length(value: LengthPctAuto) -> Option<f32> {
    match value {
        LengthPctAuto::Calc { px, pct } if pct == 0.0 => Some(px),
        _ => value.resolve(None),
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
    if meta.is_form_control && style.aspect_ratio.is_none() {
        return None;
    }
    let natural = meta.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0);
    let specified = style.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0);
    if style.aspect_ratio_auto() {
        let zero_axis = meta.natural_width.is_some_and(|v| v <= 0.0)
            || meta.natural_height.is_some_and(|v| v <= 0.0);
        let ratio_only = meta.natural_width.is_none()
            && meta.natural_height.is_none()
            && meta.aspect_ratio.is_some();
        if meta.has_natural_size || zero_axis || ratio_only {
            natural.or(specified)
        } else {
            specified
        }
    } else {
        specified.or(natural)
    }
}

fn ratio_content_w_from_h(
    ratio: f32,
    content_h: f32,
    extra_w: f32,
    extra_h: f32,
    border_box: bool,
) -> f32 {
    if border_box {
        ((content_h + extra_h) * ratio - extra_w).max(0.0)
    } else {
        content_h * ratio
    }
}

fn ratio_content_h_from_w(
    ratio: f32,
    content_w: f32,
    extra_w: f32,
    extra_h: f32,
    border_box: bool,
) -> f32 {
    if border_box {
        ((content_w + extra_w) / ratio - extra_h).max(0.0)
    } else {
        content_w / ratio
    }
}

#[allow(clippy::too_many_arguments)]
fn shrink_replaced_inline(
    style: &BoxStyle,
    space: &ConstraintSpace,
    meta: &BoxMetadata,
    spec_w: Option<f32>,
    spec_h: Option<f32>,
    ratio: Option<f32>,
    extra_w: f32,
    extra_h: f32,
    border_box: bool,
    min_w: Option<f32>,
    (mut w, mut h): (f32, f32),
) -> (f32, f32) {
    let authored_width = spec_w.is_some()
        || (spec_h.is_some() && ratio.is_some())
        || (meta.has_natural_size && !meta.is_form_control)
        || authored_canvas_natural_size(style, meta);
    if authored_width || space.writing_mode.is_vertical() {
        return (w, h);
    }
    let margin = style
        .margin
        .map(|v| v.resolve(space.pct_inline).unwrap_or(0.0));
    let available = (space.available.inline - margin[1] - margin[3]).max(0.0);
    if available <= 0.0 || w + extra_w <= available + 1e-4 {
        return (w, h);
    }
    let clamped = (available - extra_w).max(0.0).max(min_w.unwrap_or(0.0));
    if clamped >= w {
        return (w, h);
    }
    w = clamped;
    if spec_h.is_none() {
        if let Some(r) = ratio {
            h = ratio_content_h_from_w(r, w, extra_w, extra_h, border_box);
        }
    }
    (w, h)
}

fn authored_canvas_natural_size(style: &BoxStyle, meta: &BoxMetadata) -> bool {
    style.width.is_auto()
        && style.height.is_auto()
        && meta.natural_width == Some(DEFAULT_REPLACED_WIDTH)
        && meta.natural_height == Some(DEFAULT_REPLACED_HEIGHT)
}

fn natural_replaced_size(
    width: Option<f32>,
    height: Option<f32>,
    ratio: Option<f32>,
) -> PhysicalSize {
    let w = width.filter(|v| v.is_finite() && *v >= 0.0);
    let h = height.filter(|v| v.is_finite() && *v >= 0.0);
    let (w, h) = match (w, h) {
        (Some(w), Some(h)) if h == 0.0 && w > 0.0 => match ratio {
            Some(r) => (w, w / r),
            None => (w, h),
        },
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

fn stretch_content(
    cb: f32,
    insets: [Option<f32>; 2],
    margin_start: Option<f32>,
    margin_end: Option<f32>,
    extra: f32,
) -> Option<f32> {
    let (Some(start), Some(end)) = (insets[0], insets[1]) else {
        return None;
    };
    Some(
        (cb - start - end - margin_start.unwrap_or(0.0) - margin_end.unwrap_or(0.0) - extra)
            .max(0.0),
    )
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
            (None, None) if free < 0.0 && input.reversed => (free, 0.0),
            (None, None) if free < 0.0 => (0.0, free),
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
        (None, None) if input.reversed => input.cb - input.static_offset - margin_end - size,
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

#[cfg(test)]
mod round2_tests {
    use super::*;
    use crate::box_tree::{BoxKind, BoxNode, BoxTree};
    use crate::fragment::{FragmentTree, LayoutCache};
    use crate::style_extract::LengthPct;
    use wave_text::TextContext;

    const VIEWPORT: PhysicalSize = PhysicalSize {
        width: 800.0,
        height: 600.0,
    };

    macro_rules! style { ($($field:ident: $value:expr),* $(,)?) => { BoxStyle { $($field: $value,)* ..BoxStyle::default() } }; }
    fn px(v: f32) -> LengthPctAuto {
        LengthPctAuto::Px(v)
    }
    fn close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-3,
            "expected {expected}, got {actual}"
        );
    }
    fn alloc(tree: &mut BoxTree, kind: BoxKind, style: BoxStyle, meta: BoxMetadata) -> BoxId {
        let sid = tree.push_style(style);
        let mid = tree.push_meta(meta);
        let mut node = BoxNode::new(kind, None, sid);
        node.extra_idx = mid;
        tree.alloc_box(node)
    }
    fn viewport_space() -> ConstraintSpace {
        ConstraintSpace::for_viewport(
            800.0,
            600.0,
            WritingMode::HorizontalTb,
            Direction::Ltr,
            false,
        )
    }
    fn run_oof(style: BoxStyle, static_pos: OofStaticPosition, is_fixed: bool) -> PhysicalRect {
        run_oof_with_cb(BoxStyle::default(), style, static_pos, is_fixed)
    }
    fn run_oof_in_cb(
        cb_style: BoxStyle,
        mut style: BoxStyle,
        cb_rect: PhysicalRect,
    ) -> PhysicalRect {
        style.position = PositionKind::Absolute;
        let mut boxes = BoxTree::new();
        let cb_box = alloc(&mut boxes, BoxKind::Block, cb_style, BoxMetadata::default());
        let child = alloc(&mut boxes, BoxKind::Block, style, BoxMetadata::default());
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
        let candidate = OofCandidate {
            box_id: child,
            static_pos: OofStaticPosition::default(),
            is_fixed: false,
            inline_cb_owner: Some(cb_box),
        };
        layout_oof_candidates(&mut ctx, cb_frag, cb_rect, VIEWPORT, vec![candidate]);
        let child_frag = ctx
            .fragments
            .children(cb_frag)
            .next()
            .expect("oof fragment");
        ctx.fragments.get(child_frag).expect("fragment").border_rect
    }

    fn run_oof_with_block_child(mut style: BoxStyle, child_height: f32) -> PhysicalRect {
        style.position = PositionKind::Absolute;
        let mut boxes = BoxTree::new();
        let cb_box = alloc(
            &mut boxes,
            BoxKind::Block,
            BoxStyle::default(),
            BoxMetadata::default(),
        );
        let child = alloc(&mut boxes, BoxKind::Block, style, BoxMetadata::default());
        let grandchild = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { height: px(child_height) },
            BoxMetadata::default(),
        );
        boxes.append_child(child, grandchild);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
        let candidate = OofCandidate {
            box_id: child,
            static_pos: OofStaticPosition::default(),
            is_fixed: false,
            inline_cb_owner: Some(cb_box),
        };
        let cb_rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
        };
        layout_oof_candidates(&mut ctx, cb_frag, cb_rect, VIEWPORT, vec![candidate]);
        let child_frag = ctx
            .fragments
            .children(cb_frag)
            .next()
            .expect("oof fragment");
        ctx.fragments.get(child_frag).expect("fragment").border_rect
    }

    fn run_oof_with_cb(
        cb_style: BoxStyle,
        mut style: BoxStyle,
        static_pos: OofStaticPosition,
        is_fixed: bool,
    ) -> PhysicalRect {
        style.position = if is_fixed {
            PositionKind::Fixed
        } else {
            PositionKind::Absolute
        };
        let mut boxes = BoxTree::new();
        let cb_box = alloc(&mut boxes, BoxKind::Block, cb_style, BoxMetadata::default());
        let child = alloc(&mut boxes, BoxKind::Block, style, BoxMetadata::default());
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let cb_rect = PhysicalRect {
            x: 5.0,
            y: 7.0,
            width: 200.0,
            height: 100.0,
        };
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
        let candidate = OofCandidate {
            box_id: child,
            static_pos,
            is_fixed,
            inline_cb_owner: Some(cb_box),
        };
        layout_oof_candidates(&mut ctx, cb_frag, cb_rect, VIEWPORT, vec![candidate]);
        let child_frag = ctx
            .fragments
            .children(cb_frag)
            .next()
            .expect("oof fragment");
        ctx.fragments.get(child_frag).expect("fragment").border_rect
    }

    #[test]
    fn abspos_aspect_ratio_respects_box_sizing_and_clamps_first() {
        let padded = style! {
            width: px(100.0), aspect_ratio: Some(2.0), padding: [LengthPct::Px(10.0); 4], border: [5.0; 4]
        };
        let rect = run_oof(padded, OofStaticPosition::default(), false);
        close(rect.x, 5.0);
        close(rect.y, 7.0);
        close(rect.width, 130.0);
        close(rect.height, 80.0);
        let clamped = style! { width: px(200.0), max_width: px(120.0), aspect_ratio: Some(2.0) };
        let rect = run_oof(clamped, OofStaticPosition::default(), false);
        close(rect.width, 120.0);
        close(rect.height, 60.0);
        let border_box = style! {
            width: px(100.0), aspect_ratio: Some(2.0), box_sizing: BoxSizing::BorderBox,
            padding: [LengthPct::Px(10.0); 4], border: [5.0; 4]
        };
        let rect = run_oof(border_box, OofStaticPosition::default(), false);
        close(rect.width, 100.0);
        close(rect.height, 50.0);
        let auto_border_box = style! {
            width: px(100.0), aspect_ratio: Some(2.0), box_sizing: BoxSizing::BorderBox,
            padding: [LengthPct::Px(10.0); 4], border: [5.0; 4],
            flags: crate::style_extract::FLAG_ASPECT_RATIO_AUTO
        };
        let rect = run_oof(auto_border_box, OofStaticPosition::default(), false);
        close(rect.width, 100.0);
        close(rect.height, 65.0);
    }

    #[test]
    fn abspos_rtl_static_offset_mirrors_from_inline_start() {
        let ltr = style! { width: px(30.0), height: px(10.0) };
        let rect = run_oof(ltr, OofStaticPosition::default(), false);
        close(rect.x, 5.0);
        let rtl = style! { width: px(30.0), height: px(10.0) };
        let rect = run_oof_with_cb(
            style! { direction: Direction::Rtl },
            rtl,
            OofStaticPosition::default(),
            false,
        );
        close(rect.x, 175.0);
        let rtl_margin = style! {
            width: px(30.0), height: px(10.0),
            margin: [px(0.0), px(10.0), px(0.0), px(0.0)]
        };
        let rect = run_oof_with_cb(
            style! { direction: Direction::Rtl },
            rtl_margin,
            OofStaticPosition::default(),
            false,
        );
        close(rect.x, 165.0);
    }

    #[test]
    fn abspos_reversed_uses_containing_block_direction() {
        let rtl_element = style! { width: px(30.0), height: px(10.0), direction: Direction::Rtl };
        let rect = run_oof(rtl_element, OofStaticPosition::default(), false);
        close(rect.x, 5.0);
        let ltr_element = style! { width: px(30.0), height: px(10.0) };
        let rect = run_oof_with_cb(
            style! { direction: Direction::Rtl },
            ltr_element,
            OofStaticPosition::default(),
            false,
        );
        close(rect.x, 175.0);
    }

    #[test]
    fn abspos_aspect_ratio_prefers_ratio_width_over_stretch() {
        let stretched = style! {
            height: px(60.0),
            inset: [LengthPctAuto::Auto, px(0.0), LengthPctAuto::Auto, px(0.0)],
            aspect_ratio: Some(2.0),
        };
        let rect = run_oof(stretched, OofStaticPosition::default(), false);
        close(rect.width, 120.0);
        close(rect.height, 60.0);
    }

    #[test]
    fn abspos_aspect_ratio_constraint_transfer_does_not_inflate_explicit_bounds() {
        let tall = style! {
            height: px(50.0),
            min_width: px(100.0),
            max_height: px(40.0),
            aspect_ratio: Some(2.0),
        };
        let rect = run_oof(tall, OofStaticPosition::default(), false);
        close(rect.width, 100.0);
        close(rect.height, 40.0);
        let wide = style! {
            width: px(100.0),
            min_height: px(100.0),
            max_width: px(80.0),
            aspect_ratio: Some(2.0),
        };
        let rect = run_oof(wide, OofStaticPosition::default(), false);
        close(rect.width, 80.0);
        close(rect.height, 100.0);
    }

    #[test]
    fn replaced_aspect_ratio_auto_prefers_natural_ratio() {
        let space = viewport_space();
        let natural = BoxMetadata {
            natural_width: Some(20.0),
            natural_height: Some(50.0),
            aspect_ratio: Some(0.4),
            has_natural_size: true,
            ..BoxMetadata::default()
        };
        let auto = style! {
            width: px(100.0), border: [20.0; 4], aspect_ratio: Some(2.0),
            flags: crate::style_extract::FLAG_ASPECT_RATIO_AUTO
        };
        let size = resolve_replaced_size(&auto, &natural, &space);
        close(size.width, 140.0);
        close(size.height, 290.0);
        let explicit = style! { width: px(100.0), border: [20.0; 4], aspect_ratio: Some(2.0) };
        let size = resolve_replaced_size(&explicit, &natural, &space);
        close(size.width, 140.0);
        close(size.height, 90.0);
    }

    #[test]
    fn abspos_aspect_ratio_both_auto_resolves_inline_axis_first() {
        let stretched = style! { inset: [px(0.0); 4], aspect_ratio: Some(1.0) };
        let cb = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 500.0,
        };
        let rect = run_oof_in_cb(BoxStyle::default(), stretched, cb);
        close(rect.x, 0.0);
        close(rect.y, 0.0);
        close(rect.width, 100.0);
        close(rect.height, 100.0);
        let capped = style! { inset: [px(0.0); 4], max_height: px(100.0), aspect_ratio: Some(1.0) };
        let cb = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 200.0,
        };
        let rect = run_oof_in_cb(BoxStyle::default(), capped, cb);
        close(rect.width, 100.0);
        close(rect.height, 100.0);
    }

    #[test]
    fn abspos_ratio_derived_size_solves_auto_margins_and_rtl_overflow() {
        let centered = style! {
            inset: [px(0.0); 4], height: px(60.0), aspect_ratio: Some(2.0),
            margin: [px(0.0), LengthPctAuto::Auto, px(0.0), LengthPctAuto::Auto]
        };
        let cb = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
        };
        let rect = run_oof_in_cb(BoxStyle::default(), centered, cb);
        close(rect.x, 40.0);
        close(rect.width, 120.0);
        close(rect.height, 60.0);
        let over = style! {
            inset: [px(0.0); 4], height: px(60.0), aspect_ratio: Some(2.0),
            margin: [px(0.0), px(10.0), px(0.0), px(10.0)]
        };
        let cb = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let rect = run_oof_in_cb(BoxStyle::default(), over.clone(), cb);
        close(rect.x, 10.0);
        let rtl_cb = style! { direction: Direction::Rtl };
        let rect = run_oof_in_cb(rtl_cb, over, cb);
        close(rect.x, -30.0);
    }

    #[test]
    fn abspos_ratio_auto_height_keeps_automatic_minimum() {
        let auto_min = style! { width: px(160.0), aspect_ratio: Some(16.0 / 9.0) };
        let rect = run_oof_with_block_child(auto_min, 120.0);
        close(rect.width, 160.0);
        close(rect.height, 120.0);
        let zero_min =
            style! { width: px(160.0), aspect_ratio: Some(16.0 / 9.0), min_height: px(0.0) };
        let rect = run_oof_with_block_child(zero_min, 120.0);
        close(rect.width, 160.0);
        close(rect.height, 90.0);
        let hidden = style! {
            width: px(160.0), aspect_ratio: Some(16.0 / 9.0),
            overflow_y: crate::style_extract::OverflowMode::Hidden
        };
        let rect = run_oof_with_block_child(hidden, 120.0);
        close(rect.width, 160.0);
        close(rect.height, 90.0);
    }

    #[test]
    fn fixed_position_flag_marks_only_viewport_fixed_fragments() {
        let mut boxes = BoxTree::new();
        let root = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { width: px(200.0) },
            BoxMetadata::default(),
        );
        boxes.set_root(root);
        let fixed = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { position: PositionKind::Fixed, width: px(10.0), height: px(10.0) },
            BoxMetadata::default(),
        );
        boxes.append_child(root, fixed);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let root_frag = ctx.layout_child(root, &viewport_space(), &mut ExclusionSpace::new());
        let fixed_frag = ctx
            .fragments
            .children(root_frag)
            .next()
            .expect("fixed fragment");
        assert!(ctx
            .fragments
            .get(fixed_frag)
            .expect("fragment")
            .is_fixed_position());

        let mut boxes = BoxTree::new();
        let root = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { width: px(200.0) },
            BoxMetadata::default(),
        );
        boxes.set_root(root);
        let transformed = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { flags: crate::style_extract::FLAG_HAS_TRANSFORM },
            BoxMetadata::default(),
        );
        boxes.append_child(root, transformed);
        let fixed = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { position: PositionKind::Fixed, width: px(10.0), height: px(10.0) },
            BoxMetadata::default(),
        );
        boxes.append_child(transformed, fixed);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let root_frag = ctx.layout_child(root, &viewport_space(), &mut ExclusionSpace::new());
        let transformed_frag = ctx
            .fragments
            .children(root_frag)
            .next()
            .expect("transformed fragment");
        let fixed_frag = ctx
            .fragments
            .children(transformed_frag)
            .next()
            .expect("fixed fragment");
        assert!(!ctx
            .fragments
            .get(fixed_frag)
            .expect("fragment")
            .is_fixed_position());
    }
}
