// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Flex container sizing and the `stretch` keyword on block sizes.

use crate::DomHandle;

/// Rects of the `<i>` elements as `[x, y, width, height]`, relative to the page.
fn items(html: &str) -> Vec<[f32; 4]> {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0'>{html}"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all("i").expect("valid selector");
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
fn column_flex_line_respects_min_and_max_height() {
    let one = items(
        "<i style='display:flex;flex-direction:column;width:100px;min-height:100px'>\
         <i style='flex:1'></i></i>",
    );
    assert_eq!(one[1], [0.0, 0.0, 100.0, 100.0]);

    let two = items(
        "<i style='display:flex;flex-direction:column;width:100px;min-height:100px'>\
         <i style='flex:1'></i><i style='flex:1'></i></i>",
    );
    assert_eq!(two[1], [0.0, 0.0, 100.0, 50.0]);
    assert_eq!(two[2], [0.0, 50.0, 100.0, 50.0]);

    let max = items(
        "<i style='display:flex;flex-direction:column;width:100px;max-height:100px'>\
         <i style='flex:1;height:10px'></i></i>",
    );
    assert_eq!(max[0][3], 10.0);

    let fixed = items(
        "<i style='display:flex;flex-direction:column;width:100px;min-height:100px'>\
         <i style='flex:0 0 20px'></i></i>",
    );
    assert_eq!(fixed[0][3], 100.0);
    assert_eq!(fixed[1][3], 20.0);
}

#[test]
fn a_flex_container_contributes_its_own_width_to_a_shrink_to_fit_parent() {
    let rects = items(
        "<i style='display:inline-block'><i style='display:flex;width:50px;padding:13px'>\
         <i style='flex:1;min-width:0;height:10px'></i></i></i>",
    );
    assert_eq!(rects[0][2], 76.0);
}

#[test]
fn overflow_clip_keeps_the_automatic_minimum_size_of_a_flex_item() {
    let clip = items(
        "<i style='display:flex;width:50px'><i style='overflow:clip'>\
         <i style='display:block;width:100px;height:10px'></i></i></i>",
    );
    assert_eq!(clip[1][2], 100.0);

    let hidden = items(
        "<i style='display:flex;width:50px'><i style='overflow:hidden'>\
         <i style='display:block;width:100px;height:10px'></i></i></i>",
    );
    assert_eq!(hidden[1][2], 50.0);
}

#[test]
fn stretch_fills_a_definite_parent_height() {
    fn child_y_and_height(parent: &str, child: &str) -> (f32, f32) {
        let rects = items(&format!(
            "<i style='display:block;{parent}'><i style='display:block;{child}'></i></i>"
        ));
        (rects[1][1] - rects[0][1], rects[1][3])
    }
    let stretch = "height:stretch;margin:20px 0";
    assert_eq!(
        child_y_and_height("height:200px;width:100px;border-top:1px solid", stretch),
        (21.0, 180.0)
    );
    assert_eq!(
        child_y_and_height("height:200px;width:100px;overflow:hidden", stretch),
        (20.0, 160.0)
    );
    assert_eq!(
        child_y_and_height("height:200px;width:100px", stretch),
        (0.0, 200.0)
    );
    assert_eq!(
        child_y_and_height("height:200px;width:100px;padding:5px 0", stretch),
        (25.0, 160.0)
    );

    let auto = items(
        "<i style='display:block;width:100px'><i style='display:block;height:stretch;margin:20px 0'>\
         <i style='display:block;height:30px'></i></i></i>",
    );
    assert_eq!(auto[1][3], 30.0);
}

#[test]
fn stretch_bounds_follow_the_collapsing_margins() {
    let min = items(
        "<i style='display:block;height:200px;width:100px;border-top:1px solid'>\
         <i style='display:block;height:20px;min-height:stretch;margin:20px 0'></i></i>",
    );
    assert_eq!(min[1][3], 180.0);

    let max = items(
        "<i style='display:block;height:200px;width:100px;border-top:1px solid'>\
         <i style='display:block;height:900px;max-height:stretch;margin:20px 0'></i></i>",
    );
    assert_eq!(max[1][3], 180.0);
}

#[test]
fn stretch_inline_size_fills_the_parent_width() {
    let rects = items(
        "<i style='display:block;width:300px'>\
         <i style='display:block;width:stretch;height:20px;margin:0 20px'></i></i>",
    );
    assert_eq!(rects[1][2], 260.0);
}
