use super::*;
use wave_dom::sand_dom::styled_by_both;

#[test]
fn default_highlight_matches_stylo() {
    let cases = ["<div>text</div>", "<div><span>text</span></div>"];
    for html in cases {
        let (doc, styles) = styled_by_both(html);
        let node = doc.query_selector(doc.root(), "div").unwrap().unwrap();
        assert_eq!(
            of(&styles, &doc, node),
            crate::selected_text::Highlight::of(&doc, node),
            "{html}"
        );
    }
}
