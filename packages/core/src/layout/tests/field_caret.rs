// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The caret of a text field through the calls that the page script makes for a click, for typing
//! and for a blur.

use wave_layout::geometry::PhysicalPoint;

use crate::layout::client_rects::range_rects;
use crate::layout::hit_test::form_control_caret;
use crate::test_support::query_selector_id;
use crate::DomHandle;

const STYLE: &str = "<!DOCTYPE html><style>body{margin:0}\
    #field,#ref{position:absolute;left:0;margin:0;border:0;padding:0;width:150px;height:30px;\
    font:20px/30px sans-serif;white-space:pre} #field{top:0} #ref{top:40px}</style>";
const LONG: &str = "Will the milliner limit immense illumination?";

fn page(body: &str) -> DomHandle {
    let dom = DomHandle::new(&format!("{STYLE}{body}"), "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn click(dom: &DomHandle, x: f32, y: f32) -> Option<usize> {
    let doc = dom.doc_for_test().borrow();
    let caret = form_control_caret(&doc, x, y, PhysicalPoint { x, y });
    caret.map(|(_, offset)| offset)
}

fn scroll_left(dom: &DomHandle) -> f32 {
    let node = dom.resolve_node_id(query_selector_id(dom, "#field"));
    let doc = dom.doc_for_test().borrow();
    let field = doc.layout.fragments().field_of(node.expect("node"));
    let (id, _) = field.expect("a text field");
    doc.layout.scroll().get(id).x
}

fn type_text(dom: &DomHandle, text: &str) {
    let field = query_selector_id(dom, "#field");
    assert!(dom.set_input_text(field, text));
    dom.reveal_caret(field);
    dom.resolve_layout();
}

#[test]
fn a_click_in_a_scaled_field_lands_between_the_letters() {
    let text = "Will iii mm";
    let dom = page(&format!(
        "<div style='transform:scale(2);transform-origin:0 0'>\
         <input id=field value='{text}'><p id=ref>{text}</p></div>"
    ));
    let reference = dom.child_ids(query_selector_id(&dom, "#ref"))[0];
    let node = dom.resolve_node_id(reference).expect("text");
    for start in 0..text.len() {
        let rects = {
            let mut doc = dom.doc_for_test().borrow_mut();
            range_rects(&mut doc, (node, start), (node, start + 1))
        };
        let (x, width) = (rects[0].x, rects[0].width);
        let clicks = [0.25, 0.75].map(|side| click(&dom, x + width * side, 30.0));
        assert_eq!(clicks, [Some(start), Some(start + 1)], "letter {start}");
    }
    assert_eq!(click(&dom, 10.0, 110.0), None, "the paragraph is no field");
}

#[test]
fn typing_keeps_the_caret_in_view_until_the_field_loses_the_focus() {
    let dom = page("<input id=field>");
    let field = query_selector_id(&dom, "#field");
    assert!(dom.set_focus(field));
    type_text(&dom, "Will");
    assert_eq!(scroll_left(&dom), 0.0, "it fits");
    type_text(&dom, LONG);
    let end = scroll_left(&dom);
    assert!(end > 0.0);
    assert_eq!(click(&dom, 149.0, 15.0), Some(LONG.len()));
    dom.clear_focus();
    assert_eq!(scroll_left(&dom), 0.0);
    assert_eq!(click(&dom, 1.0, 15.0), Some(0));
}

#[test]
fn a_field_without_the_focus_does_not_scroll_to_its_caret() {
    let dom = page("<input id=field>");
    type_text(&dom, LONG);
    assert_eq!(scroll_left(&dom), 0.0);
}

#[test]
fn a_textarea_is_as_high_to_scroll_as_its_lines() {
    let dom = page("<textarea id=field style='border:4px solid'>a\nb\nc</textarea>");
    let info = dom.read_scroll_info(query_selector_id(&dom, "#field"));
    let info = info.expect("scroll info");
    assert_eq!((info.client_height, info.scroll_height), (30.0, 60.0));
}
