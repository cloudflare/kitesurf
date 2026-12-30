// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Vertical text advances and orthogonal static positions for out-of-flow boxes.

use crate::DomHandle;
use std::time::{Duration, Instant};

fn rect(html: &str, selector: &str) -> (f32, f32, f32, f32) {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector(selector).expect("valid selector");
    assert!(id > 0, "selector must match: {selector}");
    dom.test_get_inline_aware_rect(id as u32)
}

#[test]
fn vertical_inline_block_advances_by_horizontal_metrics() {
    let html = "<!DOCTYPE html><body style='margin:0;font:20px/30px monospace'>\
                <i id='v' style='writing-mode:vertical-lr;display:inline-block'>First item</i>\
                <i id='h' style='display:inline-block'>First item</i>";
    let (_, _, vw, vh) = rect(html, "#v");
    let (_, _, hw, _) = rect(html, "#h");
    assert!(
        (vh - hw).abs() < 0.6,
        "vertical height {vh} vs horizontal width {hw}"
    );
    assert!(
        (vw - 30.0).abs() < 0.6,
        "vertical width {vw} should be the line height"
    );
}

#[test]
fn vertical_grid_swaps_parent_offsets_for_horizontal_child() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
                .c{display:grid;writing-mode:vertical-rl;padding:2px 1px;border:1px solid black;\
                width:30px;height:22px;grid:2px 20px 2px/3px 14px 3px;margin:10px 0 0 50px}\
                .c>*{position:absolute;grid-area:2/2/3/3;width:6px;height:8px;background:teal}\
                </style><div class=c id=c><i id=i style='align-self:normal'></i></div>";
    let (cx, cy, _, _) = rect(html, "#c");
    let (ix, iy, _, _) = rect(html, "#i");
    assert!(
        (cx - 50.0).abs() < 0.6 && (cy - 10.0).abs() < 0.6,
        "container at {cx},{cy}"
    );
    assert!(
        ((ix - cx) - 26.0).abs() < 0.6 && ((iy - cy) - 3.0).abs() < 0.6,
        "item offset {},{}",
        ix - cx,
        iy - cy
    );
}

#[test]
fn vertical_grid_static_position_subtracts_child_size() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
                .g{display:grid;grid:25px 50px/100px 60px;padding:6px 3px 9px 12px;\
                border:solid;border-width:8px 2px 4px 6px;inline-size:200px;block-size:100px;\
                position:relative;writing-mode:vertical-rl}\
                .g>*{position:absolute}.n{position:static!important}.k{width:20px;height:100px}\
                </style><div class=g id=g><div id=ref class=n style='grid-column:1/2;grid-row:1/2'>\
                </div><i id=i style='grid-column:1/2;grid-row:1/2'><div class=k></div></i></div>";
    let (x, y, w, h) = rect(html, "#i");
    assert!(
        (x - 98.0).abs() < 0.6 && (y - 14.0).abs() < 0.6,
        "item at {x},{y}"
    );
    assert!(
        (w - 20.0).abs() < 0.6 && (h - 100.0).abs() < 0.6,
        "item size {w}x{h}"
    );
}

#[test]
fn horizontal_grid_keeps_same_orientation_offsets() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
                .c{display:grid;padding:2px 1px;border:1px solid black;\
                width:30px;height:22px;grid:2px 20px 2px/3px 14px 3px;margin:48px 0 0 50px}\
                .c>*{position:absolute;grid-area:2/2/3/3;width:6px;height:8px;background:teal}\
                </style><div class=c id=c><i id=i style='align-self:normal'></i></div>";
    let (cx, cy, _, _) = rect(html, "#c");
    let (ix, iy, _, _) = rect(html, "#i");
    assert!(
        (cx - 50.0).abs() < 0.6 && (cy - 48.0).abs() < 0.6,
        "container at {cx},{cy}"
    );
    assert!(
        ((ix - cx) - 2.0).abs() < 0.6 && ((iy - cy) - 3.0).abs() < 0.6,
        "item offset {},{}",
        ix - cx,
        iy - cy
    );
}

/// Size of the border box of `#v`, which `rect` replaces by the extent of its text.
fn border_box(html: &str) -> (f32, f32) {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector("#v").expect("valid selector");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    let doc = dom.doc_for_test();
    let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
    (rect.width, rect.height)
}

#[test]
fn a_vertical_block_takes_its_inline_size_from_its_height() {
    let size = |style: &str| {
        let html = format!(
            "<!DOCTYPE html><body style='margin:0'><div id=v style='writing-mode:vertical-lr;\
             width:200px;{style}'><i style='display:inline-block;width:20px;height:30px'></i></div>"
        );
        border_box(&html)
    };
    assert_eq!(size(""), (200.0, 30.0));
    assert_eq!(size("height:50px"), (200.0, 50.0));
    assert_eq!(size("min-height:100px"), (200.0, 100.0));
    assert_eq!(size("max-height:20px"), (200.0, 20.0));
}

#[test]
fn an_overflowing_grid_item_carries_the_baseline_out_of_the_grid() {
    let html = |align: &str| {
        format!(
            "<!DOCTYPE html><body style='margin:0'><div id=v><i style='display:inline-grid;\
             grid-template-rows:100px;width:100px;vertical-align:{align}'>\
             <b style='height:200px'></b></i></div>"
        )
    };
    assert!(border_box(&html("baseline")).1 > 200.0);
    assert_eq!(border_box(&html("top")).1, 100.0);
}

#[test]
fn inline_abs_static_position_follows_the_visual_boundary() {
    let html = "<!DOCTYPE html><style>\
        html,body{margin:0}\
        body{writing-mode:vertical-lr}\
        .c{position:relative;height:400px;width:100px;direction:rtl}\
        .ltr{direction:ltr}\
        .b{display:inline-block;width:16px;height:48px;background:blue}\
        .abs{position:absolute;display:inline;width:16px;height:80px;background:red}\
        </style>\
        <div class=c id=c1><span style='unicode-bidi:bidi-override;direction:ltr'>\
        <span class=b id=a></span><div class='abs' id=x></div>\
        <span class=b id=r style='height:80px'></span></span></div>\
        <div class='c ltr' id=c2><span style='unicode-bidi:bidi-override;direction:rtl'>\
        <span class=b id=a2></span><div class='abs' id=x2></div>\
        <span class=b id=r2 style='height:80px'></span></span></div>";
    let a = rect(html, "#a");
    let x = rect(html, "#x");
    let r = rect(html, "#r");
    assert_eq!(a.1, 272.0, "first inline-block top");
    assert_eq!(
        (x.0, x.1, x.2, x.3),
        (0.0, 320.0, 16.0, 80.0),
        "abs box at the visual boundary"
    );
    assert_eq!(r.1, 320.0, "following inline-block top");
    let a2 = rect(html, "#a2");
    let x2 = rect(html, "#x2");
    assert_eq!(
        x2.1 + x2.3,
        a2.1,
        "abs bottom at the boundary with the following block"
    );
}

#[test]
fn inline_relative_inset_uses_the_line_axes() {
    let html = "<!DOCTYPE html><style>\
        html,body{margin:0}\
        body{writing-mode:vertical-lr}\
        .c{position:relative;width:100px;height:200px;font-size:0;line-height:0}\
        .rtl{direction:rtl}\
        .b{display:inline-block;width:16px;height:20px}\
        </style>\
        <div class=c id=c1><span style='position:relative;inset-inline-start:2px'><span class=b id=b1></span></span></div>\
        <div class=c id=c2><span style='position:relative;inset-block-start:2px'><span class=b id=b2></span></span></div>\
        <div class='c rtl' id=c3><span style='position:relative;inset-block-start:2px;inset-inline-start:2px'><span class=b id=b3></span></span></div>\
        <div class='c rtl' id=c4><span style='position:relative'><span class=b id=b4></span></span></div>";
    let b1 = rect(html, "#b1");
    let b2 = rect(html, "#b2");
    assert_eq!((b1.0, b1.1), (0.0, 2.0), "inline-start inset moves down");
    assert_eq!((b2.0, b2.1), (102.0, 0.0), "block-start inset moves right");
    let c3 = rect(html, "#c3");
    let b3 = rect(html, "#b3");
    let c4 = rect(html, "#c4");
    let b4 = rect(html, "#b4");
    assert_eq!(
        ((b3.0 - c3.0) - (b4.0 - c4.0), (b3.1 - c3.1) - (b4.1 - c4.1)),
        (2.0, -2.0),
        "rtl insets move right and up"
    );
}

#[test]
fn many_inline_absolute_boxes_stay_fast() {
    let items = "<i style='position:absolute'></i>".repeat(5000);
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}div{{white-space:nowrap}}</style>\
         <div id=line>a{items}b</div>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    let start = Instant::now();
    dom.resolve_layout();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "5000 absolute inlines took {elapsed:?}"
    );
}

/// The start edge of a vertical-rl box is its right side, whatever kind of box it is.
#[test]
fn an_absolute_box_starts_at_the_right_of_a_vertical_rl_container() {
    let cases = [
        ("", "", "", 44.0, 0.0),
        ("", "float:left", "", 44.0, 0.0),
        ("<b></b><br>", "float:left", "", 44.0, 30.0),
        ("<b></b>", "display:inline-block", "", 64.0, 0.0),
        ("", "", "writing-mode:horizontal-tb", 44.0, 0.0),
        ("", "position:relative", "", 44.0, 0.0),
    ];
    for (before, container, child, x, y) in cases {
        let html = format!(
            "<!DOCTYPE html><style>body{{margin:0;font-size:0;line-height:20px}}\
             i{{display:block;width:50px;height:30px;writing-mode:vertical-rl}}\
             s{{position:absolute;width:6px;height:8px}}\
             b{{display:inline-block;width:20px;height:20px}}</style>\
             {before}<i style='{container}'><s style='{child}'></s></i>"
        );
        let got = rect(&html, "s");
        assert_eq!(got, (x, y, 6.0, 8.0), "{before} {container} {child}");
    }
}
