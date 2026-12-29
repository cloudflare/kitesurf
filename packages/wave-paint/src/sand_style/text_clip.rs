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
use crate::style_extract::resolve_box_element;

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
pub fn text_clip_boxes_of_inline(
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
pub fn text_clip_layers(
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
pub fn text_clip_background(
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
mod tests {
    use super::*;
    use crate::backgrounds_text as bt;
    use crate::rect;
    use crate::Rgba8;
    use style::properties::ComputedValues;
    use style::servo_arc::Arc as ServoArc;
    use wave_dom::sand_dom::styled_by_both;
    use wave_dom::Document;
    use wave_layout::geometry::PhysicalPoint;

    fn styled(
        html: &str,
        selector: &str,
    ) -> (
        Document,
        DocumentStyles,
        StyleId,
        NodeId,
        ServoArc<ComputedValues>,
    ) {
        let (doc, styles) = styled_by_both(html);
        let node = doc.query_selector(doc.root(), selector).unwrap().unwrap();
        let cv = doc.computed_style(node).unwrap();
        let style = styles.style_for(node.index() as usize);
        (doc, styles, style, node, cv)
    }

    fn context(doc: Option<&Document>) -> LinePaintContext<'_> {
        LinePaintContext {
            doc,
            frag_node: None,
            abs_origin: PhysicalPoint::default(),
            scrolled: PhysicalPoint::default(),
            text_color: Rgba8([0, 0, 0, 255]),
            opacity: 1.0,
            decoration: None,
            viewport_clip: rect(-1000.0, -1000.0, 2000.0, 2000.0),
            provider: None,
            fragment_hidden: false,
            inline_piece_totals: Default::default(),
            selection: None,
        }
    }

    fn assert_clip(
        actual: Option<TextClipBackground>,
        expected: Option<bt::TextClipBackground>,
        label: &str,
    ) {
        let actual = actual.map(|clip| (clip.bounds, clip.radii, clip.layers));
        let expected = expected.map(|clip| (clip.bounds, clip.radii, clip.layers));
        assert_eq!(actual, expected, "{label}");
    }

    #[test]
    fn style_reads_and_clip_match_stylo() {
        let cases = [
            "<div></div>",
            "<div style=\"display: contents\"></div>",
            "<div style=\"display: inline; filter: blur(2px)\"></div>",
            "<div style=\"display: inline-block; backdrop-filter: blur(2px)\"></div>",
            "<div style=\"display: flex; filter: blur(2px)\"></div>",
            "<div style=\"unicode-bidi: bidi-override; direction: rtl\"></div>",
            "<div style=\"unicode-bidi: isolate-override; direction: rtl\"></div>",
            "<div style=\"unicode-bidi: bidi-override; direction: ltr\"></div>",
            "<div style=\"border: 2px solid red; border-right: 0\"></div>",
            "<div style=\"background-color: red; background-clip: text\"></div>",
            "<div style=\"background-image: linear-gradient(red, blue); background-clip: text\"></div>",
        ];
        let target = rect(10.0, 20.0, 30.0, 40.0);
        for html in cases {
            let (doc, styles, style, node, cv) = styled(html, "div");
            let pool = &styles.pool;
            let ctx = context(Some(&doc));
            let inline_level = cv.get_box().display.is_contents() || bt::is_inline_level_style(&cv);
            assert_eq!(inline_chain_style(pool, style).0, inline_level, "{html}");
            let mut cache = bt::LineCullCache::default();
            let filter = bt::inline_chain_has_filter(&ctx, &doc, node, &mut cache).unwrap();
            assert_eq!(inline_chain_style(pool, style).1, filter, "{html}");
            assert_eq!(
                rtl_override(pool, style),
                bt::text_run_rtl_override(&ctx, Some(node)),
                "{html}"
            );
            let expected_boxes = bt::TextClipBoxes::of_inline(target, &cv);
            let boxes = text_clip_boxes_of_inline(pool, style, target);
            assert_eq!(boxes.border_rect, expected_boxes.border_rect, "{html}");
            assert_eq!(boxes.border, expected_boxes.border, "{html}");
            assert_eq!(boxes.padding, expected_boxes.padding, "{html}");
            let expected = bt::text_clip_layers(&ctx, &cv, node, &expected_boxes);
            let actual = text_clip_layers(&ctx, pool, style, node, &boxes);
            assert_clip(actual, expected, html);
        }
    }

    #[test]
    fn text_clip_background_matches_stylo() {
        let cases = [
            "<div style=\"background-image: linear-gradient(red, blue); background-clip: text\">x</div>",
            "<div style=\"background-image: linear-gradient(red, blue)\">x</div>",
        ];
        for (index, html) in cases.into_iter().enumerate() {
            let (doc, styles, style, node, cv) = styled(html, "div");
            let mut text = wave_text::TextContext::new();
            let mut layout = wave_layout::LayoutEngine::new();
            layout.layout_document(&doc, &mut text);
            let view = LayoutView::for_paint(layout.fragments());
            let piece = view.root_piece().expect("root piece");
            let line = LineBox::default();
            let item = LineItem::TextRun {
                node_id: Some(node),
                generated_by: None,
                font_id: 0,
                font_size_px: 16.0,
                glyph_start: 0,
                glyph_len: 1,
                source_start: 0,
                source_end: 1,
                x: 1.0,
                y: 2.0,
                width: 30.0,
                is_rtl: false,
                is_vertical: false,
            };
            let decorations = FxHashMap::default();
            let ctx = context(Some(&doc));
            let (sand_style, stylo_style) = if index == 0 {
                (None, None)
            } else {
                (Some(style), Some(cv))
            };
            let sand = GeneratedText {
                origin: node,
                style: sand_style,
                is_marker: false,
                is_first_line: false,
                owns_fragment: false,
            };
            let stylo = bt::GeneratedText {
                origin: node,
                style: stylo_style,
                is_marker: false,
                is_first_line: false,
                owns_fragment: false,
            };
            let expected = bt::text_clip_background(
                &ctx,
                view,
                piece,
                None,
                &decorations,
                &line,
                &item,
                Some(&stylo),
            );
            let actual = text_clip_background(
                &ctx,
                &styles,
                view,
                piece,
                None,
                &decorations,
                &line,
                &item,
                Some(&sand),
            );
            assert_clip(actual, expected, html);
        }
    }
}
