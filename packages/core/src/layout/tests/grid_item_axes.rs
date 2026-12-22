// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid item axes: replaced percentages, vertical items, baselines and subgrid tracks.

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

#[track_caller]
fn assert_close(got: f32, want: f32) {
    assert!((got - want).abs() <= 0.1, "expected {want}, got {got}");
}

#[test]
fn a_percentage_width_image_contributes_its_natural_width() {
    let canvas = "<canvas width=50 height=50 style=\"width:100%\"></canvas>";
    let page = |extra: &str, justify: &str| {
        format!(
            "<div id=g style=\"display:inline-grid;width:200px;justify-content:{justify}\">{canvas}{extra}</div>"
        )
    };
    let start = page("", "start");
    let g = rects(&start, "#g")[0];
    assert_close(g[2], 200.0);
    assert_close(g[3], 50.0);
    let c = rects(&start, "canvas")[0];
    assert_close(c[2], 50.0);
    assert_close(c[3], 50.0);

    let extra = "<b style=\"display:block;width:100px;height:25px\"></b>";
    let with_extra = page(extra, "start");
    let g = rects(&with_extra, "#g")[0];
    assert_close(g[2], 200.0);
    assert_close(g[3], 125.0);
    let c = rects(&with_extra, "canvas")[0];
    assert_close(c[2], 100.0);
    assert_close(c[3], 100.0);

    let normal = page("", "normal");
    let c = rects(&normal, "canvas")[0];
    assert_close(c[2], 200.0);
    assert_close(c[3], 200.0);
}

#[test]
fn a_vertical_item_fits_the_row_minus_its_margins() {
    let height = |style: &str| {
        let html = format!(
            "<div style=\"display:grid;width:300px;grid-template-columns:300px;grid-template-rows:100px;place-items:start;font:16px/22px monospace\"><b style=\"writing-mode:vertical-lr;{style}\">AAAA BBBB CCCC DDDD</b></div>"
        );
        rects(&html, "b")[0][3]
    };
    assert_close(height("margin-top:15px"), 85.0);
    assert_close(height(""), 100.0);
    assert_close(height("max-height:50px"), 50.0);
}

#[test]
fn a_vertical_item_puts_the_grid_baseline_at_its_bottom() {
    let height = |align: &str| {
        let html = format!(
            "<div id=w style=\"font:16px/22px monospace\"><div style=\"display:inline-grid;height:100px;{align}\"><b style=\"writing-mode:vertical-lr;line-height:0\"><i style=\"display:inline-block;height:100px;width:50px\"></i><i style=\"display:inline-block;height:50px;width:50px\"></i></b></div></div>"
        );
        rects(&html, "#w")[0][3]
    };
    let h = height("");
    assert!(
        h > 100.0 && h <= 107.0,
        "expected height above 100, got {h}"
    );
    assert_close(height("vertical-align:top"), 100.0);
}

#[test]
fn vertical_items_with_baseline_justification_use_their_block_start() {
    let html = "<div style=\"display:grid;width:200px;direction:rtl;justify-items:baseline\"><b style=\"writing-mode:vertical-rl;width:30px;height:10px\"></b><b style=\"writing-mode:vertical-lr;width:50px;height:10px\"></b></div>";
    let xs: Vec<f32> = rects(html, "b").iter().map(|r| r[0]).collect();
    assert_eq!(xs.len(), 2);
    assert_close(xs[0], 170.0);
    assert_close(xs[1], 0.0);
}

#[test]
fn subgrid_insets_may_exceed_the_edge_track() {
    let html = "<style>\
        .g{display:inline-grid;grid-template-columns:20px 20px 20px 20px 20px;grid-template-rows:10px}\
        .s{display:grid;grid-row:1/-1;grid-column:1/-1;grid-template:subgrid/subgrid;box-sizing:content-box}\
        .p{padding:0 7px 0 13px;border:0 solid;border-left-width:12px;border-right-width:18px}\
        </style>\
        <div class=g><div class=\"s p\"><div class=\"s\" id=i><i style=\"grid-column:2\"></i></div></div></div>";
    let inner = rects(html, "#i")[0];
    assert_close(inner[0], 25.0);
    assert_close(inner[2], 50.0);
    let item = rects(html, "i")[0];
    assert_close(item[0], 20.0);
    assert_close(item[2], 20.0);
}

#[test]
fn a_vertical_subgrid_takes_the_other_axis() {
    let html = |mode: &str| {
        format!(
            "<div style=\"display:grid;width:150px;grid-template:30px 40px/100px 50px\"><b style=\"display:grid;{mode}grid-area:1/1/3/3;grid-template:subgrid/subgrid\"><i style=\"writing-mode:horizontal-tb;grid-column:2;grid-row:1\"></i></b></div>"
        )
    };
    let vertical = rects(&html("writing-mode:vertical-lr;"), "i")[0];
    assert_close(vertical[1], 30.0);
    let horizontal = rects(&html(""), "i")[0];
    assert_close(horizontal[0], 100.0);
}

#[test]
fn an_absolute_box_sees_the_lines_of_collapsed_tracks() {
    let html = "<div style=\"display:grid;width:200px;position:relative;grid:10px / repeat(auto-fit,30px)\">\
        <b style=\"grid-column:1/5;position:absolute;inset:0\"></b><i style=\"grid-column:1\"></i></div>";
    let area = rects(html, "b")[0];
    assert_close(area[2], 30.0);
    assert_close(area[3], 10.0);
}

#[test]
fn a_percentage_minimum_counts_repeated_columns() {
    let html = "<div style=\"width:100px\"><b style=\"display:inline-grid;height:10px;min-width:60%;grid-template-columns:repeat(auto-fill,50px)\"></b></div>";
    assert_close(rects(html, "b")[0][2], 100.0);
}
