// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS outline painting, including dashed and dotted contours.

use super::contour::build_contour_path_elliptical;
use super::{paint_borders, uniform_edges, BorderSpec, BorderStyleKind, CornerRadius, CornerShape};
use crate::{rect, PaintSink, Rgba8};
use kurbo::{BezPath, Point};
use wave_layout::geometry::PhysicalRect;

fn expand_rect(bounds: PhysicalRect, amount: f32) -> PhysicalRect {
    rect(
        bounds.x - amount,
        bounds.y - amount,
        bounds.width + amount * 2.0,
        bounds.height + amount * 2.0,
    )
}
fn flatten_contour(rect: PhysicalRect, radii: [CornerRadius; 4]) -> Vec<Point> {
    let path = build_contour_path_elliptical(rect, radii, CornerShape::Round);
    let mut points: Vec<Point> = Vec::new();
    kurbo::flatten(path.elements().iter().copied(), 0.25, |el| {
        if let kurbo::PathEl::MoveTo(p) | kurbo::PathEl::LineTo(p) = el {
            if points.last().is_none_or(|last| (*last - p).hypot() > 1e-6) {
                points.push(p);
            }
        }
    });
    if points.len() > 1 {
        let first = points[0];
        if let Some(last) = points.last() {
            if (*last - first).hypot() > 1e-6 {
                points.push(first);
            }
        }
    }
    points
}

fn polyline_cumulative(points: &[Point]) -> Vec<f64> {
    let mut cumulative = Vec::with_capacity(points.len());
    let mut total = 0.0;
    for (index, point) in points.iter().enumerate() {
        if index > 0 {
            total += (*point - points[index - 1]).hypot();
        }
        cumulative.push(total);
    }
    cumulative
}

fn point_at_distance(points: &[Point], cumulative: &[f64], dist: f64) -> Point {
    let Some(&total) = cumulative.last() else {
        return Point::ZERO;
    };
    if dist <= 0.0 {
        return points[0];
    }
    if dist >= total {
        return *points.last().unwrap_or(&points[0]);
    }
    let index = match cumulative.binary_search_by(|value| {
        value
            .partial_cmp(&dist)
            .unwrap_or(std::cmp::Ordering::Equal)
    }) {
        Ok(index) => return points[index],
        Err(index) => index.saturating_sub(1),
    };
    let seg_len = cumulative[index + 1] - cumulative[index];
    if seg_len <= 0.0 {
        return points[index];
    }
    let t = (dist - cumulative[index]) / seg_len;
    points[index].lerp(points[index + 1], t)
}

fn append_dash(path: &mut BezPath, points: &[Point], cumulative: &[f64], start: f64, end: f64) {
    let p0 = point_at_distance(points, cumulative, start);
    let p1 = point_at_distance(points, cumulative, end);
    if (p1 - p0).hypot() <= 1e-6 {
        return;
    }
    path.move_to(p0);
    for (index, &dist) in cumulative.iter().enumerate().skip(1) {
        if dist <= start {
            continue;
        }
        if dist >= end {
            break;
        }
        path.line_to(points[index]);
    }
    path.line_to(p1);
}

fn dashed_contour_path(
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    width: f32,
    dotted: bool,
) -> BezPath {
    let mut path = BezPath::new();
    let points = flatten_contour(rect, radii);
    if points.len() < 2 {
        return path;
    }
    let cumulative = polyline_cumulative(&points);
    let total = cumulative.last().copied().unwrap_or(0.0);
    let dash = if dotted { width } else { width * 2.0 };
    let step = dash + width;
    if !step.is_finite() || step <= 0.0 || !total.is_finite() || total <= 0.0 {
        return path;
    }
    let mut start = 0.0f64;
    while start < total {
        let end = (start + f64::from(dash)).min(total);
        append_dash(&mut path, &points, &cumulative, start, end);
        let next = start + f64::from(step);
        if next <= start {
            break;
        }
        start = next;
    }
    path
}

/// Paint a CSS outline outside the border box with the given offset.
#[allow(clippy::too_many_arguments)]
pub fn paint_outline<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    radii: [CornerRadius; 4],
    width: f32,
    offset: f32,
    style: BorderStyleKind,
    color: Rgba8,
) {
    if width <= 0.0 || style == BorderStyleKind::None || color.is_transparent() {
        return;
    }
    let outer_rect = expand_rect(bounds, offset + width);
    let outer_radii = radii.map(|r| r.expand(offset + width));
    match style {
        BorderStyleKind::Dashed | BorderStyleKind::Dotted => {
            let mid_rect = expand_rect(bounds, offset + width * 0.5);
            let mid_radii = radii.map(|r| r.expand(offset + width * 0.5));
            let path =
                dashed_contour_path(mid_rect, mid_radii, width, style == BorderStyleKind::Dotted);
            if !path.elements().is_empty() {
                sink.stroke_path(&path, width, color);
            }
            return;
        }
        BorderStyleKind::Double
        | BorderStyleKind::Groove
        | BorderStyleKind::Ridge
        | BorderStyleKind::Inset
        | BorderStyleKind::Outset => {
            let spec = BorderSpec {
                widths: uniform_edges(width),
                colors: [color; 4],
                styles: [style; 4],
                radii: outer_radii,
                corner_shapes: [CornerShape::Round; 4],
            };
            paint_borders(sink, outer_rect, &spec);
            return;
        }
        _ => {}
    }
    let inner_rect = expand_rect(bounds, offset);
    if inner_rect.width <= 0.0 || inner_rect.height <= 0.0 {
        let outer = build_contour_path_elliptical(outer_rect, outer_radii, CornerShape::Round);
        return sink.fill_path(&outer, color);
    }
    let outer = build_contour_path_elliptical(outer_rect, outer_radii, CornerShape::Round);
    let hole = build_contour_path_elliptical(
        inner_rect,
        radii.map(|r| r.expand(offset)),
        CornerShape::Round,
    );
    let mut ring = outer;
    ring.extend(hole.reverse_subpaths().elements().iter().copied());
    sink.fill_path(&ring, color);
}
