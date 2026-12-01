// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Hit testing: the element, caret, and pseudo-element at a point.

use std::panic;

use style::computed_values::pointer_events::T as PointerEvents;
use style::computed_values::visibility::T as Visibility;
use style::values::computed::basic_shape::ClipPath;
use blitz_dom::node::SpecialElementData;
use blitz_dom::{ns, BaseDocument, Node, NodeData};
use blitz_html::HtmlDocument;
use blitz_traits::NodeId;
use kurbo::{Affine, BezPath, Point, Shape};
use wasm_bindgen::prelude::*;

use crate::{DomHandle, LayoutMode};

/// Bound on `clip-path: url()` reference nesting so cyclic references cannot run away.
const MAX_CLIP_DEPTH: u32 = 8;
/// Bound on DOM ancestor walks in hit-testing.
const MAX_ANCESTOR_DEPTH: usize = 10_000;

/// The next node on the flat tree: a slotted node moves to its slot, shadow
/// content to its host, and light content to its parent. Blitz keeps this walk
/// private, so core repeats its three steps.
fn flat_tree_parent(node: &Node) -> Option<NodeId> {
    if let Some(slot_id) = node.assigned_slot() {
        return Some(slot_id);
    }
    if let Some(host) = node.shadow_root_data().map(|data| data.host) {
        return Some(host);
    }
    node.parent_id()
}

/// The next element on the flat tree: a slotted node moves to its slot, shadow
/// content to its host, and light content to its parent.
fn flat_tree_parent_element(doc: &BaseDocument, id: NodeId) -> Option<NodeId> {
    let mut current = flat_tree_parent(doc.get_node(id)?);
    while let Some(parent_id) = current {
        let parent = doc.get_node(parent_id)?;
        if parent.is_element() {
            return Some(parent_id);
        }
        current = flat_tree_parent(parent);
    }
    None
}

/// An SVG attribute by local name, matched case-insensitively because HTML
/// parsing may or may not restore the SVG spelling.
fn svg_attr<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.element_data()?
        .attrs()
        .iter()
        .find(|attr| str::eq_ignore_ascii_case(&attr.name.local, name))
        .map(|attr| attr.value.as_str())
}

fn svg_number(node: &Node, name: &str) -> Option<f64> {
    svg_attr(node, name)?.trim().parse().ok()
}

/// Whether the node's `clip-path` is a `url(...)`, the only form resolved
/// here; blitz evaluates basic shapes itself.
fn has_url_clip(node: &Node) -> bool {
    let Some(element) = node.element_data() else {
        return false;
    };
    if *element.namespace() == ns!(svg) {
        return false;
    }
    node.primary_styles()
        .is_some_and(|styles| matches!(styles.get_clip_path(), ClipPath::Url(_)))
}

/// A point outside an element's `clip-path: url(#id)` is not on the element or
/// any of its descendants. Basic shapes are handled by blitz's own hit test;
/// this resolves the referenced SVG `<clipPath>`, which blitz leaves alone.
fn url_clip_excludes(doc: &BaseDocument, node: &Node, local: Point) -> bool {
    // `userSpaceOnUse` means the SVG viewport for an SVG element, which this
    // border-box local point does not model; leave those to blitz.
    let Some(element) = node.element_data() else {
        return false;
    };
    if *element.namespace() == ns!(svg) {
        return false;
    }
    let Some(styles) = node.primary_styles() else {
        return false;
    };
    let ClipPath::Url(url) = styles.get_clip_path() else {
        return false;
    };
    let Some(url) = url.url() else {
        return false;
    };
    let Some(fragment) = url.fragment() else {
        return false;
    };
    let Some(clip_id) = doc.get_element_by_id(fragment) else {
        return false;
    };
    let Some(clip_node) = doc.get_node(clip_id) else {
        return false;
    };
    let size = node.final_layout().size;
    if size.width <= 0.0 || size.height <= 0.0 {
        return false;
    }
    matches!(
        clip_path_contains(
            doc,
            clip_node,
            local,
            size.width as f64,
            size.height as f64,
            0
        ),
        Some(false)
    )
}

/// Whether `point` is inside the `<clipPath>` element, in the clipped
/// element's border-box coordinates. `None` means this build cannot evaluate
/// the shape, so the clip stays permissive.
fn clip_path_contains(
    doc: &BaseDocument,
    clip_node: &Node,
    point: Point,
    width: f64,
    height: f64,
    depth: u32,
) -> Option<bool> {
    if depth > MAX_CLIP_DEPTH {
        return None;
    }
    let elem = clip_node.element_data()?;
    if *elem.namespace() != ns!(svg) || !str::eq_ignore_ascii_case(&elem.name.local, "clipPath") {
        return None;
    }
    let object_bbox = svg_attr(clip_node, "clipPathUnits")
        .is_some_and(|units| units.eq_ignore_ascii_case("objectBoundingBox"));
    // The bbox mapping wraps the clipPath's own transform, which in turn wraps
    // each child's transform.
    let to_border_box = match svg_attr(clip_node, "transform") {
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
    for child_id in clip_node.children().iter() {
        let Some(child) = doc.get_node(child_id) else {
            continue;
        };
        let Some(child_element) = child.element_data() else {
            continue;
        };
        match &*child_element.name.local {
            "rect" | "circle" | "ellipse" | "polygon" => {}
            // Metadata does not paint; any other graphics child could cover the
            // point in a way this build cannot evaluate, so stay permissive.
            "title" | "desc" | "metadata" => continue,
            _ => return None,
        }
        let shape = clip_shape_path(child)?;
        let child_transform = match svg_attr(child, "transform") {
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
    // A `clip-path` on the `<clipPath>` itself intersects the reference.
    let nested = || -> Option<bool> {
        let fragment = url_fragment(svg_attr(clip_node, "clip-path")?)?;
        let nested_node = doc.get_node(doc.get_element_by_id(fragment)?)?;
        clip_path_contains(doc, nested_node, point, width, height, depth + 1)
    };
    if nested() == Some(false) {
        return Some(false);
    }
    Some(true)
}

/// A `<clipPath>` child's geometry in the clipPath's user coordinates: `[0,1]`
/// fractions under `objectBoundingBox`.
enum ClipShape {
    Path(BezPath),
    Circle { center: Point, radius: f64 },
    Ellipse { center: Point, radii: (f64, f64) },
}

/// Whether `point` is inside `shape` after `transform`. Circles and ellipses
/// are tested analytically: flattening a huge radius into a path allocates
/// millions of segments.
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

fn clip_shape_path(node: &Node) -> Option<ClipShape> {
    let elem = node.element_data()?;
    if *elem.namespace() != ns!(svg) {
        return None;
    }
    match &*elem.name.local {
        "rect" => {
            let x = svg_number(node, "x").unwrap_or(0.0);
            let y = svg_number(node, "y").unwrap_or(0.0);
            let w = svg_number(node, "width")?;
            let h = svg_number(node, "height")?;
            (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
                .then(|| kurbo::Rect::new(x, y, x + w, y + h).into_path(0.1))
                .map(ClipShape::Path)
        }
        "circle" => {
            let cx = svg_number(node, "cx").unwrap_or(0.0);
            let cy = svg_number(node, "cy").unwrap_or(0.0);
            let r = svg_number(node, "r")?;
            (r.is_finite() && r > 0.0).then(|| ClipShape::Circle {
                center: Point::new(cx, cy),
                radius: r,
            })
        }
        "ellipse" => {
            let cx = svg_number(node, "cx").unwrap_or(0.0);
            let cy = svg_number(node, "cy").unwrap_or(0.0);
            let rx = svg_number(node, "rx")?;
            let ry = svg_number(node, "ry")?;
            (rx.is_finite() && ry.is_finite() && rx > 0.0 && ry > 0.0).then(|| ClipShape::Ellipse {
                center: Point::new(cx, cy),
                radii: (rx, ry),
            })
        }
        "polygon" => {
            let coords: Vec<f64> = svg_attr(node, "points")?
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|part| !part.is_empty())
                .filter_map(|part| part.parse().ok())
                .collect();
            if coords.len() < 6 {
                return None;
            }
            let mut path = BezPath::new();
            for pair in coords.chunks_exact(2) {
                let point = Point::new(pair[0], pair[1]);
                if path.elements().is_empty() {
                    path.move_to(point);
                } else {
                    path.line_to(point);
                }
            }
            path.close_path();
            Some(ClipShape::Path(path))
        }
        _ => None,
    }
}

/// The fragment of a `url(#id)` value.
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

fn input_caret_from_point(doc: &mut BaseDocument, x: f32, y: f32) -> Option<(NodeId, usize)> {
    let hit = doc.hit(x, y)?;
    let input_id = hit.node_id;
    doc.with_text_input(input_id, |mut driver| driver.refresh_layout());
    let node = doc.get_node(input_id)?;
    let element = node.element_data()?;
    let SpecialElementData::TextInput(input) = element.special_data() else {
        return None;
    };
    let content_box_x = node.final_layout().padding.left + node.final_layout().border.left;
    let mut content_box_y = node.final_layout().padding.top + node.final_layout().border.top;
    let content_box_height = node.final_layout().content_box_height();
    let is_multiline = input.is_multiline;
    let scroll_offset = input.scroll_offset;
    let layout = input.editor.try_layout()?;
    if !is_multiline {
        let input_height = layout.height() / layout.scale();
        content_box_y += ((content_box_height - input_height) / 2.0).max(0.0);
    }
    let scale = doc.viewport().scale_f64();
    let scroll_offset = scroll_offset as f64 * scale;
    let (scroll_x, scroll_y) = if is_multiline {
        (0.0, scroll_offset)
    } else {
        (scroll_offset, 0.0)
    };
    let tx = (hit.x - content_box_x) as f64 * scale + scroll_x;
    let ty = (hit.y - content_box_y) as f64 * scale + scroll_y;
    let byte_offset = parley::editing::Cursor::from_point(layout, tx as f32, ty as f32).index();
    let offset = input
        .editor
        .raw_text()
        .get(..byte_offset)?
        .encode_utf16()
        .count();
    Some((input_id, offset))
}

/// Whether a document point lies inside the viewport, which CSSOM-View defines
/// as a client-space rectangle. A document point cancels the page scroll first.
fn client_point_in_viewport(doc: &BaseDocument, x: f32, y: f32) -> bool {
    let scroll = doc.viewport_scroll();
    let (viewport_width, viewport_height) = doc.viewport().logical_size();
    let client_x = x - scroll.x as f32;
    let client_y = y - scroll.y as f32;
    client_x >= 0.0 && client_y >= 0.0 && client_x < viewport_width && client_y < viewport_height
}

/// A document point in a candidate's local border-box space. A transformed
/// candidate maps through the inverse of its composed transform, which already
/// carries every ancestor's transform and scroll; otherwise the point is
/// measured from the box's document rect.
fn clip_local_point(doc: &HtmlDocument, candidate: &Node, x: f32, y: f32) -> Option<Point> {
    if let Some((composed, scale)) =
        crate::layout::geometry::composed_transform_for_node(doc, candidate.id())
    {
        let point = composed.inverse() * Point::new(x as f64 * scale, y as f64 * scale);
        return Some(Point::new(point.x / scale, point.y / scale));
    }
    let rect = crate::layout::geometry::bounding_rect_for_node(doc, candidate);
    (rect.has_box == Some(true)).then(|| Point::new((x - rect.x) as f64, (y - rect.y) as f64))
}

/// The nearest element at or above `node` whose `clip-path: url(#id)` excludes
/// the document point. A clipped element takes its whole subtree out of the hit
/// test, so the caller resumes at that element's parent.
fn clipped_ancestor(
    doc: &HtmlDocument,
    node: &Node,
    hit_local: Option<Point>,
    x: f32,
    y: f32,
) -> Option<NodeId> {
    let mut current = Some((node.id(), hit_local));
    let mut previous = None;
    for _ in 0..=MAX_ANCESTOR_DEPTH {
        let (id, local) = current?;
        if previous == Some(id) {
            return None;
        }
        previous = Some(id);
        let candidate = doc.get_node(id)?;
        if has_url_clip(candidate) {
            let local = local.or_else(|| clip_local_point(doc, candidate, x, y));
            if local.is_some_and(|point| url_clip_excludes(doc, candidate, point)) {
                return Some(id);
            }
        }
        current = flat_tree_parent_element(doc, id).map(|parent| (parent, None));
    }
    None
}

impl DomHandle {
    /// The element at a point in document coordinates. The shim adds the page
    /// scroll first, so a point below the fold is still an ordinary document
    /// point; the viewport bound belongs to
    /// [`DomHandle::element_from_point_in_viewport`].
    pub fn element_from_point(&self, x: f32, y: f32) -> i32 {
        self.element_from_point_impl(x, y, false, false)
    }

    /// Shared body of the `elementFromPoint` entries. `viewport_bound` enables
    /// the CSSOM-View viewport check; `flat_tree_text` resolves a hit text node
    /// via its flat-tree parent (CDP pointer dispatch on slotted text) rather
    /// than its DOM parent (CSSOM-View `elementFromPoint`).
    fn element_from_point_impl(
        &self,
        x: f32,
        y: f32,
        viewport_bound: bool,
        flat_tree_text: bool,
    ) -> i32 {
        if self.layout_mode.get() == LayoutMode::Off {
            return -1;
        }
        self.ensure_layout();
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let in_viewport = client_point_in_viewport(&doc, x, y);
            if viewport_bound && !in_viewport {
                return -1;
            }
            let fallback = if in_viewport {
                self.canvas_fallback(&doc)
            } else {
                -1
            };
            self.element_at_document_point(&doc, x, y, fallback, flat_tree_text)
        }));
        result.unwrap_or(-1)
    }

    /// The root element, the hit target for a point over the canvas exposed by
    /// a page shorter than the viewport (for example below a zero-height body).
    fn canvas_fallback(&self, doc: &HtmlDocument) -> i32 {
        doc.try_root_element()
            .map_or(-1, |root| self.external_node_id_i32(root.id()))
    }

    /// The element at a document point, or `fallback` when the point is over no
    /// box.
    fn element_at_document_point(
        &self,
        doc: &HtmlDocument,
        x: f32,
        y: f32,
        fallback: i32,
        flat_tree_text: bool,
    ) -> i32 {
        let Some(hit) = doc.hit(x, y) else {
            return fallback;
        };
        // CSSOM View returns an Element. A text hit reports the inline root
        // (often the shadow host), so resolve the exact text node first: its
        // DOM parent is what CSSOM-View returns, while CDP pointer dispatch
        // walks the flat tree so slotted text activates its shadow element.
        // A text hit reports the element whose style painted the cluster. That is already the
        // right target for a nested inline (a link); only an inline root needs the caret to find
        // the text node, whose DOM or flat-tree parent is the element CSSOM-View returns.
        let hit_is_inline_root = doc
            .get_node(hit.node_id)
            .and_then(|node| node.element_data())
            .and_then(|element| element.inline_layout_data())
            .is_some();
        let mut id = if hit.is_text && hit_is_inline_root {
            doc.dom_caret_from_point(x, y)
                .map_or(hit.node_id, |(text_id, _)| text_id)
        } else {
            hit.node_id
        };
        loop {
            let Some(node) = doc.get_node(id) else {
                return -1;
            };
            match &node.data {
                NodeData::AnonymousBlock(_) => match node.parent_id() {
                    Some(parent) => id = parent,
                    None => return -1,
                },
                NodeData::Text(_) => {
                    let next = if flat_tree_text {
                        flat_tree_parent(node)
                    } else {
                        node.parent_id()
                    };
                    match next {
                        Some(parent) => id = parent,
                        None => return -1,
                    }
                }
                // A hit on shadow content reports its host, not the root.
                NodeData::ShadowRoot(sr) => id = sr.host,
                NodeData::Element(ed) => {
                    // Only skip `display: contents` `<slot>` elements when stepping out
                    // of slotted text; ordinary `display: contents` elements (e.g. `<a>`)
                    // remain valid event targets for their descendants.
                    if flat_tree_text && &*ed.name.local == "slot" && is_display_contents(node) {
                        match flat_tree_parent(node) {
                            Some(parent) => {
                                id = parent;
                                continue;
                            }
                            None => return -1,
                        }
                    }
                    // blitz reports border-box coordinates for the hit node itself.
                    let hit_local = (id == hit.node_id && !hit.is_text)
                        .then(|| Point::new(hit.x as f64, hit.y as f64));
                    if let Some(clipped) = clipped_ancestor(doc, node, hit_local, x, y) {
                        match flat_tree_parent_element(doc, clipped) {
                            Some(parent) => {
                                id = parent;
                                continue;
                            }
                            None => return -1,
                        }
                    }
                    return self.external_node_id_i32(id);
                }
                _ => return -1,
            }
        }
    }
}

fn is_display_contents(node: &Node) -> bool {
    node.primary_styles()
        .is_some_and(|s| s.get_box().display.is_contents())
}

fn is_hit_test_transparent(node: &Node) -> bool {
    node.primary_styles().is_some_and(|s| {
        s.get_inherited_ui().pointer_events == PointerEvents::None
            || s.get_inherited_box().visibility != Visibility::Visible
    })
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
    /// Walks `flat_tree_parent` from the hit node (skipping text, anonymous blocks,
    /// shadow roots, and `display: contents` elements such as `<slot>`) so callers
    /// can retarget to either the document or a shadow root.
    #[wasm_bindgen(js_name = "elementsFromPoint")]
    pub fn elements_from_point_in_viewport(&self, x: f32, y: f32) -> Vec<u32> {
        if self.layout_mode.get() == LayoutMode::Off {
            return Vec::new();
        }
        self.ensure_layout();
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            if !client_point_in_viewport(&doc, x, y) {
                return Vec::new();
            }
            let Some(hit) = doc.hit(x, y) else {
                let fb = self.canvas_fallback(&doc);
                return if fb >= 0 { vec![fb as u32] } else { Vec::new() };
            };
            let hit_is_inline_root = doc
                .get_node(hit.node_id)
                .and_then(|node| node.element_data())
                .and_then(|element| element.inline_layout_data())
                .is_some();
            let mut id = if hit.is_text && hit_is_inline_root {
                doc.dom_caret_from_point(x, y)
                    .map_or(hit.node_id, |(text_id, _)| text_id)
            } else {
                hit.node_id
            };
            let mut out = Vec::new();
            let mut depth = 0usize;
            while depth < 10_000 {
                depth += 1;
                let Some(node) = doc.get_node(id) else {
                    break;
                };
                match &node.data {
                    NodeData::AnonymousBlock(_) => match node.parent_id() {
                        Some(parent) => id = parent,
                        None => break,
                    },
                    NodeData::Text(_) => match flat_tree_parent(node) {
                        Some(parent) => id = parent,
                        None => break,
                    },
                    NodeData::ShadowRoot(sr) => id = sr.host,
                    NodeData::Element(_) => {
                        let hit_local = (id == hit.node_id && !hit.is_text)
                            .then(|| Point::new(hit.x as f64, hit.y as f64));
                        if let Some(clipped) = clipped_ancestor(&doc, node, hit_local, x, y) {
                            out.clear();
                            match flat_tree_parent_element(&doc, clipped) {
                                Some(parent) => {
                                    id = parent;
                                    continue;
                                }
                                None => break,
                            }
                        }
                        if !is_display_contents(node) && !is_hit_test_transparent(node) {
                            let ext = self.external_node_id_i32(id);
                            if ext >= 0 {
                                out.push(ext as u32);
                            }
                        }
                        match flat_tree_parent(node) {
                            Some(parent) => id = parent,
                            None => break,
                        }
                    }
                    _ => break,
                }
            }
            out
        }));
        result.unwrap_or_default()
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
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return JsValue::NULL,
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            input_caret_from_point(&mut doc, x, y).or_else(|| doc.dom_caret_from_point(x, y))
        }));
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
        if self.layout_mode.get() == LayoutMode::Off {
            return 0;
        }
        self.ensure_layout();
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let Some(hit) = doc.hit(x, y) else {
                return 0;
            };
            let mut id = hit.node_id;
            loop {
                let Some(node) = doc.get_node(id) else {
                    return 0;
                };
                if let Some(parent_id) = node.parent_id() {
                    if let Some(parent) = doc.get_node(parent_id) {
                        if parent.before() == Some(id) {
                            return 1;
                        }
                        if parent.after() == Some(id) {
                            return 2;
                        }
                    }
                }
                match &node.data {
                    NodeData::AnonymousBlock(_) | NodeData::Text(_) => match node.parent_id() {
                        Some(parent) => id = parent,
                        None => return 0,
                    },
                    _ => return 0,
                }
            }
        }));
        result.unwrap_or(0)
    }
}
