// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A web font that arrives after layout reshapes the text that uses it at the next resolve.

use crate::wave_doc::WaveDoc;
use wave_dom::{Document, Viewport};

const MONO: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSansMono.ttf");
const ARABIC: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSansArabic.ttf");

/// Names two faces the fixture never serves until `deliver`, and applies them to `#s`.
const STYLESHEET: &str = r#"@font-face { font-family: "Late"; src: url("/a"); }
@font-face { font-family: "Later"; src: url("/b"); }
#s { display: inline-block; font: 20px "Late", "Later", serif; }"#;

fn font_document() -> WaveDoc {
    crate::style::cssom::init_style_prefs();
    let base = url::Url::parse("https://fonts.test/").expect("base url parses");
    let dom = Document::parse_html_parts_deferred(
        &[r#"<link rel="stylesheet" href="/style.css"><span id="s">iiiiiiiiii</span>"#],
        base,
        Viewport {
            width: 800.0,
            height: 600.0,
            hidpi_scale: 1.0,
        },
        true,
    );
    let fonts = crate::resources::fonts::clone_wave_font_registry();
    let mut doc = WaveDoc::from_document(dom, fonts);
    let link = doc
        .query_selector(doc.root(), "link")
        .expect("selector parses")
        .expect("link exists");
    doc.deliver_stylesheet(Some(link), "https://fonts.test/style.css", STYLESHEET);
    doc
}

/// Resolves the document and returns the laid out width of `#s`.
fn resolved_span_width(doc: &mut WaveDoc) -> f32 {
    let _ = doc.resolve_style_only(0.0);
    doc.layout_only();
    let span = doc
        .query_selector(doc.root(), "#s")
        .expect("query ok")
        .expect("#s");
    doc.layout
        .bounding_client_rect(span)
        .expect("span has a box")
        .width
}

fn page_document(body: &str, css: &str) -> WaveDoc {
    crate::style::cssom::init_style_prefs();
    let base = url::Url::parse("https://fonts.test/").expect("base url parses");
    let markup = format!(r#"<link rel="stylesheet" href="/style.css">{body}"#);
    let dom = Document::parse_html_parts_deferred(
        &[markup.as_str()],
        base,
        Viewport {
            width: 800.0,
            height: 600.0,
            hidpi_scale: 1.0,
        },
        true,
    );
    let fonts = crate::resources::fonts::clone_wave_font_registry();
    let mut doc = WaveDoc::from_document(dom, fonts);
    let link = doc
        .query_selector(doc.root(), "link")
        .expect("selector parses")
        .expect("link exists");
    doc.deliver_stylesheet(Some(link), "https://fonts.test/style.css", css);
    doc
}

fn settle(doc: &mut WaveDoc) {
    let _ = doc.resolve_style_only(0.0);
    doc.layout_only();
}

fn rects(doc: &WaveDoc) -> Vec<Option<(f32, f32, f32, f32)>> {
    doc.iter_nodes()
        .filter(|(id, _)| doc.element(*id).is_some())
        .map(|(id, _)| {
            doc.layout
                .bounding_client_rect(id)
                .map(|rect| (rect.x, rect.y, rect.width, rect.height))
        })
        .collect()
}

fn assert_same_rects(left: &WaveDoc, right: &WaveDoc) {
    let (left, right) = (rects(left), rects(right));
    assert_eq!(left.len(), right.len(), "element counts differ");
    for (index, (left, right)) in left.iter().zip(&right).enumerate() {
        match (left, right) {
            (Some(left), Some(right)) => {
                let close = (left.0 - right.0).abs() < 0.01
                    && (left.1 - right.1).abs() < 0.01
                    && (left.2 - right.2).abs() < 0.01
                    && (left.3 - right.3).abs() < 0.01;
                assert!(close, "rect {index}: {left:?} != {right:?}");
            }
            (None, None) => {}
            _ => panic!("rect {index}: {left:?} != {right:?}"),
        }
    }
}

fn fresh_page(body: &str, css: &str) -> WaveDoc {
    let mut doc = page_document(body, css);
    settle(&mut doc);
    doc
}

#[test]
fn a_late_family_relayouts_only_its_text() {
    let body = format!(
        "<h1 id='h'>Heading</h1>{}",
        "<p>plain paragraph text</p>".repeat(200)
    );
    let css = r#"@font-face { font-family: "LatePage"; src: url("/page"); }
        body { font-family: serif; margin: 0; }
        h1 { font-family: "LatePage", serif; font-size: 32px; }"#;
    let mut doc = page_document(&body, css);
    settle(&mut doc);
    doc.deliver_font("LatePage", MONO.to_vec());
    settle(&mut doc);
    let boxes = doc.layout.boxes().len() as u32;
    let hits = doc.layout.last_cache_hits();
    let misses = doc.layout.last_cache_misses();
    assert!(
        hits > boxes / 2,
        "hits {hits}, boxes {boxes}, misses {misses}"
    );
    assert!(
        misses < boxes / 4,
        "hits {hits}, boxes {boxes}, misses {misses}"
    );
    let fresh = fresh_page(&body, css);
    assert_same_rects(&doc, &fresh);
}

/// Delivers `font` late to a page and compares it with one that had the font from the start.
fn assert_late_font_moves(body: &str, css: &str, family: &str, font: &[u8]) {
    let mut doc = page_document(body, css);
    settle(&mut doc);
    let before = rects(&doc);
    doc.deliver_font(family, font.to_vec());
    settle(&mut doc);
    assert_ne!(before, rects(&doc), "{family} changed nothing");
    assert_same_rects(&doc, &fresh_page(body, css));
}

#[test]
fn a_late_family_named_only_by_a_pseudo_element_reshapes_it() {
    let body = "<p><span id='s'>x</span></p><p>plain</p>";
    let css = r#"@font-face { font-family: "LateBefore"; src: url("/b"); }
        #s { display: inline-block; font: 20px serif; }
        #s::before { content: "iiiiiiii"; font-family: "LateBefore"; }"#;
    assert_late_font_moves(body, css, "LateBefore", MONO);

    // The wider face puts the second word on a line of its own.
    let css = r#"@font-face { font-family: "LateLine"; src: url("/l"); }
        #s { display: inline-block; width: 60px; font: 20px serif; }
        #s::first-line { font-family: "LateLine"; }"#;
    let body = "<p><span id='s'>iii iii</span></p>";
    assert_late_font_moves(body, css, "LateLine", MONO);

    let css = r#"@font-face { font-family: "LateMarker"; src: url("/k"); }
        li { width: max-content; list-style: inside "iiiiiiii"; font: 20px serif; }
        li::marker { font-family: "LateMarker"; }"#;
    assert_late_font_moves("<ul><li>x</li></ul>", css, "LateMarker", MONO);
}

#[test]
fn generated_text_that_only_a_late_face_covers_matches_a_fresh_page() {
    let css = r#"@font-face { font-family: "LateGenerated"; src: url("/n"); }
        #s { display: inline-block; font: 20px serif; }
        #s::before { content: "\0627\0628\0628"; }"#;
    let body = "<p><span id='s'>x</span></p>";
    let mut doc = page_document(body, css);
    settle(&mut doc);
    doc.deliver_font("LateGenerated", ARABIC.to_vec());
    settle(&mut doc);
    assert_same_rects(&doc, &fresh_page(body, css));
}

#[test]
fn generic_change_and_ch_units_keep_the_full_pass() {
    crate::resources::fonts::with_wave_font_registry_mut(|registry| {
        registry.set_generic_family(wave_text::fonts::GenericFamily::Serif, "LateGeneric");
    });
    let body = "<p>generic fallback text</p>";
    let css = r#"@font-face { font-family: "LateGeneric"; src: url("/g"); }
        body { font-family: serif; margin: 0; }"#;
    let mut doc = page_document(body, css);
    settle(&mut doc);
    doc.deliver_font("LateGeneric", MONO.to_vec());
    settle(&mut doc);
    let fresh = fresh_page(body, css);
    assert_same_rects(&doc, &fresh);

    let body = "<p id='s'>iiiiiii</p>";
    let css = r#"@font-face { font-family: "LateCh"; src: url("/c"); }
        #s { font-family: "LateCh", serif; width: 8ch; }"#;
    let mut doc = page_document(body, css);
    settle(&mut doc);
    doc.deliver_font("LateCh", MONO.to_vec());
    settle(&mut doc);
    let fresh = fresh_page(body, css);
    assert_same_rects(&doc, &fresh);
}

#[test]
fn missing_character_covered_by_a_late_face_matches_a_fresh_page() {
    let body = "<p id='s'>missing \u{0627} char</p>";
    let css = r#"@font-face { font-family: "LateMissing"; src: url("/m"); }"#;
    let mut doc = page_document(body, css);
    settle(&mut doc);
    doc.deliver_font("LateMissing", ARABIC.to_vec());
    settle(&mut doc);
    let fresh = fresh_page(body, css);
    assert_same_rects(&doc, &fresh);
}

#[test]
fn late_web_fonts_reshape_text_once_delivered() {
    let mut doc = font_document();
    let declared: Vec<String> = doc
        .pending_font_faces
        .iter()
        .map(|face| face.url.clone())
        .collect();
    assert_eq!(declared.len(), 2, "both faces are declared");

    // The first resolve loads the stylesheet and requests both faces.
    resolved_span_width(&mut doc);
    assert!(
        doc.pending_font_faces.is_empty(),
        "the faces were requested"
    );
    let fallback = resolved_span_width(&mut doc);
    doc.deliver_font("Late", MONO.to_vec());
    doc.deliver_font("Later", MONO.to_vec());

    let after_delivery = resolved_span_width(&mut doc);
    assert!(
        after_delivery > fallback * 1.5,
        "monospace i is wider: {fallback} -> {after_delivery}"
    );
}
