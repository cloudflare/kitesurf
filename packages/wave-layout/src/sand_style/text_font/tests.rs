use super::*;
use crate::style_extract::{extract_box_style, text_white_space as stylo_ws};
use sand::cascade::DocumentStyles;
use wave_dom::sand_dom::styled_by_both;
use wave_dom::{Document, NodeId};

fn styled(decl: &str) -> (Document, DocumentStyles, NodeId) {
    let html = format!("<div id=x style='{decl}'>text</div>");
    let (doc, styles) = styled_by_both(&html);
    let found = doc.query_selector(doc.root(), "#x");
    (doc, styles, found.expect("sel").expect("node"))
}

#[test]
fn text_reads_match_stylo() {
    let spaces = [
        "",
        "white-space:nowrap",
        "white-space:pre",
        "white-space-collapse:preserve-spaces;text-wrap:nowrap",
    ];
    for decl in spaces {
        let (doc, styles, node) = styled(decl);
        let cv = doc.computed_style(node).expect("stylo");
        let style = styles.style_for(node.index() as usize);
        let expected = stylo_ws(&cv);
        let actual = text_white_space(&styles.pool, style);
        assert!(actual == expected, "{decl}: sand={actual:?} stylo={expected:?}");
    }
    let families = [
        "",
        "font-family:serif",
        "font-family:sans-serif",
        "font-family:emoji",
    ];
    for decl in families {
        let (doc, styles, node) = styled(decl);
        let cv = doc.computed_style(node).expect("stylo");
        let style = styles.style_for(node.index() as usize);
        let expected = extract_box_style(&cv);
        let actual = super::super::box_style(&styles.pool, style);
        if decl == "font-family:emoji" {
            // Chrome keeps emoji; Stylo's original maps unknown generics to Serif.
            assert!(actual.generic_family == GenericFamily::Emoji, "{decl}");
            assert!(expected.generic_family == GenericFamily::Serif, "{decl}");
            continue;
        }
        assert!(actual.font_families == expected.font_families, "{decl}");
        assert!(actual.generic_family == expected.generic_family, "{decl}");
    }
}
