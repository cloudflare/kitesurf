// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS border geometry, outlines, and box-shadow painting.

use crate::{BoxShadowParams, ClipShape, PaintSink, Rgba8};
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};
use kurbo::{BezPath, Point};

const CIRCLE_KAPPA: f64 = 0.552_284_75;
const SUPERELLIPSE_SEGMENTS: usize = 16;
const DOUBLE_BANDS: [(f64, f64); 2] = [(0.0, 1.0 / 3.0), (2.0 / 3.0, 1.0)];

/// Elliptical corner radius with independent horizontal and vertical axes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CornerRadius {
    pub rx: f32,
    pub ry: f32,
}

impl CornerRadius {
    pub const ZERO: Self = Self { rx: 0.0, ry: 0.0 };

    pub const fn new(rx: f32, ry: f32) -> Self {
        Self { rx, ry }
    }

    pub fn is_zero(self) -> bool {
        self.rx <= 0.0 && self.ry <= 0.0
    }

    pub fn circular(radius: f32) -> Self {
        Self {
            rx: radius,
            ry: radius,
        }
    }

    pub fn inset(self, amount: f32) -> Self {
        Self {
            rx: (self.rx - amount).max(0.0),
            ry: (self.ry - amount).max(0.0),
        }
    }

    pub fn expand(self, amount: f32) -> Self {
        Self {
            rx: (self.rx + amount).max(0.0),
            ry: (self.ry + amount).max(0.0),
        }
    }
}

/// Border stroke style for one physical side.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum BorderStyleKind {
    #[default]
    None,
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

/// Corner contour family, matching CSS `corner-shape` superellipse K values.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum CornerShape {
    #[default]
    Round,
    Scoop,
    Bevel,
    Notch,
    Square,
    Superellipse(f32),
}

impl CornerShape {
    #[allow(dead_code)]
    fn parameter(self) -> f32 {
        match self {
            Self::Round => 1.0,
            Self::Scoop => -1.0,
            Self::Bevel => 0.0,
            Self::Notch => f32::NEG_INFINITY,
            Self::Square => f32::INFINITY,
            Self::Superellipse(k) => k,
        }
    }
}

/// Border geometry and colors; sides are top, right, bottom, left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BorderSpec {
    pub widths: PhysicalEdges,
    pub colors: [Rgba8; 4],
    pub styles: [BorderStyleKind; 4],
    pub radii: [CornerRadius; 4],
    pub corner_shape: CornerShape,
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

fn non_negative(value: f32) -> f64 {
    if value.is_finite() {
        f64::from(value.max(0.0))
    } else {
        0.0
    }
}

fn circular_radii(radii: [CornerRadius; 4]) -> [f32; 4] {
    radii.map(|r| r.rx.max(r.ry).max(0.0))
}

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

fn build_rounded_border_clip(
    bounds: PhysicalRect,
    widths: [f32; 4],
    spec: &BorderSpec,
) -> Option<ClipShape> {
    if spec.radii.iter().all(|r| r.is_zero()) {
        return None;
    }
    let outer = build_contour_path_elliptical(bounds, spec.radii, spec.corner_shape);
    let w = widths.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let inner_rect = rect(
        bounds.x + w[3],
        bounds.y + w[0],
        (bounds.width - w[3] - w[1]).max(0.0),
        (bounds.height - w[0] - w[2]).max(0.0),
    );
    if inner_rect.width <= 0.0 || inner_rect.height <= 0.0 {
        return Some(ClipShape::Path(outer));
    }
    let inner_radii = inner_border_radii(spec.radii, widths);
    let inner = build_contour_path_elliptical(inner_rect, inner_radii, spec.corner_shape);
    let mut ring = outer;
    ring.extend(inner.reverse_subpaths().elements().iter().copied());
    Some(ClipShape::Path(ring))
}

/// Build a closed clockwise contour path for a shaped rounded rectangle.
pub fn build_contour_path(rect: PhysicalRect, radii: [f32; 4], shape: CornerShape) -> BezPath {
    let mut path = BezPath::new();
    build_contour_path_into(rect, radii, shape, &mut path);
    path
}

/// Build a closed clockwise contour path into `path`, replacing its contents.
pub fn build_contour_path_into(
    rect: PhysicalRect,
    radii: [f32; 4],
    shape: CornerShape,
    path: &mut BezPath,
) {
    let radii = radii.map(CornerRadius::circular);
    build_contour_path_elliptical_into(rect, radii, shape, path);
}

/// Build a closed clockwise contour path with elliptical corner radii.
pub fn build_contour_path_elliptical(
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    shape: CornerShape,
) -> BezPath {
    let mut path = BezPath::new();
    build_contour_path_elliptical_into(rect, radii, shape, &mut path);
    path
}

/// Build a closed clockwise elliptical contour path into `path`.
pub fn build_contour_path_elliptical_into(
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    shape: CornerShape,
    path: &mut BezPath,
) {
    path.truncate(0);
    if !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return;
    }
    let r = clamp_radii_elliptical(f64::from(rect.width), f64::from(rect.height), radii);
    let (x0, y0) = (f64::from(rect.x), f64::from(rect.y));
    let (x1, y1) = (x0 + f64::from(rect.width), y0 + f64::from(rect.height));
    let ox = [x0, x1, x1, x0];
    let oy = [y0, y0, y1, y1];
    let rx = r.map(|c| f64::from(c.rx));
    let ry = r.map(|c| f64::from(c.ry));
    let sx = [x0, x1 - rx[1], x1, x0 + rx[3]];
    let sy = [y0 + ry[0], y0, y1 - ry[2], y1];
    let ex = [x0 + rx[0], x1, x1 - rx[2], x0];
    let ey = [y0, y0 + ry[1], y1, y1 - ry[3]];
    path.move_to(Point::new(sx[0], sy[0]));
    for i in 0..4 {
        let outer = Point::new(ox[i], oy[i]);
        let (start, end) = (Point::new(sx[i], sy[i]), Point::new(ex[i], ey[i]));
        append_corner(path, outer, start, end, shape);
        let next = (i + 1) % 4;
        path.line_to(Point::new(sx[next], sy[next]));
    }
    path.close_path();
}

fn clamp_radii_elliptical(width: f64, height: f64, radii: [CornerRadius; 4]) -> [CornerRadius; 4] {
    let mut out: [CornerRadius; 4] = radii.map(|r| CornerRadius {
        rx: non_negative(r.rx) as f32,
        ry: non_negative(r.ry) as f32,
    });
    let mut scale = 1.0_f64;
    let edges = [
        (0usize, 1usize, width, true),
        (1usize, 2usize, height, false),
        (2usize, 3usize, width, true),
        (3usize, 0usize, height, false),
    ];
    for (a, b, extent, horizontal) in edges {
        let ra = if horizontal { out[a].rx } else { out[a].ry } as f64;
        let rb = if horizontal { out[b].rx } else { out[b].ry } as f64;
        let sum = ra + rb;
        if sum > extent && sum > 0.0 {
            scale = scale.min(extent / sum);
        }
    }
    if scale < 1.0 {
        for r in &mut out {
            r.rx = (f64::from(r.rx) * scale) as f32;
            r.ry = (f64::from(r.ry) * scale) as f32;
        }
    }
    out
}

fn append_corner(path: &mut BezPath, outer: Point, start: Point, end: Point, shape: CornerShape) {
    if (start - outer).hypot() <= f64::EPSILON {
        return path.line_to(end);
    }
    let inner = Point::new(start.x + end.x - outer.x, start.y + end.y - outer.y);
    match shape {
        CornerShape::Square => path.line_to(outer),
        CornerShape::Bevel => {}
        CornerShape::Notch => path.line_to(inner),
        CornerShape::Round => return append_round(path, outer, start, end),
        CornerShape::Scoop => return append_scoop(path, outer, start, end),
        CornerShape::Superellipse(k) => {
            return append_superellipse(path, outer, inner, start, end, k)
        }
    }
    path.line_to(end);
}

fn append_round(path: &mut BezPath, outer: Point, start: Point, end: Point) {
    let c1 = start + (outer - start) * CIRCLE_KAPPA;
    let c2 = end + (outer - end) * CIRCLE_KAPPA;
    path.curve_to(c1, c2, end);
}

fn append_scoop(path: &mut BezPath, outer: Point, start: Point, end: Point) {
    let c1 = start + (end - outer) * CIRCLE_KAPPA;
    let c2 = end + (start - outer) * CIRCLE_KAPPA;
    path.curve_to(c1, c2, end);
}

fn append_superellipse(
    path: &mut BezPath,
    outer: Point,
    inner: Point,
    start: Point,
    end: Point,
    k: f32,
) {
    if k.is_nan() || k == 1.0 {
        return append_round(path, outer, start, end);
    }
    if k == 0.0 {
        return path.line_to(end);
    }
    if k == -1.0 {
        return append_scoop(path, outer, start, end);
    }
    if k == f32::INFINITY {
        path.line_to(outer);
        return path.line_to(end);
    }
    if k == f32::NEG_INFINITY {
        path.line_to(inner);
        return path.line_to(end);
    }
    let exponent = 2.0_f64.powf(1.0 - f64::from(k.abs()));
    let center = if k < 0.0 { outer } else { inner };
    let (to_start, to_end) = (start - center, end - center);
    for step in 1..=SUPERELLIPSE_SEGMENTS {
        let theta = std::f64::consts::FRAC_PI_2 * step as f64 / SUPERELLIPSE_SEGMENTS as f64;
        let x = theta.sin().max(0.0).powf(exponent);
        let y = theta.cos().max(0.0).powf(exponent);
        path.line_to(center + to_end * x + to_start * y);
    }
}

#[derive(Clone, Copy)]
struct SideGeometry {
    outer: [Point; 2],
    inner: [Point; 2],
}

fn side_geometries(rect: PhysicalRect, widths: [f32; 4]) -> [SideGeometry; 4] {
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
        (width * 3.0, width)
    };
    let mut position = origin;
    let limit = origin + length;
    let step = dash + gap;
    if !step.is_finite() || step <= 0.0 || !limit.is_finite() {
        return;
    }
    const MAX_BORDER_DASHES: usize = 4096;
    for _ in 0..MAX_BORDER_DASHES {
        if position >= limit {
            break;
        }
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
    let channel = |c: u8| {
        let v = f32::from(c);
        let mixed = if factor >= 0.0 {
            v + (255.0 - v) * factor
        } else {
            v * (1.0 + factor)
        };
        mixed.round().clamp(0.0, 255.0) as u8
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
                shade(color, -0.35)
            } else {
                shade(color, 0.35)
            };
            sink.fill_path(&band_path(geometry, 0.0, 1.0), tone);
        }
        BorderStyleKind::Groove | BorderStyleKind::Ridge => {
            let groove = style == BorderStyleKind::Groove;
            let outer_dark = if groove { top_or_left } else { !top_or_left };
            let inner_light = outer_dark;
            let outer_color = if outer_dark {
                shade(color, -0.35)
            } else {
                shade(color, 0.35)
            };
            let inner_color = if inner_light {
                shade(color, 0.35)
            } else {
                shade(color, -0.35)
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

fn is_uniform_solid(widths: [f32; 4], spec: &BorderSpec) -> bool {
    let width = widths[0];
    let same_width = widths.iter().all(|&v| (v - width).abs() <= f32::EPSILON);
    let solid = spec.styles.iter().all(|&s| s == BorderStyleKind::Solid);
    let color = spec.colors[0];
    width.is_finite()
        && width > 0.0
        && same_width
        && solid
        && !color.is_transparent()
        && spec.colors.iter().all(|&v| v == color)
}

fn paint_uniform_solid<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    spec: &BorderSpec,
    width: f32,
) {
    let color = spec.colors[0];
    let zero_radii = spec.radii.iter().all(|r| r.is_zero());
    let rectangular = matches!(spec.corner_shape, CornerShape::Round | CornerShape::Square);
    if zero_radii && rectangular {
        let band_w = width.min(bounds.width * 0.5);
        let band_h = width.min(bounds.height * 0.5);
        let inner_h = (bounds.height - 2.0 * band_h).max(0.0);
        let (x, y) = (bounds.x, bounds.y);
        let mut fill = |x: f32, y: f32, w: f32, h: f32| sink.fill_rect(rect(x, y, w, h), color);
        fill(x, y, bounds.width, band_h);
        fill(x, y + bounds.height - band_h, bounds.width, band_h);
        fill(x, y + band_h, band_w, inner_h);
        fill(x + bounds.width - band_w, y + band_h, band_w, inner_h);
        return;
    }
    let outer = build_contour_path_elliptical(bounds, spec.radii, spec.corner_shape);
    let inner = inset_rect(bounds, width);
    if inner.width <= 0.0 || inner.height <= 0.0 {
        return sink.fill_path(&outer, color);
    }
    let inner_radii = spec.radii.map(|r| r.inset(width));
    let hole = build_contour_path_elliptical(inner, inner_radii, spec.corner_shape);
    let mut ring = outer;
    ring.extend(hole.reverse_subpaths().elements().iter().copied());
    sink.fill_path(&ring, color);
}

/// Paint borders, taking the uniform solid fast path when all sides match.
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
    let visible = |side: usize| {
        widths[side] > 0.0
            && spec.styles[side] != BorderStyleKind::None
            && !spec.colors[side].is_transparent()
    };
    if !(0..4).any(visible) {
        return;
    }
    if is_uniform_solid(widths, spec) {
        return paint_uniform_solid(sink, bounds, spec, widths[0]);
    }
    let clip = build_rounded_border_clip(bounds, widths, spec);
    if let Some(clip) = clip.clone() {
        sink.push_clip(clip);
    }
    let geometries = side_geometries(bounds, widths);
    for side in 0..4 {
        let (width, color, style) = (widths[side], spec.colors[side], spec.styles[side]);
        if width <= 0.0 || style == BorderStyleKind::None || color.is_transparent() {
            continue;
        }
        match style {
            BorderStyleKind::Dashed => paint_dashed_side(sink, bounds, side, width, color, false),
            BorderStyleKind::Dotted => paint_dashed_side(sink, bounds, side, width, color, true),
            _ => paint_side_style(sink, geometries[side], side, style, color),
        }
    }
    if clip.is_some() {
        sink.pop_clip();
    }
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
    let dash = if dotted { width } else { width * 3.0 };
    let step = dash + width;
    if !step.is_finite() || step <= 0.0 || !total.is_finite() || total <= 0.0 {
        return path;
    }
    const MAX_OUTLINE_DASHES: usize = 4096;
    for index in 0..MAX_OUTLINE_DASHES {
        let start = index as f64 * f64::from(step);
        if start >= total {
            break;
        }
        let end = (start + f64::from(dash)).min(total);
        append_dash(&mut path, &points, &cumulative, start, end);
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
                widths: PhysicalEdges {
                    top: width,
                    right: width,
                    bottom: width,
                    left: width,
                },
                colors: [color; 4],
                styles: [style; 4],
                radii: outer_radii,
                corner_shape: CornerShape::Round,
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

fn coverage_radii(radii: [f32; 4], shape: CornerShape) -> [f32; 4] {
    let factor = match shape {
        CornerShape::Round => 1.0,
        CornerShape::Bevel => 1.53,
        CornerShape::Scoop => 1.91,
        CornerShape::Notch => 2.16,
        CornerShape::Square => 0.0,
        CornerShape::Superellipse(k) if k >= 1.0 => 1.0 / f64::from(k),
        CornerShape::Superellipse(_) => 1.0,
    };
    radii.map(|r| (non_negative(r) * factor) as f32)
}

fn paint_contour_shadow<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    radii: [f32; 4],
    shape: CornerShape,
    shadow: &BoxShadowParams,
) {
    let offset = offset_rect(bounds, shadow.offset_x, shadow.offset_y);
    let spread = shadow.spread_radius;
    if shadow.inset {
        let hole_rect = inset_rect(offset, spread);
        if hole_rect.width <= 0.0 || hole_rect.height <= 0.0 {
            return;
        }
        let mut ring = build_contour_path(bounds, radii, shape);
        let hole = build_contour_path(hole_rect, radii.map(|r| (r - spread).max(0.0)), shape);
        ring.extend(hole.reverse_subpaths().elements().iter().copied());
        return sink.fill_path(&ring, shadow.color);
    }
    let shadow_rect = inset_rect(offset, -spread);
    if shadow_rect.width <= 0.0 || shadow_rect.height <= 0.0 {
        return;
    }
    let adjusted = radii.map(|r| (r + spread).max(0.0));
    let path = build_contour_path(shadow_rect, adjusted, shape);
    sink.fill_path(&path, shadow.color);
}

/// Paint box shadows bottommost first, preserving CSS list ordering.
pub fn paint_box_shadows<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    radii: [f32; 4],
    shape: CornerShape,
    shadows: &[BoxShadowParams],
) {
    for shadow in shadows.iter().rev() {
        if shadow.color.is_transparent() {
            continue;
        }
        if shadow.blur_radius <= 0.0 && shape != CornerShape::Round {
            paint_contour_shadow(sink, bounds, radii, shape, shadow);
            continue;
        }
        let mut params = *shadow;
        params.rect = bounds;
        params.radii = coverage_radii(radii, shape);
        sink.draw_box_shadow(params);
    }
}

/// Convert elliptical radii to the circular approximation used by shadows.
pub fn shadow_radii(radii: [CornerRadius; 4]) -> [f32; 4] {
    circular_radii(radii)
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::{build_contour_path, paint_borders, paint_box_shadows, paint_outline, rect, BorderSpec, BorderStyleKind, CornerRadius, CornerShape};
    use crate::{BoxShadowParams, ClipShape, PaintPartKind, PaintSink, Rgba8};
    use wave_dom::NodeId; use wave_layout::geometry::{PhysicalEdges, PhysicalRect}; use kurbo::{BezPath, PathEl, Point, Shape};
    #[derive(Default)]
    struct RecordingSink { rects: Vec<(PhysicalRect, Rgba8)>, paths: Vec<(BezPath, Rgba8)>, shadows: Vec<BoxShadowParams>, clips: Vec<ClipShape>, strokes: Vec<(PhysicalRect, f32, Rgba8)>, stroked_paths: Vec<(BezPath, f32, Rgba8)> }
    impl PaintSink for RecordingSink {
        fn push_transform(&mut self, _: [f64; 6]) {} fn pop_transform(&mut self) {}
        fn push_clip(&mut self, c: ClipShape) { self.clips.push(c); } fn pop_clip(&mut self) {}
        fn push_opacity(&mut self, _: f32) {} fn pop_opacity(&mut self) {}
        fn fill_rect(&mut self, r: PhysicalRect, c: Rgba8) { self.rects.push((r, c)); }
        fn fill_path(&mut self, p: &BezPath, c: Rgba8) { self.paths.push((p.clone(), c)); }
        fn draw_box_shadow(&mut self, s: BoxShadowParams) { self.shadows.push(s); }
        fn stroke_rect(&mut self, r: PhysicalRect, w: f32, c: Rgba8) { self.strokes.push((r, w, c)); }
        fn stroke_path(&mut self, p: &BezPath, w: f32, c: Rgba8) { self.stroked_paths.push((p.clone(), w, c)); }
        fn begin_part(&mut self, _: NodeId, _: PaintPartKind) {} fn end_part(&mut self) {}
    }
    fn spec(width: f32, style: BorderStyleKind, color: Rgba8) -> BorderSpec {
        BorderSpec { widths: PhysicalEdges { top: width, right: width, bottom: width, left: width }, colors: [color; 4], styles: [style; 4], radii: [CornerRadius::ZERO; 4], corner_shape: CornerShape::Round }
    }
    fn borders(spec: &BorderSpec) -> RecordingSink {
        let mut sink = RecordingSink::default();
        paint_borders(&mut sink, rect(0.0, 0.0, 100.0, 50.0), spec);
        sink
    }
    fn moves(p: &BezPath) -> usize { p.elements().iter().filter(|el| matches!(el, PathEl::MoveTo(_))).count() }
    fn assert_close(a: f32, e: f32) { assert!((a - e).abs() < 1e-3, "expected {e}, got {a}"); }
    fn shadow(color: Rgba8, blur: f32, spread: f32, inset: bool) -> BoxShadowParams {
        BoxShadowParams { rect: rect(0.0, 0.0, 100.0, 50.0), radii: [10.0; 4], radii_xy: None, offset_x: 2.0, offset_y: 3.0, blur_radius: blur, spread_radius: spread, color, inset }
    }
    fn shadows(shape: CornerShape, list: &[BoxShadowParams]) -> RecordingSink {
        let mut sink = RecordingSink::default();
        paint_box_shadows(&mut sink, rect(0.0, 0.0, 100.0, 50.0), [10.0; 4], shape, list);
        sink
    }
    #[test]
    fn corner_radii_clamp_proportionally() {
        let path = build_contour_path(rect(0.0, 0.0, 100.0, 100.0), [80.0, 80.0, 0.0, 0.0], CornerShape::Round);
        assert_eq!(path.elements()[0], PathEl::MoveTo(Point::new(0.0, 50.0)));
        assert!(matches!(path.elements()[1], PathEl::CurveTo(_, _, end) if (end - Point::new(50.0, 0.0)).hypot() < 1e-4));
    }
    #[test]
    fn elliptical_radii_clamp_independently() {
        let path = super::build_contour_path_elliptical(rect(0.0, 0.0, 50.0, 25.0), [CornerRadius::new(80.0, 40.0), CornerRadius::ZERO, CornerRadius::ZERO, CornerRadius::ZERO], CornerShape::Round);
        assert_eq!(path.elements()[0], PathEl::MoveTo(Point::new(0.0, 25.0)));
        assert!(matches!(path.elements()[1], PathEl::CurveTo(_, _, end) if (end - Point::new(50.0, 0.0)).hypot() < 1e-4));
    }
    #[test]
    fn contour_paths_are_closed_for_every_shape() {
        for shape in [CornerShape::Round, CornerShape::Bevel, CornerShape::Notch, CornerShape::Scoop, CornerShape::Square, CornerShape::Superellipse(2.0)] {
            let path = build_contour_path(rect(5.0, 7.0, 100.0, 80.0), [20.0, 10.0, 15.0, 5.0], shape);
            assert!(matches!(path.elements().first(), Some(PathEl::MoveTo(_))), "{shape:?}");
            assert_eq!(path.elements().last(), Some(&PathEl::ClosePath), "{shape:?}");
            assert!(path.segments().count() >= 4, "{shape:?}");
        }
    }
    #[test]
    fn uniform_solid_border_uses_edge_rects_or_one_ring_path() {
        let black = Rgba8::BLACK;
        let sink = borders(&spec(4.0, BorderStyleKind::Solid, black));
        assert_eq!(sink.rects.len(), 4); assert!(sink.paths.is_empty() && sink.rects.iter().all(|(_, c)| *c == black));
        let mut rounded = spec(4.0, BorderStyleKind::Solid, black); rounded.radii = [CornerRadius::circular(10.0); 4];
        let sink = borders(&rounded); assert_eq!(sink.paths.len(), 1); assert_eq!(moves(&sink.paths[0].0), 2);
    }
    #[test]
    fn multi_color_border_emits_mitered_trapezoids_and_clips_when_rounded() {
        let mut border = spec(5.0, BorderStyleKind::Solid, Rgba8::BLACK);
        border.colors = [Rgba8::new(255, 0, 0, 255), Rgba8::new(0, 255, 0, 255), Rgba8::new(0, 0, 255, 255), Rgba8::new(255, 255, 0, 255)];
        let sink = borders(&border);
        assert_eq!(sink.paths.len(), 4); assert!(sink.rects.is_empty());
        assert_eq!(sink.paths[0].1, border.colors[0]); assert_eq!(sink.paths[3].1, border.colors[3]);
        border.radii = [CornerRadius::circular(8.0); 4];
        let rounded = borders(&border);
        assert_eq!(rounded.clips.len(), 1);
        match &rounded.clips[0] {
            ClipShape::Path(path) => assert_eq!(moves(path), 2, "outer and inner rounded contours"),
            other => panic!("expected rounded ring path clip, got {other:?}"),
        }
    }
    #[test]
    fn double_dashed_dotted_and_zero_width_borders() {
        let color = Rgba8::BLACK;
        let mut double = spec(9.0, BorderStyleKind::Double, color); double.colors[1] = Rgba8::WHITE;
        assert_eq!(borders(&double).paths.len(), 8);
        let mut rounded_double = spec(9.0, BorderStyleKind::Double, color);
        rounded_double.radii = [CornerRadius::circular(12.0); 4];
        let sink = borders(&rounded_double);
        assert!(matches!(&sink.clips[0], ClipShape::Path(p) if moves(p) == 2));
        let mut dashed = spec(4.0, BorderStyleKind::Dashed, color); dashed.styles[1] = BorderStyleKind::Dotted;
        let sink = borders(&dashed); assert!(sink.rects.len() > 4 && sink.paths.is_empty());
        let mut rounded_dashed = spec(4.0, BorderStyleKind::Dashed, color);
        rounded_dashed.radii = [CornerRadius::circular(10.0); 4];
        let sink = borders(&rounded_dashed);
        assert!(sink.rects.len() > 4);
        assert!(matches!(&sink.clips[0], ClipShape::Path(p) if moves(p) == 2));
        assert!(borders(&spec(0.0, BorderStyleKind::Solid, color)).rects.is_empty());
        assert!(borders(&spec(4.0, BorderStyleKind::Solid, Rgba8::TRANSPARENT)).rects.is_empty());
    }
    #[test]
    fn groove_ridge_emit_two_bands_and_inset_outset_one_shade_per_side() {
        let base = Rgba8::new(120, 120, 120, 255);
        for style in [BorderStyleKind::Groove, BorderStyleKind::Ridge] {
            let sink = borders(&spec(8.0, style, base));
            assert_eq!(sink.paths.len(), 8, "{style:?}");
            assert_ne!(sink.paths[0].1, sink.paths[1].1, "{style:?}");
            assert_ne!(sink.paths[0].1, sink.paths[2].1, "{style:?}");
        }
        for style in [BorderStyleKind::Inset, BorderStyleKind::Outset] {
            let sink = borders(&spec(8.0, style, base));
            assert_eq!(sink.paths.len(), 4, "{style:?}");
            assert_eq!(sink.paths[0].1, sink.paths[3].1, "top and left share a shade for {style:?}");
            assert_eq!(sink.paths[1].1, sink.paths[2].1, "right and bottom share a shade for {style:?}");
            assert_ne!(sink.paths[0].1, sink.paths[1].1, "{style:?}");
            let top_lighter = sink.paths[0].1.0[0] > base.0[0];
            assert_eq!(top_lighter, style == BorderStyleKind::Outset, "{style:?}");
        }
    }
    #[test]
    fn outline_paints_outside_border_box() {
        let mut sink = RecordingSink::default();
        paint_outline(&mut sink, rect(10.0, 10.0, 40.0, 20.0), [CornerRadius::ZERO; 4], 2.0, 3.0, BorderStyleKind::Solid, Rgba8::BLACK);
        assert_eq!(sink.paths.len(), 1);
        let bounds = sink.paths[0].0.bounding_box();
        assert!((bounds.x0 - 5.0).abs() < 1e-4 && (bounds.x1 - 55.0).abs() < 1e-4);
        let rounded = [CornerRadius::circular(6.0); 4];
        let mut sink = RecordingSink::default();
        paint_outline(&mut sink, rect(10.0, 10.0, 40.0, 20.0), rounded, 2.0, 3.0, BorderStyleKind::Solid, Rgba8::BLACK);
        assert_eq!(sink.paths.len(), 1);
        assert_eq!(moves(&sink.paths[0].0), 2);
    }

    #[test]
    fn dashed_and_dotted_outlines_follow_rounded_contour() {
        for style in [BorderStyleKind::Dashed, BorderStyleKind::Dotted] {
            let mut sink = RecordingSink::default();
            paint_outline(&mut sink, rect(10.0, 10.0, 40.0, 20.0), [CornerRadius::circular(8.0); 4], 2.0, 1.0, style, Rgba8::BLACK);
            assert_eq!(sink.stroked_paths.len(), 1, "{style:?}");
            let (path, width, color) = &sink.stroked_paths[0];
            assert_close(*width, 2.0); assert_eq!(*color, Rgba8::BLACK);
            assert!(moves(path) > 1, "dashes are separate subpaths");
            let bounds = path.bounding_box();
            assert!((bounds.x0 - 8.0).abs() < 0.5 && (bounds.x1 - 52.0).abs() < 0.5, "{style:?}: {bounds:?}");
        }
    }

    #[test]
    fn double_and_3d_outlines_respect_rounded_border_radius() {
        for style in [BorderStyleKind::Double, BorderStyleKind::Groove, BorderStyleKind::Ridge, BorderStyleKind::Inset, BorderStyleKind::Outset] {
            let mut sink = RecordingSink::default();
            paint_outline(&mut sink, rect(10.0, 10.0, 40.0, 20.0), [CornerRadius::circular(6.0); 4], 6.0, 1.0, style, Rgba8::new(120, 120, 120, 255));
            assert_eq!(sink.clips.len(), 1, "{style:?} clips to rounded ring");
            assert!(matches!(&sink.clips[0], ClipShape::Path(p) if moves(p) == 2), "{style:?}");
            assert!(sink.paths.len() >= 4, "{style:?} paints beveled bands");
        }
    }
    #[test]
    fn box_shadows_paint_in_reverse_order_with_spread_and_inset() {
        let top = shadow(Rgba8::new(255, 0, 0, 255), 4.0, 0.0, false);
        let bottom = shadow(Rgba8::new(0, 0, 255, 255), 0.0, 5.0, false);
        let sink = shadows(CornerShape::Bevel, &[top, bottom]);
        assert_eq!(sink.paths.len(), 1); assert_eq!(sink.paths[0].1, bottom.color);
        let bounds = sink.paths[0].0.bounding_box();
        assert!((bounds.x0 + 3.0).abs() < 1e-4 && (bounds.y0 + 2.0).abs() < 1e-4);
        assert!((bounds.x1 - 107.0).abs() < 1e-4 && (bounds.y1 - 58.0).abs() < 1e-4);
        assert_eq!(sink.shadows.len(), 1); assert_eq!(sink.shadows[0].color, top.color); assert!(sink.shadows[0].radii[0] > 10.0);
        let inset = shadow(Rgba8::new(0, 255, 0, 255), 0.0, 4.0, true);
        let sink = shadows(CornerShape::Bevel, &[inset]);
        assert_eq!(sink.paths.len(), 1); assert_eq!(moves(&sink.paths[0].0), 2);
        let rounded = shadow(Rgba8::new(0, 255, 0, 255), 0.0, 4.0, true);
        let sink = shadows(CornerShape::Round, &[rounded]);
        assert_eq!(sink.shadows.len(), 1); assert!(sink.shadows[0].inset);
    }
}
