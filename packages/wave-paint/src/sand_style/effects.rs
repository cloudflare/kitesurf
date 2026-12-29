// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Effect layer specs from a Sand computed style, sharing the Stylo geometry.

use sand::computed::shapes::ClipPathSpec;
use sand::computed::{StyleId, StylePool};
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
use crate::style_extract::{bake_transform_origin, filter_layer_bounds};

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

#[cfg(test)]
mod tests {
    use super::*;
    use wave_dom::sand_dom::styled_by_both;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    fn spec_close(a: &EffectLayerSpec, b: &EffectLayerSpec) -> bool {
        a.opacity == b.opacity
            && a.blend_mode == b.blend_mode
            && a.filters == b.filters
            && a.backdrop_filters == b.backdrop_filters
            && a.isolation == b.isolation
            && a.clip_path == b.clip_path
            && a.transform == b.transform
            && a.filter_bounds == b.filter_bounds
            && a.border_rect == b.border_rect
            && a.border_radii
                .iter()
                .zip(&b.border_radii)
                .all(|(x, y)| close(*x, *y))
    }

    fn with_layout<R>(
        css: &str,
        read: impl FnOnce(&Document, &StylePool, StyleId, LayoutView, Piece) -> R,
    ) -> R {
        let html = format!("<div style='{css}'></div>");
        let (doc, styles) = styled_by_both(&html);
        let mut text = wave_text::TextContext::new();
        let mut layout = wave_layout::LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let view = layout.view();
        let node = doc.query_selector(doc.root(), "div").unwrap().unwrap();
        let piece = view.first_piece(node).unwrap();
        let style = styles.style_for(node.index() as usize);
        read(&doc, &styles.pool, style, view, piece)
    }

    const CASES: &[&str] = &[
        "opacity: .5",
        "filter: blur(1px)",
        "backdrop-filter: blur(2px)",
        "mix-blend-mode: multiply",
        "clip-path: circle(50%)",
        "isolation: isolate",
        "will-change: opacity",
        "will-change: isolation",
        "opacity: .5; filter: blur(1px)",
        "filter: blur(1px); backdrop-filter: blur(2px)",
    ];

    #[test]
    fn effect_spec_matches_stylo() {
        let origin = PhysicalPoint { x: 0.0, y: 0.0 };
        for css in CASES {
            with_layout(css, |doc, pool, style, view, piece| {
                let cv = doc
                    .computed_style(doc.query_selector(doc.root(), "div").unwrap().unwrap())
                    .unwrap();
                let expected =
                    crate::style_extract::extract_effect_spec(&cv, doc, view, piece, origin);
                let actual = extract_effect_spec(pool, style, doc, view, piece, origin);
                assert!(spec_close(&actual, &expected), "{css}: {actual:?}");
            });
        }
    }

    #[test]
    fn border_rect_effect_spec_matches_stylo() {
        let border_rect = PhysicalRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 50.0,
        };
        for css in CASES {
            with_layout(css, |doc, pool, style, _, _| {
                let node = doc.query_selector(doc.root(), "div").unwrap().unwrap();
                let cv = doc.computed_style(node).unwrap();
                let expected = crate::style_extract::extract_effect_spec_with_border_rect(
                    &cv,
                    doc,
                    border_rect,
                );
                let actual = extract_effect_spec_with_border_rect(pool, style, doc, border_rect);
                assert!(spec_close(&actual, &expected), "{css}: {actual:?}");
            });
        }
    }

    #[test]
    fn plain_box_has_no_effects() {
        with_layout("", |doc, pool, style, view, piece| {
            let origin = PhysicalPoint { x: 0.0, y: 0.0 };
            let spec = extract_effect_spec(pool, style, doc, view, piece, origin);
            let mut expected = EffectLayerSpec::default();
            expected.border_rect = spec.border_rect;
            assert_eq!(spec, expected);
            assert!(!super::super::stacking::style_has_effects(
                pool, style, false
            ));
        });
    }
}
