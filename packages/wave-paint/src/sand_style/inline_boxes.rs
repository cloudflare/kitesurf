// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline element boxes and margins painted from a Sand computed style.

use sand::cascade::DocumentStyles;
use sand::computed::{LengthPctAuto, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};
use wave_layout::view::{LayoutView, Piece};
use wave_layout::BoxId;

use super::backgrounds;
use super::borders;
use super::box_styles::PseudoBox;
use super::inline_text;
use super::masks;
use super::replaced;
use super::text_runs::{inline_ancestor_opacity, pseudo_effect_specs};
use crate::backgrounds_text::line_box::{paint_with_inline_effects, LineInlineCache};
use crate::backgrounds_text::{self as bt, paint_backgrounds, LinePaintContext};
use crate::borders_shadows as bs;
use crate::element_lookup::resolve_element_node;
use crate::radii::padding_clip_elliptical_radii_from;
use crate::{ClipShape, PaintPartKind, PaintSink};

/// Resolve the four used margins of `style` against `basis`, matching Stylo.
pub fn computed_margin_edges(pool: &StylePool, style: StyleId, basis: f32) -> PhysicalEdges {
    let basis = basis.max(0.0);
    let margin = pool.get(style).margin;
    let resolve = |value: LengthPctAuto| match value {
        LengthPctAuto::Px(px) => px.max(0.0),
        LengthPctAuto::Pct(pct) => (basis * pct / 100.0).max(0.0),
        LengthPctAuto::Calc { px, pct } => (px + basis * pct / 100.0).max(0.0),
        LengthPctAuto::Expr(id) => pool.resolve_calc_expr(id, basis).max(0.0),
        _ => 0.0,
    };
    PhysicalEdges {
        top: resolve(margin[0]),
        right: resolve(margin[1]),
        bottom: resolve(margin[2]),
        left: resolve(margin[3]),
    }
}

fn paint_inline_inset_shadows<S: PaintSink>(
    sink: &mut S,
    pool: &StylePool,
    style: StyleId,
    target: PhysicalRect,
    edges: &bt::InlinePieceEdges,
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
    let padding_radii = padding_clip_elliptical_radii_from(edges.radii, border);
    bs::paint_box_shadows(
        sink,
        padding,
        bs::shadow_radii(padding_radii),
        borders::border_corner_shapes(pool, style),
        shadows,
        Some(true),
        Some(crate::elliptical_radii_xy(padding_radii)),
        bs::OutsetShadowClip::ToBorderShape,
    );
}

/// Paint one line's piece of an inline box styled by `style`. `part` is the element to report
/// the drawing as, or `None` for a pseudo-element, which `element` only resolves images for.
#[allow(clippy::too_many_arguments)]
fn paint_inline_box<S: PaintSink>(
    sink: &mut S,
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    fragment: Piece,
    pool: &StylePool,
    style: StyleId,
    element: NodeId,
    part: Option<NodeId>,
    generated_by: Option<BoxId>,
    target: PhysicalRect,
    alpha: f32,
    piece: bt::InlinePiece,
) {
    if replaced::visibility_hidden(pool, style) {
        return;
    }
    let pushed = alpha < 1.0;
    if pushed {
        sink.push_opacity(alpha);
    }
    let has_shadows = replaced::has_box_shadow(pool, style);
    let has_background = backgrounds::has_background(pool, style);
    let has_border_image = masks::has_border_image_source(pool, style);
    let border_widths = borders::computed_border_widths(pool, style);
    let has_border = border_widths.top > 0.0
        || border_widths.right > 0.0
        || border_widths.bottom > 0.0
        || border_widths.left > 0.0;
    let outline = inline_text::outline_may_paint(pool, style)
        .then(|| borders::extract_outline(pool, style))
        .flatten();
    if !(has_shadows || has_background || has_border_image || has_border || outline.is_some()) {
        if pushed {
            sink.pop_opacity();
        }
        return;
    }
    let ext = pool.get(style).ext;
    let piece = if matches!(
        pool.ext_value(ext, PropertyId::BoxDecorationBreak),
        Some(ExtValue::Keyword("clone"))
    ) {
        bt::InlinePiece::default()
    } else {
        piece
    };
    let edges = inline_text::inline_piece_edges(pool, style, target, piece, border_widths);
    let shadows = if has_shadows {
        borders::extract_box_shadows(pool, style, target, edges.radii)
    } else {
        Vec::new()
    };
    inline_text::paint_inline_outer_shadows(
        sink,
        pool,
        style,
        target,
        edges.radii,
        edges.cut,
        &shadows,
    );
    let cut = edges.cut.top > 0.0
        || edges.cut.right > 0.0
        || edges.cut.bottom > 0.0
        || edges.cut.left > 0.0;
    let area = (cut && has_background && inline_text::inline_has_background_image(pool, style))
        .then(|| {
            let total = bt::inline_piece_total(ctx, view, fragment, (part, generated_by));
            inline_text::inline_background_area(pool, style, target, piece.before, total)
        });
    // The whole box, which positions the image, has both ends.
    let area_border = if area.is_some() {
        border_widths
    } else {
        edges.border
    };
    let border_rect = area.unwrap_or(target);
    let layers = if has_background {
        backgrounds::extract_background_layers_with_viewport(
            pool,
            style,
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
    paint_inline_inset_shadows(sink, pool, style, target, &edges, &shadows);
    let border_image_painted = if has_border_image {
        if let Some(part) = part {
            sink.begin_part(part, PaintPartKind::Border);
        }
        let painted = masks::extract_border_image(
            pool,
            style,
            Some(element),
            target,
            edges.border,
            ctx.provider,
        )
        .is_some_and(|spec| {
            crate::border_image::paint_border_image_spec(sink, &spec);
            true
        });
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
        let spec = borders::extract_border_spec_with_radii(pool, style, edges.border, edges.radii);
        if let Some(part) = part {
            sink.begin_part(part, PaintPartKind::Border);
        }
        bs::paint_borders(sink, target, &spec);
        if part.is_some() {
            sink.end_part();
        }
    }
    if let Some(outline) = outline {
        if let Some(part) = part {
            sink.begin_part(part, PaintPartKind::Outline);
        }
        bs::paint_outline(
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_inline_decoration<S: PaintSink>(
    sink: &mut S,
    ctx: &LinePaintContext<'_>,
    styles: &DocumentStyles,
    view: LayoutView,
    fragment: Piece,
    node_id: Option<NodeId>,
    target: PhysicalRect,
    alpha: f32,
    piece: bt::InlinePiece,
) {
    if let Some(doc) = ctx.doc {
        if let Some(element) = node_id.and_then(|node| resolve_element_node(doc, node)) {
            let style = styles.style_for(element.index() as usize);
            paint_inline_box(
                sink,
                ctx,
                view,
                fragment,
                &styles.pool,
                style,
                element,
                Some(element),
                None,
                target,
                alpha,
                piece,
            );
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
pub(crate) fn paint_pseudo_inline_box<S: PaintSink>(
    sink: &mut S,
    ctx: &LinePaintContext<'_>,
    styles: &DocumentStyles,
    view: LayoutView,
    fragment: Piece,
    cache: &mut LineInlineCache,
    pseudo: &PseudoBox,
    generated_by: Option<BoxId>,
    target: PhysicalRect,
    piece: bt::InlinePiece,
) {
    let (origin, style) = (pseudo.origin, pseudo.style);
    let pool = &styles.pool;
    let effects = pseudo_effect_specs(ctx, styles, origin, Some(style), target, cache);
    let ancestor_opacity = match ctx.frag_node {
        Some(_) => inline_ancestor_opacity(ctx, styles, Some(origin), &mut cache.opacity),
        None => 1.0,
    };
    let alpha = pool.paint(pool.get(style).paint).opacity * ancestor_opacity * ctx.opacity;
    let mut mask = masks::extract_mask_spec(
        pool,
        style,
        Some(origin),
        target,
        target,
        target,
        borders::border_radii(pool, style, target),
        borders::computed_border_widths(pool, style),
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
            pool,
            style,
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

#[cfg(test)]
mod tests;
