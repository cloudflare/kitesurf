// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text runs, generated text and inline effect chains from a Sand style.

use rustc_hash::FxHashMap;
use sand::cascade::DocumentStyles;
use sand::computed::{DisplayMode, StyleId};
use sand::selectors::PseudoElement as SandPseudo;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::LineItem;
use wave_layout::geometry::PhysicalRect;
use wave_layout::BoxId;

use super::backgrounds::has_background_clip_text;
use super::effects::extract_inline_effect_spec;
use super::host_geometry::font_families;
use super::inline_text::{
    box_opacity, inline_element_has_effects, is_decoration_boundary, is_inline_level_style,
    is_item_container, resolve_run_step, resolved_run_style, text_decoration_run,
};
use super::text_clip::{inline_chain_style, rtl_override, GeneratedText};
use crate::backgrounds_text::line_box::{InlineEffectStep, LineCullCache, LineInlineCache};
use crate::backgrounds_text::{self as bt, DecorationList, LinePaintContext, ResolvedTextRunStyle};
use crate::effects_replaced::EffectLayerSpec;
use crate::element_lookup::{resolve_box_element, resolve_element_node};
use crate::GlyphRunStyle;

/// Whether the inline chain around `start` has a filter, cached per node.
pub(crate) fn inline_chain_has_filter(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    styles: &DocumentStyles,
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
        let (inline_level, filter) =
            inline_chain_style(&styles.pool, styles.style_for(id.index() as usize));
        has |= filter;
        if !inline_level {
            break;
        }
        current = flat_parent(doc, id);
    }
    cache.filters.insert(start, has);
    Some(has)
}

/// One step of the inline effect chain of `id`.
pub(crate) fn inline_effect_step(
    styles: &DocumentStyles,
    doc: &Document,
    id: NodeId,
    candidate_rect: PhysicalRect,
) -> Option<InlineEffectStep> {
    let pool = &styles.pool;
    let style = styles.style_for(id.index() as usize);
    if pool.get(style).display == DisplayMode::Contents {
        return Some(InlineEffectStep::Continue);
    }
    if !is_inline_level_style(pool, style) {
        return Some(InlineEffectStep::Stop);
    }
    if !inline_element_has_effects(pool, style) {
        return Some(InlineEffectStep::Continue);
    }
    Some(InlineEffectStep::Apply(extract_inline_effect_spec(
        pool,
        style,
        doc,
        candidate_rect,
    )))
}

/// The effects of the inline ancestors of `start_node`, outermost first.
pub(crate) fn inline_effect_specs(
    ctx: &LinePaintContext<'_>,
    styles: &DocumentStyles,
    start_node: NodeId,
    own_node: Option<NodeId>,
    own_rect: Option<PhysicalRect>,
    run_rect: Option<PhysicalRect>,
    cache: &mut LineInlineCache,
) -> Vec<EffectLayerSpec> {
    let Some(doc) = ctx.doc else {
        return Vec::new();
    };
    if cache.effect_chains.contains_key(&start_node) {
        return Vec::new();
    }
    let Some(start) = resolve_element_node(doc, start_node) else {
        return Vec::new();
    };
    let mut specs = Vec::new();
    let mut walked = Vec::new();
    let mut current = Some(start);
    let mut any_effect = false;
    let mut exhaustive = true;
    while let Some(id) = current {
        if Some(id) == ctx.frag_node {
            break;
        }
        let own = own_rect.filter(|_| own_node == Some(id));
        let candidate_rect = own
            .or_else(|| cache.decorations.get(&id).copied())
            .or(cache.line_rect)
            .or(run_rect);
        let Some(candidate_rect) = candidate_rect else {
            exhaustive = false;
            break;
        };
        match inline_effect_step(styles, doc, id, candidate_rect) {
            Some(InlineEffectStep::Apply(spec)) => {
                any_effect = true;
                specs.push(spec);
                current = flat_parent(doc, id);
            }
            Some(InlineEffectStep::Stop) | None => {
                walked.push(id);
                break;
            }
            Some(InlineEffectStep::Continue) => {
                walked.push(id);
                current = flat_parent(doc, id);
            }
        }
    }
    if !any_effect && exhaustive {
        cache.effect_chains.insert(start_node, ());
        for id in walked {
            cache.effect_chains.insert(id, ());
        }
    }
    specs.reverse();
    specs
}

/// The effects of `origin` and its inline ancestors, with `style` applied last.
pub(crate) fn pseudo_effect_specs(
    ctx: &LinePaintContext<'_>,
    styles: &DocumentStyles,
    origin: NodeId,
    style: Option<StyleId>,
    rect: PhysicalRect,
    cache: &mut LineInlineCache,
) -> Vec<EffectLayerSpec> {
    let mut specs = inline_effect_specs(ctx, styles, origin, None, None, Some(rect), cache);
    let style = style.filter(|&style| inline_element_has_effects(&styles.pool, style));
    if let (Some(doc), Some(style)) = (ctx.doc, style) {
        specs.push(extract_inline_effect_spec(&styles.pool, style, doc, rect));
    }
    specs
}

/// The opacity that the inline ancestors of `nearest` apply to its text.
pub fn inline_ancestor_opacity(
    ctx: &LinePaintContext<'_>,
    styles: &DocumentStyles,
    nearest: Option<NodeId>,
    cache: &mut FxHashMap<NodeId, f32>,
) -> f32 {
    let Some(doc) = ctx.doc else {
        return 1.0;
    };
    let root = doc.root();
    let Some(mut id) = nearest else {
        return 1.0;
    };
    let pool = &styles.pool;
    let mut path: Vec<(NodeId, f32, bool)> = Vec::new();
    let mut base = 1.0_f32;
    while id != root && Some(id) != ctx.frag_node {
        if let Some(&value) = cache.get(&id) {
            base = value;
            break;
        }
        let style = styles.style_for(id.index() as usize);
        let value = box_opacity(pool, style);
        let boundary =
            is_decoration_boundary(pool, style, doc, id) || is_item_container(pool, style);
        path.push((id, value, boundary));
        if boundary {
            break;
        }
        let Some(parent) = flat_parent(doc, id) else {
            break;
        };
        id = parent;
    }
    let mut running = base;
    for &(node, value, boundary) in path.iter().rev() {
        running = if boundary { value } else { value * running };
        cache.insert(node, running);
    }
    running.clamp(0.0, 1.0)
}

/// Whether `element` has a background layer clipped to its text.
pub fn element_has_text_clip(
    styles: &DocumentStyles,
    element: NodeId,
    cache: &mut FxHashMap<NodeId, bool>,
) -> bool {
    if let Some(&found) = cache.get(&element) {
        return found;
    }
    let style = styles.style_for(element.index() as usize);
    let found = has_background_clip_text(&styles.pool, style);
    cache.insert(element, found);
    found
}

/// Whether the text of `item` may need a text-clipped background.
pub fn text_clip_may_apply(
    ctx: &LinePaintContext<'_>,
    styles: &DocumentStyles,
    item: &LineItem,
    generated: Option<&GeneratedText>,
    cache: &mut FxHashMap<NodeId, bool>,
) -> bool {
    let Some(doc) = ctx.doc else {
        return false;
    };
    if generated
        .and_then(|text| text.style)
        .is_some_and(|style| has_background_clip_text(&styles.pool, style))
    {
        return true;
    }
    let LineItem::TextRun { node_id, .. } = item else {
        return false;
    };
    let Some(owner) = node_id.or(ctx.frag_node) else {
        return false;
    };
    resolve_box_element(doc, owner)
        .is_some_and(|element| element_has_text_clip(styles, element, cache))
}

/// The pseudo-element behind generated text, resolved from the document's stored styles.
fn resolve_generated_text(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    frag_box_id: Option<BoxId>,
    box_id: BoxId,
) -> Option<GeneratedText> {
    let provider = ctx.provider?;
    let source = provider.generating_pseudo(box_id)?;
    let pseudo = source.sand_pseudo();
    let style = super::box_styles::pseudo_style_of_source(doc, source);
    Some(GeneratedText {
        origin: source.origin,
        style,
        is_marker: matches!(pseudo, Some(SandPseudo::Marker)),
        is_first_line: matches!(pseudo, Some(SandPseudo::FirstLine)),
        owns_fragment: frag_box_id
            .is_some_and(|frag| provider.generating_pseudo(frag) == Some(source)),
    })
}

/// Resolve the pseudo-element behind `item` from the document, keeping the last one in `last`.
pub(crate) fn generated_text_for<'a>(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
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
        *last = Some((
            box_id,
            resolve_generated_text(ctx, doc, frag_box_id, box_id),
        ));
    }
    last.as_ref()?.1.as_ref()
}

fn is_inline_element(doc: &Document, node: NodeId) -> bool {
    let styles = doc.styles();
    let style = styles.style_for(node.index() as usize);
    let pool = &styles.pool;
    pool.get(style).display == DisplayMode::Contents || is_inline_level_style(pool, style)
}

/// Restyle `pseudo` of `origin` through the inline ancestors of `element`.
fn first_line_run_style(
    doc: &Document,
    element: NodeId,
    origin: NodeId,
    pseudo: StyleId,
) -> StyleId {
    if element == origin || !is_inline_element(doc, element) {
        return pseudo;
    }
    let mut chain = Vec::new();
    let mut current = element;
    loop {
        let Some(parent) = flat_parent(doc, current) else {
            return pseudo;
        };
        chain.push(current);
        if parent == origin || !is_inline_element(doc, parent) {
            break;
        }
        current = parent;
    }
    let mut parent_style = pseudo;
    for &node in chain.iter().rev() {
        let Some(style) = doc.style_id_with_parent(node, parent_style) else {
            return pseudo;
        };
        parent_style = style;
    }
    parent_style
}

/// The resolved paint style of a text run in `item`, from the document's Sand styles.
pub(crate) fn resolve_text_run_style(
    ctx: &LinePaintContext<'_>,
    doc: Option<&Document>,
    generated: Option<&GeneratedText>,
    item: &LineItem,
) -> Option<ResolvedTextRunStyle> {
    let base = |rtl, decorations| ResolvedTextRunStyle {
        color: ctx.text_color,
        opacity: ctx.opacity,
        decorations,
        shadows: Vec::new(),
        glyph_style: GlyphRunStyle::default(),
        rtl_override: rtl,
    };
    let LineItem::TextRun {
        node_id,
        font_size_px,
        ..
    } = item
    else {
        return Some(base(false, bt::fallback_decorations(ctx.decoration)));
    };
    let rtl = doc.is_some_and(|doc| {
        node_id.is_some_and(|id| {
            resolve_box_element(doc, id).is_some_and(|element| {
                let styles = doc.styles();
                rtl_override(&styles.pool, styles.style_for(element.index() as usize))
            })
        })
    });
    let fallback = |decorations| base(rtl, decorations);
    let Some(doc) = doc else {
        if ctx.fragment_hidden {
            return None;
        }
        return Some(fallback(bt::fallback_decorations(ctx.decoration)));
    };
    if ctx.fragment_hidden && node_id.is_none() && generated.is_none() {
        return None;
    }
    let origin = generated.map(|text| text.origin);
    let Some(node) = node_id.or(origin).or(ctx.frag_node) else {
        return Some(fallback(bt::fallback_decorations(ctx.decoration)));
    };
    let Some(element) = resolve_element_node(doc, node) else {
        return Some(fallback(bt::fallback_decorations(ctx.decoration)));
    };
    let pseudo_style = match generated {
        Some(text) if text.is_first_line => text
            .style
            .map(|pseudo| first_line_run_style(doc, element, text.origin, pseudo)),
        Some(text) => text.style,
        None => None,
    };
    let styles = doc.styles();
    let pool = &styles.pool;
    let style = pseudo_style.unwrap_or_else(|| styles.style_for(element.index() as usize));
    let families = font_families(pool, style);
    let fill = node_id.is_none() || generated.is_some();
    let (visible, color, shadows, glyph_style) =
        resolved_run_style(ctx.provider, pool, style, &families, fill);
    if !visible {
        return None;
    }
    let mut inline_opacity = 1.0_f32;
    let mut decorations = DecorationList::new();
    let mut below_frag = generated.is_none() || node_id.is_some() || ctx.frag_node.is_some();
    let mut is_detached = generated.is_some_and(|text| text.is_marker && text.owns_fragment);
    if let Some(style) = pseudo_style {
        if generated.is_some_and(|text| !text.owns_fragment) {
            inline_opacity = box_opacity(pool, style);
        }
        if let Some(run) = text_decoration_run(pool, style, *font_size_px) {
            decorations.push(run);
        }
        is_detached |= is_decoration_boundary(pool, style, doc, element);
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
        let style = styles.style_for(id.index() as usize);
        let (opacity, boundary, deco) =
            resolve_run_step(pool, style, *font_size_px, below_frag, doc, id);
        below_frag &= !is_item_container(pool, style);
        inline_opacity *= opacity;
        if let Some(run) = deco {
            decorations.push(run);
        }
        if boundary {
            break;
        }
        cur = flat_parent(doc, id);
    }
    if decorations.is_empty() {
        decorations = bt::fallback_decorations(ctx.decoration);
    }
    Some(ResolvedTextRunStyle {
        color,
        opacity: (inline_opacity * ctx.opacity).clamp(0.0, 1.0),
        decorations,
        shadows,
        glyph_style,
        rtl_override: rtl,
    })
}

#[cfg(test)]
mod tests;
