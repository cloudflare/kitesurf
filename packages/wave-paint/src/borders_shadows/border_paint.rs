// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Border side geometry and border painting.

use super::contour::{build_contour_path_elliptical, build_shaped_contour, has_corner_shape};
use super::{non_negative, BorderSpec, BorderStyleKind, CornerRadius, CornerShape};
use crate::{rect, ClipShape, PaintSink, Rgba8};
use kurbo::{BezPath, Point, Vec2};
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};

const DOUBLE_BANDS: [(f64, f64); 2] = [(0.0, 1.0 / 3.0), (2.0 / 3.0, 1.0)];
fn inner_border_radii(radii: [CornerRadius; 4], widths: [f32; 4]) -> [CornerRadius; 4] {
    let [top, right, bottom, left] = widths;
    [
        CornerRadius::new(radii[0].rx - left, radii[0].ry - top),
        CornerRadius::new(radii[1].rx - right, radii[1].ry - top),
        CornerRadius::new(radii[2].rx - right, radii[2].ry - bottom),
        CornerRadius::new(radii[3].rx - left, radii[3].ry - bottom),
    ]
    .map(|r| CornerRadius::new(r.rx.max(0.0), r.ry.max(0.0)))
}

fn edge_insets(widths: [f32; 4]) -> PhysicalEdges {
    let w = widths.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    PhysicalEdges {
        top: w[0],
        right: w[1],
        bottom: w[2],
        left: w[3],
    }
}
fn build_rounded_border_clip(
    bounds: PhysicalRect,
    widths: [f32; 4],
    spec: &BorderSpec,
) -> Option<ClipShape> {
    if spec.radii.iter().all(|r| r.is_zero()) {
        return None;
    }
    let w = widths.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let inner_rect = rect(
        bounds.x + w[3],
        bounds.y + w[0],
        (bounds.width - w[3] - w[1]).max(0.0),
        (bounds.height - w[0] - w[2]).max(0.0),
    );
    let inner_empty = inner_rect.width <= 0.0 || inner_rect.height <= 0.0;
    if has_corner_shape(spec.corner_shapes) {
        let outer = build_shaped_contour(
            bounds,
            spec.radii,
            spec.corner_shapes,
            PhysicalEdges::default(),
        );
        if inner_empty {
            return Some(ClipShape::Path(outer));
        }
        let inner =
            build_shaped_contour(bounds, spec.radii, spec.corner_shapes, edge_insets(widths));
        let mut ring = outer;
        ring.extend(inner.reverse_subpaths().elements().iter().copied());
        return Some(ClipShape::Path(ring));
    }
    let outer = build_contour_path_elliptical(bounds, spec.radii, CornerShape::Round);
    if inner_empty {
        return Some(ClipShape::Path(outer));
    }
    let inner_radii = inner_border_radii(spec.radii, widths);
    let inner = build_contour_path_elliptical(inner_rect, inner_radii, CornerShape::Round);
    let mut ring = outer;
    ring.extend(inner.reverse_subpaths().elements().iter().copied());
    Some(ClipShape::Path(ring))
}
#[derive(Clone, Copy)]
pub(super) struct SideGeometry {
    outer: [Point; 2],
    inner: [Point; 2],
}

pub(super) fn side_geometries(rect: PhysicalRect, widths: [f32; 4]) -> [SideGeometry; 4] {
    let (x0, y0) = (f64::from(rect.x), f64::from(rect.y));
    let (x1, y1) = (x0 + f64::from(rect.width), y0 + f64::from(rect.height));
    let w = widths.map(non_negative);
    let left = (x0 + w[3]).min(x1);
    let top = (y0 + w[0]).min(y1);
    let right = (x1 - w[1]).max(left);
    let bottom = (y1 - w[2]).max(top);
    let outer = [
        Point::new(x0, y0),
        Point::new(x1, y0),
        Point::new(x1, y1),
        Point::new(x0, y1),
    ];
    let inner = [
        Point::new(left, top),
        Point::new(right, top),
        Point::new(right, bottom),
        Point::new(left, bottom),
    ];
    std::array::from_fn(|i| SideGeometry {
        outer: [outer[i], outer[(i + 1) % 4]],
        inner: [inner[i], inner[(i + 1) % 4]],
    })
}

fn band_path(geometry: SideGeometry, from: f64, to: f64) -> BezPath {
    let mut path = BezPath::new();
    path.move_to(geometry.outer[0].lerp(geometry.inner[0], from));
    path.line_to(geometry.outer[1].lerp(geometry.inner[1], from));
    path.line_to(geometry.outer[1].lerp(geometry.inner[1], to));
    path.line_to(geometry.outer[0].lerp(geometry.inner[0], to));
    path.close_path();
    path
}

fn paint_dashed_side<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    side: usize,
    width: f32,
    color: Rgba8,
    dotted: bool,
) {
    if width <= 0.0 || bounds.width <= 0.0 || bounds.height <= 0.0 {
        return;
    }
    let (origin, band, horizontal) = match side {
        0 => (bounds.x, bounds.y, true),
        1 => (bounds.y, bounds.x + bounds.width - width, false),
        2 => (bounds.x, bounds.y + bounds.height - width, true),
        _ => (bounds.y, bounds.x, false),
    };
    let size = [bounds.width, bounds.height];
    let length = size[usize::from(!horizontal)];
    let (dash, gap) = if dotted {
        (width, width)
    } else {
        (width * 2.0, width)
    };
    let mut position = origin;
    let limit = origin + length;
    let step = dash + gap;
    if !step.is_finite() || step <= 0.0 || !limit.is_finite() {
        return;
    }
    while position < limit {
        let end = (position + dash).min(limit);
        let segment = if horizontal {
            rect(position, band, end - position, width)
        } else {
            rect(band, position, width, end - position)
        };
        sink.fill_rect(segment, color);
        let next = position + step;
        if next <= position {
            break;
        }
        position = next;
    }
}

fn shade(color: Rgba8, factor: f32) -> Rgba8 {
    let peak = f32::from(color.0[0].max(color.0[1]).max(color.0[2]));
    let target = (peak + 255.0 * factor).clamp(0.0, 255.0);
    let channel = |c: u8| {
        if peak > 0.0 {
            (f32::from(c) * target / peak).round().clamp(0.0, 255.0) as u8
        } else if factor > 0.0 {
            (255.0 * factor).round() as u8
        } else {
            0
        }
    };
    Rgba8::new(
        channel(color.0[0]),
        channel(color.0[1]),
        channel(color.0[2]),
        color.0[3],
    )
}

fn paint_3d_side<S: PaintSink>(
    sink: &mut S,
    geometry: SideGeometry,
    side: usize,
    style: BorderStyleKind,
    color: Rgba8,
) {
    let top_or_left = side == 0 || side == 3;
    match style {
        BorderStyleKind::Inset | BorderStyleKind::Outset => {
            let dark = if style == BorderStyleKind::Inset {
                top_or_left
            } else {
                !top_or_left
            };
            let tone = if dark {
                shade(color, -0.33)
            } else {
                shade(color, 0.33)
            };
            sink.fill_path(&band_path(geometry, 0.0, 1.0), tone);
        }
        BorderStyleKind::Groove | BorderStyleKind::Ridge => {
            let groove = style == BorderStyleKind::Groove;
            let outer_dark = if groove { top_or_left } else { !top_or_left };
            let inner_light = outer_dark;
            let outer_color = if outer_dark {
                shade(color, -0.33)
            } else {
                shade(color, 0.33)
            };
            let inner_color = if inner_light {
                shade(color, 0.33)
            } else {
                shade(color, -0.33)
            };
            sink.fill_path(&band_path(geometry, 0.0, 0.5), outer_color);
            sink.fill_path(&band_path(geometry, 0.5, 1.0), inner_color);
        }
        _ => {}
    }
}

fn paint_side_style<S: PaintSink>(
    sink: &mut S,
    geometry: SideGeometry,
    side: usize,
    style: BorderStyleKind,
    color: Rgba8,
) {
    match style {
        BorderStyleKind::None | BorderStyleKind::Dashed | BorderStyleKind::Dotted => {}
        BorderStyleKind::Double => {
            for (from, to) in DOUBLE_BANDS {
                sink.fill_path(&band_path(geometry, from, to), color);
            }
        }
        BorderStyleKind::Groove
        | BorderStyleKind::Ridge
        | BorderStyleKind::Inset
        | BorderStyleKind::Outset => paint_3d_side(sink, geometry, side, style, color),
        _ => sink.fill_path(&band_path(geometry, 0.0, 1.0), color),
    }
}

pub(super) fn border_side_visible(width: f32, style: BorderStyleKind, color: Rgba8) -> bool {
    width > 0.0 && style != BorderStyleKind::None && !color.is_transparent()
}

pub(super) fn paint_border_side<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    geometry: SideGeometry,
    side: usize,
    width: f32,
    style: BorderStyleKind,
    color: Rgba8,
) {
    match style {
        BorderStyleKind::Dashed => paint_dashed_side(sink, bounds, side, width, color, false),
        BorderStyleKind::Dotted => paint_dashed_side(sink, bounds, side, width, color, true),
        _ => paint_side_style(sink, geometry, side, style, color),
    }
}

// Independently antialiased diagonals leave a seam at a same-color corner.
// Give each corner to the horizontal edge, even when another side is absent.
fn paint_square_solid<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    [top, right, bottom, left]: [f32; 4],
    color: Rgba8,
) {
    if top + bottom >= bounds.height || left + right >= bounds.width {
        return sink.fill_rect(bounds, color);
    }
    let (x, y) = (bounds.x, bounds.y);
    let inner_h = bounds.height - top - bottom;
    let mut fill = |x, y, w, h| {
        if w > 0.0 && h > 0.0 {
            sink.fill_rect(rect(x, y, w, h), color);
        }
    };
    fill(x, y, bounds.width, top);
    fill(x, y + bounds.height - bottom, bounds.width, bottom);
    fill(x, y + top, left, inner_h);
    fill(x + bounds.width - right, y + top, right, inner_h);
}

fn paint_solid_ring<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    spec: &BorderSpec,
    widths: [f32; 4],
    color: Rgba8,
) {
    let shaped = has_corner_shape(spec.corner_shapes);
    let contour = |insets: [f32; 4]| {
        if shaped {
            return build_shaped_contour(
                bounds,
                spec.radii,
                spec.corner_shapes,
                edge_insets(insets),
            );
        }
        let [top, right, bottom, left] = insets;
        let inner = rect(
            bounds.x + left,
            bounds.y + top,
            bounds.width - left - right,
            bounds.height - top - bottom,
        );
        if inner.width <= 0.0 || inner.height <= 0.0 {
            return BezPath::new();
        }
        let radii = inner_border_radii(spec.radii, insets);
        build_contour_path_elliptical(inner, radii, CornerShape::Round)
    };
    let mut ring = contour([0.0; 4]);
    let hole = contour(widths);
    if !hole.elements().is_empty() {
        ring.extend(hole.reverse_subpaths().elements().iter().copied());
    }
    sink.fill_path(&ring, color);
}

/// Paint borders, as one shape when every visible side is solid and has the same color.
pub fn paint_borders<S: PaintSink>(sink: &mut S, bounds: PhysicalRect, spec: &BorderSpec) {
    if bounds.width <= 0.0 || bounds.height <= 0.0 {
        return;
    }
    let widths = [
        spec.widths.top,
        spec.widths.right,
        spec.widths.bottom,
        spec.widths.left,
    ];
    let visible =
        |side: usize| border_side_visible(widths[side], spec.styles[side], spec.colors[side]);
    let Some(first) = (0..4).find(|&side| visible(side)) else {
        return;
    };
    let color = spec.colors[first];
    let one_solid_color = (0..4).all(|side| {
        widths[side] == 0.0
            || (spec.styles[side] == BorderStyleKind::Solid && spec.colors[side] == color)
    });
    if one_solid_color && spec.radii.iter().all(|r| r.is_zero()) {
        return paint_square_solid(sink, bounds, widths, color);
    }
    if one_solid_color {
        return paint_solid_ring(sink, bounds, spec, widths, color);
    }
    if has_corner_shape(spec.corner_shapes)
        && spec
            .styles
            .iter()
            .all(|&style| style == BorderStyleKind::Solid)
    {
        return paint_shaped_solid_borders(sink, bounds, spec, widths);
    }
    let clip = build_rounded_border_clip(bounds, widths, spec);
    if let Some(clip) = clip.clone() {
        sink.push_clip(clip);
    }
    let geometries = side_geometries(bounds, widths);
    for side in 0..4 {
        let (width, color, style) = (widths[side], spec.colors[side], spec.styles[side]);
        if border_side_visible(width, style, color) {
            paint_border_side(sink, bounds, geometries[side], side, width, style, color);
        }
    }
    if spec.radii.iter().all(|r| r.is_zero()) && !has_corner_shape(spec.corner_shapes) {
        let (x, y, w, h) = (bounds.x, bounds.y, bounds.width, bounds.height);
        let corners = [
            (0usize, 3usize, x, y, widths[3], widths[0]),
            (0, 1, x + w - widths[1], y, widths[1], widths[0]),
            (
                2,
                1,
                x + w - widths[1],
                y + h - widths[2],
                widths[1],
                widths[2],
            ),
            (2, 3, x, y + h - widths[2], widths[3], widths[2]),
        ];
        for (a, b, cx, cy, cw, ch) in corners {
            if cw > 0.0
                && ch > 0.0
                && visible(a)
                && visible(b)
                && spec.styles[a] == BorderStyleKind::Solid
                && spec.styles[b] == BorderStyleKind::Solid
                && spec.colors[a] == spec.colors[b]
                && spec.colors[a].0[3] == 255
            {
                sink.fill_rect(rect(cx, cy, cw, ch), spec.colors[a]);
            }
        }
    }
    if clip.is_some() {
        sink.pop_clip();
    }
}

fn paint_shaped_solid_borders<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    spec: &BorderSpec,
    widths: [f32; 4],
) {
    let outer = build_shaped_contour(
        bounds,
        spec.radii,
        spec.corner_shapes,
        PhysicalEdges::default(),
    );
    let hole = build_shaped_contour(bounds, spec.radii, spec.corner_shapes, edge_insets(widths));
    let mut ring = outer;
    if !hole.elements().is_empty() {
        ring.extend(hole.reverse_subpaths().elements().iter().copied());
    }
    let active: Vec<usize> = (0..4)
        .filter(|&side| widths[side] > 0.0 && !spec.colors[side].is_transparent())
        .collect();
    if active.is_empty() {
        return;
    }
    let uniform = active.len() == 4 && spec.colors.iter().all(|color| *color == spec.colors[0]);
    if uniform {
        sink.fill_path(&ring, spec.colors[0]);
        return;
    }
    for side in active {
        let wedge = corner_shaped_edge_wedge(bounds, widths, spec.radii, side);
        sink.push_clip(ClipShape::Path(wedge));
        sink.fill_path(&ring, spec.colors[side]);
        sink.pop_clip();
    }
}

fn corner_shaped_edge_wedge(
    bounds: PhysicalRect,
    widths: [f32; 4],
    radii: [CornerRadius; 4],
    edge: usize,
) -> BezPath {
    let (x0, y0) = (f64::from(bounds.x), f64::from(bounds.y));
    let (x1, y1) = (x0 + f64::from(bounds.width), y0 + f64::from(bounds.height));
    let (wt, wr, wb, wl) = (
        f64::from(non_negative(widths[0])),
        f64::from(non_negative(widths[1])),
        f64::from(non_negative(widths[2])),
        f64::from(non_negative(widths[3])),
    );
    let inner = |outer: Point, inward: Vec2, radius: CornerRadius| {
        let reach = |r: f64, w: f64| if w != 0.0 { r / w.abs() } else { 0.0 };
        let to_centre = |side: f64, w: f64| {
            if w != 0.0 {
                side / 2.0 / w.abs()
            } else {
                f64::INFINITY
            }
        };
        let scale = (1.0
            + reach(f64::from(radius.rx), inward.x).max(reach(f64::from(radius.ry), inward.y)))
        .min(to_centre(f64::from(bounds.width), inward.x))
        .min(to_centre(f64::from(bounds.height), inward.y))
        .max(1.0);
        outer + inward * scale
    };
    let (tl, tr) = (Point::new(x0, y0), Point::new(x1, y0));
    let (br, bl) = (Point::new(x1, y1), Point::new(x0, y1));
    let tl_in = inner(tl, Vec2::new(wl, wt), radii[0]);
    let tr_in = inner(tr, Vec2::new(-wr, wt), radii[1]);
    let br_in = inner(br, Vec2::new(-wr, -wb), radii[2]);
    let bl_in = inner(bl, Vec2::new(wl, -wb), radii[3]);
    let [a, b, b_in, a_in] = match edge {
        0 => [tl, tr, tr_in, tl_in],
        1 => [tr, br, br_in, tr_in],
        2 => [br, bl, bl_in, br_in],
        _ => [bl, tl, tl_in, bl_in],
    };
    let mut path = BezPath::new();
    path.move_to(a);
    path.line_to(b);
    path.line_to(b_in);
    path.line_to(a_in);
    path.close_path();
    path
}
