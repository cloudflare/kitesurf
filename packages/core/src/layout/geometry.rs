// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element geometry: viewport, bounding, inline-aware, and intersection rects, and offset
//! metrics.

use std::collections::HashSet;
use std::panic;

use kurbo::Affine;
use serde::Serialize;
use style::properties::ComputedValues;
use style::properties::generated::longhands::position::computed_value::T as Position;
use style::values::computed::basic_shape::ClipPath;
use style::values::computed::{DirectionProperty, WritingModeProperty, CSSPixelLength};
use style::values::generics::basic_shape::{GenericBasicShape, ShapeBox, ShapeGeometryBox};
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use wasm_bindgen::prelude::*;
use wave_dom::element::ReplacedData;
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::fragment::{FragmentPayload, FragmentTree, LineBox, LineItem};
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect};
use wave_layout::query;
use wave_layout::query::ScrollState;
use wave_layout::FragmentId;

use crate::layout::scroll::{
    flat_tree_parent, generates_box, is_body_element, is_display_contents, is_scroll_container,
    node_fragment, overflow_clips, page_scroll, root_element,
};
use crate::wave_doc::WaveDoc;
use crate::{emulated_color_scheme, DomHandle, LayoutMode};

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

// The TypeScript shape of a serialized Rect (getBoundingClientRect).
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

#[derive(Serialize)]
pub(crate) struct Rect {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    #[serde(rename = "hasBox", skip_serializing_if = "Option::is_none")]
    pub(crate) has_box: Option<bool>,
}

#[derive(Serialize)]
struct GeometryRect {
    x: f32,
    y: f32,
    top: f32,
    left: f32,
    right: f32,
    bottom: f32,
    width: f32,
    height: f32,
}

impl GeometryRect {
    const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        top: 0.0,
        left: 0.0,
        right: 0.0,
        bottom: 0.0,
        width: 0.0,
        height: 0.0,
    };

    fn from_rect(rect: &Rect, scroll_x: f32, scroll_y: f32) -> Self {
        Self::from_edges(
            rect.x - scroll_x,
            rect.y - scroll_y,
            rect.x - scroll_x + rect.width,
            rect.y - scroll_y + rect.height,
        )
    }

    fn from_edges(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            x: left,
            y: top,
            top,
            left,
            right,
            bottom,
            width: right - left,
            height: bottom - top,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IntersectionGeometry {
    target: GeometryRect,
    root_bounds: Option<GeometryRect>,
    intersection_rect: GeometryRect,
    is_intersecting: bool,
    intersection_ratio: f32,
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

fn rect_from_viewport(rect: PhysicalRect, page: PhysicalPoint) -> Rect {
    Rect::resolved(rect.x + page.x, rect.y + page.y, rect.width, rect.height)
}

fn union_physical(mut rects: impl Iterator<Item = PhysicalRect>) -> Option<PhysicalRect> {
    let mut bounds = rects.next()?;
    for next in rects {
        let x0 = bounds.x.min(next.x);
        let y0 = bounds.y.min(next.y);
        let x1 = (bounds.x + bounds.width).max(next.x + next.width);
        let y1 = (bounds.y + bounds.height).max(next.y + next.height);
        bounds = PhysicalRect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        };
    }
    Some(bounds)
}

fn has_rendered_box_chain(doc: &Document, node: NodeId) -> bool {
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
    let mut cur = flat_tree_parent(doc, node);
    let mut seen = HashSet::new();
    seen.insert(node);
    for _ in 0..4096 {
        let Some(id) = cur else {
            return false;
        };
        if !seen.insert(id) {
            return false;
        }
        if let Some(styles) = doc.primary_styles(id) {
            let display = *styles.get_display();
            if display.outside() == DisplayOutside::None && display.inside() == DisplayInside::None
            {
                return false;
            }
        }
        if id == doc.root() {
            return true;
        }
        cur = flat_tree_parent(doc, id);
    }
    false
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
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(node_id)
        .first()
        .copied()
        .or_else(|| tree.inline_fragment_for_node(node_id))?;
    let mut cur = Some(frag_id);
    let mut has_transform = false;
    while let Some(id) = cur {
        if tree.transform(id).is_some() {
            has_transform = true;
            break;
        }
        cur = tree.get(id).and_then(|fragment| fragment.parent);
    }
    if !has_transform {
        return None;
    }
    let matrix = query::composed_transform(tree, frag_id);
    Some((Affine::new(matrix.map(f64::from)), 1.0))
}

pub(crate) fn doc_position(doc: &WaveDoc, node: NodeId) -> PhysicalPoint {
    let page = page_scroll(doc);
    let Some(frag_id) = node_fragment(doc, node) else {
        return PhysicalPoint::default();
    };
    let Some(rect) =
        query::absolute_border_rect(doc.layout.fragments(), frag_id, doc.layout.scroll())
    else {
        return PhysicalPoint::default();
    };
    PhysicalPoint {
        x: rect.x + page.x,
        y: rect.y + page.y,
    }
}

pub(crate) fn layout_box_rect(doc: &WaveDoc, node: NodeId) -> Rect {
    let pos = doc_position(doc, node);
    let size = node_fragment(doc, node)
        .and_then(|id| doc.layout.fragments().get(id))
        .map_or((0.0, 0.0), |fragment| {
            (fragment.border_rect.width, fragment.border_rect.height)
        });
    Rect::resolved(pos.x, pos.y, size.0, size.1)
}

pub(crate) fn text_node_rect(doc: &WaveDoc, node: NodeId) -> Option<Rect> {
    text_node_rect_with_scroll(doc, node, doc.layout.scroll())
}

fn text_node_rect_with_scroll(doc: &WaveDoc, node: NodeId, scroll: &ScrollState) -> Option<Rect> {
    let page = page_scroll(doc);
    let rect = query::text_node_rect(doc.layout.fragments(), node, scroll)?;
    Some(rect_from_viewport(rect, page))
}

pub(crate) fn text_range_rects(
    doc: &WaveDoc,
    node: NodeId,
    start_byte: usize,
    end_byte: usize,
) -> Vec<Rect> {
    let page = page_scroll(doc);
    query::text_range_rects(
        doc.layout.fragments(),
        node,
        start_byte,
        end_byte,
        doc.layout.scroll(),
    )
    .into_iter()
    .map(|rect| rect_from_viewport(rect, page))
    .collect()
}

pub(crate) fn client_rects(doc: &WaveDoc, node: NodeId) -> Vec<Rect> {
    let page = page_scroll(doc);
    query::client_rects(doc.layout.fragments(), node, doc.layout.scroll())
        .into_iter()
        .map(|rect| rect_from_viewport(rect, page))
        .collect()
}

pub(crate) fn node_y_ranges(doc: &WaveDoc) -> Vec<(NodeId, f32, f32)> {
    query::node_y_ranges(doc.layout.fragments())
}

fn is_table_row_or_group(doc: &Document, node: NodeId) -> bool {
    doc.primary_styles(node).is_some_and(|styles| {
        matches!(
            (*styles.get_display()).inside(),
            DisplayInside::TableRow
                | DisplayInside::TableRowGroup
                | DisplayInside::TableHeaderGroup
                | DisplayInside::TableFooterGroup
        )
    })
}

fn table_part_cell_rects(doc: &WaveDoc, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
    let tree = doc.layout.fragments();
    let mut rects = Vec::new();
    let mut stack: Vec<NodeId> = doc.children(node).to_vec();
    while let Some(id) = stack.pop() {
        let Some(styles) = doc.primary_styles(id) else {
            continue;
        };
        let inside = (*styles.get_display()).inside();
        if inside == DisplayInside::TableCell {
            if composed_transform_for_node(doc, id).is_some() {
                if let Some(rect) = query::bounding_client_rect(tree, id, scroll) {
                    rects.push(rect);
                }
            }
            continue;
        }
        if doc.element(id).is_some() {
            stack.extend(doc.children(id).iter().copied());
        }
    }
    rects
}

fn physical_rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

fn is_br_element(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|element| &*element.local_name == "br")
}

fn br_line_fragment(doc: &WaveDoc, node: NodeId) -> Option<FragmentId> {
    let parent = flat_tree_parent(&doc.dom, node)?;
    let tree = doc.layout.fragments();
    let parent_fragment = tree
        .fragments_for_node(parent)
        .first()
        .copied()
        .or_else(|| tree.inline_fragment_for_node(parent))?;
    if !tree.lines_for(tree.get(parent_fragment)?).is_empty() {
        return Some(parent_fragment);
    }
    let candidates: Vec<FragmentId> = tree
        .children(parent_fragment)
        .filter(|&id| tree.get(id).is_some_and(|f| !tree.lines_for(f).is_empty()))
        .collect();
    if candidates.len() <= 1 {
        return candidates.first().copied();
    }
    let scroll = doc.layout.scroll();
    let mut previous_bottom = f32::NEG_INFINITY;
    for child in doc.children(parent) {
        if child == node {
            break;
        }
        let Some(fragment) = node_fragment(doc, child) else {
            continue;
        };
        let Some(rect) = query::absolute_border_rect(tree, fragment, scroll) else {
            continue;
        };
        previous_bottom = previous_bottom.max(rect.y + rect.height);
    }
    candidates
        .iter()
        .copied()
        .filter_map(|id| {
            let rect = query::absolute_border_rect(tree, id, scroll)?;
            (rect.y >= previous_bottom - 0.5).then_some((rect.y, id))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id)| id)
        .or_else(|| candidates.first().copied())
}

fn br_rect_for_node(doc: &WaveDoc, node: NodeId, scroll: &ScrollState) -> Option<PhysicalRect> {
    let tree = doc.layout.fragments();
    let fragment_id = br_line_fragment(doc, node)?;
    let origin = query::absolute_border_rect(tree, fragment_id, scroll)?;
    let fragment = tree.get(fragment_id)?;
    let line = tree.lines_for(fragment).first()?;
    let (x, y) = (origin.x + line.rect.x, origin.y + line.rect.y);
    let (width, height) = (line.rect.width, line.rect.height);
    let styles = doc.primary_styles(node)?;
    let inherited = styles.get_inherited_box();
    let vertical = !matches!(
        *inherited.get_writing_mode(),
        WritingModeProperty::HorizontalTb
    );
    let rtl = matches!(*inherited.get_direction(), DirectionProperty::Rtl);
    Some(if vertical {
        let start_y = if rtl { y + height } else { y };
        physical_rect(x, start_y, width, 0.0)
    } else {
        let start_x = if rtl { x + width } else { x };
        physical_rect(start_x, y, 0.0, height)
    })
}

fn descendant_box_rects(doc: &WaveDoc, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
    let tree = doc.layout.fragments();
    let mut rects = Vec::new();
    let mut stack: Vec<NodeId> = doc.children(node).iter().rev().copied().collect();
    while let Some(child) = stack.pop() {
        match doc.links(child).map(|links| links.kind) {
            Some(NodeKind::Text) => {
                if let Some(rect) = query::text_node_rect(tree, child, scroll) {
                    rects.push(rect);
                }
                continue;
            }
            Some(NodeKind::Element) => {}
            _ => continue,
        }
        if let Some(styles) = doc.primary_styles(child) {
            if matches!(
                *styles.get_box().get_position(),
                Position::Absolute | Position::Fixed
            ) {
                continue;
            }
        }
        if is_display_contents(&doc.dom, child) {
            stack.extend(doc.children(child).iter().rev().copied());
            continue;
        }
        if let Some(rect) = query::bounding_client_rect(tree, child, scroll) {
            rects.push(rect);
            continue;
        }
        let lines = query::inline_line_rects(tree, child, scroll);
        if let Some(rect) = union_physical(lines.into_iter()) {
            rects.push(rect);
            continue;
        }
        stack.extend(doc.children(child).iter().rev().copied());
    }
    rects
}

fn is_evicted_fragment(tree: &FragmentTree, fragment_id: FragmentId) -> bool {
    tree.get(fragment_id)
        .is_some_and(|fragment| matches!(fragment.payload(), FragmentPayload::EvictedInline { .. }))
}

fn evicted_inline_fragment(doc: &WaveDoc, node: NodeId) -> Option<FragmentId> {
    let tree = doc.layout.fragments();
    let mut current = Some(node);
    let mut seen = HashSet::new();
    while let Some(id) = current {
        if !seen.insert(id) {
            return None;
        }
        let direct = tree.fragments_for_node(id).first().copied();
        if direct.is_some_and(|id| is_evicted_fragment(tree, id)) {
            return direct;
        }
        let inline = tree.inline_fragment_for_node(id);
        if inline.is_some_and(|id| is_evicted_fragment(tree, id)) {
            return inline;
        }
        current = flat_tree_parent(&doc.dom, id);
    }
    None
}

fn fragment_layout_extent(tree: &FragmentTree, fragment_id: FragmentId) -> Option<(f32, f32)> {
    let height = tree.get(fragment_id)?.border_rect.height;
    let mut y = 0.0f32;
    let mut current = Some(fragment_id);
    let mut seen = HashSet::new();
    while let Some(id) = current {
        if !seen.insert(id) {
            return None;
        }
        let fragment = tree.get(id)?;
        y += fragment.border_rect.y;
        current = fragment.parent;
    }
    Some((y, y + height.max(1.0)))
}

fn ensure_node_inline_shaped(doc: &mut WaveDoc, node: NodeId) {
    let Some(fragment_id) = evicted_inline_fragment(doc, node) else {
        return;
    };
    let Some((top, bottom)) = fragment_layout_extent(doc.layout.fragments(), fragment_id) else {
        return;
    };
    let previous = doc.layout.inline_keep_extent();
    doc.layout.set_inline_keep_extent(Some((top, bottom)));
    {
        let WaveDoc {
            dom, layout, text, ..
        } = doc;
        layout.ensure_visible_inline_shaped(dom, text);
    }
    doc.layout.set_inline_keep_extent(previous);
}

pub(crate) fn bounding_rect_for_node(doc: &WaveDoc, node: NodeId) -> Rect {
    bounding_rect_for_node_with_scroll(doc, node, doc.layout.scroll())
}

pub(crate) fn bounding_rect_for_node_with_scroll(
    doc: &WaveDoc,
    node: NodeId,
    scroll: &ScrollState,
) -> Rect {
    let tree = doc.layout.fragments();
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
    if !has_rendered_box_chain(&doc.dom, node) {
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
    if is_br_element(&doc.dom, node) {
        if let Some(rect) = br_rect_for_node(doc, node, scroll) {
            return rect_from_viewport(rect, page);
        }
    }
    let base = query::bounding_client_rect(tree, node, scroll);
    if is_table_row_or_group(&doc.dom, node) {
        let cells = table_part_cell_rects(doc, node, scroll);
        if let Some(union) = union_physical(base.into_iter().chain(cells)) {
            return rect_from_viewport(union, page);
        }
    }
    if let Some(rect) = base {
        return rect_from_viewport(rect, page);
    }
    if let Some(union) = union_physical(query::inline_line_rects(tree, node, scroll).into_iter()) {
        return rect_from_viewport(union, page);
    }
    if !is_display_contents(&doc.dom, node) {
        let descendants = descendant_box_rects(doc, node, scroll);
        if let Some(union) = union_physical(descendants.into_iter()) {
            return rect_from_viewport(union, page);
        }
    }
    if let Some(origin) = phantom_inline_origin(doc, node) {
        return Rect::resolved(origin.x, origin.y, 0.0, 0.0);
    }
    Rect::ZERO
}

fn is_non_replaced_inline_element(doc: &Document, node: NodeId) -> bool {
    let Some(styles) = doc.primary_styles(node) else {
        return false;
    };
    let display = *styles.get_display();
    if display.outside() != DisplayOutside::Inline || display.inside() != DisplayInside::Flow {
        return false;
    }
    doc.element(node)
        .is_some_and(|element| element.replaced().is_none())
}

/// An empty inline in a phantom line box has a zero-size rect at the line origin.
fn phantom_inline_origin(doc: &WaveDoc, node: NodeId) -> Option<PhysicalPoint> {
    if !is_non_replaced_inline_element(&doc.dom, node) {
        return None;
    }
    let parent = flat_tree_parent(&doc.dom, node)?;
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(parent)
        .first()
        .copied()
        .or_else(|| tree.inline_fragment_for_node(parent))?;
    let fragment = tree.get(frag_id)?;
    let origin = layout_origin_untransformed(tree, frag_id)?;
    for line in tree.lines_for(fragment) {
        if tree.line_items(line).is_empty() {
            return Some(PhysicalPoint {
                x: origin.x + line.rect.x,
                y: origin.y + line.rect.y,
            });
        }
    }
    if tree.lines_for(fragment).is_empty() {
        let border = fragment.border(tree);
        let padding = fragment.padding(tree);
        return Some(PhysicalPoint {
            x: origin.x + border.left + padding.left,
            y: origin.y + border.top + padding.top,
        });
    }
    None
}

fn layout_origin_untransformed(tree: &FragmentTree, frag_id: FragmentId) -> Option<PhysicalPoint> {
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    let mut current = Some(frag_id);
    // A valid parent chain can't visit more fragments than the arena holds.
    // Bound the walk without allocating a visited set for every offset read.
    let mut remaining = tree.len();
    while let Some(id) = current {
        remaining = remaining.checked_sub(1)?;
        let fragment = tree.get(id)?;
        x += fragment.border_rect.x;
        y += fragment.border_rect.y;
        current = fragment.parent;
    }
    Some(PhysicalPoint { x, y })
}

fn fragments_with_lines(tree: &FragmentTree, node: NodeId) -> Vec<FragmentId> {
    if let Some(id) = tree.inline_fragment_for_node(node) {
        if tree.get(id).is_some_and(|f| !tree.lines_for(f).is_empty()) {
            return vec![id];
        }
    }
    let mut ids = Vec::new();
    let Some(root) = tree.root() else {
        return ids;
    };
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(fragment) = tree.get(id) {
            if !tree.lines_for(fragment).is_empty() {
                ids.push(id);
            }
        }
        stack.extend(tree.children(id));
    }
    ids
}

fn inline_line_rect_local(
    tree: &FragmentTree,
    node: NodeId,
    line: &LineBox,
) -> Option<PhysicalRect> {
    let items = tree.line_items(line);
    let mut bounds = None;
    let mut decorations: Vec<(f32, f32)> = Vec::new();
    for item in items {
        match item {
            LineItem::TextRun {
                node_id: Some(nid),
                x,
                y,
                width,
                ..
            } if *nid == node => {
                bounds = union_physical(bounds.into_iter().chain([physical_rect(
                    *x,
                    *y,
                    *width,
                    line.rect.height,
                )]));
            }
            LineItem::InlineBoxDecoration {
                node_id: Some(nid),
                rect: local,
                ..
            } if *nid == node => {
                bounds = union_physical(bounds.into_iter().chain([*local]));
                decorations.push((local.x, local.x + local.width));
            }
            LineItem::AtomicBox { fragment_id, x, y }
                if tree.get(*fragment_id).and_then(|f| f.node_id) == Some(node) =>
            {
                let (width, height) = tree
                    .get(*fragment_id)
                    .map_or((0.0, 0.0), |f| (f.border_rect.width, f.border_rect.height));
                bounds = union_physical(
                    bounds
                        .into_iter()
                        .chain([physical_rect(*x, *y, width, height)]),
                );
            }
            _ => {}
        }
    }
    for item in items {
        let LineItem::TextRun {
            node_id: Some(nid),
            x,
            y,
            width,
            ..
        } = item
        else {
            continue;
        };
        if *nid == node {
            continue;
        }
        let overlaps = decorations
            .iter()
            .any(|(dx0, dx1)| *x < *dx1 && *x + *width > *dx0);
        if overlaps {
            bounds = union_physical(bounds.into_iter().chain([physical_rect(
                *x,
                *y,
                *width,
                line.rect.height,
            )]));
        }
    }
    bounds
}

fn untransformed_inline_rects(doc: &WaveDoc, node: NodeId) -> Vec<PhysicalRect> {
    let tree = doc.layout.fragments();
    let scroll = doc.layout.scroll();
    let mut out = Vec::new();
    for frag_id in fragments_with_lines(tree, node) {
        let Some(fragment) = tree.get(frag_id) else {
            continue;
        };
        let Some(origin) = layout_origin_untransformed(tree, frag_id) else {
            continue;
        };
        let shift = sticky_shift_for(tree, frag_id, scroll);
        let (ox, oy) = (origin.x + shift.x, origin.y + shift.y);
        for line in tree.lines_for(fragment) {
            if let Some(local) = inline_line_rect_local(tree, node, line) {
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
}

fn attr_value<'a>(doc: &'a Document, node: NodeId, name: &str) -> Option<&'a str> {
    let element = doc.element(node)?;
    let pool = doc.attr_pool();
    let entry = element
        .attrs(pool)
        .iter()
        .find(|entry| &*entry.local == name)?;
    Some(doc.strings().get(entry.value))
}

fn svg_snapshot(doc: &WaveDoc, host: NodeId) -> Option<&usvg::Tree> {
    if let Some(tree) = doc.svg_snapshots.get(&host) {
        return Some(&**tree);
    }
    match doc.element(host).and_then(|element| element.replaced()) {
        Some(ReplacedData::Svg(snapshot)) => snapshot.tree.as_ref(),
        _ => None,
    }
}

fn svg_host_of(doc: &WaveDoc, node: NodeId) -> Option<NodeId> {
    let mut cur = doc.links(node)?.parent;
    while let Some(pid) = cur {
        let element = doc.element(pid)?;
        if !element.ns.is_svg() {
            break;
        }
        if svg_snapshot(doc, pid).is_some() {
            return Some(pid);
        }
        cur = doc.links(pid)?.parent;
    }
    None
}

fn svg_lookup_key(doc: &WaveDoc, host: NodeId, node: NodeId) -> String {
    match attr_value(doc, node, "id").filter(|id| !id.is_empty()) {
        Some(id) => id.to_string(),
        None => doc.svg_synthetic_id(host, node),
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
    if !element.ns.is_svg() {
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
        union = Some(match union {
            None => rect,
            Some(current) => usvg::Rect::from_ltrb(
                current.left().min(rect.left()),
                current.top().min(rect.top()),
                current.right().max(rect.right()),
                current.bottom().max(rect.bottom()),
            )?,
        });
    }
    union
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
        union = Some(match union {
            None => rect,
            Some(current) => usvg::Rect::from_ltrb(
                current.left().min(rect.left()),
                current.top().min(rect.top()),
                current.right().max(rect.right()),
                current.bottom().max(rect.bottom()),
            )?,
        });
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
        if !element.ns.is_svg() {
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
    if !element.ns.is_svg() {
        return None;
    }
    let host = svg_host_of(doc, node_id)?;
    let tree = svg_snapshot(doc, host)?;
    let fragments = doc.layout.fragments();
    let host_frag = node_fragment(doc, host)?;
    let host_fragment = fragments.get(host_frag)?;
    if host_fragment.border_rect.width <= 0.0 || host_fragment.border_rect.height <= 0.0 {
        return None;
    }
    let content = host_fragment.content_rect(fragments);
    let border = host_fragment.border(fragments);
    let padding = host_fragment.padding(fragments);
    let bbox = svg_node_bbox(doc, tree, host, node_id, 0, clipped)?;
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
    let origin = query::doc_position(fragments, host_frag).unwrap_or_default();
    let origin_x = origin.x + border.left + padding.left + fit_x;
    let origin_y = origin.y + border.top + padding.top + fit_y;
    let x0 = origin_x + bbox.x() * scale_x;
    let y0 = origin_y + bbox.y() * scale_y;
    let x1 = x0 + bbox.width() * scale_x;
    let y1 = y0 + bbox.height() * scale_y;
    let (x0, y0, x1, y1) = if transformed {
        let matrix = query::composed_transform(fragments, host_frag);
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

fn node_padding(doc: &WaveDoc, node: NodeId) -> PhysicalEdges {
    let tree = doc.layout.fragments();
    node_fragment(doc, node)
        .and_then(|id| tree.get(id))
        .map_or_else(PhysicalEdges::default, |fragment| fragment.padding(tree))
}

fn node_border(doc: &WaveDoc, node: NodeId) -> PhysicalEdges {
    let tree = doc.layout.fragments();
    node_fragment(doc, node)
        .and_then(|id| tree.get(id))
        .map_or_else(PhysicalEdges::default, |fragment| fragment.border(tree))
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
        if margins.get(side * 2 + 1).copied().unwrap_or(0.0) == 0.0 {
            value
        } else {
            value * if side % 2 == 0 { height } else { width } / 100.0
        }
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
fn establishes_fixed_containing_block(style: &ComputedValues) -> bool {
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
        .intersects(Contain::LAYOUT | Contain::PAINT);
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
        let (clip_x, clip_y) = overflow_clips(&doc.dom, node);
        let shape_clip = if has_clip_path(&doc.dom, node) {
            Some(clip_path_edges(
                doc,
                node,
                rect_edges(&bounding_rect_for_node(doc, node)),
            )?)
        } else {
            None
        };
        if !clip_x && !clip_y && shape_clip.is_none() {
            continue;
        }
        let border_box = rect_edges(&bounding_rect_for_node(doc, node));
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

fn is_table_root(doc: &Document, node: NodeId) -> bool {
    doc.primary_styles(node)
        .is_some_and(|styles| (*styles.get_display()).inside() == DisplayInside::Table)
}

fn sticky_shift_for(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> PhysicalPoint {
    let mut shift = PhysicalPoint::default();
    let mut current = Some(frag_id);
    while let Some(id) = current {
        let Some(fragment) = tree.get(id) else {
            break;
        };
        if matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
            let offset = query::compute_sticky_offset(tree, id, scroll);
            shift.x += offset.x;
            shift.y += offset.y;
        }
        current = fragment.parent;
    }
    shift
}

fn node_box_geometry(doc: &WaveDoc, node: NodeId) -> Option<(f32, f32, f32, f32)> {
    let tree = doc.layout.fragments();
    let scroll = doc.layout.scroll();
    if let Some(&frag_id) = tree.fragments_for_node(node).first() {
        if let Some(fragment) = tree.get(frag_id) {
            let mut origin = layout_origin_untransformed(tree, frag_id).unwrap_or_default();
            let shift = sticky_shift_for(tree, frag_id, scroll);
            origin.x += shift.x;
            origin.y += shift.y;
            let width = fragment.border_rect.width;
            let height = fragment.border_rect.height;
            return Some((origin.x, origin.y, width, height));
        }
    }
    if doc
        .links(node)
        .is_some_and(|links| links.kind == NodeKind::Text)
    {
        let page = page_scroll(doc);
        let rects = query::text_node_rect(tree, node, scroll);
        let union = union_physical(rects.into_iter())?;
        return Some((
            union.x + page.x,
            union.y + page.y,
            union.width,
            union.height,
        ));
    }
    if let Some(union) = union_physical(untransformed_inline_rects(doc, node).into_iter()) {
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
                .is_some_and(|element| &*element.local_name == "slot");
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

fn has_layout_box(doc: &Document, node: NodeId) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else {
            return false;
        };
        if let Some(styles) = doc.primary_styles(id) {
            let display = *styles.get_display();
            if display.outside() == DisplayOutside::None && display.inside() == DisplayInside::None
            {
                return false;
            }
        }
        if id == doc.root() {
            return true;
        }
        cur = flat_tree_parent(doc, id);
    }
    false
}

fn local_name_of(doc: &Document, node: NodeId) -> String {
    doc.element(node)
        .map_or_else(String::new, |element| element.local_name.to_string())
}

fn is_fixed_offset_parent(doc: &Document, node: NodeId) -> bool {
    if doc.element(node).is_none() || !generates_box(doc, node) {
        return false;
    }
    let Some(styles) = doc.primary_styles(node) else {
        return false;
    };
    !is_display_contents(doc, node) && establishes_fixed_containing_block(&styles)
}

fn offset_parent_of(doc: &Document, node: NodeId, own_position: Position) -> Option<NodeId> {
    if !in_rendered_flat_tree(doc, node) {
        return None;
    }
    // Without shadow roots, each flat-tree ancestor is a DOM ancestor too.
    // Only slotted content needs the extra walk to exclude shadow-only parents.
    let has_shadow_roots = doc.has_shadow_roots();
    let mut ancestors = HashSet::new();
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
        if p.kind == NodeKind::Element && generates_box(doc, pid) {
            let p_position = doc
                .primary_styles(pid)
                .map_or(Position::Static, |styles| *styles.get_box().get_position());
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
                let p_name = local_name_of(doc, pid);
                let table_part = own_position == Position::Static
                    && matches!(p_name.as_str(), "td" | "th" | "table");
                if p_position != Position::Static || p_name == "body" || table_part {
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

#[cfg(test)]
pub(crate) fn take_table_part_rects() -> usize {
    0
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

    #[wasm_bindgen(
        js_name = "getBoundingClientRect",
        unchecked_return_type = "KsLayoutRect | null"
    )]
    pub fn get_bounding_client_rect(&self, node_id: u32) -> Result<JsValue, JsError> {
        if self.layout_mode.get() == LayoutMode::Off {
            return serde_wasm_bindgen::to_value(&Rect::ZERO)
                .map_err(|e| JsError::new(&e.to_string()));
        }
        self.ensure_layout();
        let internal_id = self.resolve_node_id(node_id);
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(doc) => doc,
            Err(_) => return Ok(JsValue::NULL),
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
        serde_wasm_bindgen::to_value(&rect).map_err(|e| JsError::new(&e.to_string()))
    }

    /// Per-line content rects for `DOM.getContentQuads`: one rect per line box
    /// for an inline node, and the single border box otherwise.
    #[wasm_bindgen(js_name = "getContentRects", unchecked_return_type = "KsLayoutRect[]")]
    pub fn get_content_rects(&self, node_id: u32) -> Result<JsValue, JsError> {
        if self.layout_mode.get() == LayoutMode::Off {
            return serde_wasm_bindgen::to_value(&Vec::<Rect>::new())
                .map_err(|e| JsError::new(&e.to_string()));
        }
        self.ensure_layout();
        let internal_id = self.resolve_node_id(node_id);
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(doc) => doc,
            Err(_) => return Ok(JsValue::NULL),
        };
        let rects = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let Some(node) = internal_id else {
                return Vec::new();
            };
            ensure_node_inline_shaped(&mut doc, node);
            let tree = doc.layout.fragments();
            let scroll = doc.layout.scroll();
            let page = page_scroll(&doc);
            let has_sized_fragment = tree.fragments_for_node(node).first().is_some_and(|&id| {
                tree.get(id).is_some_and(|fragment| {
                    fragment.border_rect.width > 0.0 && fragment.border_rect.height > 0.0
                })
            });
            if has_sized_fragment {
                return vec![bounding_rect_for_node(&doc, node)];
            }
            let lines: Vec<Rect> = query::inline_line_rects(tree, node, scroll)
                .into_iter()
                .map(|rect| rect_from_viewport(rect, page))
                .collect();
            if lines.is_empty() {
                vec![bounding_rect_for_node(&doc, node)]
            } else {
                lines
            }
        }))
        .unwrap_or_default();
        drop(doc);
        serde_wasm_bindgen::to_value(&rects).map_err(|e| JsError::new(&e.to_string()))
    }

    /// ResizeObserver's two boxes in one call: `[contentWidth, contentHeight, borderWidth,
    /// borderHeight]` from the layout box, so transforms do not count.
    #[wasm_bindgen(js_name = "resizeObserverBoxes")]
    pub fn resize_observer_boxes(&self, node_id: u32, resolve: bool) -> Vec<f32> {
        if self.layout_mode.get() == LayoutMode::Off {
            return Vec::new();
        }
        if resolve {
            self.ensure_layout();
        }
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let Ok(doc) = self.doc.try_borrow() else {
            return Vec::new();
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let links = doc.links(internal_id)?;
            if !matches!(links.kind, NodeKind::Element | NodeKind::Document) {
                return None;
            }
            if !generates_box(&doc.dom, internal_id) {
                return Some(vec![0.0; 4]);
            }
            let boxes = query::resize_observer_boxes(doc.layout.fragments(), internal_id);
            Some(match boxes {
                Some([cw, ch, bw, bh]) => vec![cw, ch, bw, bh],
                None => vec![0.0; 4],
            })
        }));
        drop(doc);
        result.ok().flatten().unwrap_or_default()
    }

    /// Compute one Intersection Observer geometry result.
    /// Margins are four `[value, is_percent]` pairs in top, right, bottom, left order.
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes these intersection geometry fields as scalar arguments."
    )]
    #[wasm_bindgen(js_name = "intersectionGeometry")]
    pub fn intersection_geometry(
        &self,
        target_id: u32,
        root_id: i32,
        root_margin: Vec<f32>,
        scroll_margin: Vec<f32>,
        scroll_x: f32,
        scroll_y: f32,
        resolve: bool,
    ) -> Result<String, JsError> {
        if resolve && self.layout_mode.get() != LayoutMode::Off {
            self.ensure_layout();
        }
        let mut doc_guard = self
            .doc
            .try_borrow_mut()
            .map_err(|e| JsError::new(&e.to_string()))?;
        let doc: &mut WaveDoc = &mut doc_guard;
        let target_internal = self
            .resolve_node_id(target_id)
            .filter(|&id| node_connected(&doc.dom, id));
        let root_internal = (root_id >= 0)
            .then(|| self.resolve_node_id(root_id as u32))
            .flatten()
            .filter(|&id| node_connected(&doc.dom, id));
        let geometry = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            if let Some(target) = target_internal {
                ensure_node_inline_shaped(doc, target);
            }
            intersection_geometry_for(
                doc,
                target_internal,
                root_internal,
                &root_margin,
                &scroll_margin,
                scroll_x,
                scroll_y,
            )
        }));
        drop(doc_guard);
        let geometry = geometry.map_err(|_| JsError::new("intersection geometry panicked"))?;
        serde_json::to_string(&geometry).map_err(|e| JsError::new(&e.to_string()))
    }

    #[wasm_bindgen(
        js_name = "offsetMetrics",
        unchecked_return_type = "KsOffsetMetrics | null"
    )]
    pub fn offset_metrics(&self, node_id: u32) -> Result<JsValue, JsError> {
        match self.offset_metrics_for(node_id) {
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
            if is_table_root(&doc.dom, node) || overflow_clips(&doc.dom, node) == (false, false) {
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
                .map(|(_, rect)| GeometryRect::from_rect(&rect, scroll_x, scroll_y))
                .unwrap_or(GeometryRect::ZERO),
            root_bounds: None,
            intersection_rect: GeometryRect::ZERO,
            is_intersecting: false,
            intersection_ratio: 0.0,
        };
    };
    let Some((target_node, target)) = target else {
        return IntersectionGeometry {
            target: GeometryRect::ZERO,
            root_bounds: Some(GeometryRect::ZERO),
            intersection_rect: GeometryRect::ZERO,
            is_intersecting: false,
            intersection_ratio: 0.0,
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
        GeometryRect::from_edges(l - scroll_x, t - scroll_y, r - scroll_x, b - scroll_y)
    };
    let intersection = (root_internal != Some(target_node))
        .then(|| {
            clip_to_containing_blocks(
                doc,
                target_node,
                root_internal,
                scroll_margin,
                rect_edges(&target),
            )
        })
        .flatten()
        .and_then(|clipped| intersect_edges(clipped, expanded));
    let target_area = target.width * target.height;
    IntersectionGeometry {
        target: GeometryRect::from_rect(&target, scroll_x, scroll_y),
        root_bounds: Some(to_viewport(root_bounds)),
        intersection_rect: intersection.map_or(GeometryRect::ZERO, to_viewport),
        is_intersecting: intersection.is_some(),
        intersection_ratio: match intersection {
            None => 0.0,
            Some(_) if target_area <= 0.0 => 1.0,
            Some([l, t, r, b]) => ((r - l) * (b - t) / target_area).min(1.0),
        },
    }
}

impl DomHandle {
    /// [`offset_metrics`](Self::offset_metrics) without the JS serialization, which host tests
    /// cannot build.
    pub(crate) fn offset_metrics_for(&self, node_id: u32) -> Option<OffsetMetrics> {
        if self.layout_mode.get() == LayoutMode::Off {
            return None;
        }
        self.ensure_layout();
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            self.offset_metrics_inner(&doc, internal_id)
        }));
        result.unwrap_or(None)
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
        if boxless || !has_layout_box(&doc.dom, node) || !in_rendered_flat_tree(&doc.dom, node) {
            return Some(zero());
        }
        let geometry = node_box_geometry(doc, node);
        let (width, height) = geometry.map_or((0.0, 0.0), |(_, _, w, h)| (w, h));
        let root = root_element(&doc.dom);
        if Some(node) == root || is_body_element(&doc.dom, node) {
            return Some(OffsetMetrics {
                parent: -1.0,
                top: 0.0,
                left: 0.0,
                width: f64::from(width),
                height: f64::from(height),
            });
        }
        let Some(op_id) = offset_parent_of(&doc.dom, node, own_position) else {
            let (x, y) = geometry.map_or((0.0, 0.0), |(x, y, _, _)| (x, y));
            return Some(OffsetMetrics {
                parent: -1.0,
                top: f64::from(y),
                left: f64::from(x),
                width: f64::from(width),
                height: f64::from(height),
            });
        };
        let Some(op_geometry) = node_box_geometry(doc, op_id) else {
            return Some(zero());
        };
        let (node_x, node_y) = geometry.map_or((0.0, 0.0), |(x, y, _, _)| (x, y));
        let (op_x, op_y) = (op_geometry.0, op_geometry.1);
        if is_body_element(&doc.dom, op_id) {
            return Some(OffsetMetrics {
                parent: f64::from(self.external_node_id(op_id)),
                top: f64::from(node_y),
                left: f64::from(node_x),
                width: f64::from(width),
                height: f64::from(height),
            });
        }
        let (padding_x, padding_y) =
            if is_table_root(&doc.dom, op_id) || is_non_replaced_inline_element(&doc.dom, op_id) {
                (op_x, op_y)
            } else {
                let border = node_border(doc, op_id);
                (op_x + border.left, op_y + border.top)
            };
        Some(OffsetMetrics {
            parent: f64::from(self.external_node_id(op_id)),
            top: f64::from(node_y - padding_y),
            left: f64::from(node_x - padding_x),
            width: f64::from(width),
            height: f64::from(height),
        })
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
