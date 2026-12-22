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
fn em_lengths_keep_the_computed_size() {
    let em = width("font-size:13.3333px;padding-left:1000em");
    let px = width("font-size:13.3333px;padding-left:13333.3px");
    assert!((em - px).abs() < 0.1, "{em} {px}");
}
