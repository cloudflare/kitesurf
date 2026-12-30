// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

//! A box shadow is recorded only when it can show in the frame.

use crate::paint::scene_decode::{decode, StatsVisitor};
use crate::paint::scene_record::RecordingScene;
use crate::paint::scene_replay::{replay_to_rgba, ResourceStore};
use crate::wave_doc::WaveDoc;
use wave_dom::Document;
use wave_layout::geometry::PhysicalRect;
use wave_text::fonts::FontRegistry;

/// The bytes of a 300x120 frame with one 50x50 box at `top`, painted at `scroll`.
fn scene_bytes(top: i32, shadow: &str, scroll: f32) -> usize {
    let html = format!(
        "<!doctype html><style>body{{margin:0;height:4000px}}div{{position:absolute;left:0;\
         top:{top}px;width:50px;height:50px;box-shadow:{shadow}}}</style><div></div>"
    );
    let mut doc = WaveDoc::from_document(Document::from_html(&html), FontRegistry::new());
    doc.set_viewport(300.0, 120.0);
    doc.resolve_layout(0.0);
    doc.layout
        .set_scroll_and_keep_extent(0.0, scroll, Some((0.0, f32::INFINITY)));
    let mut scene = RecordingScene::for_replay();
    scene.set_viewport(300, 120, 0, scroll as u32);
    let clip = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 300.0,
        height: 120.0,
    };
    doc.paint_into_recording_scene(&mut scene, clip, true);
    scene.finish_framed().len()
}

#[test]
fn a_shadow_far_below_the_view_is_not_recorded() {
    let none = scene_bytes(2000, "none", 0.0);
    assert_eq!(scene_bytes(2000, "0 0 3px red", 0.0), none);
    assert!(scene_bytes(2000, "0 0 3px red", 1980.0) > none);
}

#[test]
fn a_shadow_that_reaches_into_the_view_is_recorded() {
    let none = scene_bytes(200, "none", 0.0);
    for shadow in ["0 -100px 3px red", "0 0 3px 90px red", "0 0 60px red"] {
        assert!(scene_bytes(200, shadow, 0.0) > none, "{shadow}");
    }
}

fn glyph_count(html: &str) -> u64 {
    let mut fonts = FontRegistry::new();
    let bytes: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSans.ttf");
    fonts
        .register_font_bytes(bytes.to_vec(), Some("Noto Sans"), Vec::new())
        .expect("font registers");
    let mut doc = WaveDoc::from_document(Document::from_html(html), fonts);
    doc.set_viewport(300.0, 120.0);
    doc.resolve_layout(0.0);
    {
        let WaveDoc {
            dom, layout, text, ..
        } = &mut doc;
        layout.set_scroll_and_keep_extent(0.0, 0.0, Some((0.0, f32::INFINITY)));
        layout.ensure_visible_inline_shaped(dom, text);
    }
    let mut scene = RecordingScene::for_replay();
    scene.set_viewport(300, 120, 0, 0);
    let clip = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 300.0,
        height: 120.0,
    };
    doc.paint_into_recording_scene(&mut scene, clip, true);
    scene.glyph_count()
}

fn clipped_html(child: &str) -> String {
    format!(
        "<!doctype html><style>body{{margin:0;font:14px Noto Sans}}\
         div{{position:absolute;left:0;top:0;width:100px;height:40px;overflow:hidden;\
         white-space:nowrap}}span{{position:absolute;top:0}}</style>\
         <div>{child}</div>"
    )
}

#[test]
fn text_hidden_by_an_overflow_clip_is_not_recorded() {
    let hidden = clipped_html("<span style=\"left:200px\">hidden text</span>");
    assert_eq!(glyph_count(&hidden), 0);
    assert!(glyph_count(&clipped_html("<span style=\"left:0\">shown text</span>")) > 0);
}

#[test]
fn text_transformed_into_the_clip_is_recorded() {
    let html = clipped_html("<span style=\"left:200px;transform:translate(-180px)\">moved</span>");
    assert!(glyph_count(&html) > 0);
}

#[test]
fn blurred_text_beside_the_clip_is_recorded() {
    let html = clipped_html("<span style=\"left:110px;filter:blur(20px)\">blurred text</span>");
    assert!(glyph_count(&html) > 0);
}

fn paint_bytes(html: &str) -> Vec<u8> {
    let mut doc = WaveDoc::from_document(Document::from_html(html), FontRegistry::new());
    doc.set_viewport(300.0, 120.0);
    doc.resolve_layout(0.0);
    doc.layout
        .set_scroll_and_keep_extent(0.0, 0.0, Some((0.0, f32::INFINITY)));
    let mut scene = RecordingScene::for_replay();
    scene.set_viewport(300, 120, 0, 0);
    let clip = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 300.0,
        height: 120.0,
    };
    doc.paint_into_recording_scene(&mut scene, clip, true);
    scene.finish_framed()
}

fn clipped_rounded_html(style: &str) -> String {
    format!(
        "<!doctype html><style>body{{margin:0}}div{{position:absolute;left:0;top:0;width:100px;\
         height:40px;overflow:hidden}}span{{position:absolute;top:0;width:50px;height:50px;\
         border-radius:8px;background:red;{style}}}</style><div><span></span></div>"
    )
}

#[test]
fn a_rounded_background_hidden_by_a_clip_is_not_recorded() {
    // The clip of the box around it stays, as with a square background.
    let none = paint_bytes(&clipped_rounded_html("left:200px;border-radius:0"));
    assert_eq!(paint_bytes(&clipped_rounded_html("left:200px")), none);
    assert!(paint_bytes(&clipped_rounded_html("left:0")) != none);
    let moved = "left:200px;transform:translate(-180px)";
    assert!(paint_bytes(&clipped_rounded_html(moved)) != none);
}

fn rounded_box_html(extra: &str) -> String {
    format!(
        "<!doctype html><style>body{{margin:0}}div{{position:absolute;top:0;width:50px;\
         height:50px;border-radius:8px;background:red}}</style><div style=\"left:0\"></div>{extra}"
    )
}

fn replay_and_fills(html: &str) -> (Vec<u8>, u32) {
    let bytes = paint_bytes(html);
    let mut stats = StatsVisitor::default();
    decode(&bytes, &mut stats).expect("the scene decodes");
    let store = ResourceStore::default();
    let (pixels, _, _, replay) = replay_to_rgba(&bytes, &store).expect("the scene replays");
    assert_eq!(replay.missing_images, 0);
    (pixels, stats.fill)
}

#[test]
fn equal_rounded_backgrounds_replay_like_one() {
    let (pixels, fills) = replay_and_fills(&rounded_box_html("<div style=\"left:100px\"></div>"));
    assert_eq!(fills, 2);
    for row in pixels.chunks_exact(300 * 4) {
        assert_eq!(row[..50 * 4], row[100 * 4..150 * 4]);
    }
    assert_eq!(pixels[(25 * 300 + 25) * 4..][..4], [255, 0, 0, 255]);
}
