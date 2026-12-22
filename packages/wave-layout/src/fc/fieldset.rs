// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The rendered `<legend>` of an HTML `<fieldset>`, which sits on the fieldset's top border.

use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::LayoutCtx;
use crate::geometry::PhysicalEdges;
use crate::style_extract::{FloatSide, PositionKind};
use crate::{BoxId, FragmentId};

/// The first in-flow, non-floated `<legend>` child of an HTML `<fieldset>`.
pub(crate) fn rendered_legend_child(ctx: &LayoutCtx<'_>, fieldset: BoxId) -> Option<BoxId> {
    let doc = ctx.doc?;
    let node_id = ctx.boxes.get(fieldset)?.node_id?;
    let el = doc.element(node_id)?;
    if !el.ns.is_html() || &*el.local_name != "fieldset" {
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
            .is_some_and(|legend| legend.ns.is_html() && &*legend.local_name == "legend");
        if is_legend {
            return Some(child);
        }
    }
    None
}

/// Lay out the legend, fitting its width to its content when the width is `auto`.
pub(crate) fn prepare_legend(
    ctx: &mut LayoutCtx<'_>,
    legend: BoxId,
    space: &mut ConstraintSpace,
    exclusions: &mut ExclusionSpace,
    available: f32,
) -> Option<(FragmentId, f32, PhysicalEdges)> {
    if let Some(fit) = legend_fit_content(ctx, legend, space, available) {
        space.used_inline = Some(fit);
    }
    let fragment = ctx.layout_child(legend, space, exclusions);
    let fragment_ref = ctx.fragments.get(fragment)?;
    let height = fragment_ref.border_rect.height;
    let margin = fragment_ref.margin(ctx.fragments);
    Some((fragment, height, margin))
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

/// How far the fieldset's content starts below its top border.
pub(crate) fn content_offset(border_top: f32, legend_height: f32) -> f32 {
    (legend_height - border_top).max(0.0)
}

/// The legend's border box origin inside the fieldset's border box.
#[allow(clippy::too_many_arguments)]
pub(crate) fn legend_position(
    border_left: f32,
    padding_left: f32,
    margin_left: f32,
    border_top: f32,
    legend_height: f32,
    content_width: f32,
    legend_width: f32,
    align: Option<&str>,
) -> (f32, f32) {
    let content_left = border_left + padding_left;
    let align = align.map(str::trim).unwrap_or("");
    let x = if align.eq_ignore_ascii_case("center") {
        content_left + (content_width - legend_width) * 0.5
    } else if align.eq_ignore_ascii_case("right") {
        content_left + content_width - legend_width
    } else {
        content_left + margin_left
    };
    let y = ((border_top - legend_height) * 0.5).max(0.0);
    (x, y)
}
