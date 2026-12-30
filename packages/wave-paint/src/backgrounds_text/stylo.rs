// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style reads and inline painting that go through a Stylo computed style.

use super::decorations::{
    fallback_decorations, is_html_table_element, DecorationList, DecorationRun, DecorationStyle,
};
use super::inline_box::{InlinePiece, InlinePieceEdges};
use super::line_box::{
    inline_effect_specs, line_bounds, text_run_rect, InlineEffectStep, LineCullCache,
    LineInlineCache, LinePaintContext,
};
use super::text_clip::{TextClipBackground, TextClipBoxes};
use super::text_run::ResolvedTextRunStyle;
use crate::borders_shadows::CornerRadius;
use crate::effects_replaced::EffectLayerSpec;
use crate::element_lookup::{resolve_box_element, resolve_element_node};
use crate::style_extract::{
    absolute_to_rgba8, border_radii, computed_border_widths, extract_background_clip_text_layers,
    extract_inline_effect_spec, extract_text_decoration, extract_text_shadows,
    has_background_clip_text, resolve_color, text_run_font,
};
use crate::{GlyphRunStyle, PaintResourceProvider, Rgba8};
use rustc_hash::FxHashMap;
use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::{LineBox, LineItem};
use wave_layout::geometry::{
    Direction, LogicalEdges, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode,
};
use wave_layout::view::{LayoutView, Piece};
use wave_layout::BoxId;
use wave_text::fonts::FontStyle;

fn decoration_style(kind: style::values::computed::TextDecorationStyle) -> DecorationStyle {
    use style::values::computed::TextDecorationStyle as Style;
    match kind {
        Style::Dotted => DecorationStyle::Dotted,
        Style::Dashed => DecorationStyle::Dashed,
        Style::Double => DecorationStyle::Double,
        Style::Wavy => DecorationStyle::Wavy,
        Style::Solid | Style::None => DecorationStyle::Solid,
    }
}

#[cfg(test)]
pub(crate) fn has_effects_filter(cv: &ComputedValues) -> bool {
    let effects = cv.get_effects();
    !effects.filter.0.is_empty() || !effects.backdrop_filter.0.is_empty()
}

pub(crate) fn inline_chain_has_filter(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    start: NodeId,
    cache: &mut LineCullCache,
) -> Option<bool> {
    let styles = doc.styles();
    crate::sand_style::text_runs::inline_chain_has_filter(ctx, doc, &styles, start, cache)
}

pub(crate) fn compute_run_cull_reach(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    node_id: Option<NodeId>,
    generated_by: Option<BoxId>,
    font_size_px: f32,
    cache: &mut LineCullCache,
) -> Option<f32> {
    let styles = doc.styles();
    crate::sand_style::inline_text::text_run_cull_reach(
        ctx,
        &styles,
        doc,
        node_id,
        generated_by,
        font_size_px,
        cache,
    )
}

pub(crate) fn decoration_cull_reach(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    item: &LineItem,
    cache: &mut LineCullCache,
) -> Option<f32> {
    let styles = doc.styles();
    crate::sand_style::inline_text::decoration_cull_reach(ctx, &styles, doc, item, cache)
}

pub(crate) fn pseudo_effect_specs(
    ctx: &LinePaintContext<'_>,
    origin: NodeId,
    cv: Option<&ComputedValues>,
    rect: PhysicalRect,
    cache: &mut LineInlineCache,
) -> Vec<EffectLayerSpec> {
    let Some(doc) = ctx.doc else {
        return Vec::new();
    };
    let styles = doc.styles();
    let mut specs = inline_effect_specs(ctx, &styles, origin, None, None, Some(rect), cache);
    if let Some(cv) = cv.filter(|cv| inline_element_has_effects(cv)) {
        specs.push(extract_inline_effect_spec(cv, doc, rect));
    }
    specs
}

/// The opacity of the box `cv` generates. `display: contents` generates none, so the opacity of
/// a slot does not reach the text assigned to it.
pub(crate) fn box_opacity(cv: &ComputedValues) -> f32 {
    if cv.get_box().display.is_contents() {
        return 1.0;
    }
    cv.get_effects().opacity.clamp(0.0, 1.0)
}

pub(crate) fn inline_ancestor_opacity(
    ctx: &LinePaintContext<'_>,
    nearest: Option<NodeId>,
    cache: &mut FxHashMap<NodeId, f32>,
) -> f32 {
    let Some(doc) = ctx.doc else {
        return 1.0;
    };
    let styles = doc.styles();
    crate::sand_style::text_runs::inline_ancestor_opacity(ctx, &styles, nearest, cache)
}

pub(crate) fn inline_element_has_effects(cv: &style::properties::ComputedValues) -> bool {
    use style::values::computed::basic_shape::ClipPath;
    use style::values::computed::{Blend, Isolation};
    let effects = cv.get_effects();
    !effects.filter.0.is_empty()
        || !effects.backdrop_filter.0.is_empty()
        || effects.mix_blend_mode != Blend::Normal
        || matches!(cv.get_box().isolation, Isolation::Isolate)
        || !matches!(cv.get_svg().clip_path, ClipPath::None)
}

#[cfg(test)]
pub(crate) fn is_inline_level_style(cv: &style::properties::ComputedValues) -> bool {
    use style::values::specified::box_::DisplayOutside;
    let display = cv.get_box().display;
    !display.is_none() && display.outside() == DisplayOutside::Inline
}

pub(crate) fn inline_effect_step(
    doc: &Document,
    id: NodeId,
    candidate_rect: PhysicalRect,
) -> Option<InlineEffectStep> {
    doc.style_id(id)?;
    let styles = doc.styles();
    crate::sand_style::text_runs::inline_effect_step(&styles, doc, id, candidate_rect)
}

pub(crate) fn inline_axis(cv: &ComputedValues) -> (WritingMode, Direction) {
    let box_style = cv.get_inherited_box();
    let mode = match *box_style.get_writing_mode() {
        style::values::computed::WritingModeProperty::HorizontalTb => WritingMode::HorizontalTb,
        style::values::computed::WritingModeProperty::VerticalRl => WritingMode::VerticalRl,
        style::values::computed::WritingModeProperty::VerticalLr => WritingMode::VerticalLr,
        style::values::computed::WritingModeProperty::SidewaysRl => WritingMode::SidewaysRl,
        style::values::computed::WritingModeProperty::SidewaysLr => WritingMode::SidewaysLr,
    };
    let direction = match *box_style.get_direction() {
        style::values::computed::DirectionProperty::Ltr => Direction::Ltr,
        style::values::computed::DirectionProperty::Rtl => Direction::Rtl,
    };
    (mode, direction)
}

pub(crate) fn inline_piece_edges(
    cv: &ComputedValues,
    target: PhysicalRect,
    piece: InlinePiece,
    border: PhysicalEdges,
) -> InlinePieceEdges {
    let (mode, direction) = inline_axis(cv);
    let side = |on: bool| if on { 1.0 } else { 0.0 };
    let cut = LogicalEdges {
        inline_start: side(piece.cut_start),
        inline_end: side(piece.cut_end),
        block_start: 0.0,
        block_end: 0.0,
    }
    .to_physical(mode, direction);
    let mut border = border;
    let mut radii = border_radii(cv, target);
    if cut.top > 0.0 {
        border.top = 0.0;
        radii[0] = CornerRadius::ZERO;
        radii[1] = CornerRadius::ZERO;
    }
    if cut.right > 0.0 {
        border.right = 0.0;
        radii[1] = CornerRadius::ZERO;
        radii[2] = CornerRadius::ZERO;
    }
    if cut.bottom > 0.0 {
        border.bottom = 0.0;
        radii[2] = CornerRadius::ZERO;
        radii[3] = CornerRadius::ZERO;
    }
    if cut.left > 0.0 {
        border.left = 0.0;
        radii[3] = CornerRadius::ZERO;
        radii[0] = CornerRadius::ZERO;
    }
    InlinePieceEdges { cut, border, radii }
}

pub(crate) fn inline_has_background_image(cv: &ComputedValues) -> bool {
    cv.get_background()
        .background_image
        .0
        .iter()
        .any(|image| !matches!(image, style::values::computed::Image::None))
}

pub(crate) fn inline_background_area(
    cv: &ComputedValues,
    target: PhysicalRect,
    before: f32,
    total: PhysicalSize,
) -> PhysicalRect {
    let (mode, direction) = inline_axis(cv);
    let start = LogicalEdges {
        inline_start: 1.0,
        inline_end: 0.0,
        block_start: 0.0,
        block_end: 0.0,
    }
    .to_physical(mode, direction);
    let mut area = target;
    if start.left > 0.0 {
        area.x = target.x - before;
        area.width = total.width;
    } else if start.right > 0.0 {
        area.x = target.x + target.width + before - total.width;
        area.width = total.width;
    } else if start.top > 0.0 {
        area.y = target.y - before;
        area.height = total.height;
    } else {
        area.y = target.y + target.height + before - total.height;
        area.height = total.height;
    }
    area
}

pub(crate) fn outline_may_paint(cv: &ComputedValues) -> bool {
    use style::values::computed::OutlineStyle;
    use style::values::specified::BorderStyle;
    let outline = cv.get_outline();
    if outline.outline_width.0.to_f32_px() <= 0.0 {
        return false;
    }
    match outline.outline_style {
        OutlineStyle::Auto => true,
        OutlineStyle::BorderStyle(style) => {
            !matches!(style, BorderStyle::None | BorderStyle::Hidden)
        }
    }
}

pub(crate) fn is_decoration_boundary(
    cv: &style::properties::ComputedValues,
    doc: &Document,
    node: NodeId,
) -> bool {
    use style::values::specified::box_::{DisplayInside, DisplayOutside};
    let b = cv.get_box();
    if b.float.is_floating() || b.position.is_absolutely_positioned() {
        return true;
    }
    let display = b.display;
    if display.is_none() || display.is_contents() {
        return false;
    }
    if display.outside() == DisplayOutside::Inline && display.inside() != DisplayInside::Flow {
        return true;
    }
    doc.is_quirks_mode() && is_html_table_element(doc, node)
}

/// Whether `cv` is a container whose items paint as units of their own, so its opacity reaches
/// text through the item's fragment rather than through the text.
pub(crate) fn is_item_container(cv: &ComputedValues) -> bool {
    use style::values::specified::box_::DisplayInside;
    matches!(
        cv.get_box().display.inside(),
        DisplayInside::Flex
            | DisplayInside::Grid
            | DisplayInside::GridLanes
            | DisplayInside::FlowRoot
    )
}

/// The pseudo-element behind generated text or a first letter. `style` is `None` when no rule
/// matches the pseudo, which then paints with what it inherits from `origin`.
pub(crate) struct GeneratedText {
    pub(crate) origin: NodeId,
    pub(crate) style: Option<ServoArc<ComputedValues>>,
    pub(crate) is_marker: bool,
    pub(crate) is_first_line: bool,
    pub(crate) owns_fragment: bool,
}

fn resolve_generated_text(
    ctx: &LinePaintContext<'_>,
    frag_box_id: Option<BoxId>,
    box_id: BoxId,
) -> Option<GeneratedText> {
    let provider = ctx.provider?;
    let source = provider.generating_pseudo(box_id)?;
    Some(GeneratedText {
        origin: source.origin,
        style: source.style(ctx.doc?),
        is_marker: source.pseudo.is_marker(),
        is_first_line: source.pseudo.is_first_line(),
        owns_fragment: frag_box_id
            .is_some_and(|frag| provider.generating_pseudo(frag) == Some(source)),
    })
}

/// Resolve the pseudo-element behind `item`, keeping the last one in `last`: a nested
/// `::first-letter` costs a cascade, and one box yields a run per font and per line.
pub(crate) fn generated_text_for<'a>(
    ctx: &LinePaintContext<'_>,
    frag_box_id: Option<BoxId>,
    item: &LineItem,
    last: &'a mut Option<(BoxId, Option<GeneratedText>)>,
) -> Option<&'a GeneratedText> {
    let LineItem::TextRun {
        node_id,
        generated_by,
        ..
    } = item
    else {
        return None;
    };
    let own_line = node_id.is_none().then_some(frag_box_id).flatten();
    let box_id = generated_by.or(own_line)?;
    if last.as_ref().is_none_or(|(id, _)| *id != box_id) {
        *last = Some((box_id, resolve_generated_text(ctx, frag_box_id, box_id)));
    }
    last.as_ref()?.1.as_ref()
}

pub(crate) fn generated_text_fill(cv: &ComputedValues) -> Rgba8 {
    let text = cv.get_inherited_text();
    resolve_color(&text._webkit_text_fill_color, &text.color)
}

/// The line `cv` draws through the text in its box. Decorations propagate through boxes and are
/// not inherited, so an element with `display: contents` draws none.
pub(crate) fn text_decoration_run(cv: &ComputedValues, font_size_px: f32) -> Option<DecorationRun> {
    if cv.get_box().display.is_contents() {
        return None;
    }
    extract_text_decoration(cv, font_size_px).map(|spec| DecorationRun {
        spec,
        style: decoration_style(cv.get_text().text_decoration_style),
    })
}

pub(crate) fn glyph_run_style(
    provider: Option<&dyn PaintResourceProvider>,
    cv: &ComputedValues,
) -> GlyphRunStyle {
    let (weight, font_style, stretch) = text_run_font(cv);
    let italic = font_style != FontStyle::Normal;
    let synthetic_oblique = italic
        && provider.is_some_and(|provider| {
            let box_style = wave_layout::style_extract::extract_box_style(cv);
            provider.synthetic_oblique(&box_style.font_families, weight, font_style, stretch)
        });
    GlyphRunStyle {
        weight,
        italic,
        synthetic_oblique,
    }
}

fn first_line_run_style(
    doc: &Document,
    element: NodeId,
    origin: NodeId,
    pseudo: &ServoArc<ComputedValues>,
) -> ServoArc<ComputedValues> {
    let is_inline = |node: NodeId| {
        doc.with_computed_style(node, |cv| {
            let display = *cv.get_box().get_display();
            display.outside() == style::values::specified::box_::DisplayOutside::Inline
                || display.is_contents()
        })
        .unwrap_or(false)
    };
    if element == origin || !is_inline(element) {
        return pseudo.clone();
    }
    let mut chain = Vec::new();
    let mut current = element;
    loop {
        let Some(parent) = flat_parent(doc, current) else {
            return pseudo.clone();
        };
        chain.push(current);
        if parent == origin || !is_inline(parent) {
            break;
        }
        current = parent;
    }
    let mut parent_style = pseudo.clone();
    for &node in chain.iter().rev() {
        let layout_parent = flat_parent(doc, node).and_then(|parent| doc.computed_style(parent));
        let Some(style) = doc.style_with_parent(node, &parent_style, layout_parent.as_ref()) else {
            return pseudo.clone();
        };
        parent_style = style;
    }
    parent_style
}

pub(crate) fn resolve_text_run_style(
    ctx: &LinePaintContext<'_>,
    generated: Option<&GeneratedText>,
    item: &LineItem,
) -> Option<ResolvedTextRunStyle> {
    let LineItem::TextRun {
        node_id,
        font_size_px,
        ..
    } = item
    else {
        return Some(ResolvedTextRunStyle {
            color: ctx.text_color,
            opacity: ctx.opacity,
            decorations: fallback_decorations(ctx.decoration),
            shadows: Vec::new(),
            glyph_style: GlyphRunStyle::default(),
            rtl_override: false,
        });
    };
    let rtl_override = node_id.is_some_and(|id| text_run_rtl_override(ctx, Some(id)));
    let fallback = |decorations| ResolvedTextRunStyle {
        color: ctx.text_color,
        opacity: ctx.opacity,
        decorations,
        shadows: Vec::new(),
        glyph_style: GlyphRunStyle::default(),
        rtl_override,
    };
    let Some(doc) = ctx.doc else {
        if ctx.fragment_hidden {
            return None;
        }
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    // A run with neither a DOM node nor a pseudo-element, such as an ellipsis, paints with
    // its line owner's style and visibility. A pseudo-element brings its own.
    if node_id.is_none() && generated.is_none() && ctx.fragment_hidden {
        return None;
    }
    let origin = generated.map(|text| text.origin);
    let Some(node) = node_id.or(origin).or(ctx.frag_node) else {
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    let Some(element) = resolve_element_node(doc, node) else {
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    let pseudo_style: Option<ServoArc<ComputedValues>> = match generated {
        Some(text) if text.is_first_line => text
            .style
            .as_ref()
            .map(|pseudo| first_line_run_style(doc, element, text.origin, pseudo)),
        Some(text) => text.style.clone(),
        None => None,
    };
    let run_style = |cv: &ComputedValues| {
        (
            matches!(
                cv.get_inherited_box().visibility,
                style::values::computed::Visibility::Visible
            ),
            if node_id.is_none() || generated.is_some() {
                generated_text_fill(cv)
            } else {
                absolute_to_rgba8(&cv.get_inherited_text().color)
            },
            extract_text_shadows(cv),
            glyph_run_style(ctx.provider, cv),
        )
    };
    let resolved = match pseudo_style.as_deref() {
        Some(cv) => Some(run_style(cv)),
        None => doc.with_computed_style(element, run_style),
    };
    let Some((visible, color, shadows, glyph_style)) = resolved else {
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    if !visible {
        return None;
    }
    let mut inline_opacity = 1.0_f32;
    let mut decorations = DecorationList::new();
    // An inline pseudo-element has no effect scope, so the run applies its opacity. Without a
    // line owner the origin's opacity is already an enclosing scope.
    let mut below_frag = generated.is_none() || node_id.is_some() || ctx.frag_node.is_some();
    let mut is_detached = generated.is_some_and(|text| text.is_marker && text.owns_fragment);
    if let Some(cv) = pseudo_style.as_deref() {
        if generated.is_some_and(|text| !text.owns_fragment) {
            inline_opacity = box_opacity(cv);
        }
        if let Some(run) = text_decoration_run(cv, *font_size_px) {
            decorations.push(run);
        }
        is_detached |= is_decoration_boundary(cv, doc, element);
    }
    let mut cur = (!is_detached).then_some(element);
    let root = doc.root();
    while let Some(id) = cur {
        if id == root {
            break;
        }
        if Some(id) == ctx.frag_node {
            below_frag = false;
        }
        let step = doc.with_computed_style(id, |cv| {
            let opacity = if below_frag { box_opacity(cv) } else { 1.0 };
            let boundary = is_decoration_boundary(cv, doc, id);
            below_frag &= !is_item_container(cv);
            (opacity, boundary, text_decoration_run(cv, *font_size_px))
        });
        let mut boundary = false;
        if let Some((opacity, is_boundary, deco)) = step {
            inline_opacity *= opacity;
            if let Some(run) = deco {
                decorations.push(run);
            }
            boundary = is_boundary;
        }
        if boundary {
            break;
        }
        cur = flat_parent(doc, id);
    }
    if decorations.is_empty() {
        decorations = fallback_decorations(ctx.decoration);
    }
    Some(ResolvedTextRunStyle {
        color,
        opacity: (inline_opacity * ctx.opacity).clamp(0.0, 1.0),
        decorations,
        shadows,
        glyph_style,
        rtl_override,
    })
}

pub(crate) fn text_run_rtl_override(ctx: &LinePaintContext<'_>, node_id: Option<NodeId>) -> bool {
    let Some(doc) = ctx.doc else {
        return false;
    };
    let Some(element) = node_id.and_then(|id| resolve_box_element(doc, id)) else {
        return false;
    };
    let Some(style) = doc.style_id(element) else {
        return false;
    };
    let styles = doc.styles();
    crate::sand_style::text_clip::rtl_override(&styles.pool, style)
}

impl TextClipBoxes {
    pub(crate) fn of_inline(target: PhysicalRect, cv: &ComputedValues) -> Self {
        Self {
            border_rect: target,
            padding_rect: target,
            content_rect: target,
            border: computed_border_widths(cv),
            padding: PhysicalEdges::default(),
        }
    }
}

pub(crate) fn text_clip_layers(
    ctx: &LinePaintContext<'_>,
    cv: &ComputedValues,
    element: NodeId,
    boxes: &TextClipBoxes,
) -> Option<TextClipBackground> {
    let radii = border_radii(cv, boxes.border_rect);
    let layers = extract_background_clip_text_layers(
        cv,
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn text_clip_background(
    ctx: &LinePaintContext<'_>,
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
    if let Some((text, cv)) = generated.and_then(|text| Some((text, text.style.as_deref()?))) {
        if has_background_clip_text(cv) {
            let boxes = if text.owns_fragment {
                TextClipBoxes::of_fragment(ctx, view, fragment)?
            } else {
                let run = text_run_rect(ctx, line, item);
                let mut target = line_bounds(ctx, line).unwrap_or(run);
                if !*is_vertical {
                    (target.x, target.width) = (run.x, run.width);
                }
                TextClipBoxes::of_inline(target, cv)
            };
            let own = text_clip_layers(ctx, cv, text.origin, &boxes);
            if own.is_some() {
                return own;
            }
        }
    }
    let element = resolve_box_element(doc, node_id.or(ctx.frag_node)?)?;
    doc.with_computed_style(element, |cv| {
        if !has_background_clip_text(cv) {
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
            TextClipBoxes::of_inline(target, cv)
        };
        text_clip_layers(ctx, cv, element, &boxes)
    })
    .flatten()
}

fn element_has_text_clip(
    doc: &Document,
    element: NodeId,
    cache: &mut FxHashMap<NodeId, bool>,
) -> bool {
    let styles = doc.styles();
    crate::sand_style::text_runs::element_has_text_clip(&styles, element, cache)
}

pub(crate) fn text_clip_may_apply(
    ctx: &LinePaintContext<'_>,
    item: &LineItem,
    generated: Option<&GeneratedText>,
    cache: &mut FxHashMap<NodeId, bool>,
) -> bool {
    let Some(doc) = ctx.doc else {
        return false;
    };
    if generated
        .and_then(|text| text.style.as_deref())
        .is_some_and(has_background_clip_text)
    {
        return true;
    }
    let LineItem::TextRun { node_id, .. } = item else {
        return false;
    };
    let Some(owner) = node_id.or(ctx.frag_node) else {
        return false;
    };
    let Some(element) = resolve_box_element(doc, owner) else {
        return false;
    };
    element_has_text_clip(doc, element, cache)
}
