// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text-clipped backgrounds and the inline style chain read from a Sand style.

use rustc_hash::FxHashMap;
use sand::cascade::DocumentStyles;
use sand::computed::{Direction as SandDirection, DisplayMode, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_dom::NodeId;
use wave_layout::fragment::{LineBox, LineItem};
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};
use wave_layout::view::{LayoutView, Piece};

use super::backgrounds;
use super::borders;
use super::inline_text::{has_effects_filter, is_inline_level_style};
use crate::backgrounds_text::{
    line_bounds, text_run_rect, LinePaintContext, TextClipBackground, TextClipBoxes,
};
use crate::element_lookup::resolve_box_element;

/// The pseudo-element behind generated text or a first letter, with a Sand style.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GeneratedText {
    pub origin: NodeId,
    pub style: Option<StyleId>,
    pub is_marker: bool,
    pub is_first_line: bool,
    pub owns_fragment: bool,
}

/// The inline-level flag and effects-filter flag that the inline chain reads for `style`.
pub fn inline_chain_style(pool: &StylePool, style: StyleId) -> (bool, bool) {
    if pool.get(style).display == DisplayMode::Contents {
        return (true, false);
    }
    if !is_inline_level_style(pool, style) {
        return (false, false);
    }
    (true, has_effects_filter(pool, style))
}

/// Whether `style` overrides the bidi direction to right-to-left.
pub fn rtl_override(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    let overridden = matches!(
        pool.ext_value(box_.ext, PropertyId::UnicodeBidi),
        Some(ExtValue::Keyword("bidi-override" | "isolate-override"))
    );
    overridden && matches!(box_.direction, SandDirection::Rtl)
}

/// The clip boxes of an inline element that paints `style`.
pub(crate) fn text_clip_boxes_of_inline(
    pool: &StylePool,
    style: StyleId,
    target: PhysicalRect,
) -> TextClipBoxes {
    TextClipBoxes {
        border_rect: target,
        padding_rect: target,
        content_rect: target,
        border: borders::computed_border_widths(pool, style),
        padding: PhysicalEdges::default(),
    }
}

/// The background layers of `style` that clip to the text of `element`.
pub(crate) fn text_clip_layers(
    ctx: &LinePaintContext<'_>,
    pool: &StylePool,
    style: StyleId,
    element: NodeId,
    boxes: &TextClipBoxes,
) -> Option<TextClipBackground> {
    let radii = borders::border_radii(pool, style, boxes.border_rect);
    let layers = backgrounds::extract_background_clip_text_layers(
        pool,
        style,
        Some(element),
        boxes.border_rect,
        boxes.padding_rect,
        boxes.content_rect,
        radii,
        boxes.border,
        boxes.padding,
        ctx.provider,
        Some(ctx.viewport_clip),
    );
    (!layers.is_empty()).then_some(TextClipBackground {
        bounds: boxes.border_rect,
        radii,
        layers,
    })
}

/// The text-clipped background of a text run, from its generated pseudo or its element.
#[allow(clippy::too_many_arguments)]
pub(crate) fn text_clip_background(
    ctx: &LinePaintContext<'_>,
    styles: &DocumentStyles,
    view: LayoutView,
    fragment: Piece,
    frag_node: Option<NodeId>,
    decorations: &FxHashMap<NodeId, PhysicalRect>,
    line: &LineBox,
    item: &LineItem,
    generated: Option<&GeneratedText>,
) -> Option<TextClipBackground> {
    let LineItem::TextRun {
        node_id,
        is_vertical,
        ..
    } = item
    else {
        return None;
    };
    let doc = ctx.doc?;
    let pool = &styles.pool;
    if let Some((text, style)) = generated.and_then(|text| Some((text, text.style?))) {
        if backgrounds::has_background_clip_text(pool, style) {
            let boxes = if text.owns_fragment {
                TextClipBoxes::of_fragment(ctx, view, fragment)?
            } else {
                let run = text_run_rect(ctx, line, item);
                let mut target = line_bounds(ctx, line).unwrap_or(run);
                if !*is_vertical {
                    (target.x, target.width) = (run.x, run.width);
                }
                text_clip_boxes_of_inline(pool, style, target)
            };
            let own = text_clip_layers(ctx, pool, style, text.origin, &boxes);
            if own.is_some() {
                return own;
            }
        }
    }
    let element = resolve_box_element(doc, node_id.or(ctx.frag_node)?)?;
    let style = styles.style_for(element.index() as usize);
    if !backgrounds::has_background_clip_text(pool, style) {
        return None;
    }
    let boxes = if ctx.frag_node == Some(element) && frag_node == Some(element) {
        TextClipBoxes::of_fragment(ctx, view, fragment)?
    } else {
        let target = decorations
            .get(&element)
            .copied()
            .or_else(|| line_bounds(ctx, line))
            .unwrap_or_else(|| text_run_rect(ctx, line, item));
        text_clip_boxes_of_inline(pool, style, target)
    };
    text_clip_layers(ctx, pool, style, element, &boxes)
}

#[cfg(test)]
mod tests;
