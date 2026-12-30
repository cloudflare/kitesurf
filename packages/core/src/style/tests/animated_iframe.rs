// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! An animated element must advance on frames that have no local damage.

#![cfg(test)]

use ::style::properties::LonghandId;

use crate::DomHandle;

const ANIMATED_HTML: &str = r#"<!doctype html>
<style>
  html, body { margin: 0 }
  #box { width: 100px; height: 100px; background: red; animation: fade 2s linear forwards }
  @keyframes fade { from { opacity: 0 } to { opacity: 1 } }
</style>
<div id="box"></div>"#;

const IFRAME_HTML: &str = r#"<!doctype html>
<style>
  html, body { margin: 0 }
  iframe { border: 0; display: block; width: 100px; height: 100px }
</style>
<iframe sandbox srcdoc="
  <style>
    html, body { margin: 0 }
    @keyframes fade { from { opacity: 0 } to { opacity: 1 } }
    div { width: 100px; height: 100px; background: red; animation: fade 2s linear forwards }
  </style>
  <div id='box'></div>"></iframe>"#;

fn box_opacity(dom: &DomHandle) -> f32 {
    let doc = dom.doc_for_test().borrow();
    let root = doc.root();
    let node = doc
        .query_selector(root, "#box")
        .expect("selector parses")
        .expect("box exists");
    let styles = doc.primary_styles(node).expect("box has primary styles");
    let mut out = String::new();
    styles
        .computed_or_resolved_value(LonghandId::Opacity, None, &mut out)
        .expect("opacity serializes");
    out.parse().expect("opacity is a number")
}

fn origin_pixel(dom: &DomHandle) -> [u8; 4] {
    let mut doc = dom.doc_for_test().borrow_mut();
    let png = crate::paint::screenshot::paint_document_to_image(
        &mut *doc,
        100,
        100,
        crate::paint::screenshot::ImageFormat::Png,
        80,
    )
    .expect("paint succeeds");
    let decoder = png::Decoder::new(std::io::Cursor::new(png));
    let mut reader = decoder.read_info().expect("png info");
    let mut pixels = vec![0u8; reader.output_buffer_size().expect("pixel buffer size")];
    let _info = reader.next_frame(&mut pixels).expect("png frame");
    [pixels[0], pixels[1], pixels[2], pixels[3]]
}

fn advance(dom: &DomHandle, seconds: f64) -> wave_dom::Damage {
    let mut doc = dom.doc_for_test().borrow_mut();
    doc.resolve_layout(seconds);
    let damage = doc.last_resolve_damage;
    doc.last_resolve_damage = wave_dom::Damage::NONE;
    doc.dom.take_damage();
    let animating = doc.dom.has_active_animations();
    drop(doc);
    // Resolve directly to pin the timeline time; mirror `flush_resolve`'s animating cache.
    dom.animating.set(animating);
    damage
}

#[test]
fn animated_element_advances_without_parent_damage() {
    crate::style::cssom::init_style_prefs();
    let dom = DomHandle::new(ANIMATED_HTML, "https://test.example/");
    let initial_damage = advance(&dom, 0.0);
    assert!(
        !initial_damage.is_empty(),
        "the first resolve normally damages the tree"
    );
    assert!(
        dom.doc_for_test().borrow().dom.has_active_animations(),
        "the animation must mark the document as animating"
    );
    let start = box_opacity(&dom);
    assert!(start < 0.05, "box starts transparent, got {start}");
    let start_pixel = origin_pixel(&dom);

    let mid_damage = advance(&dom, 1.0);
    assert!(
        mid_damage.is_empty(),
        "the tree must have no local damage on the animation tick: {mid_damage:?}"
    );
    let mid = box_opacity(&dom);
    assert!(
        (mid - 0.5).abs() < 0.05,
        "box opacity at the 1s midpoint must be ~0.5, got {mid}"
    );
    let mid_pixel = origin_pixel(&dom);

    let end_damage = advance(&dom, 2.0);
    assert!(
        end_damage.is_empty(),
        "the tree must have no local damage on the final tick: {end_damage:?}"
    );
    let end = box_opacity(&dom);
    assert!(
        (end - 1.0).abs() < 0.02,
        "box opacity at the 2s final frame must be ~1.0, got {end}"
    );
    let end_pixel = origin_pixel(&dom);

    assert!(
        start_pixel[1] > 240 && start_pixel[2] > 240,
        "opacity 0 box leaves the background white: {start_pixel:?}"
    );
    assert!(
        mid_pixel[0] > 200 && mid_pixel[1] < 200 && mid_pixel[1] > 60,
        "opacity ~0.5 box blends red over white: {mid_pixel:?}"
    );
    assert!(
        end_pixel[0] > 200 && end_pixel[1] < 20 && end_pixel[2] < 20,
        "opacity 1 box paints solid red: {end_pixel:?}"
    );
    assert!(
        !dom.doc_for_test().borrow().dom.has_active_animations(),
        "a finished animation must stop reporting the document as animating"
    );
    assert!(
        !dom.is_animating(),
        "a finished animation must let the document go idle"
    );
}

#[test]
fn iframe_bitmap_replacing_a_subdocument_leaves_no_stale_node() {
    crate::style::cssom::init_style_prefs();
    for replace_with_bitmap in [true, false] {
        let dom = DomHandle::new(IFRAME_HTML, "https://test.example/");
        let iframe = dom.query_selector("iframe").expect("iframe exists");
        {
            let doc = dom.doc.borrow();
            let root = doc.root();
            let node = doc
                .query_selector(root, "iframe")
                .unwrap()
                .expect("iframe exists");
            let srcdoc = doc.attr(node, &html5ever::LocalName::from("srcdoc"));
            assert!(
                srcdoc.is_some_and(|html| !html.is_empty()),
                "iframe subdocument loaded"
            );
        }
        if replace_with_bitmap {
            let red = [255, 0, 0, 255].repeat(2);
            assert_eq!(dom.set_iframe_image(iframe as u32, 2, 1, &red), 1);
        }
        assert!(dom.drop_node(iframe as u32));
        let mut doc = dom.doc.borrow_mut();
        doc.resolve_layout(0.5);
        assert!(
            doc.iframe_images.is_empty(),
            "dropping the iframe must not leave a stale bitmap node"
        );
    }
}
