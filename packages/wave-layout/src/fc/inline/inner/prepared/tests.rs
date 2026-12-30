use crate::LayoutEngine;
use wave_dom::Document;
use wave_text::TextContext;

const CSS: &str = "<style>body,p{margin:0;font:10px/12px Arimo}</style>";

fn text_with_font() -> TextContext {
    let path = "packages/engine/public/fonts/Arimo.ttf";
    let from_crate = format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(from_crate).or_else(|_| std::fs::read(path));
    let mut text = TextContext::new();
    text.fonts
        .register_font_bytes(bytes.expect("font file"), Some("Arimo"), Vec::new())
        .expect("font registers");
    text
}

fn rows(prefix: &str, count: usize) -> String {
    let mut out = String::new();
    for i in 0..count {
        out.push_str(&format!("<p>{prefix}{i}a {prefix}{i}b {prefix}{i}c</p>"));
    }
    out
}

fn containers() -> String {
    format!(
        "<div style='justify-self:center'>{}</div>\
         <table><tr><td>{}</td></tr></table>\
         <div style='float:left'>{}</div>",
        rows("s", 3),
        rows("t", 3),
        rows("f", 3)
    )
}

fn layout_work(html: &str) -> (u64, Document, LayoutEngine) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = text_with_font();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let shaper = &text.shaper;
    let work = shaper.cache_hits() + shaper.cache_misses() + shaper.context_runs();
    (work, doc, engine)
}

#[test]
fn measured_paragraphs_shape_once_in_a_pass() {
    let plain = format!(
        "<!doctype html>{CSS}<body>{}{}{}</body>",
        rows("s", 3),
        rows("t", 3),
        rows("f", 3)
    );
    let wrapped = format!("<!doctype html>{CSS}<body>{}</body>", containers());
    let (plain_work, ..) = layout_work(&plain);
    let (wrapped_work, ..) = layout_work(&wrapped);
    assert!(plain_work > 0, "no text was shaped");
    assert_eq!(
        wrapped_work, plain_work,
        "each paragraph is shaped once in the pass"
    );
}

#[test]
fn reused_measured_content_matches_a_fresh_layout() {
    let html = format!("<!doctype html>{CSS}<body>{}</body>", containers());
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = text_with_font();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let mut fresh = LayoutEngine::new();
    let mut fresh_text = text_with_font();
    let _ = fresh.layout_document(&doc, &mut fresh_text);
    for node in doc.query_selector_all(doc.root(), "*").expect("all") {
        assert_eq!(
            engine.bounding_client_rect(node),
            fresh.bounding_client_rect(node),
            "{node:?}"
        );
    }
}
