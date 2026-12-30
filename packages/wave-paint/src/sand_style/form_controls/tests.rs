use super::*;
use wave_dom::sand_dom::styled_by_both;

fn stylo_appearance(cv: &style::properties::ComputedValues) -> &'static str {
    use style::values::computed::Appearance;
    match cv.get_box().appearance {
        Appearance::None => "none",
        Appearance::Auto => "auto",
        Appearance::BaseSelect => "base-select",
        Appearance::Base => "base",
        _ => "other",
    }
}

#[test]
fn appearance_matches_stylo() {
    let cases = [
        "",
        "appearance:none",
        "appearance:auto",
        "appearance:base-select",
    ];
    for decl in cases {
        let html = format!("<div style='{decl}'></div>");
        let (doc, styles) = styled_by_both(&html);
        let node = doc.query_selector(doc.root(), "div").unwrap().unwrap();
        let cv = doc.computed_style(node).unwrap();
        let style = styles.style_for(node.index() as usize);
        assert_eq!(
            appearance(&styles.pool, Some(style)),
            stylo_appearance(&cv),
            "{decl}"
        );
    }
    let (_, styles) = styled_by_both("<div></div>");
    assert_eq!(appearance(&styles.pool, None), "none");
}

#[test]
fn placeholder_color_matches_stylo() {
    let (doc, styles) = styled_by_both("<input>");
    let node = doc.query_selector(doc.root(), "input").unwrap().unwrap();
    let expected = doc
        .pseudo_style(node, style::selector_parser::PseudoElement::Placeholder)
        .map_or(backgrounds_text::PLACEHOLDER_COLOR, |cv| {
            crate::style_extract::absolute_to_rgba8(&crate::style_extract::current_color(&cv))
        });
    assert_eq!(placeholder_color(&styles, node), expected);
}
