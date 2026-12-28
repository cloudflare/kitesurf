// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The outlines of SVG shapes, read from their attributes as drawing reads them. They need no
//! layout, so a path that is in no document has a length too.

use std::f64::consts::FRAC_PI_2;
use std::rc::Rc;

use kurbo::{
    Arc, BezPath, Cap, Ellipse, Join, ParamCurve as _, ParamCurveArclen as _, Point, Rect,
    Shape as _, Stroke, StrokeOpts, Vec2,
};
use usvg::svgtypes::PointsParser;
use wave_dom::NodeId;

use super::Reader;
use crate::paint::canvas2d::path_contains_point;
use crate::paint::wave_sink::usvg_path_to_bez;

const ACCURACY: f64 = 1e-3;

/// The outline of the last `<path>` whose length was read, with the lengths of its segments.
/// Animations read many points of one path, and most of the cost is the same for all of them.
#[derive(Default)]
pub(crate) struct MeasuredPath {
    data: String,
    outline: BezPath,
    lengths: Vec<f64>,
}

impl MeasuredPath {
    fn new(data: &str, outline: BezPath) -> Self {
        let lengths = outline.segments().map(|segment| segment.arclen(ACCURACY));
        Self {
            data: data.to_string(),
            lengths: lengths.collect(),
            outline,
        }
    }

    pub(super) fn length(&self) -> f64 {
        self.lengths.iter().sum()
    }

    /// The point `distance` along the outline, or the end that is nearest to it. A segment without
    /// length has no point to divide it at.
    pub(super) fn point_at(&self, distance: f64) -> Option<Point> {
        let mut rest = distance.max(0.0);
        let mut end = None;
        for (segment, &length) in self.outline.segments().zip(&self.lengths) {
            if length > 0.0 && rest <= length {
                return Some(segment.eval(segment.inv_arclen(rest, ACCURACY)));
            }
            rest -= length;
            end = Some(segment.end());
        }
        end
    }
}

/// Add a line to the point `turn` quarters around an ellipse, and the next quarter of it.
/// Whole quarters end at the extremes of the ellipse, which keeps its bounds exact.
fn add_quarter(outline: &mut BezPath, center: Point, radii: Vec2, turn: i32) {
    let angle = FRAC_PI_2 * f64::from(turn);
    outline.line_to(center + Vec2::new(radii.x * angle.cos(), radii.y * angle.sin()));
    if radii != Vec2::ZERO {
        let quarter = Arc::new(center, radii, angle, FRAC_PI_2, 0.0);
        // A tolerance relative to the radius keeps a huge radius from asking for endless curves.
        let accuracy = (radii.x.max(radii.y) * 1e-6).max(ACCURACY);
        quarter.to_cubic_beziers(accuracy, |a, b, end| outline.curve_to(a, b, end));
    }
}

pub(super) fn ellipse_outline(center: Point, radii: Vec2) -> BezPath {
    let mut outline = BezPath::new();
    outline.move_to(center + Vec2::new(radii.x, 0.0));
    (0..4).for_each(|turn| add_quarter(&mut outline, center, radii, turn));
    outline.close_path();
    outline
}

fn rect_outline(bounds: Rect, radii: Vec2) -> BezPath {
    let inner = bounds.inflate(-radii.x, -radii.y);
    let mut outline = BezPath::new();
    outline.move_to((inner.x0, bounds.y0));
    add_quarter(&mut outline, Point::new(inner.x1, inner.y0), radii, -1);
    add_quarter(&mut outline, Point::new(inner.x1, inner.y1), radii, 0);
    add_quarter(&mut outline, Point::new(inner.x0, inner.y1), radii, 1);
    add_quarter(&mut outline, Point::new(inner.x0, inner.y0), radii, 2);
    outline.close_path();
    outline
}

fn polyline(points: &str, is_closed: bool) -> Option<BezPath> {
    let mut points = PointsParser::from(points).map(Point::from);
    let mut outline = BezPath::new();
    outline.move_to(points.next()?);
    points.for_each(|point| outline.line_to(point));
    if is_closed {
        outline.close_path();
    }
    Some(outline)
}

impl Reader<'_> {
    /// Both radii of a rect or an ellipse, where one that is missing equals the other. A negative
    /// one counts as missing.
    fn radii(&self, node: NodeId) -> Vec2 {
        let radius = |name| self.length(node, name).filter(|radius| *radius >= 0.0);
        let (x, y) = (radius("rx"), radius("ry"));
        Vec2::new(x.or(y).unwrap_or(0.0), y.or(x).unwrap_or(0.0))
    }

    fn rect(&self, node: NodeId) -> Option<BezPath> {
        let bounds = self.frame(node)?;
        let radii = self.radii(node);
        let x = radii.x.min(bounds.width() / 2.0);
        let y = radii.y.min(bounds.height() / 2.0);
        let is_round = x > 0.0 && y > 0.0;
        let radii = if is_round {
            Vec2::new(x, y)
        } else {
            Vec2::ZERO
        };
        Some(rect_outline(bounds, radii))
    }

    /// The center and the radii of a circle or an ellipse that is not empty.
    /// `kurbo::Ellipse` cannot hold them, because it sorts the radii.
    fn ellipse(&self, node: NodeId) -> Option<(Point, Vec2)> {
        let length = |name| self.length(node, name).unwrap_or(0.0);
        let radii = match self.tag(node) {
            "circle" => Vec2::new(length("r"), length("r")),
            "ellipse" => self.radii(node),
            _ => return None,
        };
        let is_drawn = radii.x >= 0.0 && radii.y >= 0.0 && radii != Vec2::ZERO;
        is_drawn.then(|| (Point::new(length("cx"), length("cy")), radii))
    }

    /// The outline of a shape in its user space, or `None` if it has none that could be drawn.
    /// Anything else than a shape has none either.
    pub(super) fn outline(&self, node: NodeId) -> Option<BezPath> {
        let length = |name| self.length(node, name).unwrap_or(0.0);
        let points = || self.attr(node, "points").unwrap_or_default();
        match self.tag(node) {
            "rect" => self.rect(node),
            "circle" | "ellipse" => {
                let (center, radii) = self.ellipse(node)?;
                Some(ellipse_outline(center, radii))
            }
            "line" => {
                let mut outline = BezPath::new();
                outline.move_to((length("x1"), length("y1")));
                outline.line_to((length("x2"), length("y2")));
                Some(outline)
            }
            "polyline" => polyline(points(), false),
            "polygon" => polyline(points(), true),
            "path" => {
                let outline = usvg::convert_path_data(self.attr(node, "d")?)?;
                Some(usvg_path_to_bez(&outline))
            }
            _ => None,
        }
    }

    /// The outline of `node` with its lengths, which are empty for anything that is no shape.
    /// Only paths are worth keeping, and only while the page reads the same one.
    pub(super) fn measured_path(&mut self, node: NodeId) -> Rc<MeasuredPath> {
        let data = match self.tag(node) {
            "path" => self.attr(node, "d").unwrap_or_default(),
            _ => "",
        };
        if !data.is_empty() && self.path.data == data {
            return self.path.clone();
        }
        let outline = self.outline(node).unwrap_or_default();
        let measured = Rc::new(MeasuredPath::new(data, outline));
        if !data.is_empty() {
            self.path = measured.clone();
        }
        measured
    }

    pub(super) fn outline_length(&mut self, node: NodeId) -> f64 {
        match self.ellipse(node) {
            Some((center, radii)) => Ellipse::new(center, radii, 0.0).perimeter(ACCURACY),
            None => self.measured_path(node).length(),
        }
    }

    pub(super) fn fill_contains(&self, node: NodeId, point: Point) -> bool {
        let is_even_odd = self.inherited_attr(node, "fill-rule") == Some("evenodd");
        self.outline(node)
            .is_some_and(|outline| path_contains_point(&outline, point, is_even_odd))
    }

    pub(super) fn stroke_contains(&self, node: NodeId, point: Point) -> bool {
        let width = self.inherited_attr(node, "stroke-width");
        let basis = || self.percent_basis(node, "stroke-width");
        let width = width.and_then(|width| self.parse_length(node, width, basis));
        let style = Stroke::new(width.unwrap_or(1.0))
            .with_caps(Cap::Butt)
            .with_join(Join::Miter);
        self.outline(node).is_some_and(|outline| {
            let stroke = kurbo::stroke(outline, &style, &StrokeOpts::default(), ACCURACY);
            path_contains_point(&stroke, point, false)
        })
    }
}
