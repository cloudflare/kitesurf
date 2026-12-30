// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text is shaped at whole hundredths of a pixel, rounded down.

use crate::DomHandle;

fn width(style: &str) -> f32 {
    let html = format!(
        "<!DOCTYPE html><style>span{{position:absolute;white-space:pre;font-family:monospace}}\
         </style><span id=s style='{style}'>{}</span>",
        "x".repeat(500)
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector("#s").expect("selector") as u32;
    dom.test_get_inline_aware_rect(id).2
}

#[test]
fn text_uses_hundredths_of_a_pixel_rounded_down() {
    assert_eq!(width("font-size:13.3333px"), width("font-size:13.33px"));
    assert!(width("font-size:13.4px") > width("font-size:13.3333px"));
}

#[test]
fn font_size_adjust_scales_the_used_size_by_the_x_height_ratio() {
    let html = "<!DOCTYPE html><style>body{margin:0;font:16px/20px monospace}\
        .c{width:160px;display:flow-root}span{display:inline-block}</style>\
        <div class=c id=c1 style='font-size-adjust:0.5'><span id=s1>alpha beta</span></div>\
        <div class=c id=c2 style='font-size-adjust:0.2'><span id=s2>alpha beta</span></div>\
        <div class=c id=c3 style='font-size-adjust:0.9'><span id=s3>alpha beta</span></div>\
        <div class=c id=c4 style='font-size-adjust:from-font'><span id=s4>alpha beta</span></div>\
        <div class=c id=c5 style='font-size-adjust:none'><span id=s5>alpha beta</span></div>";
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let rect = |id: &str| {
        let node = dom.query_selector(&format!("#{id}")).expect("selector") as u32;
        dom.test_get_inline_aware_rect(node)
    };
    assert!((rect("s1").2 - 89.53).abs() < 0.6, "0.5: {}", rect("s1").2);
    assert!((rect("s2").2 - 35.83).abs() < 0.6, "0.2: {}", rect("s2").2);
    assert!(
        (rect("c3").3 - 40.0).abs() < 0.6,
        "0.9 wraps: {}",
        rect("c3").3
    );
    assert!(
        (rect("s4").2 - 96.0).abs() < 0.6,
        "from-font: {}",
        rect("s4").2
    );
    assert!((rect("s5").2 - 96.0).abs() < 0.6, "none: {}", rect("s5").2);
}

#[test]
fn em_lengths_keep_the_computed_size() {
    let em = width("font-size:13.3333px;padding-left:1000em");
    let px = width("font-size:13.3333px;padding-left:13333.3px");
    assert!((em - px).abs() < 0.1, "{em} {px}");
}
