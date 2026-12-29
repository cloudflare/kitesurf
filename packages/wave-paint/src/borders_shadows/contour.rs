// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rounded and corner-shaped contour path geometry.

use super::{non_negative, CornerRadius, CornerShape};
use kurbo::{BezPath, Point, Vec2};
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};

const CIRCLE_KAPPA: f64 = 0.552_284_75;
const CORNER_TOLERANCE: f64 = 0.1;
const CORNER_SEGMENTS: usize = 8;
const CORNER_MAX_DEPTH: u32 = 12;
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

pub(super) fn has_corner_shape(shapes: [CornerShape; 4]) -> bool {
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
    let radii = clamp_radii_elliptical(width, height, radii);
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
    let xs = [x0, x1, x1, x0];
    let ys = [y0, y0, y1, y1];
    let start_insets = [
        f64::from(insets.left),
        f64::from(insets.top),
        f64::from(insets.right),
        f64::from(insets.bottom),
    ];
    let end_insets = [
        f64::from(insets.top),
        f64::from(insets.right),
        f64::from(insets.bottom),
        f64::from(insets.left),
    ];
    let signs_x = [1.0, -1.0, -1.0, 1.0];
    let signs_y = [1.0, 1.0, -1.0, -1.0];
    let corners: [_; 4] = std::array::from_fn(|i| {
        let radius = radii[i];
        let horizontal = Vec2::new(f64::from(radius.rx) * signs_x[i], 0.0);
        let vertical = Vec2::new(0.0, f64::from(radius.ry) * signs_y[i]);
        let (towards_start, towards_end) = if i % 2 == 0 {
            (vertical, horizontal)
        } else {
            (horizontal, vertical)
        };
        ContourCorner {
            towards_start,
            towards_end,
            k: corner_k(shapes[i]),
            start_inset: start_insets[i],
            end_inset: end_insets[i],
            sharp: Point::new(xs[i], ys[i]),
            coverage: coverage(radius),
        }
    });
    let target = [x0, y0, x1, y1];
    let mut runs: Vec<Vec<Point>> = Vec::with_capacity(4);
    for corner in &corners {
        let mut points = Vec::new();
        corner.push_points(&mut points);
        runs.push(clip_corner_to_rect(target, &points));
    }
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
            push_point(points, self.sharp);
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
            push_point(points, self.sharp);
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
        push_point(points, miter_start);
        if let Some(point) = self_intersection {
            push_point(points, point);
        } else if k == f64::NEG_INFINITY {
            push_point(points, adjusted_center);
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
        push_point(points, miter_end);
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

fn push_point(points: &mut Vec<Point>, point: Point) {
    points.push(point);
}

fn flatten_contour_curve(
    curve: &dyn Fn(f64) -> Point,
    from: f64,
    to: f64,
    points: &mut Vec<Point>,
) {
    fn subdivide(
        curve: &dyn Fn(f64) -> Point,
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
            push_point(points, p1);
        }
    }
    let mut previous = (from, curve(from));
    push_point(points, previous.1);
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
        // At most four edges cross, so insertion sort avoids a sort monomorph.
        for index in 1..crossings.len() {
            let mut at = index;
            while at > 0 && crossings[at - 1].total_cmp(&crossings[at]).is_gt() {
                crossings.swap(at - 1, at);
                at -= 1;
            }
        }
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

pub(super) fn clamp_radii_elliptical(
    width: f64,
    height: f64,
    radii: [CornerRadius; 4],
) -> [CornerRadius; 4] {
    let mut out: [CornerRadius; 4] = radii.map(|r| {
        let rx = non_negative(r.rx);
        let ry = non_negative(r.ry);
        if rx <= 0.0 || ry <= 0.0 {
            CornerRadius::ZERO
        } else {
            CornerRadius::new(rx as f32, ry as f32)
        }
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
