// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline size resolution and alignment of block boxes.

use super::edges::{
    bound_auto, bound_content, inline_basis, logical_inline_extent, solve_logical_margins,
    ResolvedEdges,
};
use crate::box_tree::BoxKind;
use crate::context::ConstraintSpace;
use crate::fc::align::{inline_start_side, PhysSide};
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, IntrinsicSizes, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle, FloatSide, LengthPctAuto, PositionKind};
use crate::BoxId;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct InlinePlan {
    pub(super) content: f32,
    pub(super) margin_inline_start: f32,
    pub(super) margin_inline_end: f32,
}

/// The effective `justify-self` of a block-level box, inherited from its parent's
/// `justify-items` when it is `auto`. Anonymous boxes keep the default.
pub(super) fn block_justify(
    ctx: &LayoutCtx<'_>,
    box_id: BoxId,
    style: &BoxStyle,
) -> (AlignValue, bool) {
    if ctx
        .boxes
        .get(box_id)
        .and_then(|node| node.node_id)
        .is_none()
    {
        return (AlignValue::Stretch, false);
    }
    let (items, items_safe) = ctx
        .boxes
        .get(box_id)
        .and_then(|node| node.parent)
        .and_then(|parent| ctx.boxes.get(parent))
        .map(|parent| {
            let s = ctx.boxes.style_by_id(parent.style_id);
            (s.justify_items(), s.justify_items_safe())
        })
        .unwrap_or((AlignValue::Normal, false));
    match style.justify_self() {
        AlignValue::Auto => (items, items_safe),
        value => (value, style.justify_self_safe()),
    }
}

/// Whether a box without a width is as wide as its content: a button, whatever its `display`
/// is, and a block-level box that `justify-self` moves.
pub(crate) fn fits_content(ctx: &LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace) -> bool {
    let Some(node) = ctx
        .boxes
        .get(box_id)
        .filter(|_| space.used_inline.is_none())
    else {
        return false;
    };
    let is_button = node.node_id.is_some_and(|node| {
        ctx.doc.is_some_and(|doc| {
            doc.element(node)
                .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "button")
        })
    });
    let in_block = || {
        node.parent
            .and_then(|parent| ctx.boxes.get(parent))
            .is_some_and(|parent| parent.kind == BoxKind::Block)
    };
    let style = ctx.boxes.style_by_id(node.style_id);
    is_button
        || (matches!(
            style.position,
            PositionKind::Static | PositionKind::Relative
        ) && style.float == FloatSide::None
            && in_block()
            && !matches!(
                block_justify(ctx, box_id, style).0,
                AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
            ))
}

/// How `<center>` and the `align` attributes align a block-level box in its container.
pub(super) fn block_align(ctx: &LayoutCtx<'_>, box_id: BoxId) -> Option<AlignValue> {
    let parent = ctx
        .boxes
        .get(box_id)
        .filter(|node| node.node_id.is_some())?
        .parent?;
    ctx.boxes.style(parent)?.rare.as_ref()?.block_align
}

/// Apply that alignment, unless `auto` margins already take the free space.
#[inline(never)]
pub(super) fn align_in_parent(
    ctx: &LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
    edges: &ResolvedEdges,
    pb_inline: f32,
    plan: &mut InlinePlan,
) {
    let margin = &edges.logical.margin;
    let (Some(align), Some(start), Some(end)) = (
        block_align(ctx, box_id),
        margin.inline_start,
        margin.inline_end,
    ) else {
        return;
    };
    let free = inline_basis(space) - plan.content - pb_inline - start - end;
    let offset = justify_offset(align, free, true, space.writing_mode, space.direction);
    plan.margin_inline_start += offset;
    plan.margin_inline_end -= offset;
}

pub(super) fn justify_offset(
    justify: AlignValue,
    free: f32,
    safe: bool,
    mode: WritingMode,
    dir: Direction,
) -> f32 {
    if safe && free < 0.0 {
        return 0.0;
    }
    let horizontal = !mode.is_vertical();
    let start_right = inline_start_side(mode, dir) == PhysSide::Right;
    let to_end = match justify {
        AlignValue::Center => return free * 0.5,
        AlignValue::End | AlignValue::FlexEnd | AlignValue::SelfEnd => true,
        AlignValue::Left if horizontal => start_right,
        AlignValue::Right if horizontal => !start_right,
        AlignValue::Right => true,
        _ => false,
    };
    if to_end {
        free
    } else {
        0.0
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn align_inline_margins(
    basis: f32,
    content: f32,
    pb_inline: f32,
    start: Option<f32>,
    end: Option<f32>,
    justify: AlignValue,
    justify_safe: bool,
    mode: WritingMode,
    dir: Direction,
) -> (f32, f32) {
    let free = basis - (content + pb_inline) - start.unwrap_or(0.0) - end.unwrap_or(0.0);
    let (mut ms, mut me) = solve_logical_margins(start, end, free);
    if !matches!(
        justify,
        AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
    ) && start.is_some()
        && end.is_some()
    {
        let offset = justify_offset(justify, free, justify_safe, mode, dir);
        ms += offset;
        me -= offset;
    }
    (ms, me)
}

pub(super) fn resolve_inline(
    style: &BoxStyle,
    space: &ConstraintSpace,
    edges: &ResolvedEdges,
    intrinsic: Option<IntrinsicSizes>,
    mode: WritingMode,
    justify: AlignValue,
    justify_safe: bool,
) -> InlinePlan {
    let basis = inline_basis(space);
    let pb_inline = logical_inline_extent(edges);
    let inline_style = if mode.is_vertical() {
        style.height
    } else {
        style.width
    };
    let min_inline = if mode.is_vertical() {
        style.min_height()
    } else {
        style.min_width()
    };
    let max_inline = if mode.is_vertical() {
        style.max_height()
    } else {
        style.max_width()
    };
    let min = bound_auto(
        min_inline,
        Some(basis),
        pb_inline,
        style.box_sizing,
        0.0,
        Some(basis),
    )
    .unwrap_or(0.0)
    .max(0.0);
    let max = bound_auto(
        max_inline,
        Some(basis),
        pb_inline,
        style.box_sizing,
        f32::INFINITY,
        Some(basis),
    )
    .unwrap_or(f32::INFINITY)
    .max(min);
    let (start, end) = (
        edges.logical.margin.inline_start,
        edges.logical.margin.inline_end,
    );
    let orthogonal_auto = inline_style.is_auto_sizing() && space.orthogonal;
    let intrinsic_keyword = inline_style.is_intrinsic_size() || orthogonal_auto;
    let Some(explicit) = bound_content(inline_style, Some(basis), pb_inline, style.box_sizing)
    else {
        let block_fit = !matches!(
            justify,
            AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
        );
        let available = (basis - start.unwrap_or(0.0) - end.unwrap_or(0.0) - pb_inline).max(0.0);
        let stretch = basis
            .is_finite()
            .then(|| inline_style.stretch_size(available, Some(basis)))
            .flatten();
        let content = if let Some(size) = stretch {
            size
        } else if inline_style.is_auto_basis_calc() {
            let auto = intrinsic.map_or(available, |sizes| {
                sizes.max_content.min(available).max(sizes.min_content)
            });
            inline_style.calc_size_auto(auto, pb_inline, style.box_sizing, Some(basis))
        } else {
            match (inline_style, intrinsic) {
                (LengthPctAuto::MinContent, Some(sizes)) => sizes.min_content,
                (LengthPctAuto::MaxContent, Some(sizes)) => sizes.max_content,
                (LengthPctAuto::FitContent, Some(sizes)) => {
                    sizes.max_content.min(available).max(sizes.min_content)
                }
                (LengthPctAuto::CalcSize { .. }, Some(sizes)) => inline_style
                    .calc_size_basis(sizes.min_content, sizes.max_content, available, Some(basis))
                    .unwrap_or(available),
                (LengthPctAuto::Auto | LengthPctAuto::Stretch, Some(sizes)) => {
                    sizes.max_content.min(available).max(sizes.min_content)
                }
                _ => available,
            }
        };
        let content = content.max(min).min(max).max(0.0);
        // A limit that narrows an `auto` size leaves room for `auto` margins.
        if intrinsic_keyword || block_fit || start.is_none() || end.is_none() {
            let (margin_inline_start, margin_inline_end) = align_inline_margins(
                basis,
                content,
                pb_inline,
                start,
                end,
                justify,
                justify_safe,
                mode,
                space.direction,
            );
            return InlinePlan {
                content,
                margin_inline_start,
                margin_inline_end,
            };
        }
        return InlinePlan {
            content,
            margin_inline_start: start.unwrap_or(0.0),
            margin_inline_end: end.unwrap_or(0.0),
        };
    };
    let content = explicit.max(min).min(max).max(0.0);
    let (margin_inline_start, margin_inline_end) = align_inline_margins(
        basis,
        content,
        pb_inline,
        start,
        end,
        justify,
        justify_safe,
        mode,
        space.direction,
    );
    InlinePlan {
        content,
        margin_inline_start,
        margin_inline_end,
    }
}
