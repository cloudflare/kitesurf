// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Scroll containers, scroll offsets, and sticky positioning.

use std::panic;
use std::sync::atomic::Ordering;

use serde::Serialize;
use style::properties::generated::longhands::position::computed_value::T as Position;
use style::values::computed::{DirectionProperty, Overflow, OverscrollBehavior};
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use wasm_bindgen::prelude::*;
use wave_dom::{Damage, Document, NodeId, NodeKind};
use wave_layout::box_tree::BoxKind;
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint};
use wave_layout::query;
use wave_layout::view::{LayoutView, Piece, Rounded};
use wave_layout::FragmentId;

use crate::layout::geometry::ensure_node_inline_shaped;
use crate::wave_doc::WaveDoc;
use crate::DomHandle;

pub(crate) fn has_local_name(doc: &Document, node: NodeId, name: &str) -> bool {
    doc.element(node)
        .is_some_and(|element| &**doc.tag_name(element) == name)
}

pub(crate) fn is_body_element(doc: &Document, node: NodeId) -> bool {
    has_local_name(doc, node, "body")
}

pub(crate) fn is_inline_flow_display(doc: &Document, node: NodeId) -> bool {
    doc.primary_styles(node).is_some_and(|styles| {
        let display = *styles.get_display();
        display.outside() == DisplayOutside::Inline && display.inside() == DisplayInside::Flow
    })
}

pub(crate) fn root_element(doc: &Document) -> Option<NodeId> {
    let mut fallback = None;
    for child in doc.children(doc.root()) {
        if doc.element(child).is_none() {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(child);
        }
        if has_local_name(doc, child, "html") {
            return Some(child);
        }
    }
    fallback
}

/// Whether the node and every ancestor generate a box and reach the document root.
pub(crate) fn generates_box(doc: &Document, node: NodeId) -> bool {
    if node == doc.root() {
        return true;
    }
    let root = doc.root();
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else {
            return false;
        };
        if let Some(styles) = doc.primary_styles(id) {
            let display = *styles.get_display();
            let none = display.outside() == DisplayOutside::None
                && display.inside() == DisplayInside::None;
            if none {
                return false;
            }
        }
        if id == root {
            return true;
        }
        cur = flat_tree_parent(doc, id);
    }
    false
}

pub(crate) fn is_display_contents(doc: &Document, node: NodeId) -> bool {
    doc.primary_styles(node)
        .is_some_and(|styles| styles.get_box().display.is_contents())
}

pub(crate) fn flat_tree_parent(doc: &Document, node: NodeId) -> Option<NodeId> {
    if !doc.has_shadow_roots() {
        return doc.links(node)?.parent;
    }
    if let Some(slot) = doc.assigned_slot(node) {
        return Some(slot);
    }
    if let Some(data) = doc.shadow_root_data(node) {
        return Some(data.host);
    }
    let parent = doc.links(node)?.parent?;
    if doc
        .links(parent)
        .is_some_and(|links| links.kind == NodeKind::ShadowRoot)
    {
        return doc.shadow_root_data(parent).map(|data| data.host);
    }
    Some(parent)
}

/// The fragment, current offset, and scrollable extents of a node.
fn scroll_target(doc: &WaveDoc, node_id: NodeId) -> Option<(FragmentId, PhysicalPoint, f32, f32)> {
    // Text controls scroll programmatically even when their computed overflow is not a scroll
    // container; other boxes need a scroll container (overflow clip and contain:paint do not).
    let text_control =
        is_single_line_input(&doc.dom, node_id) || has_local_name(&doc.dom, node_id, "textarea");
    if !text_control && !is_scroll_container(&doc.dom, node_id) {
        return None;
    }
    let scroll = doc.layout.scroll();
    let metrics = doc
        .layout
        .with_view(&doc.dom, |view| view.scroll_metrics(node_id, scroll))?;
    let max_x = (metrics.scroll_width - metrics.client_width).max(0.0);
    let max_y = (metrics.scroll_height - metrics.client_height).max(0.0);
    let frag_id = node_fragment(doc, node_id)?;
    Some((frag_id, scroll.get(frag_id), max_x, max_y))
}

fn clamp_axis(value: f64, max: f32) -> f64 {
    value.clamp(0.0, f64::from(max.max(0.0)))
}

/// Set a scroll offset and report whether it moved and whether auto visibility changed.
fn apply_scroll(doc: &mut WaveDoc, frag_id: FragmentId, x: f64, y: f64) -> (bool, bool) {
    let current = doc.layout.scroll().get(frag_id);
    let changed = (f64::from(current.x) - x).abs() > 0.0 || (f64::from(current.y) - y).abs() > 0.0;
    doc.layout.scroll_mut().set(
        frag_id,
        PhysicalPoint {
            x: x as f32,
            y: y as f32,
        },
    );
    if !changed {
        return (false, false);
    }
    let auto_changed = doc.layout.recheck_auto_visibility();
    doc.enqueue_visible_lazy_images();
    doc.mark_damage(if auto_changed {
        Damage::LAYOUT | Damage::PAINT
    } else {
        Damage::PAINT
    });
    doc.pending_redraw.store(true, Ordering::Relaxed);
    (true, auto_changed)
}

pub(crate) fn page_scroll(doc: &WaveDoc) -> PhysicalPoint {
    doc.layout
        .with_view(&doc.dom, |view| {
            let root = view.root_piece()?;
            Some(view.scroll_offset(root))
        })
        .unwrap_or_default()
}

pub(crate) fn node_fragment(doc: &WaveDoc, node: NodeId) -> Option<FragmentId> {
    let piece = doc
        .layout
        .with_view(&doc.dom, |view| view.first_piece(node))?;
    Some(FragmentId::from(piece))
}

fn overflow_axes(doc: &Document, node: NodeId) -> Option<(Overflow, Overflow)> {
    let styles = doc.primary_styles(node)?;
    Some((*styles.get_overflow_x(), *styles.get_overflow_y()))
}

pub(crate) fn overflow_clips(doc: &Document, node: NodeId) -> (bool, bool) {
    overflow_axes(doc, node).map_or((false, false), |(x, y)| {
        (x != Overflow::Visible, y != Overflow::Visible)
    })
}

pub(crate) fn is_scroll_container(doc: &Document, node: NodeId) -> bool {
    overflow_axes(doc, node).is_some_and(|(x, y)| {
        matches!(x, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
            || matches!(y, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
    })
}

fn is_user_scrollable_overflow(overflow: Overflow) -> bool {
    matches!(overflow, Overflow::Scroll | Overflow::Auto)
}

pub(crate) fn is_user_scroll_container(doc: &Document, node: NodeId) -> bool {
    overflow_axes(doc, node)
        .is_some_and(|(x, y)| is_user_scrollable_overflow(x) || is_user_scrollable_overflow(y))
}

fn scroll_flags(doc: &Document, node: NodeId) -> (bool, bool, bool, bool, bool, bool) {
    let Some(styles) = doc.primary_styles(node) else {
        return (false, false, false, false, false, false);
    };
    let overflow_x = *styles.get_overflow_x();
    let overflow_y = *styles.get_overflow_y();
    let overscroll_x = *styles.get_overscroll_behavior_x();
    let overscroll_y = *styles.get_overscroll_behavior_y();
    let clips = |overflow| {
        matches!(
            overflow,
            Overflow::Hidden | Overflow::Scroll | Overflow::Auto
        )
    };
    let stops = |overscroll| {
        matches!(
            overscroll,
            OverscrollBehavior::Contain | OverscrollBehavior::None
        )
    };
    (
        clips(overflow_x),
        clips(overflow_y),
        is_user_scrollable_overflow(overflow_x),
        is_user_scrollable_overflow(overflow_y),
        stops(overscroll_x),
        stops(overscroll_y),
    )
}

fn is_single_line_input(doc: &Document, node: NodeId) -> bool {
    has_local_name(doc, node, "input")
}

// The TypeScript shapes of ScrollInfo and ScrollOffset.
#[wasm_bindgen(typescript_custom_section)]
const TS_SCROLL: &str = r#"
export interface KsScrollInfo {
    scrollTop: number;
    scrollLeft: number;
    scrollWidth: number;
    scrollHeight: number;
    clientWidth: number;
    clientHeight: number;
    clientTop: number;
    clientLeft: number;
    contentWidth: number;
    contentHeight: number;
    hasBox: boolean;
    overflowsX: boolean;
    overflowsY: boolean;
    userScrollableX: boolean;
    userScrollableY: boolean;
    stopScrollChainX: boolean;
    stopScrollChainY: boolean;
}
export interface KsScrollOffset {
    x: number;
    y: number;
}
"#;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScrollInfo {
    scroll_top: f64,
    scroll_left: f64,
    pub(crate) scroll_width: f64,
    pub(crate) scroll_height: f64,
    pub(crate) client_width: f64,
    pub(crate) client_height: f64,
    pub(crate) client_top: f64,
    pub(crate) client_left: f64,
    content_width: f64,
    content_height: f64,
    has_box: bool,
    overflows_x: bool,
    overflows_y: bool,
    user_scrollable_x: bool,
    user_scrollable_y: bool,
    stop_scroll_chain_x: bool,
    stop_scroll_chain_y: bool,
}

impl ScrollInfo {
    fn all_finite(&self) -> bool {
        [
            self.scroll_top,
            self.scroll_left,
            self.scroll_width,
            self.scroll_height,
            self.client_width,
            self.client_height,
            self.client_top,
            self.client_left,
            self.content_width,
            self.content_height,
        ]
        .iter()
        .all(|value| value.is_finite())
    }
}

#[derive(Serialize)]
pub(crate) struct ScrollOffset {
    x: f64,
    pub(crate) y: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StickyResolve {
    Skip,
    ApplyOnly,
    RescanAndApply,
}

pub(crate) fn is_table_box(doc: &Document, node: NodeId) -> bool {
    doc.primary_styles(node)
        .is_some_and(|styles| (*styles.get_display()).inside() == DisplayInside::Table)
}

fn scroll_excess(extent: f32, border_box: f32, border_end: f32, table: bool) -> f64 {
    if table {
        return f64::from((extent - border_box).max(0.0));
    }
    if extent <= border_box {
        return 0.0;
    }
    f64::from((extent - border_box + border_end).max(0.0))
}

fn table_or_fallback_excess(
    metrics: Option<query::ScrollMetrics>,
    border_w: f32,
    border_h: f32,
    border: PhysicalEdges,
    table: bool,
) -> (f64, f64) {
    metrics.map_or((0.0, 0.0), |m| {
        (
            scroll_excess(m.scroll_width, border_w, border.right, table),
            scroll_excess(m.scroll_height, border_h, border.bottom, table),
        )
    })
}

fn fragment_is_fixed(view: LayoutView<'_>, doc: &Document, piece: Piece) -> bool {
    if view.is_fixed_position(piece) {
        return true;
    }
    view.node(piece).is_some_and(|id| {
        doc.primary_styles(id)
            .is_some_and(|styles| *styles.get_box().get_position() == Position::Fixed)
    })
}

fn document_is_rtl(doc: &Document, root: NodeId) -> bool {
    let mut node = root;
    for child in doc.children(root) {
        if is_body_element(doc, child) {
            node = child;
            break;
        }
    }
    let direction = doc
        .primary_styles(node)
        .map(|styles| *styles.get_inherited_box().get_direction());
    matches!(direction, Some(DirectionProperty::Rtl))
}

fn transformed_box_bounds(matrix: [f32; 6], width: f32, height: f32) -> (f32, f32, f32, f32) {
    let [a, b, c, d, e, f] = matrix;
    let corners = [(0.0, 0.0), (width, 0.0), (width, height), (0.0, height)];
    let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
    let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (x, y) in corners {
        let tx = a * x + c * y + e;
        let ty = b * x + d * y + f;
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    (min_x, min_y, max_x, max_y)
}

/// Scrollable overflow excess of non-fixed fragments, including root-hoisted abspos boxes.
fn document_scroll_excess(doc: &WaveDoc, node: NodeId) -> Option<(f32, f32)> {
    doc.layout.with_view(&doc.dom, |view| {
        let viewport = doc.viewport();
        let start = view.first_piece(node).or_else(|| view.root_piece())?;
        let root_origin = view
            .absolute_layout_rect(start)
            .map_or((0.0, 0.0), |r| (r.x, r.y));
        let (mut max_x, mut max_y) = (viewport.width, viewport.height);
        let mut min_x = 0.0f32;
        let mut visited = 0usize;
        let mut measure = |piece: Piece, matrix: [f32; 6]| {
            visited += 1;
            if visited > 100_000 || fragment_is_fixed(view, &doc.dom, piece) {
                return false;
            }
            let Some(Rounded(rect)) = view.border_box(piece) else {
                return false;
            };
            let (bx0, _, bx1, by1) = transformed_box_bounds(matrix, rect.width, rect.height);
            let has_transform = view
                .node(piece)
                .and_then(|n| doc.primary_styles(n))
                .is_some_and(|cv| !cv.get_box().transform.0.is_empty());
            if has_transform {
                min_x = min_x.min(bx0 - root_origin.0);
                max_x = max_x.max(bx1 - root_origin.0);
                max_y = max_y.max(by1 - root_origin.1);
            } else {
                let margin = view.margin(piece).unwrap_or_default();
                min_x = min_x.min(bx0 - root_origin.0 - margin.left.max(0.0));
                max_x = max_x.max(bx1 - root_origin.0 + margin.right.max(0.0));
                max_y = max_y.max(by1 - root_origin.1 + margin.bottom.max(0.0));
            }
            piece == start || !view.clips_overflow(piece)
        };
        let start_matrix = view.composed_transform(start);
        if measure(start, start_matrix) {
            view.visit_placed(start, start_matrix, measure);
        }
        let excess_x = if document_is_rtl(&doc.dom, node) {
            (max_x - viewport.width).max(0.0) + (-min_x).max(0.0)
        } else {
            (max_x - viewport.width).max(0.0)
        };
        Some((excess_x, (max_y - viewport.height).max(0.0)))
    })
}

fn is_non_replaced_inline(
    doc: &WaveDoc,
    view: LayoutView<'_>,
    node: NodeId,
    piece: Option<Piece>,
) -> bool {
    // Replaced elements have a padding box even when no bitmap has arrived.
    // The layout box, not the resource attached to the DOM element, decides this.
    is_inline_flow_display(&doc.dom, node)
        && piece
            .and_then(|piece| view.box_kind(piece))
            .is_none_or(|kind| kind != BoxKind::Replaced)
}

fn scroll_info_for(doc: &WaveDoc, node: NodeId) -> Option<ScrollInfo> {
    let links = doc.links(node)?;
    if !matches!(links.kind, NodeKind::Element | NodeKind::Document) {
        return None;
    }
    let has_box = generates_box(&doc.dom, node);
    let (
        mut overflows_x,
        overflows_y,
        user_scrollable_x,
        user_scrollable_y,
        stop_scroll_chain_x,
        stop_scroll_chain_y,
    ) = scroll_flags(&doc.dom, node);
    let scroll = doc.layout.scroll();
    let table = is_table_box(&doc.dom, node);
    let is_root = root_element(&doc.dom) == Some(node);
    let (metrics, bounds, inline, excess) = doc.layout.with_view(&doc.dom, |view| {
        let metrics = view.scroll_metrics(node, scroll);
        let piece = view.first_piece(node);
        let bounds = piece
            .and_then(|piece| {
                let edges = view.edges(piece)?;
                let Rounded(rect) = view.border_box(piece)?;
                Some((edges.border, edges.padding, rect.width, rect.height))
            })
            .unwrap_or((PhysicalEdges::default(), PhysicalEdges::default(), 0.0, 0.0));
        let inline = is_non_replaced_inline(doc, view, node, piece);
        let excess = metrics
            .filter(|_| !table)
            .and_then(|m| view.scroll_excess_from_metrics(node, m));
        (metrics, bounds, inline, excess)
    });
    let (border, padding, border_w, border_h) = bounds;
    let viewport = doc.viewport();
    let (scroll_width, scroll_height) = if inline && !is_root {
        (0.0, 0.0)
    } else {
        let base = match excess {
            Some((ex, ey)) => (f64::from(ex), f64::from(ey)),
            None => table_or_fallback_excess(metrics, border_w, border_h, border, table),
        };
        if is_root {
            let extra = document_scroll_excess(doc, node).unwrap_or((0.0, 0.0));
            (
                base.0.max(f64::from(extra.0)),
                base.1.max(f64::from(extra.1)),
            )
        } else {
            base
        }
    };
    let (scroll_left, scroll_top) = if is_root {
        let page = page_scroll(doc);
        (f64::from(page.x), f64::from(page.y))
    } else {
        (
            metrics.map_or(0.0, |m| f64::from(m.scroll_left)),
            metrics.map_or(0.0, |m| f64::from(m.scroll_top)),
        )
    };
    let single_line_input = is_single_line_input(&doc.dom, node);
    let content_width =
        (border_w - border.left - border.right - padding.left - padding.right).max(0.0);
    let content_height =
        (border_h - border.top - border.bottom - padding.top - padding.bottom).max(0.0);
    let (client_width, client_height, client_top, client_left) = if is_root {
        (viewport.width, viewport.height, 0.0, 0.0)
    } else if inline {
        (0.0, 0.0, 0.0, 0.0)
    } else if table {
        (border_w, border_h, 0.0, 0.0)
    } else if single_line_input {
        (
            content_width,
            (border_h - border.top - border.bottom).max(0.0),
            border.top,
            border.left + padding.left,
        )
    } else {
        (
            (border_w - border.left - border.right).max(0.0),
            (border_h - border.top - border.bottom).max(0.0),
            border.top,
            border.left,
        )
    };
    if single_line_input {
        overflows_x = scroll_width > 0.0;
    }
    Some(ScrollInfo {
        scroll_top,
        scroll_left,
        scroll_width: scroll_width.max(0.0),
        scroll_height: scroll_height.max(0.0),
        client_width: f64::from(client_width),
        client_height: f64::from(client_height),
        client_top: f64::from(client_top),
        client_left: f64::from(client_left),
        content_width: f64::from(content_width),
        content_height: f64::from(content_height),
        has_box,
        overflows_x,
        overflows_y,
        user_scrollable_x,
        user_scrollable_y,
        stop_scroll_chain_x,
        stop_scroll_chain_y,
    })
}

#[wasm_bindgen]
impl DomHandle {
    pub(crate) fn apply_sticky_after_resolve(&self, mode: StickyResolve) {
        if matches!(mode, StickyResolve::Skip) {
            return;
        }
        let Ok(mut nodes) = self.sticky_nodes.try_borrow_mut() else {
            return;
        };
        let Ok(mut insets) = self.sticky_insets.try_borrow_mut() else {
            return;
        };
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return;
        };
        let scroll = self.page_scroll.get();
        doc.layout.set_page_scroll(scroll.x, scroll.y);
        let doc_ref: &WaveDoc = &doc;
        if matches!(mode, StickyResolve::RescanAndApply) {
            insets.clear();
            *nodes = crate::layout::sticky::collect_sticky_nodes_and_insets(doc_ref, &mut insets);
            self.sticky_collected.set(true);
        } else {
            crate::layout::sticky::apply_sticky_offsets(doc_ref, nodes.as_slice(), &mut insets);
        }
        self.sticky_scroll_dirty.set(false);
    }

    pub(crate) fn sticky_resolved_insets(&self, id: NodeId) -> Option<[Option<f32>; 4]> {
        self.sticky_insets.try_borrow().ok()?.get(&id).copied()
    }

    #[wasm_bindgen(js_name = "stickyShift")]
    pub fn sticky_shift(&self, node_id: u32) -> Vec<f32> {
        self.ensure_layout();
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return vec![0.0, 0.0];
        };
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return vec![0.0, 0.0];
        };
        ensure_node_inline_shaped(&mut doc, node_id);
        let shift = crate::layout::sticky::sticky_shift_for_node(&doc, node_id);
        vec![shift.x, shift.y]
    }

    #[wasm_bindgen(js_name = "setPageScroll")]
    pub fn set_page_scroll(&self, x: f64, y: f64) {
        let next = crate::layout::sticky::PageScroll {
            x: if x.is_finite() { x as f32 } else { 0.0 },
            y: if y.is_finite() { y as f32 } else { 0.0 },
        };
        let cur = self.page_scroll.get();
        if (cur.x - next.x).abs() < 0.01 && (cur.y - next.y).abs() < 0.01 {
            return;
        }
        self.page_scroll.set(next);
        let mut auto_changed = false;
        if let Ok(mut doc) = self.doc.try_borrow_mut() {
            auto_changed = doc.layout.set_page_scroll(next.x, next.y);
            doc.enqueue_visible_lazy_images();
            if auto_changed {
                doc.mark_damage(Damage::LAYOUT | Damage::PAINT);
            }
        }
        if auto_changed {
            self.layout_dirty.set(true);
        }
        if !self.layout_dirty.boxes() {
            self.apply_sticky_after_resolve(StickyResolve::ApplyOnly);
        } else {
            self.sticky_scroll_dirty.set(true);
        }
    }

    #[wasm_bindgen(
        js_name = "nodeScrollInfo",
        unchecked_return_type = "KsScrollInfo | null"
    )]
    pub fn node_scroll_info(&self, node_id: u32) -> Result<JsValue, JsError> {
        match self.read_scroll_info(node_id) {
            Some(i) if i.all_finite() => crate::json_js::to_js(&i),
            Some(i) => serde_wasm_bindgen::to_value(&i).map_err(|e| JsError::new(&e.to_string())),
            None => Ok(JsValue::NULL),
        }
    }

    pub(crate) fn read_scroll_info(&self, node_id: u32) -> Option<ScrollInfo> {
        self.ensure_layout();
        let internal_id = self.resolve_node_id(node_id)?;
        let mut doc = self.doc.try_borrow_mut().ok()?;
        ensure_node_inline_shaped(&mut doc, internal_id);
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            scroll_info_for(&doc, internal_id)
        }));
        result.unwrap_or(None)
    }

    #[wasm_bindgen(
        js_name = "setNodeScrollOffset",
        unchecked_return_type = "KsScrollOffset | null"
    )]
    pub fn set_node_scroll_offset(&self, node_id: u32, x: f64, y: f64) -> Result<JsValue, JsError> {
        match self.write_scroll_offset(node_id, x, y) {
            Some(o) if o.x.is_finite() && o.y.is_finite() => crate::json_js::to_js(&o),
            Some(o) => serde_wasm_bindgen::to_value(&o).map_err(|e| JsError::new(&e.to_string())),
            None => Ok(JsValue::NULL),
        }
    }

    pub(crate) fn write_scroll_offset(&self, node_id: u32, x: f64, y: f64) -> Option<ScrollOffset> {
        let node_id = self.resolve_node_id(node_id)?;
        let mut doc = self.doc.try_borrow_mut().ok()?;
        ensure_node_inline_shaped(&mut doc, node_id);
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let (frag_id, _, max_x, max_y) = scroll_target(&doc, node_id)?;
            let clamped_x = if x.is_finite() {
                clamp_axis(x, max_x)
            } else {
                0.0
            };
            let clamped_y = if y.is_finite() {
                clamp_axis(y, max_y)
            } else {
                0.0
            };
            let (_, auto_changed) = apply_scroll(&mut *doc, frag_id, clamped_x, clamped_y);
            Some((
                ScrollOffset {
                    x: clamped_x,
                    y: clamped_y,
                },
                auto_changed,
            ))
        }));
        let (offset, auto_changed) = match result.unwrap_or(None) {
            Some((offset, auto_changed)) => (Some(offset), auto_changed),
            None => (None, false),
        };
        drop(doc);
        if auto_changed {
            self.layout_dirty.set(true);
        }
        if offset.is_some() {
            self.apply_sticky_after_resolve(StickyResolve::ApplyOnly);
        }
        offset
    }

    /// Walk ancestors from `start_id` (stopping before `stop_id`) and return the first node
    /// with `overflow: auto | scroll` on either axis without computing subtree scroll excess.
    #[wasm_bindgen(js_name = "nextWheelScrollable")]
    pub fn next_wheel_scrollable(&self, start_id: u32, stop_id: i32, max_hops: u32) -> i32 {
        self.ensure_layout();
        let Some(mut cur) = self.resolve_node_id(start_id) else {
            return -1;
        };
        let stop = if stop_id >= 0 {
            self.resolve_node_id(stop_id as u32)
        } else {
            None
        };
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return -1,
        };
        let mut found: Option<NodeId> = None;
        for _ in 0..max_hops {
            if Some(cur) == stop {
                break;
            }
            let Some(links) = doc.links(cur) else {
                break;
            };
            if is_user_scroll_container(&doc.dom, cur) {
                found = Some(cur);
                break;
            }
            let Some(parent) = links.parent else {
                break;
            };
            cur = parent;
        }
        drop(doc);
        match found {
            Some(id) => self.external_node_id_i32(id),
            None => -1,
        }
    }
}

#[cfg(test)]
impl DomHandle {
    pub fn scroll_node_by(&self, node_id: u32, dx: f64, dy: f64) -> bool {
        self.ensure_layout();
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(doc) => doc,
            Err(_) => return false,
        };
        let res = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let (frag_id, current, max_x, max_y) = scroll_target(&doc, node_id)?;
            let raw_x = if dx.is_finite() {
                f64::from(current.x) + dx
            } else {
                f64::from(current.x)
            };
            let raw_y = if dy.is_finite() {
                f64::from(current.y) + dy
            } else {
                f64::from(current.y)
            };
            let next_x = clamp_axis(raw_x, max_x);
            let next_y = clamp_axis(raw_y, max_y);
            Some(apply_scroll(&mut *doc, frag_id, next_x, next_y))
        }));
        let (changed, auto_changed) = res.unwrap_or(None).unwrap_or((false, false));
        drop(doc);
        if auto_changed {
            self.layout_dirty.set(true);
        }
        if changed {
            self.apply_sticky_after_resolve(StickyResolve::ApplyOnly);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::query_selector_id;

    fn document(html: &str) -> DomHandle {
        let dom = DomHandle::new(html, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        dom
    }

    fn scroll_info(dom: &DomHandle, selector: &str) -> ScrollInfo {
        dom.read_scroll_info(query_selector_id(dom, selector))
            .unwrap_or_else(|| panic!("{selector} has scroll info"))
    }

    #[test]
    fn a_single_line_input_reports_its_content_box_as_the_client_box() {
        let dom = document(
            r#"<!DOCTYPE html><body style="margin:0">
            <input id="i" style="appearance:none;height:200px;width:300px;
                   border-width:10px 20px;border-style:solid;padding:2px;
                   box-sizing:content-box"></body>"#,
        );
        let info = scroll_info(&dom, "#i");
        assert_eq!((info.client_width, info.client_height), (300.0, 204.0));
        assert_eq!((info.client_left, info.client_top), (22.0, 10.0));
    }

    #[test]
    fn text_input_scrolls_its_live_value_without_growing_the_box() {
        let dom = document(r#"<!doctype html><input style="width:80px" value="a">"#);
        let input = query_selector_id(&dom, "input");
        let before = scroll_info(&dom, "input");
        assert_eq!(before.scroll_width, 0.0);
        assert!(dom.set_input_text(input, &"0123456789".repeat(100)));
        let after = scroll_info(&dom, "input");
        assert_eq!(after.client_width, before.client_width);
        assert!(after.scroll_width > 33.0);
        let offset = dom.write_scroll_offset(input, 33.0, 0.0).unwrap();
        assert_eq!(offset.x, 33.0);
        assert_eq!(scroll_info(&dom, "input").scroll_left, 33.0);
    }

    #[test]
    fn a_textarea_keeps_its_padding_box_as_the_client_box() {
        let dom = document(
            r#"<!DOCTYPE html><body style="margin:0">
            <textarea id="t" style="appearance:none;height:200px;width:300px;
                   border-width:10px 20px;border-style:solid;padding:2px;
                   box-sizing:content-box"></textarea></body>"#,
        );
        let info = scroll_info(&dom, "#t");
        assert_eq!((info.client_width, info.client_height), (304.0, 204.0));
        assert_eq!((info.client_left, info.client_top), (20.0, 10.0));
    }

    #[test]
    fn next_wheel_scrollable_skips_non_scrollable_and_hidden_ancestors() {
        let dom = document(
            r#"<!DOCTYPE html><body>
            <div id="outer" style="overflow-y:scroll;height:100px">
              <div id="hidden" style="overflow:hidden;height:100px">
                <div id="inner" style="overflow:auto;height:80px">
                  <div id="plain"><p id="leaf">text</p></div>
                </div>
              </div>
            </div></body>"#,
        );
        let html = query_selector_id(&dom, "html") as i32;
        let leaf = query_selector_id(&dom, "#leaf");
        let inner = query_selector_id(&dom, "#inner");
        let outer = query_selector_id(&dom, "#outer");
        assert_eq!(dom.next_wheel_scrollable(leaf, html, 64), inner as i32);
        let inner_parent = dom.parent_id(inner) as u32;
        assert_eq!(
            dom.next_wheel_scrollable(inner_parent, html, 64),
            outer as i32,
            "overflow:hidden must be skipped to reach the outer scroller"
        );
        let outer_parent = dom.parent_id(outer) as u32;
        assert_eq!(dom.next_wheel_scrollable(outer_parent, html, 64), -1);
    }

    #[test]
    fn next_wheel_scrollable_respects_stop_id_and_hop_limit() {
        let dom = document(
            r#"<!DOCTYPE html><html style="overflow:auto"><body>
            <div id="a"><div id="b"><p id="leaf">text</p></div></div></body></html>"#,
        );
        let html = query_selector_id(&dom, "html") as i32;
        let leaf = query_selector_id(&dom, "#leaf");
        assert_eq!(
            dom.next_wheel_scrollable(leaf, html, 64),
            -1,
            "must stop before stop_id even when html has overflow:auto"
        );
        assert_eq!(
            dom.next_wheel_scrollable(leaf, -1, 4),
            -1,
            "four hops stop at body before reaching html"
        );
        assert_eq!(
            dom.next_wheel_scrollable(leaf, -1, 5),
            html,
            "five hops reach html (leaf, #b, #a, body, html)"
        );
    }

    #[test]
    fn only_in_flow_margin_edges_get_the_scrollers_end_padding() {
        for display in ["block", "flex"] {
            let dom = document(&format!(
                r#"<!doctype html><style>
                section {{display:{display};flex-direction:column;overflow:hidden;
                         width:200px;height:40px;padding:0 40px 50px 0;border:1px solid}}
                div {{flex:none;width:250px;height:150px}}
                article {{flex:none;width:60px;height:30px}}
                </style>
                <section id="direct"><div></div></section>
                <section id="nested"><article><div></div></article></section>
                <section id="negative"><div style="margin:0 -10px -20px 0"></div></section>"#
            ));
            for (selector, expected) in [
                ("#direct", (290.0, 200.0)),
                ("#nested", (250.0, 150.0)),
                ("#negative", (280.0, 180.0)),
            ] {
                let info = scroll_info(&dom, selector);
                let width = info.client_width + info.scroll_width;
                let height = info.client_height + info.scroll_height;
                assert_eq!((width, height), expected, "{display} {selector}");
            }
        }
    }

    #[test]
    fn propagated_body_overflow_does_not_create_a_second_scroll_range() {
        for (root, expected) in [("visible", 0.0), ("hidden", 200.0)] {
            let dom = document(&format!(
                r#"<!doctype html><html style="overflow:{root}">
                <body style="margin:0;padding:4000px;overflow:hidden">
                <div style="width:200px;height:200px"></div></body></html>"#
            ));
            let info = scroll_info(&dom, "body");
            assert_eq!(info.client_width, 8000.0);
            assert_eq!(info.scroll_width, expected, "{root}");
        }
    }

    #[test]
    fn end_padding_follows_the_scroll_direction() {
        for mode in ["horizontal-tb", "vertical-lr", "vertical-rl"] {
            for dir in ["ltr", "rtl"] {
                let dom = document(&format!(
                    r#"<!doctype html><section style="width:100px;height:100px;overflow:hidden;
                    padding:7px 20px 13px 5px;writing-mode:{mode};direction:{dir}">
                    <div style="width:180px;height:180px"></div></section>"#
                ));
                let s = scroll_info(&dom, "section");
                assert_eq!(
                    (s.scroll_width, s.scroll_height),
                    (80.0, 80.0),
                    "{mode} {dir}"
                );
            }
        }
    }

    #[test]
    fn margins_do_not_add_scroll_range_to_an_auto_height_box() {
        for display in ["block", "flex"] {
            for overflow in ["visible", "clip", "hidden"] {
                let dom = document(&format!(
                    r#"<!doctype html><style>
                    section {{display:{display};overflow:{overflow}}}
                    div {{height:20px;min-width:20px;margin:20px 10px}}
                    </style><section><div><div></div> </div><div></div> </section>"#
                ));
                let info = scroll_info(&dom, "section");
                assert_eq!(info.scroll_height, 0.0, "{display} {overflow}");
            }
        }
    }

    #[test]
    fn negative_margins_keep_scrollable_overflow_past_the_padding_box() {
        let dom = document(
            r#"<!DOCTYPE html><body style="margin:0">
            <div id="w" style="width:90px;border:10px solid;overflow:visible">
              <div style="margin:-10px;height:100px;width:100px"></div>
            </div></body>"#,
        );
        let info = scroll_info(&dom, "#w");
        assert_eq!((info.client_width, info.client_height), (90.0, 80.0));
        assert_eq!((info.scroll_width, info.scroll_height), (0.0, 10.0));
    }

    #[test]
    fn scroll_range_and_write_clamp_include_transformed_sticky_overflow() {
        let dom = document(
            r#"<!DOCTYPE html><body style="margin:0">
            <div id="scroller" style="height:100px;overflow:auto">
              <div style="height:50px"></div>
              <div style="height:50px;position:sticky;bottom:20px;transform:translateY(20px)"></div>
            </div>
            <div style="height:2000px"></div></body>"#,
        );
        let scroller = query_selector_id(&dom, "#scroller");
        let info = scroll_info(&dom, "#scroller");
        assert_eq!(info.client_height, 100.0);
        let accepted = dom
            .write_scroll_offset(scroller, 0.0, 20.0)
            .expect("write y=20");
        assert_eq!((accepted.x, accepted.y), (0.0, 20.0));
        let clamped = dom
            .write_scroll_offset(scroller, 0.0, 50.0)
            .expect("write y=50");
        assert_eq!((clamped.x, clamped.y), (0.0, 20.0));
    }

    #[test]
    fn non_scroll_containers_reject_scroll_writes() {
        let dom = document(
            r#"<!DOCTYPE html><body style="margin:0">
            <div id="clip" style="overflow:clip;height:100px"><div style="height:300px"></div></div>
            <div id="contain" style="contain:paint;height:100px"><div style="height:300px"></div></div>
            <div id="plain" style="height:100px"><div style="height:300px"></div></div>
            <div id="hidden" style="overflow:hidden;height:100px"><div style="height:300px"></div></div>
            <div id="auto" style="overflow:auto;height:100px"><div style="height:300px"></div></div>
            </body>"#,
        );
        for selector in ["#clip", "#contain", "#plain"] {
            let id = query_selector_id(&dom, selector);
            assert!(
                dom.write_scroll_offset(id, 0.0, 50.0).is_none(),
                "{selector} is not a scroll container"
            );
            assert_eq!(scroll_info(&dom, selector).scroll_top, 0.0, "{selector}");
        }
        for selector in ["#hidden", "#auto"] {
            let id = query_selector_id(&dom, selector);
            let offset = dom
                .write_scroll_offset(id, 0.0, 50.0)
                .unwrap_or_else(|| panic!("{selector} accepts a scroll offset"));
            assert_eq!(offset.y, 50.0, "{selector}");
        }
    }

    #[test]
    fn non_finite_scroll_offsets_normalize_to_zero() {
        let dom = document(
            r#"<!DOCTYPE html><body style="margin:0">
            <div id="auto" style="overflow:auto;height:100px"><div style="height:300px"></div></div>
            </body>"#,
        );
        let id = query_selector_id(&dom, "#auto");
        assert_eq!(dom.write_scroll_offset(id, 0.0, 50.0).unwrap().y, 50.0);
        for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            let offset = dom
                .write_scroll_offset(id, 0.0, value)
                .expect("non-finite write clamps to zero");
            assert_eq!(offset.y, 0.0, "y={value}");
        }
        let page_offset = |dom: &DomHandle| {
            let doc = dom.doc_for_test().borrow();
            let root = doc.layout.fragments().root().expect("root fragment");
            let point = doc.layout.scroll().get(root);
            (point.x, point.y)
        };
        dom.set_page_scroll(0.0, f64::INFINITY);
        assert_eq!(page_offset(&dom), (0.0, 0.0));
        dom.set_page_scroll(0.0, 50.0);
        dom.set_page_scroll(0.0, f64::NAN);
        assert_eq!(page_offset(&dom), (0.0, 0.0));
        dom.set_page_scroll(0.0, 50.0);
        dom.set_page_scroll(f64::NEG_INFINITY, f64::NEG_INFINITY);
        assert_eq!(page_offset(&dom), (0.0, 0.0));
    }
}
