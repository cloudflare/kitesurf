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

#[test]
fn percentages_leave_out_the_room_between_different_gaps() {
    let grid = |gap: u32, items: [&str; 2]| {
        let html = format!(
            "<div style='display:grid;grid:auto auto/auto;row-gap:{gap}px;height:300px'>\
             <div style='display:grid;grid:subgrid/auto;grid-row:span 2;row-gap:40px'>\
             <p style='margin:0;align-self:start;height:{}'></p>\
             <p style='margin:0;align-self:start;height:{}'></p></div></div>",
            items[0], items[1]
        );
        rects(&html, "p")
            .iter()
            .map(|r| [r[1], r[3]])
            .collect::<Vec<_>>()
    };
    assert_eq!(grid(60, ["100%", "100px"]), [[0.0, 85.0], [125.0, 100.0]]);
    assert_eq!(grid(20, ["50%", "100%"]), [[0.0, 65.0], [170.0, 130.0]]);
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

#[test]
fn anonymous_text_item_in_subgrid_is_not_a_subgrid() {
    let fixed = "\
        <style>\
        .grid{display:grid;grid-template-columns:50px 50px;\
        grid-template-rows:40px 40px;width:100px;font:10px/1 monospace}\
        .subgrid{display:grid;grid-row:1/-1;grid-column:1/-1;\
        grid-template:subgrid/subgrid}\
        </style>\
        <div class=grid id=g><div class=subgrid id=s>X XXXX XX XXX</div></div>";
    let r = rects(fixed, "#g, #s");
    assert_close(r[1][2], 100.0);
    assert_close(r[1][3], 80.0);
    let dom = document(fixed);
    let s = dom.query_selector("#s").expect("subgrid") as u32;
    let text = dom.child_ids(s)[0];
    let (tx, ty, tw, th) = dom.test_bounding_rect(text);
    assert_close(tx, 0.0);
    assert_close(ty, 0.0);
    assert!(tw > 0.0 && tw <= 50.0, "text width {tw}");
    assert!(th > 0.0 && th <= 40.0, "text height {th}");
    let shrink = "\
        <style>\
        .grid{display:grid;width:min-content;font:25px/1 monospace}\
        .subgrid{display:grid;grid-row:1/-1;grid-column:1/-1;\
        grid-template:subgrid/subgrid}\
        </style>\
        <div class=grid id=g><div class=subgrid id=s>X XXXX XX XXX</div></div>";
    let r = rects(shrink, "#g, #s");
    assert!(r[0][2] > 0.0, "grid width {}", r[0][2]);
    assert_close(r[0][3], 100.0);
    assert_close(r[1][3], 100.0);
}

#[test]
fn independent_formatting_context_disables_subgrid() {
    let html = "\
        <style>\
        .grid{display:inline-grid;grid-template-rows:0px 100px;width:100px;margin-right:5px;\
        vertical-align:top}\
        .s{display:grid;grid-template-rows:subgrid;grid-row:1/3;width:100px;height:100px}\
        .first{grid-row:1}\
        </style>\
        <div class=grid><div class=s><div class=first id=c0></div></div></div>\
        <div class=grid><div class=s style='position:absolute'><div class=first id=c1></div></div></div>\
        <div class=grid><div class=s style='container-type:size'><div class=first id=c2></div></div></div>\
        <div class=grid><div class=s style='container-type:inline-size'><div class=first id=c3></div></div></div>\
        <div class=grid><div class=s style='contain:layout'><div class=first id=c4></div></div></div>\
        <div class=grid><div class=s style='contain:paint'><div class=first id=c5></div></div></div>\
        <div class=grid><div class=s style='contain:strict'><div class=first id=c6></div></div></div>\
        <div class=grid><div class=s style='contain:content'><div class=first id=c7></div></div></div>\
        <div class=grid><div class=s style='contain:none'><div class=first id=c8></div></div></div>\
        <div class=grid><div class=s style='contain:size'><div class=first id=c9></div></div></div>\
        <div class=grid><div class=s style='contain:style'><div class=first id=c10></div></div></div>\
        <div class=grid><div class=s style='overflow:hidden'><div class=first id=c11></div></div></div>\
        <div class=grid><div class=s style='overflow:auto'><div class=first id=c12></div></div></div>\
        <div class=grid><div class=s style='overflow:clip'><div class=first id=c13></div></div></div>\
        <div class=grid><div class=s style='container-type:normal'><div class=first id=c14></div></div></div>";
    let r = rects(
        html,
        "#c0, #c1, #c2, #c3, #c4, #c5, #c6, #c7, #c8, #c9, #c10, #c11, #c12, #c13, #c14",
    );
    for (index, item) in r.iter().enumerate() {
        let expected = if (1..=7).contains(&index) { 100.0 } else { 0.0 };
        assert_close(item[2], 100.0);
        assert_close(item[3], expected);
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

#[test]
fn subgrid_own_line_names_expand_to_span() {
    let html = "\
        <style>body{margin:0}.i{display:block;height:10px}</style>\
        <div style='display:grid;grid-template-columns:repeat(6,20px)'>\
        <div style='display:grid;grid-column:2/span 4;\
        grid-template-columns:subgrid [x] repeat(auto-fill,[y]) [z][z][z];\
        grid-auto-rows:10px'>\
        <div class=i id=a style='grid-column:x / y'></div>\
        <div class=i id=b style='grid-column:y / z 2'></div>\
        <div class=i id=c style='grid-column:z 2 / z 3'></div>\
        </div></div>\
        <div style='display:grid;grid-template-columns:repeat(6,20px)'>\
        <div style='display:grid;grid-column:2/span 4;\
        grid-template-columns:subgrid repeat(auto-fill,[y]) [z];grid-auto-rows:10px'>\
        <div class=i id=d style='grid-column:y 2 / z'></div>\
        </div></div>";
    let r = rects(html, "#a, #b, #c, #d");
    for (item, expected) in r.iter().zip([
        [20.0, 0.0, 20.0, 10.0],
        [40.0, 0.0, 40.0, 10.0],
        [80.0, 0.0, 20.0, 10.0],
        [40.0, 10.0, 60.0, 10.0],
    ]) {
        for (actual, expected) in item.iter().zip(expected) {
            assert_close(*actual, expected);
        }
    }
}

#[test]
fn subgrid_area_name_resolves_each_side() {
    let html = "\
        <style>body{margin:0}.i{display:block;height:10px}</style>\
        <div style='display:grid;grid-template-columns:repeat(6,20px);\
        grid-template-areas:\". . . . a a\"'>\
        <div style='display:grid;grid-column:2/span 4;grid-template-columns:subgrid'>\
        <div class=i id=a style='grid-column:a'></div>\
        </div></div>\
        <div style='display:grid;grid-template-columns:repeat(6,20px);\
        grid-template-areas:\". a a a a .\"'>\
        <div style='display:grid;grid-column:2/span 4;grid-template-columns:subgrid'>\
        <div class=i id=b style='grid-column:a'></div>\
        </div></div>";
    let r = rects(html, "#a, #b");
    for (item, expected) in r
        .iter()
        .zip([[80.0, 0.0, 20.0, 10.0], [20.0, 10.0, 80.0, 10.0]])
    {
        for (actual, expected) in item.iter().zip(expected) {
            assert_close(*actual, expected);
        }
    }
}

#[test]
fn subgrid_parent_area_names_clamp_to_span() {
    let html = "\
        <style>body{margin:0}.i{display:block;height:10px}</style>\
        <div style='display:grid;grid-template-columns:repeat(9,20px);\
        grid-template-areas:\"a a a . . . . . .\"'>\
        <div style='display:grid;grid-column:3/7;grid-template-columns:subgrid'>\
        <div class=i id=u style='grid-column:a'></div>\
        <div class=i id=v style='grid-column:a-end'></div>\
        </div></div>\
        <div style='display:grid;grid-template-columns:repeat(9,20px);\
        grid-template-areas:\"a a a . . . . . .\"'>\
        <div style='display:grid;grid-column:5/9;grid-template-columns:subgrid'>\
        <div class=i id=w style='grid-column:a-start'></div>\
        </div></div>";
    let r = rects(html, "#u, #v, #w");
    for (item, expected) in r.iter().zip([
        [40.0, 0.0, 20.0, 10.0],
        [60.0, 0.0, 20.0, 10.0],
        [140.0, 10.0, 20.0, 10.0],
    ]) {
        for (actual, expected) in item.iter().zip(expected) {
            assert_close(*actual, expected);
        }
    }
}

#[test]
fn subgrid_inherited_line_names_reverse_for_rtl() {
    let html = "\
        <style>body{margin:0}.i{display:block;height:10px}</style>\
        <div style='display:grid;\
        grid-template-columns:[a] 20px [b] 20px [c] 20px [d]'>\
        <div style='display:grid;grid-column:1/4;grid-template-columns:subgrid;\
        direction:rtl'>\
        <div class=i id=p style='grid-row:1;grid-column:b / span 1'></div>\
        <div class=i id=q style='grid-row:1;grid-column:c / span 1'></div>\
        </div></div>\
        <div style='display:grid;\
        grid-template-columns:[a] 20px [b] 20px [c] 20px [d]'>\
        <div style='display:grid;grid-column:1/4;grid-template-columns:subgrid'>\
        <div class=i id=r style='grid-row:1;grid-column:b / span 1'></div>\
        <div class=i id=s style='grid-row:1;grid-column:c / span 1'></div>\
        </div></div>";
    let r = rects(html, "#p, #q, #r, #s");
    for (item, expected) in r.iter().zip([
        [0.0, 0.0, 20.0, 10.0],
        [20.0, 0.0, 20.0, 10.0],
        [20.0, 10.0, 20.0, 10.0],
        [40.0, 10.0, 20.0, 10.0],
    ]) {
        for (actual, expected) in item.iter().zip(expected) {
            assert_close(*actual, expected);
        }
    }
}

#[test]
fn static_position_starts_at_the_padding_edge_of_a_containing_grid() {
    let style = "<style>body{margin:0}\n\
        .g{display:grid;width:100px;height:60px;grid-template:20px 20px/30px 30px;\
        padding:7px 9px;border:1px solid}\
        #c{position:absolute;width:10px;height:6px}.r{position:relative}</style>";
    let cases: [(&str, &str, &str, [f32; 2]); 8] = [
        ("g", "", "", [10.0, 8.0]),
        ("g r", "", "", [1.0, 1.0]),
        ("g r", "", "grid-column:2", [40.0, 1.0]),
        ("g r", "", "grid-row:2", [1.0, 28.0]),
        ("g r", "", "grid-area:2/2", [40.0, 28.0]),
        ("g", "", "grid-area:2/2", [10.0, 8.0]),
        (
            "g r",
            "align-items:end;justify-items:end",
            "",
            [109.0, 69.0],
        ),
        ("g", "align-items:end;justify-items:end", "", [100.0, 62.0]),
    ];
    for (class, grid_style, child_style, expected) in cases {
        let html = format!(
            "{style}<div class='{class}' style='{grid_style}' id=g>\
             <div id=c style='{child_style}'></div></div>"
        );
        let r = rects(&html, "#g, #c");
        assert_close(r[1][0] - r[0][0], expected[0]);
        assert_close(r[1][1] - r[0][1], expected[1]);
    }
}

/// The measured page had a 4px inline space; the test body font gives 6px, so word-spacing
/// restores the measured grid positions.
#[test]
fn subgrid_larger_and_smaller_gutter_adds_to_auto_row_height() {
    let html = "\
        <style>\
        body{margin:0;word-spacing:-2px}\
        .g{display:inline-grid;grid-template-rows:100px auto;gap:20px;border:3px solid;\
        vertical-align:top;margin-right:10px}\
        .s{display:grid;grid-template-rows:subgrid;grid-row:span 2}\
        .auto{display:block;width:10px;line-height:0;font-size:0}\
        i{display:inline-block;width:10px;height:16px;vertical-align:top}\
        </style>\
        <div class=\"g\" id=\"g1\"><div class=\"s\" id=\"s1\" style=\"gap:100px\">\
        <div class=\"auto\" id=\"a1\"><i></i></div>\
        <div class=\"auto\" id=\"b1\"><i></i></div></div></div>\n\
        <div class=\"g\" id=\"g2\"><div class=\"s\" id=\"s2\" style=\"gap:0px\">\
        <div class=\"auto\" id=\"a2\"><i></i></div>\
        <div class=\"auto\" id=\"b2\"><i></i></div></div></div>\n\
        <div class=\"g\" id=\"g3\"><div class=\"s\" id=\"s3\" style=\"gap:20px\">\
        <div class=\"auto\" id=\"a3\"><i></i></div>\
        <div class=\"auto\" id=\"b3\"><i></i></div></div></div>\n\
        <div class=\"g\" id=\"g5\"><div class=\"s\" id=\"s5\" style=\"border-bottom:40px solid\">\
        <div class=\"auto\" id=\"a5\"><i></i></div>\
        <div class=\"auto\" id=\"b5\"><i></i></div></div></div>\n\
        <div class=\"g\" id=\"g6\"><div class=\"s\" id=\"s6\" style=\"gap:100px\">\
        <div class=\"auto\" id=\"a6\"><i></i></div>\
        <div class=\"auto\" id=\"b6\" style=\"margin-top:5px\"><i></i></div></div></div>";
    let r = rects(html, "#g1, #b1, #g2, #b2, #g3, #b3, #g5, #b5, #g6, #b6");
    let expected = [
        (182.0, [3.0, 163.0, 10.0, 16.0]),
        (132.0, [33.0, 113.0, 10.0, 16.0]),
        (142.0, [63.0, 123.0, 10.0, 16.0]),
        (182.0, [93.0, 123.0, 10.0, 16.0]),
        (187.0, [123.0, 168.0, 10.0, 16.0]),
    ];
    for (pair, (height, item)) in r.chunks(2).zip(expected) {
        assert_close(pair[0][3], height);
        for (actual, expected) in pair[1].iter().zip(item) {
            assert_close(*actual, expected);
        }
    }
}

#[test]
fn subgrid_row_insets_add_to_content_sized_item() {
    let html = "\
        <div style='display:grid'>\
        <div style='display:grid;grid-template:subgrid/subgrid;padding:10px 0'>\
        <div id=l><div style='width:10px;height:20px'></div></div>\
        </div></div>";
    let r = rects(html, "#l");
    assert_close(r[0][1], 10.0);
    assert_close(r[0][3], 20.0);
    let dom = document(html);
    let g = dom.query_selector("body > div").expect("grid");
    let node = dom.resolve_node_id(g as u32).expect("node");
    let rect = crate::layout::geometry::bounding_rect_for_node(&dom.doc_for_test().borrow(), node);
    assert_close(rect.height, 40.0);
}

#[test]
fn subgrid_ignores_own_size_and_alignment_in_subgridded_axis() {
    let html = "\
        <style>\
        body{margin:0;font:10px/10px monospace}\
        .g{display:inline-grid;grid-template-columns:100px;grid-template-rows:100px;\
        vertical-align:top}\
        .s{display:grid}\
        .rows{grid-template-rows:subgrid}\
        .cols{grid-template-columns:subgrid}\
        .m{margin:10px;border:5px solid;padding:5px}\
        .item{width:20px;height:20px;display:block}\
        </style>\
        <div class=\"g\" id=\"g1\"><div class=\"s rows\" id=\"s1\" style=\"height:50px\">\
        <div class=\"item\" id=\"i1\"></div></div></div>\
        <div class=\"g\" id=\"g3\"><div class=\"s rows\" id=\"s3\" style=\"min-height:150px\">\
        <div class=\"item\" id=\"i3\"></div></div></div>\
        <div class=\"g\" id=\"g5\"><div class=\"s cols\" id=\"s5\" style=\"width:50px\">\
        <div class=\"item\" id=\"i5\"></div></div></div>\
        <div class=\"g\" id=\"g6\"><div class=\"s rows m\" id=\"s6\" style=\"height:50px\">\
        <div class=\"item\" id=\"i6\"></div></div></div>\
        <div class=\"g\" id=\"g7\"><div class=\"s\" id=\"s7\" style=\"width:50px;height:40px\">\
        <div class=\"item\" id=\"i7\"></div></div></div>\
        <div class=\"g\" id=\"g9\"><div class=\"s cols\" id=\"s9\" style=\"justify-self:center\">\
        <div class=\"item\" id=\"i9\"></div></div></div>";
    let r = rects(
        html,
        "#g1, #s1, #g3, #s3, #g5, #s5, #g6, #s6, #i6, #g7, #s7, #g9, #s9",
    );
    for index in [1, 3, 5] {
        assert_close(r[index][2], 100.0);
        assert_close(r[index][3], 100.0);
    }
    assert_close(r[7][2], 80.0);
    assert_close(r[7][3], 80.0);
    assert_close(r[7][0] - r[6][0], 10.0);
    assert_close(r[7][1] - r[6][1], 10.0);
    assert_close(r[8][0] - r[6][0], 20.0);
    assert_close(r[8][1] - r[6][1], 20.0);
    assert_close(r[10][2], 50.0);
    assert_close(r[10][3], 40.0);
    assert_close(r[12][2], 100.0);
    assert_close(r[12][3], 100.0);
    assert_close(r[12][0] - r[11][0], 0.0);
}

#[test]
fn subgridded_axis_inherits_parent_distribution() {
    let html = "\
        <style>\
        body{margin:0}\
        .grid{position:relative;display:grid;grid-template-columns:100px 100px 100px;\
        grid-auto-rows:20px;gap:10px;margin-bottom:4px}\
        .subgrid{display:grid;grid-template-columns:subgrid;grid-column:1/-1}\
        </style>\
        <div class='grid' style='width:400px;justify-content:space-between'>\
        <div class='item'></div><div class='item'></div><div class='item'></div>\
        <div class='subgrid'><div class='subitem'></div><div class='subitem'></div>\
        <div class='subitem'></div></div></div>\
        <div class='grid' style='width:410px;justify-content:space-around'>\
        <div class='item'></div><div class='item'></div><div class='item'></div>\
        <div class='subgrid'><div class='subitem'></div><div class='subitem'></div>\
        <div class='subitem'></div></div></div>\
        <div class='grid' style='width:400px;justify-content:space-evenly'>\
        <div class='item'></div><div class='item'></div><div class='item'></div>\
        <div class='subgrid'><div class='subitem'></div><div class='subitem'></div>\
        <div class='subitem'></div></div></div>\
        <div class='grid' style='width:400px;justify-content:center'>\
        <div class='item'></div><div class='item'></div><div class='item'></div>\
        <div class='subgrid'><div class='subitem'></div><div class='subitem'></div>\
        <div class='subitem'></div></div></div>\
        <div class='grid' style='width:400px;justify-content:space-between'>\
        <div class='item'></div><div class='item'></div><div class='item'></div>\
        <div class='subgrid' style='grid-column:2/-1'><div class='subitem'></div>\
        <div class='subitem'></div></div></div>\
        <div class='grid' style='width:400px;justify-content:space-between'>\
        <div class='item'></div><div class='item'></div><div class='item'></div>\
        <div class='subgrid' style='justify-content:center'><div class='subitem'></div>\
        <div class='subitem'></div><div class='subitem'></div></div></div>";
    let r = rects(html, ".subitem");
    let expected = [
        0.0, 150.0, 300.0, 15.0, 155.0, 295.0, 20.0, 150.0, 280.0, 40.0, 150.0, 260.0, 150.0,
        300.0, 0.0, 150.0, 300.0,
    ];
    assert_eq!(r.len(), expected.len());
    for (item, expected) in r.iter().zip(expected) {
        assert_close(item[0], expected);
        assert_close(item[2], 100.0);
    }
}

#[test]
fn subgrid_gap_difference_keeps_item_natural_size() {
    let html = "\
        <style>\
        body{margin:0}\
        .item{width:40px;box-sizing:border-box;border:solid 5px hotpink;line-height:0;\
        margin-top:3px;margin-bottom:5px}\
        .item i{display:inline-block;width:20px;height:20px;vertical-align:top}\
        .g{display:grid;grid-template-columns:100px 100px 100px 100px;\
        grid-template-rows:150px 150px 150px}\
        .outer{display:grid;grid-template:subgrid/subgrid;grid-column:1/span 2;\
        grid-row:1/span 3;margin-top:5px;margin-bottom:10px;border:solid black 5px;\
        padding-top:10px;padding-bottom:20px}\
        .inner{display:grid;gap:20px;grid-template:subgrid/subgrid;grid-column:1/span 2;\
        grid-row:1/span 2;margin-top:3px;margin-bottom:7px;border:solid black 5px;\
        padding-top:5px;padding-bottom:10px}\
        .first{align-self:baseline}\
        .last{align-self:last baseline}\
        </style>\
        <div class=\"g\"><div class=\"outer\"><div class=\"inner\">\
        <div class=\"item first\" id=\"i1\"><i></i><br><i></i></div>\
        <div class=\"item last\" id=\"i2\"><i></i><br><i></i></div>\
        </div>\
        <div class=\"item first\" id=\"i3\"><i></i><br><i></i></div>\
        <div class=\"item last\" id=\"i4\"><i></i><br><i></i></div>\
        </div></div>";
    let r = rects(html, "#i1, #i2, #i3, #i4");
    for item in &r {
        assert_close(item[2], 40.0);
        assert_close(item[3], 50.0);
    }
    assert_close(r[0][1], 36.0);
}

/// The measured pages had a 4px inline space; the test body font gives 6px, so word-spacing
/// restores the measured grid positions.
#[test]
fn subgrid_percentage_row_gap_uses_content_height() {
    let html = "\
        <style>\
        body{margin:0;word-spacing:-2px}\
        .g{display:inline-grid;vertical-align:top;margin-right:10px;border:1px solid}\
        .s{display:grid;grid-template-rows:subgrid;grid-row:span 2}\
        .i{display:block;width:20px;height:15px}\
        </style>\
        <div class=\"g\" id=\"g1\"><div class=\"s\" id=\"s1\"\
        style=\"row-gap:20%;border-bottom:40px solid\">\
        <div class=\"i\" id=\"a1\"></div><div class=\"i\" id=\"b1\"></div></div></div>\n\
        <div class=\"g\" id=\"g2\"><div class=\"s\" id=\"s2\" style=\"row-gap:20%\">\
        <div class=\"i\" id=\"a2\"></div><div class=\"i\" id=\"b2\"></div></div></div>\n\
        <div class=\"g\" id=\"g3\"><div class=\"s\" id=\"s3\" style=\"row-gap:20px\">\
        <div class=\"i\" id=\"a3\"></div><div class=\"i\" id=\"b3\"></div></div></div>\n\
        <div class=\"g\" id=\"g4\" style=\"height:100px\"><div class=\"s\" id=\"s4\"\
        style=\"row-gap:20%;height:100px\">\
        <div class=\"i\" id=\"a4\"></div><div class=\"i\" id=\"b4\"></div></div></div>";
    let r = rects(html, "#g1, #b1, #g3, #b3, #g4, #b4");
    for (index, expected) in [
        (1usize, [1.0, 19.0, 20.0, 15.0]),
        (3, [73.0, 36.0, 20.0, 15.0]),
        (5, [109.0, 61.0, 20.0, 15.0]),
    ] {
        for (actual, expected) in r[index].iter().zip(expected) {
            assert_close(*actual, expected);
        }
    }
    let html = "\
        <style>\
        body{margin:0;word-spacing:-2px}\
        .g{display:inline-grid;vertical-align:top;margin-right:10px;border:1px solid}\
        .s{display:grid}\
        .i{display:block;width:20px;height:15px}\
        </style>\
        <div class=\"g\" id=\"g1\"><div class=\"s\" id=\"s1\"\
        style=\"grid-template-columns:subgrid;grid-column:span 2;column-gap:20%\">\
        <div class=\"i\" id=\"a1\"></div><div class=\"i\" id=\"b1\"></div></div></div>\n\
        <div class=\"g\" id=\"g2\"><div class=\"s\" id=\"s2\"\
        style=\"grid-template-rows:subgrid;grid-row:span 2;row-gap:20%;height:100px\">\
        <div class=\"i\" id=\"a2\"></div><div class=\"i\" id=\"b2\"></div></div></div>\n\
        <div class=\"g\" id=\"g3\" style=\"row-gap:20px\"><div class=\"s\" id=\"s3\"\
        style=\"grid-template-rows:subgrid;grid-row:span 2;row-gap:20%\">\
        <div class=\"i\" id=\"a3\"></div><div class=\"i\" id=\"b3\"></div></div></div>";
    let r = rects(html, "#g3, #b3");
    for (actual, expected) in r[1].iter().zip([93.0, 19.0, 20.0, 15.0]) {
        assert_close(*actual, expected);
    }
}

#[test]
fn subgrid_column_flow_uses_inherited_row_count() {
    let html = "\
        <style>\
        body{margin:0}\
        .grid{display:inline-grid;vertical-align:top;margin-right:10px}\
        .s{display:grid;min-width:min-content}\
        .w{height:50px;width:100px}\
        </style>\
        <div class=\"grid\"><div class=\"s\" id=\"s1\"\
        style=\"grid-row:span 2;grid-auto-flow:column;grid-template-rows:subgrid\">\
        <div class=\"w\" id=\"a1\"></div><div class=\"w\" id=\"b1\"></div></div></div>\n\
        <div class=\"grid\"><div class=\"s\" id=\"s2\"\
        style=\"grid-row:span 3;grid-auto-flow:column;grid-template-rows:subgrid\">\
        <div class=\"w\" id=\"a2\"></div><div class=\"w\" id=\"b2\"></div>\
        <div class=\"w\" id=\"c2\"></div></div></div>\n\
        <div class=\"grid\"><div class=\"s\" id=\"s3\"\
        style=\"grid-row:span 2;grid-template-rows:subgrid\">\
        <div class=\"w\" id=\"a3\"></div><div class=\"w\" id=\"b3\"></div></div></div>\n\
        <div class=\"grid\"><div class=\"s\" id=\"s4\"\
        style=\"grid-row:span 1;grid-auto-flow:column;grid-template-rows:subgrid\">\
        <div class=\"w\" id=\"a4\"></div><div class=\"w\" id=\"b4\"></div></div></div>\n\
        <div class=\"grid\"><div class=\"s\" id=\"s5\"\
        style=\"grid-row:span 2;grid-auto-flow:column;grid-template-rows:subgrid\">\
        <div class=\"w\" id=\"a5\"></div><div class=\"w\" id=\"b5\"></div>\
        <div class=\"w\" id=\"c5\"></div></div></div>";
    let r = rects(html, "#s1, #b1, #s2, #s4, #s5, #c5");
    assert_close(r[0][2], 100.0);
    assert_close(r[0][3], 100.0);
    assert_close(r[1][0] - r[0][0], 0.0);
    assert_close(r[1][1] - r[0][1], 50.0);
    assert_close(r[2][2], 100.0);
    assert_close(r[2][3], 150.0);
    assert_close(r[3][2], 200.0);
    assert_close(r[3][3], 50.0);
    assert_close(r[4][2], 200.0);
    assert_close(r[4][3], 100.0);
    assert_close(r[5][0] - r[4][0], 100.0);
    assert_close(r[5][1] - r[4][1], 0.0);
}

#[test]
fn subgrid_min_content_width_resolves_percentage_columns_against_basis() {
    let html = "\
        <style>\
        body{margin:0}\
        .grid{display:grid;grid-template-rows:100px;width:800px}\
        .subgrid{display:grid;width:min-content;grid-template:subgrid / 20% 30%}\
        .w{width:100px;height:10px}\
        </style>\
        <div class=\"grid\"><div class=\"subgrid\" id=\"s\">\
        <div id=\"a\"><div class=\"w\"></div></div>\
        <div id=\"b\"><div class=\"w\"></div></div></div></div>";
    let r = rects(html, "#s, #a, #b");
    assert_close(r[0][2], 100.0);
    for (actual, expected) in r[1].iter().zip([0.0, 0.0, 40.0, 100.0]) {
        assert_close(*actual, expected);
    }
    for (actual, expected) in r[2].iter().zip([40.0, 0.0, 60.0, 100.0]) {
        assert_close(*actual, expected);
    }
    let html = "\
        <style>\
        body{margin:0}\
        .grid{display:grid;width:800px;margin-bottom:5px}\
        .subgrid{display:grid;grid-template-rows:subgrid}\
        .fix{width:10px;height:10px}\
        </style>\
        <div class=\"grid\"><div class=\"subgrid\" id=\"s5\"\
        style=\"width:min-content;grid-template-columns:50% auto\">\
        <div id=\"a5\"><div style=\"width:40px;height:10px\"></div></div>\
        <div id=\"b5\"><div class=\"fix\"></div></div></div></div>";
    let r = rects(html, "#s5, #a5, #b5");
    assert_close(r[0][2], 50.0);
    assert_close(r[1][2], 25.0);
    assert_close(r[2][2], 25.0);
    assert_close(r[2][0] - r[0][0], 25.0);
}

fn aspect_html() -> &'static str {
    "\
        <style>\
        body{margin:0}\
        .grid{display:inline-grid;grid-template-columns:auto;\
        grid-template-rows:100px;justify-content:start;margin-right:4px}\
        .grid.auto{grid-template-rows:auto}\
        .sg{display:grid;grid-template-columns:subgrid;grid-template-rows:subgrid}\
        .st{aspect-ratio:1/1;align-self:stretch}\
        .pc{aspect-ratio:1/1;height:100%}\
        .two{grid-template-columns:auto auto}\
        .rs{grid-column:2;width:10px;height:100px}\
        </style>\
        <div class=\"grid\" id=\"g1\"><div class=\"sg\" id=\"s1\">\
        <div class=\"st\" id=\"c1\"></div></div></div>\
        <div class=\"grid\" id=\"g2\"><div class=\"sg\" id=\"s2\">\
        <div class=\"pc\" id=\"c2\"></div></div></div>\
        <div class=\"grid two auto\" id=\"g3\"><div class=\"sg\" id=\"s3\">\
        <div class=\"st\" id=\"c3\"></div><div class=\"rs\" id=\"r3\"></div>\
        </div></div>\
        <div class=\"grid two\" id=\"g4\"><div id=\"c4\" class=\"st\"></div>\
        <div class=\"rs\" id=\"r4\"></div></div>"
}

#[test]
fn subgrid_stretched_aspect_ratio_transfers_row_size() {
    let html = aspect_html();
    let r = rects(html, "#g1, #s1, #c1");
    for item in &r {
        assert_close(item[2], 100.0);
        assert_close(item[3], 100.0);
    }
    let r = rects(html, "#g4, #c4");
    assert_close(r[0][2], 110.0);
    assert_close(r[0][3], 100.0);
    assert_close(r[1][2], 100.0);
    assert_close(r[1][3], 100.0);
    let html = "\
        <style>\
        body{margin:0}\
        .grid{display:inline-grid;grid-template-columns:auto;\
        grid-template-rows:100px;justify-content:start;margin-right:4px}\
        .grid.h50{grid-template-rows:50px}\
        .sg{display:grid;grid-template-columns:subgrid;grid-template-rows:subgrid}\
        .st{aspect-ratio:1/1;align-self:stretch}\
        .sp{aspect-ratio:1/1;align-self:start}\
        .hh{aspect-ratio:1/1;height:40px}\
        .ww{aspect-ratio:1/1;width:40px}\
        </style>\
        <div class=\"grid\" id=\"g1\"><div class=\"sg\" id=\"s1\">\
        <div class=\"sp\" id=\"c1\"></div></div></div>\
        <div class=\"grid\" id=\"g2\"><div class=\"sg\" id=\"s2\">\
        <div class=\"hh\" id=\"c2\"></div></div></div>\
        <div class=\"grid h50\" id=\"g3\"><div class=\"sg\" id=\"s3\">\
        <div class=\"st\" id=\"c3\"></div></div></div>\
        <div class=\"grid\" id=\"g4\"><div class=\"sg\" id=\"s4\">\
        <div class=\"ww\" id=\"c4\"></div></div></div>";
    let r = rects(html, "#g3, #s3, #c3");
    for item in &r {
        assert_close(item[2], 50.0);
        assert_close(item[3], 50.0);
    }
    let r = rects(html, "#g1");
    assert_close(r[0][2], 0.0);
}

#[test]
fn subgrid_areas_do_not_extend_inherited_tracks() {
    let html = "\
        <style>\
        body{margin:0}\
        .g{display:grid;grid-template-columns:50px 50px 50px 50px 50px 50px;\
        grid-template-rows:20px;margin-bottom:4px}\
        .s{display:grid;grid:auto/subgrid;background:#ddd}\
        .i{height:10px;background:red}\
        </style>\
        <div class=\"g\" id=\"g1\"><div class=\"s\" id=\"s1\"\
        style=\"grid-column:2/span 1;grid-template-areas:'. a a a a'\">\
        <div class=\"i\" id=\"c1\" style=\"grid-column:a-end\"></div></div></div>\
        <div class=\"g\" id=\"g2\"><div class=\"s\" id=\"s2\"\
        style=\"grid-column:2/span 2;grid-template-areas:'. a a a a'\">\
        <div class=\"i\" id=\"c2\" style=\"grid-column:a-end\"></div></div></div>\
        <div class=\"g\" id=\"g3\"><div class=\"s\" id=\"s3\"\
        style=\"grid-column:2/span 3;grid-template-areas:'. a a a a'\">\
        <div class=\"i\" id=\"c3\" style=\"grid-column:a-end\"></div></div></div>\
        <div class=\"g\" id=\"g4\"><div class=\"s\" id=\"s4\"\
        style=\"grid-column:2/span 4;grid-template-areas:'. a a a a'\">\
        <div class=\"i\" id=\"c4\" style=\"grid-column:a-end\"></div></div></div>\
        <div class=\"g\" id=\"g5\"><div class=\"s\" id=\"s5\"\
        style=\"grid-column:1/span 2;grid-template-areas:'. a a a a'\">\
        <div class=\"i\" id=\"c5\" style=\"grid-column:a-end\"></div></div></div>\
        <div class=\"g\" id=\"g6\"><div class=\"s\" id=\"s6\"\
        style=\"grid-column:2/span 2;grid-template-areas:'. a a a a'\">\
        <div class=\"i\" id=\"c6\" style=\"grid-column:a-start\"></div></div></div>";
    let r = rects(html, "#c1, #c2, #c3, #c4, #c5, #c6");
    let want = [
        [50.0, 0.0, 50.0, 10.0],
        [100.0, 24.0, 50.0, 10.0],
        [150.0, 48.0, 50.0, 10.0],
        [200.0, 72.0, 50.0, 10.0],
        [50.0, 96.0, 50.0, 10.0],
        [100.0, 120.0, 50.0, 10.0],
    ];
    for (got, expected) in r.iter().zip(want) {
        for (actual, expected) in got.iter().zip(expected) {
            assert_close(*actual, expected);
        }
    }
}

#[test]
fn subgrid_line_names_ignore_non_subgrid_axes() {
    let html = "\
        <style>\
        html,body{font:12px/1 monospace!important;padding:0;margin:0!important}\
        i{grid-row:1;counter-increment:i}\
        i::before{content:counter(i,decimal)}\
        x{background:silver}\
        </style>\
        <div id=\"d1\" style=\"display:grid; grid-template-columns: subgrid [a] [b] [c] [d];\">\
        <i></i><i></i><i></i><i></i><i></i><i></i><i></i><i></i><i></i><i></i>\
        <x id=\"x1\" style=\"grid-column: a / d\">x</x>\
        </div>";
    let r = rects(html, "#x1");
    assert_close(r[0][0], 79.27);
    assert_close(r[0][1], 12.0);
    assert_close(r[0][2], 79.27);
    assert_close(r[0][3], 12.0);
}

fn page_rects(html: &str, selector: &str) -> Vec<[f32; 4]> {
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

#[test]
fn nested_subgrid_gap_deltas_reach_descendants() {
    let html = r#"<!DOCTYPE HTML>
<html><head>
<meta charset="utf-8">
<style>
.wrapper {
  width: 100px;
  height: 100px;
  background: red;
}
.grid {
  display: inline-grid;
  grid: repeat(2, auto) / repeat(4, auto);
  background: red;
}
.subgrid {
  display: grid;
  grid-template: subgrid / subgrid;
  background: green;
  padding: 11px 3px 9px 7px;
}
</style>
</head>
<body>
<p>Test passes if there is a filled green square and <strong>no red</strong>.</p>
<div class="wrapper">
  <div class="grid">
    <div class="subgrid" id="outer" style="grid-column: span 4; grid-row: span 2; gap: 20px 10px">
      <div class="subgrid" id="inner" style="grid-column: span 2; grid-row: span 2">
        <div class="subgrid"></div>
        <div class="subgrid"></div>
        <div class="subgrid"></div>
        <div class="subgrid"></div>
      </div>
      <div class="subgrid" style="grid-column: span 2; grid-row: span 2">
        <div class="subgrid"></div>
        <div class="subgrid"></div>
        <div class="subgrid"></div>
        <div class="subgrid"></div>
      </div>
    </div>
  </div>
</div>
</body></html>"#;
    let r = page_rects(html, "#outer, #inner");
    for (actual, expected) in r[0].iter().zip([8.0, 54.0, 100.0, 100.0]) {
        assert_close(*actual, expected);
    }
    for (actual, expected) in r[1].iter().zip([15.0, 65.0, 40.0, 80.0]) {
        assert_close(*actual, expected);
    }
}

#[test]
fn subgrid_end_inset_stays_below_the_baseline() {
    let html = r#"<!DOCTYPE HTML><meta charset=utf-8><style>
html,body{margin:0}
.grid{display:grid;grid-template-columns:auto auto;grid-template-rows:auto auto;max-width:100px;place-items:baseline start}
.subgrid{display:grid;grid-template-rows:subgrid;grid-row:1/3;grid-column:2;padding-bottom:20px;place-items:inherit}
.first{height:48px;width:48px;grid-row:2}
.second{height:32px;width:32px;grid-row:2}
</style>
<div class="grid" id="g"><div class="first" id="f"></div><div class="subgrid" id="s"><div class="second" id="t"></div></div></div>"#;
    let r = page_rects(html, "#g, #s, #t");
    assert_close(r[0][2], 100.0);
    assert_close(r[0][3], 68.0);
    for (actual, expected) in r[1].iter().zip([58.0, 0.0, 32.0, 68.0]) {
        assert_close(*actual, expected);
    }
    for (actual, expected) in r[2].iter().zip([58.0, 16.0, 32.0, 32.0]) {
        assert_close(*actual, expected);
    }
}

#[test]
fn subgrid_item_keeps_frame_inset_in_inline_contribution() {
    let html = r#"<!DOCTYPE HTML><meta charset=utf-8><style>
html,body{margin:0}
.grid{display:grid;place-content:start}
.v{writing-mode:vertical-lr;direction:rtl}
</style>
<div class="grid" id="g1"><div class="v" id="s1" style="display:grid;grid:subgrid/subgrid;grid-column:1/span 2;grid-row:1/span 2;border:solid 2px"><div id="a1" style="width:10px;height:10px"></div></div></div>"#;
    let r = page_rects(html, "#s1, #a1");
    for (actual, expected) in r[0].iter().zip([0.0, 0.0, 14.0, 14.0]) {
        assert_close(*actual, expected);
    }
    for (actual, expected) in r[1].iter().zip([2.0, 2.0, 10.0, 10.0]) {
        assert_close(*actual, expected);
    }
}

#[test]
fn subgrid_inherited_rows_keep_inline_contribution() {
    let html = r#"<!DOCTYPE HTML><meta charset=utf-8><style>
html,body{margin:0}
.g{display:grid;grid-template-columns:auto auto;grid-template-rows:auto;justify-content:start}
.sg-both{display:grid;grid-template-columns:subgrid;grid-template-rows:subgrid}
.sg-col{display:grid;grid-template-columns:subgrid;grid-template-rows:auto}
.stretched{aspect-ratio:1/1;align-self:stretch}
.sizer{grid-column:2;width:10px;height:100px}
</style>
<div class="g" id="gC"><div class="sg-both" id="sC"><div class="stretched" id="aC"></div></div><div class="sizer" id="zC"></div></div>
<div class="g" id="gD"><div class="sg-col" id="sD"><div class="stretched" id="aD"></div></div><div class="sizer" id="zD"></div></div>"#;
    let r = page_rects(html, "#gC, #sC, #aC, #zC, #gD, #sD, #aD, #zD");
    assert_close(r[1][2], 0.0);
    assert_close(r[1][3], 100.0);
    assert_close(r[3][0] - r[0][0], 0.0);
    assert_close(r[5][2], 100.0);
    assert_close(r[5][3], 100.0);
    assert_close(r[6][2], 100.0);
    assert_close(r[6][3], 100.0);
    assert_close(r[7][0] - r[4][0], 100.0);
}

/// A subgrid with a gap of its own moves the lines inside it, so its items leave room there. Its
/// insets are at its own edges only, and one without items still takes them.
#[test]
fn only_lines_inside_a_subgrid_leave_room_for_its_gap() {
    const INSETS: &str = "padding:0 3px 0 7px";
    let subgrid = |column: &str, style: &str, content: &str| {
        format!(
            "<div class=s style='display:grid;grid-template-columns:subgrid;\
             grid-column:{column};{style}'>{content}</div>"
        )
    };
    let boxes = |gap: &str, content: &str| {
        let html = format!(
            "<div style='display:inline-grid;grid-template-columns:auto auto auto;gap:{gap}'>\
             {content}</div>"
        );
        let found = rects(&html, ".s, i");
        found.iter().map(|b| [b[0], b[2]]).collect::<Vec<_>>()
    };
    let item = "<i style='width:8px'></i>";
    let outer = format!("gap:10px;{INSETS}");
    let inner = format!("gap:20px;{INSETS}");
    let leaves = subgrid("span 1", INSETS, "") + &subgrid("span 2", INSETS, "");
    let nested = |column: &str, content: &str| subgrid(column, &inner, content);
    let cases: [(&str, String, &[[f32; 2]]); 7] = [
        ("0", String::new(), &[[0.0, 10.0]]),
        ("0", item.to_string(), &[[0.0, 23.0], [7.0, 8.0]]),
        ("0", leaves, &[[0.0, 40.0], [7.0, 10.0], [27.0, 10.0]]),
        ("0", nested("span 3", ""), &[[0.0, 20.0], [7.0, 10.0]]),
        (
            "0",
            nested("span 2", &item.repeat(2)),
            &[[0.0, 61.0], [7.0, 46.0], [14.0, 8.0], [42.0, 8.0]],
        ),
        (
            "0",
            nested("2/span 1", item),
            &[[0.0, 38.0], [12.0, 18.0], [19.0, 8.0]],
        ),
        ("20px", String::new(), &[[0.0, 50.0]]),
    ];
    for (gap, content, want) in cases {
        let got = boxes(gap, &subgrid("span 3", &outer, &content));
        assert_eq!(got.len(), want.len(), "{content}");
        for (got, want) in got.iter().zip(want) {
            let near = (got[0] - want[0]).abs() < 0.05 && (got[1] - want[1]).abs() < 0.05;
            assert!(near, "{content}: got {got:?}, want {want:?}");
        }
    }
}

/// The same holds for rows, where the gap of the subgrid is smaller than the outer one.
#[test]
fn a_smaller_row_gap_takes_room_from_both_sides_of_a_line() {
    let html = "<div style='display:grid;width:400px;row-gap:16px'>\
         <div style='grid-row:span 3;display:grid;grid-template-rows:subgrid;row-gap:0'>\
         <div style='height:100px'></div>\
         <div id=c style='grid-row:span 2;display:grid;grid-template-rows:subgrid;padding:16px'>\
         <div id=f style='height:66px'></div><div id=m style='height:5px'></div></div></div></div>";
    let got: Vec<[f32; 2]> = rects(html, "#c, #f, #m")
        .iter()
        .map(|b| [b[1], b[3]])
        .collect();
    assert_eq!(got, [[100.0, 106.0], [116.0, 66.0], [182.0, 5.0]]);
}
