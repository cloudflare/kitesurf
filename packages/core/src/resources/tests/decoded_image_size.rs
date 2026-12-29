// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A decoded picture keeps the dimensions of its header as its natural size.

use crate::DomHandle;

fn png(width: u32, height: u32) -> Vec<u8> {
    let rgba = vec![0u8; (width * height * 4) as usize];
    crate::paint::png_fast::encode_png_rgba(&rgba, width, height).expect("the PNG encodes")
}

#[test]
fn a_downscaled_decode_keeps_the_header_as_its_natural_size() {
    for (width, height) in [(1200, 800), (100, 50)] {
        let dom = DomHandle::new(
            "<!doctype html><style>body{margin:0}img{display:block}</style>\
             <img id=a src=/a.png>",
            "https://test.example/",
        );
        dom.set_viewport(1400, 1000);
        dom.resolve_layout();
        assert!(dom.deliver_resource(1, png(width, height)));
        dom.resolve_layout();
        let img = dom.query_selector("#a").expect("query") as u32;
        assert_eq!(dom.image_natural_size(img), [width, height]);
        let (_, _, w, h) = dom.test_get_inline_aware_rect(img);
        assert!(
            (w - width as f32).abs() < 0.05 && (h - height as f32).abs() < 0.05,
            "{width}x{height}: laid out {w}x{h}"
        );
    }
}
