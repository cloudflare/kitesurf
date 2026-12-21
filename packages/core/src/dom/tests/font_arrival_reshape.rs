// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A web font that arrives after layout reshapes the text that uses it at the next resolve.

use crate::wave_doc::WaveDoc;
use wave_dom::{Document, Viewport};

const MONO: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSansMono.ttf");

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
