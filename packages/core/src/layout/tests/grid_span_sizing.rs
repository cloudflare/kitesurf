// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Percentage rows with align-content and spanning-item track sizing.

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

#[test]
fn auto_rows_stretch_after_percentage_rows_resolve() {
    let page = |align: &str| {
        format!(
            "<div style=\"display:grid;font:20px/20px monospace;grid-template-rows:auto 20% auto;width:200px;{align}\"><b style=\"grid-row:1\">X</b><b style=\"grid-row:3\">X</b><b style=\"grid-row:2\">X<br>X<br>X</b></div>"
        )
    };
    let normal = items(&page(""));
    assert!((normal[0][1] - 0.0).abs() <= 0.05);
    assert!((normal[0][3] - 40.0).abs() <= 0.05);
    assert!((normal[1][1] - 60.0).abs() <= 0.05);
    assert!((normal[1][3] - 40.0).abs() <= 0.05);
    assert!((normal[2][1] - 40.0).abs() <= 0.05);
    assert!((normal[2][3] - 20.0).abs() <= 0.05);
    let start = items(&page("align-content:start"));
    assert!((start[0][1] - 0.0).abs() <= 0.05);
    assert!((start[0][3] - 20.0).abs() <= 0.05);
    assert!((start[1][1] - 40.0).abs() <= 0.05);
    assert!((start[1][3] - 20.0).abs() <= 0.05);
    assert!((start[2][1] - 20.0).abs() <= 0.05);
    assert!((start[2][3] - 20.0).abs() <= 0.05);
}

fn span_columns(cols: &str, both_probes: bool) -> (f32, f32) {
    let probes = if both_probes {
        "<u style=\"grid-column:1;grid-row:2\"></u><u style=\"grid-column:2;grid-row:3\"></u>"
    } else {
        "<u style=\"grid-column:1;grid-row:2\"></u>"
    };
    let html = format!(
        "<div style=\"display:grid;width:100px;column-gap:19px;grid-template-columns:{cols}\"><b style=\"grid-column:1/span 2;grid-row:1\"><i style=\"display:inline-block;width:40px;height:10px;vertical-align:top\"></i><i style=\"display:inline-block;width:50px;height:10px;vertical-align:top\"></i></b>{probes}</div>"
    );
    let b = rects(&html, "b")[0];
    let u = rects(&html, "u");
    let col1 = u[0][2];
    let col2 = if both_probes {
        u[1][2]
    } else {
        b[2] - 19.0 - col1
    };
    (col1, col2)
}

fn assert_span_columns(cols: &str, both_probes: bool, expected: (f32, f32)) {
    let (col1, col2) = span_columns(cols, both_probes);
    assert!(
        (col1 - expected.0).abs() <= 0.05,
        "{cols}: col1 {col1}, expected {}",
        expected.0
    );
    assert!(
        (col2 - expected.1).abs() <= 0.05,
        "{cols}: col2 {col2}, expected {}",
        expected.1
    );
}

#[test]
fn spanning_items_grow_the_tracks_that_can_hold_them() {
    assert_span_columns(
        "min-content minmax(20px,min-content) 2fr",
        false,
        (11.0, 20.0),
    );
    assert_span_columns(
        "max-content minmax(20px,max-content) 1fr",
        false,
        (51.0, 20.0),
    );
    assert_span_columns("min-content min-content", true, (15.5, 15.5));
    assert_span_columns("min-content min-content", false, (0.0, 31.0));
    assert_span_columns("max-content max-content", false, (0.0, 71.0));
    assert_span_columns("fit-content(50px) fit-content(50px)", false, (21.0, 50.0));
    assert_span_columns("auto auto", false, (5.0, 76.0));
}
