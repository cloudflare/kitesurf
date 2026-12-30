// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline text and decoration reads from a Sand computed style.

use sand::cascade::DocumentStyles;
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
use wave_layout::BoxId;

use super::box_styles::pseudo_source_style;
use super::text_runs::inline_chain_has_filter;
use super::{borders, filters_text};
use crate::backgrounds_text::line_box::LineCullCache;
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

fn run_cull_reach(pool: &StylePool, style: StyleId, font_size_px: f32) -> f32 {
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

pub(crate) fn text_run_cull_reach(
    ctx: &bt::LinePaintContext<'_>,
    styles: &DocumentStyles,
    doc: &Document,
    node_id: Option<NodeId>,
    generated_by: Option<BoxId>,
    font_size_px: f32,
    cache: &mut LineCullCache,
) -> Option<f32> {
    let pool = &styles.pool;
    let pseudo = generated_by.and_then(|box_id| {
        let source = ctx.provider?.generating_pseudo(box_id)?;
        Some((source.origin, pseudo_source_style(styles, source)))
    });
    let start = node_id
        .or_else(|| pseudo.as_ref().map(|(origin, _)| *origin))
        .or(ctx.frag_node)?;
    let pseudo_style = pseudo.as_ref().and_then(|(_, style)| *style);
    if pseudo_style.is_some_and(|style| has_effects_filter(pool, style)) {
        return None;
    }
    let element = crate::element_lookup::resolve_element_node(doc, start)?;
    if inline_chain_has_filter(ctx, doc, styles, element, cache)? {
        return None;
    }
    let style = pseudo_style.unwrap_or_else(|| styles.style_for(element.index() as usize));
    Some(run_cull_reach(pool, style, font_size_px))
}

fn decoration_reach(pool: &StylePool, style: StyleId, target: PhysicalRect) -> f32 {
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

pub(crate) fn decoration_cull_reach(
    ctx: &bt::LinePaintContext<'_>,
    styles: &DocumentStyles,
    doc: &Document,
    item: &wave_layout::fragment::LineItem,
    cache: &mut LineCullCache,
) -> Option<f32> {
    let wave_layout::fragment::LineItem::InlineBoxDecoration {
        rect: local,
        margin_offset_x,
        node_id,
        generated_by,
        ..
    } = item
    else {
        return None;
    };
    let pool = &styles.pool;
    let target =
        crate::backgrounds_text::line_box::decoration_target(ctx, *local, *margin_offset_x);
    let pseudo = generated_by
        .and_then(|id| super::box_styles::BoxStyles::new(styles, ctx.provider).pseudo_box(id));
    let (origin, pseudo_style) = match pseudo {
        Some(pseudo) => (pseudo.origin, Some(pseudo.style)),
        None => (
            crate::element_lookup::resolve_element_node(doc, (*node_id)?)?,
            None,
        ),
    };
    if pseudo_style.is_some_and(|style| has_effects_filter(pool, style)) {
        return None;
    }
    if inline_chain_has_filter(ctx, doc, styles, origin, cache)? {
        return None;
    }
    let style = pseudo_style.unwrap_or_else(|| styles.style_for(origin.index() as usize));
    Some(decoration_reach(pool, style, target))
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
    matches!(
        pool.get(style).display,
        D::Inline
            | D::InlineBlock
            | D::InlineFlex
            | D::InlineGrid
            | D::InlineTable
            | D::InlineListItem
            | D::InlineFlowRootListItem
            | D::Ruby
    )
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
    matches!(
        pool.get(style).display,
        D::Flex
            | D::InlineFlex
            | D::Grid
            | D::InlineGrid
            | D::FlowRoot
            | D::FlowRootListItem
            | D::InlineFlowRootListItem
            | D::InlineBlock
    )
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
mod tests;
