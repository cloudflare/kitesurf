// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS border geometry, outlines, and box-shadow painting.

use crate::{BoxShadowParams, ClipShape, PaintSink, Rgba8};
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};
use kurbo::{BezPath, Point, Vec2};

const CIRCLE_KAPPA: f64 = 0.552_284_75;
const CORNER_TOLERANCE: f64 = 0.1;
const CORNER_SEGMENTS: usize = 8;
const CORNER_MAX_DEPTH: u32 = 12;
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
    pub corner_shapes: [CornerShape; 4],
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
    if corner_k(shape) == 1.0 {
        build_round_contour_into(rect, radii, path);
        return;
    }
    let mut shaped = BezPath::new();
    build_shaped_contour_into(
        rect,
        radii,
        [shape; 4],
        PhysicalEdges::default(),
        &mut shaped,
    );
    path.truncate(0);
    path.extend(shaped.elements().iter().copied());
}

/// Build a closed clockwise contour with per-corner shapes.
pub fn build_contour_path_elliptical_shapes(
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    shapes: [CornerShape; 4],
) -> BezPath {
    if shapes.iter().all(|shape| corner_k(*shape) == 1.0) {
        return build_contour_path_elliptical(rect, radii, CornerShape::Round);
    }
    let mut path = BezPath::new();
    build_shaped_contour_into(rect, radii, shapes, PhysicalEdges::default(), &mut path);
    path
}

/// Build the shaped contour of `rect` moved in by `insets` (negative grows it).
pub fn build_shaped_contour(
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    shapes: [CornerShape; 4],
    insets: PhysicalEdges,
) -> BezPath {
    let mut path = BezPath::new();
    build_shaped_contour_into(rect, radii, shapes, insets, &mut path);
    path
}

fn build_round_contour_into(rect: PhysicalRect, radii: [CornerRadius; 4], path: &mut BezPath) {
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
    let rx = r.map(|c| f64::from(c.rx));
    let ry = r.map(|c| f64::from(c.ry));
    let sx = [x0, x1 - rx[1], x1, x0 + rx[3]];
    let sy = [y0 + ry[0], y0, y1 - ry[2], y1];
    let ex = [x0 + rx[0], x1, x1 - rx[2], x0];
    let ey = [y0, y0 + ry[1], y1, y1 - ry[3]];
    let outer = [
        Point::new(x0, y0),
        Point::new(x1, y0),
        Point::new(x1, y1),
        Point::new(x0, y1),
    ];
    path.move_to(Point::new(sx[0], sy[0]));
    for i in 0..4 {
        let (start, end) = (Point::new(sx[i], sy[i]), Point::new(ex[i], ey[i]));
        append_round(path, outer[i], start, end);
        let next = (i + 1) % 4;
        path.line_to(Point::new(sx[next], sy[next]));
    }
    path.close_path();
}

fn corner_k(shape: CornerShape) -> f64 {
    let k = shape.parameter();
    if k.is_nan() {
        1.0
    } else {
        f64::from(k)
    }
}

fn has_corner_shape(shapes: [CornerShape; 4]) -> bool {
    shapes.iter().any(|shape| corner_k(*shape) != 1.0)
}

struct ContourCorner {
    towards_start: Vec2,
    towards_end: Vec2,
    k: f64,
    start_inset: f64,
    end_inset: f64,
    sharp: Point,
    coverage: f64,
}

fn build_shaped_contour_into(
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    shapes: [CornerShape; 4],
    insets: PhysicalEdges,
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
    let (width, height) = (f64::from(rect.width), f64::from(rect.height));
    let (x0, y0) = (
        f64::from(rect.x) + f64::from(insets.left),
        f64::from(rect.y) + f64::from(insets.top),
    );
    let (x1, y1) = (
        f64::from(rect.x) + width - f64::from(insets.right),
        f64::from(rect.y) + height - f64::from(insets.bottom),
    );
    if x0 > x1 || y0 > y1 {
        return;
    }
    let coverage = |radius: CornerRadius| {
        2.0 * (f64::from(radius.rx) / width).min(f64::from(radius.ry) / height)
    };
    let [tl, tr, br, bl] = radii;
    let [k_tl, k_tr, k_br, k_bl] = shapes.map(corner_k);
    let corners = [
        ContourCorner {
            towards_start: Vec2::new(0.0, f64::from(tl.ry)),
            towards_end: Vec2::new(f64::from(tl.rx), 0.0),
            k: k_tl,
            start_inset: f64::from(insets.left),
            end_inset: f64::from(insets.top),
            sharp: Point::new(x0, y0),
            coverage: coverage(tl),
        },
        ContourCorner {
            towards_start: Vec2::new(-f64::from(tr.rx), 0.0),
            towards_end: Vec2::new(0.0, f64::from(tr.ry)),
            k: k_tr,
            start_inset: f64::from(insets.top),
            end_inset: f64::from(insets.right),
            sharp: Point::new(x1, y0),
            coverage: coverage(tr),
        },
        ContourCorner {
            towards_start: Vec2::new(0.0, -f64::from(br.ry)),
            towards_end: Vec2::new(-f64::from(br.rx), 0.0),
            k: k_br,
            start_inset: f64::from(insets.right),
            end_inset: f64::from(insets.bottom),
            sharp: Point::new(x1, y1),
            coverage: coverage(br),
        },
        ContourCorner {
            towards_start: Vec2::new(f64::from(bl.rx), 0.0),
            towards_end: Vec2::new(0.0, -f64::from(bl.ry)),
            k: k_bl,
            start_inset: f64::from(insets.bottom),
            end_inset: f64::from(insets.left),
            sharp: Point::new(x0, y1),
            coverage: coverage(bl),
        },
    ];
    let target = [x0, y0, x1, y1];
    let mut runs: Vec<Vec<Point>> = corners
        .iter()
        .map(|corner| {
            let mut points = Vec::new();
            corner.push_points(&mut points);
            clip_corner_to_rect(target, &points)
        })
        .collect();
    let along = [
        Vec2::new(1.0, 0.0),
        Vec2::new(0.0, 1.0),
        Vec2::new(-1.0, 0.0),
        Vec2::new(0.0, -1.0),
    ];
    for (i, direction) in along.into_iter().enumerate() {
        let (first, second) = if i < 3 {
            let (head, tail) = runs.split_at_mut(i + 1);
            (&mut head[i], &mut tail[0])
        } else {
            let (head, tail) = runs.split_at_mut(3);
            (&mut tail[0], &mut head[0])
        };
        trim_corner_overlap(first, second, direction);
    }
    let mut points = runs.into_iter().flatten();
    if let Some(first) = points.next() {
        path.move_to(first);
        for point in points {
            path.line_to(point);
        }
        path.close_path();
    }
}

impl ContourCorner {
    fn push_points(&self, points: &mut Vec<Point>) {
        let start_radius = self.towards_end.hypot();
        let end_radius = self.towards_start.hypot();
        if start_radius == 0.0 || end_radius == 0.0 || self.k == f64::INFINITY {
            points.push(self.sharp);
            return;
        }
        let v3 = self.towards_start / end_radius;
        let v2 = self.towards_end / start_radius;
        let k = self.k;
        let start_inset = adjusted_corner_inset(self.coverage, start_radius, self.start_inset);
        let end_inset = adjusted_corner_inset(self.coverage, end_radius, self.end_inset);
        let original_outer = self.sharp - v3 * end_inset - v2 * start_inset;
        let original_start = original_outer + v3 * end_radius;
        let original_end = original_outer + v2 * start_radius;
        let control_x = (normalized_half_corner(k) / (std::f64::consts::SQRT_2 - 1.0)
            - std::f64::consts::FRAC_1_SQRT_2)
            .clamp(0.0, 1.0);
        let inset_diff = (end_inset - start_inset).clamp(-start_radius, end_radius);
        if k <= 0.0 && (inset_diff == -start_radius || inset_diff == end_radius) {
            points.push(self.sharp);
            return;
        }
        let (mut start_control_x, mut end_control_x) = (control_x, control_x);
        if inset_diff != 0.0 {
            let delta = (start_radius.powi(2) + end_radius.powi(2) - inset_diff.powi(2)).sqrt();
            let normal_x = end_radius * inset_diff + start_radius * delta;
            let normal_y = -start_radius * inset_diff + end_radius * delta;
            let bevel_x =
                start_radius * normal_y / (start_radius * normal_y + end_radius * normal_x);
            start_control_x = if k < 0.0 {
                bevel_x * (2.0 * control_x)
            } else {
                1.0 - (1.0 - bevel_x) * (2.0 * (1.0 - control_x))
            };
            end_control_x = 2.0 * control_x - start_control_x;
        }
        let unmapped_start = normalize_vec(Vec2::new(
            (1.0 - start_control_x) * start_radius,
            start_control_x * end_radius,
        ));
        let unmapped_end = normalize_vec(Vec2::new(
            end_control_x * start_radius,
            (1.0 - end_control_x) * end_radius,
        ));
        let start_normal = v3 * unmapped_start.x + v2 * unmapped_start.y;
        let end_normal = v3 * unmapped_end.x + v2 * unmapped_end.y;
        let mut adjusted_start = original_start + start_normal * start_inset;
        let mut adjusted_end = original_end + end_normal * end_inset;
        let start_tangent = -perpendicular(start_normal);
        let end_tangent = perpendicular(end_normal);
        let (mut miter_start, mut miter_end) = (adjusted_start, adjusted_end);
        if start_inset < 0.0 {
            miter_start = line_intersection(
                (adjusted_start, adjusted_start + start_tangent),
                (self.sharp + v3, self.sharp),
            )
            .unwrap_or(adjusted_start);
            if k >= 0.0 {
                adjusted_start = miter_start;
            }
        }
        if end_inset < 0.0 {
            miter_end = line_intersection(
                (adjusted_end, adjusted_end + end_tangent),
                (self.sharp + v2, self.sharp),
            )
            .unwrap_or(adjusted_end);
            if k >= 0.0 {
                adjusted_end = miter_end;
            }
        }
        let height = (adjusted_end - adjusted_start).dot(v2);
        let adjusted_outer = adjusted_end - v2 * height;
        let adjusted_center = adjusted_start + v2 * height;
        let map = |center: Point, x: f64, y: f64| {
            center + (adjusted_end - center) * x + (adjusted_start - center) * y
        };
        let self_intersection = (k < 0.0
            && start_inset < 0.0
            && end_inset < 0.0
            && (-end_inset >= start_radius || -start_inset >= end_radius))
            .then(|| {
                segment_line_intersection((miter_start, adjusted_start), (miter_end, adjusted_end))
            })
            .flatten();
        points.push(miter_start);
        if let Some(point) = self_intersection {
            points.push(point);
        } else if k == f64::NEG_INFINITY {
            points.push(adjusted_center);
        } else if k > 0.0 || k <= -1.0 {
            let exponent = 2.0 / 2f64.powf(k.abs());
            let center = if k < 0.0 {
                adjusted_outer
            } else {
                adjusted_center
            };
            let at = |theta: f64| {
                let (sin, cos) = theta.sin_cos();
                map(center, sin.abs().powf(exponent), cos.abs().powf(exponent))
            };
            flatten_contour_curve(&at, 0.0, std::f64::consts::FRAC_PI_2, points);
        } else if k < 0.0 {
            let center = line_intersection(
                (adjusted_start, adjusted_start + start_tangent),
                (adjusted_end, adjusted_end + end_tangent),
            )
            .unwrap_or(adjusted_start);
            let at = |theta: f64| {
                let (sin, cos) = theta.sin_cos();
                map(center, 1.0 - cos.abs(), 1.0 - sin.abs())
            };
            flatten_contour_curve(&at, 0.0, std::f64::consts::FRAC_PI_2, points);
        }
        points.push(miter_end);
    }
}

fn adjusted_corner_inset(coverage: f64, radius: f64, inset: f64) -> f64 {
    let outset = -inset;
    if radius > outset || coverage > 1.0 {
        return inset;
    }
    let ratio = radius / outset;
    -outset * (1.0 - (1.0 - ratio).powi(3) * (1.0 - coverage.powi(3)))
}

fn normalized_half_corner(k: f64) -> f64 {
    let convex = 0.5f64.powf(1.0 / 2f64.powf(k.abs()));
    if k < 0.0 {
        1.0 - convex
    } else {
        convex
    }
}

fn flatten_contour_curve(
    curve: &impl Fn(f64) -> Point,
    from: f64,
    to: f64,
    points: &mut Vec<Point>,
) {
    fn subdivide(
        curve: &impl Fn(f64) -> Point,
        (t0, p0): (f64, Point),
        (t1, p1): (f64, Point),
        depth: u32,
        points: &mut Vec<Point>,
    ) {
        let tm = (t0 + t1) / 2.0;
        let pm = curve(tm);
        if depth < CORNER_MAX_DEPTH && pm.distance(p0.midpoint(p1)) > CORNER_TOLERANCE {
            subdivide(curve, (t0, p0), (tm, pm), depth + 1, points);
            subdivide(curve, (tm, pm), (t1, p1), depth + 1, points);
        } else {
            points.push(p1);
        }
    }
    let mut previous = (from, curve(from));
    points.push(previous.1);
    for i in 1..=CORNER_SEGMENTS {
        let t = from + (to - from) * i as f64 / CORNER_SEGMENTS as f64;
        let next = (t, curve(t));
        subdivide(curve, previous, next, 0, points);
        previous = next;
    }
}

fn segment_line_intersection((a0, a1): (Point, Point), (b0, b1): (Point, Point)) -> Option<Point> {
    let (a, b) = (a1 - a0, b1 - b0);
    let denom = a.cross(b);
    if denom.abs() < 1e-6 {
        return None;
    }
    let a_scale = (b0 - a0).cross(b) / denom;
    if (0.0..=1.0).contains(&a_scale) {
        return Some(a0 + a * a_scale);
    }
    let b_scale = (b0 - a0).cross(a) / denom;
    (0.0..=1.0).contains(&b_scale).then(|| b0 + b * b_scale)
}

fn normalize_vec(v: Vec2) -> Vec2 {
    let length = v.hypot();
    if length == 0.0 {
        v
    } else {
        v / length
    }
}

fn perpendicular(v: Vec2) -> Vec2 {
    Vec2::new(-v.y, v.x)
}

fn line_intersection((a0, a1): (Point, Point), (b0, b1): (Point, Point)) -> Option<Point> {
    let (a, b) = (a1 - a0, b1 - b0);
    let denom = a.cross(b);
    if denom.abs() < 1e-6 {
        return None;
    }
    let scale = (b0 - a0).cross(b) / denom;
    Some(a0 + a * scale)
}

fn clip_corner_to_rect(target: [f64; 4], points: &[Point]) -> Vec<Point> {
    let clamp = |p: Point| {
        Point::new(
            p.x.clamp(target[0], target[2]),
            p.y.clamp(target[1], target[3]),
        )
    };
    let mut clipped = Vec::with_capacity(points.len());
    for (i, &p) in points.iter().enumerate() {
        clipped.push(clamp(p));
        let Some(&q) = points.get(i + 1) else {
            break;
        };
        let d = q - p;
        let mut crossings: Vec<f64> = [
            (p.x, d.x, target[0]),
            (p.x, d.x, target[2]),
            (p.y, d.y, target[1]),
            (p.y, d.y, target[3]),
        ]
        .into_iter()
        .filter(|&(_, delta, _)| delta != 0.0)
        .map(|(from, delta, edge)| (edge - from) / delta)
        .filter(|t| *t > 0.0 && *t < 1.0)
        .collect();
        crossings.sort_by(f64::total_cmp);
        clipped.extend(crossings.into_iter().map(|t| clamp(p + d * t)));
    }
    clipped
}

fn trim_corner_overlap(first: &mut Vec<Point>, second: &mut Vec<Point>, direction: Vec2) {
    let (Some(&end), Some(&start)) = (first.last(), second.first()) else {
        return;
    };
    if (end - start).dot(direction) <= 0.0 {
        return;
    }
    for i in (1..first.len()).rev() {
        for j in 1..second.len() {
            if let Some(point) =
                segment_intersection((first[i - 1], first[i]), (second[j - 1], second[j]))
            {
                first.truncate(i);
                first.push(point);
                second.drain(..j);
                second.insert(0, point);
                return;
            }
        }
    }
}

fn segment_intersection((a0, a1): (Point, Point), (b0, b1): (Point, Point)) -> Option<Point> {
    let (a, b) = (a1 - a0, b1 - b0);
    let denom = a.cross(b);
    if denom.abs() < 1e-12 {
        return None;
    }
    let t = (b0 - a0).cross(b) / denom;
    let u = (b0 - a0).cross(a) / denom;
    ((0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u)).then(|| a0 + a * t)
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

fn append_round(path: &mut BezPath, outer: Point, start: Point, end: Point) {
    if (start - outer).hypot() <= f64::EPSILON {
        path.line_to(end);
        return;
    }
    let c1 = start + (outer - start) * CIRCLE_KAPPA;
    let c2 = end + (outer - end) * CIRCLE_KAPPA;
    path.curve_to(c1, c2, end);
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
    if zero_radii {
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
    if has_corner_shape(spec.corner_shapes) {
        let outer = build_shaped_contour(
            bounds,
            spec.radii,
            spec.corner_shapes,
            PhysicalEdges::default(),
        );
        let insets = PhysicalEdges {
            top: width,
            right: width,
            bottom: width,
            left: width,
        };
        let hole = build_shaped_contour(bounds, spec.radii, spec.corner_shapes, insets);
        if hole.elements().is_empty() {
            return sink.fill_path(&outer, color);
        }
        let mut ring = outer;
        ring.extend(hole.reverse_subpaths().elements().iter().copied());
        return sink.fill_path(&ring, color);
    }
    let outer = build_contour_path_elliptical(bounds, spec.radii, CornerShape::Round);
    let inner = inset_rect(bounds, width);
    if inner.width <= 0.0 || inner.height <= 0.0 {
        return sink.fill_path(&outer, color);
    }
    let inner_radii = spec.radii.map(|r| r.inset(width));
    let hole = build_contour_path_elliptical(inner, inner_radii, CornerShape::Round);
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
        let insets = PhysicalEdges {
            top: spread,
            right: spread,
            bottom: spread,
            left: spread,
        };
        let hole = build_shaped_contour(offset, radii_c, shapes, insets);
        ring.extend(hole.reverse_subpaths().elements().iter().copied());
        return sink.fill_path(&ring, shadow.color);
    }
    let shadow_rect = inset_rect(offset, -spread);
    if shadow_rect.width <= 0.0 || shadow_rect.height <= 0.0 {
        return;
    }
    let insets = PhysicalEdges {
        top: -spread,
        right: -spread,
        bottom: -spread,
        left: -spread,
    };
    let mut path = build_shaped_contour(bounds, radii_c, shapes, insets);
    path.apply_affine(kurbo::Affine::translate((
        f64::from(shadow.offset_x),
        f64::from(shadow.offset_y),
    )));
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
            paint_contour_shadow(sink, bounds, radii, [shape; 4], shadow);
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
        BorderSpec { widths: PhysicalEdges { top: width, right: width, bottom: width, left: width }, colors: [color; 4], styles: [style; 4], radii: [CornerRadius::ZERO; 4], corner_shapes: [CornerShape::Round; 4] }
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
