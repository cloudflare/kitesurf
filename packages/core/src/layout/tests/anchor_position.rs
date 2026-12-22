// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use std::time::{Duration, Instant};

use crate::DomHandle;

fn layout(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let id = dom.query_selector(selector).unwrap_or(-1);
    assert!(id > 0, "selector must match: {selector}");
    dom.test_get_inline_aware_rect(id as u32)
}

fn assert_rect(dom: &DomHandle, selector: &str, expected: (f32, f32, f32, f32)) {
    let actual = rect(dom, selector);
    let close = |a: f32, b: f32| (a - b).abs() < 1e-2;
    assert!(
        close(actual.0, expected.0)
            && close(actual.1, expected.1)
            && close(actual.2, expected.2)
            && close(actual.3, expected.3),
        "{selector}: expected {expected:?}, got {actual:?}"
    );
}

/// A 200x50 containing block holding an anchor at 40,10 sized 40x20.
fn case(target: &str) -> DomHandle {
    layout(&format!(
        "<!doctype html><style>body{{margin:0}}\
         #cb{{position:relative;width:200px;height:50px}}\
         #a{{position:absolute;left:40px;top:10px;width:40px;height:20px}}\
         #t{{position:absolute;{target}}}</style>\
         <div id=cb><div id=a style='anchor-name:--a'></div><div id=t></div></div>"
    ))
}

/// A 400x400 containing block holding an anchor at 100,100 sized 40x20.
fn pa_case(target: &str) -> DomHandle {
    layout(&format!(
        "<!doctype html><style>body{{margin:0}}\
         #cb{{position:relative;width:400px;height:400px}}\
         #a{{anchor-name:--a;position:absolute;left:100px;top:100px;width:40px;height:20px}}\
         #t{{position:absolute;position-anchor:--a;width:20px;height:10px;{target}}}</style>\
         <div id=cb><div id=a></div><div id=t></div></div>"
    ))
}

/// A 200x200 containing block holding a 40x40 anchor placed by `anchor` and a box styled by
/// `target`.
fn area_case(anchor: &str, target: &str) -> DomHandle {
    layout(&format!(
        "<!doctype html><style>body{{margin:0}}\
         #cb{{position:relative;width:200px;height:200px}}\
         #a{{anchor-name:--a;position:absolute;width:40px;height:40px;{anchor}}}\
         #t{{position:absolute;position-anchor:--a;{target}}}</style>\
         <div id=cb><div id=a></div><div id=t></div></div>"
    ))
}

/// t1, t2, t3, t4: `anchor-size()` in sizes and margins.
#[test]
fn anchor_size_in_sizes_and_margins() {
    let dom = case("width:anchor-size(--a width);height:4px");
    assert_rect(&dom, "#t", (0.0, 0.0, 40.0, 4.0));
    let dom = case("height:anchor-size(--a height);width:4px");
    assert_rect(&dom, "#t", (0.0, 0.0, 4.0, 20.0));
    let dom = case("width:anchor-size(--miss width,33px);height:4px");
    assert_rect(&dom, "#t", (0.0, 0.0, 33.0, 4.0));
    let dom = case("left:0;margin-left:anchor-size(--a width);width:5px;height:4px");
    assert_rect(&dom, "#t", (40.0, 0.0, 5.0, 4.0));
}

/// t5, t6, t7, t8, t9: `anchor()` in insets.
#[test]
fn anchor_function_in_insets() {
    let dom = case("left:anchor(--a right);width:5px;height:4px");
    assert_rect(&dom, "#t", (80.0, 0.0, 5.0, 4.0));
    let dom = case("top:anchor(--a bottom);left:0;width:5px;height:4px");
    assert_rect(&dom, "#t", (0.0, 30.0, 5.0, 4.0));
    let dom = case("right:anchor(--a left);width:5px;height:4px");
    assert_rect(&dom, "#t", (35.0, 0.0, 5.0, 4.0));
    let dom = case("left:anchor(--a 25%);width:5px;height:4px");
    assert_rect(&dom, "#t", (50.0, 0.0, 5.0, 4.0));
    let dom = case("left:anchor(--miss left);width:5px;height:4px");
    assert_rect(&dom, "#t", (0.0, 0.0, 5.0, 4.0));
}

/// t10, t11, t12, t13: which anchor is chosen.
#[test]
fn anchor_choice_follows_tree_order_layout_order_and_scope() {
    let dom = layout(
        "<!doctype html><style>body{margin:0}\
         #cb{position:relative;width:200px;height:50px}\
         .an{position:absolute;top:10px;width:40px;height:20px}\
         #t{position:absolute;left:anchor(--a right);width:5px;height:4px}</style>\
         <div id=cb>\
         <div class=an style='left:10px;width:20px;anchor-name:--a'></div>\
         <div class=an style='left:70px;width:30px;anchor-name:--a'></div>\
         <div id=t></div></div>",
    );
    assert_rect(&dom, "#t", (100.0, 0.0, 5.0, 4.0));

    let dom = layout(
        "<!doctype html><style>body{margin:0}\
         #cb{position:relative;width:200px;height:50px}\
         #a{position:absolute;left:40px;top:10px;width:40px;height:20px}\
         #t{position:absolute;left:anchor(--a right);width:5px;height:4px}</style>\
         <div id=cb><div id=t></div><div id=a style='anchor-name:--a'></div></div>",
    );
    assert_rect(&dom, "#t", (0.0, 0.0, 5.0, 4.0));

    let dom = layout(
        "<!doctype html><style>body{margin:0}\
         #cb{position:relative;width:200px;height:50px}\
         .inner{position:relative;height:50px}\
         #a{position:absolute;left:40px;top:10px;width:40px;height:20px}\
         #t{position:absolute;left:anchor(--a right);width:5px;height:4px}</style>\
         <div id=cb><div class=inner><div id=a style='anchor-name:--a'></div></div>\
         <div style='position:relative'><div id=t></div></div></div>",
    );
    assert_rect(&dom, "#t", (0.0, 50.0, 5.0, 4.0));

    let dom = layout(
        "<!doctype html><style>body{margin:0}\
         #cb{position:relative;width:200px;height:50px;anchor-scope:all}\
         #a{position:absolute;left:40px;top:10px;width:40px;height:20px}\
         #t{position:absolute;left:anchor(--a right);width:5px;height:4px}</style>\
         <div id=cb><div id=a style='anchor-name:--a'></div><div id=t></div></div>",
    );
    assert_rect(&dom, "#t", (80.0, 0.0, 5.0, 4.0));
}

/// t14 to t21: `position-area` and `anchor-center`.
#[test]
fn position_area_and_anchor_center_place_the_box() {
    let dom = case("position-anchor:--a;position-area:bottom right;width:8px;height:6px");
    assert_rect(&dom, "#t", (80.0, 30.0, 8.0, 6.0));
    let dom = case("position-anchor:--a;position-area:center center;width:8px;height:6px");
    assert_rect(&dom, "#t", (56.0, 17.0, 8.0, 6.0));
    let dom = case("position-anchor:--a;justify-self:anchor-center;width:8px;height:6px");
    assert_rect(&dom, "#t", (56.0, 0.0, 8.0, 6.0));
    let dom = case("position-anchor:--a;align-self:anchor-center;width:8px;height:6px");
    assert_rect(&dom, "#t", (0.0, 17.0, 8.0, 6.0));
    let dom = case(
        "position-anchor:--a;position-area:bottom right;inset:auto;margin:auto;\
         width:8px;height:6px",
    );
    assert_rect(&dom, "#t", (80.0, 30.0, 8.0, 6.0));
    let dom = case("position-area:bottom right;width:8px;height:6px");
    assert_rect(&dom, "#t", (0.0, 0.0, 8.0, 6.0));
    let dom = case("position-anchor:--a;position-area:top left;width:8px;height:6px");
    assert_rect(&dom, "#t", (32.0, 4.0, 8.0, 6.0));
    let dom = case("position-anchor:--a;position-area:span-all;width:8px;height:6px");
    assert_rect(&dom, "#t", (56.0, 17.0, 8.0, 6.0));
}

/// The `position-area` table measured on the 400x400 containing block.
#[test]
fn position_area_tracks_insets_and_alignment() {
    let dom = pa_case("position-area:bottom right");
    assert_rect(&dom, "#t", (140.0, 120.0, 20.0, 10.0));
    let dom = pa_case("position-area:center center");
    assert_rect(&dom, "#t", (110.0, 105.0, 20.0, 10.0));
    let dom = pa_case("position-area:top left");
    assert_rect(&dom, "#t", (80.0, 90.0, 20.0, 10.0));
    let dom = pa_case("position-area:span-all");
    assert_rect(&dom, "#t", (110.0, 105.0, 20.0, 10.0));
    let dom = pa_case("position-area:bottom");
    assert_rect(&dom, "#t", (110.0, 120.0, 20.0, 10.0));
    let dom = pa_case("position-area:span-bottom");
    assert_rect(&dom, "#t", (110.0, 100.0, 20.0, 10.0));
    let dom = pa_case("position-area:center center;inset:10px;width:auto;height:auto");
    assert_rect(&dom, "#t", (120.0, 110.0, 0.0, 0.0));
    let dom = pa_case("position-area:bottom right;inset:5px");
    assert_rect(&dom, "#t", (145.0, 125.0, 20.0, 10.0));
    let dom = pa_case("position-area:bottom right;right:5px;justify-self:end");
    assert_rect(&dom, "#t", (375.0, 120.0, 20.0, 10.0));
    let dom = pa_case("position-area:center center;left:5px;justify-self:start");
    assert_rect(&dom, "#t", (105.0, 105.0, 20.0, 10.0));
    let dom = pa_case("position-area:center center;left:5px");
    assert_rect(&dom, "#t", (105.0, 105.0, 20.0, 10.0));
    let dom = pa_case("position-area:bottom right;right:5px");
    assert_rect(&dom, "#t", (375.0, 120.0, 20.0, 10.0));
    let dom = pa_case("justify-self:anchor-center;inset:0");
    assert_rect(&dom, "#t", (110.0, 0.0, 20.0, 10.0));
}

/// A box that does not fit its `position-area` is shifted the least distance that keeps it
/// inside the containing block; a box that only overflows its area stays put.
#[test]
fn position_area_clamps_into_the_containing_block() {
    let dom = area_case(
        "left:150px;top:80px",
        "position-area:bottom right;width:60px;height:60px",
    );
    assert_rect(&dom, "#t", (140.0, 120.0, 60.0, 60.0));
    let dom = area_case(
        "left:10px;top:80px",
        "position-area:top left;width:40px;height:40px",
    );
    assert_rect(&dom, "#t", (0.0, 40.0, 40.0, 40.0));
    let dom = area_case(
        "left:150px;top:80px",
        "position-area:center center;width:60px;height:60px",
    );
    assert_rect(&dom, "#t", (140.0, 70.0, 60.0, 60.0));
}

/// In a `position-area` pair of axisless keywords the first sets the block axis and the
/// second the inline axis.
#[test]
fn position_area_axisless_pairs_take_their_position_axis() {
    let cases: [(&str, (f32, f32)); 6] = [
        ("center start", (60.0, 80.0)),
        ("start center", (100.0, 40.0)),
        ("center end", (140.0, 80.0)),
        ("end center", (100.0, 120.0)),
        ("top left", (60.0, 40.0)),
        ("center center", (100.0, 80.0)),
    ];
    for (area, (x, y)) in cases {
        let target = format!("position-area:{area};width:40px;height:40px");
        let dom = area_case("left:100px;top:80px", &target);
        let got = rect(&dom, "#t");
        let close = (got.0 - x).abs() < 1e-2 && (got.1 - y).abs() < 1e-2;
        assert!(close, "{area}: expected {x},{y}, got {:?}", (got.0, got.1));
    }
}

/// A script changing the anchor's width must move the box positioned against it.
#[test]
fn moving_an_anchor_moves_its_positioned_box_in_incremental_layout() {
    let page = |anchor_style: &str| {
        format!(
            "<!doctype html><style>body{{margin:0}}\
             #cb{{position:relative;width:200px;height:50px}}\
             #a{{position:absolute;left:10px;top:10px;width:40px;height:20px}}\
             #t{{position:absolute;left:anchor(--a right);top:anchor(--a bottom);\
             width:8px;height:6px}}</style>\
             <div id=cb><div id=a style='{anchor_style}'></div><div id=t></div></div>"
        )
    };
    let dom = layout(&page("anchor-name:--a"));
    let anchor = dom.query_selector("#a").unwrap_or(-1) as u32;
    let before = rect(&dom, "#t");
    assert_eq!(before, (50.0, 30.0, 8.0, 6.0));
    assert!(dom.set_attribute(anchor, "style", "anchor-name:--a;width:90px"));
    dom.resolve_layout();
    let after = rect(&dom, "#t");
    assert_eq!(after, (100.0, 30.0, 8.0, 6.0));

    let fresh = layout(&page("anchor-name:--a;width:90px"));
    let ids = dom.query_selector_all("*").unwrap_or_default();
    let fresh_ids = fresh.query_selector_all("*").unwrap_or_default();
    assert_eq!(ids.len(), fresh_ids.len());
    for (index, (a, b)) in ids.iter().zip(fresh_ids.iter()).enumerate() {
        let incremental = dom.test_get_inline_aware_rect(*a as u32);
        let full = fresh.test_get_inline_aware_rect(*b as u32);
        assert_eq!(
            incremental, full,
            "box {index} differs from a fresh document"
        );
    }
}

/// An anchor name is visible only to a box in the same tree scope: the document tree and a
/// shadow root each see their own names, not the other's.
#[test]
fn anchor_names_do_not_cross_tree_scopes() {
    let dom = DomHandle::new(
        "<!doctype html><style>body{margin:0}\
         .a{position:absolute;left:10px;top:20px;width:100px;height:50px}\
         .p{position:absolute;width:20px;height:5px}</style>\
         <div id=host></div>\
         <div class=a style='anchor-name:--doc'></div>\
         <div id=p1 class=p style='left:anchor(--doc end, 37px);top:0'></div>\
         <div id=p2 class=p style='left:anchor(--up end, 37px);top:0'></div>",
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    let host = dom.query_selector("#host").unwrap_or(-1) as u32;
    let root = dom.attach_shadow(host, "open") as u32;
    assert!(root > 0, "shadow root attaches");
    let html = "<style>\
         .a{position:absolute;left:10px;top:20px;width:100px;height:50px}\
         .p{position:absolute;width:20px;height:5px}</style>\
         <div class=a style='anchor-name:--up'></div>\
         <div id=p3 class=p style='left:anchor(--doc end, 37px);top:0'></div>\
         <div id=p4 class=p style='left:anchor(--up end, 37px);top:0'></div>";
    let ops = format!(r#"[{{"kind":"setInnerHtml","node":{root},"html":"{html}"}}]"#);
    dom.apply_ops(&ops).expect("shadow content parsed");
    dom.resolve_layout();

    let p1 = dom.query_selector("#p1").unwrap_or(-1) as u32;
    let p2 = dom.query_selector("#p2").unwrap_or(-1) as u32;
    let p3 = dom.query_selector_in_subtree(root, "#p3").unwrap_or(-1) as u32;
    let p4 = dom.query_selector_in_subtree(root, "#p4").unwrap_or(-1) as u32;
    for (id, expected) in [(p1, 110.0), (p2, 37.0), (p3, 37.0), (p4, 110.0)] {
        let x = dom.test_get_inline_aware_rect(id).0;
        assert!(
            (x - expected).abs() < 1e-2,
            "box {id}: expected x {expected}, got {x}"
        );
    }
}

/// 2,000 anchors and 2,000 positioned boxes finish layout in under three seconds.
#[test]
fn many_anchors_and_positioned_boxes_lay_out_quickly() {
    let mut html = String::from(
        "<!doctype html><style>body{margin:0}\
         .c{position:relative;height:10px}\
         .a{position:absolute;left:0;top:0;width:10px;height:10px}\
         .t{position:absolute;top:0;width:4px;height:2px}</style><div class=c>",
    );
    for index in 0..2000 {
        html.push_str(&format!(
            "<div class=a style='anchor-name:--a{index}'></div>\
             <div class=t style='left:anchor(--a{index} right);\
             width:anchor-size(--a{index} width)'></div>"
        ));
    }
    html.push_str("</div>");
    let dom = DomHandle::new(&html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.flush_styles();
    let start = Instant::now();
    dom.resolve_layout();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "layout of 2000 anchors took {elapsed:?}"
    );
    let target = dom.query_selector(".t").unwrap_or(-1) as u32;
    let rect = dom.test_get_inline_aware_rect(target);
    assert!((rect.0 - 10.0).abs() < 1e-2 && (rect.2 - 10.0).abs() < 1e-2);
}
