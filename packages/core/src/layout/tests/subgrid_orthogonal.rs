// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Subgrids whose writing mode is orthogonal to their parent.

use crate::DomHandle;

fn document(html: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0;font:10px/1 monospace'>{html}"),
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
fn orthogonal_subgrid_stretches_its_subgridded_axis() {
    let html = "\
        <style>\
        body{margin:0;font:16px serif!important}\
        .grid{display:inline-grid;grid-template-columns:100px;grid-template-rows:100px}\
        .subgrid{display:grid;background:#bbb}\
        .vrl{writing-mode:vertical-rl}\
        </style>\
        <div class='grid' id='g1'><div class='subgrid vrl' id='a' \
        style='grid-template-rows:subgrid;width:50px'></div></div>\n\
        <div class='grid' id='g2'><div class='subgrid' id='b' \
        style='grid-template-rows:subgrid;height:50px'></div></div>\n\
        <div class='grid' id='g3'><div class='subgrid vrl' id='c' \
        style='grid-template-columns:subgrid;height:50px'></div></div>\n\
        <div class='grid' id='g4'><div class='subgrid' id='d' \
        style='grid-template-columns:subgrid;width:50px'></div></div>";
    let r = rects(html, "#a, #b, #c, #d");
    assert_rect(r[0], [0.0, 0.0, 100.0, 100.0]);
    assert_rect(r[1], [104.16, 0.0, 100.0, 100.0]);
    assert_rect(r[2], [208.31, 0.0, 100.0, 100.0]);
    assert_rect(r[3], [312.48, 0.0, 100.0, 100.0]);
}

#[test]
fn orthogonal_subgrid_ignores_own_size_alignment_and_limits() {
    let html = "\
        <style>\
        body{margin:0!important}\
        .grid{display:inline-grid;grid-template-columns:100px;grid-template-rows:100px;margin:2px}\
        .sg{display:grid;background:#bbb}\
        .vrl{writing-mode:vertical-rl}\
        </style>\
        <div class='grid'><div class='sg vrl' id='a' \
        style='grid-template-rows:subgrid;width:50px;justify-self:start'></div></div>\n\
        <div class='grid'><div class='sg vrl' id='b' \
        style='grid-template-rows:subgrid;width:50px;justify-self:end'></div></div>\n\
        <div class='grid'><div class='sg vrl' id='c' \
        style='grid-template-rows:subgrid;width:50px;margin:10px'></div></div>\n\
        <div class='grid'><div class='sg vrl' id='d' \
        style='grid-template-rows:subgrid;width:50px;max-width:20px'></div></div>\n\
        <div class='grid'><div class='sg vrl' id='e' \
        style='grid-template-rows:subgrid;width:50px;min-width:150px'></div></div>\n\
        <div class='grid'><div class='sg vrl' id='f' \
        style='grid-template-rows:subgrid;width:50px;margin:0 auto'></div></div>\n\
        <div class='grid'><div class='sg vrl' id='g' \
        style='grid-template-rows:subgrid;height:50px'></div></div>";
    let r = rects(html, "#a, #b, #c, #d, #e, #f, #g");
    let size = |i: usize| [r[i][2], r[i][3]];
    assert_close(size(0)[0], 100.0);
    assert_close(size(0)[1], 100.0);
    assert_close(size(1)[0], 100.0);
    assert_close(size(1)[1], 100.0);
    assert_close(size(2)[0], 80.0);
    assert_close(size(2)[1], 80.0);
    assert_close(size(3)[0], 100.0);
    assert_close(size(3)[1], 100.0);
    assert_close(size(4)[0], 100.0);
    assert_close(size(4)[1], 100.0);
    assert_close(size(5)[0], 100.0);
    assert_close(size(5)[1], 100.0);
    assert_close(size(6)[0], 100.0);
    assert_close(size(6)[1], 50.0);
}

#[test]
fn vertical_subgrid_item_block_feeds_outer_columns() {
    let html = "\
        <style>\
        body{margin:0;font:20px/1 monospace!important}\
        .grid{display:inline-grid;padding:5px;background:#eee}\
        .grid>.grid{grid-template:subgrid/subgrid;background:#ccc}\
        .h{writing-mode:horizontal-tb}\
        .v{writing-mode:vertical-rl}\
        .v i,.h i{display:inline-block;width:20px;height:20px}\
        </style>\
        <div class='grid h' id='g4'><div class='grid v' id='s4'>\
        <div class='v' id='c4'><i></i><i></i><i></i><i></i></div></div></div>";
    let r = rects(html, "#g4, #s4, #c4");
    assert_rect(r[0], [0.0, 0.0, 40.0, 100.0]);
    assert_rect(r[1], [5.0, 5.0, 30.0, 90.0]);
    assert_rect(r[2], [10.0, 10.0, 20.0, 80.0]);
}

#[test]
fn vertical_subgrid_item_block_uses_its_widest_line() {
    let html = "\
        <style>\
        body{margin:0;font:20px/1 monospace!important}\
        .grid{display:inline-grid;padding:5px;background:#eee}\
        .grid>.grid{grid-template:subgrid/subgrid;background:#ccc}\
        .h{writing-mode:horizontal-tb}\
        .v{writing-mode:vertical-rl}\
        .v i,.h i{display:inline-block;width:20px;height:20px}\
        </style>\
        <div class='grid h' id='g2'><div class='grid v' id='s2'>\
        <div class='v' id='c2'><i style='width:30px;height:30px'></i><i></i></div></div></div>";
    let r = rects(html, "#g2, #s2, #c2");
    assert_rect(r[0], [0.0, 0.0, 50.0, 70.0]);
    assert_rect(r[1], [5.0, 5.0, 40.0, 60.0]);
    assert_rect(r[2], [10.0, 10.0, 30.0, 50.0]);
}

#[test]
fn explicit_size_and_non_subgrid_vertical_child_keep_their_size() {
    let explicit = "\
        <style>\
        body{margin:0;font:20px/1 monospace!important}\
        .grid{display:inline-grid;padding:5px;background:#eee}\
        .grid>.grid{grid-template:subgrid/subgrid;background:#ccc}\
        .h{writing-mode:horizontal-tb}\
        .v{writing-mode:vertical-rl}\
        .v i,.h i{display:inline-block;width:20px;height:20px}\
        </style>\
        <div class='grid h' id='g1'><div class='grid v' id='s1'>\
        <div class='v' id='c1' style='width:10px'><i></i><i></i><i></i><i></i></div></div></div>";
    let r = rects(explicit, "#g1, #s1, #c1");
    assert_rect(r[0], [0.0, 0.0, 30.0, 100.0]);
    assert_rect(r[1], [5.0, 5.0, 20.0, 90.0]);
    assert_rect(r[2], [10.0, 10.0, 10.0, 80.0]);
    let plain = "\
        <style>\
        body{margin:0;font:20px/1 monospace!important}\
        .grid{display:inline-grid;padding:5px;background:#eee}\
        .h{writing-mode:horizontal-tb}\
        .v{writing-mode:vertical-rl}\
        .v i,.h i{display:inline-block;width:20px;height:20px}\
        </style>\
        <div class='grid h' id='g3'><div class='v' id='c3'>\
        <i></i><i></i><i></i><i></i></div></div>";
    let r = rects(plain, "#g3, #c3");
    assert_rect(r[0], [0.0, 0.0, 30.0, 90.0]);
    assert_rect(r[1], [5.0, 5.0, 20.0, 80.0]);
}

#[test]
fn rows_subgrid_item_block_feeds_outer_columns_only_when_orthogonal() {
    let style = "\
        <style>\
        body{margin:0;font:12px/1 monospace!important}\
        .grid{display:inline-grid;border:1px solid}\
        .subgrid{display:grid;grid:subgrid/auto;background:#ddd}\
        .vr{writing-mode:vertical-rl}\
        .hr{writing-mode:horizontal-tb}\
        </style>";
    let plain = format!(
        "{style}<div class='grid' id='g3'><div class='subgrid hr' id='s3'><div id='c3'>\
        <i style='display:inline-block;width:20px;height:20px'></i></div></div></div>"
    );
    let r = rects(&plain, "#g3, #s3");
    assert_rect(r[0], [0.0, 0.0, 22.0, 24.0]);
    assert_rect(r[1], [1.0, 1.0, 20.0, 22.0]);
    let vertical = format!(
        "{style}<div class='grid' id='g4'><div class='subgrid vr' id='s4'><div id='c4'>\
        <i style='display:inline-block;width:20px;height:20px'></i></div></div></div>"
    );
    let r = rects(&vertical, "#g4, #s4");
    assert_rect(r[0], [0.0, 0.0, 22.0, 22.0]);
    assert_rect(r[1], [1.0, 1.0, 20.0, 20.0]);
}
