// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wave 9 list markers: inline list items, bidi direction, pseudo-element
//! list items, and `::marker` content.

use wave_dom::NodeId;
use wave_layout::box_tree::{BoxKind, BoxTree};
use wave_layout::fragment::{FragmentTree, LineItem};
use wave_layout::style_extract::{DisplayMode, PositionKind};
use wave_layout::{BoxId, FragmentId};

use crate::test_support::query_selector_id;
use crate::DomHandle;

fn page_with_head(head: &str, body: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!(
            "<!DOCTYPE html><html><head>{head}</head><body style='margin:0'>{body}</body></html>"
        ),
        "https://example.com/",
    );
    dom.set_viewport(400, 300);
    dom.resolve_layout();
    dom
}

fn page(body: &str) -> DomHandle {
    page_with_head("", body)
}

fn node_id(dom: &DomHandle, selector: &str) -> NodeId {
    let external = query_selector_id(dom, selector);
    dom.resolve_node_id(external).expect("mapped node")
}

fn find_box(tree: &BoxTree, node: NodeId) -> Option<BoxId> {
    let root = tree.root()?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree.get(id).is_some_and(|b| b.node_id == Some(node)) {
            return Some(id);
        }
        stack.extend(tree.children(id));
    }
    None
}

fn find_fragment_for_box(tree: &FragmentTree, box_id: BoxId) -> Option<FragmentId> {
    let root = tree.root()?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree
            .get(id)
            .is_some_and(|fragment| fragment.box_id == box_id)
        {
            return Some(id);
        }
        stack.extend(tree.children(id));
    }
    None
}

fn marker_box(tree: &BoxTree, node: NodeId) -> Option<BoxId> {
    let item = find_box(tree, node)?;
    tree.children(item).find(|&id| {
        tree.get(id)
            .is_some_and(|b| b.kind == BoxKind::Text && tree.synthetic_text_of(b).is_some())
    })
}

fn marker_text(dom: &DomHandle, selector: &str) -> String {
    let node = node_id(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    let marker = marker_box(boxes, node).expect("list item has a marker");
    let node_ref = boxes.get(marker).expect("marker box");
    boxes
        .synthetic_text_of(node_ref)
        .expect("marker text")
        .to_string()
}

fn pseudo_box(tree: &BoxTree, node: NodeId) -> Option<BoxId> {
    let item = find_box(tree, node)?;
    tree.children(item).find(|&id| {
        tree.get(id)
            .is_some_and(|b| b.node_id.is_none() && b.kind != BoxKind::Text)
    })
}

#[test]
fn an_inline_list_item_has_an_inside_marker() {
    let dom = page(
        "<ul style='list-style:disc outside'>\
           <li id=inline style='display:inline list-item'>inline</li>\
           <li id=block>block</li>\
         </ul>",
    );
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    let inline_id = node_id(&dom, "#inline");
    let inline = marker_box(boxes, inline_id).expect("inline item is collected");
    let inline_style = boxes.style(inline).expect("inline marker style");
    assert_ne!(
        inline_style.position,
        PositionKind::Absolute,
        "an inline list item's marker is inside its own content"
    );

    // Negative control: a block list item keeps its outside marker.
    let block_id = node_id(&dom, "#block");
    let block = marker_box(boxes, block_id).expect("block item is collected");
    let block_style = boxes.style(block).expect("block marker style");
    assert_eq!(
        block_style.position,
        PositionKind::Absolute,
        "a block list item with list-style-position: outside has an outside marker"
    );
}

/// `(is_rtl, x offset)` for each glyph run of an outside marker.
fn marker_runs(dom: &DomHandle, selector: &str) -> Vec<(bool, f32)> {
    let node = node_id(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    let marker = marker_box(boxes, node).expect("outside list item");
    let tree = doc.layout.fragments();
    let frag_id = find_fragment_for_box(tree, marker).expect("marker fragment");
    let fragment = tree.get(frag_id).expect("marker fragment");
    tree.lines_for(fragment)
        .iter()
        .flat_map(|line| tree.line_items(line))
        .filter_map(|item| match item {
            LineItem::TextRun { is_rtl, x, .. } => Some((*is_rtl, *x)),
            LineItem::InlineBoxDecoration { .. } | LineItem::AtomicBox { .. } => None,
        })
        .collect()
}

fn run_offset(runs: &[(bool, f32)], rtl: bool) -> f32 {
    runs.iter()
        .find(|(is_rtl, _)| *is_rtl == rtl)
        .map(|(_, offset)| *offset)
        .unwrap_or_else(|| {
            panic!(
                "marker has a {} run: {runs:?}",
                if rtl { "RTL" } else { "LTR" }
            )
        })
}

#[test]
fn an_outside_marker_uses_its_items_direction() {
    let dom = page(
        "<ul style='list-style-type:\"א a\"; font:20px monospace'>\
           <li id=ltr>x</li>\
         </ul>\
         <ul style='list-style-type:\"א a\"; direction:rtl; font:20px monospace'>\
           <li id=rtl>x</li>\
         </ul>",
    );
    let ltr = marker_runs(&dom, "#ltr");
    let rtl = marker_runs(&dom, "#rtl");

    // In an LTR paragraph the Hebrew run comes first visually; in an RTL
    // paragraph the Latin run is placed to its left, so the Hebrew run moves
    // to the right.
    assert!(
        run_offset(&ltr, true) < run_offset(&ltr, false),
        "LTR base direction: {ltr:?}"
    );
    assert!(
        run_offset(&rtl, true) > run_offset(&rtl, false),
        "RTL base direction: {rtl:?}"
    );
}

#[test]
fn a_before_pseudo_with_display_list_item_is_collected() {
    let dom = page_with_head(
        "<style>#item::before { content: 'p'; display: list-item; list-style-type: decimal }</style>",
        "<ul><li id=item>x</li></ul>",
    );
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    let item = node_id(&dom, "#item");
    let before = pseudo_box(boxes, item).expect("::before pseudo box exists");
    let display = boxes.style(before).expect("pseudo style").display;
    assert_eq!(
        display,
        DisplayMode::ListItem,
        "a ::before with display:list-item is a list item of its originating element"
    );
}

#[test]
fn an_inline_before_pseudo_is_not_collected() {
    let dom = page_with_head(
        "<style>#item::before { content: 'p' }</style>",
        "<ul><li id=item>x</li></ul>",
    );
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    let item = node_id(&dom, "#item");
    let before = pseudo_box(boxes, item).expect("::before pseudo box exists");
    let display = boxes.style(before).expect("pseudo style").display;
    assert_ne!(
        display,
        DisplayMode::ListItem,
        "a default ::before is inline and is not a list item"
    );
}

#[test]
fn marker_content_overrides_the_list_style() {
    let dom = page_with_head(
        "<style>::marker { content: '→ ' }</style>",
        "<ul><li id=item>x</li></ul>",
    );
    assert_eq!(marker_text(&dom, "#item"), "→ ");
}

#[test]
fn marker_content_none_suppresses_the_marker() {
    let dom = page_with_head(
        "<style>::marker { content: none }</style>",
        "<ul><li id=item>x</li></ul>",
    );
    let node = node_id(&dom, "#item");
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    assert!(
        marker_box(boxes, node).is_none(),
        "content: none removes the marker box"
    );
}

#[test]
fn marker_counter_uses_the_list_item_value() {
    let dom = page_with_head(
        "<style>::marker { content: counter(list-item) ') ' }</style>",
        "<ul><li>one</li><li id=item>two</li></ul>",
    );
    assert_eq!(marker_text(&dom, "#item"), "2) ");
}

#[test]
fn marker_counters_uses_the_list_item_scope() {
    let dom = page_with_head(
        "<style>::marker { content: counters(list-item, '.') ' ' }</style>",
        "<ul><li>one</li><li id=item>two</li></ul>",
    );
    assert_eq!(marker_text(&dom, "#item"), "2 ");
}

#[test]
fn armenian_georgian_and_lower_greek_markers() {
    let dom = page(
        "<ul style='list-style-type:armenian'><li id=armenian>x</li></ul>\
         <ul style='list-style-type:georgian'><li id=georgian>x</li></ul>\
         <ul style='list-style-type:lower-greek'><li id=greek>x</li></ul>",
    );
    assert_eq!(marker_text(&dom, "#armenian"), "Ա. ");
    assert_eq!(marker_text(&dom, "#georgian"), "ა. ");
    assert_eq!(marker_text(&dom, "#greek"), "α. ");
}

#[test]
fn an_unknown_list_style_keeps_the_fallback_glyph() {
    let dom = page("<ul style='list-style-type:not-a-counter-style'><li id=item>x</li></ul>");
    assert_eq!(
        marker_text(&dom, "#item"),
        "□",
        "an unknown named style with no @counter-style rule keeps the old fallback"
    );
}
