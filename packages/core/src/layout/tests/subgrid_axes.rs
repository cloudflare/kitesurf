// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Subgrids whose axes are orthogonal to the parent or run in reverse.

use crate::DomHandle;

fn document(html: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0'>{html}"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rects(html: &str, selector: &str) -> Vec<[f32; 4]> {
    let dom = document(html);
    let ids = dom.query_selector_all(selector).expect("valid selector");
    ids.iter()
        .map(|id| {
            let node = dom.resolve_node_id(*id as u32).expect("live element");
            let doc = dom.doc_for_test();
            let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.y, rect.width, rect.height]
        })
        .collect()
}

fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.05,
        "expected {expected}, got {actual}"
    );
}

fn assert_rect(actual: [f32; 4], expected: [f32; 4]) {
    for (got, want) in actual.iter().zip(expected) {
        assert_close(*got, want);
    }
}

#[test]
fn vertical_subgrid_rtl_maps_columns_to_parent_rows_in_reverse() {
    let style = "\
        <style>\
        body{margin:0}\
        .g{display:inline-grid;grid-template-rows:100px 200px;grid-template-columns:100px}\
        .s{display:grid;grid-template-columns:subgrid;grid-row:1/span 2;grid-column:1;\
        background:#ddd}\
        .v{writing-mode:vertical-lr}\
        .i{writing-mode:vertical-lr;background:#ccc;width:10px;height:100%}\
        </style>";
    let rtl = format!(
        "{style}<div class='g'><div class='s v' style='direction:rtl'>\
        <div class='i' id='c1' style='grid-column:1'></div>\
        <div class='i' id='c2' style='grid-column:2'></div></div></div>"
    );
    let r = rects(&rtl, "#c1, #c2");
    assert_rect(r[0], [0.0, 100.0, 10.0, 200.0]);
    assert_rect(r[1], [0.0, 0.0, 10.0, 100.0]);
    let ltr = format!(
        "{style}<div class='g'><div class='s v'>\
        <div class='i' id='c5' style='grid-column:1'></div>\
        <div class='i' id='c6' style='grid-column:2'></div></div></div>"
    );
    let r = rects(&ltr, "#c5, #c6");
    assert_rect(r[0], [0.0, 0.0, 10.0, 100.0]);
    assert_rect(r[1], [0.0, 100.0, 10.0, 200.0]);
}

#[test]
fn orthogonal_row_subgrid_inherits_the_parent_columns_it_spans() {
    let style = "\
        <style>\
        html,body{margin:0;line-height:0}\
        .grid{display:inline-grid;grid-auto-columns:15px;border:1px solid}\
        .subgrid{display:grid;grid-template-columns:subgrid;grid-column:3/span 4;\
        background:#ddd}\
        .grid>.subgrid>.subgrid{writing-mode:vertical-lr;grid-template-rows:subgrid;\
        grid-template-columns:initial;grid-column:1/span 4;grid-auto-columns:8px;\
        grid-auto-flow:column}\
        .grid>.subgrid>.subgrid>*{writing-mode:horizontal-tb}\
        </style>";
    let four = format!(
        "{style}<div class='grid' id='g1'><div class='subgrid' id='s1'>\
        <div class='subgrid' id='t1'>\
        <div id='a1' style='grid-row:1'></div><div id='a2' style='grid-row:2'></div>\
        <div id='a3' style='grid-row:3'></div><div id='a4' style='grid-row:4'></div>\
        </div></div></div>"
    );
    let r = rects(&four, "#g1, #s1, #t1");
    assert_rect(r[0], [0.0, 0.0, 92.0, 10.0]);
    assert_rect(r[1], [31.0, 1.0, 60.0, 8.0]);
    assert_rect(r[2], [31.0, 1.0, 60.0, 8.0]);
    let five = format!(
        "{style}<div class='grid' id='g2'><div class='subgrid' id='s2'>\
        <div class='subgrid' id='t2'>\
        <div></div><div></div><div></div><div></div><div></div>\
        </div></div></div>"
    );
    let r = rects(&five, "#g2, #s2, #t2");
    assert_rect(r[0], [0.0, 0.0, 92.0, 18.0]);
    assert_rect(r[1], [31.0, 1.0, 60.0, 16.0]);
    assert_rect(r[2], [31.0, 1.0, 60.0, 16.0]);
}

#[test]
fn orthogonal_item_inline_size_uses_resolved_row_tracks() {
    let base = "\
        <style>\
        body{margin:0}\
        .grid{display:inline-grid;width:min-content;background:#eee}\
        .sg{display:grid;grid-template-columns:subgrid;background:#ddd}\
        .v{writing-mode:vertical-lr;line-height:0}\
        .v i{display:inline-block;width:25px;height:25px;vertical-align:top}\
        </style>";
    let items = "<i></i><i></i><i></i><i></i>";
    let g1 = format!(
        "{base}<div class='grid' id='g1'><div class='sg' id='s1' \
        style='height:100px;grid-template-rows:repeat(4,1fr)'>\
        <div class='v' id='c1'>{items}</div></div></div>"
    );
    let r = rects(&g1, "#g1, #s1, #c1");
    assert_rect(r[0], [0.0, 0.0, 100.0, 100.0]);
    assert_rect(r[1], [0.0, 0.0, 100.0, 100.0]);
    assert_rect(r[2], [0.0, 0.0, 100.0, 25.0]);
    let g2 = format!(
        "{base}<div class='grid' id='g2'><div class='sg' id='s2' \
        style='height:100px;grid-template-rows:repeat(4,100px)'>\
        <div class='v' id='c2'>{items}</div></div></div>"
    );
    let r = rects(&g2, "#g2, #s2, #c2");
    assert_rect(r[0], [0.0, 0.0, 25.0, 100.0]);
    assert_rect(r[1], [0.0, 0.0, 25.0, 100.0]);
    assert_rect(r[2], [0.0, 0.0, 25.0, 100.0]);
    let g3 = format!(
        "{base}<div class='grid' id='g3'><div class='sg' id='s3' \
        style='grid-template-rows:repeat(4,1fr)'>\
        <div class='v' id='c3'>{items}</div></div></div>"
    );
    let r = rects(&g3, "#g3, #s3, #c3");
    assert_rect(r[0], [0.0, 0.0, 25.0, 400.0]);
    assert_rect(r[1], [0.0, 0.0, 25.0, 400.0]);
    assert_rect(r[2], [0.0, 0.0, 25.0, 100.0]);
    let g4 = format!(
        "{base}<div class='grid' id='g4'><div class='sg' id='s4' \
        style='grid-template-rows:subgrid'>\
        <div class='v' id='c4'>{items}</div></div></div>"
    );
    let r = rects(&g4, "#g4, #s4, #c4");
    assert_rect(r[0], [0.0, 0.0, 25.0, 100.0]);
    assert_rect(r[1], [0.0, 0.0, 25.0, 100.0]);
    assert_rect(r[2], [0.0, 0.0, 25.0, 100.0]);
}
