// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style reads and inline painting that go through a Stylo computed style.

use super::backgrounds::paint_backgrounds;
use super::decorations::{
    fallback_decorations, is_html_table_element, DecorationList, DecorationRun, DecorationStyle,
};
use super::inline_box::{inline_piece_total, inline_shadow_clip, InlinePiece, InlinePieceEdges};
use super::line_box::{
    decoration_target, inline_effect_specs, line_bounds, paint_with_inline_effects, text_run_rect,
    InlineChainFold, InlineEffectStep, InlineRunStyle, LineCullCache, LineInlineCache,
    LinePaintContext, LINE_CULL_SHADOW_REACH,
};
use super::text_clip::{TextClipBackground, TextClipBoxes};
use super::text_run::ResolvedTextRunStyle;
use crate::borders_shadows::CornerRadius;
use crate::box_styles::PseudoBox;
use crate::effects_replaced::{extract_mask_spec, EffectLayerSpec};
use crate::style_extract::{
    absolute_to_rgba8, border_radii, computed_border_widths, extract_background_clip_text_layers,
    extract_background_layers_with_viewport, extract_border_spec_with_radii,
    extract_inline_effect_spec, extract_text_decoration, extract_text_shadows, has_background,
    has_background_clip_text, resolve_box_element, resolve_color, resolve_element_node,
    text_run_font,
};
use crate::{ClipShape, GlyphRunStyle, PaintPartKind, PaintResourceProvider, PaintSink, Rgba8};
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
    if let Some(&has) = cache.filters.get(&start) {
        return Some(has);
    }
    let mut current = Some(start);
    let mut has = false;
    while let Some(id) = current {
        if Some(id) == ctx.frag_node {
            break;
        }
        let (inline_level, filter) = doc.with_computed_style(id, |cv| {
            if cv.get_box().display.is_contents() {
                return (true, false);
            }
            if !is_inline_level_style(cv) {
                return (false, false);
            }
            (true, has_effects_filter(cv))
        })?;
        has |= filter;
        if !inline_level {
            break;
        }
        current = flat_parent(doc, id);
    }
    cache.filters.insert(start, has);
    Some(has)
}

pub(crate) fn compute_run_cull_reach(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    node_id: Option<NodeId>,
    generated_by: Option<BoxId>,
    font_size_px: f32,
    cache: &mut LineCullCache,
) -> Option<f32> {
    let pseudo = generated_by.and_then(|box_id| {
        let source = ctx.provider?.generating_pseudo(box_id)?;
        Some((source.origin, source.style(doc)))
    });
    let start = node_id
        .or_else(|| pseudo.as_ref().map(|(origin, _)| *origin))
        .or(ctx.frag_node)?;
    let pseudo_style = pseudo.as_ref().and_then(|(_, style)| style.clone());
    if pseudo_style.as_deref().is_some_and(has_effects_filter) {
        return None;
    }
    let element = resolve_element_node(doc, start)?;
    if inline_chain_has_filter(ctx, doc, element, cache)? {
        return None;
    }
    let reach_for = |cv: &ComputedValues| {
        let mut reach = 0.0_f32;
        for shadow in extract_text_shadows(cv) {
            reach = reach
                .max(shadow.dx.hypot(shadow.dy) + LINE_CULL_SHADOW_REACH * shadow.blur.max(0.0));
        }
        if let Some(spec) = extract_text_decoration(cv, font_size_px) {
            reach = reach.max(font_size_px + 2.0 * spec.thickness);
        }
        reach
    };
    match pseudo_style.as_deref() {
        Some(cv) => Some(reach_for(cv)),
        None => doc.with_computed_style(element, reach_for),
    }
}

pub(crate) fn decoration_cull_reach(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    item: &LineItem,
    cache: &mut LineCullCache,
) -> Option<f32> {
    let LineItem::InlineBoxDecoration {
        rect: local,
        margin_offset_x,
        node_id,
        generated_by,
        ..
    } = item
    else {
        return None;
    };
    let target = decoration_target(ctx, *local, *margin_offset_x);
    let pseudo = generated_by.and_then(|id| ctx.pseudo_box(Some(id)));
    let (origin, pseudo_style) = match pseudo {
        Some(pseudo) => (pseudo.origin, Some(pseudo.style)),
        None => (resolve_element_node(doc, (*node_id)?)?, None),
    };
    if pseudo_style.as_deref().is_some_and(has_effects_filter) {
        return None;
    }
    if inline_chain_has_filter(ctx, doc, origin, cache)? {
        return None;
    }
    let reach_for = |cv: &ComputedValues| {
        let mut reach = 0.0_f32;
        let radii = [CornerRadius::ZERO; 4];
        for shadow in crate::style_extract::extract_box_shadows(cv, target, radii) {
            if !shadow.inset {
                reach = reach.max(
                    shadow.offset_x.hypot(shadow.offset_y)
                        + shadow.spread_radius.max(0.0)
                        + LINE_CULL_SHADOW_REACH * shadow.blur_radius.max(0.0),
                );
            }
        }
        if let Some(outline) = crate::style_extract::extract_outline(cv) {
            reach = reach.max(outline.width + outline.offset.abs());
        }
        let border = computed_border_widths(cv);
        reach.max(
            border
                .top
                .max(border.right)
                .max(border.bottom)
                .max(border.left),
        )
    };
    match pseudo_style.as_deref() {
        Some(cv) => Some(reach_for(cv)),
        None => doc.with_computed_style(origin, reach_for),
    }
}

pub(crate) fn pseudo_effect_specs(
    ctx: &LinePaintContext<'_>,
    origin: NodeId,
    cv: Option<&ComputedValues>,
    rect: PhysicalRect,
    cache: &mut LineInlineCache,
) -> Vec<EffectLayerSpec> {
    let mut specs = inline_effect_specs(ctx, origin, None, None, Some(rect), cache);
    if let Some((doc, cv)) = ctx.doc.zip(cv.filter(|cv| inline_element_has_effects(cv))) {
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
    let root = doc.root();
    let Some(id) = nearest else {
        return 1.0;
    };
    if id == root || Some(id) == ctx.frag_node {
        return 1.0;
    }
    if let Some(&value) = cache.get(&id) {
        return value.clamp(0.0, 1.0);
    }
    let mut path: Vec<(NodeId, f32, bool)> = Vec::new();
    let mut base = 1.0_f32;
    let mut current = Some(id);
    while let Some(cur) = current {
        if cur == root || Some(cur) == ctx.frag_node {
            break;
        }
        if let Some(&value) = cache.get(&cur) {
            base = value;
            break;
        }
        let Some((value, boundary)) = doc.with_computed_style(cur, |cv| {
            let boundary = is_decoration_boundary(cv, doc, cur) || is_item_container(cv);
            (box_opacity(cv), boundary)
        }) else {
            break;
        };
        path.push((cur, value, boundary));
        if boundary {
            break;
        }
        current = flat_parent(doc, cur);
    }
    let mut running = base;
    for &(node, value, boundary) in path.iter().rev() {
        running = if boundary { value } else { value * running };
        cache.insert(node, running);
    }
    running.clamp(0.0, 1.0)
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
    doc.with_computed_style(id, |cv| {
        if cv.get_box().display.is_contents() {
            return InlineEffectStep::Continue;
        }
        if !is_inline_level_style(cv) {
            return InlineEffectStep::Stop;
        }
        if !inline_element_has_effects(cv) {
            return InlineEffectStep::Continue;
        }
        InlineEffectStep::Apply(crate::style_extract::extract_inline_effect_spec(
            cv,
            doc,
            candidate_rect,
        ))
    })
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

fn paint_inline_outer_shadows<S: PaintSink>(
    sink: &mut S,
    cv: &ComputedValues,
    target: PhysicalRect,
    radii: [CornerRadius; 4],
    cut: PhysicalEdges,
    shadows: &[crate::BoxShadowParams],
) {
    if !shadows.iter().any(|shadow| !shadow.inset) {
        return;
    }
    let clip = inline_shadow_clip(target, cut, shadows);
    if let Some(clip) = clip {
        sink.push_clip(ClipShape::Rect(clip));
    }
    crate::borders_shadows::paint_box_shadows(
        sink,
        target,
        crate::borders_shadows::shadow_radii(radii),
        crate::style_extract::border_corner_shapes(cv),
        shadows,
        Some(false),
        None,
        crate::borders_shadows::OutsetShadowClip::ToBorderShape,
    );
    if clip.is_some() {
        sink.pop_clip();
    }
}

fn paint_inline_inset_shadows<S: PaintSink>(
    sink: &mut S,
    cv: &ComputedValues,
    target: PhysicalRect,
    edges: &InlinePieceEdges,
    shadows: &[crate::BoxShadowParams],
) {
    if !shadows.iter().any(|shadow| shadow.inset) {
        return;
    }
    let border = edges.border;
    let padding = PhysicalRect {
        x: target.x + border.left,
        y: target.y + border.top,
        width: (target.width - border.left - border.right).max(0.0),
        height: (target.height - border.top - border.bottom).max(0.0),
    };
    let padding_radii =
        crate::style_extract::padding_clip_elliptical_radii_from(edges.radii, border);
    crate::borders_shadows::paint_box_shadows(
        sink,
        padding,
        crate::borders_shadows::shadow_radii(padding_radii),
        crate::style_extract::border_corner_shapes(cv),
        shadows,
        Some(true),
        Some(crate::elliptical_radii_xy(padding_radii)),
        crate::borders_shadows::OutsetShadowClip::ToBorderShape,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_inline_decoration<S: PaintSink>(
    sink: &mut S,
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    fragment: Piece,
    node_id: Option<NodeId>,
    target: PhysicalRect,
    alpha: f32,
    piece: InlinePiece,
) {
    if let Some(doc) = ctx.doc {
        if let Some(element) = node_id.and_then(|node| resolve_element_node(doc, node)) {
            doc.with_computed_style(element, |cv| {
                paint_inline_box(
                    sink,
                    ctx,
                    view,
                    fragment,
                    cv,
                    element,
                    Some(element),
                    None,
                    target,
                    alpha,
                    piece,
                );
            });
        }
        return;
    }
    if ctx.fragment_hidden && node_id.is_none() {
        return;
    }
    let pushed = alpha < 1.0;
    if pushed {
        sink.push_opacity(alpha);
    }
    let color = ctx.decoration.map_or(ctx.text_color, |spec| spec.color);
    sink.fill_rect(target, color);
    if pushed {
        sink.pop_opacity();
    }
}

/// Paint the box of an inline `::before` or `::after`. It has no fragment, so unlike a block
/// one its effects, opacity and mask are applied here instead of by an effect scope.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_pseudo_inline_box<S: PaintSink>(
    sink: &mut S,
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    fragment: Piece,
    cache: &mut LineInlineCache,
    pseudo: &PseudoBox,
    generated_by: Option<BoxId>,
    target: PhysicalRect,
    piece: InlinePiece,
) {
    let (origin, cv) = (pseudo.origin, &*pseudo.style);
    let effects = pseudo_effect_specs(ctx, origin, Some(cv), target, cache);
    let ancestor_opacity = match ctx.frag_node {
        Some(_) => inline_ancestor_opacity(ctx, Some(origin), &mut cache.opacity),
        None => 1.0,
    };
    let alpha = cv.get_effects().opacity * ancestor_opacity * ctx.opacity;
    let mut mask = extract_mask_spec(
        cv,
        Some(origin),
        target,
        target,
        target,
        border_radii(cv, target),
        computed_border_widths(cv),
        PhysicalEdges::default(),
        ctx.provider,
    );
    paint_with_inline_effects(sink, &effects, &mut |sink| {
        sink.begin_pseudo(origin, mask.take());
        paint_inline_box(
            sink,
            ctx,
            view,
            fragment,
            cv,
            origin,
            None,
            generated_by,
            target,
            alpha.clamp(0.0, 1.0),
            piece,
        );
        sink.end_pseudo();
    });
}

/// Paint one line's piece of an inline box styled by `cv`. `part` is the element to report the
/// drawing as, or `None` for a pseudo-element, which `element` only resolves images for.
#[allow(clippy::too_many_arguments)]
fn paint_inline_box<S: PaintSink>(
    sink: &mut S,
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    fragment: Piece,
    cv: &ComputedValues,
    element: NodeId,
    part: Option<NodeId>,
    generated_by: Option<BoxId>,
    target: PhysicalRect,
    alpha: f32,
    piece: InlinePiece,
) {
    if !matches!(
        cv.get_inherited_box().visibility,
        style::values::computed::Visibility::Visible
    ) {
        return;
    }
    let pushed = alpha < 1.0;
    if pushed {
        sink.push_opacity(alpha);
    }
    let has_shadows = !cv.get_effects().box_shadow.0.is_empty();
    let has_background = has_background(cv);
    let has_border_image = crate::border_image::has_border_image_source(cv);
    let border_widths = computed_border_widths(cv);
    let has_border = border_widths.top > 0.0
        || border_widths.right > 0.0
        || border_widths.bottom > 0.0
        || border_widths.left > 0.0;
    let outline = outline_may_paint(cv)
        .then(|| crate::style_extract::extract_outline(cv))
        .flatten();
    if !(has_shadows || has_background || has_border_image || has_border || outline.is_some()) {
        if pushed {
            sink.pop_opacity();
        }
        return;
    }
    let piece = if matches!(
        cv.get_border().box_decoration_break,
        style::values::computed::BoxDecorationBreak::Clone
    ) {
        InlinePiece::default()
    } else {
        piece
    };
    let edges = inline_piece_edges(cv, target, piece, border_widths);
    let shadows = if has_shadows {
        crate::style_extract::extract_box_shadows(cv, target, edges.radii)
    } else {
        Vec::new()
    };
    paint_inline_outer_shadows(sink, cv, target, edges.radii, edges.cut, &shadows);
    let cut = edges.cut.top > 0.0
        || edges.cut.right > 0.0
        || edges.cut.bottom > 0.0
        || edges.cut.left > 0.0;
    let area = (cut && has_background && inline_has_background_image(cv)).then(|| {
        let total = inline_piece_total(ctx, view, fragment, (part, generated_by));
        inline_background_area(cv, target, piece.before, total)
    });
    // The whole box, which positions the image, has both ends.
    let area_border = if area.is_some() {
        border_widths
    } else {
        edges.border
    };
    let border_rect = area.unwrap_or(target);
    let layers = if has_background {
        extract_background_layers_with_viewport(
            cv,
            Some(element),
            border_rect,
            border_rect,
            border_rect,
            edges.radii,
            area_border,
            PhysicalEdges::default(),
            ctx.provider,
            Some(ctx.viewport_clip),
        )
    } else {
        Vec::new()
    };
    if !layers.is_empty() {
        let pushed = area.is_some();
        if pushed {
            let clip = if edges.radii.iter().any(|radius| !radius.is_zero()) {
                ClipShape::RoundedRectElliptical {
                    rect: target,
                    radii: edges.radii,
                }
            } else {
                ClipShape::Rect(target)
            };
            sink.push_clip(clip);
        }
        paint_backgrounds(sink, part, target, edges.radii, ctx.viewport_clip, &layers);
        if pushed {
            sink.pop_clip();
        }
    }
    paint_inline_inset_shadows(sink, cv, target, &edges, &shadows);
    let border_image_painted = if has_border_image {
        if let Some(part) = part {
            sink.begin_part(part, PaintPartKind::Border);
        }
        let painted = crate::border_image::paint_border_image(
            sink,
            cv,
            Some(element),
            target,
            edges.border,
            ctx.provider,
        );
        if part.is_some() {
            sink.end_part();
        }
        painted
    } else {
        false
    };
    if !border_image_painted
        && (edges.border.top > 0.0
            || edges.border.right > 0.0
            || edges.border.bottom > 0.0
            || edges.border.left > 0.0)
    {
        let spec = extract_border_spec_with_radii(cv, edges.border, edges.radii);
        if let Some(part) = part {
            sink.begin_part(part, PaintPartKind::Border);
        }
        crate::borders_shadows::paint_borders(sink, target, &spec);
        if part.is_some() {
            sink.end_part();
        }
    }
    if let Some(outline) = outline {
        if let Some(part) = part {
            sink.begin_part(part, PaintPartKind::Outline);
        }
        crate::borders_shadows::paint_outline(
            sink,
            target,
            edges.radii,
            outline.width,
            outline.offset,
            outline.style,
            outline.color,
        );
        if part.is_some() {
            sink.end_part();
        }
    }
    if pushed {
        sink.pop_opacity();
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
    cache: &mut LineInlineCache,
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
    let generated_fill = node_id.is_none() || generated.is_some();
    let run_style = |cv: &ComputedValues| InlineRunStyle {
        visible: matches!(
            cv.get_inherited_box().visibility,
            style::values::computed::Visibility::Visible
        ),
        color: if generated_fill {
            generated_text_fill(cv)
        } else {
            absolute_to_rgba8(&cv.get_inherited_text().color)
        },
        shadows: extract_text_shadows(cv),
        glyph_style: glyph_run_style(ctx.provider, cv),
    };
    let resolved = match pseudo_style.as_deref() {
        Some(cv) => Some(run_style(cv)),
        None => match cache.run_styles.get(&(element, generated_fill)) {
            Some(found) => found.clone(),
            None => {
                let found = doc.with_computed_style(element, run_style);
                cache
                    .run_styles
                    .insert((element, generated_fill), found.clone());
                found
            }
        },
    };
    let Some(own) = resolved else {
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    let InlineRunStyle {
        visible,
        color,
        shadows,
        glyph_style,
    } = own;
    if !visible {
        return None;
    }
    let mut inline_opacity = 1.0_f32;
    let mut decorations = DecorationList::new();
    // An inline pseudo-element has no effect scope, so the run applies its opacity. Without a
    // line owner the origin's opacity is already an enclosing scope.
    let below_frag = generated.is_none() || node_id.is_some() || ctx.frag_node.is_some();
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
    if !is_detached {
        let fold = fold_inline_chain(ctx, doc, element, *font_size_px, below_frag, cache);
        for opacity in &fold.opacities {
            inline_opacity *= *opacity;
        }
        for run in fold.decorations.iter() {
            decorations.push(*run);
        }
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

#[cfg(test)]
std::thread_local! {
    static FOLD_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_fold_steps() {
    FOLD_STEPS.with(|steps| steps.set(0));
}

#[cfg(test)]
pub(super) fn fold_steps() -> usize {
    FOLD_STEPS.with(|steps| steps.get())
}

/// Fold the inline ancestors of `node`: opacity factors in walk order, propagated decorations and
/// whether a decoration boundary ended the chain. The folds of the node and of its parent are
/// kept, so the runs of one element and the elements of one paragraph share the walk.
fn fold_inline_chain(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    node: NodeId,
    font_size_px: f32,
    below_frag: bool,
    cache: &mut LineInlineCache,
) -> InlineChainFold {
    let size_bits = font_size_px.to_bits();
    let mut fold = InlineChainFold {
        opacities: Vec::new(),
        decorations: DecorationList::new(),
    };
    let mut parent_start = None;
    let mut below = below_frag;
    let mut current = Some(node);
    while let Some(id) = current.filter(|&id| id != doc.root()) {
        if id != node && parent_start.is_none() {
            let key = (id, size_bits, below);
            parent_start = Some((key, fold.opacities.len(), fold.decorations.iter().count()));
        }
        if let Some(found) = cache.folds.get(&(id, size_bits, below)) {
            fold.opacities.extend_from_slice(&found.opacities);
            for run in found.decorations.iter() {
                fold.decorations.push(*run);
            }
            break;
        }
        below &= Some(id) != ctx.frag_node;
        #[cfg(test)]
        FOLD_STEPS.with(|steps| steps.set(steps.get() + 1));
        let is_boundary = doc.with_computed_style(id, |cv| {
            fold.opacities
                .push(if below { box_opacity(cv) } else { 1.0 });
            if let Some(run) = text_decoration_run(cv, font_size_px) {
                fold.decorations.push(run);
            }
            below &= !is_item_container(cv);
            is_decoration_boundary(cv, doc, id)
        });
        if is_boundary == Some(true) {
            break;
        }
        current = flat_parent(doc, id);
    }
    if let Some((key, opacities, decorations)) = parent_start {
        cache.folds.entry(key).or_insert_with(|| {
            let mut shared = DecorationList::new();
            for run in fold.decorations.iter().skip(decorations) {
                shared.push(*run);
            }
            InlineChainFold {
                opacities: fold.opacities[opacities..].to_vec(),
                decorations: shared,
            }
        });
    }
    let key = (node, size_bits, below_frag);
    cache.folds.entry(key).or_insert_with(|| fold.clone());
    fold
}

pub(crate) fn text_run_rtl_override(ctx: &LinePaintContext<'_>, node_id: Option<NodeId>) -> bool {
    let Some(doc) = ctx.doc else {
        return false;
    };
    let Some(element) = node_id.and_then(|id| resolve_box_element(doc, id)) else {
        return false;
    };
    doc.with_computed_style(element, |cv| {
        use style::values::computed::{DirectionProperty, UnicodeBidi};
        let overridden = matches!(
            *cv.get_unicode_bidi(),
            UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride
        );
        overridden
            && matches!(
                *cv.get_inherited_box().get_direction(),
                DirectionProperty::Rtl
            )
    })
    .unwrap_or(false)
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
    if let Some(&found) = cache.get(&element) {
        return found;
    }
    let found = doc
        .with_computed_style(element, has_background_clip_text)
        .unwrap_or(false);
    cache.insert(element, found);
    found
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
