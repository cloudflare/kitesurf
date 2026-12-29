// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline text and decoration reads from a Sand computed style.

use sand::computed::{
    bg_filters::BgImage, shapes::ClipPathSpec, BlendMode, ColorRef, Direction as SandDirection,
    DisplayMode, FloatSide, PositionKind, StyleId, StylePool, Visibility,
    WritingMode as SandWritingMode,
};
use sand::properties::{ext::ExtValue, PropertyId};
use wave_dom::{Document, NodeId};
use wave_layout::geometry::{
    Direction, LogicalEdges, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode,
};
use wave_layout::style_extract::FontFamilyEntry;

use super::{borders, filters_text};
use crate::backgrounds_text::{
    self as bt, DecorationRun, DecorationStyle, InlinePiece, InlinePieceEdges, TextShadowSpec,
    LINE_CULL_SHADOW_REACH,
};
use crate::borders_shadows::{self as bs, CornerRadius};
use crate::{ClipShape, GlyphRunStyle, PaintResourceProvider, PaintSink, Rgba8};

fn ext_is_none(value: Option<&ExtValue>) -> bool {
    matches!(value, None | Some(ExtValue::Keyword("none")))
}

pub fn has_effects_filter(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    let effects = pool.effects(pool.paint(box_.paint).effects);
    !effects.filters.is_empty()
        || !ext_is_none(pool.ext_value(box_.ext, PropertyId::BackdropFilter))
}

pub fn text_run_cull_reach(pool: &StylePool, style: StyleId, font_size_px: f32) -> f32 {
    let mut reach = 0.0_f32;
    for shadow in filters_text::extract_text_shadows(pool, style) {
        reach =
            reach.max(shadow.dx.hypot(shadow.dy) + LINE_CULL_SHADOW_REACH * shadow.blur.max(0.0));
    }
    if let Some(spec) = filters_text::extract_text_decoration(pool, style, font_size_px) {
        reach = reach.max(font_size_px + 2.0 * spec.thickness);
    }
    reach
}

pub fn decoration_cull_reach(pool: &StylePool, style: StyleId, target: PhysicalRect) -> f32 {
    let mut reach = 0.0_f32;
    for shadow in borders::extract_box_shadows(pool, style, target, [CornerRadius::ZERO; 4]) {
        if !shadow.inset {
            let blur = LINE_CULL_SHADOW_REACH * shadow.blur_radius.max(0.0);
            let spread = shadow.spread_radius.max(0.0);
            reach = reach.max(shadow.offset_x.hypot(shadow.offset_y) + spread + blur);
        }
    }
    if let Some(outline) = borders::extract_outline(pool, style) {
        reach = reach.max(outline.width + outline.offset.abs());
    }
    let b = borders::computed_border_widths(pool, style);
    reach.max(b.top.max(b.right).max(b.bottom).max(b.left))
}

pub fn box_opacity(pool: &StylePool, style: StyleId) -> f32 {
    let box_ = pool.get(style);
    if box_.display == DisplayMode::Contents {
        return 1.0;
    }
    pool.paint(box_.paint).opacity.clamp(0.0, 1.0)
}

pub fn inline_element_has_effects(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let effects = pool.effects(paint.effects);
    !effects.filters.is_empty()
        || !ext_is_none(pool.ext_value(box_.ext, PropertyId::BackdropFilter))
        || paint.mix_blend_mode != BlendMode::Normal
        || matches!(
            pool.ext_value(box_.ext, PropertyId::Isolation),
            Some(ExtValue::Keyword("isolate"))
        )
        || !matches!(effects.clip_path.as_ref(), None | Some(ClipPathSpec::None))
}

pub fn is_inline_level_style(pool: &StylePool, style: StyleId) -> bool {
    use DisplayMode as D;
    match pool.get(style).display {
        D::Inline | D::InlineBlock | D::InlineFlex | D::InlineGrid => true,
        D::InlineTable | D::InlineListItem | D::InlineFlowRootListItem | D::Ruby => true,
        _ => false,
    }
}

pub fn inline_axis(pool: &StylePool, style: StyleId) -> (WritingMode, Direction) {
    let box_ = pool.get(style);
    let mode = match box_.writing_mode {
        SandWritingMode::HorizontalTb => WritingMode::HorizontalTb,
        SandWritingMode::VerticalRl => WritingMode::VerticalRl,
        SandWritingMode::VerticalLr => WritingMode::VerticalLr,
        SandWritingMode::SidewaysRl => WritingMode::SidewaysRl,
        SandWritingMode::SidewaysLr => WritingMode::SidewaysLr,
    };
    let direction = match box_.direction {
        SandDirection::Ltr => Direction::Ltr,
        SandDirection::Rtl => Direction::Rtl,
    };
    (mode, direction)
}

pub(crate) fn inline_piece_edges(
    pool: &StylePool,
    style: StyleId,
    target: PhysicalRect,
    piece: InlinePiece,
    border: PhysicalEdges,
) -> InlinePieceEdges {
    let (mode, direction) = inline_axis(pool, style);
    let cut = LogicalEdges {
        inline_start: if piece.cut_start { 1.0 } else { 0.0 },
        inline_end: if piece.cut_end { 1.0 } else { 0.0 },
        ..LogicalEdges::default()
    }
    .to_physical(mode, direction);
    let mut sides = [border.top, border.right, border.bottom, border.left];
    let mut radii = borders::border_radii(pool, style, target);
    let on = [cut.top, cut.right, cut.bottom, cut.left].map(|v| v > 0.0);
    for (index, cut_side) in on.into_iter().enumerate() {
        if cut_side {
            sides[index] = 0.0;
            radii[index] = CornerRadius::ZERO;
            radii[(index + 1) % 4] = CornerRadius::ZERO;
        }
    }
    let [top, right, bottom, left] = sides;
    InlinePieceEdges {
        cut,
        border: PhysicalEdges {
            top,
            right,
            bottom,
            left,
        },
        radii,
    }
}

pub fn inline_has_background_image(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    pool.effects(pool.paint(box_.paint).effects)
        .background_images
        .iter()
        .any(|image| !matches!(image, BgImage::None))
}

pub fn inline_background_area(
    pool: &StylePool,
    style: StyleId,
    target: PhysicalRect,
    before: f32,
    total: PhysicalSize,
) -> PhysicalRect {
    let (mode, direction) = inline_axis(pool, style);
    let start = LogicalEdges {
        inline_start: 1.0,
        ..LogicalEdges::default()
    }
    .to_physical(mode, direction);
    let mut area = target;
    if start.left > 0.0 {
        (area.x, area.width) = (target.x - before, total.width);
    } else if start.right > 0.0 {
        (area.x, area.width) = (target.x + target.width + before - total.width, total.width);
    } else if start.top > 0.0 {
        (area.y, area.height) = (target.y - before, total.height);
    } else {
        area.y = target.y + target.height + before - total.height;
        area.height = total.height;
    }
    area
}

pub fn outline_may_paint(pool: &StylePool, style: StyleId) -> bool {
    let paint = pool.paint(pool.get(style).paint);
    paint.outline_width > 0.0 && !paint.outline_style.is_none_or_hidden()
}

pub fn paint_inline_outer_shadows<S: PaintSink>(
    sink: &mut S,
    pool: &StylePool,
    style: StyleId,
    target: PhysicalRect,
    radii: [CornerRadius; 4],
    cut: PhysicalEdges,
    shadows: &[crate::BoxShadowParams],
) {
    if !shadows.iter().any(|shadow| !shadow.inset) {
        return;
    }
    let clip = bt::inline_shadow_clip(target, cut, shadows);
    if let Some(clip) = clip {
        sink.push_clip(ClipShape::Rect(clip));
    }
    bs::paint_box_shadows(
        sink,
        target,
        bs::shadow_radii(radii),
        borders::border_corner_shapes(pool, style),
        shadows,
        Some(false),
        None,
        bs::OutsetShadowClip::ToBorderShape,
    );
    if clip.is_some() {
        sink.pop_clip();
    }
}

pub fn is_decoration_boundary(
    pool: &StylePool,
    style: StyleId,
    doc: &Document,
    node: NodeId,
) -> bool {
    let box_ = pool.get(style);
    if box_.float != FloatSide::None
        || matches!(box_.position, PositionKind::Absolute | PositionKind::Fixed)
    {
        return true;
    }
    let display = box_.display;
    if matches!(display, DisplayMode::None | DisplayMode::Contents) {
        return false;
    }
    let inline = is_inline_level_style(pool, style)
        && !matches!(display, DisplayMode::Inline | DisplayMode::InlineListItem);
    inline || (doc.is_quirks_mode() && bt::is_html_table_element(doc, node))
}

pub fn is_item_container(pool: &StylePool, style: StyleId) -> bool {
    use DisplayMode as D;
    match pool.get(style).display {
        D::Flex | D::InlineFlex | D::Grid | D::InlineGrid => true,
        D::FlowRoot | D::FlowRootListItem => true,
        D::InlineFlowRootListItem | D::InlineBlock => true,
        _ => false,
    }
}

pub fn generated_text_fill(pool: &StylePool, style: StyleId) -> Rgba8 {
    let color = match pool.ext_value(pool.get(style).ext, PropertyId::WebkitTextFillColor) {
        Some(ExtValue::Color(color)) => *color,
        _ => ColorRef::CURRENT,
    };
    super::resolve_color(pool, style, color)
}

fn decoration_style(pool: &StylePool, style: StyleId) -> DecorationStyle {
    let ext = pool.get(style).ext;
    match pool.ext_value(ext, PropertyId::TextDecorationStyle) {
        Some(ExtValue::Keyword("double")) => DecorationStyle::Double,
        Some(ExtValue::Keyword("dotted")) => DecorationStyle::Dotted,
        Some(ExtValue::Keyword("dashed")) => DecorationStyle::Dashed,
        Some(ExtValue::Keyword("wavy")) => DecorationStyle::Wavy,
        _ => DecorationStyle::Solid,
    }
}

pub(crate) fn text_decoration_run(
    pool: &StylePool,
    style: StyleId,
    font_size_px: f32,
) -> Option<DecorationRun> {
    if pool.get(style).display == DisplayMode::Contents {
        return None;
    }
    let spec = filters_text::extract_text_decoration(pool, style, font_size_px)?;
    Some(DecorationRun {
        spec,
        style: decoration_style(pool, style),
    })
}

pub use super::tables::glyph_run_style;

pub fn resolved_run_style(
    provider: Option<&dyn PaintResourceProvider>,
    pool: &StylePool,
    style: StyleId,
    font_families: &[FontFamilyEntry],
    generated_fill: bool,
) -> (bool, Rgba8, Vec<TextShadowSpec>, GlyphRunStyle) {
    let paint = pool.paint(pool.get(style).paint);
    let color = if generated_fill {
        generated_text_fill(pool, style)
    } else {
        super::resolve_color(pool, style, super::current_color(pool, style))
    };
    let visible = paint.visibility == Visibility::Visible;
    let shadows = filters_text::extract_text_shadows(pool, style);
    let glyphs = glyph_run_style(provider, pool, style, font_families);
    (visible, color, shadows, glyphs)
}

pub(crate) fn resolve_run_step(
    pool: &StylePool,
    style: StyleId,
    font_size_px: f32,
    below_frag: bool,
    doc: &Document,
    id: NodeId,
) -> (f32, bool, Option<DecorationRun>) {
    let opacity = if below_frag {
        box_opacity(pool, style)
    } else {
        1.0
    };
    let boundary = is_decoration_boundary(pool, style, doc, id);
    let deco = text_decoration_run(pool, style, font_size_px);
    (opacity, boundary, deco)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backgrounds_text as bt;
    use crate::style_extract as st;
    use style::properties::ComputedValues;
    use style::servo_arc::Arc as ServoArc;

    fn styled(
        html: &str,
        selector: &str,
    ) -> (
        StylePool,
        StyleId,
        Document,
        NodeId,
        ServoArc<ComputedValues>,
    ) {
        let (doc, styles) = wave_dom::sand_dom::styled_by_both(html);
        let node = doc
            .query_selector(doc.root(), selector)
            .expect("selector")
            .expect("node");
        let cv = doc.computed_style(node).expect("stylo style");
        let style = styles.style_for(node.index() as usize);
        (styles.pool, style, doc, node, cv)
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn inline_style_reads_match_stylo() {
        let cases = [
            "<div></div>",
            "<div style=\"display: contents\"></div>",
            "<div style=\"display: none\"></div>",
            "<div style=\"display: inline-block\"></div>",
            "<div style=\"display: flex\"></div>",
            "<div style=\"display: inline-flex\"></div>",
            "<div style=\"display: flow-root\"></div>",
            "<div style=\"display: list-item\"></div>",
            "<div style=\"display: inline list-item\"></div>",
            "<div style=\"filter: blur(2px)\"></div>",
            "<div style=\"backdrop-filter: blur(2px)\"></div>",
            "<div style=\"filter: none; backdrop-filter: none\"></div>",
            "<div style=\"opacity: 0.5\"></div>",
            "<div style=\"opacity: 0.5; display: contents\"></div>",
            "<div style=\"mix-blend-mode: multiply\"></div>",
            "<div style=\"isolation: isolate\"></div>",
            "<div style=\"clip-path: circle(50%)\"></div>",
            "<div style=\"outline: 2px solid red\"></div>",
            "<div style=\"outline: 0 solid red\"></div>",
            "<div style=\"outline: 2px hidden red\"></div>",
            "<div style=\"background-image: linear-gradient(red, blue)\"></div>",
            "<div style=\"background-color: red\"></div>",
            "<div style=\"writing-mode: vertical-rl; direction: rtl\"></div>",
            "<div style=\"unicode-bidi: bidi-override; direction: rtl\"></div>",
            "<div style=\"unicode-bidi: bidi-override; direction: ltr\"></div>",
            "<div style=\"-webkit-text-fill-color: red; color: blue\"></div>",
            "<div style=\"text-decoration-line: underline; text-decoration-style: wavy\"></div>",
            "<div style=\"text-shadow: 1px 2px 3px red\"></div>",
        ];
        let rect = crate::rect(10.0, 20.0, 30.0, 40.0);
        let total = PhysicalSize {
            width: 60.0,
            height: 50.0,
        };
        let piece = bt::InlinePiece {
            cut_start: true,
            cut_end: false,
            before: 5.0,
        };
        let border = PhysicalEdges {
            top: 1.0,
            right: 2.0,
            bottom: 3.0,
            left: 4.0,
        };
        for html in cases {
            let (pool, style, doc, node, cv) = styled(html, "div");
            assert_eq!(
                has_effects_filter(&pool, style),
                bt::has_effects_filter(&cv),
                "{html}"
            );
            assert_eq!(box_opacity(&pool, style), bt::box_opacity(&cv), "{html}");
            assert_eq!(
                inline_element_has_effects(&pool, style),
                bt::inline_element_has_effects(&cv),
                "{html}"
            );
            assert_eq!(
                is_inline_level_style(&pool, style),
                bt::is_inline_level_style(&cv),
                "{html}"
            );
            assert_eq!(
                is_item_container(&pool, style),
                bt::is_item_container(&cv),
                "{html}"
            );
            assert_eq!(
                outline_may_paint(&pool, style),
                bt::outline_may_paint(&cv),
                "{html}"
            );
            assert_eq!(
                inline_has_background_image(&pool, style),
                bt::inline_has_background_image(&cv),
                "{html}"
            );
            assert_eq!(inline_axis(&pool, style), bt::inline_axis(&cv), "{html}");
            assert_eq!(
                generated_text_fill(&pool, style),
                bt::generated_text_fill(&cv),
                "{html}"
            );
            assert_eq!(
                is_decoration_boundary(&pool, style, &doc, node),
                bt::is_decoration_boundary(&cv, &doc, node),
                "{html}"
            );
            assert_eq!(
                text_decoration_run(&pool, style, 16.0),
                bt::text_decoration_run(&cv, 16.0),
                "{html}"
            );
            assert_eq!(
                inline_background_area(&pool, style, rect, 5.0, total),
                bt::inline_background_area(&cv, rect, 5.0, total),
                "{html}"
            );
            let edges = inline_piece_edges(&pool, style, rect, piece, border);
            let expected_edges = bt::inline_piece_edges(&cv, rect, piece, border);
            assert_eq!(edges.cut, expected_edges.cut, "{html}");
            assert_eq!(edges.border, expected_edges.border, "{html}");
            assert_eq!(edges.radii, expected_edges.radii, "{html}");
            let mut reach = 0.0_f32;
            for shadow in st::extract_text_shadows(&cv) {
                reach = reach.max(
                    shadow.dx.hypot(shadow.dy) + LINE_CULL_SHADOW_REACH * shadow.blur.max(0.0),
                );
            }
            if let Some(spec) = st::extract_text_decoration(&cv, 16.0) {
                reach = reach.max(16.0 + 2.0 * spec.thickness);
            }
            assert!(
                close(text_run_cull_reach(&pool, style, 16.0), reach),
                "{html}"
            );
            let mut reach = 0.0_f32;
            for shadow in st::extract_box_shadows(&cv, rect, [CornerRadius::ZERO; 4]) {
                if !shadow.inset {
                    reach = reach.max(
                        shadow.offset_x.hypot(shadow.offset_y)
                            + shadow.spread_radius.max(0.0)
                            + LINE_CULL_SHADOW_REACH * shadow.blur_radius.max(0.0),
                    );
                }
            }
            if let Some(outline) = st::extract_outline(&cv) {
                reach = reach.max(outline.width + outline.offset.abs());
            }
            let expected_border = st::computed_border_widths(&cv);
            reach = reach.max(
                expected_border
                    .top
                    .max(expected_border.right)
                    .max(expected_border.bottom)
                    .max(expected_border.left),
            );
            assert!(
                close(decoration_cull_reach(&pool, style, rect), reach),
                "{html}"
            );
            let (visible, color, shadows, _) = resolved_run_style(None, &pool, style, &[], false);
            let expected_visible = matches!(
                cv.get_inherited_box().visibility,
                style::values::computed::Visibility::Visible
            );
            assert_eq!(visible, expected_visible, "{html}");
            assert_eq!(
                color,
                st::absolute_to_rgba8(&cv.get_inherited_text().color),
                "{html}"
            );
            assert_eq!(shadows, st::extract_text_shadows(&cv), "{html}");
            let step = resolve_run_step(&pool, style, 16.0, true, &doc, node);
            assert_eq!(step.0, bt::box_opacity(&cv), "{html}");
            assert_eq!(
                step.1,
                bt::is_decoration_boundary(&cv, &doc, node),
                "{html}"
            );
            assert_eq!(step.2, bt::text_decoration_run(&cv, 16.0), "{html}");
        }
    }
}
