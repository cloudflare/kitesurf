// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Flex item minimum sizes, min-content widths, vertical containers and baseline.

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

#[test]
fn the_automatic_minimum_is_the_content_not_the_width() {
    let width = |style: &str| {
        let html = format!(
            "<div style=\"display:flex;width:50px\">\
             <b style=\"{style};height:10px\">\
             <i style=\"display:block;width:80px;height:10px\"></i></b></div>"
        );
        rects(&html, "b")[0][2]
    };
    assert_eq!(width("width:200px"), 80.0);
    assert_eq!(width("width:40px"), 40.0);
    assert_eq!(width("width:200px;min-width:100px"), 100.0);
    assert_eq!(width("width:200px;max-width:60px"), 60.0);
    assert_eq!(width("width:200px;overflow:hidden"), 50.0);
}

#[test]
fn a_min_content_width_is_the_flex_base_size() {
    let page = |items: &str| {
        format!(
            "<style>u{{display:inline-block;width:10px;height:10px}}</style>\
             <div style=\"display:flex;font:10px/1 monospace\">\
             <b style=\"width:min-content\">{items}</b></div>"
        )
    };
    let spaced = page("<u></u> <u></u> <u></u>");
    assert_eq!(rects(&spaced, "b")[0][2], 10.0);
    let joined = page("<u></u><u></u><u></u>");
    assert_eq!(rects(&joined, "b")[0][2], 10.0);
}

#[test]
fn a_vertical_flex_container_uses_its_own_axes() {
    let vertical =
        "<div style=\"display:flex;border:5px solid;writing-mode:vertical-rl;width:50px\">\
        <b style=\"width:100px;height:20px\"></b></div>";
    assert_eq!(rects(vertical, "div")[0], [0.0, 0.0, 60.0, 30.0]);
    assert_eq!(rects(vertical, "b")[0], [-45.0, 5.0, 100.0, 20.0]);

    let bounded = "<section style=\"width:400px\">\
        <div style=\"display:flex;border:5px solid;writing-mode:vertical-rl;height:50px\">\
        <b style=\"width:100px;height:20px\"></b></div></section>";
    assert_eq!(rects(bounded, "div")[0][3], 60.0);
    let item = rects(bounded, "b")[0];
    assert_eq!([item[2], item[3]], [100.0, 20.0]);

    let horizontal = "<div style=\"display:flex;border:5px solid;width:50px\">\
        <b style=\"width:20px;height:100px\"></b></div>";
    assert_eq!(rects(horizontal, "div")[0], [0.0, 0.0, 60.0, 110.0]);
}

#[test]
fn the_first_baseline_comes_from_a_baseline_aligned_item() {
    let gap = |items: &str| {
        let html = format!(
            "<style>span{{display:inline-flex;height:50px}}b{{width:20px;height:22px}}\
             u{{display:inline-block;width:0;height:0}}</style>\
             <div style=\"font:16px/20px monospace\">X<span>{items}</span><u></u></div>"
        );
        rects(&html, "u")[0][1] - rects(&html, "span")[0][1]
    };
    assert_eq!(
        gap("<b style=\"align-self:flex-end\"></b>\
             <b style=\"align-self:baseline;margin-top:15px\"></b>\
             <b style=\"align-self:flex-start\"></b>"),
        37.0
    );
    assert_eq!(gap("<b style=\"align-self:flex-end\"></b><b></b>"), 50.0);
}

#[test]
fn a_grid_item_may_shrink_to_its_content_below_its_width() {
    let html = "<div style=\"display:flex;width:60px\">\
        <b style=\"display:grid;width:200px\"><u style=\"width:40px\"></u></b>\
        <i style=\"width:10px;flex:none\"></i></div>";
    assert_eq!(rects(html, "b")[0][2], 50.0);
}

#[test]
fn a_vertical_flex_item_takes_its_block_size_from_its_width() {
    let page = |align: &str| {
        format!(
            "<style>#f{{display:inline-flex;flex-direction:column;writing-mode:vertical-rl;\
             border:5px solid;height:50px}}\
             #o{{border:1px solid;overflow:auto;min-width:0;min-height:0}}\
             #i{{width:20px;height:100px}}</style>\
             <div id=f><div id=o style=\"{align}\"><div id=i></div></div></div>"
        )
    };
    let baseline = page("align-self:baseline");
    assert_eq!(rects(&baseline, "#f")[0][2], 32.0);
    assert_eq!(rects(&baseline, "#f")[0][3], 60.0);
    assert_eq!(rects(&baseline, "#o")[0][2], 22.0);
    assert_eq!(rects(&baseline, "#o")[0][3], 102.0);
    let stretched = page("");
    assert_eq!(rects(&stretched, "#f")[0][2], 32.0);
    assert_eq!(rects(&stretched, "#f")[0][3], 60.0);
    assert_eq!(rects(&stretched, "#o")[0][2], 22.0);
    assert_eq!(rects(&stretched, "#o")[0][3], 50.0);
}

#[test]
fn a_vertical_row_flex_item_takes_its_cross_size_from_its_width() {
    let page = |align: &str| {
        format!(
            "<style>#f{{display:inline-flex;flex-direction:row;writing-mode:vertical-rl;\
             border:5px solid;width:50px}}\
             #o{{border:1px solid;overflow:auto;min-width:0;min-height:0}}\
             #i{{width:100px;height:20px}}</style>\
             <div id=f><div id=o style=\"{align}\"><div id=i></div></div></div>"
        )
    };
    let baseline = page("align-self:baseline");
    assert_eq!(rects(&baseline, "#o")[0][2], 102.0);
    assert_eq!(rects(&baseline, "#o")[0][3], 22.0);
    let stretched = page("");
    assert_eq!(rects(&stretched, "#o")[0][2], 50.0);
    assert_eq!(rects(&stretched, "#o")[0][3], 22.0);
}

#[test]
fn an_auto_cross_margin_takes_an_item_out_of_baseline_alignment() {
    let marker_y = |margin: &str| {
        let html = format!(
            "<div id=w style=\"line-height:0\">\
             <span style=\"display:inline-flex;height:40px\">\
             <i style=\"width:10px;height:12px\"></i>\
             <i id=b style=\"width:10px;height:20px;align-self:baseline;{margin}\"></i>\
             </span>\
             <b id=m style=\"display:inline-block;width:0;height:0\"></b></div>"
        );
        rects(&html, "#m")[0][1]
    };
    assert_eq!(marker_y("margin-top:auto"), 12.0);
    assert_eq!(marker_y("margin-top:10px"), 30.0);
}

#[test]
fn a_grid_flex_item_takes_its_intrinsic_width() {
    let width = |track: &str, flex: &str| {
        let html = format!(
            "<div style=\"display:flex;width:300px\">\
             <b style=\"display:grid;grid-template-columns:{track};{flex}\">\
             <u style=\"width:40px;height:10px\"></u></b></div>"
        );
        rects(&html, "b")[0][2]
    };
    for (track, flex, want) in [
        ("100px", "flex:none", 100.0),
        ("100px", "flex:1", 300.0),
        ("auto", "flex:none", 40.0),
        ("1fr", "flex:none", 40.0),
        ("minmax(50px,100px)", "flex:none", 100.0),
        ("repeat(2,100px)", "flex:none", 200.0),
        ("100px", "flex:1;min-width:0", 300.0),
    ] {
        assert_eq!(width(track, flex), want, "{track} {flex}");
    }
    let nested = "<div style=\"display:flex;width:300px\"><b style=\"display:flex;flex:1\">\
        <i style=\"display:grid;grid-template-columns:100px;flex:1\"><u style=\"height:10px\"></u></i></b></div>";
    assert_eq!(rects(nested, "i")[0][2], 300.0);
}
