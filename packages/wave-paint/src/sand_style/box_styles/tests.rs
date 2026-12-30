use super::*;
use style::selector_parser::PseudoElement as StyloPseudo;
use wave_dom::sand_dom::styled_by_both;
use wave_layout::sand_style::box_style;
use wave_layout::style_extract::extract_box_style;

#[test]
fn pseudo_style_lookup_matches_stylo() {
    let html = r#"<!doctype html><style>
          #a::before { content: "hi"; color: red; }
          #b::after { content: ""; display: block; }
          #c::before { content: none; }
          #d { color: green; }
          #m::marker { content: "x"; color: blue; }
        </style>
        <div id=a></div><div id=b></div><div id=c></div><div id=d></div>
        <ul><li id=m>y</li></ul>"#;
    let (doc, styles) = styled_by_both(html);
    let cases = [
        ("a", PseudoElement::Before, StyloPseudo::Before),
        ("a", PseudoElement::After, StyloPseudo::After),
        ("b", PseudoElement::After, StyloPseudo::After),
        ("c", PseudoElement::Before, StyloPseudo::Before),
        ("d", PseudoElement::Before, StyloPseudo::Before),
        ("m", PseudoElement::Marker, StyloPseudo::Marker),
    ];
    for (id, sand_pseudo, stylo_pseudo) in cases {
        let selector = format!("#{id}");
        let node = doc
            .query_selector(doc.root(), &selector)
            .expect("selector")
            .expect("node");
        let expected = doc
            .probe_pseudo_style(node, stylo_pseudo)
            .map(|cv| extract_box_style(&cv));
        let actual =
            pseudo_style(&styles, node, sand_pseudo).map(|style| box_style(&styles.pool, style, None));
        assert_eq!(actual, expected, "{id} {sand_pseudo:?}");
    }
}
