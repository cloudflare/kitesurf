// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `clip-path` and `object-position` from a Sand computed style.

use kurbo::{BezPath, PathEl, Point};
use sand::computed::shapes::{
    BorderRadius, ClipPathSpec, ControlReference as SandReference, FillRule, GeometryBox,
    ShapeCommand, ShapeControl, ShapeRadius,
};
use sand::computed::{LengthPct, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};

use super::resolve_length;
use crate::borders_shadows::CornerRadius;
use crate::ClipShape;

fn corner_radius(
    pool: &StylePool,
    width: LengthPct,
    height: LengthPct,
    rect: PhysicalRect,
) -> CornerRadius {
    let rx = resolve_length(pool, width, rect.width);
    let ry = resolve_length(pool, height, rect.height);
    let finite = |value: f32| {
        if value.is_finite() {
            value.max(0.0)
        } else {
            0.0
        }
    };
    CornerRadius::new(finite(rx), finite(ry))
}

fn inset_clip(
    pool: &StylePool,
    edges: &[LengthPct; 4],
    round: Option<&BorderRadius>,
    rect: PhysicalRect,
) -> ClipShape {
    let top = resolve_length(pool, edges[0], rect.height);
    let right = resolve_length(pool, edges[1], rect.width);
    let bottom = resolve_length(pool, edges[2], rect.height);
    let left = resolve_length(pool, edges[3], rect.width);
    let inner = PhysicalRect {
        x: rect.x + left,
        y: rect.y + top,
        width: (rect.width - left - right).max(0.0),
        height: (rect.height - top - bottom).max(0.0),
    };
    let radii = match round {
        None => [CornerRadius::ZERO; 4],
        Some(round) => [0, 1, 2, 3]
            .map(|index| corner_radius(pool, round.widths[index], round.heights[index], rect)),
    };
    crate::style_extract::rounded_clip_shape(inner, radii)
}

fn shape_center(
    pool: &StylePool,
    position: Option<(LengthPct, LengthPct)>,
    rect: PhysicalRect,
) -> [f32; 2] {
    match position {
        None => [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5],
        Some((x, y)) => [
            rect.x + resolve_length(pool, x, rect.width),
            rect.y + resolve_length(pool, y, rect.height),
        ],
    }
}

fn corner_distances(center: [f32; 2], rect: PhysicalRect) -> [f32; 4] {
    let corners = [
        (rect.x, rect.y),
        (rect.x + rect.width, rect.y),
        (rect.x + rect.width, rect.y + rect.height),
        (rect.x, rect.y + rect.height),
    ];
    corners.map(|(x, y)| (x - center[0]).hypot(y - center[1]))
}

fn resolve_radius(
    pool: &StylePool,
    radius: ShapeRadius,
    reference: f32,
    center: [f32; 2],
    rect: PhysicalRect,
) -> f32 {
    match radius {
        ShapeRadius::Length(value) => resolve_length(pool, value, reference).max(0.0),
        ShapeRadius::ClosestSide | ShapeRadius::FarthestSide => {
            let cx = center[0] - rect.x;
            let cy = center[1] - rect.y;
            let sides = [cx, rect.width - cx, cy, rect.height - cy];
            let extent = if matches!(radius, ShapeRadius::ClosestSide) {
                sides.into_iter().fold(f32::INFINITY, f32::min)
            } else {
                sides.into_iter().fold(f32::NEG_INFINITY, f32::max)
            };
            extent.max(0.0)
        }
        ShapeRadius::ClosestCorner | ShapeRadius::FarthestCorner => {
            let distances = corner_distances(center, rect);
            if matches!(radius, ShapeRadius::ClosestCorner) {
                distances.into_iter().fold(f32::INFINITY, f32::min)
            } else {
                distances.into_iter().fold(0.0_f32, f32::max)
            }
        }
    }
}

fn resolve_ellipse_radius(
    pool: &StylePool,
    radius: ShapeRadius,
    reference: f32,
    center: [f32; 2],
    rect: PhysicalRect,
    horizontal: bool,
) -> f32 {
    match radius {
        ShapeRadius::Length(value) => resolve_length(pool, value, reference).max(0.0),
        ShapeRadius::ClosestSide | ShapeRadius::FarthestSide => {
            let offset = if horizontal {
                center[0] - rect.x
            } else {
                center[1] - rect.y
            };
            let extent = if horizontal { rect.width } else { rect.height };
            let distance = if matches!(radius, ShapeRadius::ClosestSide) {
                offset.min(extent - offset)
            } else {
                offset.max(extent - offset)
            };
            distance.max(0.0)
        }
        ShapeRadius::ClosestCorner | ShapeRadius::FarthestCorner => {
            resolve_radius(pool, radius, reference, center, rect)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn append_svg_arc(
    path: &mut BezPath,
    from: (f64, f64),
    to: (f64, f64),
    rx: f64,
    ry: f64,
    x_rotation: f64,
    large_arc: bool,
    sweep: bool,
) {
    let arc = kurbo::SvgArc {
        from: Point::new(from.0, from.1),
        to: Point::new(to.0, to.1),
        radii: kurbo::Vec2::new(rx, ry),
        x_rotation,
        large_arc,
        sweep,
    };
    match kurbo::Arc::from_svg_arc(&arc) {
        Some(arc) => arc.to_cubic_beziers(0.25, |c1, c2, p| path.curve_to(c1, c2, p)),
        None => {
            path.line_to(to);
        }
    }
}

/// Curves with coordinates beyond this make kurbo's 0.25px flattening subdivide without bound.
const MAX_CLIP_CURVE_COORD: f64 = 1e6;

fn clip_path_shape(path: BezPath, fill: FillRule) -> Option<ClipShape> {
    let is_curve = |el: &PathEl| matches!(el, PathEl::QuadTo(..) | PathEl::CurveTo(..));
    let limit = if path.elements().iter().any(is_curve) {
        MAX_CLIP_CURVE_COORD
    } else {
        f64::MAX
    };
    let ok = |p: Point| p.x.abs() <= limit && p.y.abs() <= limit;
    let in_range = path.elements().iter().all(|el| match el {
        PathEl::MoveTo(p) | PathEl::LineTo(p) => ok(*p),
        PathEl::QuadTo(c, p) => ok(*c) && ok(*p),
        PathEl::CurveTo(a, b, p) => ok(*a) && ok(*b) && ok(*p),
        PathEl::ClosePath => true,
    });
    if !in_range {
        return None;
    }
    Some(match fill {
        FillRule::Nonzero => ClipShape::Path(path),
        FillRule::Evenodd => ClipShape::EvenOddPath(path),
    })
}

fn empty_clip(rect: PhysicalRect) -> ClipShape {
    ClipShape::Rect(PhysicalRect {
        x: rect.x,
        y: rect.y,
        width: 0.0,
        height: 0.0,
    })
}

fn polygon_clip(
    pool: &StylePool,
    fill: FillRule,
    points: &[(LengthPct, LengthPct)],
    rect: PhysicalRect,
) -> ClipShape {
    if points.len() < 3 {
        return empty_clip(rect);
    }
    let mut path = BezPath::new();
    for (index, (x, y)) in points.iter().enumerate() {
        let x = rect.x + resolve_length(pool, *x, rect.width);
        let y = rect.y + resolve_length(pool, *y, rect.height);
        let point = Point::new(f64::from(x), f64::from(y));
        if index == 0 {
            path.move_to(point);
        } else {
            path.line_to(point);
        }
    }
    path.close_path();
    clip_path_shape(path, fill).unwrap_or_else(|| empty_clip(rect))
}

fn endpoint(
    pool: &StylePool,
    abs: bool,
    x: LengthPct,
    y: LengthPct,
    rect: PhysicalRect,
    current: (f64, f64),
) -> (f64, f64) {
    let x = f64::from(resolve_length(pool, x, rect.width));
    let y = f64::from(resolve_length(pool, y, rect.height));
    if abs {
        (f64::from(rect.x) + x, f64::from(rect.y) + y)
    } else {
        (current.0 + x, current.1 + y)
    }
}

fn axis(
    pool: &StylePool,
    abs: bool,
    value: LengthPct,
    origin: f32,
    basis: f32,
    current: f64,
) -> f64 {
    let value = f64::from(resolve_length(pool, value, basis));
    if abs {
        f64::from(origin) + value
    } else {
        current + value
    }
}

fn control(
    pool: &StylePool,
    point: &ShapeControl,
    rect: PhysicalRect,
    current: (f64, f64),
    end: (f64, f64),
) -> (f64, f64) {
    match point {
        ShapeControl::Absolute(x, y) => (
            f64::from(rect.x) + f64::from(resolve_length(pool, *x, rect.width)),
            f64::from(rect.y) + f64::from(resolve_length(pool, *y, rect.height)),
        ),
        ShapeControl::Relative(x, y, reference) => {
            let base = match reference {
                SandReference::Start => current,
                SandReference::End => end,
                SandReference::Origin => (f64::from(rect.x), f64::from(rect.y)),
            };
            (
                base.0 + f64::from(resolve_length(pool, *x, rect.width)),
                base.1 + f64::from(resolve_length(pool, *y, rect.height)),
            )
        }
    }
}

fn mirrored(control: (f64, f64), about: (f64, f64)) -> (f64, f64) {
    (2.0 * about.0 - control.0, 2.0 * about.1 - control.1)
}

fn quad_controls(
    start: (f64, f64),
    control: (f64, f64),
    end: (f64, f64),
) -> ((f64, f64), (f64, f64)) {
    let c1 = (
        start.0 + 2.0 * (control.0 - start.0) / 3.0,
        start.1 + 2.0 * (control.1 - start.1) / 3.0,
    );
    let c2 = (
        end.0 + 2.0 * (control.0 - end.0) / 3.0,
        end.1 + 2.0 * (control.1 - end.1) / 3.0,
    );
    (c1, c2)
}

enum LastCurve {
    None,
    Cubic((f64, f64)),
    Quad((f64, f64)),
}

fn commands_to_clip(
    pool: &StylePool,
    commands: &[ShapeCommand],
    rect: PhysicalRect,
    is_path: bool,
) -> Option<BezPath> {
    let mut out = BezPath::new();
    let mut current = (0.0, 0.0);
    let mut start = (0.0, 0.0);
    let mut last = LastCurve::None;
    let diagonal = ((rect.width * rect.width + rect.height * rect.height) * 0.5).sqrt();
    for command in commands {
        let mut curve = LastCurve::None;
        match command {
            ShapeCommand::Move(abs, x, y) => {
                current = endpoint(pool, *abs, *x, *y, rect, current);
                start = current;
                out.move_to(current);
            }
            ShapeCommand::Line(abs, x, y) => {
                current = endpoint(pool, *abs, *x, *y, rect, current);
                out.line_to(current);
            }
            ShapeCommand::HLine(abs, x) => {
                current.0 = axis(pool, *abs, *x, rect.x, rect.width, current.0);
                out.line_to(current);
            }
            ShapeCommand::VLine(abs, y) => {
                current.1 = axis(pool, *abs, *y, rect.y, rect.height, current.1);
                out.line_to(current);
            }
            ShapeCommand::CubicCurve(abs, x, y, c1, c2) => {
                let end = endpoint(pool, *abs, *x, *y, rect, current);
                let c1 = control(pool, c1, rect, current, end);
                let c2 = control(pool, c2, rect, current, end);
                out.curve_to(c1, c2, end);
                current = end;
                curve = LastCurve::Cubic(c2);
            }
            ShapeCommand::QuadCurve(abs, x, y, c) => {
                let end = endpoint(pool, *abs, *x, *y, rect, current);
                let control = control(pool, c, rect, current, end);
                let (c1, c2) = quad_controls(current, control, end);
                out.curve_to(c1, c2, end);
                current = end;
                curve = LastCurve::Quad(control);
            }
            ShapeCommand::SmoothCubic(abs, x, y, c) => {
                let end = endpoint(pool, *abs, *x, *y, rect, current);
                let c1 = match last {
                    LastCurve::Cubic(control) => mirrored(control, current),
                    _ => current,
                };
                let c2 = control(pool, c, rect, current, end);
                out.curve_to(c1, c2, end);
                current = end;
                curve = LastCurve::Cubic(c2);
            }
            ShapeCommand::SmoothQuad(abs, x, y) => {
                let end = endpoint(pool, *abs, *x, *y, rect, current);
                let control = match last {
                    LastCurve::Quad(control) => mirrored(control, current),
                    _ => current,
                };
                let (c1, c2) = quad_controls(current, control, end);
                out.curve_to(c1, c2, end);
                current = end;
                curve = LastCurve::Quad(control);
            }
            ShapeCommand::Arc(abs, x, y, rx, ry, cw, large, rotate) => {
                let end = endpoint(pool, *abs, *x, *y, rect, current);
                let (rx, ry) = arc_radii(pool, *rx, *ry, diagonal, is_path);
                let zero = rx == 0.0 && ry.is_none_or(|value| value == 0.0);
                if is_path && zero {
                    let hx = resolve_length(pool, *x, rect.width);
                    let vy = resolve_length(pool, *y, rect.height);
                    let absolute = (
                        f64::from(rect.x) + f64::from(hx),
                        f64::from(rect.y) + f64::from(vy),
                    );
                    out.curve_to(absolute, absolute, end);
                } else {
                    let radius_y = ry.map_or(f64::from(rx), f64::from);
                    append_svg_arc(
                        &mut out,
                        current,
                        end,
                        f64::from(rx),
                        radius_y,
                        f64::from(*rotate).to_radians(),
                        *large,
                        *cw,
                    );
                }
                current = end;
            }
            ShapeCommand::Close => {
                out.close_path();
                current = start;
            }
        }
        last = curve;
    }
    (!out.elements().is_empty()).then_some(out)
}

fn arc_radii(
    pool: &StylePool,
    rx: LengthPct,
    ry: Option<LengthPct>,
    diagonal: f32,
    is_path: bool,
) -> (f32, Option<f32>) {
    let scale = |value| {
        let value = resolve_length(pool, value, diagonal);
        if is_path {
            value.abs()
        } else {
            value
        }
    };
    (scale(rx), ry.map(scale))
}

fn path_clip(
    pool: &StylePool,
    fill: FillRule,
    commands: &[ShapeCommand],
    rect: PhysicalRect,
    is_path: bool,
) -> ClipShape {
    match commands_to_clip(pool, commands, rect, is_path) {
        Some(path) => clip_path_shape(path, fill).unwrap_or_else(|| empty_clip(rect)),
        None => empty_clip(rect),
    }
}

fn shape_to_clip(pool: &StylePool, shape: &ClipPathSpec, rect: PhysicalRect) -> Option<ClipShape> {
    match shape {
        ClipPathSpec::None | ClipPathSpec::Url(_) | ClipPathSpec::Box(_) => None,
        ClipPathSpec::Inset { edges, round, .. } => {
            Some(inset_clip(pool, edges, round.as_ref(), rect))
        }
        ClipPathSpec::Circle {
            radius, position, ..
        } => {
            let diagonal = ((rect.width * rect.width + rect.height * rect.height) * 0.5).sqrt();
            let center = shape_center(pool, *position, rect);
            let radius = resolve_radius(pool, *radius, diagonal, center, rect);
            if radius <= 0.0 || !radius.is_finite() {
                return Some(empty_clip(rect));
            }
            Some(ClipShape::RoundedRect {
                rect: PhysicalRect {
                    x: center[0] - radius,
                    y: center[1] - radius,
                    width: radius * 2.0,
                    height: radius * 2.0,
                },
                radii: [radius; 4],
            })
        }
        ClipPathSpec::Ellipse {
            rx, ry, position, ..
        } => {
            let center = shape_center(pool, *position, rect);
            let rx = resolve_ellipse_radius(pool, *rx, rect.width, center, rect, true);
            let ry = resolve_ellipse_radius(pool, *ry, rect.height, center, rect, false);
            if rx <= 0.0 || ry <= 0.0 || !rx.is_finite() || !ry.is_finite() {
                return Some(empty_clip(rect));
            }
            Some(ClipShape::RoundedRectElliptical {
                rect: PhysicalRect {
                    x: center[0] - rx,
                    y: center[1] - ry,
                    width: rx * 2.0,
                    height: ry * 2.0,
                },
                radii: [CornerRadius::new(rx, ry); 4],
            })
        }
        ClipPathSpec::Polygon { fill, points, .. } => Some(polygon_clip(pool, *fill, points, rect)),
        ClipPathSpec::Path { fill, commands, .. } => {
            Some(path_clip(pool, *fill, commands, rect, true))
        }
        ClipPathSpec::Shape { fill, commands, .. } => {
            Some(path_clip(pool, *fill, commands, rect, false))
        }
    }
}

fn geometry_box_rect(
    box_: Option<GeometryBox>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    margin_rect: PhysicalRect,
) -> PhysicalRect {
    match box_ {
        None
        | Some(
            GeometryBox::StrokeBox
            | GeometryBox::ViewBox
            | GeometryBox::BorderBox
            | GeometryBox::HalfBorderBox,
        ) => border_rect,
        Some(GeometryBox::FillBox | GeometryBox::ContentBox) => content_rect,
        Some(GeometryBox::PaddingBox) => padding_rect,
        Some(GeometryBox::MarginBox) => margin_rect,
    }
}

/// Extract the clip shape of `style` against the element's four boxes and radii.
#[allow(clippy::too_many_arguments)]
pub fn extract_clip_path(
    pool: &StylePool,
    style: StyleId,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    margin_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
) -> Option<ClipShape> {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let effects = pool.effects(paint.effects);
    let spec = effects.clip_path.as_ref()?;
    match spec {
        ClipPathSpec::None | ClipPathSpec::Url(_) => None,
        ClipPathSpec::Box(box_kind) => {
            let shape = match box_kind {
                GeometryBox::PaddingBox => crate::style_extract::rounded_clip_shape(
                    padding_rect,
                    crate::style_extract::inset_radii(radii, border, padding, false),
                ),
                GeometryBox::ContentBox => crate::style_extract::rounded_clip_shape(
                    content_rect,
                    crate::style_extract::inset_radii(radii, border, padding, true),
                ),
                GeometryBox::MarginBox => {
                    crate::style_extract::rounded_clip_shape(margin_rect, [CornerRadius::ZERO; 4])
                }
                _ => crate::style_extract::rounded_clip_shape(border_rect, radii),
            };
            Some(shape)
        }
        ClipPathSpec::Inset { box_, .. }
        | ClipPathSpec::Circle { box_, .. }
        | ClipPathSpec::Ellipse { box_, .. }
        | ClipPathSpec::Polygon { box_, .. }
        | ClipPathSpec::Path { box_, .. }
        | ClipPathSpec::Shape { box_, .. } => {
            let rect =
                geometry_box_rect(*box_, border_rect, padding_rect, content_rect, margin_rect);
            shape_to_clip(pool, spec, rect)
        }
    }
}

/// `object-position` resolved to offsets against `width` and `height`.
pub fn extract_object_position(
    pool: &StylePool,
    style: StyleId,
    width: f32,
    height: f32,
) -> [f32; 2] {
    let box_ = pool.get(style);
    let (x, y) = match pool.ext_value(box_.ext, PropertyId::ObjectPosition) {
        Some(ExtValue::List { items, .. }) => match items.as_ref() {
            [ExtValue::LengthPct(x), ExtValue::LengthPct(y)] => (*x, *y),
            _ => (LengthPct::Pct(50.0), LengthPct::Pct(50.0)),
        },
        _ => (LengthPct::Pct(50.0), LengthPct::Pct(50.0)),
    };
    [
        resolve_length(pool, x, width),
        resolve_length(pool, y, height),
    ]
}

#[cfg(test)]
mod tests;
