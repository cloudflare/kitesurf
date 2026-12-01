// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wave 9 list markers: inline list items, bidi direction, pseudo-element
//! list items, and `::marker` content.

use crate::DomHandle;
use blitz_dom::node::{ListItemLayout, Marker};
use blitz_dom::{BaseDocument, NodeId};
use parley::layout::PositionedLayoutItem;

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
    let external = dom.query_selector(selector).expect("query parses") as u32;
    dom.resolve_node_id(external).expect("mapped node")
}

fn list_item_data<'a>(
    dom: &DomHandle,
    doc: &'a BaseDocument,
    selector: &str,
) -> Option<&'a ListItemLayout> {
    let id = node_id(dom, selector);
    doc.get_node(id)?.element_data()?.list_item_data()
}

fn marker(dom: &DomHandle, doc: &BaseDocument, selector: &str) -> Marker {
    list_item_data(dom, doc, selector)
        .expect("list item has a marker")
        .marker
        .clone()
}

#[test]
fn an_inline_list_item_has_an_inside_marker() {
    let dom = page(
        "<ul style='list-style:disc outside'>\
           <li id=inline style='display:inline list-item'>inline</li>\
           <li id=block>block</li>\
         </ul>",
    );
    let doc = dom.doc.borrow();
    let inline_id = node_id(&dom, "#inline");
    let inline = list_item_data(&dom, doc.as_ref(), "#inline").expect("inline item is collected");
    assert!(
        inline
            .outside_marker_layout(doc.tree(), inline_id)
            .is_none(),
        "an inline list item's marker is inside its own content"
    );

    // Negative control: a block list item keeps its outside marker.
    let block_id = node_id(&dom, "#block");
    let block = list_item_data(&dom, doc.as_ref(), "#block").expect("block item is collected");
    assert!(
        block.outside_marker_layout(doc.tree(), block_id).is_some(),
        "a block list item with list-style-position: outside has an outside marker"
    );
}

/// `(is_rtl, x offset)` for each glyph run of an outside marker.
fn marker_runs(dom: &DomHandle, doc: &BaseDocument, selector: &str) -> Vec<(bool, f32)> {
    let id = node_id(dom, selector);
    let item = list_item_data(dom, doc, selector).expect("outside list item");
    let layout = item
        .outside_marker_layout(doc.tree(), id)
        .expect("outside marker");
    layout
        .lines()
        .flat_map(|line| line.items())
        .filter_map(|item| match item {
            PositionedLayoutItem::GlyphRun(run) => Some((run.run().is_rtl(), run.offset())),
            PositionedLayoutItem::InlineBox(_) => None,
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
    let doc = dom.doc.borrow();
    let ltr = marker_runs(&dom, doc.as_ref(), "#ltr");
    let rtl = marker_runs(&dom, doc.as_ref(), "#rtl");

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
    let doc = dom.doc.borrow();
    let item = node_id(&dom, "#item");
    let before = doc
        .get_node(item)
        .and_then(|node| node.before())
        .expect("::before pseudo node exists");
    let data = doc
        .get_node(before)
        .and_then(|node| node.element_data())
        .and_then(|element| element.list_item_data());
    assert!(
        data.is_some(),
        "a ::before with display:list-item is a list item of its originating element"
    );
}

#[test]
fn an_inline_before_pseudo_is_not_collected() {
    let dom = page_with_head(
        "<style>#item::before { content: 'p' }</style>",
        "<ul><li id=item>x</li></ul>",
    );
    let doc = dom.doc.borrow();
    let item = node_id(&dom, "#item");
    let before = doc
        .get_node(item)
        .and_then(|node| node.before())
        .expect("::before pseudo node exists");
    let data = doc
        .get_node(before)
        .and_then(|node| node.element_data())
        .and_then(|element| element.list_item_data());
    assert!(
        data.is_none(),
        "a default ::before is inline and is not a list item"
    );
}

#[test]
fn marker_content_overrides_the_list_style() {
    let dom = page_with_head(
        "<style>::marker { content: '→ ' }</style>",
        "<ul><li id=item>x</li></ul>",
    );
    let doc = dom.doc.borrow();
    assert_eq!(
        marker(&dom, doc.as_ref(), "#item"),
        Marker::String("→ ".to_string())
    );
}

#[test]
fn marker_content_none_suppresses_the_marker() {
    let dom = page_with_head(
        "<style>::marker { content: none }</style>",
        "<ul><li id=item>x</li></ul>",
    );
    let doc = dom.doc.borrow();
    assert!(
        list_item_data(&dom, doc.as_ref(), "#item").is_none(),
        "content: none removes the marker box"
    );
}

#[test]
fn marker_counter_uses_the_list_item_value() {
    let dom = page_with_head(
        "<style>::marker { content: counter(list-item) ') ' }</style>",
        "<ul><li>one</li><li id=item>two</li></ul>",
    );
    let doc = dom.doc.borrow();
    assert_eq!(
        marker(&dom, doc.as_ref(), "#item"),
        Marker::String("2) ".to_string())
    );
}

#[test]
fn marker_counters_uses_the_list_item_scope() {
    let dom = page_with_head(
        "<style>::marker { content: counters(list-item, '.') ' ' }</style>",
        "<ul><li>one</li><li id=item>two</li></ul>",
    );
    let doc = dom.doc.borrow();
    assert_eq!(
        marker(&dom, doc.as_ref(), "#item"),
        Marker::String("2 ".to_string())
    );
}

#[test]
fn armenian_georgian_and_lower_greek_markers() {
    let dom = page(
        "<ul style='list-style-type:armenian'><li id=armenian>x</li></ul>\
         <ul style='list-style-type:georgian'><li id=georgian>x</li></ul>\
         <ul style='list-style-type:lower-greek'><li id=greek>x</li></ul>",
    );
    let doc = dom.doc.borrow();
    assert_eq!(
        marker(&dom, doc.as_ref(), "#armenian"),
        Marker::String("Ա. ".to_string())
    );
    assert_eq!(
        marker(&dom, doc.as_ref(), "#georgian"),
        Marker::String("ა. ".to_string())
    );
    assert_eq!(
        marker(&dom, doc.as_ref(), "#greek"),
        Marker::String("α. ".to_string())
    );
}

#[test]
fn an_unknown_list_style_keeps_the_fallback_glyph() {
    let dom = page("<ul style='list-style-type:not-a-counter-style'><li id=item>x</li></ul>");
    let doc = dom.doc.borrow();
    assert_eq!(
        marker(&dom, doc.as_ref(), "#item"),
        Marker::Char('□'),
        "an unknown named style with no @counter-style rule keeps the old fallback"
    );
}
