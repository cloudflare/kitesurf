// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element geometry: viewport, bounding, inline-aware, and intersection rects, and offset
//! metrics.

use std::panic;

use rustc_hash::{FxHashMap, FxHashSet};

use kurbo::Affine;
use serde::Serialize;
use style::properties::ComputedValues;
use style::properties::generated::longhands::position::computed_value::T as Position;
use style::values::computed::basic_shape::ClipPath;
use style::values::computed::CSSPixelLength;
use style::values::generics::basic_shape::{GenericBasicShape, ShapeBox, ShapeGeometryBox};
use style::values::specified::box_::DisplayOutside;
use wasm_bindgen::prelude::*;
use wave_dom::element::ReplacedData;
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect};
use wave_layout::query::ScrollState;
use wave_layout::style_extract::{extract_box_style, LengthPctAuto};
use wave_layout::view::{Edges, LayoutView, Line, Piece, Rounded, ViewItem};
use wave_layout::FragmentId;

use crate::layout::scroll::{
    flat_tree_parent, generates_box, has_local_name, is_body_element, is_display_contents,
    is_inline_flow_display, is_scroll_container, is_table_box, overflow_clips, page_scroll,
    root_element,
};
use crate::wave_doc::WaveDoc;
use crate::{emulated_color_scheme, DomHandle, LayoutMode};
type ClipMemo = FxHashMap<NodeId, Option<(bool, bool, Option<[f32; 4]>, Option<[f32; 4]>)>>;

pub(crate) fn svg_natural_dimensions(
    width: Option<f32>,
    height: Option<f32>,
    aspect: Option<f32>,
) -> (f32, f32) {
    match (width, height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => match aspect {
            Some(r) => (w, w / r),
            None => (w, 150.0),
        },
        (None, Some(h)) => match aspect {
            Some(r) => (h * r, h),
            None => (300.0, h),
        },
        (None, None) => match aspect {
            Some(r) if r >= 2.0 => (300.0, 300.0 / r),
            Some(r) => (150.0 * r, 150.0),
            None => (300.0, 150.0),
        },
    }
}

// The TypeScript shape of a rect as PageScript builds it (getBoundingClientRect).
#[wasm_bindgen(typescript_custom_section)]
const TS_RECT: &str = r#"
export interface KsLayoutRect {
    x: number;
    y: number;
    width: number;
    height: number;
    hasBox?: boolean;
}
"#;

pub(crate) struct Rect {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) has_box: Option<bool>,
}

/// Each rect is `x, y, width, height` and a `hasBox` code: 0 none, 1 false, 2 true.
const RECT_NUMBERS: usize = 5;

pub(super) fn push_rect_numbers(rect: &Rect, numbers: &mut Vec<f64>) {
    numbers.extend([
        f64::from(rect.x),
        f64::from(rect.y),
        f64::from(rect.width),
        f64::from(rect.height),
    ]);
    numbers.push(match rect.has_box {
        None => 0.0,
        Some(false) => 1.0,
        Some(true) => 2.0,
    });
}

fn rect_to_numbers(rect: &Rect) -> Vec<f64> {
    let mut numbers = Vec::with_capacity(RECT_NUMBERS);
    push_rect_numbers(rect, &mut numbers);
    numbers
}

fn rects_to_numbers(rects: &[Rect]) -> Vec<f64> {
    let mut numbers = Vec::with_capacity(rects.len() * RECT_NUMBERS);
    for rect in rects {
        push_rect_numbers(rect, &mut numbers);
    }
    numbers
}

/// Left, top, width and height from the corner of the screen. They are doubles, so that the edges
/// that PageScript adds up are the ones that layout has.
type ViewportRect = [f64; 4];

fn viewport_rect(rect: &Rect, scroll_x: f32, scroll_y: f32) -> ViewportRect {
    [
        f64::from(rect.x) - f64::from(scroll_x),
        f64::from(rect.y) - f64::from(scroll_y),
        f64::from(rect.width),
        f64::from(rect.height),
    ]
}

/// The root margin and the scroll margin of an observer, each as four `[value, is_percent]` pairs
/// in top, right, bottom, left order. PageScript writes them in intersection-observer.ts.
const VALUES_PER_OBSERVER: usize = 16;
/// Whether there is a root, the rects of the root, the target and what of it shows, whether it
/// intersects, and how much of it. PageScript reads them in intersection-observer.ts.
const NUMBERS_PER_TARGET: usize = 15;

#[derive(Default)]
struct IntersectionGeometry {
    target: ViewportRect,
    root_bounds: Option<ViewportRect>,
    intersection_rect: ViewportRect,
    is_intersecting: bool,
    intersection_ratio: f64,
}

impl IntersectionGeometry {
    fn write(&self, numbers: &mut Vec<f64>) {
        numbers.push(f64::from(u8::from(self.root_bounds.is_some())));
        numbers.extend(self.root_bounds.unwrap_or_default());
        numbers.extend(self.target);
        numbers.extend(self.intersection_rect);
        numbers.push(f64::from(u8::from(self.is_intersecting)));
        numbers.push(self.intersection_ratio);
    }
}

impl Rect {
    const ZERO: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
        has_box: None,
    };

    pub(crate) const fn resolved(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
            has_box: Some(true),
        }
    }
}

pub(super) fn rect_from_viewport(rect: PhysicalRect, page: PhysicalPoint) -> Rect {
    Rect::resolved(rect.x + page.x, rect.y + page.y, rect.width, rect.height)
}

/// Run `read` on a mutable document after ensuring layout. `None` when layout is off, the
/// document is borrowed, or `read` panics.
#[inline(never)]
pub(super) fn with_layout_doc<T>(
    handle: &DomHandle,
    read: impl FnOnce(&DomHandle, &mut WaveDoc) -> T,
) -> Option<T> {
    if handle.layout_mode.get() == LayoutMode::Off {
        return None;
    }
    handle.ensure_layout();
    let mut doc = handle.doc.try_borrow_mut().ok()?;
    let read = panic::AssertUnwindSafe(|| read(handle, &mut *doc));
    panic::catch_unwind(read).ok()
}

fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    PhysicalRect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    }
}

fn union_physical(rects: &[PhysicalRect]) -> Option<PhysicalRect> {
    let mut iter = rects.iter().copied();
    let mut bounds = iter.next()?;
    for next in iter {
        bounds = union_rect(bounds, next);
    }
    Some(bounds)
}

pub(super) fn has_rendered_box_chain(doc: &Document, node: NodeId) -> bool {
    let Some(links) = doc.links(node) else {
        return false;
    };
    if !matches!(links.kind, NodeKind::Element | NodeKind::Document) {
        return false;
    }
    if links.kind == NodeKind::Element {
        if let Some(styles) = doc.primary_styles(node) {
            if (*styles.get_display()).outside() == DisplayOutside::None {
                return false;
            }
        }
    }
    if node == doc.root() {
        return true;
    }
    flat_tree_parent(doc, node).is_some_and(|parent| generates_box(doc, parent))
}

fn generates_own_box(doc: &Document, node: NodeId) -> bool {
    match doc.links(node).map(|links| links.kind) {
        Some(NodeKind::Element) => doc
            .primary_styles(node)
            .is_some_and(|styles| (*styles.get_display()).outside() != DisplayOutside::None),
        Some(NodeKind::Text) | Some(NodeKind::Document) => true,
        _ => false,
    }
}

pub(crate) fn composed_transform_for_node(doc: &WaveDoc, node_id: NodeId) -> Option<(Affine, f64)> {
    doc.layout.with_view(&doc.dom, |view| {
        let piece = view.first_piece(node_id)?;
        let mut cur = Some(piece);
        let mut has_transform = false;
        while let Some(piece) = cur {
            if view.transform(piece).is_some() {
                has_transform = true;
                break;
            }
            cur = view.parent(piece);
        }
        if !has_transform {
            return None;
        }
        let matrix = view.composed_transform(piece);
        Some((Affine::new(matrix.map(f64::from)), 1.0))
    })
}

fn text_node_rect_with_scroll(doc: &WaveDoc, node: NodeId, scroll: &ScrollState) -> Option<Rect> {
    let page = page_scroll(doc);
    let rect = doc
        .layout
        .with_view(&doc.dom, |view| view.text_node_rect(node, scroll))?;
    Some(rect_from_viewport(rect, page))
}

pub(crate) fn client_rects(doc: &WaveDoc, node: NodeId) -> Vec<Rect> {
    let page = page_scroll(doc);
    doc.layout
        .client_rects(node)
        .into_iter()
        .map(|rect| rect_from_viewport(rect, page))
        .collect()
}

pub(crate) fn physical_rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

pub(super) fn is_br_element(doc: &Document, node: NodeId) -> bool {
    has_local_name(doc, node, "br")
}

/// The piece with the text of the box of `piece`. A sticky box keeps its lines in an unnamed
/// child for the same box.
fn text_piece(view: LayoutView<'_>, piece: Piece) -> Piece {
    if !view.is_sticky(piece) {
        return piece;
    }
    let box_id = view.box_id(piece);
    view.children(piece)
        .find(|&child| view.node(child).is_none() && view.box_id(child) == box_id)
        .unwrap_or(piece)
}

/// The evicted text that `node` is in, or else the nearest element around it. An element can be in
/// several, because blocks in an inline element split it.
fn evicted_inline_fragments(doc: &Document, view: LayoutView<'_>, node: NodeId) -> Vec<FragmentId> {
    let mut evicted = Vec::new();
    let mut has_inline = false;
    note_fragment_lookup();
    collect_evicted_pieces(view, node, &mut evicted, &mut has_inline);
    // A node with its own inline root is in an inline context here, so an evicted text that it
    // needs is in that root; only nodes without one look for an ancestor's.
    if !evicted.is_empty() || has_inline {
        return evicted;
    }
    let mut current = flat_tree_parent(doc, node);
    let mut seen = FxHashSet::default();
    while let Some(id) = current.filter(|&id| seen.insert(id)) {
        let mut has_inline = false;
        note_fragment_lookup();
        collect_evicted_pieces(view, id, &mut evicted, &mut has_inline);
        if !evicted.is_empty() {
            return evicted;
        }
        current = flat_tree_parent(doc, id);
    }
    Vec::new()
}

/// Add the evicted pieces of `node` to `evicted`, and note whether it has an inline root.
fn collect_evicted_pieces(
    view: LayoutView<'_>,
    node: NodeId,
    evicted: &mut Vec<FragmentId>,
    has_inline: &mut bool,
) {
    for piece in view.own_pieces(node).map(|piece| text_piece(view, piece)) {
        if view.is_evicted_inline(piece) {
            evicted.push(FragmentId::from(piece));
        }
    }
    for piece in view
        .inline_pieces(node)
        .map(|piece| text_piece(view, piece))
    {
        *has_inline = true;
        if view.is_evicted_inline(piece) {
            evicted.push(FragmentId::from(piece));
        }
    }
}

/// Whether `id` is in columns that may have cut evicted text.
fn fragment_in_columns(view: LayoutView<'_>, id: FragmentId) -> bool {
    let mut current = Some(view.piece(id));
    let mut found = false;
    while let Some(piece) = current {
        if view.column_info(piece).is_some() {
            found = true;
        } else if view.is_evicted_inline(piece) {
            found = false;
        }
        current = view.parent(piece);
    }
    found
}

/// Whether the piece has a sized box of its own. What stands in for the lines of an inline element
/// does not count, since only its text has all rects of a line and says which column it is in.
fn has_sized_box_piece(view: LayoutView<'_>, piece: Piece) -> bool {
    let is_sized = view
        .border_box(piece)
        .is_some_and(|rect| rect.0.width > 0.0 && rect.0.height > 0.0);
    is_sized && !view.is_stand_in(piece)
}

/// Whether `node` has a sized box of its own.
fn has_sized_box(view: LayoutView<'_>, node: NodeId) -> bool {
    note_fragment_lookup();
    view.own_pieces(node)
        .next()
        .is_some_and(|piece| has_sized_box_piece(view, piece))
}

#[cfg(test)]
thread_local! {
    static FRAGMENT_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_fragment_lookup() {
    FRAGMENT_LOOKUPS.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
fn note_fragment_lookup() {}

struct NodeShape {
    first: Option<FragmentId>,
    sized: bool,
    live: bool,
    has_evicted: bool,
}

fn node_shape_state(doc: &WaveDoc, node: NodeId) -> NodeShape {
    note_fragment_lookup();
    doc.layout.with_view(&doc.dom, |view| {
        let (own, inline) = view.own_and_inline_first(node);
        NodeShape {
            first: own.or(inline).map(FragmentId::from),
            sized: own.is_some_and(|piece| has_sized_box_piece(view, piece)),
            live: own.is_some_and(|piece| !view.is_freed_block(piece)),
            has_evicted: view.has_evicted(),
        }
    })
}

/// Shape the evicted text that a rect read of `node` needs. A node with a sized box of its own
/// needs none, so reading every paragraph of a page leaves the offscreen ones evicted.
pub(crate) fn ensure_node_inline_shaped(doc: &mut WaveDoc, node: NodeId) {
    let has_evicted = doc.layout.with_view(&doc.dom, |view| view.has_evicted());
    let has_freed = doc.layout.has_freed_blocks();
    if !has_evicted && !has_freed {
        return;
    }
    let state = node_shape_state(doc, node);
    let (evicted, in_columns) = doc.layout.with_view(&doc.dom, |view| {
        let evicted = if state.sized || !state.has_evicted {
            Vec::new()
        } else {
            evicted_inline_fragments(&doc.dom, view, node)
        };
        let in_columns =
            state.has_evicted && state.first.is_some_and(|id| fragment_in_columns(view, id));
        (evicted, in_columns)
    });
    let needs_block = !state.live && has_freed;
    if !needs_block && !in_columns && evicted.is_empty() {
        return;
    }
    // A script can read all of a long page between two frames. Callers read one node at a time, so
    // no text that this takes the lines from is still needed.
    doc.layout.evict_far_text();
    let mut state = if has_freed {
        node_shape_state(doc, node)
    } else {
        state
    };
    if !state.live && has_freed {
        {
            let WaveDoc {
                dom, layout, text, ..
            } = &mut *doc;
            layout.ensure_block_materialized(dom, text, node);
        }
        state = node_shape_state(doc, node);
    }
    if state.has_evicted {
        if let Some(id) = state.first {
            let WaveDoc {
                dom, layout, text, ..
            } = &mut *doc;
            if layout.ensure_columns_shaped(dom, text, id) {
                state = node_shape_state(doc, node);
            }
        }
    }
    if state.sized || !state.has_evicted {
        return;
    }
    let evicted = doc.layout.with_view(&doc.dom, |view| {
        evicted_inline_fragments(&doc.dom, view, node)
    });
    let WaveDoc {
        dom, layout, text, ..
    } = doc;
    for id in evicted {
        layout.ensure_inline_shaped(dom, text, id);
    }
}

/// The rects that `getContentRects` returns. They are apart from it because a host test has no JS
/// to build its value with.
pub(crate) fn content_rects(doc: &mut WaveDoc, node: NodeId) -> Vec<Rect> {
    ensure_node_inline_shaped(doc, node);
    let scroll = doc.layout.scroll();
    let lines = doc.layout.with_view(&doc.dom, |view| {
        if has_sized_box(view, node) {
            return None;
        }
        Some(view.inline_line_rects(node, scroll))
    });
    let Some(lines) = lines.filter(|lines| !lines.is_empty()) else {
        return vec![bounding_rect_for_node(doc, node)];
    };
    let page = page_scroll(doc);
    let lines = lines.into_iter();
    lines.map(|rect| rect_from_viewport(rect, page)).collect()
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub(crate) fn bounding_rect_for_node(doc: &WaveDoc, node: NodeId) -> Rect {
    bounding_rect_for_node_with_scroll(doc, node, doc.layout.scroll())
}

pub(crate) fn bounding_rect_for_node_with_scroll(
    doc: &WaveDoc,
    node: NodeId,
    scroll: &ScrollState,
) -> Rect {
    let page = page_scroll(doc);
    let Some(links) = doc.links(node) else {
        return Rect::ZERO;
    };
    if node == doc.root() {
        return Rect::ZERO;
    }
    if links.kind == NodeKind::Text {
        return text_node_rect_with_scroll(doc, node, scroll).unwrap_or(Rect::ZERO);
    }
    if links.kind != NodeKind::Element {
        return Rect::ZERO;
    }
    let has_fragment = {
        note_fragment_lookup();
        doc.layout.with_view(&doc.dom, |view| {
            let own = view.own_pieces(node).next();
            let inline = if own.is_none() {
                view.inline_pieces(node).next()
            } else {
                None
            };
            own.or(inline).is_some_and(|piece| view.contains(piece))
        })
    };
    if !has_fragment && !has_rendered_box_chain(&doc.dom, node) {
        return Rect {
            x: 0.0,
            y: 0.0,
            width: -1.0,
            height: -1.0,
            has_box: None,
        };
    }
    if let Some(rect) = svg_descendant_rect_for_node(doc, node, true, false) {
        return rect;
    }
    if let Some(rect) = crate::layout::svg_geometry::document_rect(doc, node) {
        let (x, y) = (rect.x0 as f32, rect.y0 as f32);
        let (width, height) = ((rect.x1 - rect.x0) as f32, (rect.y1 - rect.y0) as f32);
        return Rect::resolved(x, y, width, height);
    }
    if is_br_element(&doc.dom, node) {
        let ends = doc.layout.text_rects(&doc.dom, &doc.text, node, 0..0);
        if let Some(&end) = ends.first() {
            return rect_from_viewport(end, page);
        }
    }
    let rect = doc.layout.with_view(&doc.dom, |view| {
        if let Some(rect) = view.bounding_client_rect(node, scroll) {
            return Some(rect);
        }
        let line_rects = view.inline_line_rects(node, scroll);
        union_physical(&line_rects)
    });
    if let Some(rect) = rect {
        return rect_from_viewport(rect, page);
    }
    if let Some(origin) = phantom_inline_origin(doc, node) {
        return Rect::resolved(origin.x, origin.y, 0.0, 0.0);
    }
    Rect::ZERO
}

fn is_non_replaced_inline_element(doc: &Document, node: NodeId) -> bool {
    is_inline_flow_display(doc, node)
        && doc
            .element(node)
            .is_some_and(|element| element.replaced().is_none())
}

/// An empty inline in a phantom line box has a zero-size rect at the line origin.
fn phantom_inline_origin(doc: &WaveDoc, node: NodeId) -> Option<PhysicalPoint> {
    if !is_non_replaced_inline_element(&doc.dom, node) {
        return None;
    }
    // An SVG element that is not drawn has no place, so its container must not lend it one.
    // Other elements without a box take theirs from the lines they would be in.
    let is_html = |id| doc.dom.element(id).is_some_and(|el| el.ns().is_html());
    let is_boxless = |id| {
        let is_inline = is_non_replaced_inline_element(&doc.dom, id);
        is_html(id) && (is_inline || is_display_contents(&doc.dom, id))
    };
    let mut parent = flat_tree_parent(&doc.dom, node)?;
    while doc
        .layout
        .with_view(&doc.dom, |view| view.first_piece(parent).is_none())
        && is_boxless(parent)
    {
        parent = flat_tree_parent(&doc.dom, parent)?;
    }
    doc.layout.with_view(&doc.dom, |view| {
        let piece = view.first_piece(parent)?;
        let origin = view.absolute_layout_rect(piece)?;
        for line in view.lines(piece) {
            if line.items().next().is_none() {
                let rect = line.rect();
                return Some(PhysicalPoint {
                    x: origin.x + rect.x,
                    y: origin.y + rect.y,
                });
            }
        }
        if view.lines(piece).next().is_none() {
            let edges = view.edges(piece)?;
            return Some(PhysicalPoint {
                x: origin.x + edges.border.left + edges.padding.left,
                y: origin.y + edges.border.top + edges.padding.top,
            });
        }
        None
    })
}

fn inline_line_rect_local(
    view: LayoutView<'_>,
    node: NodeId,
    line: Line<'_>,
) -> Option<PhysicalRect> {
    let line_rect = line.rect();
    let mut bounds = None;
    let mut add = |rect| bounds = Some(bounds.map_or(rect, |bounds| union_rect(bounds, rect)));
    // Inline decorations already carry the span's border box. Overlapping text
    // can belong to another element and its line height can exceed that box.
    let run_rect = |x, y, advance, vertical| {
        if vertical {
            physical_rect(x, y, line_rect.width, advance)
        } else {
            physical_rect(x, y, advance, line_rect.height)
        }
    };
    for item in line.items() {
        match item {
            ViewItem::TextRun {
                node: Some(nid),
                x,
                y,
                width,
                vertical,
                ..
            } if nid == node => {
                add(run_rect(x, y, width, vertical));
            }
            ViewItem::Decoration {
                node: Some(nid),
                rect: local,
                ..
            } if nid == node => {
                add(local);
            }
            ViewItem::Atomic { piece, x, y } if view.node(piece) == Some(node) => {
                let (width, height) = view
                    .border_box(piece)
                    .map_or((0.0, 0.0), |Rounded(rect)| (rect.width, rect.height));
                add(physical_rect(x, y, width, height));
            }
            _ => {}
        }
    }
    bounds
}

fn untransformed_inline_rects(doc: &WaveDoc, node: NodeId) -> Vec<PhysicalRect> {
    let scroll = doc.layout.scroll();
    doc.layout.with_view(&doc.dom, |view| {
        let mut out = Vec::new();
        for piece in view.line_pieces(node) {
            let Some(origin) = view.absolute_layout_rect(piece) else {
                continue;
            };
            let shift = view.sticky_shift(piece, scroll);
            let (ox, oy) = (origin.x + shift.x, origin.y + shift.y);
            for line in view.lines(piece) {
                if let Some(local) = inline_line_rect_local(view, node, line) {
                    out.push(physical_rect(
                        ox + local.x,
                        oy + local.y,
                        local.width,
                        local.height,
                    ));
                }
            }
        }
        out
    })
}

pub(super) fn attr_value<'a>(doc: &'a Document, node: NodeId, name: &str) -> Option<&'a str> {
    let element = doc.element(node)?;
    let pool = doc.attr_pool();
    let entry = element
        .attrs(pool)
        .iter()
        .find(|entry| &**pool.names.name(entry.name) == name)?;
    Some(doc.strings().get(entry.value))
}

fn svg_host_of(doc: &WaveDoc, node: NodeId) -> Option<NodeId> {
    let mut cur = doc.links(node)?.parent;
    while let Some(pid) = cur {
        let element = doc.element(pid)?;
        if !element.ns().is_svg() {
            break;
        }
        if doc.svgs.get(pid).is_some() {
            return Some(pid);
        }
        cur = doc.links(pid)?.parent;
    }
    None
}

fn svg_lookup_key(doc: &WaveDoc, host: NodeId, node: NodeId) -> String {
    match attr_value(doc, node, "id").filter(|id| !id.is_empty()) {
        Some(id) => id.to_string(),
        None => {
            let id = doc.svgs.synthetic_id(&doc.dom, host, node);
            id.unwrap_or_default()
        }
    }
}

fn svg_node_bbox(
    doc: &WaveDoc,
    tree: &usvg::Tree,
    host: NodeId,
    node: NodeId,
    depth: u32,
    clipped: bool,
) -> Option<usvg::Rect> {
    let element = doc.element(node)?;
    if !element.ns().is_svg() {
        return None;
    }
    let key = svg_lookup_key(doc, host, node);
    if let Some(unode) = tree.node_by_id(&key) {
        let bbox = unode.abs_bounding_box().or_else(|| {
            usvg::Rect::from_xywh(0.0, 0.0, 0.0, 0.0)?.transform(unode.abs_transform())
        })?;
        return match clipped {
            true => svg_apply_ancestor_clips(doc, tree, host, node, bbox),
            false => Some(bbox),
        };
    }
    if depth >= 32 {
        return None;
    }
    let mut union: Option<usvg::Rect> = None;
    for child_id in doc.children(node) {
        if doc.element(child_id).is_none() {
            continue;
        }
        let Some(rect) = svg_node_bbox(doc, tree, host, child_id, depth + 1, clipped) else {
            continue;
        };
        union_usvg_rect(&mut union, rect)?;
    }
    union
}

fn union_usvg_rect(union: &mut Option<usvg::Rect>, rect: usvg::Rect) -> Option<()> {
    *union = Some(match *union {
        None => rect,
        Some(current) => usvg::Rect::from_ltrb(
            current.left().min(rect.left()),
            current.top().min(rect.top()),
            current.right().max(rect.right()),
            current.bottom().max(rect.bottom()),
        )?,
    });
    Some(())
}

fn svg_clip_path_bbox(clip: &usvg::ClipPath) -> Option<usvg::Rect> {
    let root = clip.root();
    if let Some(bbox) = root.bounding_box() {
        if bbox.width() > 0.0 && bbox.height() > 0.0 {
            return Some(bbox);
        }
    }
    let mut union: Option<usvg::Rect> = None;
    for child in root.children() {
        let Some(rect) = child.abs_bounding_box() else {
            continue;
        };
        union_usvg_rect(&mut union, rect)?;
    }
    union
}

fn svg_apply_ancestor_clips(
    doc: &WaveDoc,
    tree: &usvg::Tree,
    host: NodeId,
    node: NodeId,
    mut bbox: usvg::Rect,
) -> Option<usvg::Rect> {
    let mut current = Some(node);
    while let Some(id) = current {
        let element = doc.element(id)?;
        if !element.ns().is_svg() {
            break;
        }
        if id != host {
            let key = svg_lookup_key(doc, host, id);
            if let Some(usvg::Node::Group(group)) = tree.node_by_id(&key) {
                if let Some(clip) = group.clip_path() {
                    let clip_box = svg_clip_path_bbox(clip)?.transform(group.abs_transform())?;
                    bbox = usvg::Rect::from_ltrb(
                        bbox.left().max(clip_box.left()),
                        bbox.top().max(clip_box.top()),
                        bbox.right().min(clip_box.right()),
                        bbox.bottom().min(clip_box.bottom()),
                    )?;
                }
            }
        }
        if id == host {
            break;
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    Some(bbox)
}

fn svg_descendant_rect_for_node(
    doc: &WaveDoc,
    node_id: NodeId,
    transformed: bool,
    clipped: bool,
) -> Option<Rect> {
    let element = doc.element(node_id)?;
    if !element.ns().is_svg() {
        return None;
    }
    let host = svg_host_of(doc, node_id)?;
    let tree = doc.svgs.tree(host)?;
    let (content, edges, origin, matrix) = doc.layout.with_view(&doc.dom, |view| {
        let host_piece = view.first_piece(host)?;
        let Rounded(host_rect) = view.border_box(host_piece)?;
        if host_rect.width <= 0.0 || host_rect.height <= 0.0 {
            return None;
        }
        let Rounded(content) = view.content_box(host_piece)?;
        let edges = view.edges(host_piece)?;
        Some((
            content,
            edges,
            view.doc_position(host_piece).unwrap_or_default(),
            view.composed_transform(host_piece),
        ))
    })?;
    let (border, padding) = (edges.border, edges.padding);
    let bbox = match svg_node_bbox(doc, tree, host, node_id, 0, clipped) {
        Some(bbox) => bbox,
        None if &**doc.tag_name(element) == "svg" => {
            let styles = doc.primary_styles(node_id);
            let hidden = styles
                .as_deref()
                .is_some_and(|styles| (*styles.get_display()).outside() == DisplayOutside::None);
            if hidden {
                return None;
            }
            let css = styles.as_deref().map(extract_box_style);
            let positive_px = |value: LengthPctAuto| match value {
                LengthPctAuto::Px(px) if px.is_finite() && px > 0.0 => Some(px),
                _ => None,
            };
            let css_width = css.as_ref().and_then(|style| positive_px(style.width));
            let css_height = css.as_ref().and_then(|style| positive_px(style.height));
            let attr_length = |name: &str| {
                attr_value(&doc.dom, node_id, name)
                    .and_then(|value| value.trim().parse::<f32>().ok())
                    .filter(|value| value.is_finite() && *value > 0.0)
            };
            let width = css_width.or_else(|| attr_length("width")).unwrap_or(300.0);
            let height = css_height
                .or_else(|| attr_length("height"))
                .unwrap_or(150.0);
            usvg::Rect::from_xywh(0.0, 0.0, width, height)?
        }
        None => return None,
    };
    let aspect = match doc.element(host).and_then(|element| element.replaced()) {
        Some(ReplacedData::Svg(snapshot)) => snapshot.aspect_ratio,
        _ => None,
    };
    let (fit_x, fit_y, scale_x, scale_y) = if aspect.is_none() {
        (0.0f32, 0.0f32, 1.0f32, 1.0f32)
    } else {
        let svg_w = tree.size().width();
        let svg_h = tree.size().height();
        if svg_w <= 0.0 || svg_h <= 0.0 {
            return None;
        }
        let scale = (content.width / svg_w).min(content.height / svg_h);
        (
            (content.width - svg_w * scale) / 2.0,
            (content.height - svg_h * scale) / 2.0,
            scale,
            scale,
        )
    };
    let origin_x = origin.x + border.left + padding.left + fit_x;
    let origin_y = origin.y + border.top + padding.top + fit_y;
    let x0 = origin_x + bbox.x() * scale_x;
    let y0 = origin_y + bbox.y() * scale_y;
    let x1 = x0 + bbox.width() * scale_x;
    let y1 = y0 + bbox.height() * scale_y;
    let (x0, y0, x1, y1) = if transformed {
        let affine = Affine::new(matrix.map(f64::from));
        let local = kurbo::Rect::new(
            (x0 - origin.x) as f64,
            (y0 - origin.y) as f64,
            (x1 - origin.x) as f64,
            (y1 - origin.y) as f64,
        );
        let transformed_rect = affine.transform_rect_bbox(local);
        (
            transformed_rect.x0 as f32,
            transformed_rect.y0 as f32,
            transformed_rect.x1 as f32,
            transformed_rect.y1 as f32,
        )
    } else {
        (x0, y0, x1, y1)
    };
    Some(Rect::resolved(x0, y0, x1 - x0, y1 - y0))
}

fn node_edges(doc: &WaveDoc, node: NodeId) -> Option<Edges> {
    doc.layout.with_view(&doc.dom, |view| {
        view.first_piece(node).and_then(|piece| view.edges(piece))
    })
}

fn node_padding(doc: &WaveDoc, node: NodeId) -> PhysicalEdges {
    node_edges(doc, node).map_or_else(PhysicalEdges::default, |edges| edges.padding)
}

fn node_border(doc: &WaveDoc, node: NodeId) -> PhysicalEdges {
    node_edges(doc, node).map_or_else(PhysicalEdges::default, |edges| edges.border)
}

fn rect_edges(rect: &Rect) -> [f32; 4] {
    [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height]
}

fn intersect_edges(a: [f32; 4], b: [f32; 4]) -> Option<[f32; 4]> {
    let out = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    (out[0] <= out[2] && out[1] <= out[3]).then_some(out)
}

fn resolve_margins(margins: &[f32], width: f32, height: f32) -> [f32; 4] {
    std::array::from_fn(|side| {
        let value = margins.get(side * 2).copied().unwrap_or(0.0);
        let percent = margins.get(side * 2 + 1).copied().unwrap_or(0.0);
        if !value.is_finite() || !percent.is_finite() {
            return 0.0;
        }
        if percent == 0.0 {
            return value;
        }
        (value * if side % 2 == 0 { height } else { width } / 100.0).clamp(-f32::MAX, f32::MAX)
    })
}

fn padding_edges_for_node(doc: &WaveDoc, node: NodeId, [l, t, r, b]: [f32; 4]) -> [f32; 4] {
    let border = node_border(doc, node);
    let (left, top) = (l + border.left, t + border.top);
    [
        left,
        top,
        (r - border.right).max(left),
        (b - border.bottom).max(top),
    ]
}

/// Whether `style` makes its element the containing block of `position: fixed` descendants.
pub(crate) fn establishes_fixed_containing_block(style: &ComputedValues) -> bool {
    use style::values::computed::{Perspective, Rotate, Scale, Translate};
    use style::values::specified::box_::{Contain, WillChangeBits};

    let box_style = style.get_box();
    let transformed = !box_style.transform.0.is_empty()
        || !matches!(box_style.translate, Translate::None)
        || !matches!(box_style.rotate, Rotate::None)
        || !matches!(box_style.scale, Scale::None)
        || !matches!(box_style.perspective, Perspective::None);
    let will_change = box_style.will_change.bits.intersects(
        WillChangeBits::TRANSFORM
            | WillChangeBits::PERSPECTIVE
            | WillChangeBits::FIXPOS_CB_NON_SVG
            | WillChangeBits::CONTAIN,
    );
    let contained = box_style
        .contain
        .intersects(Contain::LAYOUT | Contain::PAINT)
        || *style.get_content_visibility() == style::values::computed::ContentVisibility::Auto;
    let effects = style.get_effects();

    transformed
        || will_change
        || contained
        || !effects.filter.0.is_empty()
        || !effects.backdrop_filter.0.is_empty()
}

fn containing_block_of(doc: &Document, node: NodeId) -> Option<NodeId> {
    let position = doc
        .primary_styles(node)
        .map_or(Position::Static, |styles| *styles.get_box().get_position());
    let mut current = flat_tree_parent(doc, node);
    for _ in 0..4096 {
        let id = current?;
        if id == node {
            break;
        }
        let parent = doc.links(id)?;
        if parent.kind == NodeKind::Element {
            if let Some(styles) = doc.primary_styles(id) {
                let establishes = match position {
                    Position::Fixed => establishes_fixed_containing_block(&styles),
                    Position::Absolute => {
                        *styles.get_box().get_position() != Position::Static
                            || establishes_fixed_containing_block(&styles)
                    }
                    _ => (*styles.get_display()).outside() != DisplayOutside::None,
                };
                if establishes {
                    return Some(id);
                }
            }
        }
        current = flat_tree_parent(doc, id);
    }
    None
}

fn has_clip_path(doc: &Document, node: NodeId) -> bool {
    doc.primary_styles(node)
        .is_some_and(|styles| !matches!(styles.get_clip_path().clone(), ClipPath::None))
}

fn clip_path_edges(doc: &WaveDoc, node: NodeId, [l, t, r, b]: [f32; 4]) -> Option<[f32; 4]> {
    let styles = doc.primary_styles(node)?;
    let clip_path = styles.get_clip_path().clone();
    let padding = node_padding(doc, node);
    let reference = |geometry: &ShapeGeometryBox| match geometry {
        ShapeGeometryBox::ShapeBox(ShapeBox::PaddingBox) => {
            padding_edges_for_node(doc, node, [l, t, r, b])
        }
        ShapeGeometryBox::FillBox | ShapeGeometryBox::ShapeBox(ShapeBox::ContentBox) => {
            let [l, t, r, b] = padding_edges_for_node(doc, node, [l, t, r, b]);
            [
                l + padding.left,
                t + padding.top,
                (r - padding.right).max(l + padding.left),
                (b - padding.bottom).max(t + padding.top),
            ]
        }
        _ => [l, t, r, b],
    };
    match clip_path {
        ClipPath::Box(geometry) => Some(reference(&geometry)),
        ClipPath::Shape(shape, geometry) => {
            let GenericBasicShape::Rect(inset) = &*shape else {
                return None;
            };
            let [l, t, r, b] = reference(&geometry);
            let px = |lp: &style::values::computed::LengthPercentage, basis: f32| {
                lp.resolve(CSSPixelLength::new(basis)).px()
            };
            let (w, h) = (r - l, b - t);
            let left = l + px(&inset.rect.3, w);
            let top = t + px(&inset.rect.0, h);
            Some([
                left,
                top,
                (r - px(&inset.rect.1, w)).max(left),
                (b - px(&inset.rect.2, h)).max(top),
            ])
        }
        _ => None,
    }
}

fn clip_to_containing_blocks(
    doc: &WaveDoc,
    memo: &mut ClipMemo,
    target: NodeId,
    root: Option<NodeId>,
    scroll_margin: &[f32],
    mut rect: [f32; 4],
) -> Option<[f32; 4]> {
    let root_element = root_element(&doc.dom);
    let body_propagates =
        root_element.is_some_and(|id| overflow_clips(&doc.dom, id) == (false, false));
    if let Some(clipped) = svg_descendant_rect_for_node(doc, target, true, true) {
        rect = intersect_edges(rect, rect_edges(&clipped))?;
    }
    if has_clip_path(&doc.dom, target) {
        let border_box = rect_edges(&bounding_rect_for_node(doc, target));
        if let Some(shape) = clip_path_edges(doc, target, border_box) {
            rect = intersect_edges(rect, shape)?;
        }
    }
    let mut node = target;
    for _ in 0..4096 {
        let Some(id) = containing_block_of(&doc.dom, node) else {
            return root.is_none().then_some(rect);
        };
        if Some(id) == root {
            return Some(rect);
        }
        if id == node {
            break;
        }
        node = id;
        let is_body = doc.links(node).and_then(|links| links.parent) == root_element
            && is_body_element(&doc.dom, node);
        if Some(node) == root_element || (is_body && body_propagates) {
            continue;
        }
        let cached = *memo.entry(node).or_insert_with(|| {
            let (clip_x, clip_y) = overflow_clips(&doc.dom, node);
            let has_shape = has_clip_path(&doc.dom, node);
            let border_box = (has_shape || clip_x || clip_y)
                .then(|| rect_edges(&bounding_rect_for_node(doc, node)));
            let shape_clip = match border_box {
                Some(edges) if has_shape => Some(clip_path_edges(doc, node, edges)?),
                _ => None,
            };
            Some((clip_x, clip_y, border_box, shape_clip))
        });
        let (clip_x, clip_y, border_box, shape_clip) = cached?;
        if !clip_x && !clip_y && shape_clip.is_none() {
            continue;
        }
        let border_box = match border_box {
            Some(edges) => edges,
            None => rect_edges(&bounding_rect_for_node(doc, node)),
        };
        let padding_box = padding_edges_for_node(doc, node, border_box);
        let grow = |[l, t, r, b]: [f32; 4]| {
            if !is_scroll_container(&doc.dom, node) {
                return [l, t, r, b];
            }
            let [top, right, bottom, left] = resolve_margins(
                scroll_margin,
                padding_box[2] - padding_box[0],
                padding_box[3] - padding_box[1],
            );
            [l - left, t - top, r + right, b + bottom]
        };
        let mut clip = grow(padding_box);
        if !clip_x {
            (clip[0], clip[2]) = (f32::NEG_INFINITY, f32::INFINITY);
        }
        if !clip_y {
            (clip[1], clip[3]) = (f32::NEG_INFINITY, f32::INFINITY);
        }
        if let Some(shape) = shape_clip {
            clip = intersect_edges(clip, grow(shape))?;
        }
        rect = intersect_edges(rect, clip)?;
    }
    root.is_none().then_some(rect)
}

fn node_box_geometry(doc: &WaveDoc, node: NodeId) -> Option<(f32, f32, f32, f32)> {
    let scroll = doc.layout.scroll();
    let is_text = doc
        .links(node)
        .is_some_and(|links| links.kind == NodeKind::Text);
    let page = page_scroll(doc);
    let measured = doc.layout.with_view(&doc.dom, |view| {
        if let Some(piece) = view.own_pieces(node).next() {
            if let Some(Rounded(rect)) = view.border_box(piece) {
                let origin = view.absolute_layout_rect(piece).unwrap_or_default();
                let shift = view.sticky_shift(piece, scroll);
                return Some((
                    origin.x + shift.x,
                    origin.y + shift.y,
                    rect.width,
                    rect.height,
                ));
            }
        }
        if is_text {
            let union = view.text_node_rect(node, scroll)?;
            return Some((
                union.x + page.x,
                union.y + page.y,
                union.width,
                union.height,
            ));
        }
        let bounds = view.split_inline_offset_box(node)?;
        Some((bounds.x, bounds.y, bounds.width, bounds.height))
    });
    if measured.is_some() {
        return measured;
    }
    let inline_rects = untransformed_inline_rects(doc, node);
    if let Some(union) = union_physical(&inline_rects) {
        return Some((union.x, union.y, union.width, union.height));
    }
    // A block can split a positioned inline without leaving an inline fragment.
    // The empty first line still supplies the offset parent's origin.
    phantom_inline_origin(doc, node).map(|origin| (origin.x, origin.y, 0.0, 0.0))
}

/// Whether `node` is rendered in the flat tree, not an unassigned light child or slot fallback.
fn in_rendered_flat_tree(doc: &Document, node: NodeId) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else {
            return false;
        };
        if id == doc.root() {
            return true;
        }
        let Some(links) = doc.links(id) else {
            return false;
        };
        let Some(parent) = links.parent else {
            return false;
        };
        if doc.element(parent).is_some() {
            if doc.attached_shadow_root_id(parent).is_some() && doc.assigned_slot(id).is_none() {
                return false;
            }
            let is_slot = doc
                .element(parent)
                .is_some_and(|element| &**doc.tag_name(element) == "slot");
            if is_slot
                && doc
                    .assigned_nodes(parent)
                    .is_some_and(|nodes| !nodes.is_empty())
                && doc.assigned_slot(id) != Some(parent)
            {
                return false;
            }
        }
        cur = flat_tree_parent(doc, id);
    }
    false
}

fn is_fixed_offset_parent(doc: &Document, node: NodeId) -> bool {
    let Some(styles) = doc.primary_styles(node) else {
        return false;
    };
    !is_display_contents(doc, node) && establishes_fixed_containing_block(&styles)
}

/// The offset parent of `node`, which must generate a box: then each flat-tree ancestor does too.
fn offset_parent_of(doc: &Document, node: NodeId, own_position: Position) -> Option<NodeId> {
    // Without shadow roots, each flat-tree ancestor is a DOM ancestor too.
    // Only slotted content needs the extra walk to exclude shadow-only parents.
    let has_shadow_roots = doc.has_shadow_roots();
    let mut ancestors = FxHashSet::default();
    if has_shadow_roots {
        let mut cur = doc.links(node).and_then(|links| links.parent);
        for _ in 0..4096 {
            let Some(id) = cur else {
                break;
            };
            ancestors.insert(id);
            cur = doc
                .links(id)
                .and_then(|links| links.parent)
                .or_else(|| flat_tree_parent(doc, id));
        }
    }
    let mut need_fixed_cb = own_position == Position::Fixed;
    let mut cur = flat_tree_parent(doc, node);
    for _ in 0..4096 {
        let Some(pid) = cur else {
            break;
        };
        let Some(p) = doc.links(pid) else {
            break;
        };
        if p.kind == NodeKind::Element {
            let styles = doc.primary_styles(pid);
            let p_position = styles
                .as_deref()
                .map_or(Position::Static, |styles| *styles.get_box().get_position());
            let p_contained = styles.as_deref().is_some_and(|styles| {
                let box_style = styles.get_box();
                *styles.get_content_visibility() == style::values::computed::ContentVisibility::Auto
                    || box_style.contain.intersects(
                        style::values::specified::box_::Contain::LAYOUT
                            | style::values::specified::box_::Contain::PAINT
                            | style::values::specified::box_::Contain::CONTENT
                            | style::values::specified::box_::Contain::STRICT,
                    )
            });
            let p_is_ancestor = !has_shadow_roots || ancestors.contains(&pid);
            if need_fixed_cb {
                if !is_fixed_offset_parent(doc, pid) {
                    cur = flat_tree_parent(doc, pid);
                    continue;
                }
                if p_is_ancestor {
                    return Some(pid);
                }
                need_fixed_cb = p_position == Position::Fixed;
            } else if p_is_ancestor {
                let p_name = doc.element(pid).map_or("", |el| &**doc.tag_name(el));
                let table_part =
                    own_position == Position::Static && matches!(p_name, "td" | "th" | "table");
                if p_position != Position::Static || p_name == "body" || table_part || p_contained {
                    return Some(pid);
                }
            } else if p_position == Position::Fixed {
                need_fixed_cb = true;
            }
        }
        cur = flat_tree_parent(doc, pid);
    }
    None
}

// The TypeScript shape of OffsetMetrics.
#[wasm_bindgen(typescript_custom_section)]
const TS_OFFSET_METRICS: &str = r#"
export interface KsOffsetMetrics {
    parent: number;
    top: number;
    left: number;
    width: number;
    height: number;
}
"#;

#[derive(Debug, Serialize)]
pub(crate) struct OffsetMetrics {
    pub(crate) parent: f64,
    pub(crate) top: f64,
    pub(crate) left: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

impl OffsetMetrics {
    fn all_finite(&self) -> bool {
        [self.parent, self.top, self.left, self.width, self.height]
            .iter()
            .all(|value| value.is_finite())
    }
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "setLayoutMode")]
    pub fn set_layout_mode(&self, mode: &str) {
        let new_mode = match mode {
            "off" | "OFF" | "Off" | "none" => LayoutMode::Off,
            _ => LayoutMode::Full,
        };
        let prev = self.layout_mode.get();
        if prev == new_mode {
            return;
        }
        self.layout_mode.set(new_mode);
        if new_mode == LayoutMode::Full {
            self.layout_dirty.set(true);
        }
    }

    #[wasm_bindgen(js_name = "layoutMode")]
    pub fn layout_mode_str(&self) -> &str {
        match self.layout_mode.get() {
            LayoutMode::Full => "full",
            LayoutMode::Off => "off",
        }
    }

    #[wasm_bindgen(js_name = "viewportSize")]
    pub fn viewport_size(&self) -> Vec<u32> {
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return vec![800, 600],
        };
        let viewport = doc.viewport();
        vec![
            viewport.width.round().max(0.0) as u32,
            viewport.height.round().max(0.0) as u32,
        ]
    }

    #[wasm_bindgen(js_name = "getBoundingClientRect")]
    pub fn get_bounding_client_rect(&self, node_id: u32) -> Option<Vec<f64>> {
        if self.layout_mode.get() == LayoutMode::Off {
            return Some(rect_to_numbers(&Rect::ZERO));
        }
        let internal_id = self.resolve_node_id(node_id);
        self.materialize_skipped_ancestors(internal_id);
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(doc) => doc,
            Err(_) => return None,
        };
        let rect_result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let Some(node) = internal_id else {
                return Rect::ZERO;
            };
            ensure_node_inline_shaped(&mut doc, node);
            bounding_rect_for_node(&doc, node)
        }));
        drop(doc);
        let rect = rect_result.unwrap_or(Rect::ZERO);
        Some(rect_to_numbers(&rect))
    }

    /// Per-line content rects for `DOM.getContentQuads`: one rect per line box
    /// for an inline node, and the single border box otherwise.
    #[wasm_bindgen(js_name = "getContentRects")]
    pub fn get_content_rects(&self, node_id: u32) -> Option<Vec<f64>> {
        if self.layout_mode.get() == LayoutMode::Off {
            return Some(Vec::new());
        }
        let internal_id = self.resolve_node_id(node_id);
        self.materialize_skipped_ancestors(internal_id);
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(doc) => doc,
            Err(_) => return None,
        };
        let rects = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            internal_id.map_or_else(Vec::new, |node| content_rects(&mut doc, node))
        }))
        .unwrap_or_default();
        drop(doc);
        Some(rects_to_numbers(&rects))
    }

    /// ResizeObserver's two boxes in one call: `[contentWidth, contentHeight, borderWidth,
    /// borderHeight]` from the layout box, so transforms do not count.
    #[wasm_bindgen(js_name = "resizeObserverBoxes")]
    pub fn resize_observer_boxes(&self, node_id: u32, resolve: bool) -> Vec<f32> {
        if self.layout_mode.get() == LayoutMode::Off {
            return Vec::new();
        }
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        if resolve {
            self.materialize_skipped_ancestors(Some(internal_id));
        }
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return Vec::new();
        };
        ensure_node_inline_shaped(&mut doc, internal_id);
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let links = doc.links(internal_id)?;
            if !matches!(links.kind, NodeKind::Element | NodeKind::Document) {
                return None;
            }
            if !generates_box(&doc.dom, internal_id) {
                return Some(vec![0.0; 4]);
            }
            let boxes = doc
                .layout
                .with_view(&doc.dom, |view| view.resize_observer_boxes(internal_id));
            Some(match boxes {
                Some([cw, ch, bw, bh]) => vec![cw, ch, bw, bh],
                None => vec![0.0; 4],
            })
        }));
        drop(doc);
        result.ok().flatten().unwrap_or_default()
    }

    /// Where all targets of all Intersection Observers are in the last layout. `observers` has the
    /// id of the root, or -1, and the number of targets for each observer.
    #[wasm_bindgen(js_name = "intersectionGeometries")]
    pub fn intersection_geometries(
        &self,
        observers: &[i32],
        margins: &[f32],
        targets: &[u32],
        scroll_x: f32,
        scroll_y: f32,
    ) -> Option<Vec<f64>> {
        let mut doc_guard = self.doc.try_borrow_mut().ok()?;
        let doc: &mut WaveDoc = &mut doc_guard;
        let mut numbers = Vec::with_capacity(targets.len() * NUMBERS_PER_TARGET);
        let mut targets = targets.iter();
        let margins = margins.chunks_exact(VALUES_PER_OBSERVER);
        let mut clip_memo = ClipMemo::default();
        for (observer, margins) in observers.chunks_exact(2).zip(margins) {
            let connected = |doc: &WaveDoc, id: u32| {
                let id = self.resolve_node_id(id)?;
                node_connected(&doc.dom, id).then_some(id)
            };
            let (root_margin, scroll_margin) = margins.split_at(VALUES_PER_OBSERVER / 2);
            let root = u32::try_from(observer[0])
                .ok()
                .and_then(|id| connected(doc, id));
            let count = usize::try_from(observer[1]).unwrap_or(0);
            for &target in targets.by_ref().take(count) {
                let target = connected(doc, target);
                let geometry = panic::catch_unwind(panic::AssertUnwindSafe(|| {
                    for id in [root, target].into_iter().flatten() {
                        ensure_node_inline_shaped(doc, id);
                    }
                    intersection_geometry_for(
                        doc,
                        &mut clip_memo,
                        target,
                        root,
                        root_margin,
                        scroll_margin,
                        scroll_x,
                        scroll_y,
                    )
                }));
                geometry.unwrap_or_default().write(&mut numbers);
            }
        }
        Some(numbers)
    }

    #[wasm_bindgen(
        js_name = "offsetMetrics",
        unchecked_return_type = "KsOffsetMetrics | null"
    )]
    pub fn offset_metrics(&self, node_id: u32) -> Result<JsValue, JsError> {
        match self.offset_metrics_for(node_id) {
            Some(metrics) if metrics.all_finite() => crate::json_js::to_js(&metrics),
            Some(metrics) => {
                serde_wasm_bindgen::to_value(&metrics).map_err(|e| JsError::new(&e.to_string()))
            }
            None => Ok(JsValue::NULL),
        }
    }
}

fn node_connected(doc: &Document, node: NodeId) -> bool {
    let mut current = Some(node);
    for _ in 0..4096 {
        let Some(id) = current else {
            return false;
        };
        if id == doc.root() {
            return true;
        }
        current = flat_tree_parent(doc, id);
    }
    false
}

fn intersection_geometry_for(
    doc: &WaveDoc,
    clip_memo: &mut ClipMemo,
    target_internal: Option<NodeId>,
    root_internal: Option<NodeId>,
    root_margin: &[f32],
    scroll_margin: &[f32],
    scroll_x: f32,
    scroll_y: f32,
) -> IntersectionGeometry {
    let boxed = |id: Option<NodeId>| {
        id.and_then(|id| doc.links(id).map(|_| id))
            .map(|id| (id, bounding_rect_for_node(doc, id)))
            .filter(|(id, rect)| rect.has_box == Some(true) && generates_own_box(&doc.dom, *id))
    };
    let root = match root_internal {
        None => {
            let viewport = doc.viewport();
            Some([
                scroll_x,
                scroll_y,
                scroll_x + viewport.width,
                scroll_y + viewport.height,
            ])
        }
        Some(id) => boxed(Some(id)).map(|(node, rect)| {
            if is_table_box(&doc.dom, node) || overflow_clips(&doc.dom, node) == (false, false) {
                rect_edges(&rect)
            } else {
                padding_edges_for_node(doc, node, rect_edges(&rect))
            }
        }),
    };
    let target = boxed(target_internal);
    let Some(root) = root else {
        return IntersectionGeometry {
            target: target
                .map(|(_, rect)| viewport_rect(&rect, scroll_x, scroll_y))
                .unwrap_or_default(),
            ..IntersectionGeometry::default()
        };
    };
    let Some((target_node, target)) = target else {
        return IntersectionGeometry {
            root_bounds: Some(ViewportRect::default()),
            ..IntersectionGeometry::default()
        };
    };
    let [top, right, bottom, left] =
        resolve_margins(root_margin, root[2] - root[0], root[3] - root[1]);
    let mut expanded = [
        root[0] - left,
        root[1] - top,
        root[2] + right,
        root[3] + bottom,
    ];
    let root_bounds = expanded;
    if root_internal.is_none() {
        let [top, right, bottom, left] =
            resolve_margins(scroll_margin, root[2] - root[0], root[3] - root[1]);
        expanded = [
            expanded[0] - left,
            expanded[1] - top,
            expanded[2] + right,
            expanded[3] + bottom,
        ];
    }
    let to_viewport = |[l, t, r, b]: [f32; 4]| {
        let edges = [l - scroll_x, t - scroll_y, r - scroll_x, b - scroll_y];
        let [l, t, r, b] = edges.map(f64::from);
        [l, t, r - l, b - t]
    };
    let area = |edges: [f32; 4]| {
        let [l, t, r, b] = edges.map(f64::from);
        (r - l) * (b - t)
    };
    let intersection = (root_internal != Some(target_node))
        .then(|| {
            clip_to_containing_blocks(
                doc,
                clip_memo,
                target_node,
                root_internal,
                scroll_margin,
                rect_edges(&target),
            )
        })
        .flatten()
        .and_then(|clipped| intersect_edges(clipped, expanded));
    let target_area = area(rect_edges(&target));
    IntersectionGeometry {
        target: viewport_rect(&target, scroll_x, scroll_y),
        root_bounds: Some(to_viewport(root_bounds)),
        intersection_rect: intersection.map(to_viewport).unwrap_or_default(),
        is_intersecting: intersection.is_some(),
        intersection_ratio: match intersection {
            None => 0.0,
            Some(_) if target_area <= 0.0 => 1.0,
            Some(edges) => (area(edges) / target_area).min(1.0),
        },
    }
}

impl DomHandle {
    /// [`offset_metrics`](Self::offset_metrics) without the JS serialization, which host tests
    /// cannot build.
    pub(crate) fn offset_metrics_for(&self, node_id: u32) -> Option<OffsetMetrics> {
        let internal_id = self.resolve_node_id(node_id)?;
        self.materialize_skipped_ancestors(Some(internal_id));
        with_layout_doc(self, |this, doc| {
            ensure_node_inline_shaped(doc, internal_id);
            this.offset_metrics_inner(doc, internal_id)
        })
        .flatten()
    }

    fn offset_metrics_inner(&self, doc: &WaveDoc, node: NodeId) -> Option<OffsetMetrics> {
        let links = doc.links(node)?;
        let zero = || OffsetMetrics {
            parent: -1.0,
            top: 0.0,
            left: 0.0,
            width: 0.0,
            height: 0.0,
        };
        if links.kind != NodeKind::Element {
            return Some(zero());
        }
        let own_position = doc
            .primary_styles(node)
            .map_or(Position::Static, |styles| *styles.get_box().get_position());
        let boxless = doc.primary_styles(node).map_or(true, |styles| {
            (*styles.get_display()).outside() == DisplayOutside::None
        });
        if boxless || !generates_box(&doc.dom, node) || !in_rendered_flat_tree(&doc.dom, node) {
            return Some(zero());
        }
        let geometry = node_box_geometry(doc, node);
        let (width, height) = geometry.map_or((0.0, 0.0), |(_, _, w, h)| (w, h));
        let metrics = |parent: f64, left: f32, top: f32| OffsetMetrics {
            parent,
            top: f64::from(top),
            left: f64::from(left),
            width: f64::from(width),
            height: f64::from(height),
        };
        let root = root_element(&doc.dom);
        if Some(node) == root || is_body_element(&doc.dom, node) {
            return Some(metrics(-1.0, 0.0, 0.0));
        }
        let Some(op_id) = offset_parent_of(&doc.dom, node, own_position) else {
            let (x, y) = geometry.map_or((0.0, 0.0), |(x, y, _, _)| (x, y));
            return Some(metrics(-1.0, x, y));
        };
        let Some(op_geometry) = node_box_geometry(doc, op_id) else {
            return Some(zero());
        };
        let (node_x, node_y) = geometry.map_or((0.0, 0.0), |(x, y, _, _)| (x, y));
        let (op_x, op_y) = (op_geometry.0, op_geometry.1);
        let parent = f64::from(self.external_node_id(op_id));
        if is_body_element(&doc.dom, op_id) {
            return Some(metrics(parent, node_x, node_y));
        }
        let (padding_x, padding_y) =
            if is_table_box(&doc.dom, op_id) || is_non_replaced_inline_element(&doc.dom, op_id) {
                (op_x, op_y)
            } else {
                let border = node_border(doc, op_id);
                (op_x + border.left, op_y + border.top)
            };
        Some(metrics(parent, node_x - padding_x, node_y - padding_y))
    }
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "setViewport")]
    pub fn set_viewport(&self, width: u32, height: u32) {
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(doc) => doc,
            Err(_) => return,
        };
        let current = doc.viewport();
        if current.width == width as f32 && current.height == height as f32 {
            return;
        }
        let width_changed = current.width != width as f32;
        doc.set_viewport_with_scale(width as f32, height as f32, 1.0, emulated_color_scheme());
        if width_changed {
            doc.handle_messages();
        }
        drop(doc);
        self.layout_dirty.set(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::client_rects::element_rects;

    fn section(prefix: &str) -> String {
        format!(
            "<p class=narrow id={prefix}-p>some <b id={prefix}-b>nested \
             <i id={prefix}-i>inline</i> text</b> and <a id={prefix}-a>a \
             <span id={prefix}-s>link</span></a><br id={prefix}-br> after</p>\
             <div id={prefix}-contents class=contents><span id={prefix}-cs>contents child</span></div>\
             <table id={prefix}-table><tr><td id={prefix}-cell>cell \
             <b id={prefix}-cb>bold</b></td></tr></table>\
             <div id={prefix}-scroll class=scroll><p id={prefix}-sp>scrolled \
             <span id={prefix}-ss>span</span> text that wraps</p></div>\
             <p class=narrow id={prefix}-split>before <a id={prefix}-split-a>link \
             <span id={prefix}-split-block style='display:block'>block</span> after</a></p>"
        )
    }

    fn build(evict: bool) -> (DomHandle, Vec<u32>) {
        let html = format!(
            "<!DOCTYPE html><html><head><style>\
             body{{margin:0;font:16px/20px serif}}p{{margin:0}}\
             .narrow{{width:150px}}.contents{{display:contents}}\
             .scroll{{width:120px;height:15px;overflow:auto}}#host{{width:80px;height:40px}}\
             .spacer{{height:5000px}}</style></head><body>{}<div id=host></div>\
             <div class=spacer></div>{}</body></html>",
            section("near"),
            section("far")
        );
        let dom = DomHandle::new(&html, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.doc_for_test()
            .borrow_mut()
            .layout
            .set_inline_eviction_enabled(evict);
        let host = dom.query_selector("#host").unwrap() as u32;
        let root = dom.attach_shadow(host, "open") as u32;
        let shadow = dom.create_element("div");
        assert!(dom.set_attribute(shadow, "style", "width:60px;height:30px"));
        assert!(dom.append_child_node(root, shadow));
        dom.resolve_layout();
        let scroller = dom.query_selector("#near-scroll").unwrap() as u32;
        let _ = dom.write_scroll_offset(scroller, 0.0, 20.0);
        let mut ids: Vec<u32> = dom
            .query_selector_all("*")
            .unwrap()
            .into_iter()
            .filter_map(|id| (id != 0).then_some(id as u32))
            .collect();
        ids.push(shadow);
        (dom, ids)
    }

    fn one(rect: &Rect) -> String {
        let bits = (
            rect.x.to_bits(),
            rect.y.to_bits(),
            rect.width.to_bits(),
            rect.height.to_bits(),
            rect.has_box,
        );
        format!("{bits:?}")
    }

    fn read_all(dom: &DomHandle, ids: &[u32]) -> Vec<String> {
        ids.iter()
            .map(|&node| {
                let internal = dom.resolve_node_id(node).expect("live node");
                dom.materialize_skipped_ancestors(Some(internal));
                let mut doc = dom.doc_for_test().borrow_mut();
                ensure_node_inline_shaped(&mut doc, internal);
                let client: Vec<String> =
                    element_rects(&mut doc, internal).iter().map(one).collect();
                let contents: Vec<String> =
                    content_rects(&mut doc, internal).iter().map(one).collect();
                format!(
                    "{}|{}|{}",
                    one(&bounding_rect_for_node(&doc, internal)),
                    client.join(","),
                    contents.join(",")
                )
            })
            .collect()
    }

    #[test]
    fn evicted_reads_match_full_layout_for_every_element() {
        let (keep, ids) = build(false);
        let (evict, evict_ids) = build(true);
        assert_eq!(ids, evict_ids);
        assert_eq!(read_all(&evict, &ids), read_all(&keep, &ids), "screen");
        keep.set_page_scroll(0.0, 5000.0);
        evict.set_page_scroll(0.0, 5000.0);
        assert_eq!(read_all(&evict, &ids), read_all(&keep, &ids), "scrolled");
    }

    fn leaf_lookups(depth: usize) -> usize {
        let open = "<div style='height:10px'>".repeat(depth);
        let close = "</div>".repeat(depth);
        let far = "<p>far text that is evicted</p>".repeat(16);
        let html = format!(
            "<!DOCTYPE html><body style='margin:0'>{open}\
             <div id=leaf style='width:40px;height:10px'>leaf</div>{close}\
             <div style='height:5000px'></div>{far}</body>"
        );
        let dom = DomHandle::new(&html, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.doc_for_test()
            .borrow_mut()
            .layout
            .set_inline_eviction_enabled(true);
        dom.resolve_layout();
        let leaf = dom.query_selector("#leaf").unwrap() as u32;
        let internal = dom.resolve_node_id(leaf).unwrap();
        dom.materialize_skipped_ancestors(Some(internal));
        FRAGMENT_LOOKUPS.with(|count| count.set(0));
        let mut doc = dom.doc_for_test().borrow_mut();
        ensure_node_inline_shaped(&mut doc, internal);
        let rect = bounding_rect_for_node(&doc, internal);
        assert!(rect.width > 0.0 && rect.height > 0.0, "live box");
        FRAGMENT_LOOKUPS.with(|count| count.replace(0))
    }

    #[test]
    fn a_deep_live_box_looks_up_fragments_a_fixed_number_of_times() {
        let shallow = leaf_lookups(10);
        let deep = leaf_lookups(60);
        assert_eq!(shallow, deep, "depth must not add lookups");
        assert!(deep <= 4, "{deep} fragment lookups for one read");
    }
}
