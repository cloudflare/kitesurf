// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The caret of a text field through the calls that the page script makes for a click, for typing
//! and for a blur.

use wave_layout::geometry::PhysicalPoint;

use crate::layout::client_rects::range_rects;
use crate::layout::hit_test::form_control_caret;
use crate::test_support::query_selector_id;
use crate::wave_doc::LAYOUT_PASSES;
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
    assert!(dom.set_focus(field));
    dom.resolve_layout();
    assert_eq!(scroll_left(&dom), 0.0, "a press must find the letters");
    assert_eq!(click(&dom, 1.0, 15.0), Some(0));
    dom.reveal_caret(field);
    dom.resolve_layout();
    assert_eq!(scroll_left(&dom), end, "the focus shows the caret again");
}

#[test]
fn a_backward_selection_shows_its_start() {
    let dom = page("<input id=field>");
    let field = query_selector_id(&dom, "#field");
    assert!(dom.set_focus(field));
    type_text(&dom, LONG);
    assert!(dom.set_input_selection(field, LONG.len() as u32, 0));
    dom.reveal_caret(field);
    dom.resolve_layout();
    assert_eq!(scroll_left(&dom), 0.0);
}

#[test]
fn an_untouched_field_keeps_the_line_of_a_click() {
    let dom = page(
        "<textarea id=field style='width:100px;height:60px;white-space:pre-wrap'>\
         Will \u{e9}\u{e9}\u{e9} mmm</textarea>",
    );
    let field = query_selector_id(&dom, "#field");
    let clicked = dom.field_range_at(field, 97.0, 15.0, "character");
    assert_eq!(clicked, Some(vec![9, 9]));
    let home = || dom.moved_field_caret(field, "lineboundary", "backward", false);
    assert!(dom.set_input_selection(field, 9, 9));
    assert_eq!(home(), Some(0), "the click was on the first line");
    assert!(dom.set_input_selection(field, 2, 2));
    assert!(dom.set_input_selection(field, 9, 9));
    assert_eq!(home(), Some(9), "a script puts it on the second");
    assert_eq!(dom.field_range_at(field, 0.0, 0.0, "sentence"), None);
}

#[test]
fn a_drag_goes_on_outside_the_field() {
    let dom = page("<input id=field value=Will><p id=ref>Will</p>");
    let field = query_selector_id(&dom, "#field");
    let range = |x: f32, y: f32| dom.field_range_at(field, x, y, "character");
    assert_eq!(range(700.0, 500.0), Some(vec![4, 4]));
    assert_eq!(range(-50.0, 500.0), Some(vec![0, 0]));
    let paragraph = query_selector_id(&dom, "#ref");
    assert_eq!(dom.field_range_at(paragraph, 5.0, 50.0, "character"), None);
}

#[test]
fn a_field_that_scrolls_back_does_not_hide_the_damage_of_the_new_focus() {
    let dom = page("<style>input:focus{background:red}</style><input id=field><input id=next>");
    let fields = ["#field", "#next"].map(|id| query_selector_id(&dom, id));
    assert!(dom.set_focus(fields[0]));
    type_text(&dom, LONG);
    dom.take_damage_summary();
    assert!(dom.set_focus(fields[1]));
    dom.resolve_layout();
    let summary: serde_json::Value =
        serde_json::from_str(&dom.take_damage_summary()).expect("damage summary");
    let ids = ["layout", "paint"].map(|kind| summary[kind].as_array().expect("ids"));
    let is_painted = |id: &u32| ids.iter().any(|ids| ids.contains(&(*id).into()));
    assert!(fields.iter().all(is_painted), "{summary}");
}

#[test]
fn a_letter_lays_out_and_repaints_the_field_only() {
    let rows = "<p>row</p>".repeat(500);
    let dom = page(&format!("<textarea id=field>Will</textarea>{rows}"));
    let field = query_selector_id(&dom, "#field");
    assert!(dom.set_focus(field));
    dom.resolve_layout();
    dom.take_damage_summary();
    let passes = LAYOUT_PASSES.get();
    for text in ["Willi", "Willi\nm\nm"] {
        type_text(&dom, text);
        assert!(dom.set_attribute(field, "placeholder", text));
        dom.resolve_layout();
        let summary: serde_json::Value =
            serde_json::from_str(&dom.take_damage_summary()).expect("damage summary");
        assert_eq!(summary["paint"], serde_json::json!([field]), "{summary}");
        let area = summary["area"].as_array().expect("an area");
        let bottom = [1, 3].map(|index| area[index].as_f64().expect("a number"));
        assert!(bottom[0] + bottom[1] <= 40.0, "the field is 30px high");
    }
    assert_eq!(LAYOUT_PASSES.get(), passes);
    let info = dom.read_scroll_info(field).expect("scroll info");
    // `scroll_height` is what goes past the box.
    assert_eq!(info.client_height + info.scroll_height, 90.0);
}

#[test]
fn the_attributes_of_a_live_field_still_count() {
    let dom = page("<input id=field type=password value=ab><p id=ref>**</p>");
    let field = query_selector_id(&dom, "#field");
    let end = || click(&dom, 149.0, 15.0);
    assert!(dom.set_input_selection(field, 0, 0));
    assert!(dom.set_attribute(field, "value", "abcd"));
    dom.resolve_layout();
    assert_eq!(end(), Some(4), "nobody has edited it");
    let shown = || {
        let node = dom.resolve_node_id(field).expect("node");
        let doc = dom.doc_for_test().borrow();
        let (_, text) = doc.layout.fragments().field_of(node).expect("a field");
        text.caret_rect(4.into()).x
    };
    let hidden = shown();
    assert!(dom.set_attribute(field, "type", "text"));
    dom.resolve_layout();
    assert!(shown() != hidden, "the letters are wider than the marks");
    assert!(dom.set_input_text(field, "abcdef"));
    assert!(dom.set_attribute(field, "value", "x"));
    dom.resolve_layout();
    assert_eq!(end(), Some(6), "an edited value stays");
}

#[test]
fn the_content_of_a_textarea_is_its_value_until_an_edit() {
    let dom = page("<textarea id=field>ab</textarea>");
    let field = query_selector_id(&dom, "#field");
    let end = || click(&dom, 149.0, 15.0);
    let set_content = |text: &str| {
        for child in dom.child_ids(field) {
            assert!(dom.drop_node(child));
        }
        let child = dom.create_text_node(text);
        assert!(dom.append_child_node(field, child));
        dom.resolve_layout();
    };
    let passes = LAYOUT_PASSES.get();
    set_content("abcd");
    assert_eq!(end(), Some(4));
    assert!(dom.set_input_text(field, "abcdef"));
    set_content("x");
    assert_eq!(end(), Some(6));
    assert_eq!(LAYOUT_PASSES.get(), passes, "it has no boxes");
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
