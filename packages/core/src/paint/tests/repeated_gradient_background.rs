// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A gradient repeated at a tiny tile size needs more tiles than paint draws one at a time,
//! so the layer must still reach the far edges as a single repeated image fill.

use crate::paint::scene_decode::{decode, StatsVisitor};
use crate::DomHandle;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;

fn draws(style: &str) -> StatsVisitor {
    let html = format!("<!doctype html><style>html,body{{margin:0}}{style}</style><div></div>");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    dom.pump_resource_messages();
    dom.resolve_layout();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let mut stats = StatsVisitor::default();
    decode(&scene, &mut stats).expect("the scene decodes");
    stats
}

#[test]
fn one_pixel_gradient_tiles_record_one_repeat_draw() {
    let stats =
        draws("div{width:1280px;height:720px;background:linear-gradient(red,blue) 0 0/1px 1px}");
    assert!(stats.fill < 10, "recorded {} draws", stats.fill);
    assert_eq!(stats.image_paints, 1, "the gradient tile was not one image");
}

#[test]
fn hundred_pixel_gradient_tiles_still_draw_each_tile() {
    let stats = draws(
        "div{width:1280px;height:720px;background:linear-gradient(red,blue) 0 0/100px 100px}",
    );
    assert_eq!(stats.gradient_paints, 13 * 8, "one draw per tile");
}

#[test]
fn a_repeated_tile_with_a_fractional_size_leaves_no_gaps() {
    let png = crate::paint::screenshot::ks_render_html_to_png(
        "<!doctype html><body style=\"margin:0;height:300px;\
         background:linear-gradient(red,red) 0 0/1.5px 1.5px\">",
        "https://test.example/",
        300,
        300,
    );
    let mut reader = png::Decoder::new(std::io::Cursor::new(&png[..]))
        .read_info()
        .expect("png info");
    let mut pixels = vec![0u8; reader.output_buffer_size().expect("pixel buffer size")];
    reader.next_frame(&mut pixels).expect("png frame");
    let gaps = pixels
        .chunks_exact(4)
        .filter(|px| px[0] < 240 || px[1] > 16);
    assert_eq!(gaps.count(), 0, "pixels where the page shows through");
}
