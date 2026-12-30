// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Evicted text in multi-column containers.

use crate::DomHandle;

const SPACER: &str = "<div style=\"height:3000px\"></div>";

fn setup(html: &str, eviction: bool) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    super::form_control_baseline::deliver_ahem(&dom);
    dom.doc_for_test()
        .borrow_mut()
        .layout
        .set_inline_eviction_enabled(eviction);
    dom.resolve_layout();
    dom
}

fn glyph_fragments(dom: &DomHandle) -> Vec<(f32, f32, f32, f32)> {
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let Some(root) = tree.root() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        if !tree.lines_for(fragment).is_empty() {
            let rect = fragment.border_rect;
            out.push((rect.x, rect.y, rect.width, rect.height));
        }
        let mut children: Vec<_> = tree.children(id).collect();
        children.reverse();
        stack.extend(children);
    }
    out
}

fn column_page(inner: &str, spacer: bool) -> String {
    let gap = if spacer { SPACER } else { "" };
    format!(
        "<!DOCTYPE html><html><head><style>body{{margin:0}}p{{margin:0}}</style></head>\
         <body>{gap}<div id=m style=\"columns:2;column-gap:0;width:200px;height:60px;\
         column-fill:auto;font:10px/10px Ahem\">{inner}</div></body></html>"
    )
}

fn lines(count: usize) -> String {
    let words = vec!["XXXXXXXXXX"; count].join(" ");
    format!("<p id=p>{words}</p>")
}

fn scroll_to_bottom_and_resolve(dom: &DomHandle) {
    dom.set_page_scroll(0.0, 3000.0);
    dom.render_scene(0, 3000, 0, 0, false, true);
}

#[test]
fn a_cut_evicted_paragraph_reshapes_like_a_fresh_document() {
    let html = column_page(&lines(10), true);
    let dom = setup(&html, true);
    scroll_to_bottom_and_resolve(&dom);

    let fresh_html = column_page(&lines(10), true);
    let fresh = setup(&fresh_html, false);
    fresh.set_page_scroll(0.0, 3000.0);
    fresh.resolve_layout();

    assert_eq!(
        glyph_fragments(&dom),
        glyph_fragments(&fresh),
        "cut evicted paragraph fragments differ from a fresh document"
    );
}

fn fragment_rects(dom: &DomHandle) -> Vec<(Option<u32>, (f32, f32, f32, f32))> {
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let Some(root) = tree.root() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        let rect = fragment.border_rect;
        out.push((
            fragment.node_id.map(|node| node.raw()),
            (rect.x, rect.y, rect.width, rect.height),
        ));
        let mut children: Vec<_> = tree.children(id).collect();
        children.reverse();
        stack.extend(children);
    }
    out
}

#[test]
fn an_uncut_evicted_paragraph_reshapes_at_the_column_width() {
    let inner = format!("{} {}", lines(3), lines(3));
    let html = column_page(&inner, true);
    let dom = setup(&html, true);
    scroll_to_bottom_and_resolve(&dom);

    let fresh = setup(&html, false);
    fresh.set_page_scroll(0.0, 3000.0);
    fresh.resolve_layout();

    assert_eq!(
        glyph_fragments(&dom),
        glyph_fragments(&fresh),
        "uncut evicted paragraph fragments differ from a fresh document"
    );
}

fn near_top_page(first: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><style>body{{margin:0}}p{{margin:0}}</style></head>\
         <body><div id=m style=\"columns:2;column-gap:0;width:200px;height:60px;\
         column-fill:auto;font:10px/10px Ahem\">\
         <p id=p1 style=\"color:red\">{first}</p><p id=p2>{}</p><p id=p3>{}</p></div></body></html>",
        "XXXXXXXXXX ".repeat(5) + "XXXXXXXXXX",
        "YYYYYYYYYY YYYYYYYYYY",
    )
}

fn inline_page(spacer: bool) -> String {
    let gap = if spacer { SPACER } else { "" };
    let words = vec!["XXXXXXXXXX"; 6].join(" ");
    format!(
        "<!DOCTYPE html><html><head><style>body{{margin:0}}p{{margin:0}}</style></head>\
         <body>{gap}<p id=p style=\"width:200px;font:10px/10px Ahem\">\
         <span id=s style=\"border:1px solid\">{words}</span></p></body></html>"
    )
}

#[test]
fn an_evicted_split_inline_reports_its_shaped_rect() {
    let dom = setup(&inline_page(true), true);
    let evicted = dom.query_selector("#s").expect("selector parses") as u32;
    let actual = dom.test_bounding_rect(evicted);

    let shaped_dom = setup(&inline_page(false), true);
    let shaped = shaped_dom.query_selector("#s").expect("selector parses") as u32;
    let expected = shaped_dom.test_bounding_rect(shaped);

    assert_eq!(
        actual,
        (expected.0, expected.1 + 3000.0, expected.2, expected.3),
        "evicted split inline rect differs from a shaped document"
    );
}

#[test]
fn editing_a_paragraph_keeps_every_slice_of_a_cut_sibling() {
    let html = near_top_page("AAAAAAAAAA BBBBBBBBBB");
    let dom = setup(&html, true);
    let first = dom.query_selector("#p1").expect("selector parses") as u32;
    let text = dom.child_ids(first)[0];
    assert!(dom.set_node_text(text, "CCCCCCCCCC DDDDDDDDDD"));
    dom.resolve_layout();

    let fresh_html = near_top_page("CCCCCCCCCC DDDDDDDDDD");
    let fresh = setup(&fresh_html, true);

    assert_eq!(
        fragment_rects(&dom),
        fragment_rects(&fresh),
        "edited multicol fragments differ from a fresh document"
    );
}
