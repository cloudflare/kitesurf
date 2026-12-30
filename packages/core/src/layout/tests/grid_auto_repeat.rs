// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Repetition counts, intrinsic grid width and subgrid names after auto-fit collapse.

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

fn items(html: &str) -> Vec<[f32; 4]> {
    rects(html, "b")
}

fn grid_page(style: &str, children: &str) -> String {
    format!(
        "<div id=g style=\"display:grid;justify-content:start;align-content:start;{style}\">{children}</div>"
    )
}

#[test]
fn count_uses_the_definite_size_then_the_maximum_then_the_minimum() {
    let child = "<b style='width:10px;height:10px'></b>";
    let height = |style: &str| rects(&grid_page(style, child), "#g")[0][3];
    assert_eq!(
        height("grid-template-rows:repeat(auto-fill,20px);max-height:70px"),
        60.0
    );
    assert_eq!(
        height("grid-template-rows:repeat(auto-fill,20px);min-height:70px"),
        80.0
    );
    assert_eq!(
        height("grid-template-rows:repeat(auto-fill,20px);max-height:70px;min-height:30px"),
        60.0
    );
    assert_eq!(
        height("grid-template-rows:repeat(auto-fill,20px);max-height:70px;row-gap:10px"),
        50.0
    );
    assert_eq!(
        height("grid-template-rows:repeat(auto-fill,20px);min-height:70px;row-gap:10px"),
        80.0
    );
}

#[test]
fn columns_of_a_float_use_the_same_rule() {
    let child = "<b style='width:10px;height:10px'></b>";
    let width = |style: &str| rects(&grid_page(&format!("float:left;{style}"), child), "#g")[0][2];
    assert_eq!(width("grid-template-columns:repeat(auto-fill,20px)"), 20.0);
    assert_eq!(
        width("grid-template-columns:repeat(auto-fill,20px);max-width:50px"),
        40.0
    );
    assert_eq!(
        width("grid-template-columns:repeat(auto-fill,20px);min-width:50px"),
        60.0
    );
    assert_eq!(
        width("grid-template-columns:repeat(auto-fill,20px);min-width:50px;max-width:70px"),
        60.0
    );
    let html = grid_page(
        "float:left;grid-template-columns:repeat(auto-fill,20px);width:70px",
        "<b style='width:10px;height:10px'></b>\
         <b style='width:10px;height:10px;grid-column:3;justify-self:start'></b>",
    );
    assert_eq!(rects(&html, "#g")[0][2], 70.0);
    assert_eq!(items(&html)[1][0], 40.0);
}

#[test]
fn percentages_in_the_repeat_use_the_limiting_size() {
    let child = "<b style='grid-row:1;width:10px;height:10px'></b>";
    let html = grid_page(
        "float:left;grid-template-columns:repeat(auto-fill,25%);max-width:100px",
        &format!("{child}{child}{child}{child}"),
    );
    let boxes = rects(&html, "b");
    assert_eq!(boxes[3][1], boxes[0][1]);
}

#[test]
fn a_measured_grid_reports_its_own_width() {
    let html = "<style>\
        .g{display:grid;grid-template-columns:50px 50px;grid-template-rows:100px 100px;\
        padding:30px;height:300px}\
        </style>\
        <div style='float:left;clear:both'>\
        <div id=g1 class=g style='width:60px;box-sizing:border-box'></div></div>\
        <div style='float:left;clear:both'>\
        <div id=g2 class=g style='width:200px;box-sizing:border-box;height:150px'></div></div>\
        <div style='float:left;clear:both'>\
        <div id=g3 class=g style='width:60px'></div></div>\
        <div style='float:left;clear:both'>\
        <div id=g4 class=g style='min-width:300px'></div></div>\
        <div style='float:left;clear:both'>\
        <div id=g5 class=g style='max-width:100px'></div></div>";
    let widths: Vec<f32> = rects(html, ".g").iter().map(|rect| rect[2]).collect();
    assert_eq!(widths, vec![60.0, 200.0, 120.0, 360.0, 160.0]);
}

#[test]
fn subgrid_names_follow_collapsed_tracks() {
    let html = "<style>\
        .g{display:inline-grid;width:50px;border:1px solid;vertical-align:top}\
        .s{display:grid;grid-template-columns:subgrid;grid-auto-rows:8px}\
        .s>div{height:8px}\
        </style>\
        <div id=p1 class=g style='grid-template-columns:[x] 1px [x] repeat(auto-fit,[y] 10px) [z] 1px [z] 1px [z]'>\
        <div id=s1 class=s style='grid-column:3/span 4'>\
        <div id=a1 style='grid-column:y -1'></div>\
        <div id=a2 style='grid-column:y -2'></div>\
        <div id=a3 style='grid-column:y 1'></div></div></div>\
        <div id=p2 class=g style='grid-template-columns:[x] 1px [x] repeat(auto-fit,[y] 10px) [z] 1px [z] 1px [z]'>\
        <div id=s2 class=s style='grid-column:2/span 4'>\
        <div id=b1 style='grid-column:y -1'></div>\
        <div id=b2 style='grid-column:y -2'></div>\
        <div id=b3 style='grid-column:y 1'></div></div></div>\
        <div id=p3 class=g style='grid-template-columns:repeat(auto-fit,[y] 10px) [z] 1px [z] 1px [z]'>\
        <div id=s3 class=s style='grid-column:2/span 3'>\
        <div id=c1 style='grid-column:y -1'></div>\
        <div id=c2 style='grid-column:y -2'></div>\
        <div id=c3 style='grid-column:y -3'></div>\
        <div id=c4 style='grid-column:y -4'></div></div></div>";
    let x = |selector: &str| rects(html, selector)[0][0];
    assert_eq!(x("#a1") - x("#s1"), 20.0);
    assert_eq!(x("#a2") - x("#s1"), 10.0);
    assert_eq!(x("#a3") - x("#s1"), 0.0);
    assert_eq!(x("#b1") - x("#s2"), 30.0);
    assert_eq!(x("#c1") - x("#s3"), 20.0);
    assert_eq!(x("#c2") - x("#s3"), 10.0);
    assert_eq!(x("#c3") - x("#s3"), 0.0);
    assert_eq!(x("#c4") - x("#s3"), 0.0);
}
