// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Hit testing: the element, caret, and pseudo-element at a point.

use std::panic;

use kurbo::{Affine, BezPath, Point, Shape};
use style::computed_values::pointer_events::T as PointerEvents;
use style::computed_values::visibility::T as Visibility;
use style::selector_parser::PseudoElement;
use style::values::computed::basic_shape::{BasicShape, ClipPath, ShapeRadius};
use style::values::computed::{Length, LengthPercentage, PositionOrAuto};
use style::values::generics::basic_shape::{ShapeBox, ShapeGeometryBox};
use wasm_bindgen::prelude::*;
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::{Hit, Piece, Rounded};

use crate::layout::geometry::physical_rect;
use crate::layout::scroll::{
    flat_tree_parent, has_local_name, is_display_contents, page_scroll, root_element,
};
use crate::wave_doc::WaveDoc;
use crate::{DomHandle, LayoutMode};

const MAX_ANCESTOR_DEPTH: usize = 10_000;
/// Bound on `clip-path: url()` reference nesting so cyclic references cannot run away.
const MAX_CLIP_DEPTH: u32 = 8;

pub(crate) fn viewport_point(doc: &WaveDoc, x: f32, y: f32) -> PhysicalPoint {
    let scroll = page_scroll(doc);
    PhysicalPoint {
        x: x - scroll.x,
        y: y - scroll.y,
    }
}

/// Whether a document point lies inside the viewport, which CSSOM-View defines
/// as a client-space rectangle. A document point cancels the page scroll first.
fn client_point_in_viewport(doc: &WaveDoc, x: f32, y: f32) -> bool {
    let point = viewport_point(doc, x, y);
    let viewport = doc.viewport();
    point.x >= 0.0 && point.y >= 0.0 && point.x < viewport.width && point.y < viewport.height
}

fn top_hit(doc: &WaveDoc, x: f32, y: f32) -> Option<Hit> {
    let point = viewport_point(doc, x, y);
    doc.layout.with_view(&doc.dom, |view| {
        view.hit_candidates(point).find(|hit| {
            hit.node.is_some_and(|node| {
                !clip_excludes_hit(doc, node, x, y)
                    // A pseudo-element has its own box and style, whatever its element has.
                    && (view.hit_pseudo(hit.piece).is_some()
                        || resolve_element(&doc.dom, node, true).is_some_and(|element| {
                            !is_display_contents(&doc.dom, element)
                                && !is_hit_test_transparent(&doc.dom, element)
                        }))
            })
        })
    })
}

fn top_hit_node(doc: &WaveDoc, x: f32, y: f32) -> Option<NodeId> {
    top_hit(doc, x, y)?.node
}

fn is_slot_element(doc: &Document, node: NodeId) -> bool {
    has_local_name(doc, node, "slot")
}

fn resolve_element(doc: &Document, mut id: NodeId, flat_tree_text: bool) -> Option<NodeId> {
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let links = doc.links(id)?;
        match links.kind {
            NodeKind::Element => {
                if flat_tree_text && is_slot_element(doc, id) && is_display_contents(doc, id) {
                    id = flat_tree_parent(doc, id)?;
                    continue;
                }
                return Some(id);
            }
            NodeKind::Text | NodeKind::Document => {
                id = if flat_tree_text {
                    flat_tree_parent(doc, id)?
                } else {
                    links.parent?
                };
            }
            NodeKind::ShadowRoot => {
                id = doc.shadow_root_data(id)?.host;
            }
            _ => return None,
        }
    }
    None
}

fn is_hit_test_transparent(doc: &Document, node: NodeId) -> bool {
    doc.primary_styles(node).is_some_and(|styles| {
        *styles.get_pointer_events() == PointerEvents::None
            || *styles.get_visibility() != Visibility::Visible
    })
}

fn svg_attr<'a>(doc: &'a Document, node: NodeId, name: &str) -> Option<&'a str> {
    let element = doc.element(node)?;
    let pool = doc.attr_pool();
    let entry = element
        .attrs(pool)
        .iter()
        .find(|entry| (&*entry.local).eq_ignore_ascii_case(name))?;
    Some(doc.strings().get(entry.value))
}

fn svg_number(doc: &Document, node: NodeId, name: &str) -> Option<f64> {
    svg_attr(doc, node, name)?.trim().parse().ok()
}

fn url_fragment(value: &str) -> Option<&str> {
    let value = value.trim();
    let inner = value.strip_prefix("url(")?.strip_suffix(')')?;
    let inner = inner.trim().trim_matches(|c| c == '"' || c == '\'');
    inner.strip_prefix('#')
}

/// The subset of SVG transforms used by clip paths: `matrix`, `translate`,
/// `scale`, and `rotate`. An unknown function or malformed arguments make the
/// whole transform unevaluable.
fn parse_svg_transform(value: &str) -> Option<Affine> {
    let mut result = Affine::IDENTITY;
    let mut rest = value;
    while let Some(open) = rest.find('(') {
        let close = rest[open..].find(')')?;
        let name = rest[..open].trim();
        let args: Vec<f64> = rest[open + 1..open + close]
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|part| !part.is_empty())
            .map(|part| part.parse().ok())
            .collect::<Option<_>>()?;
        let transform = match (name, args.as_slice()) {
            ("matrix", [a, b, c, d, e, f]) => Affine::new([*a, *b, *c, *d, *e, *f]),
            ("translate", [x]) => Affine::translate((*x, 0.0)),
            ("translate", [x, y]) => Affine::translate((*x, *y)),
            ("scale", [s]) => Affine::scale(*s),
            ("scale", [x, y]) => Affine::scale_non_uniform(*x, *y),
            ("rotate", [degrees]) => Affine::rotate(degrees.to_radians()),
            ("rotate", [degrees, cx, cy]) => {
                Affine::rotate_about(degrees.to_radians(), Point::new(*cx, *cy))
            }
            _ => return None,
        };
        result *= transform;
        rest = &rest[open + close + 1..];
    }
    rest.trim().is_empty().then_some(result)
}

enum ClipShape {
    Path(BezPath),
    Circle { center: Point, radius: f64 },
    Ellipse { center: Point, radii: (f64, f64) },
}

fn path_from_points(points: impl Iterator<Item = Point>) -> BezPath {
    let mut path = BezPath::new();
    for (index, point) in points.enumerate() {
        if index == 0 {
            path.move_to(point);
        } else {
            path.line_to(point);
        }
    }
    path.close_path();
    path
}

fn clip_shape_contains(shape: &ClipShape, transform: Affine, point: Point) -> bool {
    match shape {
        ClipShape::Path(path) => (transform * path).contains(point),
        ClipShape::Circle { center, radius } => {
            let local = transform.inverse() * point;
            (local - *center).hypot2() <= radius * radius
        }
        ClipShape::Ellipse { center, radii } => {
            let local = transform.inverse() * point;
            let dx = (local.x - center.x) / radii.0;
            let dy = (local.y - center.y) / radii.1;
            dx * dx + dy * dy <= 1.0
        }
    }
}

fn clip_shape_path(doc: &Document, node: NodeId) -> Option<ClipShape> {
    let elem = doc.element(node)?;
    if !elem.ns.is_svg() {
        return None;
    }
    let name = &*elem.local_name;
    if name.eq_ignore_ascii_case("rect") {
        let x = svg_number(doc, node, "x").unwrap_or(0.0);
        let y = svg_number(doc, node, "y").unwrap_or(0.0);
        let w = svg_number(doc, node, "width")?;
        let h = svg_number(doc, node, "height")?;
        (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
            .then(|| kurbo::Rect::new(x, y, x + w, y + h).into_path(0.1))
            .map(ClipShape::Path)
    } else if name.eq_ignore_ascii_case("circle") {
        let cx = svg_number(doc, node, "cx").unwrap_or(0.0);
        let cy = svg_number(doc, node, "cy").unwrap_or(0.0);
        let r = svg_number(doc, node, "r")?;
        (r.is_finite() && r > 0.0).then(|| ClipShape::Circle {
            center: Point::new(cx, cy),
            radius: r,
        })
    } else if name.eq_ignore_ascii_case("ellipse") {
        let cx = svg_number(doc, node, "cx").unwrap_or(0.0);
        let cy = svg_number(doc, node, "cy").unwrap_or(0.0);
        let rx = svg_number(doc, node, "rx")?;
        let ry = svg_number(doc, node, "ry")?;
        (rx.is_finite() && ry.is_finite() && rx > 0.0 && ry > 0.0).then(|| ClipShape::Ellipse {
            center: Point::new(cx, cy),
            radii: (rx, ry),
        })
    } else if name.eq_ignore_ascii_case("polygon") {
        let coords: Vec<f64> = svg_attr(doc, node, "points")?
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse().ok())
            .collect();
        if coords.len() < 6 {
            return None;
        }
        let points = coords
            .chunks_exact(2)
            .map(|pair| Point::new(pair[0], pair[1]));
        Some(ClipShape::Path(path_from_points(points)))
    } else {
        None
    }
}

/// Whether `point` is inside the `<clipPath>` element, in the clipped
/// element's border-box coordinates. `None` means this build cannot evaluate
/// the shape, so the clip stays permissive.
fn clip_path_contains(
    doc: &Document,
    clip_node: NodeId,
    point: Point,
    width: f64,
    height: f64,
    depth: u32,
) -> Option<bool> {
    if depth > MAX_CLIP_DEPTH {
        return None;
    }
    let elem = doc.element(clip_node)?;
    if !elem.ns.is_svg() || !(&*elem.local_name).eq_ignore_ascii_case("clipPath") {
        return None;
    }
    let object_bbox = svg_attr(doc, clip_node, "clipPathUnits")
        .is_some_and(|units| units.eq_ignore_ascii_case("objectBoundingBox"));
    let to_border_box = match svg_attr(doc, clip_node, "transform") {
        Some(value) => parse_svg_transform(value)?,
        None => Affine::IDENTITY,
    };
    let to_border_box = if object_bbox {
        Affine::scale_non_uniform(width, height) * to_border_box
    } else {
        to_border_box
    };
    let mut saw_shape = false;
    let mut inside = false;
    for child_id in doc.children(clip_node) {
        let Some(child) = doc.element(child_id) else {
            continue;
        };
        let name = &*child.local_name;
        if name.eq_ignore_ascii_case("title")
            || name.eq_ignore_ascii_case("desc")
            || name.eq_ignore_ascii_case("metadata")
        {
            continue;
        }
        if !(name.eq_ignore_ascii_case("rect")
            || name.eq_ignore_ascii_case("circle")
            || name.eq_ignore_ascii_case("ellipse")
            || name.eq_ignore_ascii_case("polygon"))
        {
            return None;
        }
        let shape = clip_shape_path(doc, child_id)?;
        let child_transform = match svg_attr(doc, child_id, "transform") {
            Some(value) => parse_svg_transform(value)?,
            None => Affine::IDENTITY,
        };
        saw_shape = true;
        if clip_shape_contains(&shape, to_border_box * child_transform, point) {
            inside = true;
        }
    }
    if !saw_shape {
        return None;
    }
    if !inside {
        return Some(false);
    }
    let nested = || -> Option<bool> {
        let fragment = url_fragment(svg_attr(doc, clip_node, "clip-path")?)?;
        let nested_node = doc.get_element_by_id(fragment)?;
        clip_path_contains(doc, nested_node, point, width, height, depth + 1)
    };
    if nested() == Some(false) {
        return Some(false);
    }
    Some(true)
}

fn node_border_size(doc: &WaveDoc, node: NodeId) -> (f32, f32) {
    doc.layout
        .with_view(&doc.dom, |view| {
            let piece = view.first_piece(node)?;
            let Rounded(rect) = view.border_box(piece)?;
            Some((rect.width, rect.height))
        })
        .unwrap_or((0.0, 0.0))
}

fn point_in_physical_rect(point: Point, rect: PhysicalRect) -> bool {
    let x0 = f64::from(rect.x);
    let y0 = f64::from(rect.y);
    let x1 = x0 + f64::from(rect.width);
    let y1 = y0 + f64::from(rect.height);
    point.x >= x0 && point.x < x1 && point.y >= y0 && point.y < y1
}

fn clip_reference_rect(doc: &WaveDoc, node: NodeId, geometry: &ShapeGeometryBox) -> PhysicalRect {
    let Some((width, height, border, padding, margin)) = doc.layout.with_view(&doc.dom, |view| {
        let piece = view.first_piece(node)?;
        let Rounded(rect) = view.border_box(piece)?;
        let edges = view.edges(piece)?;
        Some((
            rect.width,
            rect.height,
            edges.border,
            edges.padding,
            view.margin(piece).unwrap_or_default(),
        ))
    }) else {
        return physical_rect(0.0, 0.0, 0.0, 0.0);
    };
    let (x0, y0, x1, y1) = match geometry {
        ShapeGeometryBox::ShapeBox(ShapeBox::PaddingBox) => (
            border.left,
            border.top,
            width - border.right,
            height - border.bottom,
        ),
        ShapeGeometryBox::ShapeBox(ShapeBox::ContentBox) => (
            border.left + padding.left,
            border.top + padding.top,
            width - border.right - padding.right,
            height - border.bottom - padding.bottom,
        ),
        ShapeGeometryBox::ShapeBox(ShapeBox::MarginBox) => (
            -margin.left,
            -margin.top,
            width + margin.right,
            height + margin.bottom,
        ),
        _ => (0.0, 0.0, width, height),
    };
    physical_rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn shape_center(position: &PositionOrAuto, rect: PhysicalRect) -> (f32, f32) {
    match position {
        PositionOrAuto::Auto => (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5),
        PositionOrAuto::Position(pos) => (
            rect.x + pos.horizontal.resolve(Length::new(rect.width)).px(),
            rect.y + pos.vertical.resolve(Length::new(rect.height)).px(),
        ),
    }
}

fn radius_length(radius: &ShapeRadius, reference: f32) -> Option<f32> {
    match radius {
        ShapeRadius::Length(lp) => Some(lp.0.resolve(Length::new(reference)).px().max(0.0)),
        _ => None,
    }
}

fn corner_distance(radius: &ShapeRadius, center: (f32, f32), rect: PhysicalRect) -> f32 {
    let corners = [
        (rect.x, rect.y),
        (rect.x + rect.width, rect.y),
        (rect.x + rect.width, rect.y + rect.height),
        (rect.x, rect.y + rect.height),
    ];
    let dists = corners.map(|(x, y)| (x - center.0).hypot(y - center.1));
    match radius {
        ShapeRadius::ClosestCorner => dists.into_iter().fold(f32::INFINITY, f32::min),
        _ => dists.into_iter().fold(0.0_f32, f32::max),
    }
}

fn shape_radius(
    radius: &ShapeRadius,
    reference: f32,
    sides: &[f32],
    center: (f32, f32),
    rect: PhysicalRect,
) -> f32 {
    if let Some(value) = radius_length(radius, reference) {
        return value;
    }
    match radius {
        ShapeRadius::ClosestSide => sides.iter().copied().fold(f32::INFINITY, f32::min).max(0.0),
        ShapeRadius::FarthestSide => sides.iter().copied().fold(0.0_f32, f32::max).max(0.0),
        _ => corner_distance(radius, center, rect).max(0.0),
    }
}

fn circle_radius(
    radius: &ShapeRadius,
    reference: f32,
    center: (f32, f32),
    rect: PhysicalRect,
) -> f32 {
    let cx = center.0 - rect.x;
    let cy = center.1 - rect.y;
    let sides = [cx, rect.width - cx, cy, rect.height - cy];
    shape_radius(radius, reference, &sides, center, rect)
}

fn ellipse_radius(
    radius: &ShapeRadius,
    reference: f32,
    center: (f32, f32),
    rect: PhysicalRect,
    horizontal: bool,
) -> f32 {
    let (cx, cy) = (center.0 - rect.x, center.1 - rect.y);
    let sides = if horizontal {
        [cx, rect.width - cx]
    } else {
        [cy, rect.height - cy]
    };
    shape_radius(radius, reference, &sides, center, rect)
}

fn shape_contains(shape: &BasicShape, rect: PhysicalRect, point: Point) -> Option<bool> {
    match shape {
        BasicShape::Rect(inset) => {
            let px = |lp: &LengthPercentage, basis: f32| lp.resolve(Length::new(basis)).px();
            let top = px(&inset.rect.0, rect.height);
            let right = px(&inset.rect.1, rect.width);
            let bottom = px(&inset.rect.2, rect.height);
            let left = px(&inset.rect.3, rect.width);
            let inner = physical_rect(
                rect.x + left,
                rect.y + top,
                (rect.width - left - right).max(0.0),
                (rect.height - top - bottom).max(0.0),
            );
            Some(point_in_physical_rect(point, inner))
        }
        BasicShape::Circle(circle) => {
            let center = shape_center(&circle.position, rect);
            let reference = ((rect.width * rect.width + rect.height * rect.height) * 0.5).sqrt();
            let radius = circle_radius(&circle.radius, reference, center, rect);
            let dx = point.x - f64::from(center.0);
            let dy = point.y - f64::from(center.1);
            let r = f64::from(radius);
            Some(dx * dx + dy * dy <= r * r)
        }
        BasicShape::Ellipse(ellipse) => {
            let center = shape_center(&ellipse.position, rect);
            let rx = ellipse_radius(&ellipse.semiaxis_x, rect.width, center, rect, true);
            let ry = ellipse_radius(&ellipse.semiaxis_y, rect.height, center, rect, false);
            if rx <= 0.0 || ry <= 0.0 {
                return Some(false);
            }
            let dx = (point.x - f64::from(center.0)) / f64::from(rx);
            let dy = (point.y - f64::from(center.1)) / f64::from(ry);
            Some(dx * dx + dy * dy <= 1.0)
        }
        BasicShape::Polygon(polygon) => {
            if polygon.coordinates.len() < 3 {
                return Some(false);
            }
            let points = polygon.coordinates.iter().map(|coord| {
                let x = rect.x + coord.0.resolve(Length::new(rect.width)).px();
                let y = rect.y + coord.1.resolve(Length::new(rect.height)).px();
                Point::new(f64::from(x), f64::from(y))
            });
            Some(path_from_points(points).contains(point))
        }
        BasicShape::PathOrShape(_) => None,
    }
}

fn clip_path_excludes_local(doc: &WaveDoc, node: NodeId, clip: &ClipPath, local: Point) -> bool {
    match clip {
        ClipPath::None => false,
        ClipPath::Url(url) => {
            let Some(url) = url.url() else {
                return false;
            };
            let Some(fragment) = url.fragment() else {
                return false;
            };
            let Some(clip_id) = doc.dom.get_element_by_id(fragment) else {
                return false;
            };
            let (width, height) = node_border_size(doc, node);
            if width <= 0.0 || height <= 0.0 {
                return false;
            }
            matches!(
                clip_path_contains(
                    &doc.dom,
                    clip_id,
                    local,
                    f64::from(width),
                    f64::from(height),
                    0
                ),
                Some(false)
            )
        }
        ClipPath::Box(geometry) => {
            let reference = clip_reference_rect(doc, node, geometry);
            !point_in_physical_rect(local, reference)
        }
        ClipPath::Shape(shape, geometry) => {
            let reference = clip_reference_rect(doc, node, geometry);
            matches!(shape_contains(shape, reference, local), Some(false))
        }
    }
}

fn clip_local_point(doc: &WaveDoc, node: NodeId, x: f32, y: f32) -> Option<Point> {
    if let Some((composed, scale)) = crate::layout::geometry::composed_transform_for_node(doc, node)
    {
        let point = composed.inverse() * Point::new(f64::from(x) * scale, f64::from(y) * scale);
        return Some(Point::new(point.x / scale, point.y / scale));
    }
    let rect = crate::layout::geometry::bounding_rect_for_node(doc, node);
    (rect.has_box == Some(true)).then(|| Point::new(f64::from(x - rect.x), f64::from(y - rect.y)))
}

fn flat_tree_parent_element(doc: &Document, id: NodeId) -> Option<NodeId> {
    let mut current = flat_tree_parent(doc, id);
    while let Some(parent_id) = current {
        if doc.element(parent_id).is_some() {
            return Some(parent_id);
        }
        current = flat_tree_parent(doc, parent_id);
    }
    None
}

fn node_clip_excludes(doc: &WaveDoc, id: NodeId, x: f32, y: f32) -> bool {
    let Some(styles) = doc.dom.primary_styles(id) else {
        return false;
    };
    let clip = styles.get_clip_path().clone();
    if matches!(clip, ClipPath::None) {
        return false;
    }
    let Some(local) = clip_local_point(doc, id, x, y) else {
        return false;
    };
    clip_path_excludes_local(doc, id, &clip, local)
}

fn clip_excludes_hit(doc: &WaveDoc, node: NodeId, x: f32, y: f32) -> bool {
    let mut current = Some(node);
    let mut previous = None;
    for _ in 0..=MAX_ANCESTOR_DEPTH {
        let Some(id) = current else {
            return false;
        };
        if previous == Some(id) {
            return false;
        }
        previous = Some(id);
        if doc.dom.element(id).is_some() && node_clip_excludes(doc, id, x, y) {
            return true;
        }
        current = flat_tree_parent_element(&doc.dom, id);
    }
    false
}

/// The text field at a document point and the UTF-16 offset in its value for a caret there. The
/// lines of a field are not among those of the page, so `caret_from_point` does not see them.
pub(crate) fn form_control_caret(
    doc: &WaveDoc,
    x: f32,
    y: f32,
    viewport: PhysicalPoint,
) -> Option<(NodeId, usize)> {
    let mut current = Some(top_hit_node(doc, x, y)?);
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let id = current?;
        let offset = doc.layout.with_view(&doc.dom, |view| {
            view.field_offset_at(&doc.dom, id, viewport)
        });
        if let Some(offset) = offset {
            return Some((id, offset));
        }
        current = flat_tree_parent(&doc.dom, id);
    }
    None
}

/// Give the text under a point its lines if it has none. A click can come right after a scroll or
/// go to a place off the screen, and a caret goes between letters.
fn shape_text_at(doc: &mut WaveDoc, point: PhysicalPoint) {
    let WaveDoc {
        dom, layout, text, ..
    } = doc;
    let Some(hits) = layout.with_view(dom, |view| {
        if !view.has_evicted() {
            return None;
        }
        Some(
            view.hit_candidates(point)
                .map(|hit| hit.piece)
                .collect::<Vec<Piece>>(),
        )
    }) else {
        return;
    };
    for id in hits {
        layout.ensure_inline_shaped(dom, text, id.into());
    }
}

/// The text node or text control at a document point, and the UTF-16 offset in it.
/// The export has no test on the host, because its result needs a JS array.
pub(crate) fn caret_at(doc: &mut WaveDoc, x: f32, y: f32) -> Option<(NodeId, usize)> {
    let point = viewport_point(doc, x, y);
    shape_text_at(doc, point);
    if let Some(caret) = form_control_caret(doc, x, y, point) {
        return Some(caret);
    }
    let WaveDoc { dom, layout, .. } = doc;
    layout.with_view(dom, |view| view.caret_from_point(dom, point))
}

impl DomHandle {
    /// Run `read` with the document, treating missing layout, a borrowed document and a panic as
    /// `None`.
    fn with_layout_doc<T>(&self, read: impl FnOnce(&Self, &WaveDoc) -> T) -> Option<T> {
        if self.layout_mode.get() == LayoutMode::Off {
            return None;
        }
        self.ensure_layout();
        let doc = self.doc.try_borrow().ok()?;
        let read = panic::AssertUnwindSafe(|| read(self, &*doc));
        panic::catch_unwind(read).ok()
    }

    /// The element at a point in document coordinates. The shim adds the page
    /// scroll first, so a point below the fold is still an ordinary document
    /// point; the viewport bound belongs to
    /// [`DomHandle::element_from_point_in_viewport`].
    pub fn element_from_point(&self, x: f32, y: f32) -> i32 {
        self.element_from_point_impl(x, y, false, false)
    }

    /// Shared body of the `elementFromPoint` entries. `viewport_bound` enables
    /// the CSSOM-View viewport check; `flat_tree_text` resolves a hit text node
    /// via its flat-tree parent rather than its DOM parent.
    fn element_from_point_impl(
        &self,
        x: f32,
        y: f32,
        viewport_bound: bool,
        flat_tree_text: bool,
    ) -> i32 {
        self.with_layout_doc(|this, doc| {
            let in_viewport = client_point_in_viewport(doc, x, y);
            if viewport_bound && !in_viewport {
                return -1;
            }
            let fallback = if in_viewport {
                this.canvas_fallback(doc)
            } else {
                -1
            };
            let Some(node) = top_hit_node(doc, x, y) else {
                return fallback;
            };
            let Some(element) = resolve_element(&doc.dom, node, flat_tree_text) else {
                return -1;
            };
            this.external_node_id_i32(element)
        })
        .unwrap_or(-1)
    }

    /// The root element, the hit target for a point over the canvas exposed by
    /// a page shorter than the viewport (for example below a zero-height body).
    fn canvas_fallback(&self, doc: &WaveDoc) -> i32 {
        root_element(&doc.dom).map_or(-1, |root| self.external_node_id_i32(root))
    }
}

#[wasm_bindgen]
impl DomHandle {
    /// CSSOM-View `elementFromPoint(x, y)`. The shim converts client
    /// coordinates to document coordinates by adding the page scroll, so the
    /// spec's viewport bound is checked in client coordinates and the document
    /// hit test runs on the original point.
    #[wasm_bindgen(js_name = "elementFromPoint")]
    pub fn element_from_point_in_viewport(&self, x: f32, y: f32) -> i32 {
        self.element_from_point_impl(x, y, true, false)
    }

    /// Flat-tree element stack at `(x, y)` for `DocumentOrShadowRoot.elementsFromPoint`.
    #[wasm_bindgen(js_name = "elementsFromPoint")]
    pub fn elements_from_point_in_viewport(&self, x: f32, y: f32) -> Vec<u32> {
        self.with_layout_doc(|this, doc| {
            if !client_point_in_viewport(doc, x, y) {
                return Vec::new();
            }
            let point = viewport_point(doc, x, y);
            let mut out = Vec::new();
            doc.layout.with_view(&doc.dom, |view| {
                for hit in view.hit_candidates(point) {
                    let Some(node) = hit.node else {
                        continue;
                    };
                    if clip_excludes_hit(doc, node, x, y) {
                        continue;
                    }
                    let Some(element) = resolve_element(&doc.dom, node, true) else {
                        continue;
                    };
                    if is_display_contents(&doc.dom, element)
                        || is_hit_test_transparent(&doc.dom, element)
                    {
                        continue;
                    }
                    let external = this.external_node_id_i32(element);
                    if external >= 0 && !out.contains(&(external as u32)) {
                        out.push(external as u32);
                    }
                }
            });
            if out.is_empty() {
                let fallback = this.canvas_fallback(doc);
                if fallback >= 0 {
                    out.push(fallback as u32);
                }
            }
            out
        })
        .unwrap_or_default()
    }

    /// Unbounded document-coordinate hit test for CDP pointer dispatch (which
    /// may target offscreen elements outside the current viewport and slotted
    /// text inside shadow trees).
    #[wasm_bindgen(js_name = "elementAtDocumentPoint")]
    pub fn element_at_document_point_js(&self, x: f32, y: f32) -> i32 {
        self.element_from_point_impl(x, y, false, true)
    }

    #[wasm_bindgen(js_name = "caretFromPoint")]
    pub fn caret_from_point(&self, x: f32, y: f32) -> JsValue {
        if self.layout_mode.get() == LayoutMode::Off {
            return JsValue::NULL;
        }
        self.ensure_layout();
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return JsValue::NULL;
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| caret_at(&mut doc, x, y)));
        match result {
            Ok(Some((node, offset))) => {
                let arr = js_sys::Array::new();
                arr.push(&JsValue::from_f64(f64::from(self.external_node_id(node))));
                arr.push(&JsValue::from_f64(offset as f64));
                arr.into()
            }
            _ => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "pseudoKindAtPoint")]
    pub fn pseudo_kind_at_point(&self, x: f32, y: f32) -> i32 {
        self.with_layout_doc(|_, doc| {
            // Use the hit elementAtDocumentPoint uses: the raw top hit can be a clipped-out box,
            // which would report a pseudo-element that the event target search skipped.
            let pseudo = top_hit(doc, x, y).and_then(|hit| {
                doc.layout
                    .with_view(&doc.dom, |view| view.hit_pseudo(hit.piece))
            });
            match pseudo {
                Some(PseudoElement::Before) => 1,
                Some(PseudoElement::After) => 2,
                _ => 0,
            }
        })
        .unwrap_or(0)
    }
}
