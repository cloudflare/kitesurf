// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

//! A long horizontal text run records only the glyphs that can show in the recorded frame.

use crate::paint::scene_record::{RecordingScene, FONT_DATA_REF_BLOB, RBI_RESOURCE_KIND_FONT_DATA};
use crate::paint::scene_replay::SceneRasterizer;
use crate::wave_doc::WaveDoc;
use wave_dom::Document;
use wave_layout::geometry::PhysicalRect;
use wave_text::fonts::FontRegistry;

const VIEW_W: u32 = 300;
const VIEW_H: u32 = 120;
const LETTERS: usize = 5_000;

fn fonts() -> FontRegistry {
    let mut fonts = FontRegistry::new();
    let bytes: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSans.ttf");
    fonts
        .register_font_bytes(bytes.to_vec(), Some("Noto Sans"), Vec::new())
        .expect("font registers");
    fonts
}

fn font_batch(scene: &mut RecordingScene) -> Vec<u8> {
    let entries = scene.drain_font_bytes();
    let mut batch = Vec::new();
    batch.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (hash, blob, index) in &entries {
        let body = blob.data();
        batch.push(RBI_RESOURCE_KIND_FONT_DATA);
        batch.extend_from_slice(&hash.to_le_bytes());
        batch.extend_from_slice(&((body.len() + 5) as u32).to_le_bytes());
        batch.push(FONT_DATA_REF_BLOB);
        batch.extend_from_slice(&index.to_le_bytes());
        batch.extend_from_slice(body);
    }
    batch
}

/// RGBA pixels of a scene that holds its own fonts.
fn pixels(mut scene: RecordingScene, width: u32, height: u32) -> Vec<u8> {
    let batch = font_batch(&mut scene);
    let bytes = scene.finish_framed();
    let raster = SceneRasterizer::new();
    raster.put_resources(&batch);
    let image = raster.rasterize(&bytes, "rgba", 80, false);
    image[image.len() - (width * height * 4) as usize..].to_vec()
}

/// The glyph count and pixels of `html` painted into `clip` at `scroll`. `cull` records a
/// viewport frame, which keeps only the glyphs in the frame; otherwise a page part keeps all.
fn paint(html: &str, clip: PhysicalRect, scroll: (f32, f32), cull: bool) -> (u64, Vec<u8>) {
    let mut doc = WaveDoc::from_document(Document::from_html(html), fonts());
    doc.set_viewport(VIEW_W as f32, VIEW_H as f32);
    doc.resolve_layout(0.0);
    {
        // The same scroll a frame takes: set the scroll, then shape the text it shows.
        let WaveDoc {
            dom, layout, text, ..
        } = &mut doc;
        layout.set_scroll_and_keep_extent(scroll.0, scroll.1, Some((0.0, f32::INFINITY)));
        layout.ensure_visible_inline_shaped(dom, text);
    }
    // A PDF scene writes each run's text and keeps every glyph, so it is the uncut reference.
    let mut scene = if cull {
        RecordingScene::for_replay()
    } else {
        RecordingScene::for_pdf()
    };
    scene.set_viewport(
        clip.width as u32,
        clip.height as u32,
        scroll.0.max(0.0) as u32,
        scroll.1.max(0.0) as u32,
    );
    doc.paint_into_recording_scene(&mut scene, clip, true);
    scene.set_viewport(
        clip.width as u32,
        clip.height as u32,
        scroll.0.max(0.0) as u32,
        scroll.1.max(0.0) as u32,
    );
    let count = scene.glyph_count();
    (count, pixels(scene, clip.width as u32, clip.height as u32))
}

fn painted(px: &[u8]) -> usize {
    px.chunks_exact(4).filter(|p| p[3] != 0).count()
}

fn viewport() -> PhysicalRect {
    PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: VIEW_W as f32,
        height: VIEW_H as f32,
    }
}

fn long_line(extra_style: &str, dir: &str) -> String {
    let line: String = (0..LETTERS)
        .map(|i| char::from(b'a' + (i % 26) as u8))
        .collect();
    let rules =
        format!("body{{margin:0;font:14px Noto Sans}}div{{white-space:nowrap;{extra_style}}}");
    format!(
        "<!doctype html><html><head><style>{rules}</style></head>\
         <body><div dir=\"{dir}\">{line}</div></body></html>"
    )
}

/// The culled recording shows the same pixels as one that keeps every glyph, and records far
/// fewer of them.
fn same_pixels_without_cull(html: &str, scroll: (f32, f32)) {
    let (culled, culled_px) = paint(html, viewport(), scroll, true);
    let (all, all_px) = paint(html, viewport(), scroll, false);
    assert_eq!(
        culled_px,
        all_px,
        "culled pixels match the unculled ones: {culled} of {all} glyphs, \
         {} painted pixels against {}",
        painted(&culled_px),
        painted(&all_px)
    );
    assert!(
        all >= LETTERS as u64,
        "the reference records every glyph: {all}"
    );
    assert!(
        culled * 8 < all,
        "the cull records far fewer glyphs: {culled} of {all}"
    );
}

#[test]
fn long_line_at_scroll_zero_paints_the_same_pixels() {
    same_pixels_without_cull(&long_line("", "ltr"), (0.0, 0.0));
}

#[test]
fn long_line_past_the_left_edge_paints_the_same_pixels() {
    same_pixels_without_cull(
        &long_line("position:absolute;left:-2000px", "ltr"),
        (0.0, 0.0),
    );
}

#[test]
fn long_line_under_a_transform_paints_the_same_pixels() {
    same_pixels_without_cull(
        &long_line("transform:translateX(-1500px)", "ltr"),
        (0.0, 0.0),
    );
}

#[test]
fn long_right_to_left_line_paints_the_same_pixels() {
    same_pixels_without_cull(&long_line("", "rtl"), (0.0, 0.0));
}

#[test]
fn a_drop_shadow_of_text_left_of_the_view_still_paints() {
    let line: String = (0..100)
        .map(|i| char::from(b'a' + (i % 26) as u8))
        .collect();
    let html = format!(
        "<!doctype html><html><head><style>body{{margin:0;font:14px Noto Sans}}\
         div{{position:absolute;left:-800px;top:0;display:inline-block;white-space:nowrap;\
         filter:drop-shadow(600px 0px 0px rgb(255,0,0))}}</style></head>\
         <body><div>{line}</div></body></html>"
    );
    let (_, px) = paint(&html, viewport(), (0.0, 0.0), true);
    let red = (0..VIEW_H as usize).any(|y| {
        (0..VIEW_W as usize).any(|x| {
            let at = (y * VIEW_W as usize + x) * 4;
            px[at] > 0 && px[at + 1] == 0 && px[at + 2] == 0 && px[at + 3] > 0
        })
    });
    assert!(
        red,
        "the drop shadow of the text left of the view is painted"
    );
}

#[test]
fn a_capture_wider_than_the_view_keeps_all_its_text() {
    let capture = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 3_000.0,
        height: VIEW_H as f32,
    };
    let html = long_line("", "ltr");
    let (in_view, _) = paint(&html, viewport(), (0.0, 0.0), true);
    let (culled, culled_px) = paint(&html, capture, (0.0, 0.0), true);
    let (_, all_px) = paint(&html, capture, (0.0, 0.0), false);
    assert_eq!(
        culled_px, all_px,
        "the wide capture matches without the cull"
    );
    assert!(
        culled > in_view * 4,
        "a wider capture keeps the glyphs past the view: {culled} of {in_view}"
    );
    let stride = capture.width as usize;
    let beyond_view = (VIEW_W as usize..stride)
        .any(|x| (0..VIEW_H as usize).any(|y| culled_px[(y * stride + x) * 4 + 3] != 0));
    assert!(beyond_view, "text beyond the view is painted");
}
