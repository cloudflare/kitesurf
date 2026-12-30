// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extra table height goes to rows without their own height.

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

fn row_heights(height: &str, rows: &str) -> Vec<f32> {
    let html = format!(
        "<style>td{{padding:0;font:10px/10px monospace;vertical-align:top}}</style>\
         <table style=\"width:100px;height:{height};border-collapse:collapse\">{rows}</table>"
    );
    rects(&html, "tr").into_iter().map(|r| r[3]).collect()
}

fn assert_heights(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len(), "row count: {actual:?}");
    for (a, e) in actual.iter().zip(expected) {
        assert!(
            (a - e).abs() <= 0.05,
            "expected {expected:?}, got {actual:?}"
        );
    }
}

#[test]
fn extra_height_goes_to_rows_without_a_height() {
    assert_heights(
        &row_heights(
            "100px",
            "<tr><td style=\"height:30px\">a</td></tr><tr><td>a</td></tr>",
        ),
        &[30.0, 70.0],
    );
    assert_heights(
        &row_heights(
            "100px",
            "<tr><td style=\"height:30px\">a</td></tr><tr><td>a</td></tr><tr><td style=\"height:20px\">a</td></tr>",
        ),
        &[30.0, 50.0, 20.0],
    );
    assert_heights(
        &row_heights(
            "100px",
            "<tr><td style=\"height:30px\">a</td></tr><tr><td>a<br>a<br>a</td></tr><tr><td>a</td></tr>",
        ),
        &[30.0, 52.5, 17.5],
    );
    assert_heights(
        &row_heights(
            "100px",
            "<tr><td style=\"height:30px;padding:5px\">a</td></tr><tr><td>a</td></tr>",
        ),
        &[40.0, 60.0],
    );
    assert_heights(
        &row_heights(
            "100px",
            "<tr><td style=\"height:30px;padding:5px;box-sizing:border-box\">a</td></tr><tr><td>a</td></tr>",
        ),
        &[30.0, 70.0],
    );
}

#[test]
fn rows_that_all_have_a_height_share_the_extra() {
    assert_heights(
        &row_heights(
            "100px",
            "<tr><td style=\"height:30px\">a</td></tr><tr><td style=\"height:40px\">a</td></tr>",
        ),
        &[42.85, 57.15],
    );
}

#[test]
fn a_spanning_cell_grows_the_rows_without_a_height() {
    assert_heights(
        &row_heights(
            "100px",
            "<tr><td rowspan=2 style=\"height:60px\">a</td><td>a</td></tr><tr><td style=\"height:20px\">a</td></tr>",
        ),
        &[80.0, 20.0],
    );
}
