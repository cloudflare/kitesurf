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
    in_range.then(|| match fill {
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
                let zero = rx == 0.0 && ry.map_or(true, |value| value == 0.0);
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
mod tests {
    use super::*;
    use crate::sand_style::test_support::{stylo, with_sand};
    use kurbo::PathEl;
    use style::values::computed::Length as StyloLength;

    const RECTS: [PhysicalRect; 4] = [
        PhysicalRect {
            x: 10.0,
            y: 20.0,
            width: 200.0,
            height: 100.0,
        },
        PhysicalRect {
            x: 15.0,
            y: 25.0,
            width: 190.0,
            height: 90.0,
        },
        PhysicalRect {
            x: 20.0,
            y: 30.0,
            width: 180.0,
            height: 80.0,
        },
        PhysicalRect {
            x: 5.0,
            y: 15.0,
            width: 210.0,
            height: 110.0,
        },
    ];
    const RADII: [CornerRadius; 4] = [CornerRadius::new(8.0, 6.0); 4];
    const BORDER: PhysicalEdges = PhysicalEdges {
        top: 2.0,
        right: 3.0,
        bottom: 4.0,
        left: 5.0,
    };
    const PADDING: PhysicalEdges = PhysicalEdges {
        top: 1.0,
        right: 2.0,
        bottom: 3.0,
        left: 4.0,
    };

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() <= 1e-3
    }

    fn rect_values(r: &PhysicalRect, out: &mut Vec<f64>) {
        out.extend([r.x, r.y, r.width, r.height].map(f64::from));
    }

    fn signature(shape: &ClipShape) -> (u8, Vec<f64>) {
        let mut out = Vec::new();
        let tag = match shape {
            ClipShape::Rect(r) => {
                rect_values(r, &mut out);
                0
            }
            ClipShape::RoundedRect { rect, radii } => {
                rect_values(rect, &mut out);
                out.extend(radii.iter().map(|v| f64::from(*v)));
                1
            }
            ClipShape::RoundedRectElliptical { rect, radii } => {
                rect_values(rect, &mut out);
                for c in radii {
                    out.extend([f64::from(c.rx), f64::from(c.ry)]);
                }
                2
            }
            ClipShape::Path(path) | ClipShape::EvenOddPath(path) => {
                for el in path.elements() {
                    match *el {
                        PathEl::MoveTo(p) => {
                            out.push(0.0);
                            out.extend([p.x, p.y]);
                        }
                        PathEl::LineTo(p) => {
                            out.push(1.0);
                            out.extend([p.x, p.y]);
                        }
                        PathEl::QuadTo(c, p) => {
                            out.push(2.0);
                            out.extend([c.x, c.y, p.x, p.y]);
                        }
                        PathEl::CurveTo(a, b, p) => {
                            out.push(3.0);
                            out.extend([a.x, a.y, b.x, b.y, p.x, p.y]);
                        }
                        PathEl::ClosePath => out.push(4.0),
                    }
                }
                u8::from(matches!(shape, ClipShape::EvenOddPath(_))) + 3
            }
        };
        (tag, out)
    }

    fn close_shape(a: &ClipShape, b: &ClipShape) -> bool {
        let (ta, va) = signature(a);
        let (tb, vb) = signature(b);
        ta == tb
            && va.len() == vb.len()
            && va.iter().zip(&vb).all(|(x, y)| close(*x as f32, *y as f32))
    }

    fn sand_clip(decls: &str) -> Option<ClipShape> {
        let declarations = format!("clip-path: {decls}");
        with_sand(&declarations, |pool, style| {
            let [border_rect, padding_rect, content_rect, margin_rect] = RECTS;
            extract_clip_path(
                pool,
                style,
                border_rect,
                padding_rect,
                content_rect,
                margin_rect,
                RADII,
                BORDER,
                PADDING,
            )
        })
    }

    fn stylo_clip(decls: &str) -> Option<ClipShape> {
        let declarations = format!("clip-path: {decls}");
        let (_doc, cv) = stylo(&declarations);
        let [border_rect, padding_rect, content_rect, margin_rect] = RECTS;
        crate::style_extract::extract_clip_path(
            &cv,
            border_rect,
            padding_rect,
            content_rect,
            margin_rect,
            RADII,
            BORDER,
            PADDING,
        )
    }

    const CLIP_CASES: &str = "\
none | url(#id) | border-box | padding-box | content-box | margin-box | fill-box | stroke-box | view-box
inset(10px 20px 30px 40px) | inset(10% 5px calc(10px + 5%) 0) | inset(10px round 4px)
inset(10px round 4px 6px / 8px 10px) | inset(10px round 50%) | inset(10px) padding-box
inset(calc(5% + 3px) 10px round calc(2px + 1%) 3px / 4px)
circle(40px at 20px 30px) | circle(closest-side at 50% 50%) | circle(farthest-corner at 10% 20%)
circle() | circle(calc(10px + 5%) at right bottom) | circle(50%) content-box
ellipse(30px 20px at 50% 40%) | ellipse(closest-side farthest-side at 25% 75%) | ellipse()
polygon(0% 0%, 100% 0%, 50% 100%) | polygon(evenodd, 10px 10px, 50% 10px, 50% 80px)
polygon(0 0, 50px 0) | polygon(0 0, 20% 0, 20% 20%) padding-box
path('M 10 10 L 90 10 L 50 90 Z')
path(evenodd, 'M 0 0 H 50 V 40 h -20 v -10 q 5 5 10 0 t 10 0 c 5 5 10 10 15 5 s 5 -10 10 -5 z')
path('M0 0 A 20 30 45 0 1 60 60 a 10 10 0 1 0 20 20') | path('M0 0 Q 10 20 30 0 T 60 0')
path('M0 0 A 0 0 0 0 0 10 10') | path('m 10 10 l 20 0 h 10 v 10')
shape(nonzero from 0 0, line to 100% 0, line to 50% 100%, close)
shape(from 10px 10px, move by 10% 10%, hline by 20px, vline to 80%)
shape(from 0 0, curve to 50% 50% with 10% 20% / 30% 40%, curve by 10 10 with 5 5)
shape(from 0 0, smooth to 80% 80% with 10 10, smooth by 10 10)
shape(from 0 0, arc to 50% 50% of 20% 30% cw large rotate 45deg, arc by 10 10 of 5 5)";

    #[test]
    fn clip_path_matches_stylo() {
        for decls in CLIP_CASES.split('|').map(str::trim) {
            let sand = sand_clip(decls);
            let stylo = stylo_clip(decls);
            match (&sand, &stylo) {
                (Some(a), Some(b)) => assert!(
                    close_shape(a, b),
                    "clip-path: {decls}\n sand={a:?}\n stylo={b:?}"
                ),
                (None, None) => {}
                _ => panic!("clip-path: {decls}\n sand={sand:?}\n stylo={stylo:?}"),
            }
        }
    }

    #[test]
    fn smooth_after_zero_radius_arc() {
        let shape = sand_clip("path('M 40 40 a 0 0 0 0 0 10 10 S 20 20 30 0')").expect("clip path");
        let mut expected = BezPath::new();
        expected.move_to((50.0, 60.0));
        expected.curve_to((60.0, 70.0), (60.0, 70.0), (60.0, 70.0));
        expected.curve_to((60.0, 70.0), (30.0, 40.0), (40.0, 20.0));
        assert!(
            close_shape(&shape, &ClipShape::Path(expected)),
            "unexpected path: {shape:?}"
        );
    }

    const POSITION_CASES: &str = "\
| left top | 10px 20% | center bottom | right 10px bottom 20% | calc(10px + 5%) calc(20% - 4px)";

    #[test]
    fn object_position_matches_stylo() {
        for decls in POSITION_CASES.split('|').map(str::trim) {
            let declarations = if decls.is_empty() {
                String::new()
            } else {
                format!("object-position: {decls}")
            };
            let sand = with_sand(&declarations, |pool, style| {
                extract_object_position(pool, style, 200.0, 100.0)
            });
            let (_doc, cv) = stylo(&declarations);
            let [x, y] = crate::style_extract::extract_object_position(&cv);
            let expected = [
                x.resolve(StyloLength::new(200.0)).px(),
                y.resolve(StyloLength::new(100.0)).px(),
            ];
            assert!(
                close(sand[0], expected[0]) && close(sand[1], expected[1]),
                "{decls}: sand={sand:?} stylo={expected:?}"
            );
        }
    }
}
