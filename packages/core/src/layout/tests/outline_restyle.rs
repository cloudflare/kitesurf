// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Paint-only outline restyles keep boxes, shaped text and rects, and layout changes still lay
//! out.

use crate::test_support::query_selector_id;
use crate::wave_doc::LAYOUT_PASSES;
use crate::DomHandle;

const PAGE: &str = "<!doctype html><style>body{margin:0;font:16px/20px monospace}\
    #edge{font-weight:400;border:2px solid}ul{margin:0}</style>\
    <div id=top><a id=link href=x>word <b id=edge>bold</b> more</a>\
    <ul><li id=item>item</li></ul>\
    <span id=split><b style=\"border:2px solid\">x</b>\
    <div id=block style=\"height:20px\">block</div>after</span></div><div id=sib>sib</div>";
const IDS: [&str; 7] = ["top", "link", "edge", "item", "split", "block", "sib"];

fn laid_out(rule: &str) -> DomHandle {
    let html = PAGE.replace("</style>", &format!("{rule}</style>"));
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(480, 320);
    dom.resolve_layout();
    dom
}

fn scene(dom: &DomHandle) -> Vec<u8> {
    dom.render_scene(0, 0, 0, 0, false, true)
}

fn rects(dom: &DomHandle) -> Vec<Vec<(f32, f32, f32, f32)>> {
    IDS.iter()
        .map(|id| dom.test_client_rects(query_selector_id(dom, &format!("#{id}"))))
        .collect()
}

fn add_rule(dom: &DomHandle, rule: &str) -> u32 {
    let style = dom.create_element("style");
    assert!(dom.set_node_text(style, rule));
    let body = query_selector_id(dom, "body");
    assert!(dom.append_child_node(body, style));
    dom.resolve_layout();
    style
}

#[test]
fn an_outline_restyle_keeps_boxes_text_and_rects() {
    // The two spans here join a bordered child, so their rect follows the outline.
    let outline = "body *:not(#link):not(#split) { outline: 2px solid rgb(10,20,30) }";
    let live = laid_out("");
    let fresh = laid_out(outline);
    let plain_scene = scene(&live);
    let plain_rects = rects(&live);
    let before = live.doc_for_test().borrow().layout.fragments().text_bytes();
    let passes = LAYOUT_PASSES.get();
    let style = add_rule(&live, outline);
    assert_eq!(
        LAYOUT_PASSES.get(),
        passes,
        "adding an outline runs no layout"
    );
    let text = live.doc_for_test().borrow().layout.fragments().text_bytes();
    assert_eq!(text, before, "adding an outline shapes no text");
    assert_eq!(
        scene(&live),
        scene(&fresh),
        "the scene matches a fresh page"
    );
    assert_eq!(rects(&live), rects(&fresh), "rects match a fresh page");
    assert!(live.remove_node(style));
    live.resolve_layout();
    assert_eq!(
        LAYOUT_PASSES.get(),
        passes,
        "removing an outline runs no layout"
    );
    assert_eq!(scene(&live), plain_scene, "the scene returns to plain");
    assert_eq!(rects(&live), plain_rects, "rects return to plain");
}

fn span_page(outline: bool) -> DomHandle {
    let css = if outline { "#s{outline:1px solid}" } else { "" };
    let html = format!(
        "<!doctype html><style>body{{margin:0;font:16px/20px monospace}}{css}</style>\
         <div><span id=s>abc<b style=\"border:5px solid\">x</b>def</span></div>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(480, 320);
    dom.resolve_layout();
    dom
}

fn span_rect(dom: &DomHandle) -> Vec<(f32, f32, f32, f32)> {
    dom.test_client_rects(query_selector_id(dom, "#s"))
}

#[test]
fn toggling_an_outline_on_a_span_that_joins_its_children_updates_its_rect() {
    let live = span_page(false);
    let s = query_selector_id(&live, "#s");
    let plain = live.test_client_rects(s);
    let style = add_rule(&live, "#s{outline:1px solid}");
    let outlined = live.test_client_rects(s);
    assert_ne!(outlined, plain, "the outline gives the span its own rect");
    assert_eq!(
        outlined,
        span_rect(&span_page(true)),
        "adding an outline matches a fresh page"
    );
    assert!(live.remove_node(style));
    live.resolve_layout();
    assert_eq!(
        live.test_client_rects(s),
        span_rect(&span_page(false)),
        "removing an outline returns the plain rect"
    );
}

#[test]
fn a_moved_ancestor_keeps_the_boxes_that_did_not_change() {
    let live = laid_out("");
    let top = query_selector_id(&live, "#top");
    let passes = LAYOUT_PASSES.get();
    assert!(live.set_attribute(top, "style", "margin-left:10px"));
    live.resolve_layout();
    assert!(LAYOUT_PASSES.get() > passes, "a margin lays out");
    let doc = live.doc_for_test().borrow();
    assert!(
        doc.layout.last_cache_hits() > 0,
        "unchanged boxes are kept: {} hits",
        doc.layout.last_cache_hits()
    );
}

#[test]
fn layout_properties_still_lay_out_and_match_a_fresh_page() {
    for rule in [
        "body * { border: 1px solid }",
        "body * { padding: 1px }",
        "body * { font-size: 20px }",
        "body * { list-style-type: square }",
        "#split::first-letter { font-size: 30px }",
    ] {
        let live = laid_out("");
        let fresh = laid_out(rule);
        let passes = LAYOUT_PASSES.get();
        add_rule(&live, rule);
        assert!(LAYOUT_PASSES.get() > passes, "{rule} must lay out");
        assert_eq!(scene(&live), scene(&fresh), "{rule} scene");
        assert_eq!(rects(&live), rects(&fresh), "{rule} rects");
    }
}
