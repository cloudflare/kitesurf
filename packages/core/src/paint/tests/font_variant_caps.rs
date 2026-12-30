// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `font-variant-caps` and `font-feature-settings` both reach the shaper, so a caps variant
//! paints the same glyphs as the matching OpenType feature.

use crate::DomHandle;

const NOTO_SANS: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSans.ttf");
const WIDTH: u32 = 400;
const HEIGHT: u32 = 300;
const LINE_HEIGHT: u32 = 50;

fn page() -> DomHandle {
    let html = "<!DOCTYPE html><style>html,body{margin:0}\
        @font-face{font-family:fwf;src:url(\"/fwf.ttf\")}\
        div{font-family:fwf;font-size:40px;line-height:50px;height:50px;width:400px;\
        background:white;color:black}</style>\
        <div id=l1>jklmno</div>\
        <div id=l2 style=\"font-variant-caps:small-caps\">jklmno</div>\
        <div id=l3 style=\"font-feature-settings:'smcp' on\">jklmno</div>\
        <div id=l4>jklmno</div>\
        <div id=l5 style=\"font-feature-settings:'smcp' off\">jklmno</div>\
        <div id=l6 style=\"font-variant-caps:small-caps;font-feature-settings:'smcp' off\">\
        jklmno</div>";
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.doc_for_test()
        .borrow_mut()
        .deliver_font("fwf", NOTO_SANS.to_vec());
    dom.layout_dirty.set(true);
    dom.resolve_layout();
    dom
}

fn line_pixels(pixels: &[u8], line: u32) -> &[u8] {
    let start = (line * LINE_HEIGHT * WIDTH * 4) as usize;
    let end = start + (LINE_HEIGHT * WIDTH * 4) as usize;
    &pixels[start..end]
}

fn render() -> Vec<u8> {
    let dom = page();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (WIDTH * HEIGHT * 4) as usize..].to_vec()
}

#[test]
fn font_variant_caps_and_feature_settings_match() {
    let pixels = render();
    let normal = line_pixels(&pixels, 0);
    let small_caps = line_pixels(&pixels, 1);
    let smcp_on = line_pixels(&pixels, 2);
    let repeat_normal = line_pixels(&pixels, 3);
    let smcp_off = line_pixels(&pixels, 4);
    let overridden = line_pixels(&pixels, 5);

    assert!(normal == repeat_normal, "the same line paints the same");
    assert!(
        small_caps != normal,
        "small-caps changes the glyphs of lowercase text"
    );
    assert!(
        smcp_on != normal,
        "turning smcp on changes the glyphs of lowercase text"
    );
    let max_diff = small_caps
        .chunks_exact(4)
        .zip(smcp_on.chunks_exact(4))
        .map(|(a, b)| (0..4).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0))
        .max()
        .unwrap_or(0);
    assert!(
        max_diff <= 1,
        "font-variant-caps: small-caps paints like the smcp feature: {max_diff} channel levels"
    );
    assert!(
        smcp_off == normal,
        "turning smcp off keeps the normal glyphs"
    );
    assert!(
        overridden == normal,
        "font-feature-settings overrides font-variant-caps for the same tag"
    );
}
