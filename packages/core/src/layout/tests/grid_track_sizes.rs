// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The sizes that grid tracks take from their items and from the available space.

use crate::DomHandle;

/// Rects of the elements matching `selector` as `[x, y, width, height]`.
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

fn items(html: &str) -> Vec<[f32; 4]> {
    rects(html, "i")
}

fn widths(html: &str) -> Vec<f32> {
    items(html).iter().map(|rect| rect[2]).collect()
}

fn heights(html: &str) -> Vec<f32> {
    items(html).iter().map(|rect| rect[3]).collect()
}

fn w(width: f32, height: f32) -> String {
    format!("<div style='width:{width}px;height:{height}px'></div>")
}

#[test]
fn a_fixed_maximum_clamps_only_an_automatic_minimum() {
    let html = |child: &str| {
        format!(
            "<div style='display:grid;width:300px;grid-template-columns:minmax(auto,50px)'>{child}</div>"
        )
    };
    assert_eq!(
        widths(&html("<i style='min-width:100px'></i>")),
        vec![100.0]
    );
    assert_eq!(widths(&html("<i style='width:80px'></i>")), vec![80.0]);
    let content = format!("<i>{}</i><i></i>", w(100.0, 20.0));
    assert_eq!(widths(&html(&content))[1], 50.0);
    assert_eq!(widths(&html("<i style='padding:0 30px'></i>")), vec![60.0]);
}

#[test]
fn a_zero_fr_track_keeps_its_base_and_counts_as_used_space() {
    let html = format!(
        "<div style='display:grid;width:300px;grid-template-columns:0fr 1fr'>\
         <i>{}</i><i></i></div>",
        w(100.0, 20.0)
    );
    assert_eq!(widths(&html), vec![100.0, 200.0]);
    let html = format!(
        "<div style='display:grid;width:300px;grid-template-columns:minmax(0,0fr) 1fr;\
         grid-template-rows:auto auto'><i>{}</i><i></i><i></i><i></i></div>",
        w(100.0, 20.0)
    );
    assert_eq!(&widths(&html)[2..], &[0.0, 300.0]);
    let html = "<div style='display:grid;width:300px;grid-template-columns:.3fr .2fr'>\
                <i></i><i></i></div>";
    assert_eq!(widths(html), vec![90.0, 60.0]);
}

#[test]
fn flexible_rows_share_the_intrinsic_fraction() {
    let html = |extra: &str| {
        format!(
            "<div style='display:grid;{extra}grid-template-rows:1fr 2fr;width:40px'>\
             <i>{}</i><i>{}</i></div>",
            w(20.0, 20.0),
            w(20.0, 10.0)
        )
    };
    assert_eq!(heights(&html("")), vec![20.0, 40.0]);
    assert_eq!(heights(&html("min-height:90px;")), vec![30.0, 60.0]);
    assert_eq!(heights(&html("max-height:30px;")), vec![20.0, 10.0]);
}

#[test]
fn percentage_rows_resolve_against_the_auto_height() {
    let html = format!(
        "<div id=g style='display:grid;width:40px;grid-template-rows:50% 50%'>\
         <i>{}</i><i>{}</i></div>",
        w(40.0, 40.0),
        w(40.0, 20.0)
    );
    assert_eq!(rects(&html, "#g")[0][3], 60.0);
    assert_eq!(heights(&html), vec![30.0, 30.0]);
}

#[test]
fn percentage_rows_and_gap_use_the_auto_height() {
    let html = format!(
        "<div id=g style='display:grid;width:40px;grid-template-rows:25% auto;row-gap:10%'>\
         <i>{}</i><i>{}</i></div>",
        w(40.0, 40.0),
        w(40.0, 20.0)
    );
    assert_eq!(rects(&html, "#g")[0][3], 60.0);
    let all = items(&html);
    assert_eq!(all[0][3], 15.0);
    assert_eq!(all[1][3], 39.0);
    assert_eq!(all[1][1], 21.0);
}

#[test]
fn existing_track_sizes_do_not_change() {
    let html = "<div style='display:grid;width:300px;grid-template-columns:1fr 2fr'>\
                <i></i><i></i></div>";
    assert_eq!(widths(html), vec![100.0, 200.0]);
    let html = "<div style='display:grid;height:200px;grid-template-rows:50% 50%'>\
                <i></i><i></i></div>";
    assert_eq!(heights(html), vec![100.0, 100.0]);
    let html = format!(
        "<div style='display:grid;width:300px;grid-template-columns:minmax(auto,100px)'>\
         <i>{}</i></div>",
        w(40.0, 20.0)
    );
    assert_eq!(widths(&html), vec![100.0]);
}

#[test]
fn an_aspect_ratio_height_grows_with_visible_overflow_content() {
    let html = |style: &str, item_height: f32| {
        format!(
            "<div id=g style='display:grid;width:100px;aspect-ratio:2;max-width:50px;\
             align-content:center;{style}'>\
             <div id=i style='width:100px;height:{item_height}px'></div></div>"
        )
    };
    let size = |style: &str, height: f32| {
        let rect = rects(&html(style, height), "#g")[0];
        (rect[2], rect[3])
    };
    assert_eq!(size("", 100.0), (50.0, 100.0));
    assert_eq!(size("overflow:hidden;", 100.0), (50.0, 25.0));
    assert_eq!(size("", 10.0), (50.0, 25.0));
}
