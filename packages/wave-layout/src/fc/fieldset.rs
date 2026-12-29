// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The rendered `<legend>` of an HTML `<fieldset>`, which sits on its block-start border.

use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::LayoutCtx;
use crate::box_tree::{BoxKind, BoxTree};
use crate::geometry::{Direction, PhysicalEdges, WritingMode};
use crate::style_extract::{FloatSide, PositionKind};
use crate::{BoxId, FragmentId};

/// Whether a box is of an HTML `<fieldset>`, which always has its own formatting context.
pub(crate) fn is_fieldset(ctx: &LayoutCtx<'_>, box_id: BoxId) -> bool {
    let node = ctx.boxes.get(box_id).and_then(|node| node.node_id);
    let element = node
        .zip(ctx.doc)
        .and_then(|(node, doc)| doc.element(node).map(|el| (doc, el)));
    element.is_some_and(|(doc, el)| el.ns().is_html() && &**doc.tag_name(el) == "fieldset")
}

/// The first in-flow, non-floated `<legend>` child of an HTML `<fieldset>`.
pub(crate) fn rendered_legend_child(ctx: &LayoutCtx<'_>, fieldset: BoxId) -> Option<BoxId> {
    let doc = ctx.doc?;
    if !is_fieldset(ctx, fieldset) {
        return None;
    }
    for child in ctx.boxes.children(fieldset) {
        let Some(node) = ctx.boxes.get(child) else {
            continue;
        };
        let style = ctx.boxes.style_by_id(node.style_id);
        if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
            || matches!(style.float, FloatSide::Left | FloatSide::Right)
        {
            continue;
        }
        let is_legend = node
            .node_id
            .and_then(|id| doc.element(id))
            .is_some_and(|legend| legend.ns().is_html() && &**doc.tag_name(legend) == "legend");
        if is_legend {
            return Some(child);
        }
    }
    None
}

/// A laid out legend.
#[derive(Clone, Copy)]
pub(crate) struct Legend {
    pub(crate) fragment: FragmentId,
    /// How far the fieldset's content starts below its top border.
    pub(crate) inset: f32,
    margin: PhysicalEdges,
    is_auto: [bool; 2],
}

/// The anonymous flex or grid container that holds the content of a fieldset.
pub(crate) fn content_container(boxes: &BoxTree, fieldset: BoxId) -> Option<BoxId> {
    boxes.children(fieldset).last().filter(|&child| {
        boxes.get(child).is_some_and(|child| {
            child.node_id.is_none() && matches!(child.kind, BoxKind::Flex | BoxKind::Grid)
        })
    })
}

/// How far the legend moves the padding box of the fieldset that `fragment` belongs to down.
pub(crate) fn padding_box_inset(ctx: &LayoutCtx<'_>, fragment: FragmentId) -> f32 {
    let Some(fieldset) = ctx.fragments.get(fragment) else {
        return 0.0;
    };
    let Some(legend) = rendered_legend_child(ctx, fieldset.box_id) else {
        return 0.0;
    };
    let legend = ctx
        .fragments
        .children(fragment)
        .filter_map(|child| ctx.fragments.get(child))
        .find(|child| child.box_id == legend);
    let border_top = fieldset.border(ctx.fragments).top;
    legend.map_or(0.0, |legend| {
        let margin = legend.margin(ctx.fragments);
        content_inset(border_top, legend.border_rect.height, margin.bottom)
    })
}

/// Lay out the legend, fitting its width to its content when the width is `auto`.
pub(crate) fn prepare_legend(
    ctx: &mut LayoutCtx<'_>,
    legend: BoxId,
    space: &mut ConstraintSpace,
    exclusions: &mut ExclusionSpace,
    available: f32,
    border_block: f32,
    mode: WritingMode,
) -> Option<Legend> {
    if let Some(fit) = legend_fit_content(ctx, legend, space, available) {
        space.used_inline = Some(fit);
    }
    let fragment = ctx.layout_child(legend, space, exclusions);
    let fragment_ref = ctx.fragments.get(fragment)?;
    let rect = fragment_ref.border_rect;
    let margin = fragment_ref.margin(ctx.fragments);
    let style = ctx.boxes.style(legend)?;
    let (block_size, block_end_margin) = if mode.is_vertical() {
        (
            rect.width,
            if mode.starts_right() {
                margin.left
            } else {
                margin.right
            },
        )
    } else {
        (rect.height, margin.bottom)
    };
    let (inline_start, inline_end) = if mode.is_vertical() {
        (0usize, 2usize)
    } else {
        (3usize, 1usize)
    };
    Some(Legend {
        fragment,
        inset: content_inset(border_block, block_size, block_end_margin),
        margin,
        is_auto: [
            style.margin[inline_start].is_auto(),
            style.margin[inline_end].is_auto(),
        ],
    })
}

/// The content width of a legend with `width: auto`: fit-content, capped by the fieldset.
fn legend_fit_content(
    ctx: &mut LayoutCtx<'_>,
    legend: BoxId,
    space: &ConstraintSpace,
    available: f32,
) -> Option<f32> {
    let node = ctx.boxes.get(legend)?;
    if !ctx.boxes.style_by_id(node.style_id).width.is_auto() {
        return None;
    }
    let intrinsic = ctx.measure_intrinsic(legend, space);
    let fit = intrinsic
        .max_content
        .max(intrinsic.min_content)
        .min(available)
        .max(intrinsic.min_content);
    Some(fit.max(0.0))
}

/// A legend lower than the top border is centred on it.
fn legend_top(border_top: f32, legend_height: f32) -> f32 {
    ((border_top - legend_height) * 0.5).max(0.0)
}

fn content_inset(border_top: f32, legend_height: f32, margin_bottom: f32) -> f32 {
    let end = legend_top(border_top, legend_height) + legend_height + margin_bottom;
    (end - border_top).max(0.0)
}

impl Legend {
    /// Put the legend at the block-start border, in the inline space from `content_inline_start`.
    pub(crate) fn place(
        &self,
        ctx: &mut LayoutCtx<'_>,
        border_block: f32,
        content_inline_start: f32,
        content_inline: f32,
        dir: Direction,
        mode: WritingMode,
    ) {
        let align = ctx
            .fragments
            .get(self.fragment)
            .and_then(|legend| ctx.doc?.attr(legend.node_id?, &"align".into()))
            .map_or("", str::trim);
        let is_align = |name: &str| align.eq_ignore_ascii_case(name);
        let Some(legend) = ctx.fragments.get_mut(self.fragment) else {
            return;
        };
        let vertical = mode.is_vertical();
        let (legend_inline, start_margin, end_margin) = if vertical {
            (
                legend.border_rect.height,
                self.margin.top,
                self.margin.bottom,
            )
        } else {
            (
                legend.border_rect.width,
                self.margin.left,
                self.margin.right,
            )
        };
        let free = content_inline - legend_inline;
        let offset = if is_align("center") {
            free * 0.5
        } else if is_align("right") {
            free
        } else {
            match (self.is_auto, dir) {
                ([true, true], _) => free.max(0.0) * 0.5,
                ([true, false], _) => free - end_margin,
                ([false, false], Direction::Rtl) => free - end_margin,
                _ => start_margin,
            }
        };
        if vertical {
            legend.border_rect.x = 0.0;
            legend.border_rect.y = content_inline_start + offset;
        } else {
            legend.border_rect.x = content_inline_start + offset;
            legend.border_rect.y = legend_top(border_block, legend.border_rect.height);
        }
    }
}
