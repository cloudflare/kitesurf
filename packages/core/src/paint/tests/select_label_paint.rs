// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A dropdown shows the label of its selected option.

use crate::paint::screenshot::ks_render_html_to_png;
use crate::test_support::query_selector_id;
use crate::DomHandle;

fn dropdown(options: &str) -> Vec<u8> {
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0}}select{{width:120px;height:24px}}</style>\
         <select>{options}</select>"
    );
    ks_render_html_to_png(&html, "https://test.example/", 140, 40)
}

#[test]
fn a_dropdown_paints_the_selected_label() {
    let first = dropdown("<option>Apple<option>Banana");
    let second = dropdown("<option>Apple<option selected>Banana");
    assert_ne!(first, second, "each label has its own picture");
    assert_eq!(second, dropdown("<option>Banana"));
    assert_ne!(first, dropdown("<option>"), "a label is painted");
}

// A page that draws its own checkbox turns the native look off, so no native mark may show.
#[test]
fn a_checkbox_without_its_native_look_has_no_mark() {
    let picture = |kind: &str, look: &str| {
        let html = format!(
            "<!DOCTYPE html><style>body{{margin:0}}input{{appearance:{look};margin:0;width:20px;\
             height:20px}}</style><input type={kind} checked>"
        );
        ks_render_html_to_png(&html, "https://test.example/", 40, 40)
    };
    let empty = ks_render_html_to_png("<!DOCTYPE html>", "https://test.example/", 40, 40);
    for kind in ["checkbox", "radio"] {
        assert_eq!(
            picture(kind, "none"),
            empty,
            "{kind} without its native look"
        );
        assert_ne!(picture(kind, "auto"), empty, "{kind} with its native look");
    }
}

fn print_dom(html: &str, width: u32, height: u32) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_media_type("print");
    dom.set_viewport(width, height);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_get_inline_aware_rect(query_selector_id(dom, selector))
}

fn pixels_of(dom: &DomHandle, width: u32, height: u32) -> Vec<u8> {
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (width * height * 4) as usize..].to_vec()
}

fn ink_bounds(pixels: &[u8], width: u32, height: u32) -> (u32, u32, u32, u32) {
    let (mut x0, mut x1, mut y0, mut y1) = (width, 0, height, 0);
    for (index, pixel) in pixels.chunks_exact(4).enumerate() {
        if pixel[..3].iter().all(|channel| *channel > 240) {
            continue;
        }
        let (x, y) = (index as u32 % width, index as u32 / width);
        x0 = x0.min(x);
        x1 = x1.max(x + 1);
        y0 = y0.min(y);
        y1 = y1.max(y + 1);
    }
    (x0, x1, y0, y1)
}

fn cropped_ink(pixels: &[u8], width: u32, bounds: (u32, u32, u32, u32)) -> Vec<u8> {
    let mut out = Vec::new();
    for y in bounds.2..bounds.3 {
        let start = ((y * width + bounds.0) * 4) as usize;
        let end = ((y * width + bounds.1) * 4) as usize;
        out.extend_from_slice(&pixels[start..end]);
    }
    out
}

// A fixed width wins over the natural width, and the height never scales with the width.
#[test]
fn select_height_does_not_follow_width() {
    let html = "<!DOCTYPE html><style>html,body{margin:0}\
        select{appearance:base-select;border-style:none;background-color:transparent;\
        font:20px/20px monospace}</style>\
        <select id=a style=\"width:200px\"><option></option></select>\
        <select id=b style=\"width:100px\"><option></option></select>";
    let dom = print_dom(html, 320, 80);
    let a = rect(&dom, "#a");
    let b = rect(&dom, "#b");
    assert!(
        (a.0 - 0.0).abs() < 0.5 && (a.1 - 0.0).abs() < 0.5,
        "the first select is at 0,0: {a:?}"
    );
    assert!((a.2 - 200.0).abs() < 0.5, "a keeps width 200: {a:?}");
    assert!(
        (b.0 - 200.0).abs() < 0.5 && (b.1 - 0.0).abs() < 0.5,
        "the second select follows at 200,0: {b:?}"
    );
    assert!((b.2 - 100.0).abs() < 0.5, "b keeps width 100: {b:?}");
    assert!(
        (a.3 - b.3).abs() < 0.01,
        "height does not follow width: {a:?} {b:?}"
    );

    let appearance_none = "<!DOCTYPE html><style>html,body{margin:0}\
        select{appearance:none;margin:0;padding:0;border:0;\
        font:20px/20px monospace;background:transparent}</style>";
    let two = print_dom(
        &format!(
            "{appearance_none}<select id=c><option>XXX</option><option>FAIL</option></select>"
        ),
        320,
        80,
    );
    let c = rect(&two, "#c");
    assert!(
        (c.2 - 48.0).abs() < 0.5 && (c.3 - 20.0).abs() < 0.5,
        "two options measure 48x20: {c:?}"
    );
    let one = print_dom(
        &format!("{appearance_none}<select id=d><option>XXX</option></select>"),
        320,
        80,
    );
    let d = rect(&one, "#d");
    assert!(
        (d.2 - 36.0).abs() < 0.5 && (d.3 - 20.0).abs() < 0.5,
        "one option measures 36x20: {d:?}"
    );
}

// appearance:none draws no UA box, no arrow and no label inset.
#[test]
fn appearance_none_select_prints_like_its_label() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 60;
    let style = "select{appearance:none;margin:0;padding:0;border:0;font:inherit;color:inherit;\
                 background-color:transparent}";
    let select_html = format!(
        "<!DOCTYPE html><style>{style}</style>\
         <select><option>XXX</option><option>FAIL</option></select>"
    );
    let reference_html = "<!DOCTYPE html><div style=\"display:inline-block\">XXX</div>";
    let select_dom = print_dom(&select_html, WIDTH, HEIGHT);
    let reference_dom = print_dom(reference_html, WIDTH, HEIGHT);
    let select_rect = rect(&select_dom, "select");
    let reference_rect = rect(&reference_dom, "div");
    assert!(
        (select_rect.0 - 8.0).abs() < 0.01 && (reference_rect.0 - 8.0).abs() < 0.01,
        "both start at the body margin x=8: {select_rect:?} {reference_rect:?}"
    );
    let select = pixels_of(&select_dom, WIDTH, HEIGHT);
    let reference = pixels_of(&reference_dom, WIDTH, HEIGHT);
    let diffs = select
        .chunks_exact(4)
        .zip(reference.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        diffs, 0,
        "the appearance:none select prints exactly like its label"
    );
    let (x0, _, y0, _) = ink_bounds(&select, WIDTH, HEIGHT);
    assert!(x0 >= 8 && y0 >= 8, "no border or arrow pixels: {x0} {y0}");
}

// The label shapes with the inherited generic family, not a sans-serif fallback.
#[test]
fn select_label_uses_the_inherited_generic_family() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 60;
    let style = "html,body{margin:0}body{font-family:serif;font-size:16px}\
        div{display:inline-block}\
        select{display:block;appearance:none;border:0;padding:0;background:transparent;font:inherit}";
    let div_dom = print_dom(
        &format!("<!DOCTYPE html><style>{style}</style><div>XXX</div>"),
        WIDTH,
        HEIGHT,
    );
    let select_dom = print_dom(
        &format!("<!DOCTYPE html><style>{style}</style><select><option>XXX</option></select>"),
        WIDTH,
        HEIGHT,
    );
    let div_rect = rect(&div_dom, "div");
    let select_rect = rect(&select_dom, "select");
    assert!(
        (select_rect.2 - div_rect.2.ceil()).abs() < 0.01,
        "the label advances like the div text: select {select_rect:?} div {div_rect:?}"
    );
    let div_pixels = pixels_of(&div_dom, WIDTH, HEIGHT);
    let select_pixels = pixels_of(&select_dom, WIDTH, HEIGHT);
    let div_ink = ink_bounds(&div_pixels, WIDTH, HEIGHT);
    let select_ink = ink_bounds(&select_pixels, WIDTH, HEIGHT);
    assert_eq!(
        cropped_ink(&div_pixels, WIDTH, div_ink),
        cropped_ink(&select_pixels, WIDTH, select_ink),
        "the label glyph pixels equal the div text pixels"
    );

    let sans_style = style.replace("font:inherit", "font:inherit;font-family:sans-serif");
    let sans_dom = print_dom(
        &format!("<!DOCTYPE html><style>{sans_style}</style><select><option>XXX</option></select>"),
        WIDTH,
        HEIGHT,
    );
    let sans_ink = ink_bounds(&pixels_of(&sans_dom, WIDTH, HEIGHT), WIDTH, HEIGHT);
    assert_ne!(
        sans_ink.1 - sans_ink.0,
        div_ink.1 - div_ink.0,
        "a sans-serif label does not match the serif div"
    );
}
