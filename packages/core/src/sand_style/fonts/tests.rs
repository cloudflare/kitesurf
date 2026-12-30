use super::*;
use sand::selectors::PseudoElement;
use wave_dom::sand_dom::styled_by_both;

fn find(doc: &Document, selector: &str) -> NodeId {
    doc.query_selector(doc.root(), selector)
        .expect("sel")
        .expect("node")
}

#[test]
fn hidden_by_itself_matches_stylo() {
    let html = "<div id=\"a\"></div><div id=\"b\" style=\"display:none\"></div>\
        <script id=\"c\"></script><style id=\"d\"></style>";
    let (doc, styles) = styled_by_both(html);
    for (sel, expected) in [
        ("#a", 0),
        ("#b", NO_BOX),
        ("#c", NO_BOX | NO_TEXT),
        ("#d", NO_BOX | NO_TEXT),
    ] {
        let node = find(&doc, sel);
        let stylo = doc.stylo_data(node).expect("data").borrow().styles.clone();
        let no_box = stylo
            .get_primary()
            .is_some_and(|style| wave_layout::style_extract::is_display_none(style));
        assert_eq!(no_box, expected & NO_BOX != 0, "{sel}");
        assert_eq!(hidden_by_itself(&doc, &styles, node), expected, "{sel}");
    }
}

#[test]
fn read_pseudo_matches_stylo() {
    let html = "<style>#a::before{content:\"hi\"}#b::after{content:\"\"}</style>\
        <div id=\"a\"></div><div id=\"b\"></div>";
    let (doc, styles) = styled_by_both(html);
    let a = find(&doc, "#a");
    let before = styles
        .pseudo_style_for(a.index() as usize, PseudoElement::Before)
        .expect("before");
    let mut text = String::new();
    let shown = read_pseudo(&styles.pool, PseudoElement::Before, before, |value| {
        text.push_str(value);
    });
    assert!(shown);
    assert_eq!(text, "hi");
    let b = find(&doc, "#b");
    let after = styles
        .pseudo_style_for(b.index() as usize, PseudoElement::After)
        .expect("after");
    assert!(!read_pseudo(
        &styles.pool,
        PseudoElement::After,
        after,
        |_| {}
    ));
}
