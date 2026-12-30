// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Block layout rules: float placement, alignment, orthogonal blocks, and margin collapse.

use crate::DomHandle;

/// Rects of the elements matching `selector` as `[x, y, width, height]`, relative to the page.
fn rects(html: &str, selector: &str) -> Vec<[f32; 4]> {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0'>{html}"),
        "https://test.example/",
    );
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

/// Rects of the `<i>` elements as `[x, y, width, height]`, relative to the page.
fn items(html: &str) -> Vec<[f32; 4]> {
    rects(html, "i")
}

#[allow(dead_code)]
fn grid(style: &str, children: &[&str]) -> Vec<[f32; 4]> {
    let children: String = children
        .iter()
        .map(|style| format!("<i style='{style}'></i>"))
        .collect();
    items(&format!(
        "<div style='display:grid;{style}'>{children}</div>"
    ))
}

fn html_height(body: &str) -> f32 {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><style>body{{margin:8px}}</style><body>{body}"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all("html").expect("valid selector");
    let node = dom.resolve_node_id(ids[0] as u32).expect("live element");
    let doc = dom.doc_for_test();
    let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
    rect.height
}

#[test]
fn floats_never_start_above_earlier_floats() {
    let cleared = "<div style='width:200px;overflow:hidden'>\
        <i style='float:left;width:50px;height:50px'></i>\
        <i style='float:left;width:50px;height:50px'></i>\
        <i style='float:left;clear:left;width:50px;height:50px'></i>\
        <i style='float:left;width:50px;height:50px'></i></div>";
    assert_eq!(
        items(cleared),
        [
            [0.0, 0.0, 50.0, 50.0],
            [50.0, 0.0, 50.0, 50.0],
            [0.0, 50.0, 50.0, 50.0],
            [50.0, 50.0, 50.0, 50.0],
        ]
    );
    let plain = "<div style='width:200px;overflow:hidden'>\
        <i style='float:left;width:50px;height:50px'></i>\
        <i style='float:left;width:50px;height:50px'></i>\
        <i style='float:left;width:50px;height:50px'></i></div>";
    assert_eq!(
        items(plain),
        [
            [0.0, 0.0, 50.0, 50.0],
            [50.0, 0.0, 50.0, 50.0],
            [100.0, 0.0, 50.0, 50.0],
        ]
    );
}

#[test]
fn align_content_other_than_normal_makes_a_formatting_context() {
    let start = "<div id=p style='align-content:start;height:50px'>\
        <i style='display:block;margin-top:10px;height:10px'></i></div>";
    assert_eq!(rects(start, "#p")[0][1], 0.0);
    assert_eq!(items(start)[0][1], 10.0);
    let normal = "<div id=p style='align-content:normal;height:50px'>\
        <i style='display:block;margin-top:10px;height:10px'></i></div>";
    assert_eq!(rects(normal, "#p")[0][1], 10.0);
    assert_eq!(items(normal)[0][1], 10.0);
}

#[test]
fn align_content_shifts_a_formatting_context_child() {
    let cases = [
        ("flex-end", 40.0),
        ("end", 40.0),
        ("center", 20.0),
        ("space-around", 20.0),
        ("space-evenly", 20.0),
        ("space-between", 0.0),
        ("last baseline", 0.0),
    ];
    for (align, expected) in cases {
        let html = format!(
            "<div style='display:flow-root;align-content:{align};height:50px'>\
             <i style='display:block;height:10px'></i></div>"
        );
        assert_eq!(items(&html)[0][1], expected, "align-content:{align}");
    }
}

#[test]
fn orthogonal_block_with_auto_inline_size_uses_fit_content() {
    let vertical = items(
        "<div style='font:20px/20px monospace'>\
         <i style='display:block;writing-mode:vertical-lr'>item</i></div>",
    );
    let inline_block = items(
        "<div style='font:20px/20px monospace'>\
         <i style='display:inline-block'>item</i></div>",
    );
    assert_eq!(vertical[0][2], 20.0);
    let filled = items(
        "<div style='font:20px/20px monospace;writing-mode:vertical-lr;height:100px'>\
         <i style='display:block;writing-mode:vertical-lr'>item</i></div>",
    );
    assert_eq!(filled[0][3], 100.0);
    assert!(
        (vertical[0][3] - inline_block[0][2]).abs() < 0.6,
        "vertical {:?} inline-block {:?}",
        vertical[0],
        inline_block[0]
    );
}

#[test]
fn orthogonal_float_uses_its_block_size_as_width() {
    let r = items(
        "<div style='font:20px/20px monospace'>\
         <i style='float:left;writing-mode:vertical-lr'>X</i></div>",
    );
    assert_eq!(r[0][2], 20.0);
}

#[test]
fn zero_height_formatting_context_child_stops_parent_collapse() {
    assert_eq!(html_height("<div style='overflow:hidden'></div>"), 16.0);
    assert_eq!(
        html_height("<div><div style='overflow:hidden'></div></div>"),
        16.0
    );
    assert_eq!(
        html_height("<div style='container-type:inline-size'></div>"),
        16.0
    );
    assert_eq!(html_height("<div></div>"), 8.0);
    assert_eq!(html_height("<div style='float:left'></div>"), 8.0);
}

#[test]
fn clearing_block_ignores_its_own_floats() {
    let html = "<div id=h1 style='width:300px;height:20px;border-bottom:2px solid #cfbfcf'>\
        <div id=g1><div id=a style='float:left;width:30px;height:8px'></div>\
        <div id=b style='float:left;width:50px;height:8px'></div></div>\
        <div id=g2 style='clear:left;padding-top:2px'>\
        <div id=c style='float:left;width:10px;height:8px'></div></div></div>";
    assert_eq!(rects(html, "#g2")[0][1], 8.0);
    assert_eq!(rects(html, "#c")[0][1], 10.0);
}

#[test]
fn intrinsic_measure_passes_definite_block_size_to_children() {
    let html = "<div id=outer style='width:min-content;height:100px'>\
        <div style='height:100%'>\
        <i style='display:block;height:50%;aspect-ratio:1'></i></div></div>";
    let outer = rects(html, "#outer")[0];
    let inner = items(html);
    assert_eq!(outer[2], 50.0, "outer {:?} inner {:?}", outer, inner[0]);
    assert_eq!(inner[0][2], 50.0);
    assert_eq!(inner[0][3], 50.0);
}
