// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS border geometry, outlines, and box-shadow painting.

use crate::style_extract::{current_color, resolve_color, resolve_element_node};
use crate::{BoxShadowParams, ClipShape, PaintSink, Rgba8};
use kurbo::{BezPath, Point, Vec2};
use style::color::AbsoluteColor;
use style::properties::ComputedValues;
use style::values::computed::{
    BorderCollapse, BorderSideWidth, BorderStyle, Color, DirectionProperty, Display, EmptyCells,
    Visibility, WhiteSpaceCollapse,
};
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect};
use wave_layout::query::RunText;
use wave_layout::sort::stable_by;
use wave_layout::view::{LayoutView, Piece, Rounded, ViewItem};

const CIRCLE_KAPPA: f64 = 0.552_284_75;
const CORNER_TOLERANCE: f64 = 0.1;
const CORNER_SEGMENTS: usize = 8;
const CORNER_MAX_DEPTH: u32 = 12;
const MAX_CONTOUR_POINTS: usize = 4096;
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

    pub fn expand(self, amount: f32) -> Self {
        if self.is_zero() {
            return self;
        }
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
    work_budget: &mut Option<u64>,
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
        let outer = build_shaped_contour_with_budget(
            bounds,
            spec.radii,
            spec.corner_shapes,
            PhysicalEdges::default(),
            work_budget,
        );
        if inner_empty {
            return Some(ClipShape::Path(outer));
        }
        let inner = build_shaped_contour_with_budget(
            bounds,
            spec.radii,
            spec.corner_shapes,
            edge_insets(widths),
            work_budget,
        );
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
    let mut work_budget = None;
    build_shaped_contour_into_metered(rect, radii, shapes, insets, path, &mut work_budget);
}

fn build_shaped_contour_with_budget(
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    shapes: [CornerShape; 4],
    insets: PhysicalEdges,
    work_budget: &mut Option<u64>,
) -> BezPath {
    let mut path = BezPath::new();
    build_shaped_contour_into_metered(rect, radii, shapes, insets, &mut path, work_budget);
    path
}

fn build_shaped_contour_into_metered(
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    shapes: [CornerShape; 4],
    insets: PhysicalEdges,
    path: &mut BezPath,
    work_budget: &mut Option<u64>,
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
    let max_points = match work_budget {
        Some(left) => (*left).min(MAX_CONTOUR_POINTS as u64) as usize,
        None => MAX_CONTOUR_POINTS,
    };
    if max_points == 0 {
        return;
    }
    let target = [x0, y0, x1, y1];
    let mut points_left = max_points;
    let mut generated = 0usize;
    let mut runs: Vec<Vec<Point>> = Vec::with_capacity(4);
    for corner in &corners {
        let mut points = Vec::new();
        corner.push_points(&mut points, &mut points_left);
        generated += points.len();
        runs.push(clip_corner_to_rect(target, &points));
    }
    if let Some(left) = work_budget.as_mut() {
        *left = left.saturating_sub(generated as u64);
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
        let mut emitted = 1usize;
        for point in points {
            if emitted >= MAX_CONTOUR_POINTS {
                break;
            }
            path.line_to(point);
            emitted += 1;
        }
        path.close_path();
    }
}

impl ContourCorner {
    fn push_points(&self, points: &mut Vec<Point>, points_left: &mut usize) {
        let start_radius = self.towards_end.hypot();
        let end_radius = self.towards_start.hypot();
        if start_radius == 0.0 || end_radius == 0.0 || self.k == f64::INFINITY {
            push_capped_point(points, self.sharp, points_left);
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
            push_capped_point(points, self.sharp, points_left);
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
        push_capped_point(points, miter_start, points_left);
        if let Some(point) = self_intersection {
            push_capped_point(points, point, points_left);
        } else if k == f64::NEG_INFINITY {
            push_capped_point(points, adjusted_center, points_left);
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
            flatten_contour_curve(&at, 0.0, std::f64::consts::FRAC_PI_2, points, points_left);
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
            flatten_contour_curve(&at, 0.0, std::f64::consts::FRAC_PI_2, points, points_left);
        }
        push_capped_point(points, miter_end, points_left);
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

fn push_capped_point(points: &mut Vec<Point>, point: Point, points_left: &mut usize) -> bool {
    if *points_left == 0 {
        return false;
    }
    points.push(point);
    *points_left -= 1;
    true
}

fn flatten_contour_curve(
    curve: &dyn Fn(f64) -> Point,
    from: f64,
    to: f64,
    points: &mut Vec<Point>,
    points_left: &mut usize,
) {
    fn subdivide(
        curve: &dyn Fn(f64) -> Point,
        (t0, p0): (f64, Point),
        (t1, p1): (f64, Point),
        depth: u32,
        points: &mut Vec<Point>,
        points_left: &mut usize,
    ) {
        let tm = (t0 + t1) / 2.0;
        let pm = curve(tm);
        if depth < CORNER_MAX_DEPTH
            && pm.distance(p0.midpoint(p1)) > CORNER_TOLERANCE
            && *points_left > 0
        {
            subdivide(curve, (t0, p0), (tm, pm), depth + 1, points, points_left);
            subdivide(curve, (tm, pm), (t1, p1), depth + 1, points, points_left);
        } else {
            push_capped_point(points, p1, points_left);
        }
    }
    if *points_left == 0 {
        return;
    }
    let mut previous = (from, curve(from));
    push_capped_point(points, previous.1, points_left);
    for i in 1..=CORNER_SEGMENTS {
        let t = from + (to - from) * i as f64 / CORNER_SEGMENTS as f64;
        let next = (t, curve(t));
        subdivide(curve, previous, next, 0, points, points_left);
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

fn clamp_radii_elliptical(width: f64, height: f64, radii: [CornerRadius; 4]) -> [CornerRadius; 4] {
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
        (width * 2.0, width)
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
    work_budget: &mut Option<u64>,
) {
    let shaped = has_corner_shape(spec.corner_shapes);
    let contour = |insets: [f32; 4], work_budget: &mut Option<u64>| {
        if shaped {
            return build_shaped_contour_with_budget(
                bounds,
                spec.radii,
                spec.corner_shapes,
                edge_insets(insets),
                work_budget,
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
    let mut ring = contour([0.0; 4], work_budget);
    let hole = contour(widths, work_budget);
    if !hole.elements().is_empty() {
        ring.extend(hole.reverse_subpaths().elements().iter().copied());
    }
    sink.fill_path(&ring, color);
}

/// Paint borders, as one shape when every visible side is solid and has the same color.
pub fn paint_borders<S: PaintSink>(sink: &mut S, bounds: PhysicalRect, spec: &BorderSpec) {
    let mut work_budget = None;
    paint_borders_with_budget(sink, bounds, spec, &mut work_budget);
}

/// Paint borders while charging generated contour points to `work_budget`.
pub fn paint_borders_with_budget<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    spec: &BorderSpec,
    work_budget: &mut Option<u64>,
) {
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
        return paint_solid_ring(sink, bounds, spec, widths, color, work_budget);
    }
    if has_corner_shape(spec.corner_shapes)
        && spec
            .styles
            .iter()
            .all(|&style| style == BorderStyleKind::Solid)
    {
        return paint_shaped_solid_borders(sink, bounds, spec, widths, work_budget);
    }
    let clip = build_rounded_border_clip(bounds, widths, spec, work_budget);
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
    work_budget: &mut Option<u64>,
) {
    let outer = build_shaped_contour_with_budget(
        bounds,
        spec.radii,
        spec.corner_shapes,
        PhysicalEdges::default(),
        work_budget,
    );
    let hole = build_shaped_contour_with_budget(
        bounds,
        spec.radii,
        spec.corner_shapes,
        edge_insets(widths),
        work_budget,
    );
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
    let dash = if dotted { width } else { width * 2.0 };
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
    work_budget: &mut Option<u64>,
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
        let hole = build_shaped_contour_with_budget(offset, radii_c, shapes, insets, work_budget);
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
    let mut path = build_shaped_contour_with_budget(bounds, radii_c, shapes, insets, work_budget);
    path.apply_affine(kurbo::Affine::translate((
        f64::from(shadow.offset_x),
        f64::from(shadow.offset_y),
    )));
    sink.fill_path(&path, shadow.color);
}

fn spread_shadow_radii(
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
pub fn paint_box_shadows<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    radii: [f32; 4],
    shapes: [CornerShape; 4],
    shadows: &[BoxShadowParams],
    outset_clip: OutsetShadowClip,
) {
    let mut work_budget = None;
    paint_box_shadows_filtered(
        sink,
        bounds,
        radii,
        shapes,
        shadows,
        None,
        None,
        outset_clip,
        &mut work_budget,
    );
}

/// Paint the box shadows of one kind while charging generated contour points to the budget.
pub fn paint_box_shadows_with_budget<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    radii: [f32; 4],
    shapes: [CornerShape; 4],
    shadows: &[BoxShadowParams],
    inset: bool,
    radii_xy: Option<[f32; 8]>,
    outset_clip: OutsetShadowClip,
    work_budget: &mut Option<u64>,
) {
    paint_box_shadows_filtered(
        sink,
        bounds,
        radii,
        shapes,
        shadows,
        Some(inset),
        radii_xy,
        outset_clip,
        work_budget,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_box_shadows_filtered<S: PaintSink>(
    sink: &mut S,
    bounds: PhysicalRect,
    radii: [f32; 4],
    shapes: [CornerShape; 4],
    shadows: &[BoxShadowParams],
    inset: Option<bool>,
    radii_xy: Option<[f32; 8]>,
    outset_clip: OutsetShadowClip,
    work_budget: &mut Option<u64>,
) {
    let all_round = shapes.iter().all(|shape| *shape == CornerShape::Round);
    let count = shadows
        .iter()
        .filter(|shadow| inset.is_none_or(|kind| shadow.inset == kind))
        .count();
    let mut skip = count.saturating_sub(crate::DEFAULT_MAX_LAYERS as usize);
    for shadow in shadows.iter().rev() {
        if inset.is_some_and(|kind| shadow.inset != kind) {
            continue;
        }
        if skip > 0 {
            skip -= 1;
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
            paint_contour_shadow(sink, bounds, radii, shapes, shadow, work_budget);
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

/// Whether a table part cannot paint individual borders in the separated model.
pub fn is_separated_borderless_table_part(cv: &ComputedValues) -> bool {
    matches!(
        *cv.get_box().get_display(),
        Display::TableRow
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableColumn
            | Display::TableColumnGroup
    )
}

/// Whether a table part or cell must suppress its background and borders.
pub fn should_suppress_empty_table_part(
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    cv: &ComputedValues,
    collapsed_ancestor: bool,
) -> bool {
    match *cv.get_box().get_display() {
        Display::TableColumn | Display::TableColumnGroup => true,
        Display::TableRow
        | Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup => !table_part_has_cell_fragment(doc, view, piece),
        Display::TableCell => {
            if collapsed_ancestor
                || !matches!(
                    cv.get_inherited_table().border_collapse,
                    BorderCollapse::Separate
                )
                || !matches!(cv.get_inherited_table().empty_cells, EmptyCells::Hide)
            {
                return false;
            }
            is_empty_table_cell(doc, view, piece)
        }
        _ => false,
    }
}

fn table_part_has_cell_fragment(doc: &Document, view: LayoutView, root: Piece) -> bool {
    let mut stack: Vec<Piece> = view.children(root).collect();
    while let Some(child) = stack.pop() {
        let is_container = view.node(child).is_some_and(|node| {
            doc.with_computed_style(node, is_separated_borderless_table_part)
                .unwrap_or(false)
        });
        if is_container {
            stack.extend(view.children(child));
        } else {
            return true;
        }
    }
    false
}

fn is_empty_table_cell(doc: &Document, view: LayoutView, piece: Piece) -> bool {
    if cell_has_visible_line_content(doc, view, piece) {
        return false;
    }
    if cell_has_visible_child_fragment(doc, view, piece) {
        return false;
    }
    if let Some(cell_node) = view.node(piece) {
        if cell_dom_has_visible_content(doc, cell_node) {
            return false;
        }
    }
    true
}

fn text_is_non_empty_for_empty_cells(text: &str, collapse: WhiteSpaceCollapse) -> bool {
    match collapse {
        WhiteSpaceCollapse::Preserve
        | WhiteSpaceCollapse::BreakSpaces
        | WhiteSpaceCollapse::PreserveSpaces => !text.is_empty(),
        WhiteSpaceCollapse::PreserveBreaks => text
            .chars()
            .any(|ch| !matches!(ch, ' ' | '\t' | '\r' | '\x0C')),
        WhiteSpaceCollapse::Collapse => text
            .chars()
            .any(|ch| !matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0C')),
    }
}

fn text_node_is_visible_non_empty(
    doc: &Document,
    text_node: NodeId,
    range: Option<(usize, usize)>,
) -> bool {
    let Some(owner) = resolve_element_node(doc, text_node) else {
        return false;
    };
    let Some((visible, collapse)) = doc.with_computed_style(owner, |cv| {
        (
            matches!(cv.get_inherited_box().visibility, Visibility::Visible),
            cv.get_inherited_text().white_space_collapse,
        )
    }) else {
        return false;
    };
    if !visible {
        return false;
    }
    let Some(full) = doc.text(text_node) else {
        return false;
    };
    let text = range.and_then(|_| RunText::of_node(doc, text_node));
    let part = text.as_ref().zip(range);
    let part = part.and_then(|(text, (start, end))| text.text().get(start..end));
    text_is_non_empty_for_empty_cells(part.unwrap_or(full), collapse)
}

fn element_visibility_visible(doc: &Document, node: NodeId) -> bool {
    let Some(owner) = resolve_element_node(doc, node) else {
        return true;
    };
    doc.with_computed_style(owner, |cv| {
        matches!(cv.get_inherited_box().visibility, Visibility::Visible)
    })
    .unwrap_or(true)
}

fn line_item_is_visible_content(doc: &Document, item: ViewItem) -> bool {
    match item {
        ViewItem::TextRun {
            node,
            glyph_len,
            source_start,
            source_end,
            ..
        } => {
            if glyph_len == 0 {
                return false;
            }
            match node {
                Some(node) if doc.text(node).is_some() => text_node_is_visible_non_empty(
                    doc,
                    node,
                    Some((source_start as usize, source_end as usize)),
                ),
                Some(node) => element_visibility_visible(doc, node),
                None => true,
            }
        }
        ViewItem::Decoration { node, .. } => {
            node.is_none_or(|node| element_visibility_visible(doc, node))
        }
        ViewItem::Atomic { .. } => false,
    }
}

fn cell_has_visible_line_content(doc: &Document, view: LayoutView, piece: Piece) -> bool {
    for line in view.lines(piece) {
        if line
            .items()
            .any(|item| line_item_is_visible_content(doc, item))
        {
            return true;
        }
    }
    false
}

fn cell_has_visible_child_fragment(doc: &Document, view: LayoutView, root: Piece) -> bool {
    let mut stack: Vec<Piece> = view.children(root).collect();
    while let Some(child) = stack.pop() {
        let Some(node) = view.node(child) else {
            if cell_has_visible_line_content(doc, view, child) {
                return true;
            }
            stack.extend(view.children(child));
            continue;
        };
        let is_abs = doc
            .with_computed_style(node, |cv| cv.get_box().position.is_absolutely_positioned())
            .unwrap_or(false);
        if is_abs {
            continue;
        }
        if !view.visibility_hidden(child) && element_visibility_visible(doc, node) {
            return true;
        }
        stack.extend(view.children(child));
    }
    false
}

fn cell_dom_has_visible_content(doc: &Document, cell_node: NodeId) -> bool {
    let mut stack: Vec<NodeId> = doc.children(cell_node);
    while let Some(id) = stack.pop() {
        let Some(links) = doc.links(id) else {
            continue;
        };
        match links.kind {
            NodeKind::Text => {
                if text_node_is_visible_non_empty(doc, id, None) {
                    return true;
                }
            }
            NodeKind::Element => {
                if check_cell_element_child(doc, id, &mut stack) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn check_cell_element_child(doc: &Document, node: NodeId, stack: &mut Vec<NodeId>) -> bool {
    let Some((skip, contents, visible)) = doc.with_computed_style(node, |cv| {
        let display = *cv.get_box().get_display();
        let skip = display.is_none() || cv.get_box().position.is_absolutely_positioned();
        let visible = matches!(cv.get_inherited_box().visibility, Visibility::Visible);
        (skip, display.is_contents(), visible)
    }) else {
        return false;
    };
    if skip {
        return false;
    }
    if contents || !visible {
        stack.extend(doc.children(node));
        return false;
    }
    true
}

/// Whether a computed style is a table box.
pub fn is_table_style(cv: &ComputedValues) -> bool {
    matches!(
        *cv.get_box().get_display(),
        Display::Table | Display::InlineTable
    )
}

/// Whether a computed style is a table or collapsed-model cell.
pub fn is_collapsed_table_style(cv: &ComputedValues) -> bool {
    matches!(
        *cv.get_box().get_display(),
        Display::Table | Display::InlineTable | Display::TableCell
    ) && matches!(
        cv.get_inherited_table().border_collapse,
        BorderCollapse::Collapse
    )
}

/// Whether a computed style is a collapsed-model table part.
pub fn is_collapsed_border_cell_style(cv: &ComputedValues) -> bool {
    matches!(
        *cv.get_box().get_display(),
        Display::TableCell
            | Display::TableRow
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableColumn
            | Display::TableColumnGroup
    ) && matches!(
        cv.get_inherited_table().border_collapse,
        BorderCollapse::Collapse
    )
}

#[derive(Clone, Copy)]
struct CollapsedEdge {
    width: f32,
    style: BorderStyleKind,
    hidden: bool,
    color: Rgba8,
    side: u8,
}

impl CollapsedEdge {
    const EMPTY: Self = Self {
        width: 0.0,
        style: BorderStyleKind::None,
        hidden: false,
        color: Rgba8::TRANSPARENT,
        side: 0,
    };
}

#[derive(Clone, Copy)]
struct CollapsedCandidate {
    edge: CollapsedEdge,
    elem: u8,
    order: u32,
}

const EMPTY_COLLAPSED_CANDIDATE: CollapsedCandidate = CollapsedCandidate {
    edge: CollapsedEdge::EMPTY,
    elem: 0,
    order: u32::MAX,
};

fn collapsed_edge_from_side(
    width: &BorderSideWidth,
    style: BorderStyle,
    color: &Color,
    current: &AbsoluteColor,
    side: u8,
) -> CollapsedEdge {
    if matches!(style, BorderStyle::Hidden) {
        return CollapsedEdge {
            width: 0.0,
            style: BorderStyleKind::None,
            hidden: true,
            color: Rgba8::TRANSPARENT,
            side,
        };
    }
    let kind = match style {
        BorderStyle::None => BorderStyleKind::None,
        BorderStyle::Solid => BorderStyleKind::Solid,
        BorderStyle::Dashed => BorderStyleKind::Dashed,
        BorderStyle::Dotted => BorderStyleKind::Dotted,
        BorderStyle::Double => BorderStyleKind::Double,
        BorderStyle::Groove => BorderStyleKind::Groove,
        BorderStyle::Ridge => BorderStyleKind::Ridge,
        BorderStyle::Inset => BorderStyleKind::Inset,
        BorderStyle::Outset => BorderStyleKind::Outset,
        BorderStyle::Hidden => BorderStyleKind::None,
    };
    if kind == BorderStyleKind::None {
        return CollapsedEdge {
            width: 0.0,
            style: BorderStyleKind::None,
            hidden: false,
            color: Rgba8::TRANSPARENT,
            side,
        };
    }
    let width = width.0.to_f32_px().max(0.0);
    CollapsedEdge {
        width,
        style: kind,
        hidden: false,
        color: resolve_color(color, current),
        side,
    }
}

fn border_edges_from_cv(cv: &ComputedValues) -> [CollapsedEdge; 4] {
    let current = current_color(cv);
    let b = cv.get_border();
    [
        collapsed_edge_from_side(
            &b.border_top_width,
            b.border_top_style,
            &b.border_top_color,
            &current,
            0,
        ),
        collapsed_edge_from_side(
            &b.border_right_width,
            b.border_right_style,
            &b.border_right_color,
            &current,
            1,
        ),
        collapsed_edge_from_side(
            &b.border_bottom_width,
            b.border_bottom_style,
            &b.border_bottom_color,
            &current,
            2,
        ),
        collapsed_edge_from_side(
            &b.border_left_width,
            b.border_left_style,
            &b.border_left_color,
            &current,
            3,
        ),
    ]
}

fn collapsed_style_rank(edge: &CollapsedEdge) -> u8 {
    if edge.hidden {
        return 9;
    }
    match edge.style {
        BorderStyleKind::Double => 8,
        BorderStyleKind::Solid => 7,
        BorderStyleKind::Dashed => 6,
        BorderStyleKind::Dotted => 5,
        BorderStyleKind::Ridge => 4,
        BorderStyleKind::Outset => 3,
        BorderStyleKind::Groove => 2,
        BorderStyleKind::Inset => 1,
        BorderStyleKind::None => 0,
    }
}

fn collapsed_candidate_wins(a: &CollapsedCandidate, b: &CollapsedCandidate) -> bool {
    if a.edge.hidden != b.edge.hidden {
        return a.edge.hidden;
    }
    if (a.edge.width - b.edge.width).abs() > 1e-4 {
        return a.edge.width > b.edge.width;
    }
    let (rank_a, rank_b) = (collapsed_style_rank(&a.edge), collapsed_style_rank(&b.edge));
    if rank_a != rank_b {
        return rank_a > rank_b;
    }
    if a.elem != b.elem {
        return a.elem > b.elem;
    }
    a.order < b.order
}

fn offer_collapsed(slots: &mut [CollapsedCandidate], index: usize, candidate: CollapsedCandidate) {
    let Some(slot) = slots.get_mut(index) else {
        return;
    };
    if collapsed_candidate_wins(&candidate, slot) {
        *slot = candidate;
    }
}

fn paint_vertical_order(rtl: bool, side: usize) -> u32 {
    match (rtl, side) {
        (false, 1) | (true, 3) => 0,
        _ => 1,
    }
}

fn paint_horizontal_order(side: usize) -> u32 {
    if side == 2 {
        0
    } else {
        1
    }
}

fn offer_collapsed_h(
    slots: &mut [CollapsedCandidate],
    cols: usize,
    line: usize,
    c0: usize,
    c1: usize,
    elem: u8,
    order: u32,
    edge: CollapsedEdge,
) {
    for c in c0..c1 {
        offer_collapsed(
            slots,
            line * cols + c,
            CollapsedCandidate { edge, elem, order },
        );
    }
}

fn offer_collapsed_v(
    slots: &mut [CollapsedCandidate],
    cols: usize,
    line: usize,
    r0: usize,
    r1: usize,
    elem: u8,
    order: u32,
    edge: CollapsedEdge,
) {
    for r in r0..r1 {
        offer_collapsed(
            slots,
            r * (cols + 1) + line,
            CollapsedCandidate { edge, elem, order },
        );
    }
}

/// Paint one collapsed border edge segment using the normal border styles.
pub fn paint_collapsed_border_edge<S: PaintSink>(
    sink: &mut S,
    band: PhysicalRect,
    side: usize,
    width: f32,
    style: BorderStyleKind,
    color: Rgba8,
) {
    if width <= 0.0
        || band.width <= 0.0
        || band.height <= 0.0
        || style == BorderStyleKind::None
        || color.is_transparent()
    {
        return;
    }
    match style {
        BorderStyleKind::Dashed => paint_dashed_side(sink, band, side, width, color, false),
        BorderStyleKind::Dotted => paint_dashed_side(sink, band, side, width, color, true),
        _ => {
            let widths = match side {
                0 => [width, 0.0, 0.0, 0.0],
                1 => [0.0, width, 0.0, 0.0],
                2 => [0.0, 0.0, width, 0.0],
                _ => [0.0, 0.0, 0.0, width],
            };
            let geometries = side_geometries(band, widths);
            paint_side_style(sink, geometries[side], side, style, color);
        }
    }
}

struct CollapsedPaintCell {
    rect: PhysicalRect,
    node: Option<NodeId>,
    row_node: Option<NodeId>,
    group_node: Option<NodeId>,
}

struct CollapsedColumnInfo {
    node: Option<NodeId>,
    group: Option<NodeId>,
    collapsed: bool,
}

struct CollapsedMappedCell {
    r0: usize,
    r1: usize,
    c0: usize,
    c1: usize,
    edges: [CollapsedEdge; 4],
}

fn collect_collapsed_cells(
    doc: &Document,
    view: LayoutView,
    grid: Piece,
    out: &mut Vec<CollapsedPaintCell>,
) {
    for child in view.children(grid) {
        let node = view.node(child);
        let display = node
            .and_then(|n| doc.primary_styles(n))
            .map(|cv| *cv.get_box().get_display());
        match display {
            Some(Display::TableRowGroup)
            | Some(Display::TableHeaderGroup)
            | Some(Display::TableFooterGroup) => {
                let Some(Rounded(border)) = view.border_box(child) else {
                    continue;
                };
                for row in view.children(child) {
                    collect_collapsed_row(doc, view, row, node, border.x, border.y, out);
                }
            }
            Some(Display::TableRow) | None => {
                collect_collapsed_row(doc, view, child, None, 0.0, 0.0, out);
            }
            Some(Display::TableCell) => {
                collect_collapsed_cell(doc, view, child, 0.0, 0.0, None, None, out);
            }
            _ => {}
        }
    }
}

fn collect_collapsed_row(
    doc: &Document,
    view: LayoutView,
    row: Piece,
    group_node: Option<NodeId>,
    gx: f32,
    gy: f32,
    out: &mut Vec<CollapsedPaintCell>,
) {
    let Some(Rounded(row_box)) = view.border_box(row) else {
        return;
    };
    let row_node = view.node(row);
    let rx = gx + row_box.x;
    let ry = gy + row_box.y;
    for cell in view.children(row) {
        collect_collapsed_cell(doc, view, cell, rx, ry, row_node, group_node, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_collapsed_cell(
    doc: &Document,
    view: LayoutView,
    cell: Piece,
    ox: f32,
    oy: f32,
    row_node: Option<NodeId>,
    group_node: Option<NodeId>,
    out: &mut Vec<CollapsedPaintCell>,
) {
    let Some(Rounded(cell_box)) = view.border_box(cell) else {
        return;
    };
    if view.visibility_hidden(cell) {
        return;
    }
    let node = view.node(cell);
    let collapsed = node.is_some_and(|n| {
        doc.with_computed_style(n, |cv| {
            matches!(cv.get_inherited_box().visibility, Visibility::Collapse)
        })
        .unwrap_or(false)
    });
    if collapsed {
        return;
    }
    out.push(CollapsedPaintCell {
        rect: PhysicalRect {
            x: ox + cell_box.x,
            y: oy + cell_box.y,
            width: cell_box.width,
            height: cell_box.height,
        },
        node,
        row_node,
        group_node,
    });
}

fn collect_collapsed_columns(doc: &Document, table: NodeId) -> Vec<CollapsedColumnInfo> {
    let mut out = Vec::new();
    for child in doc.children(table) {
        let Some(cv) = doc.primary_styles(child) else {
            continue;
        };
        let collapsed = matches!(cv.get_inherited_box().visibility, Visibility::Collapse);
        match *cv.get_box().get_display() {
            Display::TableColumn => out.push(CollapsedColumnInfo {
                node: Some(child),
                group: None,
                collapsed,
            }),
            Display::TableColumnGroup => {
                let mut cols = Vec::new();
                for grandchild in doc.children(child) {
                    let Some(gcv) = doc.primary_styles(grandchild) else {
                        continue;
                    };
                    if matches!(*gcv.get_box().get_display(), Display::TableColumn) {
                        cols.push(grandchild);
                    }
                }
                if cols.is_empty() {
                    out.push(CollapsedColumnInfo {
                        node: None,
                        group: Some(child),
                        collapsed,
                    });
                    continue;
                }
                for col in cols {
                    let col_collapsed = doc.primary_styles(col).is_some_and(|ccv| {
                        matches!(ccv.get_inherited_box().visibility, Visibility::Collapse)
                    });
                    out.push(CollapsedColumnInfo {
                        node: Some(col),
                        group: Some(child),
                        collapsed: collapsed || col_collapsed,
                    });
                }
            }
            _ => {}
        }
    }
    out.retain(|col| !col.collapsed);
    out
}

fn sorted_unique(values: &mut Vec<f32>) {
    stable_by(values, &mut |a: &f32, b: &f32| a.total_cmp(b));
    values.dedup_by(|a, b| (*a - *b).abs() <= 0.05);
}

fn boundary_index(bounds: &[f32], value: f32) -> Option<usize> {
    if bounds.is_empty() {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = bounds.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if bounds[mid] < value {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let start = lo.saturating_sub(1);
    let end = (lo + 1).min(bounds.len() - 1);
    for index in start..=end {
        if (bounds[index] - value).abs() <= 0.05 {
            return Some(index);
        }
    }
    None
}

fn offer_collapsed_table_edges(
    h: &mut [CollapsedCandidate],
    v: &mut [CollapsedCandidate],
    cols: usize,
    rows: usize,
    rtl: bool,
    row_start: usize,
    row_end: usize,
    edges: &[CollapsedEdge; 4],
) {
    if row_start == 0 {
        offer_collapsed_h(h, cols, 0, 0, cols, 0, paint_horizontal_order(0), edges[0]);
    }
    if row_end == rows {
        offer_collapsed_h(
            h,
            cols,
            rows,
            0,
            cols,
            0,
            paint_horizontal_order(2),
            edges[2],
        );
    }
    for r in row_start..row_end {
        offer_collapsed(
            v,
            r * (cols + 1),
            CollapsedCandidate {
                edge: edges[3],
                elem: 0,
                order: paint_vertical_order(rtl, 3),
            },
        );
        offer_collapsed(
            v,
            r * (cols + 1) + cols,
            CollapsedCandidate {
                edge: edges[1],
                elem: 0,
                order: paint_vertical_order(rtl, 1),
            },
        );
    }
}

fn offer_collapsed_column_edges(
    doc: &Document,
    h: &mut [CollapsedCandidate],
    v: &mut [CollapsedCandidate],
    cols: usize,
    rows: usize,
    rtl: bool,
    row_start: usize,
    row_end: usize,
    col_index: usize,
    columns: &[CollapsedColumnInfo],
) {
    let Some(col) = columns.get(col_index) else {
        return;
    };
    if let Some(node) = col.node {
        if let Some(cv) = doc.primary_styles(node) {
            let edges = border_edges_from_cv(&*cv);
            if row_start == 0 {
                offer_collapsed_h(
                    h,
                    cols,
                    0,
                    col_index,
                    col_index + 1,
                    2,
                    paint_horizontal_order(0),
                    edges[0],
                );
            }
            if row_end == rows {
                offer_collapsed_h(
                    h,
                    cols,
                    rows,
                    col_index,
                    col_index + 1,
                    2,
                    paint_horizontal_order(2),
                    edges[2],
                );
            }
            for r in row_start..row_end {
                offer_collapsed(
                    v,
                    r * (cols + 1) + col_index,
                    CollapsedCandidate {
                        edge: edges[3],
                        elem: 2,
                        order: paint_vertical_order(rtl, 3),
                    },
                );
                offer_collapsed(
                    v,
                    r * (cols + 1) + col_index + 1,
                    CollapsedCandidate {
                        edge: edges[1],
                        elem: 2,
                        order: paint_vertical_order(rtl, 1),
                    },
                );
            }
        }
    }
    let Some(group) = col.group else {
        return;
    };
    let Some(cv) = doc.primary_styles(group) else {
        return;
    };
    let edges = border_edges_from_cv(&*cv);
    if row_start == 0 {
        offer_collapsed_h(
            h,
            cols,
            0,
            col_index,
            col_index + 1,
            1,
            paint_horizontal_order(0),
            edges[0],
        );
    }
    if row_end == rows {
        offer_collapsed_h(
            h,
            cols,
            rows,
            col_index,
            col_index + 1,
            1,
            paint_horizontal_order(2),
            edges[2],
        );
    }
    // The grid may have more columns than there are column elements.
    let in_group = |index: usize| {
        columns
            .get(index)
            .is_some_and(|col| col.group == Some(group))
    };
    let group_start = col_index == 0 || !in_group(col_index - 1);
    let group_end = col_index + 1 == cols || !in_group(col_index + 1);
    if group_start {
        for r in row_start..row_end {
            offer_collapsed(
                v,
                r * (cols + 1) + col_index,
                CollapsedCandidate {
                    edge: edges[3],
                    elem: 1,
                    order: paint_vertical_order(rtl, 3),
                },
            );
        }
    }
    if group_end {
        for r in row_start..row_end {
            offer_collapsed(
                v,
                r * (cols + 1) + col_index + 1,
                CollapsedCandidate {
                    edge: edges[1],
                    elem: 1,
                    order: paint_vertical_order(rtl, 1),
                },
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn offer_collapsed_row_edges(
    doc: &Document,
    h: &mut [CollapsedCandidate],
    v: &mut [CollapsedCandidate],
    cols: usize,
    rows: usize,
    rtl: bool,
    row_index: usize,
    row_nodes: &[Option<NodeId>],
    row_groups: &[Option<NodeId>],
) {
    if let Some(node) = row_nodes[row_index] {
        if let Some(cv) = doc.primary_styles(node) {
            let edges = border_edges_from_cv(&*cv);
            offer_collapsed_h(
                h,
                cols,
                row_index,
                0,
                cols,
                4,
                paint_horizontal_order(0),
                edges[0],
            );
            offer_collapsed_h(
                h,
                cols,
                row_index + 1,
                0,
                cols,
                4,
                paint_horizontal_order(2),
                edges[2],
            );
            offer_collapsed(
                v,
                row_index * (cols + 1),
                CollapsedCandidate {
                    edge: edges[3],
                    elem: 4,
                    order: paint_vertical_order(rtl, 3),
                },
            );
            offer_collapsed(
                v,
                row_index * (cols + 1) + cols,
                CollapsedCandidate {
                    edge: edges[1],
                    elem: 4,
                    order: paint_vertical_order(rtl, 1),
                },
            );
        }
    }
    let Some(group) = row_groups[row_index] else {
        return;
    };
    let Some(cv) = doc.primary_styles(group) else {
        return;
    };
    let edges = border_edges_from_cv(&*cv);
    let group_start = row_index == 0 || row_groups[row_index - 1] != Some(group);
    let group_end = row_index + 1 == rows || row_groups[row_index + 1] != Some(group);
    if group_start {
        offer_collapsed_h(
            h,
            cols,
            row_index,
            0,
            cols,
            3,
            paint_horizontal_order(0),
            edges[0],
        );
    }
    if group_end {
        offer_collapsed_h(
            h,
            cols,
            row_index + 1,
            0,
            cols,
            3,
            paint_horizontal_order(2),
            edges[2],
        );
    }
    offer_collapsed(
        v,
        row_index * (cols + 1),
        CollapsedCandidate {
            edge: edges[3],
            elem: 3,
            order: paint_vertical_order(rtl, 3),
        },
    );
    offer_collapsed(
        v,
        row_index * (cols + 1) + cols,
        CollapsedCandidate {
            edge: edges[1],
            elem: 3,
            order: paint_vertical_order(rtl, 1),
        },
    );
}

fn offer_collapsed_cell_edges(
    h: &mut [CollapsedCandidate],
    v: &mut [CollapsedCandidate],
    cols: usize,
    rtl: bool,
    row_start: usize,
    row_end: usize,
    cell: &CollapsedMappedCell,
) {
    for c in cell.c0..cell.c1 {
        if cell.r0 >= row_start {
            offer_collapsed(
                h,
                cell.r0 * cols + c,
                CollapsedCandidate {
                    edge: cell.edges[0],
                    elem: 5,
                    order: paint_horizontal_order(0),
                },
            );
        }
        if cell.r1 <= row_end {
            offer_collapsed(
                h,
                cell.r1 * cols + c,
                CollapsedCandidate {
                    edge: cell.edges[2],
                    elem: 5,
                    order: paint_horizontal_order(2),
                },
            );
        }
    }
    for r in cell.r0.max(row_start)..cell.r1.min(row_end) {
        offer_collapsed(
            v,
            r * (cols + 1) + cell.c0,
            CollapsedCandidate {
                edge: cell.edges[3],
                elem: 5,
                order: paint_vertical_order(rtl, 3),
            },
        );
        offer_collapsed(
            v,
            r * (cols + 1) + cell.c1,
            CollapsedCandidate {
                edge: cell.edges[1],
                elem: 5,
                order: paint_vertical_order(rtl, 1),
            },
        );
    }
}

fn collapsed_edge_paintable(edge: &CollapsedEdge) -> bool {
    !edge.hidden
        && edge.width > 0.0
        && edge.style != BorderStyleKind::None
        && !edge.color.is_transparent()
}

fn collapsed_h_extent(
    c: usize,
    r: usize,
    cols: usize,
    rows: usize,
    x0: f32,
    x1: f32,
    h: &[CollapsedCandidate],
    v: &[CollapsedCandidate],
    rtl: bool,
) -> (f32, f32) {
    let side = h[r * cols + c].edge.side;
    let vr = if side == 0 {
        r.min(rows.saturating_sub(1))
    } else {
        r.saturating_sub(1)
    };
    let left_half = v[vr * (cols + 1) + c].edge.width.max(0.0) * 0.5;
    let right_half = v[vr * (cols + 1) + c + 1].edge.width.max(0.0) * 0.5;
    if rtl {
        let left = x0 - left_half;
        let right = if c + 1 == cols {
            x1 + right_half
        } else {
            x1 - right_half
        };
        (left, right)
    } else {
        let left = if c == 0 {
            x0 - left_half
        } else {
            x0 + left_half
        };
        (left, x1 + right_half)
    }
}

fn collapsed_v_extent(
    c: usize,
    r: usize,
    cols: usize,
    y0: f32,
    y1: f32,
    h: &[CollapsedCandidate],
    v: &[CollapsedCandidate],
) -> (f32, f32) {
    let side = v[r * (cols + 1) + c].edge.side;
    let hc = if side == 3 {
        c.min(cols.saturating_sub(1))
    } else {
        c.saturating_sub(1)
    };
    let top_half = h[r * cols + hc].edge.width.max(0.0) * 0.5;
    let bottom_half = h[(r + 1) * cols + hc].edge.width.max(0.0) * 0.5;
    (y0 - top_half, y1 + bottom_half)
}

// Higher rank paints later: inline-start vertical, top, inline-end vertical, bottom.
fn collapsed_paint_rank(rtl: bool, side: u8) -> u8 {
    match side {
        0 => 1,
        2 => 3,
        3 => {
            if rtl {
                2
            } else {
                0
            }
        }
        _ => {
            if rtl {
                0
            } else {
                2
            }
        }
    }
}

struct CollapsedPaintEdge {
    band: PhysicalRect,
    side: usize,
    width: f32,
    style: BorderStyleKind,
    color: Rgba8,
    rank: u8,
}

// Half-pixel edges go to the lower pixel, so an odd-width border gives its extra pixel to one side.
fn snap_collapsed_edge(value: f32) -> f32 {
    ((value * 64.0).round() / 64.0 - 0.5).ceil()
}

fn snapped_collapsed_band(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    let (left, top) = (snap_collapsed_edge(x), snap_collapsed_edge(y));
    PhysicalRect {
        x: left,
        y: top,
        width: (snap_collapsed_edge(x + width) - left).max(0.0),
        height: (snap_collapsed_edge(y + height) - top).max(0.0),
    }
}

fn collect_collapsed_horizontal_edges(
    out: &mut Vec<CollapsedPaintEdge>,
    h: &[CollapsedCandidate],
    v: &[CollapsedCandidate],
    xs: &[f32],
    ys: &[f32],
    origin: PhysicalPoint,
    cols: usize,
    rows: usize,
    rtl: bool,
    row_start: usize,
    row_end: usize,
) {
    for r in row_start..=row_end {
        for c in 0..cols {
            let edge = h[r * cols + c].edge;
            if !collapsed_edge_paintable(&edge) {
                continue;
            }
            let (x0, x1) = collapsed_h_extent(
                c,
                r,
                cols,
                rows,
                origin.x + xs[c],
                origin.x + xs[c + 1],
                h,
                v,
                rtl,
            );
            let line_y = origin.y + ys[r];
            let band = snapped_collapsed_band(x0, line_y - edge.width * 0.5, x1 - x0, edge.width);
            out.push(CollapsedPaintEdge {
                band,
                side: if edge.side == 2 { 2 } else { 0 },
                width: edge.width,
                style: edge.style,
                color: edge.color,
                rank: collapsed_paint_rank(rtl, edge.side),
            });
        }
    }
}

fn collect_collapsed_vertical_edges(
    out: &mut Vec<CollapsedPaintEdge>,
    h: &[CollapsedCandidate],
    v: &[CollapsedCandidate],
    xs: &[f32],
    ys: &[f32],
    origin: PhysicalPoint,
    cols: usize,
    rtl: bool,
    row_start: usize,
    row_end: usize,
) {
    for r in row_start..row_end {
        for c in 0..=cols {
            let edge = v[r * (cols + 1) + c].edge;
            if !collapsed_edge_paintable(&edge) {
                continue;
            }
            let (y0, y1) =
                collapsed_v_extent(c, r, cols, origin.y + ys[r], origin.y + ys[r + 1], h, v);
            let line_x = origin.x + xs[c];
            let band = snapped_collapsed_band(line_x - edge.width * 0.5, y0, edge.width, y1 - y0);
            out.push(CollapsedPaintEdge {
                band,
                side: if edge.side == 1 { 1 } else { 3 },
                width: edge.width,
                style: edge.style,
                color: edge.color,
                rank: collapsed_paint_rank(rtl, edge.side),
            });
        }
    }
}

fn paint_collapsed_edges<S: PaintSink>(
    sink: &mut S,
    h: &[CollapsedCandidate],
    v: &[CollapsedCandidate],
    xs: &[f32],
    ys: &[f32],
    origin: PhysicalPoint,
    cols: usize,
    rows: usize,
    rtl: bool,
    row_start: usize,
    row_end: usize,
) {
    let capacity = (row_end - row_start + 1) * cols + (row_end - row_start) * (cols + 1);
    let mut edges: Vec<CollapsedPaintEdge> = Vec::with_capacity(capacity);
    collect_collapsed_horizontal_edges(
        &mut edges, h, v, xs, ys, origin, cols, rows, rtl, row_start, row_end,
    );
    collect_collapsed_vertical_edges(
        &mut edges, h, v, xs, ys, origin, cols, rtl, row_start, row_end,
    );
    let uniform = edges.first().is_some_and(|first| {
        edges.iter().all(|edge| {
            (edge.width - first.width).abs() <= f32::EPSILON
                && edge.style == first.style
                && edge.color == first.color
        })
    });
    if !uniform {
        edges.sort_by(|a, b| a.width.total_cmp(&b.width).then(a.rank.cmp(&b.rank)));
    }
    for edge in &edges {
        paint_collapsed_border_edge(
            sink, edge.band, edge.side, edge.width, edge.style, edge.color,
        );
    }
}

/// Return the physical column and row grid boundaries of a table.
pub fn table_grid_axes(
    doc: &Document,
    view: LayoutView,
    grid: Piece,
) -> Option<(Vec<f32>, Vec<f32>)> {
    let mut cells = Vec::new();
    collect_collapsed_cells(doc, view, grid, &mut cells);
    if cells.is_empty() {
        return None;
    }
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for cell in &cells {
        xs.push(cell.rect.x);
        xs.push(cell.rect.x + cell.rect.width);
        ys.push(cell.rect.y);
        ys.push(cell.rect.y + cell.rect.height);
    }
    sorted_unique(&mut xs);
    sorted_unique(&mut ys);
    (xs.len() >= 2 && ys.len() >= 2).then_some((xs, ys))
}

/// Border boxes of the table cells under a grid fragment, in grid coordinates.
pub fn table_grid_cell_rects(doc: &Document, view: LayoutView, grid: Piece) -> Vec<PhysicalRect> {
    let mut cells = Vec::new();
    collect_collapsed_cells(doc, view, grid, &mut cells);
    cells
        .into_iter()
        .map(|cell| cell.rect)
        .filter(|r| r.width > 0.0 && r.height > 0.0)
        .collect()
}

/// Border boxes of the cell fragments under a table part, relative to that part.
pub fn table_part_cell_rects(doc: &Document, view: LayoutView, part: Piece) -> Vec<PhysicalRect> {
    let mut out = Vec::new();
    collect_part_cell_rects(doc, view, part, 0.0, 0.0, &mut out);
    out
}

fn collect_part_cell_rects(
    doc: &Document,
    view: LayoutView,
    part: Piece,
    ox: f32,
    oy: f32,
    out: &mut Vec<PhysicalRect>,
) {
    for child in view.children(part) {
        let Some(node) = view.node(child) else {
            continue;
        };
        let Some(cv) = doc.primary_styles(node) else {
            continue;
        };
        let Some(Rounded(r)) = view.border_box(child) else {
            continue;
        };
        let (x, y) = (ox + r.x, oy + r.y);
        match *cv.get_box().get_display() {
            Display::TableCell => {
                if !view.visibility_hidden(child) && r.width > 0.0 && r.height > 0.0 {
                    out.push(PhysicalRect {
                        x,
                        y,
                        width: r.width,
                        height: r.height,
                    });
                }
            }
            Display::TableRow
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup => collect_part_cell_rects(doc, view, child, x, y, out),
            _ => {}
        }
    }
}

/// Return table column and column-group nodes in physical column order.
pub fn table_columns_for_paint(
    doc: &Document,
    table_node: NodeId,
    rtl: bool,
) -> Vec<(Option<NodeId>, Option<NodeId>)> {
    let mut columns = collect_collapsed_columns(doc, table_node);
    if rtl {
        columns.reverse();
    }
    let has_gaps = doc.primary_styles(table_node).is_some_and(|cv| {
        let table = cv.get_inherited_table();
        matches!(table.border_collapse, BorderCollapse::Separate)
            && table.border_spacing.0.width.px() > 0.0
    });
    if has_gaps && columns.len() > 1 {
        let mut spaced = Vec::with_capacity(columns.len() * 2 - 1);
        let mut prev_group = None;
        for col in columns {
            if !spaced.is_empty() {
                let shared = prev_group.is_some() && prev_group == col.group;
                spaced.push(CollapsedColumnInfo {
                    node: None,
                    group: if shared { col.group } else { None },
                    collapsed: false,
                });
            }
            prev_group = col.group;
            spaced.push(col);
        }
        columns = spaced;
    }
    columns
        .into_iter()
        .map(|col| (col.node, col.group))
        .collect()
}

fn nearest_dom_ancestor(doc: &Document, view: LayoutView, piece: Piece) -> Option<NodeId> {
    let mut current = view.parent(piece);
    for _ in 0..4096 {
        let id = current?;
        if let Some(node) = view.node(id) {
            if doc.primary_styles(node).is_some() {
                return Some(node);
            }
        }
        current = view.parent(id);
    }
    None
}

/// Whether an anonymous fragment sits under a DOM ancestor using collapsed borders.
pub fn anonymous_fragment_has_collapsed_dom_ancestor(
    doc: &Document,
    view: LayoutView,
    piece: Piece,
) -> bool {
    nearest_dom_ancestor(doc, view, piece).is_some_and(|node| {
        doc.primary_styles(node).is_some_and(|cv| {
            matches!(
                cv.get_inherited_table().border_collapse,
                BorderCollapse::Collapse
            )
        })
    })
}

fn is_table_internal_display(display: Display) -> bool {
    matches!(
        display,
        Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableRow
            | Display::TableCell
            | Display::TableColumn
            | Display::TableColumnGroup
    )
}

/// Whether `piece` is the anonymous table fragment that roots a collapsed grid.
pub fn is_anonymous_collapsed_table_root(doc: &Document, view: LayoutView, piece: Piece) -> bool {
    if view.node(piece).is_some() {
        return false;
    }
    let box_id = view.box_id(piece);
    let grid_child = view
        .parent(piece)
        .is_some_and(|parent| view.node(parent).is_none() && view.box_id(parent) == box_id);
    if grid_child || !anonymous_fragment_has_collapsed_dom_ancestor(doc, view, piece) {
        return false;
    }
    view.children(piece).any(|child| {
        if view.node(child).is_none() && view.box_id(child) == box_id {
            return true;
        }
        view.node(child)
            .and_then(|node| doc.primary_styles(node))
            .is_some_and(|cv| is_table_internal_display(*cv.get_box().get_display()))
    })
}

fn collapsed_table_ancestor(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut current = doc.links(node).and_then(|links| links.parent);
    for _ in 0..4096 {
        let id = current?;
        if let Some(cv) = doc.primary_styles(id) {
            let display = *cv.get_box().get_display();
            if matches!(display, Display::Table | Display::InlineTable)
                && matches!(
                    cv.get_inherited_table().border_collapse,
                    BorderCollapse::Collapse
                )
            {
                return Some(id);
            }
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    None
}

/// Every cell of the table asks for this, so it goes backwards from the end and stops at the first.
fn last_visible_table_cell(doc: &Document, table: NodeId) -> Option<NodeId> {
    let mut current = doc.last_child(table)?;
    loop {
        let mut inside = None;
        if let Some(cv) = doc.primary_styles(current) {
            match *cv.get_box().get_display() {
                Display::TableCell => {
                    if matches!(cv.get_inherited_box().visibility, Visibility::Visible) {
                        return Some(current);
                    }
                }
                Display::None => {}
                _ => inside = doc.last_child(current),
            }
        }
        current = match inside {
            Some(child) => child,
            None => loop {
                if let Some(previous) = doc.prev_sibling(current) {
                    break previous;
                }
                current = doc.links(current)?.parent?;
                if current == table {
                    return None;
                }
            },
        };
    }
}

fn table_grid_fragment(view: LayoutView, table: Piece) -> (Piece, PhysicalPoint) {
    let Some(box_id) = view.box_id(table) else {
        return (table, PhysicalPoint::default());
    };
    for child in view.children(table) {
        if view.node(child).is_none() && view.box_id(child) == Some(box_id) {
            let Some(Rounded(rect)) = view.border_box(child) else {
                continue;
            };
            return (
                child,
                PhysicalPoint {
                    x: rect.x,
                    y: rect.y,
                },
            );
        }
    }
    (table, PhysicalPoint::default())
}

fn collapsed_cell_grid(
    view: LayoutView,
    cell: Piece,
    table_node: NodeId,
    cell_origin: PhysicalPoint,
) -> Option<(Piece, PhysicalPoint)> {
    let mut current = cell;
    let mut offset = PhysicalPoint::default();
    for _ in 0..4096 {
        let Rounded(rect) = view.border_box(current)?;
        if view.node(current) == Some(table_node) {
            let (grid, grid_offset) = table_grid_fragment(view, current);
            return Some((
                grid,
                PhysicalPoint {
                    x: cell_origin.x - offset.x + grid_offset.x,
                    y: cell_origin.y - offset.y + grid_offset.y,
                },
            ));
        }
        offset.x += rect.x;
        offset.y += rect.y;
        current = view.parent(current)?;
    }
    None
}

fn named_collapsed_table_grid(
    doc: &Document,
    view: LayoutView,
    node: NodeId,
    grid: Piece,
    grid_origin: PhysicalPoint,
) -> Option<(NodeId, Piece, PhysicalPoint)> {
    let style_cv = doc.primary_styles(node)?;
    let is_cell = matches!(*style_cv.get_box().get_display(), Display::TableCell);
    if !is_cell {
        if last_visible_table_cell(doc, node).is_some() {
            return None;
        }
        return Some((node, grid, grid_origin));
    }
    let table = collapsed_table_ancestor(doc, node)?;
    if last_visible_table_cell(doc, table) != Some(node) {
        return None;
    }
    let (grid, grid_origin) = collapsed_cell_grid(view, grid, table, grid_origin)?;
    Some((table, grid, grid_origin))
}

/// Resolve and paint all collapsed border edges for one table grid.
pub fn paint_collapsed_table_borders<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    view: LayoutView,
    table_node: Option<NodeId>,
    grid: Piece,
    grid_origin: PhysicalPoint,
    clip: PhysicalRect,
) {
    let (table_node, grid, grid_origin) = if let Some(node) = table_node {
        let Some((table, grid, grid_origin)) =
            named_collapsed_table_grid(doc, view, node, grid, grid_origin)
        else {
            return;
        };
        (Some(table), grid, grid_origin)
    } else {
        (None, grid, grid_origin)
    };
    let (rtl, table_edges, columns) = match table_node {
        Some(table) => {
            let Some(table_cv) = doc.primary_styles(table) else {
                return;
            };
            let rtl = matches!(
                *table_cv.get_inherited_box().get_direction(),
                DirectionProperty::Rtl
            );
            (
                rtl,
                border_edges_from_cv(&*table_cv),
                collect_collapsed_columns(doc, table),
            )
        }
        None => {
            let dom_node = nearest_dom_ancestor(doc, view, grid);
            let rtl = dom_node
                .and_then(|node| doc.primary_styles(node))
                .is_some_and(|cv| {
                    matches!(
                        *cv.get_inherited_box().get_direction(),
                        DirectionProperty::Rtl
                    )
                });
            let columns =
                dom_node.map_or_else(Vec::new, |node| collect_collapsed_columns(doc, node));
            (rtl, [CollapsedEdge::EMPTY; 4], columns)
        }
    };
    let mut cells = Vec::new();
    collect_collapsed_cells(doc, view, grid, &mut cells);
    if cells.is_empty() {
        return;
    }
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for cell in &cells {
        xs.push(cell.rect.x);
        xs.push(cell.rect.x + cell.rect.width);
        ys.push(cell.rect.y);
        ys.push(cell.rect.y + cell.rect.height);
    }
    sorted_unique(&mut xs);
    sorted_unique(&mut ys);
    if xs.len() < 2 || ys.len() < 2 {
        return;
    }
    let cols = xs.len() - 1;
    let rows = ys.len() - 1;
    if (rows + 1) * cols + rows * (cols + 1) > 100_000 {
        return;
    }
    let mut columns = columns;
    if rtl {
        columns.reverse();
    }
    let band_top = clip.y - grid_origin.y;
    let band_bottom = band_top + clip.height;
    let (mut first, mut end) = (
        ys[1..].partition_point(|&y| y <= band_top),
        ys[..rows].partition_point(|&y| y < band_bottom),
    );
    if first >= end {
        if band_bottom <= ys[0] {
            first = 0;
            end = 1;
        } else if band_top >= ys[rows] {
            first = rows - 1;
            end = rows;
        } else {
            return;
        }
    }
    let row_start = first.saturating_sub(1);
    let row_end = (end + 1).min(rows);
    let mut mapped = Vec::new();
    let mut row_nodes: Vec<Option<NodeId>> = vec![None; rows];
    let mut row_groups: Vec<Option<NodeId>> = vec![None; rows];
    for cell in &cells {
        let Some(c0) = boundary_index(&xs, cell.rect.x) else {
            continue;
        };
        let Some(c1) = boundary_index(&xs, cell.rect.x + cell.rect.width) else {
            continue;
        };
        let Some(r0) = boundary_index(&ys, cell.rect.y) else {
            continue;
        };
        let Some(r1) = boundary_index(&ys, cell.rect.y + cell.rect.height) else {
            continue;
        };
        if c0 >= c1 || r0 >= r1 {
            continue;
        }
        if row_nodes[r0].is_none() {
            row_nodes[r0] = cell.row_node;
            row_groups[r0] = cell.group_node;
        }
        if r1 <= row_start || r0 >= row_end {
            continue;
        }
        let edges = cell
            .node
            .and_then(|node| doc.primary_styles(node))
            .map_or([CollapsedEdge::EMPTY; 4], |cv| border_edges_from_cv(&cv));
        mapped.push(CollapsedMappedCell {
            r0,
            r1,
            c0,
            c1,
            edges,
        });
    }
    if mapped.is_empty() {
        return;
    }
    let mut h = vec![EMPTY_COLLAPSED_CANDIDATE; (rows + 1) * cols];
    let mut v = vec![EMPTY_COLLAPSED_CANDIDATE; rows * (cols + 1)];
    offer_collapsed_table_edges(
        &mut h,
        &mut v,
        cols,
        rows,
        rtl,
        row_start,
        row_end,
        &table_edges,
    );
    for c in 0..cols {
        offer_collapsed_column_edges(
            doc, &mut h, &mut v, cols, rows, rtl, row_start, row_end, c, &columns,
        );
    }
    for r in row_start..row_end {
        offer_collapsed_row_edges(
            doc,
            &mut h,
            &mut v,
            cols,
            rows,
            rtl,
            r,
            &row_nodes,
            &row_groups,
        );
    }
    for cell in &mapped {
        offer_collapsed_cell_edges(&mut h, &mut v, cols, rtl, row_start, row_end, cell);
    }
    if let Some(node) = table_node {
        sink.begin_part(node, crate::PaintPartKind::TableBorder);
    }
    paint_collapsed_edges(
        sink,
        &h,
        &v,
        &xs,
        &ys,
        grid_origin,
        cols,
        rows,
        rtl,
        row_start,
        row_end,
    );
    if table_node.is_some() {
        sink.end_part();
    }
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::{build_contour_path, paint_borders, paint_box_shadows, paint_collapsed_edges, paint_outline, rect, BorderSpec, BorderStyleKind, CollapsedCandidate, CollapsedEdge, CornerRadius, CornerShape};
    use crate::{BoxShadowParams, ClipShape, PaintPartKind, PaintSink, Rgba8};
    use wave_dom::NodeId; use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect}; use kurbo::{BezPath, PathEl, Point, Shape};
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
        paint_box_shadows(&mut sink, rect(0.0, 0.0, 100.0, 50.0), [10.0; 4], [shape; 4], list, super::OutsetShadowClip::ToBorderShape);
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
    fn missing_top_edge_keeps_the_lower_corners_solid() {
        let mut border = spec(1.0, BorderStyleKind::Solid, Rgba8::BLACK);
        border.styles[0] = BorderStyleKind::None;
        border.widths.top = 0.0;
        border.colors[0] = Rgba8::WHITE;
        border.widths.left = 2.0;
        let sink = borders(&border);
        assert!(sink.paths.is_empty());
        assert_eq!(sink.rects, [
            (rect(0.0, 49.0, 100.0, 1.0), Rgba8::BLACK),
            (rect(0.0, 0.0, 2.0, 49.0), Rgba8::BLACK),
            (rect(99.0, 0.0, 1.0, 49.0), Rgba8::BLACK),
        ]);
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
        let wide = borders(&spec(10.0, BorderStyleKind::Dashed, color));
        let top: Vec<&(PhysicalRect, Rgba8)> =
            wide.rects.iter().filter(|(r, _)| r.y == 0.0 && r.height == 10.0).collect();
        assert_eq!(top.len(), 4);
        assert_close(top[0].0.x, 0.0); assert_close(top[0].0.width, 20.0);
        assert_close(top[1].0.x, 30.0); assert_close(top[1].0.width, 20.0);
        assert_close(top[3].0.x, 90.0); assert_close(top[3].0.width, 10.0);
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
    fn groove_shades_scale_the_peak_channel() {
        let groove = |rgb: [u8; 3]| {
            let color = Rgba8::new(rgb[0], rgb[1], rgb[2], 255);
            let sink = borders(&spec(10.0, BorderStyleKind::Groove, color));
            (sink.paths[0].1, sink.paths[1].1)
        };
        assert_eq!(groove([0x88, 0x88, 0x88]), (Rgba8::new(52, 52, 52, 255), Rgba8::new(220, 220, 220, 255)));
        assert_eq!(groove([0xff, 0x00, 0x00]), (Rgba8::new(171, 0, 0, 255), Rgba8::new(255, 0, 0, 255)));
        assert_eq!(groove([0x12, 0x34, 0x56]), (Rgba8::new(0, 1, 2, 255), Rgba8::new(36, 103, 170, 255)));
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
    #[test]
    fn outset_shadow_clip_can_be_skipped_for_opaque_backgrounds() {
        let plain = shadow(Rgba8::new(0, 0, 0, 255), 0.0, 10.0, false);
        let mut clipped = RecordingSink::default();
        paint_box_shadows(&mut clipped, rect(0.0, 0.0, 100.0, 50.0), [10.0; 4], [CornerShape::Round; 4], &[plain], super::OutsetShadowClip::ToBorderShape);
        assert_eq!(clipped.paths.len(), 1); assert_eq!(clipped.clips.len(), 1);
        let mut unclipped = RecordingSink::default();
        paint_box_shadows(&mut unclipped, rect(0.0, 0.0, 100.0, 50.0), [10.0; 4], [CornerShape::Round; 4], &[plain], super::OutsetShadowClip::Unclipped);
        assert_eq!(unclipped.paths.len(), 1); assert!(unclipped.clips.is_empty());
    }
    #[test]
    fn spread_radii_clamp_overlapping_border_radii_first() {
        let bounds = rect(0.0, 0.0, 100.0, 50.0);
        let spread = super::spread_shadow_radii([CornerRadius::new(80.0, 40.0); 4], bounds, 10.0);
        assert_close(spread[0].rx, 60.0); assert_close(spread[0].ry, 35.0);
    }
    #[test]
    fn collapsed_bands_split_odd_widths_toward_the_lower_pixel() {
        assert_eq!(super::snapped_collapsed_band(8.5, 0.0, 25.0, 10.0), rect(8.0, 0.0, 25.0, 10.0));
        assert_eq!(super::snapped_collapsed_band(9.0, 0.5, 24.0, 5.0), rect(9.0, 0.0, 24.0, 5.0));
        assert_eq!(super::snapped_collapsed_band(19.656, 0.0, 3.0, 9.4), rect(20.0, 0.0, 3.0, 9.0));
    }
    fn collapsed_edge(width: f32, color: Rgba8, side: u8) -> CollapsedCandidate {
        CollapsedCandidate {
            edge: CollapsedEdge { width, style: BorderStyleKind::Solid, hidden: false, color, side },
            elem: 5,
            order: 0,
        }
    }
    fn assert_painted_paths(sink: &RecordingSink, expected: &[(Rgba8, (f32, f32, f32, f32))]) {
        assert_eq!(sink.paths.len(), expected.len());
        for (index, (color, bounds)) in expected.iter().enumerate() {
            let (path, got_color) = &sink.paths[index];
            assert_eq!(got_color, color, "path {index} color");
            let b = path.bounding_box();
            assert_close(b.x0 as f32, bounds.0);
            assert_close(b.y0 as f32, bounds.1);
            assert_close((b.x1 - b.x0) as f32, bounds.2);
            assert_close((b.y1 - b.y0) as f32, bounds.3);
        }
    }
    #[test]
    fn collapsed_border_corners_follow_width_then_side_order() {
        let blue = Rgba8::new(0, 0, 255, 255);
        let green = Rgba8::new(0, 128, 0, 255);
        let purple = Rgba8::new(128, 0, 128, 255);
        let orange = Rgba8::new(255, 165, 0, 255);
        let yellow = Rgba8::new(255, 255, 0, 255);
        let cyan = Rgba8::new(0, 255, 255, 255);
        let pink = Rgba8::new(255, 192, 203, 255);
        let fuchsia = Rgba8::new(255, 0, 255, 255);
        let black = Rgba8::new(0, 0, 0, 255);
        let gray = Rgba8::new(128, 128, 128, 255);
        let olive = Rgba8::new(128, 128, 0, 255);
        let maroon = Rgba8::new(128, 0, 0, 255);
        let mut h = vec![super::EMPTY_COLLAPSED_CANDIDATE; 6];
        let mut v = vec![super::EMPTY_COLLAPSED_CANDIDATE; 6];
        h[0] = collapsed_edge(20.0, blue, 0);
        h[1] = collapsed_edge(20.0, yellow, 0);
        h[2] = collapsed_edge(20.0, purple, 2);
        h[3] = collapsed_edge(20.0, pink, 2);
        h[4] = collapsed_edge(20.0, black, 2);
        h[5] = collapsed_edge(20.0, maroon, 2);
        v[0] = collapsed_edge(20.0, orange, 3);
        v[1] = collapsed_edge(20.0, green, 1);
        v[2] = collapsed_edge(20.0, cyan, 1);
        v[3] = collapsed_edge(20.0, gray, 3);
        v[4] = collapsed_edge(20.0, fuchsia, 1);
        v[5] = collapsed_edge(20.0, olive, 1);
        let xs = [10.0, 50.0, 90.0];
        let ys = [10.0, 50.0, 90.0];
        let origin = PhysicalPoint { x: 0.0, y: 0.0 };
        let mut ltr = RecordingSink::default();
        paint_collapsed_edges(&mut ltr, &h, &v, &xs, &ys, origin, 2, 2, false, 0, 2);
        assert_painted_paths(&ltr, &[
            (orange, (0.0, 0.0, 20.0, 60.0)),
            (gray, (0.0, 40.0, 20.0, 60.0)),
            (blue, (0.0, 0.0, 60.0, 20.0)),
            (yellow, (60.0, 0.0, 40.0, 20.0)),
            (green, (40.0, 0.0, 20.0, 60.0)),
            (cyan, (80.0, 0.0, 20.0, 60.0)),
            (fuchsia, (40.0, 40.0, 20.0, 60.0)),
            (olive, (80.0, 40.0, 20.0, 60.0)),
            (purple, (0.0, 40.0, 60.0, 20.0)),
            (pink, (60.0, 40.0, 40.0, 20.0)),
            (black, (0.0, 80.0, 60.0, 20.0)),
            (maroon, (60.0, 80.0, 40.0, 20.0)),
        ]);
        let mut rtl = RecordingSink::default();
        paint_collapsed_edges(&mut rtl, &h, &v, &xs, &ys, origin, 2, 2, true, 0, 2);
        assert_painted_paths(&rtl, &[
            (green, (40.0, 0.0, 20.0, 60.0)),
            (cyan, (80.0, 0.0, 20.0, 60.0)),
            (fuchsia, (40.0, 40.0, 20.0, 60.0)),
            (olive, (80.0, 40.0, 20.0, 60.0)),
            (blue, (0.0, 0.0, 40.0, 20.0)),
            (yellow, (40.0, 0.0, 60.0, 20.0)),
            (orange, (0.0, 0.0, 20.0, 60.0)),
            (gray, (0.0, 40.0, 20.0, 60.0)),
            (purple, (0.0, 40.0, 40.0, 20.0)),
            (pink, (40.0, 40.0, 60.0, 20.0)),
            (black, (0.0, 80.0, 40.0, 20.0)),
            (maroon, (40.0, 80.0, 60.0, 20.0)),
        ]);
    }
    #[test]
    fn shaped_contour_caps_points_and_charges_budget() {
        let bounds = rect(0.0, 0.0, 1.0e9, 1.0e9);
        let radii = [CornerRadius::new(5.0e8, 5.0e8); 4];
        let shapes = [CornerShape::Superellipse(2.0); 4];
        let path = super::build_shaped_contour(bounds, radii, shapes, PhysicalEdges::default());
        assert!(path.elements().len() <= super::MAX_CONTOUR_POINTS + 2, "got {}", path.elements().len());
        let mut budget = Some(16u64);
        let mut capped = BezPath::new();
        super::build_shaped_contour_into_metered(bounds, radii, shapes, PhysicalEdges::default(), &mut capped, &mut budget);
        assert_eq!(budget, Some(0));
        assert!(capped.elements().len() <= 18, "got {}", capped.elements().len());
    }
    #[test]
    fn box_shadow_paint_caps_layer_count() {
        let cap = crate::DEFAULT_MAX_LAYERS as usize;
        let plain = shadow(Rgba8::new(255, 0, 0, 255), 0.0, 0.0, false);
        let list = vec![plain; cap + 32];
        let sink = shadows(CornerShape::Round, &list);
        assert_eq!(sink.paths.len(), cap);
    }
}
