// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes placed beside floats, where Chrome 159 puts them.

use crate::DomHandle;

/// Border boxes of the elements with class `r`, in document order.
fn rects(html: &str) -> Vec<[f64; 4]> {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><style>body{{margin:8px}}</style><body>{html}"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all(".r").expect("valid selector");
    ids.iter()
        .map(|&id| {
            let node = dom.resolve_node_id(id as u32).expect("live element");
            let doc = dom.doc_for_test();
            let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.y, rect.width, rect.height].map(f64::from)
        })
        .collect()
}

const FLOAT: &str = "<div style='float:left;width:40px;height:50px'></div>";

#[test]
fn child_margin_collapsing_through_the_parent_moves_later_floats() {
    let rects = rects(
        "<div style='margin-top:5px'><div class=r style='margin-top:30px;height:20px'></div>\
         <div class=r style='float:left;width:50px;height:10px'></div></div>",
    );
    assert_eq!(rects, [[8.0, 30.0, 784.0, 20.0], [8.0, 50.0, 50.0, 10.0]]);
}

#[test]
fn formatting_context_moves_below_a_float_and_absorbs_its_margin() {
    let rects = rects(&format!(
        "{FLOAT}<div class=r style='overflow:hidden;margin-top:9px;width:760px;height:3px'></div>\
         <div class=r style='height:4px'></div>"
    ));
    assert_eq!(rects[0], [8.0, 58.0, 760.0, 3.0]);
    assert_eq!(rects[1], [8.0, 61.0, 784.0, 4.0]);
}

#[test]
fn formatting_context_margins_overlap_the_float() {
    let auto =
        format!("{FLOAT}<div class=r style='overflow:hidden;margin:0 30px;height:13px'></div>");
    assert_eq!(rects(&auto), [[48.0, 8.0, 714.0, 13.0]]);
    let wide = format!(
        "{FLOAT}<div class=r style='overflow:hidden;margin-left:60px;width:80px;height:9px'></div>"
    );
    assert_eq!(rects(&wide), [[68.0, 8.0, 80.0, 9.0]]);
}

#[test]
fn percentage_width_beside_a_float_uses_the_containing_block() {
    let html = format!("{FLOAT}<div class=r style='overflow:hidden;width:50%;height:13px'></div>");
    assert_eq!(rects(&html), [[48.0, 8.0, 392.0, 13.0]]);
}

#[test]
fn margin_that_moves_the_parent_also_moves_its_earlier_floats() {
    let html = format!(
        "{FLOAT}<div class=r style='overflow:hidden;margin-top:20px;height:13px'></div>\
         <div class=r style='clear:both;height:5px'></div>"
    );
    assert_eq!(
        rects(&html),
        [[48.0, 20.0, 744.0, 13.0], [8.0, 70.0, 784.0, 5.0]]
    );
}

#[test]
fn auto_margins_center_in_the_band_beside_a_float() {
    let html = format!(
        "{FLOAT}<div class=r style='overflow:hidden;width:100px;height:9px;margin:0 auto'></div>"
    );
    assert_eq!(rects(&html), [[370.0, 8.0, 100.0, 9.0]]);
}

#[test]
fn clearing_a_float_at_the_top_edge_ignores_the_cleared_margin() {
    let after = |before: &str, margin: &str| {
        rects(&format!(
            "{before}{FLOAT}<div class=r style='clear:left;margin-top:{margin};height:3px'></div>\
             <div class=r style='float:left;width:40px;height:50px'></div>"
        ))
    };
    let cleared = [[8.0, 58.0, 784.0, 3.0], [8.0, 61.0, 40.0, 50.0]];
    assert_eq!(after("", "19px"), cleared);
    assert_eq!(after("", "89px"), cleared);
    // A float that is no longer at the top edge clears only as far as it reaches.
    let settled = after("<div style='height:1px'></div>", "89px");
    assert_eq!(settled[0], [8.0, 98.0, 784.0, 3.0]);
}
