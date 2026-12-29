// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Box-shadow geometry and painting.

use super::contour::{
    build_contour_path_elliptical, build_contour_path_elliptical_shapes, build_shaped_contour,
    clamp_radii_elliptical,
};
use super::{non_negative, uniform_edges, CornerRadius, CornerShape};
use crate::{rect, BoxShadowParams, ClipShape, PaintSink};
use wave_layout::geometry::PhysicalRect;

fn circular_radii(radii: [CornerRadius; 4]) -> [f32; 4] {
    radii.map(|r| r.rx.max(r.ry).max(0.0))
}
fn offset_rect(bounds: PhysicalRect, dx: f32, dy: f32) -> PhysicalRect {
    rect(bounds.x + dx, bounds.y + dy, bounds.width, bounds.height)
}

fn inset_rect(bounds: PhysicalRect, amount: f32) -> PhysicalRect {
    let size = |value: f32| value - 2.0 * amount;
    rect(
        bounds.x + amount,
        bounds.y + amount,
        size(bounds.width),
        size(bounds.height),
    )
}
fn coverage_radii(radii: [f32; 4], shapes: [CornerShape; 4]) -> [f32; 4] {
    let factor = |shape: CornerShape| match shape {
        CornerShape::Round => 1.0,
        CornerShape::Bevel => 1.53,
        CornerShape::Scoop => 1.91,
        CornerShape::Notch => 2.16,
        CornerShape::Square => 0.0,
        CornerShape::Superellipse(k) if k >= 1.0 => 1.0 / f64::from(k),
        CornerShape::Superellipse(_) => 1.0,
    };
    [0, 1, 2, 3].map(|i| (non_negative(radii[i]) * factor(shapes[i])) as f32)
}

fn paint_contour_shadow<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    radii: [f32; 4],
    shapes: [CornerShape; 4],
    shadow: &BoxShadowParams,
) {
    let radii_c = radii.map(CornerRadius::circular);
    let offset = offset_rect(bounds, shadow.offset_x, shadow.offset_y);
    let spread = shadow.spread_radius;
    if shadow.inset {
        let hole_rect = inset_rect(offset, spread);
        if hole_rect.width <= 0.0 || hole_rect.height <= 0.0 {
            return;
        }
        let mut ring = build_contour_path_elliptical_shapes(bounds, radii_c, shapes);
        let insets = uniform_edges(spread);
        let hole = build_shaped_contour(offset, radii_c, shapes, insets);
        ring.extend(hole.reverse_subpaths().elements().iter().copied());
        return sink.fill_path(&ring, shadow.color);
    }
    let shadow_rect = inset_rect(offset, -spread);
    if shadow_rect.width <= 0.0 || shadow_rect.height <= 0.0 {
        return;
    }
    let insets = uniform_edges(-spread);
    let mut path = build_shaped_contour(bounds, radii_c, shapes, insets);
    path.apply_affine(kurbo::Affine::translate((
        f64::from(shadow.offset_x),
        f64::from(shadow.offset_y),
    )));
    sink.fill_path(&path, shadow.color);
}

pub(super) fn spread_shadow_radii(
    radii: [CornerRadius; 4],
    bounds: PhysicalRect,
    spread: f32,
) -> [CornerRadius; 4] {
    let width = non_negative(bounds.width);
    let height = non_negative(bounds.height);
    let spread = if spread.is_finite() {
        f64::from(spread)
    } else {
        0.0
    };
    clamp_radii_elliptical(width, height, radii).map(|r| {
        let rx = f64::from(r.rx);
        let ry = f64::from(r.ry);
        if rx <= 0.0 || ry <= 0.0 {
            return CornerRadius::ZERO;
        }
        let coverage = (2.0 * rx / width).min(2.0 * ry / height);
        let coverage = if coverage.is_finite() { coverage } else { 0.0 };
        let adjust = |value: f64| -> f64 {
            if spread < 0.0 {
                (value + spread).max(0.0)
            } else if value < spread && coverage <= 1.0 {
                value + spread * (1.0 - (1.0 - value / spread).powi(3) * (1.0 - coverage.powi(3)))
            } else {
                value + spread
            }
        };
        CornerRadius::new(adjust(rx) as f32, adjust(ry) as f32)
    })
}

/// Whether an outset box shadow is clipped outside the element's border shape.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutsetShadowClip {
    /// Clip the shadow outside the border-box shape so transparent backgrounds show through.
    ToBorderShape,
    /// Skip the clip when an opaque border-box background covers the shadow anyway.
    Unclipped,
}

fn paint_round_outset_shadow<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    radii: [CornerRadius; 4],
    shadow: &BoxShadowParams,
    clip: OutsetShadowClip,
) {
    let offset = offset_rect(bounds, shadow.offset_x, shadow.offset_y);
    let shadow_rect = inset_rect(offset, -shadow.spread_radius);
    if shadow_rect.width <= 0.0 || shadow_rect.height <= 0.0 {
        return;
    }
    let adjusted = spread_shadow_radii(radii, bounds, shadow.spread_radius);
    let path = build_contour_path_elliptical(shadow_rect, adjusted, CornerShape::Round);
    if clip == OutsetShadowClip::Unclipped {
        sink.fill_path(&path, shadow.color);
        return;
    }
    let x0 = bounds.x.min(shadow_rect.x);
    let y0 = bounds.y.min(shadow_rect.y);
    let x1 = (bounds.x + bounds.width).max(shadow_rect.x + shadow_rect.width);
    let y1 = (bounds.y + bounds.height).max(shadow_rect.y + shadow_rect.height);
    let area_rect = rect(x0, y0, x1 - x0, y1 - y0);
    let mut area =
        build_contour_path_elliptical(area_rect, [CornerRadius::ZERO; 4], CornerShape::Round);
    let hole = build_contour_path_elliptical(bounds, radii, CornerShape::Round);
    area.extend(hole.reverse_subpaths().elements().iter().copied());
    sink.push_clip(ClipShape::Path(area));
    sink.fill_path(&path, shadow.color);
    sink.pop_clip();
}

/// Paint box shadows bottommost first, preserving CSS list ordering.
#[allow(clippy::too_many_arguments)]
pub fn paint_box_shadows<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    radii: [f32; 4],
    shapes: [CornerShape; 4],
    shadows: &[BoxShadowParams],
    inset: Option<bool>,
    radii_xy: Option<[f32; 8]>,
    outset_clip: OutsetShadowClip,
) {
    let all_round = shapes.iter().all(|shape| *shape == CornerShape::Round);
    for shadow in shadows.iter().rev() {
        if inset.is_some_and(|kind| shadow.inset != kind) {
            continue;
        }
        if shadow.color.is_transparent() {
            continue;
        }
        if shadow.blur_radius <= 0.0 && !shadow.inset && all_round {
            let elliptical = shadow.radii_xy.map_or_else(
                || radii.map(CornerRadius::circular),
                |xy| {
                    [
                        CornerRadius::new(xy[0], xy[1]),
                        CornerRadius::new(xy[2], xy[3]),
                        CornerRadius::new(xy[4], xy[5]),
                        CornerRadius::new(xy[6], xy[7]),
                    ]
                },
            );
            paint_round_outset_shadow(sink, bounds, elliptical, shadow, outset_clip);
            continue;
        }
        if shadow.blur_radius <= 0.0 && !all_round {
            paint_contour_shadow(sink, bounds, radii, shapes, shadow);
            continue;
        }
        let mut params = *shadow;
        params.rect = bounds;
        params.radii = coverage_radii(radii, shapes);
        if let Some(radii_xy) = radii_xy {
            params.radii_xy = Some(radii_xy);
        }
        sink.draw_box_shadow(params);
    }
}

/// Convert elliptical radii to the circular approximation used by shadows.
pub fn shadow_radii(radii: [CornerRadius; 4]) -> [f32; 4] {
    circular_radii(radii)
}
