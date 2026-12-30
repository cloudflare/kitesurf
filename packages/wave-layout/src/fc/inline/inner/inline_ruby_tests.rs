use super::*;
use wave_text::TextContext;

fn snapshot(html: &str, fast: bool) -> (String, u32) {
    SHORT_PATHS.with(|v| v.set(fast));
    FAST_PLAN_HITS.with(|c| c.set(0));
    let mut doc = wave_dom::Document::from_html(html);
    doc.resolve_styles();
    let mut engine = crate::LayoutEngine::new();
    engine.layout_document(&doc, &mut TextContext::new());
    let mut out = String::new();
    for node in doc.query_selector_all(doc.root(), "*").expect("all") {
        out.push_str(&format!("{:?}\n", engine.bounding_client_rect(node)));
        for &id in engine.fragments().fragments_for_node(node) {
            if let Some(fragment) = engine.fragments().get(id) {
                out.push_str(&format!("{:?}\n", fragment.border_rect));
                for line in engine.fragments().lines_for(fragment) {
                    out.push_str(&format!(
                        "{:?} {:?}\n",
                        line,
                        engine.fragments().line_items(line)
                    ));
                }
            }
        }
    }
    out.push_str(&format!("{:?}\n", engine.fragments().glyphs()));
    let hits = FAST_PLAN_HITS.with(|c| c.get());
    SHORT_PATHS.with(|v| v.set(true));
    (out, hits)
}

#[test]
fn plain_paragraphs_use_fast_path_with_ruby_on_the_page() {
    let pages = [
        ("<!doctype html><body style='margin:0;font-size:10px;line-height:12px'>\
          <p id='before'>plain before ruby</p>\
          <div id='mix'>plain inside <ruby>base<rt>note</rt></ruby> tail inside</div>\
          <p id='after'>plain after ruby</p></body>", 2),
        ("<!doctype html><body style='margin:0;font-size:10px'>\
          <p id='small' style='line-height:6px'>tight</p>\
          <p id='ruby'><ruby>base<rt>note</rt></ruby></p>\
          <p id='large' style='line-height:30px'>loose</p></body>", 2),
        ("<!doctype html><body style='margin:0;font-size:10px;line-height:12px'>\
          <p id='pad'>a <span style='padding:0 5px'>padded</span> b</p>\
          <p id='sup'>x <sup>sup</sup> y</p>\
          <p id='ruby'><ruby>base<rt>note</rt></ruby></p></body>", 2),
        ("<!doctype html><body style='margin:0;font-size:10px;line-height:12px'>\
          <p id='ruby' style='ruby-position:under'><ruby style='font-size:24px'>base<rt>tall note</rt></ruby></p>\
          <p id='next'>paragraph right after a hanging annotation</p></body>", 1),
    ];
    for (html, min_hits) in pages {
        let (fast, hits) = snapshot(html, true);
        let (slow, _) = snapshot(html, false);
        assert_eq!(fast, slow, "{html}");
        assert!(hits >= min_hits, "{html}: fast path used {hits} times");
    }
}
