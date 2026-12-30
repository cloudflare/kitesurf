// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line-box painting: paint context, culling, scratch and the item loop.

use super::decorations::TextDecorationSpec;
use super::form_control::positive_or;
use super::inline_box::{InlinePiece, InlinePieceTotals};
use super::text_run::{paint_text_run, ResolvedTextRunStyle};
use crate::sand_style;
use crate::sand_style::box_styles::{BoxStyles, PseudoBox};
use crate::sand_style::text_clip::GeneratedText;
use sand::cascade::DocumentStyles;
use crate::effects_replaced::{pop_effects, push_effects, EffectLayerSpec};
use crate::rect;
use crate::selected_text::{source_text, SelectedTexts};
use crate::stacking::union_rect;
use crate::element_lookup::resolve_element_node;
use crate::{PaintGlyph, PaintResourceProvider, PaintSink, Rgba8};
use rustc_hash::FxHashMap;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::{FragmentGlyph, LineBox, LineItem};
use wave_layout::geometry::{snap_to_pixel, PhysicalPoint, PhysicalRect};
use wave_layout::sort::sort_keyed;
use wave_layout::view::{LayoutView, Piece};
use wave_layout::BoxId;

/// Context for painting line boxes, carrying the document for per-run styles.
pub struct LinePaintContext<'a> {
    pub doc: Option<&'a Document>,
    pub frag_node: Option<NodeId>,
    /// Where the lines start: the corner of the border box, moved by `scrolled`.
    pub abs_origin: PhysicalPoint,
    /// How far the lines have scrolled in their box. The box and its background stay in place.
    pub scrolled: PhysicalPoint,
    pub text_color: Rgba8,
    pub opacity: f32,
    pub decoration: Option<TextDecorationSpec>,
    pub viewport_clip: PhysicalRect,
    pub provider: Option<&'a dyn PaintResourceProvider>,
    pub fragment_hidden: bool,
    /// Sizes of all pieces of each inline box of this fragment, added up on first use.
    pub inline_piece_totals: InlinePieceTotals,
    pub selection: Option<&'a SelectedTexts>,
}

impl LinePaintContext<'_> {
    pub(super) fn pseudo_box(&self, box_id: Option<BoxId>) -> Option<PseudoBox> {
        sand_style::box_styles::pseudo_box_in(self.doc?, self.provider, box_id?)
    }
}

/// Paint line-box text, inline decorations, and text decorations for `frag`.
#[allow(clippy::too_many_arguments)]
pub fn paint_line_boxes<S: PaintSink>(
    sink: &mut S,
    view: LayoutView,
    piece: Piece,
    abs_origin: PhysicalPoint,
    text_color: Rgba8,
    opacity: f32,
    decoration: Option<TextDecorationSpec>,
    glyph_scratch: &mut Vec<PaintGlyph>,
) {
    let ctx = LinePaintContext {
        doc: None,
        frag_node: view.node(piece),
        abs_origin,
        scrolled: PhysicalPoint::default(),
        text_color,
        opacity,
        decoration,
        viewport_clip: rect(-1.0e7, -1.0e7, 2.0e7, 2.0e7),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    paint_line_boxes_with_context(sink, view, piece, &ctx, glyph_scratch);
}

/// Paint line boxes with document-backed per-run colors, decorations, and spans.
fn flat_depth(doc: &Document, node: NodeId) -> usize {
    let mut depth = 0usize;
    let mut current = flat_parent(doc, node);
    while let Some(id) = current {
        depth += 1;
        current = flat_parent(doc, id);
    }
    depth
}

/// How deep an inline box is nested, since an inner box paints over the boxes around it. A
/// pseudo-element's box is one level inside its element, or innermost for a first letter.
fn decoration_depth(
    ctx: &LinePaintContext<'_>,
    node_id: Option<NodeId>,
    generated_by: Option<BoxId>,
    cache: &mut LineInlineCache,
) -> usize {
    let Some(doc) = ctx.doc else {
        return 0;
    };
    if let Some(node) = node_id {
        return cached_flat_depth(cache, doc, node);
    }
    let source = generated_by.and_then(|id| ctx.provider?.pseudo_box(id));
    source.map_or(0, |source| {
        if source.pseudo.is_first_letter() {
            return usize::MAX;
        }
        cached_flat_depth(cache, doc, source.origin) + 1
    })
}

fn cached_flat_depth(cache: &mut LineInlineCache, doc: &Document, node: NodeId) -> usize {
    if let Some(&depth) = cache.depths.get(&node) {
        return depth;
    }
    let depth = flat_depth(doc, node);
    cache.depths.insert(node, depth);
    depth
}

/// How far a blur carries past the box it blurs, as the damage walk measures it.
pub(crate) const LINE_CULL_SHADOW_REACH: f32 = 2.5;
/// Synthetic oblique leans this share of a glyph's height to the right.
const LINE_CULL_SLANT: f32 = 0.25;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct LineCullCache {
    fonts: FxHashMap<(u32, u32), Option<[f32; 4]>>,
    runs: FxHashMap<(Option<NodeId>, Option<BoxId>, u32), Option<f32>>,
    pub(crate) filters: FxHashMap<NodeId, bool>,
}

impl LineCullCache {
    fn clear(&mut self) {
        self.fonts.clear();
        self.runs.clear();
        self.filters.clear();
    }
}

fn inflate_rect(bounds: PhysicalRect, reach: f32) -> PhysicalRect {
    if !reach.is_finite() || reach <= 0.0 {
        return bounds;
    }
    rect(
        bounds.x - reach,
        bounds.y - reach,
        bounds.width + 2.0 * reach,
        bounds.height + 2.0 * reach,
    )
}

fn finite_rect(rect: PhysicalRect) -> Option<PhysicalRect> {
    let finite = rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite();
    finite.then_some(rect)
}

fn run_cull_reach(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    item: &LineItem,
    cache: &mut LineCullCache,
) -> Option<f32> {
    let LineItem::TextRun {
        node_id,
        generated_by,
        font_size_px,
        ..
    } = item
    else {
        return None;
    };
    let key = (*node_id, *generated_by, font_size_px.to_bits());
    if let Some(&reach) = cache.runs.get(&key) {
        return reach;
    }
    let styles = doc.styles();
    let reach = sand_style::inline_text::text_run_cull_reach(
        ctx,
        &styles,
        doc,
        *node_id,
        *generated_by,
        *font_size_px,
        cache,
    );
    cache.runs.insert(key, reach);
    reach
}

fn font_bounds_cached(
    ctx: &LinePaintContext<'_>,
    cache: &mut LineCullCache,
    font_id: u32,
    font_size_px: f32,
) -> Option<[f32; 4]> {
    let key = (font_id, font_size_px.to_bits());
    if let Some(bounds) = cache.fonts.get(&key) {
        return *bounds;
    }
    let bounds = ctx.provider?.font_ink_bounds(font_id, font_size_px);
    cache.fonts.insert(key, bounds);
    bounds
}

/// The advance total and the smallest and largest glyph offsets of a run. Every
/// advance must be finite and non-negative, and an offset bound must be finite: a run
/// of only non-finite offsets has no bounds. Selects in place of `f32::min`/`max` keep
/// the loop vectorizable: NaN offsets are ignored, as the float minimum ignores them.
pub(super) fn run_extent(glyphs: &[FragmentGlyph]) -> Option<(f32, f32, f32, f32, f32)> {
    let (mut total, mut min_x, mut max_x) = (0.0_f32, f32::INFINITY, f32::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
    let mut bad = false;
    for glyph in glyphs {
        bad |= !glyph.advance.is_finite() | (glyph.advance < 0.0);
        total += glyph.advance;
        if glyph.x_offset < min_x {
            min_x = glyph.x_offset;
        }
        if glyph.x_offset > max_x {
            max_x = glyph.x_offset;
        }
        if glyph.y_offset < min_y {
            min_y = glyph.y_offset;
        }
        if glyph.y_offset > max_y {
            max_y = glyph.y_offset;
        }
    }
    if bad || !total.is_finite() || !min_x.is_finite() || !min_y.is_finite() {
        return None;
    }
    Some((total, min_x, max_x, min_y, max_y))
}

fn text_run_geometry_bounds(
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    line: &LineBox,
    item: &LineItem,
    cache: &mut LineCullCache,
) -> Option<PhysicalRect> {
    let LineItem::TextRun {
        font_id,
        font_size_px,
        glyph_start,
        glyph_len,
        x,
        y,
        width,
        is_vertical,
        ..
    } = item
    else {
        return None;
    };
    let mut bounds = text_run_rect(ctx, line, item);
    let start = *glyph_start as usize;
    let end = start.checked_add(*glyph_len as usize)?;
    let glyphs = view.glyphs().get(start..end).unwrap_or(&[]);
    if !glyphs.is_empty() {
        let (total, min_x, max_x, min_y, max_y) = run_extent(glyphs)?;
        let [fx0, fy0, fx1, fy1] = font_bounds_cached(ctx, cache, *font_id, *font_size_px)?;
        let span = total.max(width.max(0.0));
        let lean = LINE_CULL_SLANT * fy1.max(-fy0).max(0.0);
        let ink = if *is_vertical {
            let bx = snap_to_pixel(
                ctx.abs_origin.x + vertical_baseline_x(ctx, line, *font_id, *font_size_px),
            );
            let by = ctx.abs_origin.y + *y;
            let x0 = bx - max_y + fy0;
            let x1 = bx - min_y + fy1;
            let y0 = by + min_x + fx0 - lean;
            let y1 = by + span + max_x + fx1 + lean;
            rect(x0, y0, x1 - x0, y1 - y0)
        } else {
            let baseline = snap_to_pixel(ctx.abs_origin.y + line.rect.y + line.baseline);
            let run_x = ctx.abs_origin.x + *x;
            let x0 = run_x + min_x + fx0 - lean;
            let x1 = run_x + span + max_x + fx1 + lean;
            let y0 = baseline + min_y - fy1;
            let y1 = baseline + max_y - fy0;
            rect(x0, y0, x1 - x0, y1 - y0)
        };
        bounds = union_rect(bounds, ink);
    }
    finite_rect(bounds)
}

fn decoration_geometry_bounds(ctx: &LinePaintContext<'_>, item: &LineItem) -> Option<PhysicalRect> {
    let LineItem::InlineBoxDecoration {
        rect: local,
        margin_offset_x,
        ..
    } = item
    else {
        return None;
    };
    finite_rect(decoration_target(ctx, *local, *margin_offset_x))
}

fn line_is_outside<S: PaintSink>(
    sink: &S,
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    line: &LineBox,
    items: &[LineItem],
    cache: &mut LineCullCache,
) -> bool {
    let Some(doc) = ctx.doc else {
        return false;
    };
    let line_rect = rect(
        ctx.abs_origin.x + line.rect.x,
        ctx.abs_origin.y + line.rect.y,
        line.rect.width,
        line.rect.height,
    );
    if !sink.bounds_outside(line_rect) {
        return false;
    }
    if sink.omits_lines_outside() {
        return true;
    }
    let mut geometry = line_rect;
    for item in items {
        match item {
            LineItem::TextRun { .. } if !item.is_newline() => {
                let Some(bounds) = text_run_geometry_bounds(ctx, view, line, item, cache) else {
                    return false;
                };
                geometry = union_rect(geometry, bounds);
            }
            LineItem::InlineBoxDecoration { .. } => {
                let Some(bounds) = decoration_geometry_bounds(ctx, item) else {
                    return false;
                };
                geometry = union_rect(geometry, bounds);
            }
            _ => {}
        }
    }
    let Some(geometry) = finite_rect(geometry) else {
        return false;
    };
    if !sink.bounds_outside(geometry) {
        return false;
    }
    let mut reach = 0.0_f32;
    for item in items {
        let item_reach = match item {
            LineItem::TextRun { .. } if !item.is_newline() => run_cull_reach(ctx, doc, item, cache),
            LineItem::TextRun { .. } => Some(0.0),
            LineItem::InlineBoxDecoration { .. } => {
                let styles = doc.styles();
                sand_style::inline_text::decoration_cull_reach(ctx, &styles, doc, item, cache)
            }
            LineItem::AtomicBox { .. } => Some(0.0),
        };
        let Some(item_reach) = item_reach else {
            return false;
        };
        reach = reach.max(item_reach);
    }
    if reach <= 0.0 {
        return true;
    }
    let Some(expanded) = finite_rect(inflate_rect(geometry, reach)) else {
        return false;
    };
    sink.bounds_outside(expanded)
}

/// Reusable per-line-box scratch kept on the painter across fragments.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineScratch {
    decorations: Vec<(usize, usize)>,
    cull_cache: LineCullCache,
    line_cache: LineInlineCache,
    style_cache: FxHashMap<(Option<NodeId>, Option<BoxId>, u32), Option<ResolvedTextRunStyle>>,
}

/// Paint line-box text using a fresh scratch; prefer the scratch variant in hot loops.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_line_boxes_with_context<S: PaintSink>(
    sink: &mut S,
    view: LayoutView,
    fragment: Piece,
    ctx: &LinePaintContext<'_>,
    glyph_scratch: &mut Vec<PaintGlyph>,
) {
    let mut scratch = LineScratch::default();
    paint_line_boxes_with_scratch(sink, view, fragment, ctx, glyph_scratch, &mut scratch);
}

/// Paint line-box text reusing the painter's line scratch.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_line_boxes_with_scratch<S: PaintSink>(
    sink: &mut S,
    view: LayoutView,
    fragment: Piece,
    ctx: &LinePaintContext<'_>,
    glyph_scratch: &mut Vec<PaintGlyph>,
    scratch: &mut LineScratch,
) {
    let frag_box_id = view.box_id(fragment);
    let frag_node = view.node(fragment);
    let opacity = ctx.opacity.clamp(0.0, 1.0);
    let mut last_generated = None;
    let (wants_text, mut last_source) = (sink.wants_text_run_hint(), None);
    let mut decorations = std::mem::take(&mut scratch.decorations);
    decorations.clear();
    let mut cull_cache = std::mem::take(&mut scratch.cull_cache);
    cull_cache.clear();
    let mut line_cache = std::mem::take(&mut scratch.line_cache);
    line_cache.clear();
    let mut style_cache = std::mem::take(&mut scratch.style_cache);
    style_cache.clear();
    let fragment_lines = view.lines_with_items(fragment);
    for (line, items) in fragment_lines {
        if line_is_outside(sink, ctx, view, line, items, &mut cull_cache) {
            continue;
        }
        decorations.clear();
        line_cache.decorations.clear();
        line_cache.steps.clear();
        line_cache.line_rect = line_bounds(ctx, line);
        for (index, item) in items.iter().enumerate() {
            if let LineItem::InlineBoxDecoration {
                node_id,
                generated_by,
                rect: local,
                margin_offset_x,
                ..
            } = item
            {
                if let Some(id) = node_id {
                    line_cache.decorations.entry(*id).or_insert_with(|| {
                        rect(
                            ctx.abs_origin.x + local.x + margin_offset_x,
                            ctx.abs_origin.y + local.y,
                            local.width,
                            local.height,
                        )
                    });
                }
                decorations.push((
                    decoration_depth(ctx, *node_id, *generated_by, &mut line_cache),
                    index,
                ));
            }
        }
        // The tuple is already the sort key and `index` is unique.
        if decorations.len() > 1 {
            sort_keyed(&mut decorations, &mut |&(depth, index)| (depth, index));
        }
        for &(_, index) in &decorations {
            if let LineItem::InlineBoxDecoration {
                rect: local,
                margin_offset_x,
                opacity: item_opacity,
                node_id,
                generated_by,
                cut_start,
                cut_end,
                before,
                ..
            } = &items[index]
            {
                let target = decoration_target(ctx, *local, *margin_offset_x);
                let piece = InlinePiece {
                    cut_start: *cut_start,
                    cut_end: *cut_end,
                    before: *before,
                };
                let Some(doc) = ctx.doc else {
                    let alpha = (*item_opacity * opacity).clamp(0.0, 1.0);
                    let pushed = alpha < 1.0;
                    if pushed {
                        sink.push_opacity(alpha);
                    }
                    let color = ctx.decoration.map_or(ctx.text_color, |spec| spec.color);
                    sink.fill_rect(target, color);
                    if pushed {
                        sink.pop_opacity();
                    }
                    continue;
                };
                let pseudo = ctx.pseudo_box(*generated_by);
                let styles = doc.styles();
                if let Some(pseudo) = pseudo {
                    sand_style::inline_boxes::paint_pseudo_inline_box(
                        sink,
                        ctx,
                        &styles,
                        view,
                        fragment,
                        &mut line_cache,
                        &pseudo,
                        *generated_by,
                        target,
                        piece,
                    );
                    continue;
                }
                let effects = (*node_id).map_or_else(Vec::new, |id| {
                    inline_effect_specs(
                        ctx,
                        &styles,
                        id,
                        Some(id),
                        Some(target),
                        None,
                        &mut line_cache,
                    )
                });
                let parent = node_id.and_then(|id| flat_parent(doc, id));
                let ancestor_opacity = sand_style::text_runs::inline_ancestor_opacity(
                    ctx,
                    &styles,
                    parent,
                    &mut line_cache.opacity,
                );
                let alpha = (*item_opacity * ancestor_opacity * opacity).clamp(0.0, 1.0);
                paint_with_inline_effects(sink, &effects, &mut |sink| {
                    sand_style::inline_boxes::paint_inline_decoration(
                        sink, ctx, &styles, view, fragment, *node_id, target, alpha, piece,
                    );
                });
            }
        }
        for item in items {
            if matches!(item, LineItem::TextRun { .. }) && !item.is_newline() {
                let generated = match ctx.doc {
                    Some(doc) => sand_style::text_runs::generated_text_for(
                        ctx,
                        doc,
                        frag_box_id,
                        item,
                        &mut last_generated,
                    ),
                    None => None,
                };
                let LineItem::TextRun {
                    node_id,
                    generated_by,
                    font_size_px,
                    ..
                } = item
                else {
                    continue;
                };
                let key = (*node_id, *generated_by, font_size_px.to_bits());
                let resolved = style_cache.entry(key).or_insert_with(|| {
                    sand_style::text_runs::resolve_text_run_style(ctx, ctx.doc, generated, item)
                });
                if let Some(style) = resolved.as_ref() {
                    let styles = ctx.doc.map(|doc| doc.styles());
                    let effects = match &styles {
                        Some(styles) => {
                            text_run_effects(ctx, styles, line, item, generated, &mut line_cache)
                        }
                        None => Vec::new(),
                    };
                    let inline_pseudo = generated.filter(|text| !text.owns_fragment);
                    let (doc, selection) = (ctx.doc, ctx.selection);
                    let source = source_text(doc, selection, item, wants_text, &mut last_source);
                    let decorations = &line_cache.decorations;
                    let clip_text = &mut line_cache.clip_text;
                    paint_with_inline_effects(sink, &effects, &mut |sink| {
                        if let Some(text) = inline_pseudo {
                            sink.begin_pseudo(text.origin, None);
                        }
                        paint_text_run(
                            sink,
                            styles.as_deref(),
                            view,
                            fragment,
                            frag_node,
                            decorations,
                            line,
                            item,
                            ctx,
                            style,
                            generated,
                            source,
                            glyph_scratch,
                            clip_text,
                        );
                        if inline_pseudo.is_some() {
                            sink.end_pseudo();
                        }
                    });
                }
            }
        }
    }
    scratch.decorations = decorations;
    scratch.cull_cache = cull_cache;
    scratch.line_cache = line_cache;
    scratch.style_cache = style_cache;
}

pub(crate) fn decoration_target(
    ctx: &LinePaintContext<'_>,
    local: PhysicalRect,
    margin_offset_x: f32,
) -> PhysicalRect {
    let x = ctx.abs_origin.x + local.x + margin_offset_x;
    rect(x, ctx.abs_origin.y + local.y, local.width, local.height).pixel_snapped()
}

fn text_run_effects(
    ctx: &LinePaintContext<'_>,
    styles: &DocumentStyles,
    line: &LineBox,
    item: &LineItem,
    generated: Option<&GeneratedText>,
    cache: &mut LineInlineCache,
) -> Vec<EffectLayerSpec> {
    let LineItem::TextRun { node_id, .. } = item else {
        return Vec::new();
    };
    let run_rect = text_run_rect(ctx, line, item);
    let Some(text) = generated else {
        return node_id.map_or_else(Vec::new, |node| {
            inline_effect_specs(ctx, styles, node, None, None, Some(run_rect), cache)
        });
    };
    // The box of a pseudo-element with its own fragment already sits in its effect scope.
    // An inline one has no scope, so each of its runs carries the effects.
    if text.owns_fragment {
        return Vec::new();
    }
    let start = node_id.unwrap_or(text.origin);
    sand_style::text_runs::pseudo_effect_specs(ctx, styles, start, text.style, run_rect, cache)
}

pub(super) fn vertical_baseline_x(
    ctx: &LinePaintContext<'_>,
    line: &LineBox,
    font_id: u32,
    font_size_px: f32,
) -> f32 {
    let shift = if line.central_baseline {
        ctx.provider
            .and_then(|provider| provider.rounded_font_metrics(font_id, font_size_px))
            .map_or(0.0, |(ascent, descent)| (ascent - descent) * 0.5)
    } else {
        0.0
    };
    line.rect.x + line.rect.width - (line.baseline + shift)
}

pub(crate) fn text_run_rect(
    ctx: &LinePaintContext<'_>,
    line: &LineBox,
    item: &LineItem,
) -> PhysicalRect {
    let LineItem::TextRun {
        x,
        y,
        width,
        font_id,
        font_size_px,
        is_vertical,
        ..
    } = item
    else {
        return rect(0.0, 0.0, 0.0, 0.0);
    };
    let height = positive_or(*font_size_px, line.rect.height);
    if *is_vertical {
        let bx = ctx.abs_origin.x + vertical_baseline_x(ctx, line, *font_id, *font_size_px);
        rect(
            bx - height * 0.2,
            ctx.abs_origin.y + *y,
            height,
            width.max(0.0),
        )
    } else {
        let top = ctx.abs_origin.y + line.rect.y + line.baseline - height * 0.8;
        rect(ctx.abs_origin.x + *x, top, width.max(0.0), height)
    }
}

pub(crate) fn line_bounds(ctx: &LinePaintContext<'_>, line: &LineBox) -> Option<PhysicalRect> {
    if line.rect.width <= 0.0 || line.rect.height <= 0.0 {
        return None;
    }
    Some(rect(
        ctx.abs_origin.x + line.rect.x,
        ctx.abs_origin.y + line.rect.y,
        line.rect.width,
        line.rect.height,
    ))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct LineInlineCache {
    pub(crate) decorations: FxHashMap<NodeId, PhysicalRect>,
    pub(crate) line_rect: Option<PhysicalRect>,
    steps: FxHashMap<NodeId, InlineEffectStep>,
    terminal_steps: FxHashMap<NodeId, InlineEffectStep>,
    pub(crate) effect_chains: FxHashMap<NodeId, ()>,
    pub(crate) opacity: FxHashMap<NodeId, f32>,
    depths: FxHashMap<NodeId, usize>,
    clip_text: FxHashMap<NodeId, bool>,
    walked: Vec<NodeId>,
}

impl LineInlineCache {
    fn clear(&mut self) {
        self.decorations.clear();
        self.line_rect = None;
        self.steps.clear();
        self.terminal_steps.clear();
        self.effect_chains.clear();
        self.opacity.clear();
        self.depths.clear();
        self.clip_text.clear();
        self.walked.clear();
    }
}

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum InlineEffectStep {
    Stop,
    Continue,
    Apply(EffectLayerSpec),
}

fn cached_inline_effect_step(
    cache: &mut LineInlineCache,
    styles: &DocumentStyles,
    doc: &Document,
    id: NodeId,
    candidate_rect: PhysicalRect,
) -> Option<InlineEffectStep> {
    if let Some(found) = cache
        .terminal_steps
        .get(&id)
        .or_else(|| cache.steps.get(&id))
    {
        return Some(found.clone());
    }
    let step = sand_style::text_runs::inline_effect_step(styles, doc, id, candidate_rect);
    if let Some(found) = step.as_ref() {
        match found {
            InlineEffectStep::Apply(_) => {
                cache.steps.insert(id, found.clone());
            }
            _ => {
                cache.terminal_steps.insert(id, found.clone());
            }
        }
    }
    step
}

pub(crate) fn inline_effect_specs(
    ctx: &LinePaintContext<'_>,
    styles: &DocumentStyles,
    start_node: NodeId,
    own_node: Option<NodeId>,
    own_rect: Option<PhysicalRect>,
    run_rect: Option<PhysicalRect>,
    cache: &mut LineInlineCache,
) -> Vec<EffectLayerSpec> {
    let mut specs = Vec::new();
    let Some(doc) = ctx.doc else {
        return specs;
    };
    if cache.effect_chains.contains_key(&start_node) {
        return specs;
    }
    let Some(start) = resolve_element_node(doc, start_node) else {
        return specs;
    };
    let mut current = Some(start);
    let mut any_effect = false;
    let mut exhaustive = true;
    cache.walked.clear();
    while let Some(id) = current {
        if Some(id) == ctx.frag_node {
            break;
        }
        let own = own_rect.filter(|_| own_node == Some(id));
        let candidate_rect = match own {
            Some(rect) => rect,
            None => {
                if let Some(found) = cache.decorations.get(&id).copied() {
                    found
                } else if let Some(found) = cache.line_rect {
                    found
                } else if let Some(found) = run_rect {
                    found
                } else {
                    exhaustive = false;
                    break;
                }
            }
        };
        let fixed =
            own.is_none() && (cache.decorations.contains_key(&id) || cache.line_rect.is_some());
        let step = if fixed {
            cached_inline_effect_step(cache, styles, doc, id, candidate_rect)
        } else {
            sand_style::text_runs::inline_effect_step(styles, doc, id, candidate_rect)
        };
        match step {
            Some(InlineEffectStep::Apply(spec)) => {
                any_effect = true;
                specs.push(spec);
                current = flat_parent(doc, id);
            }
            Some(InlineEffectStep::Stop) | None => {
                cache.walked.push(id);
                break;
            }
            Some(InlineEffectStep::Continue) => {
                cache.walked.push(id);
                current = flat_parent(doc, id);
            }
        }
    }
    if !any_effect && exhaustive {
        cache.effect_chains.insert(start_node, ());
        for index in 0..cache.walked.len() {
            let id = cache.walked[index];
            cache.effect_chains.insert(id, ());
        }
    }
    specs.reverse();
    specs
}

pub(crate) fn paint_with_inline_effects<S: PaintSink>(
    sink: &mut S,
    effects: &[EffectLayerSpec],
    paint: &mut dyn FnMut(&mut S),
) {
    let mut guards = Vec::with_capacity(effects.len());
    for spec in effects {
        guards.push(push_effects(sink, spec));
    }
    paint(sink);
    while let Some(guard) = guards.pop() {
        pop_effects(sink, guard);
    }
}
