// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Positioned grids keep their tracks, and centred static positions cap auto sizes.

use crate::DomHandle;

fn rects(html: &str, selector: &str) -> Vec<[f32; 4]> {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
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

fn assert_rect(actual: [f32; 4], expected: [f32; 4]) {
    for (got, want) in actual.iter().zip(expected.iter()) {
        assert!(
            (got - want).abs() < 0.05,
            "got {actual:?}, expected {expected:?}"
        );
    }
}

#[test]
fn positioned_grid_keeps_its_explicit_tracks() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
        .g{display:grid;width:fit-content;grid-template-rows:100px 50%;position:absolute}\
        .a{grid-column:1;grid-row:1}\
        .b{grid-column:1;grid-row:2;height:10px}</style>\
        <div class=g id=g><div id=a class=a></div><div id=b class=b></div></div>";
    let r = rects(html, "#g, #a, #b");
    assert_rect(r[0], [0.0, 0.0, 0.0, 110.0]);
    assert_rect(r[1], [0.0, 0.0, 0.0, 100.0]);
    assert_rect(r[2], [0.0, 100.0, 0.0, 10.0]);
}

#[test]
fn positioned_grid_sizes_rows_from_its_template() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
        .g{display:grid;width:40px;grid-template-rows:100px;position:absolute}</style>\
        <div class=g id=g></div>";
    assert_rect(rects(html, "#g")[0], [0.0, 0.0, 40.0, 100.0]);
}

#[test]
fn positioned_grid_places_an_end_aligned_item_in_its_row() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
        .g{display:grid;width:40px;grid-template-rows:100px;position:absolute}</style>\
        <div class=g id=g><div id=a style='grid-row:1;height:30px;align-self:end'></div></div>";
    let r = rects(html, "#g, #a");
    assert_rect(r[0], [0.0, 0.0, 40.0, 100.0]);
    assert_rect(r[1], [0.0, 70.0, 40.0, 30.0]);
}

#[test]
fn positioned_grid_keeps_a_fixed_column_with_fit_content_width() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
        .g{display:grid;width:fit-content;grid-template-columns:50px;position:absolute}</style>\
        <div class=g id=g><div id=a style='grid-column:1;height:10px;\
        justify-self:start;width:20px'></div></div>";
    let r = rects(html, "#g, #a");
    assert_rect(r[0], [0.0, 0.0, 50.0, 10.0]);
    assert_rect(r[1], [0.0, 0.0, 20.0, 10.0]);
}

#[test]
fn positioned_grid_keeps_a_fixed_column_with_no_items() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
        .g{display:grid;width:fit-content;grid-template-columns:50px;position:absolute}</style>\
        <div class=g id=g></div>";
    assert_rect(rects(html, "#g")[0], [0.0, 0.0, 50.0, 0.0]);
}

#[test]
fn positioned_grid_rejects_subgrid_columns() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
        .g{display:grid;width:fit-content;grid-template-columns:subgrid;position:absolute}</style>\
        <div class=g id=g><div id=a style='width:20px;height:10px'></div></div>";
    let r = rects(html, "#g, #a");
    assert_rect(r[0], [0.0, 0.0, 20.0, 10.0]);
    assert_rect(r[1], [0.0, 0.0, 20.0, 10.0]);
}

const CENTER_PAGE: &str = "<!DOCTYPE html><style>\
    body{margin:0;line-height:18px}\
    #cb{position:relative;width:100px;height:100px;display:flex;flex-direction:column}\
    #cb > div{flex-grow:1}\
    #inner{display:flex;align-items:center}\
    span{display:inline-block;inline-size:50px;block-size:10px}</style>\
    <div id=cb><div id=inner style='margin:10px;width:100px'>\
    <div id=abs style='position:absolute;left:0;width:100px;writing-mode:vertical-rl'>\
    <span id=s1></span><span id=s2></span></div></div>\
    <div id=last style='width:100px'></div></div>";

#[test]
fn centered_static_position_caps_an_auto_inline_size() {
    let r = rects(CENTER_PAGE, "#abs, #s1, #s2");
    assert_rect(r[0], [0.0, 0.0, 100.0, 60.0]);
    assert_rect(r[1], [86.0, 0.0, 10.0, 50.0]);
    assert_rect(r[2], [68.0, 0.0, 10.0, 50.0]);
}

#[test]
fn start_alignment_keeps_its_uncapped_static_size() {
    let html = CENTER_PAGE.replace("align-items:center", "align-items:flex-start");
    let r = rects(&html, "#abs, #s1, #s2");
    assert_rect(r[0], [0.0, 10.0, 100.0, 100.0]);
    assert_rect(r[1], [86.0, 10.0, 10.0, 50.0]);
    assert_rect(r[2], [86.0, 60.0, 10.0, 50.0]);
}

#[test]
fn centered_static_position_keeps_an_explicit_small_size() {
    let html = CENTER_PAGE
        .replace(
            "writing-mode:vertical-rl",
            "height:20px;writing-mode:vertical-rl",
        )
        .replace("<span id=s1></span><span id=s2></span>", "");
    let r = rects(&html, "#abs");
    assert_rect(r[0], [0.0, 20.0, 100.0, 20.0]);
}
