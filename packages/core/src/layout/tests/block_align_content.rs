// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Block children are placed as laid out, or held for `align-content` to shift first.

use crate::DomHandle;

fn rects(body: &str, selectors: &[&str]) -> Vec<(f32, f32, f32, f32)> {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0'>{body}</body>"),
        "https://example.com/",
    );
    dom.set_viewport(400, 600);
    dom.resolve_layout();
    selectors
        .iter()
        .map(|selector| {
            let id = dom.query_selector(selector).expect("query parses");
            assert!(id > 0, "selector must match: {selector}");
            dom.test_get_inline_aware_rect(id as u32)
        })
        .collect()
}

#[test]
fn align_content_shifts_children_floats_and_static_positions() {
    let body = |align: &str| {
        format!(
            "<div style='position:relative;height:200px;align-content:{align}'>\
             <div id=f style='float:left;width:20px;height:20px'></div>\
             <div id=c style='height:40px'></div>\
             <div><span id=a style='position:absolute'>a</span></div></div>"
        )
    };
    let start = rects(&body("normal"), &["#f", "#c", "#a"]);
    let center = rects(&body("center"), &["#f", "#c", "#a"]);
    // Only the 40px child is in-flow content: the float and the empty wrapper add no height.
    let shift = (200.0 - 40.0) / 2.0;
    for (index, name) in ["float", "child", "static position"].iter().enumerate() {
        assert_eq!(
            center[index].1 - start[index].1,
            shift,
            "{name} moves with the content"
        );
        assert_eq!(
            center[index].0, start[index].0,
            "{name} keeps its inline position"
        );
    }
}

#[test]
fn align_content_center_counts_floats_in_the_content_extent() {
    let body = "\
        <style>.t{height:50px;width:100px;margin-bottom:4px}.f{float:left;width:10px;height:20px}.b{margin-top:10px;width:100px}</style>\
        <div class='t' id='A' style='align-content:center'><div class='f' id='Af'></div></div>\
        <div class='t' id='B' style='align-content:center'><div class='f' id='Bf'></div><div class='b' id='Bb'><div class='f' id='Bf2'></div></div></div>\
        <div class='t' id='C' style='align-content:start'><div class='f' id='Cf'></div><div class='b' id='Cb'><div class='f' id='Cf2'></div></div></div>";
    let r = rects(body, &["#Af", "#Bf", "#Bb", "#Bf2", "#Cf", "#Cb", "#Cf2"]);
    for (index, name, expected_y) in [
        (0, "A float", 15.0),
        (1, "B float", 64.0),
        (2, "B block", 74.0),
        (3, "B inner float", 74.0),
        (4, "C float", 108.0),
        (5, "C block", 118.0),
        (6, "C inner float", 118.0),
    ] {
        assert_eq!(r[index].1, expected_y, "{name} y");
    }
}

#[test]
fn align_content_unsafe_moves_content_past_the_start_edge() {
    let cases = [
        ("start", 47.0),
        ("center", 47.0),
        ("end", 47.0),
        ("safe end", 47.0),
        ("flex-end", 47.0),
        ("unsafe end", 37.0),
        ("unsafe center", 42.0),
    ];
    for (align, expected_y) in cases {
        let html = format!(
            "<style>html,body{{margin:0}}\
             .w{{border:2px solid;padding:30px 0;width:200px}}\
             .t{{height:10px;margin:5px 0}}\
             .i{{margin-top:10px;height:0}}\
             .j{{height:10px}}</style>\
             <div class=w id=w><div class=t style='align-content:{align}'>\
             <div class=i id=i></div><div class=j></div></div></div>"
        );
        let r = rects(&html, &["#w", "#i"]);
        assert_eq!(r[0].3, 84.0, "{align}: wrapper height");
        assert_eq!(r[1].1 - r[0].1, expected_y, "{align}: child y");
    }
}

#[test]
fn last_baseline_collapses_margin() {
    let html = "<style>\
        html,body{margin:0;font:10px/1 monospace}\
        .w{border:solid 2px gray}\
        .t{height:50px;margin:5px 10px}\
        .i{margin-top:10px;height:10px}\
        </style>\
        <div class=w id=w1><div class=t id=t1 style='align-content:start'><div class=i id=i1></div></div></div>\
        <div class=w id=w2><div class=t id=t2 style='align-content:last baseline'><div class=i id=i2></div></div></div>";
    let r = rects(html, &["#w1", "#t1", "#i1", "#w2", "#t2", "#i2"]);
    assert_eq!(r[0].3, 64.0, "w1 height");
    assert_eq!(r[1].1, 7.0, "t1 y");
    assert_eq!(r[2].1, 17.0, "i1 y");
    assert_eq!(r[3].1, 64.0, "w2 y");
    assert_eq!(r[3].3, 69.0, "w2 height");
    assert_eq!(r[4].1 - r[3].1, 12.0, "t2 y");
    assert_eq!(r[5].1 - r[3].1, 12.0, "i2 y");
}

#[test]
fn an_absolute_box_anchors_inside_its_laid_out_ancestor() {
    let r = rects(
        "<div style='position:relative'><div id=gap style='height:30px'></div>\
         <div id=p style='margin-left:15px;padding-top:7px'><div style='height:5px'></div>\
         <span id=a style='position:absolute'>a</span></div></div>",
        &["#p", "#a"],
    );
    assert_eq!((r[1].0, r[1].1), (15.0, 30.0 + 7.0 + 5.0));
}

#[test]
fn a_button_centres_its_content_in_the_block_axis() {
    let line = "font:10px/10px Ahem;padding:0;border:0;width:90px;height:40px";
    for (style, content, want) in [
        ("", "display:block;height:12px", 14.0),
        ("padding:10px 0 2px", "display:block;height:10px", 19.0),
        ("height:4px", "display:block;height:10px", 0.0),
        (
            "height:auto;min-height:40px",
            "display:block;height:10px",
            15.0,
        ),
        ("display:block", "display:block;height:10px", 15.0),
        ("align-content:end", "display:block;height:10px", 15.0),
        ("", "display:block;margin:8px 0 2px;height:6px", 20.0),
        ("", "float:left;height:6px", 17.0),
        ("display:flex;align-items:start", "height:10px", 0.0),
        ("display:grid", "height:10px", 0.0),
    ] {
        let body = format!(
            "<button id=b style='{line};{style}'><span id=s style='width:8px;{content}'></span></button>"
        );
        let got = rects(&body, &["#b", "#s"]);
        assert!(
            (got[1].1 - got[0].1 - want).abs() < 0.05,
            "{style:?} {content:?}: {got:?}"
        );
    }
}
