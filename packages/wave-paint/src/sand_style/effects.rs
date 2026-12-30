// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Effect layer specs from a Sand computed style, sharing the Stylo geometry.

use sand::computed::shapes::ClipPathSpec;
use sand::computed::{LengthPct, LengthPctAuto, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_dom::Document;
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect};
use wave_layout::view::{LayoutView, Piece, Rounded};

use super::borders::{border_radii, computed_border_widths};
use super::clip_path::extract_clip_path;
use super::filters_text::{blend_mode, extract_backdrop_filters, extract_filters};
use crate::borders_shadows::CornerRadius;
use crate::effects_replaced::EffectLayerSpec;
use crate::layer_bounds::filter_layer_bounds;
use crate::transforms::bake_transform_origin;

const BACKDROP_ROOT_NAMES: [&str; 6] = [
    "opacity",
    "filter",
    "backdrop-filter",
    "view-transition-name",
    "mix-blend-mode",
    "clip-path",
];

/// Whether `style` isolates its contents, including via `will-change`.
pub fn isolates(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    matches!(
        pool.ext_value(box_.ext, PropertyId::Isolation),
        Some(ExtValue::Keyword("isolate"))
    ) || wave_layout::sand_style::will_change_any(
        pool.ext_value(box_.ext, PropertyId::WillChange),
        &BACKDROP_ROOT_NAMES,
    )
}

fn explicit_clip(pool: &StylePool, style: StyleId, view: LayoutView, piece: Piece) -> bool {
    if view.clips_overflow(piece) {
        return true;
    }
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    effects
        .clip_path
        .as_ref()
        .is_some_and(|spec| !matches!(spec, ClipPathSpec::None))
}

#[allow(clippy::too_many_arguments)]
fn build_effect_spec(
    pool: &StylePool,
    style: StyleId,
    doc: &Document,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    margin_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    transform: Option<[f64; 6]>,
    filter_bounds: Option<PhysicalRect>,
) -> EffectLayerSpec {
    let paint = pool.paint(pool.get(style).paint);
    EffectLayerSpec {
        opacity: paint.opacity.clamp(0.0, 1.0),
        blend_mode: blend_mode(pool, style),
        filters: extract_filters(pool, style, doc),
        backdrop_filters: extract_backdrop_filters(pool, style, doc),
        clip_path: extract_clip_path(
            pool,
            style,
            border_rect,
            padding_rect,
            content_rect,
            margin_rect,
            radii,
            border,
            padding,
        ),
        isolation: isolates(pool, style),
        transform,
        border_rect,
        border_radii: radii.map(|r| r.rx.max(r.ry).max(0.0)),
        filter_bounds,
    }
}

/// Extract group effects for a fragment's stacking-context layer.
pub fn extract_effect_spec(
    pool: &StylePool,
    style: StyleId,
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    abs_origin: PhysicalPoint,
) -> EffectLayerSpec {
    let Some(Rounded(border_box)) = view.border_box(piece) else {
        return EffectLayerSpec::default();
    };
    let border_rect = PhysicalRect {
        x: abs_origin.x,
        y: abs_origin.y,
        width: border_box.width,
        height: border_box.height,
    }
    .pixel_snapped();
    let Some(edges) = view.edges(piece) else {
        return EffectLayerSpec::default();
    };
    let (border, padding) = (edges.border, edges.padding);
    let padding_rect = PhysicalRect {
        x: border_rect.x + border.left,
        y: border_rect.y + border.top,
        width: (border_rect.width - border.left - border.right).max(0.0),
        height: (border_rect.height - border.top - border.bottom).max(0.0),
    };
    let content_rect = PhysicalRect {
        x: padding_rect.x + padding.left,
        y: padding_rect.y + padding.top,
        width: (padding_rect.width - padding.left - padding.right).max(0.0),
        height: (padding_rect.height - padding.top - padding.bottom).max(0.0),
    };
    let Some(margin) = view.margin(piece) else {
        return EffectLayerSpec::default();
    };
    let margin_rect = PhysicalRect {
        x: border_rect.x - margin.left,
        y: border_rect.y - margin.top,
        width: border_rect.width + margin.left + margin.right,
        height: border_rect.height + margin.top + margin.bottom,
    };
    let transform = view.transform(piece).map(|m| {
        let matrix = m.map(f64::from);
        let pct = view.transform_origin_pct(piece);
        let ox = abs_origin.x + pct[0] * border_box.width;
        let oy = abs_origin.y + pct[1] * border_box.height;
        bake_transform_origin(matrix, ox, oy)
    });
    let radii = border_radii(pool, style, border_rect);
    let filter_bounds = if explicit_clip(pool, style, view, piece) {
        filter_layer_bounds(view, piece, abs_origin, border_rect)
    } else {
        None
    };
    build_effect_spec(
        pool,
        style,
        doc,
        border_rect,
        padding_rect,
        content_rect,
        margin_rect,
        radii,
        border,
        padding,
        transform,
        filter_bounds,
    )
}

/// Extract group effects for an element anchored to an explicit border box.
pub fn extract_effect_spec_with_border_rect(
    pool: &StylePool,
    style: StyleId,
    doc: &Document,
    border_rect: PhysicalRect,
) -> EffectLayerSpec {
    let radii = border_radii(pool, style, border_rect);
    let border = computed_border_widths(pool, style);
    let padding = PhysicalEdges::default();
    build_effect_spec(
        pool,
        style,
        doc,
        border_rect,
        border_rect,
        border_rect,
        border_rect,
        radii,
        border,
        padding,
        None,
        None,
    )
}

fn margin_edge(pool: &StylePool, value: LengthPctAuto, basis: f32) -> f32 {
    let value = match value {
        LengthPctAuto::Px(px) => LengthPct::Px(px),
        LengthPctAuto::Pct(pct) => LengthPct::Pct(pct),
        LengthPctAuto::Calc { px, pct } => LengthPct::Calc { px, pct },
        LengthPctAuto::Expr(id) => LengthPct::Expr(id),
        _ => return 0.0,
    };
    super::resolve_length(pool, value, basis.max(0.0)).max(0.0)
}

/// The resolved margin edges of `style`, with percentages of `basis`.
pub(crate) fn computed_margin_edges(pool: &StylePool, style: StyleId, basis: f32) -> PhysicalEdges {
    let margin = pool.get(style).margin;
    PhysicalEdges {
        top: margin_edge(pool, margin[0], basis),
        right: margin_edge(pool, margin[1], basis),
        bottom: margin_edge(pool, margin[2], basis),
        left: margin_edge(pool, margin[3], basis),
    }
}

/// Extract group effects for an inline element using its decoration bounds.
pub fn extract_inline_effect_spec(
    pool: &StylePool,
    style: StyleId,
    doc: &Document,
    border_rect: PhysicalRect,
) -> EffectLayerSpec {
    let radii = border_radii(pool, style, border_rect);
    let border = computed_border_widths(pool, style);
    let padding = PhysicalEdges::default();
    let margin = computed_margin_edges(pool, style, border_rect.width);
    let margin_rect = PhysicalRect {
        x: border_rect.x - margin.left,
        y: border_rect.y - margin.top,
        width: border_rect.width + margin.left + margin.right,
        height: border_rect.height + margin.top + margin.bottom,
    };
    let mut spec = build_effect_spec(
        pool,
        style,
        doc,
        border_rect,
        border_rect,
        border_rect,
        margin_rect,
        radii,
        border,
        padding,
        None,
        None,
    );
    spec.opacity = 1.0;
    spec
}

#[cfg(test)]
mod tests;
