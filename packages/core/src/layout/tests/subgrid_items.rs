// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Subgrid items size the outer grid's tracks.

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

fn xs(html: &str, selector: &str) -> Vec<f32> {
    rects(html, selector).iter().map(|r| r[0]).collect()
}

fn ys(html: &str, selector: &str) -> Vec<f32> {
    rects(html, selector).iter().map(|r| r[1]).collect()
}

#[test]
fn subgrid_items_size_outer_columns() {
    let html = "\
        <div style='display:inline-grid;justify-content:start;align-content:start;\
        grid-template-columns:auto auto auto'>\
        <div style='display:grid;grid-template-columns:subgrid;grid-column:1/span 3'>\
        <div id=i1 style='grid-column:1;width:100px;height:10px'></div>\
        <div id=i2 style='grid-column:2;width:20px;height:10px'></div>\
        <div id=i3 style='grid-column:3;width:40px;height:10px'></div>\
        </div></div>";
    let x = xs(html, "#i1, #i2, #i3");
    assert_close(x[0], 0.0);
    assert_close(x[1], 100.0);
    assert_close(x[2], 120.0);
}

#[test]
fn subgrid_items_size_outer_rows() {
    let html = "\
        <div style='display:inline-grid;justify-content:start;align-content:start;\
        grid-template-rows:auto auto'>\
        <div style='display:grid;grid-template-rows:subgrid;grid-row:1/span 2'>\
        <div id=i1 style='grid-row:1;width:10px;height:30px'></div>\
        <div id=i2 style='grid-row:2;width:10px;height:50px'></div>\
        </div></div>";
    let y = ys(html, "#i1, #i2");
    assert_close(y[0], 0.0);
    assert_close(y[1], 30.0);
}

#[test]
fn nested_subgrid_items_with_insets_reach_outer_columns() {
    let html = "\
        <div style='display:inline-grid;justify-content:start;align-content:start;\
        grid-template-columns:auto auto'>\
        <div style='display:grid;grid-template-columns:subgrid;grid-column:1/span 2;\
        padding-left:5px'>\
        <div style='display:grid;grid-template-columns:subgrid;grid-column:1/span 2;\
        padding-left:7px;border-right:3px solid'>\
        <div id=i1 style='grid-column:1;width:100px;height:10px'></div>\
        <div id=i2 style='grid-column:2;width:20px;height:10px'></div>\
        </div></div></div>";
    let x = xs(html, "#i1, #i2");
    assert_close(x[0], 12.0);
    assert_close(x[1], 112.0);
}

#[test]
fn subgrid_insets_on_columns_and_rows() {
    let columns = "\
        <div style='display:inline-grid;justify-content:start;align-content:start;\
        grid-template-columns:auto auto'>\
        <div style='display:grid;grid-template-columns:subgrid;grid-column:1/span 2;\
        margin:0 6px 0 7px;padding:0 5px 0 10px;border:0 solid;border-left:3px solid;\
        border-right:4px solid;box-sizing:content-box'>\
        <div id=c1 style='grid-column:1;width:100px;height:10px'></div>\
        <div id=c2 style='grid-column:2;width:20px;height:10px'></div>\
        </div></div>";
    let cx = xs(columns, "#c1, #c2");
    assert_close(cx[0], 20.0);
    assert_close(cx[1], 120.0);
    let rows = "\
        <div style='display:inline-grid;justify-content:start;align-content:start;\
        grid-template-rows:auto auto'>\
        <div style='display:grid;grid-template-rows:subgrid;grid-row:1/span 2;\
        margin:7px 0 6px 0;padding:10px 0 5px 0;border:0 solid;border-top:3px solid;\
        border-bottom:4px solid;box-sizing:content-box'>\
        <div id=r1 style='grid-row:1;width:10px;height:30px'></div>\
        <div id=r2 style='grid-row:2;width:10px;height:50px'></div>\
        </div></div>";
    let ry = ys(rows, "#r1, #r2");
    assert_close(ry[0], 20.0);
    assert_close(ry[1], 50.0);
}

#[test]
fn subgrid_gap_difference_changes_item_positions() {
    let wider = "\
        <div style='display:inline-grid;justify-content:start;align-content:start;\
        grid-template-columns:auto auto'>\
        <div style='display:grid;grid-template-columns:subgrid;grid-column:1/span 2;\
        column-gap:20px'>\
        <div id=g1 style='grid-column:1;width:10px;height:10px'></div>\
        <div id=g2 style='grid-column:2;width:10px;height:10px'></div>\
        </div></div>";
    let x = xs(wider, "#g1, #g2");
    assert_close(x[0], 0.0);
    assert_close(x[1], 30.0);
    let narrower = "\
        <div style='display:inline-grid;justify-content:start;align-content:start;\
        grid-template-columns:auto auto;column-gap:20px'>\
        <div style='display:grid;grid-template-columns:subgrid;grid-column:1/span 2;\
        column-gap:0px'>\
        <div id=h1 style='grid-column:1;width:10px;height:10px'></div>\
        <div id=h2 style='grid-column:2;width:10px;height:10px'></div>\
        </div></div>";
    let x = xs(narrower, "#h1, #h2");
    assert_close(x[0], 0.0);
    assert_close(x[1], 10.0);
}

#[test]
fn rtl_subgrid_reverses_outer_columns() {
    let html = "\
        <div style='display:inline-grid;justify-content:start;align-content:start;\
        grid-template-columns:auto auto auto'>\
        <div style='display:grid;grid-template-columns:subgrid;grid-column:1/span 3;\
        direction:rtl'>\
        <div id=i1 style='grid-column:1;width:100px;height:10px'></div>\
        <div id=i2 style='grid-column:2;width:20px;height:10px'></div>\
        <div id=i3 style='grid-column:3;width:40px;height:10px'></div>\
        </div></div>";
    let x = xs(html, "#i1, #i2, #i3");
    assert_close(x[0], 60.0);
    assert_close(x[1], 40.0);
    assert_close(x[2], 0.0);
}

#[test]
fn orthogonal_subgrid_maps_axes() {
    let html = "\
        <div style='display:inline-grid;justify-content:start;align-content:start;\
        grid-template-columns:auto auto;grid-template-rows:auto auto'>\
        <div style='display:grid;grid-template-columns:subgrid;grid-template-rows:subgrid;\
        grid-column:1/span 2;grid-row:1/span 2;writing-mode:vertical-rl'>\
        <div id=i1 style='grid-column:1;grid-row:1;width:100px;height:20px'></div>\
        <div id=i2 style='grid-column:2;grid-row:2;width:30px;height:40px'></div>\
        </div></div>";
    let r = rects(html, "#i1, #i2");
    assert_close(r[0][0], 30.0);
    assert_close(r[0][1], 0.0);
    assert_close(r[1][0], 0.0);
    assert_close(r[1][1], 20.0);
}

#[test]
fn non_subgrid_nested_grid_keeps_aggregate() {
    let html = "\
        <div style='display:inline-grid;justify-content:start;align-content:start;\
        grid-template-columns:auto auto'>\
        <div style='display:grid;grid-template-columns:auto auto'>\
        <div style='width:100px;height:10px'></div>\
        <div style='width:20px;height:10px'></div>\
        </div>\
        <div id=second style='grid-column:2;width:0;height:1px'></div>\
        </div>";
    let x = xs(html, "#second");
    assert_close(x[0], 120.0);
}

#[test]
fn auto_fit_row_probe_uses_inherited_line_names() {
    let html = "\
        <div style='display:inline-grid;width:50px;border:1px solid;\
        grid-template-columns:2px 2px 2px 2px repeat(auto-fit,[y]10px)'>\
        <div id=s style='display:grid;grid-template-columns:subgrid;grid-column:3/span 4;\
        grid-auto-rows:8px;align-self:start'>\
        <div style='grid-column:y 5'></div><div style='grid-column:y 4'></div>\
        <div style='grid-column:y 3'></div><div style='grid-column:y 2'></div>\
        <div style='grid-column:y 1'></div><div style='grid-column:y -1'></div>\
        <div style='grid-column:y -2'></div><div style='grid-column:y -3'></div>\
        <div style='grid-column:y -4'></div><div style='grid-column:y -5'></div>\
        </div></div>";
    let r = rects(html, "#s");
    assert_close(r[0][3], 72.0);
}

#[test]
fn out_of_range_subgrid_lines_keep_distinct_placements() {
    let html = "\
        <div style='display:inline-grid;height:50px;width:50px;border:1px solid;\
        grid-template-columns:repeat(auto-fit,10px);\
        grid-template-rows:repeat(auto-fit,[y]30px) [z]1px [z]1px [z]1px [z]1px [z]minmax(0,auto)'>\
        <div style='display:grid;grid:subgrid/subgrid;grid-column:1/-1;grid-row:3/span 4'>\
        <div style='grid-row:y 5;width:10px;height:10px'></div>\
        <div style='grid-row:y 4;width:10px;height:10px'></div>\
        <div style='grid-row:y 3;width:10px;height:10px'></div>\
        <div style='grid-row:y 2;width:10px;height:10px'></div>\
        <div style='grid-row:y 1;width:10px;height:10px'></div>\
        <div style='grid-row:y -1;width:10px;height:10px'></div>\
        <div style='grid-row:y -2;width:10px;height:10px'></div>\
        <div style='grid-row:y -3;width:10px;height:10px'></div>\
        <div style='grid-row:y -4;width:10px;height:10px'></div>\
        <div style='grid-row:y -5;width:10px;height:10px'></div>\
        </div></div>";
    let r = rects(html, "div div div");
    for item in &r[..5] {
        assert_close(item[0], 1.0);
        assert_close(item[1], 5.0);
    }
    for item in &r[5..] {
        assert_close(item[0], 1.0);
        assert_close(item[1], 2.0);
    }
}

#[test]
fn subgrid_row_contributions_size_auto_rows() {
    let blocks = "<span style='display:inline-block;width:90px;height:24px;\
                  vertical-align:top'></span>"
        .repeat(7);
    let html = format!(
        "<style>\
        .g{{display:grid;grid-template-columns:220px;grid-auto-rows:auto auto}}\
        .s{{display:grid;grid-template-rows:subgrid;grid-row:span 2;overflow:hidden;\
        padding:0 60px}}\
        .i{{grid-row:1;line-height:24px}}\
        .f{{grid-row:2;margin:0}}\
        </style>\
        <div class=g><div class=s><div id=item class=i>{blocks}</div>\
        <p class=f>FOOTER</p></div></div>"
    );
    let r = rects(&html, "#item");
    assert_close(r[0][3], 168.0);
}

#[test]
fn subgrid_edge_inset_competes_with_direct_item() {
    let html = "\
        <style>\
        .g{display:inline-grid;grid-template-columns:auto auto auto;justify-content:start}\
        .s{display:grid;grid-template-columns:subgrid;grid-column:1/span 3;\
        border:0 solid;border-left:10px solid;border-right:20px solid}\
        .i{height:10px}\
        </style>\
        <div class=g id=g><div class=s>\
        <div class=i id=d style='grid-column:1;width:5px'></div>\
        </div><div class=i id=n style='grid-column:3;width:30px'></div></div>";
    let r = rects(html, "#g, #d, #n");
    assert_close(r[0][2], 45.0);
    assert_close(r[1][0], 10.0);
    assert_close(r[1][2], 5.0);
    assert_close(r[2][0], 15.0);
    assert_close(r[2][2], 30.0);
}

#[test]
fn subgrid_named_line_placement_uses_resolved_line() {
    let html = "\
        <style>\
        .g{display:inline-grid;grid-template-rows:[y] 10px [y] 10px [y] 10px [y] 10px;\
        grid-template-columns:10px 10px}\
        .s{display:grid;grid-template:subgrid/subgrid;grid-row:1/span 4;\
        grid-column:1/span 2;grid-auto-columns:8px}\
        .i{height:10px}\
        </style>\
        <div class=g id=A><div class=s>\
        <div class=i id=a0 style='grid-row:y 5'></div>\
        <div class=i id=a1 style='grid-row:y 4'></div>\
        <div class=i id=a2 style='grid-row:y -1'></div>\
        </div></div>";
    let r = rects(html, "#a0, #a1, #a2");
    for item in &r[..2] {
        assert_close(item[0], 0.0);
        assert_close(item[1], 30.0);
        assert_close(item[2], 10.0);
        assert_close(item[3], 10.0);
    }
    assert_close(r[2][0], 10.0);
    assert_close(r[2][1], 30.0);
    assert_close(r[2][2], 10.0);
    assert_close(r[2][3], 10.0);
}

#[test]
fn subgrid_auto_placement_clamps_to_inherited_columns() {
    let html = "\
        <style>\
        .g{display:inline-grid;grid-template-rows:[y] 10px [y] 10px [y] 10px [y] 10px;\
        grid-template-columns:10px 10px}\
        .s{display:grid;grid-template:subgrid/subgrid;grid-row:1/span 4;\
        grid-column:1/span 2;grid-auto-columns:8px}\
        .one{grid-column:2/span 1}\
        .i{height:10px}\
        </style>\
        <div class=g id=B><div class='s one'>\
        <div class=i id=b0 style='grid-row:y 1'></div>\
        <div class=i id=b1 style='grid-row:y 1'></div>\
        </div></div>";
    let r = rects(html, "#b0, #b1");
    for item in &r {
        assert_close(item[0], 10.0);
        assert_close(item[1], 0.0);
        assert_close(item[2], 10.0);
        assert_close(item[3], 10.0);
    }
}

/// The edges of a subgrid without items hold the insets of every subgrid around it.
#[test]
fn nested_subgrids_without_items_add_up_their_insets() {
    let html = "\
        <style>\
        .g{display:inline-grid;grid:repeat(3,auto)/repeat(5,auto)}\
        .s{display:grid;grid-row:1/-1;grid-column:1/-1;grid-template:subgrid/subgrid;\
        padding:11px 7px 20px 13px;border-width:14px 18px 5px 12px;border-style:solid}\
        </style>\
        <div class=g><div class=s><div class=s></div></div></div>";
    let r = rects(html, ".g, .s");
    for (item, expected) in r.iter().zip([
        [0.0, 0.0, 100.0, 100.0],
        [0.0, 0.0, 100.0, 100.0],
        [25.0, 25.0, 50.0, 50.0],
    ]) {
        for (actual, expected) in item.iter().zip(expected) {
            assert_close(*actual, expected);
        }
    }
}
